"""Apple Silicon MLX engines (VAD, STT, LLM, TTS) for the voice concierge daemon.

All MLX Metal work runs on one dedicated single-worker thread so thread-local Metal GPU streams
never migrate across worker threads, while submitting one frame / token / audio chunk at a time
lets Silero VAD barge-in interleave cleanly between LLM tokens and TTS chunks.
"""

from __future__ import annotations

import copy
from collections import OrderedDict
from concurrent.futures import Future
from dataclasses import dataclass
import importlib.util
import itertools
import logging
from pathlib import Path
import queue
import threading
from typing import Any, Callable, Iterator, TypeVar

import numpy as np

from .config import DEFAULT_SAMPLE_RATE_IN, DEFAULT_SAMPLE_RATE_OUT, MlxConfig
from .engines import SttStream, VadStream, strip_think_stream

log = logging.getLogger(__name__)
T = TypeVar("T")


def _common_prefix_length(left: tuple[int, ...] | list[int], right: tuple[int, ...] | list[int]) -> int:
    for i, (a, b) in enumerate(zip(left, right)):
        if a != b:
            return i
    return min(len(left), len(right))


@dataclass
class _PromptCacheEntry:
    tokens: tuple[int, ...]
    cache: list[Any]
    nbytes: int


class _PromptKvCache:
    def __init__(
        self,
        *,
        max_dynamic_entries: int = 2,
        max_bytes: int = 512 * 1024 * 1024,
        min_reuse_tokens: int = 32,
    ) -> None:
        self.max_dynamic_entries = max_dynamic_entries
        self.max_bytes = max_bytes
        self.min_reuse_tokens = min_reuse_tokens
        self._pinned: list[_PromptCacheEntry] = []
        self._dynamic: OrderedDict[tuple[int, ...], _PromptCacheEntry] = OrderedDict()
        self._pinned_bytes = 0
        self._dynamic_bytes = 0

    @staticmethod
    def _nbytes(cache: list[Any]) -> int:
        import mlx.core as mx

        total = 0
        for layer in cache:
            keys = getattr(layer, "keys", None)
            values = getattr(layer, "values", None)
            if isinstance(keys, mx.array) and isinstance(values, mx.array):
                total += int(mx.get_array_buffer_size(keys)) + int(mx.get_array_buffer_size(values))
            else:
                total += int(getattr(layer, "nbytes", 0))
        return total

    @classmethod
    def _estimate_compact_bytes(cls, cache: list[Any], n: int) -> int | None:
        total = 0
        for layer in cache:
            is_trimmable = getattr(layer, "is_trimmable", None)
            keys = getattr(layer, "keys", None)
            values = getattr(layer, "values", None)
            if callable(is_trimmable) and is_trimmable() and keys is not None and values is not None:
                if getattr(layer, "offset", 0) < n or keys.shape[-2] <= 0 or values.shape[-2] <= 0:
                    return None
                total += (int(keys.nbytes) * n) // int(keys.shape[-2])
                total += (int(values.nbytes) * n) // int(values.shape[-2])
            else:
                if getattr(layer, "offset", 0) != n:
                    return None
                total += int(getattr(layer, "nbytes", 0))
        return total

    @staticmethod
    def _copy_kv_prefix(cache: list[Any], n: int, *, materialize: bool = False) -> list[Any] | None:
        mx = None
        if materialize:
            import mlx.core as mx

        copied: list[Any] = []
        for layer in cache:
            is_trimmable = getattr(layer, "is_trimmable", None)
            if (
                not callable(is_trimmable)
                or not is_trimmable()
                or getattr(layer, "offset", 0) < n
                or getattr(layer, "keys", None) is None
                or getattr(layer, "values", None) is None
            ):
                return None
            try:
                fresh = type(layer)()
            except (TypeError, ValueError):
                return None
            # Exact-size buffers force update_and_fetch to allocate rather than mutate this snapshot;
            # mx.array breaks slice buffer sharing so step-padded parent allocations are freed.
            keys = layer.keys[..., :n, :]
            values = layer.values[..., :n, :]
            if mx is not None and isinstance(keys, mx.array) and isinstance(values, mx.array):
                keys = mx.array(keys)
                values = mx.array(values)
            fresh.keys = keys
            fresh.values = values
            fresh.offset = n
            copied.append(fresh)
        return copied

    @classmethod
    def _compact(cls, cache: list[Any], n: int) -> list[Any] | None:
        import mlx.core as mx

        compacted = cls._copy_kv_prefix(cache, n, materialize=True)
        if compacted is not None:
            mx.eval([array for layer in compacted for array in (layer.keys, layer.values)])
            return compacted
        if any(getattr(layer, "offset", 0) != n for layer in cache):
            return None
        try:
            return copy.deepcopy(cache)
        except Exception:
            return None

    def checkout(
        self,
        prompt_tokens: list[int],
        make_fresh: Callable[[], list[Any]],
    ) -> tuple[list[Any], list[int], int]:
        best: _PromptCacheEntry | None = None
        best_dynamic = False
        best_reuse = 0
        for entry in self._pinned:
            reuse = min(_common_prefix_length(prompt_tokens, entry.tokens), len(prompt_tokens) - 1)
            if reuse > best_reuse:
                best, best_reuse = entry, reuse
        for entry in self._dynamic.values():
            reuse = min(_common_prefix_length(prompt_tokens, entry.tokens), len(prompt_tokens) - 1)
            if reuse > best_reuse:
                best, best_dynamic, best_reuse = entry, True, reuse
        if best is None or best_reuse < self.min_reuse_tokens:
            return make_fresh(), list(prompt_tokens), 0
        copied = self._copy_kv_prefix(best.cache, best_reuse)
        if copied is None:
            if best_reuse != len(best.tokens):
                return make_fresh(), list(prompt_tokens), 0
            try:
                copied = copy.deepcopy(best.cache)
            except Exception:
                return make_fresh(), list(prompt_tokens), 0
        if best_dynamic:
            self._dynamic.move_to_end(best.tokens)
        return copied, list(prompt_tokens[best_reuse:]), best_reuse

    def _drop_dynamic(self, key: tuple[int, ...]) -> None:
        entry = self._dynamic.pop(key)
        self._dynamic_bytes -= entry.nbytes

    def store(self, tokens: list[int] | tuple[int, ...], cache: list[Any], *, pinned: bool = False) -> None:
        token_tuple = tuple(int(token) for token in tokens)
        n = len(token_tuple)
        if not n or not cache or any(getattr(layer, "offset", 0) < n for layer in cache):
            return
        if pinned:
            compacted = self._compact(cache, n)
            if compacted is None:
                return
            entry = _PromptCacheEntry(token_tuple, compacted, self._nbytes(compacted))
            for i, old in enumerate(self._pinned):
                if old.tokens == token_tuple:
                    self._pinned_bytes -= old.nbytes
                    self._pinned[i] = entry
                    self._pinned_bytes += entry.nbytes
                    break
            else:
                self._pinned.append(entry)
                self._pinned_bytes += entry.nbytes
            return
        budget = self.max_bytes - self._pinned_bytes
        est_bytes = self._estimate_compact_bytes(cache, n)
        if self.max_dynamic_entries < 1 or est_bytes is None or est_bytes > budget:
            return
        # Drop exact/extended entries and make room before materializing so replaced buffers free first.
        for key in list(self._dynamic):
            if key == token_tuple or (len(key) < n and token_tuple[: len(key)] == key):
                self._drop_dynamic(key)
        while self._dynamic and (
            len(self._dynamic) + 1 > self.max_dynamic_entries
            or self._dynamic_bytes + est_bytes > budget
        ):
            self._drop_dynamic(next(iter(self._dynamic)))
        compacted = self._compact(cache, n)
        if compacted is None:
            return
        entry = _PromptCacheEntry(token_tuple, compacted, self._nbytes(compacted))
        if entry.nbytes > budget:
            return
        while self._dynamic and self._dynamic_bytes + entry.nbytes > budget:
            self._drop_dynamic(next(iter(self._dynamic)))
        self._dynamic[token_tuple] = entry
        self._dynamic_bytes += entry.nbytes


