"""Local MLX model loaders and streaming wrappers (VAD, STT, LLM, TTS).

All MLX Metal work runs on one dedicated single-worker thread so thread-local Metal GPU streams
never migrate across worker threads, while submitting one frame / token / audio chunk at a time
lets Silero VAD barge-in interleave cleanly between LLM tokens and TTS chunks.
"""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import logging
from pathlib import Path
import threading
from typing import Any, Callable, Iterator, Protocol, TypeVar

import numpy as np

from .config import DEFAULT_SAMPLE_RATE_IN, DEFAULT_SAMPLE_RATE_OUT, VoiceConfig

log = logging.getLogger(__name__)
T = TypeVar("T")


class VadStream(Protocol):
    def feed_pcm16(self, pcm16: bytes) -> list[float]:
        """Returns speech probabilities (0..1) for each 512-sample (32 ms) frame."""


class SttStream(Protocol):
    def feed_pcm16(self, pcm16: bytes) -> str:
        """Feeds 16 kHz int16 mono PCM and returns the current cumulative transcript."""

    def close(self) -> str:
        """Drains remaining frames at utterance end and returns the final transcript."""

    def discard(self) -> None:
        """Abandons this stream immediately without running inference drain."""


class VoiceEngines(Protocol):
    voices: list[str]
    default_voice: str
    sample_rate_in: int
    sample_rate_out: int

    def new_vad(self) -> VadStream: ...

    def new_stt(self) -> SttStream: ...

    def stream_llm(
        self,
        messages: list[dict[str, str]],
        cancel: threading.Event,
        max_tokens: int = 180,
    ) -> Iterator[str]: ...

    def stream_tts(
        self,
        text: str,
        voice: str,
        cancel: threading.Event,
    ) -> Iterator[bytes]: ...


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


class MlxVoiceEngines:
    """Loads and keeps warm all four Apple Silicon MLX models on one dedicated GPU thread."""

    def __init__(self, cfg: VoiceConfig) -> None:
        self.cfg = cfg
        self.sample_rate_in = DEFAULT_SAMPLE_RATE_IN
        self.sample_rate_out = DEFAULT_SAMPLE_RATE_OUT
        self._executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix="mlx-gpu")
        self.voices: list[str] = []
        self.default_voice: str = cfg.default_voice

        # Load all 4 models on the single MLX GPU thread so every subsequent Metal stream
        # belongs to this exact thread.
        self._run(self._load_all)

    def _run(self, fn: Callable[[], T]) -> T:
        return self._executor.submit(fn).result()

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

        self._llm, self._tokenizer = load_llm(cfg.llm_model)
        self._stream_generate = stream_generate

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
        log.info(
            "All 4 MLX voice models warm (default_voice=%s, voices=%s, out_rate=%d)",
            self.default_voice,
            ",".join(self.voices),
            self.sample_rate_out,
        )

    def new_vad(self) -> VadStream:
        return _MlxVadStream(self._vad, self._run)

    def new_stt(self) -> SttStream:
        return _MlxSttStream(self._stt, self._run, self.cfg.stt_delay_ms)

    def _step_llm(self, gen: Iterator[Any]) -> tuple[bool, str]:
        try:
            resp = next(gen)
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

    def stream_llm(
        self,
        messages: list[dict[str, str]],
        cancel: threading.Event,
        max_tokens: int = 180,
    ) -> Iterator[str]:
        def _make_gen() -> Iterator[Any]:
            prompt = self._tokenizer.apply_chat_template(
                messages,
                tokenize=False,
                add_generation_prompt=True,
            )
            return iter(
                self._stream_generate(
                    self._llm,
                    self._tokenizer,
                    prompt=prompt,
                    max_tokens=max_tokens,
                )
            )

        gen = self._run(_make_gen)
        while not cancel.is_set():
            ok, piece = self._run(lambda: self._step_llm(gen))
            if not ok or cancel.is_set():
                break
            if piece:
                yield piece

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
