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
import inspect
import itertools
import logging
from pathlib import Path
import queue
import threading
from typing import Any, Callable, Iterator, TypeVar

import numpy as np

from .config import (
    DEFAULT_SAMPLE_RATE_IN,
    DEFAULT_SAMPLE_RATE_OUT,
    MlxConfig,
    canonical_speaker_model_id,
    split_hf_model_spec,
)
from .engines import SttStream, VadStream, strip_think_stream

log = logging.getLogger(__name__)
T = TypeVar("T")

_PREFILL_STEP_TOKENS = 256
_SPEECH_BOUNDARY_TAGS = ("<speaker_verification", "<user_speech")
_REHEAR_MAX_TOKENS_FLOOR = 32
_REHEAR_MAX_TOKENS_CAP = 256


def _resolve_mlx_model_source(
    model_spec: str, *, ignore_patterns: list[str] | None = None
) -> str:
    """Resolves a local path or pinned HF repo to its cached snapshot without network drift."""
    raw = model_spec.strip()
    path = Path(raw).expanduser()
    if path.exists() or raw.startswith(("/", "~", ".")):
        return str(path)
    repo, rev = split_hf_model_spec(raw)
    if not rev:
        return repo
    from huggingface_hub import snapshot_download

    try:
        return snapshot_download(
            repo,
            revision=rev,
            ignore_patterns=ignore_patterns,
            local_files_only=True,
        )
    except Exception:
        return snapshot_download(repo, revision=rev, ignore_patterns=ignore_patterns)


def _common_prefix_length(left: tuple[int, ...] | list[int], right: tuple[int, ...] | list[int]) -> int:
    for i, (a, b) in enumerate(zip(left, right)):
        if a != b:
            return i
    return min(len(left), len(right))


def _collect_mx_arrays(obj: Any, out: list[Any], mx: Any) -> None:
    if isinstance(obj, mx.array):
        out.append(obj)
    elif isinstance(obj, (list, tuple)):
        for item in obj:
            _collect_mx_arrays(item, out, mx)


def _clone_state(obj: Any, mx: Any, *, materialize: bool) -> Any:
    # Always wrap mx.array in a fresh handle so in-place slice writes (e.g. RotatingKVCache)
    # on a checked-out copy cannot mutate the stored snapshot's array object.
    if isinstance(obj, mx.array):
        return mx.array(obj)
    if isinstance(obj, list):
        return [_clone_state(item, mx, materialize=materialize) for item in obj]
    if isinstance(obj, tuple):
        return tuple(_clone_state(item, mx, materialize=materialize) for item in obj)
    return obj


def _is_plain_kv_layer(layer: Any) -> bool:
    is_trimmable = getattr(layer, "is_trimmable", None)
    return (
        callable(is_trimmable)
        and bool(is_trimmable())
        and not hasattr(layer, "max_size")
        and getattr(layer, "keys", None) is not None
        and getattr(layer, "values", None) is not None
    )


def _is_arrays_cache_layer(layer: Any) -> bool:
    return (
        hasattr(layer, "cache")
        and hasattr(layer, "state")
        and not hasattr(layer, "keys")
        and isinstance(getattr(layer, "cache", None), list)
    )


def _is_rotating_kv_layer(layer: Any) -> bool:
    return hasattr(layer, "max_size") and hasattr(layer, "keep") and hasattr(layer, "state")


def _cache_all_plain_kv(cache: list[Any]) -> bool:
    return bool(cache) and all(
        callable(getattr(layer, "is_trimmable", None))
        and bool(layer.is_trimmable())
        and not hasattr(layer, "max_size")
        and not _is_arrays_cache_layer(layer)
        for layer in cache
    )


def _cache_ingested_tokens(cache: list[Any]) -> int | None:
    """Returns the minimum token offset across layers that track position (attention layers in
    plain or hybrid models advance in lockstep with recurrent layers)."""
    offsets = [int(layer.offset) for layer in cache if hasattr(layer, "offset")]
    return min(offsets) if offsets else None


@dataclass
class _PromptCacheEntry:
    tokens: tuple[int, ...]
    cache: list[Any]
    nbytes: int
    trimmable: bool = True