class _MlxVadStream:
    FRAME_SAMPLES = 512  # 32 ms at 16 kHz

    def __init__(self, model: Any, run_gpu: Callable[[Callable[[], T]], T]) -> None:
        self._model = model
        self._run = run_gpu
        self._state = self._run(lambda: model.initial_state(sample_rate=DEFAULT_SAMPLE_RATE_IN))
        self._buf = np.zeros(0, dtype=np.float32)

    def feed_pcm16(self, pcm16: bytes) -> list[float]:
        usable = len(pcm16) & ~1
        if usable == 0:
            return []
        samples = np.frombuffer(pcm16[:usable], dtype=np.int16).astype(np.float32) / 32768.0
        if self._buf.size:
            samples = np.concatenate([self._buf, samples])
        probs: list[float] = []
        offset = 0
        n = samples.size
        while offset + self.FRAME_SAMPLES <= n:
            frame = samples[offset : offset + self.FRAME_SAMPLES]
            offset += self.FRAME_SAMPLES

            def _step(f: np.ndarray = frame, st: Any = self._state) -> tuple[float, Any]:
                prob, next_st = self._model.feed(f, st, sample_rate=DEFAULT_SAMPLE_RATE_IN)
                # Materialize lazy mx.array on the MLX GPU thread before returning.
                return float(prob), next_st

            prob_val, self._state = self._run(_step)
            probs.append(prob_val)
        self._buf = samples[offset:] if offset < n else np.zeros(0, dtype=np.float32)
        return probs


class _MlxSttStream:
    MAX_DRAIN_STEPS = 40

    def __init__(self, model: Any, run_gpu: Callable[[Callable[[], T]], T], delay_ms: int) -> None:
        self._model = model
        self._run = run_gpu
        self._session = self._run(
            lambda: model.create_streaming_session(transcription_delay_ms=delay_ms)
        )
        self._parts: list[str] = []
        self._text = ""
        self._closed = False

    def _consume_step_result(self, res: Any) -> str:
        if res is None:
            return self._text
        if isinstance(res, list):
            if res:
                self._parts.extend(str(tok) for tok in res)
                self._text = "".join(self._parts)
            return self._text
        txt = getattr(res, "text", None)
        if txt:
            self._text = str(txt)
        return self._text

    def feed_pcm16(self, pcm16: bytes) -> str:
        usable = len(pcm16) & ~1
        if self._closed or usable == 0 or self._session is None:
            return self._text
        samples = np.frombuffer(pcm16[:usable], dtype=np.int16).astype(np.float32) / 32768.0

        def _step() -> Any:
            sess = self._session
            if sess is None:
                return None
            sess.feed(samples)
            return sess.step()

        return self._consume_step_result(self._run(_step))

    def close(self) -> str:
        """Drains remaining STT frames one step at a time on the MLX GPU thread."""
        if self._closed:
            return self._text
        self._closed = True
        sess = self._session
        self._session = None
        if sess is None:
            return self._text
        self._run(sess.close)
        for _ in range(self.MAX_DRAIN_STEPS):
            done, res = self._run(lambda: self._drain_one(sess))
            self._consume_step_result(res)
            if done:
                break
        return self._text

    @staticmethod
    def _drain_one(sess: Any) -> tuple[bool, Any]:
        if sess.done:
            return True, None
        res = sess.step()
        return bool(sess.done), res

    def discard(self) -> None:
        """Drops this stream immediately without touching the GPU thread or draining."""
        self._closed = True
        self._session = None