class _PromptKvCache:
    """Two-tier prompt cache supporting both trimmable KV caches and hybrid recurrent/rotating
    caches (such as Qwen3.6's DeltaNet + attention layers, snapshotted at exact boundaries)."""

    def __init__(
        self,
        *,
        max_dynamic_entries: int = 3,
        max_bytes: int = 640 * 1024 * 1024,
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
            arrs: list[Any] = []
            keys = getattr(layer, "keys", None)
            values = getattr(layer, "values", None)
            if isinstance(keys, mx.array) and isinstance(values, mx.array):
                arrs.extend((keys, values))
            elif hasattr(layer, "state"):
                _collect_mx_arrays(layer.state, arrs, mx)
            if arrs:
                total += sum(int(mx.get_array_buffer_size(a)) for a in arrs)
            else:
                total += int(getattr(layer, "nbytes", 0))
        return total

    @classmethod
    def _estimate_compact_bytes(cls, cache: list[Any], n: int) -> int | None:
        import mlx.core as mx

        ingested = _cache_ingested_tokens(cache)
        total = 0
        for layer in cache:
            if _is_plain_kv_layer(layer):
                keys, values = layer.keys, layer.values
                if getattr(layer, "offset", 0) < n or keys.shape[-2] <= 0 or values.shape[-2] <= 0:
                    return None
                total += (int(keys.nbytes) * n) // int(keys.shape[-2])
                total += (int(values.nbytes) * n) // int(values.shape[-2])
            elif _is_arrays_cache_layer(layer):
                if ingested is not None and ingested != n:
                    return None
                arrs: list[Any] = []
                _collect_mx_arrays(layer.state, arrs, mx)
                total += sum(int(a.nbytes) for a in arrs)
            elif _is_rotating_kv_layer(layer):
                offset = getattr(layer, "offset", 0)
                if offset == n:
                    arrs = []
                    _collect_mx_arrays(layer.state, arrs, mx)
                    total += sum(int(a.nbytes) for a in arrs)
                else:
                    is_trimmable = getattr(layer, "is_trimmable", None)
                    keys, values = getattr(layer, "keys", None), getattr(layer, "values", None)
                    if (
                        not callable(is_trimmable)
                        or not is_trimmable()
                        or offset < n
                        or keys is None
                        or values is None
                        or keys.shape[-2] <= 0
                        or values.shape[-2] <= 0
                    ):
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
            if not _is_plain_kv_layer(layer) or getattr(layer, "offset", 0) < n:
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

    @staticmethod
    def _copy_exact_cache(cache: list[Any], n: int, *, materialize: bool = False) -> list[Any] | None:
        import mlx.core as mx

        ingested = _cache_ingested_tokens(cache)
        if ingested is not None and ingested != n:
            return None
        copied: list[Any] = []
        for layer in cache:
            if _is_plain_kv_layer(layer):
                if getattr(layer, "offset", 0) != n:
                    return None
                try:
                    fresh = type(layer)()
                except (TypeError, ValueError):
                    return None
                keys = layer.keys[..., :n, :]
                values = layer.values[..., :n, :]
                if materialize and isinstance(keys, mx.array) and isinstance(values, mx.array):
                    keys = mx.array(keys)
                    values = mx.array(values)
                fresh.keys = keys
                fresh.values = values
                fresh.offset = n
                copied.append(fresh)
            elif _is_arrays_cache_layer(layer):
                try:
                    fresh = type(layer)(size=len(layer.cache))
                except (TypeError, ValueError):
                    return None
                fresh.state = _clone_state(layer.state, mx, materialize=materialize)
                copied.append(fresh)
            elif _is_rotating_kv_layer(layer):
                if getattr(layer, "offset", 0) != n:
                    return None
                try:
                    fresh = type(layer)(max_size=layer.max_size, keep=layer.keep)
                except (TypeError, ValueError):
                    return None
                fresh.state = _clone_state(layer.state, mx, materialize=materialize)
                copied.append(fresh)
            else:
                if getattr(layer, "offset", None) != n:
                    return None
                try:
                    copied.append(copy.deepcopy(layer))
                except Exception:
                    return None
        return copied

    @classmethod
    def _compact(cls, cache: list[Any], n: int) -> tuple[list[Any], bool] | None:
        import mlx.core as mx

        compacted = cls._copy_kv_prefix(cache, n, materialize=True)
        if compacted is not None:
            mx.eval([array for layer in compacted for array in (layer.keys, layer.values)])
            return compacted, True
        exact = cls._copy_exact_cache(cache, n, materialize=True)
        if exact is None:
            return None
        arrs: list[Any] = []
        for layer in exact:
            keys = getattr(layer, "keys", None)
            values = getattr(layer, "values", None)
            if isinstance(keys, mx.array) and isinstance(values, mx.array):
                arrs.extend((keys, values))
            elif hasattr(layer, "state"):
                _collect_mx_arrays(layer.state, arrs, mx)
        if arrs:
            mx.eval(arrs)
        return exact, False

    def checkout(
        self,
        prompt_tokens: list[int],
        make_fresh: Callable[[], list[Any]],
    ) -> tuple[list[Any], list[int], int]:
        best: _PromptCacheEntry | None = None
        best_dynamic = False
        best_reuse = 0
        n_prompt = len(prompt_tokens)
        for is_dyn, entries in ((False, self._pinned), (True, self._dynamic.values())):
            for entry in entries:
                if entry.trimmable:
                    reuse = min(_common_prefix_length(prompt_tokens, entry.tokens), n_prompt - 1)
                else:
                    klen = len(entry.tokens)
                    if klen >= n_prompt or _common_prefix_length(prompt_tokens, entry.tokens) != klen:
                        continue
                    reuse = klen
                if reuse > best_reuse:
                    best, best_dynamic, best_reuse = entry, is_dyn, reuse
        if best is None or best_reuse < self.min_reuse_tokens:
            return make_fresh(), list(prompt_tokens), 0
        if best.trimmable:
            copied = self._copy_kv_prefix(best.cache, best_reuse)
        else:
            copied = self._copy_exact_cache(best.cache, best_reuse, materialize=False)
        if copied is None:
            return make_fresh(), list(prompt_tokens), 0
        if best_dynamic:
            self._dynamic.move_to_end(best.tokens)
        return copied, list(prompt_tokens[best_reuse:]), best_reuse

    def _drop_dynamic(self, key: tuple[int, ...]) -> None:
        entry = self._dynamic.pop(key)
        self._dynamic_bytes -= entry.nbytes

    def store(
        self,
        tokens: list[int] | tuple[int, ...],
        cache: list[Any],
        *,
        pinned: bool = False,
        replace_shorter_prefix: bool = True,
    ) -> None:
        token_tuple = tuple(int(token) for token in tokens)
        n = len(token_tuple)
        ingested = _cache_ingested_tokens(cache) if cache else None
        if not n or not cache or (ingested is not None and ingested < n):
            return
        if pinned:
            result = self._compact(cache, n)
            if result is None:
                return
            compacted, trimmable = result
            entry = _PromptCacheEntry(token_tuple, compacted, self._nbytes(compacted), trimmable)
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
            if key == token_tuple or (
                replace_shorter_prefix and len(key) < n and token_tuple[: len(key)] == key
            ):
                self._drop_dynamic(key)
        while self._dynamic and (
            len(self._dynamic) + 1 > self.max_dynamic_entries
            or self._dynamic_bytes + est_bytes > budget
        ):
            self._drop_dynamic(next(iter(self._dynamic)))
        result = self._compact(cache, n)
        if result is None:
            return
        compacted, trimmable = result
        entry = _PromptCacheEntry(token_tuple, compacted, self._nbytes(compacted), trimmable)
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
        self._stt_final: Any | None = None
        self._stt_final_kwargs: dict[str, Any] = {}
        self._stt_final_supports_max_tokens = False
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

    @staticmethod
    def _build_stt_final_kwargs(model: Any) -> tuple[dict[str, Any], bool]:
        kwargs: dict[str, Any] = {}
        supports_max_tokens = False
        try:
            params = inspect.signature(model.generate).parameters
        except (TypeError, ValueError):
            return kwargs, supports_max_tokens
        if "language" in params:
            kwargs["language"] = "en"
        if "sample_rate" in params:
            kwargs["sample_rate"] = DEFAULT_SAMPLE_RATE_IN
        if "transcript_mode" in params:
            kwargs["transcript_mode"] = "verbatim"
        supports_max_tokens = "max_tokens" in params
        return kwargs, supports_max_tokens

    @staticmethod
    def _rehear_token_budget(sample_count: int) -> int:
        duration_secs = sample_count / float(DEFAULT_SAMPLE_RATE_IN)
        return max(
            _REHEAR_MAX_TOKENS_FLOOR,
            min(_REHEAR_MAX_TOKENS_CAP, int(duration_secs * 10.0) + _REHEAR_MAX_TOKENS_FLOOR),
        )

    def _rehear_on_gpu(self, samples: np.ndarray, *, max_tokens: int | None = None) -> str:
        model = self._stt_final
        if model is None or samples.size == 0:
            return ""
        # Cohere 2 accepts NumPy directly; Nemotron/Parakeet offline paths expect an mx.array.
        if "transcript_mode" in self._stt_final_kwargs:
            audio_arg: Any = samples
        else:
            import mlx.core as mx

            audio_arg = mx.array(samples)
        kwargs = dict(self._stt_final_kwargs)
        if getattr(self, "_stt_final_supports_max_tokens", False):
            kwargs["max_tokens"] = (
                max_tokens if max_tokens is not None else self._rehear_token_budget(int(samples.size))
            )
        res = model.generate(audio_arg, **kwargs)
        return str(getattr(res, "text", "") or "").strip()

    def _load_all(self) -> None:
        cfg = self.cfg
        log.info("Loading VAD model %s", cfg.vad_model)
        from mlx_audio.vad import load as load_vad

        self._vad = load_vad(_resolve_mlx_model_source(cfg.vad_model))

        log.info("Loading streaming STT model %s", cfg.stt_model)
        from mlx_audio.stt import load as load_stt

        self._stt = load_stt(
            _resolve_mlx_model_source(cfg.stt_model, ignore_patterns=["*.nemo", "*.gguf"])
        )

        if cfg.stt_final_model:
            log.info("Loading accurate STT model %s", cfg.stt_final_model)
            self._stt_final = load_stt(_resolve_mlx_model_source(cfg.stt_final_model))
            self._stt_final_kwargs, self._stt_final_supports_max_tokens = (
                self._build_stt_final_kwargs(self._stt_final)
            )
            try:
                self._rehear_on_gpu(
                    np.zeros(DEFAULT_SAMPLE_RATE_IN, dtype=np.float32), max_tokens=16
                )
            except Exception as exc:  # pragma: no cover - defensive warmup guard
                log.warning("Accurate STT warmup skipped: %s", exc)

        log.info("Loading concierge LLM %s", cfg.llm_model)
        from mlx_lm import load as load_llm
        from mlx_lm import stream_generate
        from mlx_lm.models.cache import make_prompt_cache

        self._llm, self._tokenizer = load_llm(_resolve_mlx_model_source(cfg.llm_model))
        self._stream_generate = stream_generate
        self._make_prompt_cache = lambda: make_prompt_cache(self._llm)

        log.info("Loading streaming TTS model %s", cfg.tts_model)
        from mlx_audio.tts import load as load_tts

        self._tts = load_tts(_resolve_mlx_model_source(cfg.tts_model))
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

        self.speaker_ready = bool(cfg.speaker_model)
        self._speaker_load_failed = False
        self.speaker_model = canonical_speaker_model_id(cfg.speaker_model) if self.speaker_ready else ""
        self._warm_llm_prompt_caches()
        log.info(
            "Core MLX voice models warm (default_voice=%s, voices=%s, out_rate=%d, stt_final=%s, speaker_ready=%s)",
            self.default_voice,
            ",".join(self.voices),
            self.sample_rate_out,
            cfg.stt_final_model or "none",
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
        usable = len(pcm16) & ~1
        if self._stt_final is None or usable == 0:
            return ""
        samples = np.frombuffer(pcm16[:usable], dtype="<i2").astype(np.float32) / 32768.0
        try:
            return self._run(lambda: self._rehear_on_gpu(samples))
        except Exception as exc:
            log.warning("Second-hearing STT failed: %s", exc)
            return ""

    def _load_speaker_model(self) -> Any | None:
        if self._speaker_model is not None:
            return self._speaker_model
        if not self.speaker_ready or self._speaker_load_failed:
            return None
        try:
            from .redimnet import load_mlx_speaker_extractor

            speaker = load_mlx_speaker_extractor(self.cfg.speaker_model)
            # Non-constant warmup tone compiles Metal shaders cleanly for both ReDimNet2 and ECAPA.
            t = np.arange(DEFAULT_SAMPLE_RATE_IN, dtype=np.float32) / DEFAULT_SAMPLE_RATE_IN
            tone = (0.05 * np.sin(2.0 * np.pi * 220.0 * t)).astype(np.float32)
            speaker.encode(tone, sample_rate=DEFAULT_SAMPLE_RATE_IN).tolist()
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

    def _special_control_tokens(self) -> tuple[str, ...]:
        tokens: set[str] = set()
        for tok in getattr(self._tokenizer, "all_special_tokens", ()) or ():
            if isinstance(tok, str) and tok:
                tokens.add(tok)
        added = getattr(self._tokenizer, "added_tokens_decoder", None)
        if isinstance(added, dict):
            for meta in added.values():
                content = getattr(meta, "content", None)
                if isinstance(content, str) and content and (
                    getattr(meta, "special", False) or (content.startswith("<|") and content.endswith("|>"))
                ):
                    tokens.add(content)
        return tuple(sorted(tokens, key=len, reverse=True))

    def _sanitize_messages_fallback(self, messages: list[dict[str, str]]) -> list[dict[str, str]]:
        """Neutralizes tokenizer control tokens in untrusted message text when a tokenizer lacks
        built-in `sanitize_control_tokens=True` support."""
        specials = self._special_control_tokens()
        if not specials:
            return messages
        cleaned: list[dict[str, str]] = []
        for msg in messages:
            if msg.get("role") == "system":
                cleaned.append(msg)
                continue
            text = msg.get("content", "")
            for tok in specials:
                if tok in text:
                    text = text.replace(tok, tok[0] + "\u200b" + tok[1:])
            cleaned.append({**msg, "content": text})
        return cleaned

    def _encode_messages(
        self,
        messages: list[dict[str, str]],
        *,
        add_generation_prompt: bool = True,
        continue_final_message: bool = False,
    ) -> list[int]:
        # Prefer `tokenize=True` + `sanitize_control_tokens=True` so special control tokens like
        # `<|im_start|>` inside untrusted agent text cannot forge role boundaries.
        template_kwargs: dict[str, Any] = {
            "tokenize": True,
            "add_generation_prompt": add_generation_prompt,
            "enable_thinking": False,
            "sanitize_control_tokens": True,
        }
        if continue_final_message:
            template_kwargs["continue_final_message"] = True
        try:
            encoded = self._tokenizer.apply_chat_template(messages, **template_kwargs)
            if hasattr(encoded, "input_ids"):
                encoded = encoded["input_ids"]
            elif isinstance(encoded, dict) and "input_ids" in encoded:
                encoded = encoded["input_ids"]
            if isinstance(encoded, (list, tuple)) and all(isinstance(x, int) for x in encoded):
                return list(encoded)
        except (TypeError, AssertionError, ValueError):
            pass

        if continue_final_message:
            raise TypeError("continue_final_message unsupported by fallback tokenizer")
        safe_messages = self._sanitize_messages_fallback(messages)
        try:
            prompt = self._tokenizer.apply_chat_template(
                safe_messages,
                tokenize=False,
                add_generation_prompt=add_generation_prompt,
                enable_thinking=False,
            )
        except TypeError:
            prompt = self._tokenizer.apply_chat_template(
                safe_messages,
                tokenize=False,
                add_generation_prompt=add_generation_prompt,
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

    def _pre_speech_prefix_len(self, messages: list[dict[str, str]], prompt_tokens: list[int]) -> int:
        """Finds the exact token boundary right before `<speaker_verification>` / `<user_speech>`
        in the last user message so hybrid models reuse read-ahead context without trimming."""
        if not messages or messages[-1].get("role") != "user":
            return 0
        content = messages[-1].get("content", "")
        cut = min(
            (idx for tag in _SPEECH_BOUNDARY_TAGS if (idx := content.find(tag)) >= 0),
            default=-1,
        )
        if cut < 0:
            return 0
        head = content[:cut]
        prefix_msgs = messages[:-1]
        try:
            pre = self._encode_messages(
                [*prefix_msgs, {"role": "user", "content": head}],
                add_generation_prompt=False,
                continue_final_message=True,
            )
            if 0 < len(pre) < len(prompt_tokens) and prompt_tokens[: len(pre)] == pre:
                return len(pre)
        except TypeError:
            pass
        a = self._encode_messages([*prefix_msgs, {"role": "user", "content": head + "Ready."}])
        b = self._encode_messages([*prefix_msgs, {"role": "user", "content": head + "X"}])
        n = _common_prefix_length(a, b)
        return n if n < len(prompt_tokens) and prompt_tokens[:n] == a[:n] else 0

    def _no_gen_prefix_len(self, messages: list[dict[str, str]], prompt_tokens: list[int]) -> int:
        """Finds the token boundary right before the assistant generation header (and any empty
        `<think>` block that later turns drop from history)."""
        try:
            no_gen = self._encode_messages(messages, add_generation_prompt=False)
        except Exception:
            return 0
        n = _common_prefix_length(prompt_tokens, no_gen)
        return n if n < len(prompt_tokens) else 0

    @staticmethod
    def _is_empty_read_ahead(messages: list[dict[str, str]]) -> bool:
        if not messages or messages[-1].get("role") != "user":
            return False
        return messages[-1].get("content", "").rstrip().endswith("<user_speech>\n\n</user_speech>")

    def _stream_generate_extra_kwargs(self) -> dict[str, Any]:
        try:
            params = inspect.signature(self._stream_generate).parameters
        except (TypeError, ValueError):
            return {}
        if "prefill_step_size" in params or any(
            p.kind == inspect.Parameter.VAR_KEYWORD for p in params.values()
        ):
            return {"prefill_step_size": _PREFILL_STEP_TOKENS}
        return {}

    def _prefill_chunk(self, cache: list[Any], chunk: list[int]) -> None:
        import mlx.core as mx

        self._llm(mx.array(chunk)[None], cache=cache)
        arrs: list[Any] = []
        for layer in cache:
            keys = getattr(layer, "keys", None)
            values = getattr(layer, "values", None)
            if isinstance(keys, mx.array) and isinstance(values, mx.array):
                arrs.extend((keys, values))
            elif hasattr(layer, "state"):
                _collect_mx_arrays(layer.state, arrs, mx)
        if arrs:
            mx.eval(arrs)

    def _prefill_exact_on_gpu(self, cache: list[Any], tokens: list[int]) -> None:
        for offset in range(0, len(tokens), _PREFILL_STEP_TOKENS):
            self._prefill_chunk(cache, tokens[offset : offset + _PREFILL_STEP_TOKENS])

    def _warm_llm_prompt_caches(self) -> None:
        from .clock import CLOCK_SYSTEM_PROMPT
        from .concierge import EVENT_SYSTEM_PROMPT, USER_SYSTEM_PROMPT

        extra_gen = self._stream_generate_extra_kwargs()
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
                if callable(self._llm):
                    self._prefill_exact_on_gpu(cache, prefix)
                else:
                    gen = iter(
                        self._stream_generate(
                            self._llm,
                            self._tokenizer,
                            prompt=prefix,
                            max_tokens=1,
                            prompt_cache=cache,
                            **extra_gen,
                        )
                    )
                    next(gen)
                self._kv_cache.store(prefix, cache, pinned=True)
            except Exception as exc:  # pragma: no cover - model-specific warmup guard
                log.warning("LLM %s prompt cache warmup skipped: %s", name, exc)
            finally:
                if gen is not None:
                    gen.close()

        # Run a throwaway 1-token decode after exact prefill so LM-head and decode kernels warm
        # up at startup without modifying the stored pinned prefix snapshots.
        if callable(self._llm) and self._user_system_prefix_tokens:
            warm_gen: Iterator[Any] | None = None
            try:
                warm_prompt = self._encode_messages(
                    [
                        {"role": "system", "content": USER_SYSTEM_PROMPT},
                        {"role": "user", "content": "Ready."},
                    ]
                )
                warm_cache, warm_rest, _ = self._kv_cache.checkout(
                    warm_prompt, self._make_prompt_cache
                )
                warm_gen = iter(
                    self._stream_generate(
                        self._llm,
                        self._tokenizer,
                        prompt=warm_rest,
                        max_tokens=1,
                        prompt_cache=warm_cache,
                        **extra_gen,
                    )
                )
                next(warm_gen)
            except Exception as exc:  # pragma: no cover - defensive warmup guard
                log.warning("LLM decode warmup skipped: %s", exc)
            finally:
                if warm_gen is not None:
                    warm_gen.close()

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
        trimmable_cache = True
        reused = 0
        gen_tokens: list[int] = []
        gen: Iterator[Any] | None = None
        had_error = False
        completed = False

        def _checkout() -> tuple[list[int], bool]:
            nonlocal prompt_tokens, cache, cache_dynamic, trimmable_cache, reused
            prompt_tokens = self._encode_messages(messages)
            user_prefix = self._user_system_prefix_tokens
            cache_dynamic = len(messages) > 2 or (
                bool(user_prefix) and prompt_tokens[: len(user_prefix)] == user_prefix
            )
            cache, rest_tokens, reused = self._kv_cache.checkout(prompt_tokens, self._make_prompt_cache)
            trimmable_cache = _cache_all_plain_kv(cache)
            return rest_tokens, trimmable_cache

        def _prefill_to(start: int, target: int) -> bool:
            pos = start
            while pos < target:
                if cancel.is_set():
                    return False
                end = min(pos + _PREFILL_STEP_TOKENS, target)
                chunk = prompt_tokens[pos:end]
                self._run(lambda c=chunk: self._prefill_chunk(cache, c))
                pos = end
            return not cancel.is_set()

        try:
            rest_tokens, is_trimmable = self._run(_checkout)
            if cancel.is_set():
                return

            if not is_trimmable and cache_dynamic and callable(self._llm):
                # Hybrid recurrent / rotating caches cannot roll back tokens after generation,
                # so snapshot exact reusable boundaries before streaming the tail.
                cur = reused
                pre_speech_n = self._pre_speech_prefix_len(messages, prompt_tokens)
                if pre_speech_n > cur:
                    if not _prefill_to(cur, pre_speech_n):
                        return
                    cur = pre_speech_n
                    self._run(
                        lambda n=cur: self._kv_cache.store(
                            prompt_tokens[:n], cache, replace_shorter_prefix=True
                        )
                    )
                if not self._is_empty_read_ahead(messages):
                    no_gen_n = self._no_gen_prefix_len(messages, prompt_tokens)
                    if no_gen_n > cur:
                        if not _prefill_to(cur, no_gen_n):
                            return
                        cur = no_gen_n
                        # Keep pre_speech_n intact so a speculative draft does not evict it.
                        self._run(
                            lambda n=cur: self._kv_cache.store(
                                prompt_tokens[:n], cache, replace_shorter_prefix=False
                            )
                        )
                rest_tokens = prompt_tokens[cur:]

            if cancel.is_set():
                return
            extra_gen = self._stream_generate_extra_kwargs()
            gen = self._run(
                lambda: iter(
                    self._stream_generate(
                        self._llm,
                        self._tokenizer,
                        prompt=rest_tokens,
                        max_tokens=max_tokens,
                        prompt_cache=cache,
                        **extra_gen,
                    )
                )
            )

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
                    if had_error or not cache_dynamic or not trimmable_cache:
                        return
                    offset = _cache_ingested_tokens(cache)
                    if offset is None or offset < len(prompt_tokens):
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