def _float_audio_to_pcm16(audio: Any) -> bytes:
    arr = np.asarray(audio, dtype=np.float32).reshape(-1)
    if arr.size == 0:
        return b""
    # Local neural TTS voices average ~-19 to -29 dBFS RMS; apply ~+8 dB speech gain with a
    # C1-smooth soft limiter above 0.7 so playback matches phone TTS loudness without clipping
    # or inter-chunk volume jumps.
    boosted = arr * 2.5
    mag = np.abs(boosted)
    over = mag > 0.7
    if np.any(over):
        excess = mag[over] - 0.7
        boosted = boosted.copy()
        boosted[over] = np.sign(boosted[over]) * (0.7 + 0.28 * np.tanh(excess / 0.28))
    clipped = np.clip(boosted, -1.0, 1.0)
    return (clipped * 32767.0).astype("<i2").tobytes()


_POCKET_VOICE_ORDER = ("eponine", "alba", "fantine", "cosette", "azelma", "marius", "javert", "jean")


def _discover_tts_voices(tts: Any, default_voice: str) -> list[str]:
    """Discovers built-in voice names across mlx-audio streaming TTS model families."""
    # 1. CustomVoice models exposing talker_config.spk_id (e.g. Qwen3-TTS override)
    spk_map = getattr(getattr(tts, "config", None), "talker_config", None)
    spk_dict = getattr(spk_map, "spk_id", None) if spk_map is not None else None
    if isinstance(spk_dict, dict) and spk_dict:
        return [str(k).lower() for k in spk_dict.keys()]

    # 2. Local bundled voice embeddings (e.g. Pocket-TTS embeddings/*.safetensors)
    model_path = getattr(getattr(tts, "config", None), "model_path", None)
    if model_path:
        root = Path(model_path)
        found = sorted(
            {
                p.stem.lower()
                for subdir in ("voices", "embeddings")
                if (root / subdir).is_dir()
                for p in (root / subdir).glob("*.safetensors")
            }
        )
        if found:
            preferred = [v for v in _POCKET_VOICE_ORDER if v in found]
            rest = [v for v in found if v not in preferred]
            return preferred + rest

    # 3. Models implementing get_supported_speakers()
    getter = getattr(tts, "get_supported_speakers", None)
    if callable(getter):
        spks = [str(k).lower() for k in (getter() or []) if str(k).strip()]
        if spks:
            return spks

    return [default_voice or "eponine"]


class _PriorityGpuExecutor:
    """Single-thread priority executor for Apple Silicon MLX so real-time VAD and STT barge-in
    steps always preempt queued LLM tokens and TTS audio chunks on the shared Metal thread."""

    def __init__(self, name: str = "mlx-gpu") -> None:
        self._q: queue.PriorityQueue[tuple[int, int, Callable[[], Any], Future[Any]]] = queue.PriorityQueue()
        self._seq = itertools.count()
        self._thread = threading.Thread(target=self._loop, name=name, daemon=True)
        self._thread.start()

    def _loop(self) -> None:
        while True:
            _prio, _seq, fn, fut = self._q.get()
            if fut.set_running_or_notify_cancel():
                try:
                    fut.set_result(fn())
                except BaseException as exc:
                    fut.set_exception(exc)

    def submit(self, fn: Callable[[], T], *, priority: int = 1) -> Future[T]:
        fut: Future[T] = Future()
        self._q.put((priority, next(self._seq), fn, fut))
        return fut


class MlxVoiceEngines:
    """Keeps the core Apple Silicon MLX models and optional speaker model on one GPU thread."""

    reuses_prompts = True

    def __init__(self, cfg: MlxConfig) -> None:
        self.cfg = cfg
        self.sample_rate_in = DEFAULT_SAMPLE_RATE_IN
        self.sample_rate_out = DEFAULT_SAMPLE_RATE_OUT
        self._executor = _PriorityGpuExecutor(name="mlx-gpu")
        self.voices: list[str] = []
        self.default_voice: str = cfg.default_voice
        self.speaker_ready = False
        self.speaker_model = ""
        self._speaker_model: Any | None = None
        self._speaker_load_failed = False
        self._kv_cache = _PromptKvCache()
        self._user_system_prefix_tokens: list[int] = []
        self._make_prompt_cache: Callable[[], list[Any]]

        # Load all core models on the single MLX GPU thread so every subsequent Metal stream
        # belongs to this exact thread.
        self._run(self._load_all)

    def _run(self, fn: Callable[[], T]) -> T:
        return self._executor.submit(fn, priority=1).result()

    def _run_hi(self, fn: Callable[[], T]) -> T:
        return self._executor.submit(fn, priority=0).result()

    def _load_all(self) -> None:
        cfg = self.cfg
        log.info("Loading VAD model %s", cfg.vad_model)
        from mlx_audio.vad import load as load_vad

        self._vad = load_vad(cfg.vad_model)

        log.info("Loading streaming STT model %s", cfg.stt_model)
        from mlx_audio.stt import load as load_stt

        self._stt = load_stt(cfg.stt_model)

        log.info("Loading concierge LLM %s", cfg.llm_model)
        from mlx_lm import load as load_llm
        from mlx_lm import stream_generate
        from mlx_lm.models.cache import make_prompt_cache

        self._llm, self._tokenizer = load_llm(cfg.llm_model)
        self._stream_generate = stream_generate
        self._make_prompt_cache = lambda: make_prompt_cache(self._llm)

        log.info("Loading streaming TTS model %s", cfg.tts_model)
        from mlx_audio.tts import load as load_tts

        self._tts = load_tts(cfg.tts_model)
        self.voices = _discover_tts_voices(self._tts, cfg.default_voice)
        if cfg.default_voice in self.voices:
            self.default_voice = cfg.default_voice
        else:
            self.default_voice = self.voices[0]
        self.sample_rate_out = int(getattr(self._tts, "sample_rate", DEFAULT_SAMPLE_RATE_OUT))
        # Compile Metal TTS shaders at boot so even the very first tap gets ~40 ms TTFA.
        try:
            for _ in self._make_tts_gen("Ready.", self.default_voice):
                pass
        except Exception as exc:  # pragma: no cover - defensive warmup guard
            log.warning("TTS warmup skipped: %s", exc)

        self.speaker_ready = bool(cfg.speaker_model) and (
            importlib.util.find_spec("mlx_audio.codec.models.ecapa_tdnn.speaker") is not None
        )
        self._speaker_load_failed = False
        self.speaker_model = cfg.speaker_model if self.speaker_ready else ""
        self._warm_llm_prompt_caches()
        log.info(
            "Core MLX voice models warm (default_voice=%s, voices=%s, out_rate=%d, speaker_ready=%s)",
            self.default_voice,
            ",".join(self.voices),
            self.sample_rate_out,
            self.speaker_ready,
        )

    def is_ready(self) -> bool:
        """Checks whether every engine can serve a request now: always, once loaded."""
        return True

    def status(self) -> dict[str, Any]:
        """Gets engine details for `/health`."""
        return {"backend": "mlx"}

    def new_vad(self) -> VadStream:
        return _MlxVadStream(self._vad, self._run_hi)

    def new_stt(self) -> SttStream:
        return _MlxSttStream(self._stt, self._run_hi, self.cfg.stt_delay_ms)

    def rehear(self, pcm16: bytes) -> str:
        return ""  # The streaming model here is an accurate one already.

    def _load_speaker_model(self) -> Any | None:
        if self._speaker_model is not None:
            return self._speaker_model
        if not self.speaker_ready or self._speaker_load_failed:
            return None
        try:
            from mlx_audio.codec.models.ecapa_tdnn.speaker import EcapaSpeakerEmbeddingExtractor

            speaker = EcapaSpeakerEmbeddingExtractor.from_pretrained(self.cfg.speaker_model)
            speaker.encode(np.zeros(DEFAULT_SAMPLE_RATE_IN, dtype=np.float32)).tolist()
            self._speaker_model = speaker
            log.info("Loaded speaker verification model %s", self.speaker_model)
            return speaker
        except Exception as exc:
            log.warning("Speaker verification unavailable: %s", exc)
            self._speaker_load_failed = True
            self.speaker_ready = False
            self.speaker_model = ""
            return None

    def warm_speaker(self) -> None:
        if self.speaker_ready and self._speaker_model is None and not self._speaker_load_failed:
            self._run(self._load_speaker_model)

    def extract_speaker_embedding(self, pcm16: bytes) -> list[float] | None:
        if not self.speaker_ready or self._speaker_load_failed:
            return None
        usable = len(pcm16) & ~1
        samples = np.frombuffer(pcm16[:usable], dtype="<i2").astype(np.float32) / 32768.0

        def _encode() -> list[float] | None:
            speaker = self._load_speaker_model()
            if speaker is None:
                return None
            embedding = speaker.encode(samples, sample_rate=DEFAULT_SAMPLE_RATE_IN).tolist()
            values = np.asarray(embedding, dtype=np.float32).reshape(-1)
            norm = float(np.linalg.norm(values))
            if values.size == 0 or norm <= 1e-12 or not np.all(np.isfinite(values)):
                return None
            return (values / norm).tolist()

        try:
            return self._run(_encode)
        except Exception as exc:
            log.warning("Speaker embedding extraction failed: %s", exc)
            return None

    def _step_llm(self, gen: Iterator[Any], gen_tokens: list[int] | None = None) -> tuple[bool, str]:
        try:
            resp = next(gen)
            if gen_tokens is not None:
                gen_tokens.append(int(resp.token))
            return True, str(getattr(resp, "text", "") or "")
        except StopIteration:
            return False, ""

    def _step_tts(self, gen: Iterator[Any]) -> tuple[bool, bytes]:
        try:
            chunk = next(gen)
            audio = getattr(chunk, "audio", None)
            if audio is None:
                return True, b""
            # Convert lazy mx.array to plain PCM16 bytes on the MLX GPU thread.
            return True, _float_audio_to_pcm16(audio)
        except StopIteration:
            return False, b""

    def _encode_messages(self, messages: list[dict[str, str]]) -> list[int]:
        try:
            prompt = self._tokenizer.apply_chat_template(
                messages,
                tokenize=False,
                add_generation_prompt=True,
                enable_thinking=False,
            )
        except TypeError:
            prompt = self._tokenizer.apply_chat_template(
                messages,
                tokenize=False,
                add_generation_prompt=True,
            )
        bos = self._tokenizer.bos_token
        add_special_tokens = bos is None or not prompt.startswith(bos)
        return list(self._tokenizer.encode(prompt, add_special_tokens=add_special_tokens))

    def _system_prefix_tokens(self, system_prompt: str) -> list[int]:
        def _messages(body: str) -> list[dict[str, str]]:
            return [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": body},
            ]

        ready = self._encode_messages(_messages("Ready."))
        other = self._encode_messages(_messages("X"))
        return ready[: _common_prefix_length(ready, other)]

    def _warm_llm_prompt_caches(self) -> None:
        from .clock import CLOCK_SYSTEM_PROMPT
        from .concierge import EVENT_SYSTEM_PROMPT, USER_SYSTEM_PROMPT

        prompts = (
            ("event", EVENT_SYSTEM_PROMPT),
            ("clock", CLOCK_SYSTEM_PROMPT),
            ("user", USER_SYSTEM_PROMPT),
        )
        for name, system_prompt in prompts:
            gen: Iterator[Any] | None = None
            try:
                prefix = self._system_prefix_tokens(system_prompt)
                if not prefix:
                    continue
                if name == "user":
                    self._user_system_prefix_tokens = prefix
                cache = self._make_prompt_cache()
                gen = iter(
                    self._stream_generate(
                        self._llm,
                        self._tokenizer,
                        prompt=prefix,
                        max_tokens=1,
                        prompt_cache=cache,
                    )
                )
                next(gen)
                self._kv_cache.store(prefix, cache, pinned=True)
            except Exception as exc:  # pragma: no cover - model-specific warmup guard
                log.warning("LLM %s prompt cache warmup skipped: %s", name, exc)
            finally:
                if gen is not None:
                    gen.close()

    def stream_llm(
        self,
        messages: list[dict[str, str]],
        cancel: threading.Event,
        max_tokens: int = 180,
        temperature: float = 0.35,
    ) -> Iterator[str]:
        prompt_tokens: list[int] = []
        cache: list[Any] = []
        cache_dynamic = False
        gen_tokens: list[int] = []
        gen: Iterator[Any] | None = None
        had_error = False
        completed = False

        def _make_gen() -> Iterator[Any]:
            nonlocal prompt_tokens, cache, cache_dynamic
            prompt_tokens = self._encode_messages(messages)
            user_prefix = self._user_system_prefix_tokens
            cache_dynamic = len(messages) > 2 or (
                bool(user_prefix) and prompt_tokens[: len(user_prefix)] == user_prefix
            )
            cache, rest_tokens, _reused = self._kv_cache.checkout(prompt_tokens, self._make_prompt_cache)
            return iter(
                self._stream_generate(
                    self._llm,
                    self._tokenizer,
                    prompt=rest_tokens,
                    max_tokens=max_tokens,
                    prompt_cache=cache,
                )
            )

        try:
            gen = self._run(_make_gen)

            def _raw() -> Iterator[str]:
                while not cancel.is_set():
                    ok, piece = self._run(lambda: self._step_llm(gen, gen_tokens))
                    if not ok or cancel.is_set():
                        break
                    if piece:
                        yield piece

            yield from strip_think_stream(_raw(), cancel)
            completed = not cancel.is_set()
        except Exception:
            had_error = True
            raise
        finally:
            if gen is not None:

                def _finish() -> None:
                    gen.close()
                    if had_error or not cache_dynamic:
                        return
                    offset = min((int(getattr(layer, "offset", 0)) for layer in cache), default=0)
                    if offset < len(prompt_tokens):
                        return
                    all_tokens = prompt_tokens + gen_tokens if completed else prompt_tokens
                    self._kv_cache.store(all_tokens[:offset], cache)

                self._run(_finish)

    def _make_tts_gen(self, text: str, speaker: str) -> Iterator[Any]:
        if hasattr(self._tts, "generate_custom_voice"):
            return iter(
                self._tts.generate_custom_voice(
                    text=text,
                    speaker=speaker,
                    language="English",
                    stream=True,
                    streaming_interval=self.cfg.tts_streaming_interval,
                    verbose=False,
                )
            )
        return iter(
            self._tts.generate(
                text=text,
                voice=speaker,
                stream=True,
                streaming_interval=self.cfg.tts_streaming_interval,
                verbose=False,
            )
        )

    def stream_tts(
        self,
        text: str,
        voice: str,
        cancel: threading.Event,
    ) -> Iterator[bytes]:
        cleaned = text.strip()
        if not cleaned or cancel.is_set():
            return
        speaker = voice.lower() if voice and voice.lower() in self.voices else self.default_voice
        gen = self._run(lambda: None if cancel.is_set() else self._make_tts_gen(cleaned, speaker))
        if gen is None:
            return
        while not cancel.is_set():
            ok, pcm = self._run(lambda: self._step_tts(gen))
            if not ok or cancel.is_set():
                break
            if pcm:
                yield pcm
