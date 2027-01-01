"""Interfaces the daemon uses to reach its four voice engines, and loading of this platform's set.

`mlx_engines` runs them on Apple Silicon with MLX; `cuda_engines` runs them on Linux with an NVIDIA
GPU. Each is imported only on its own platform, since their libraries exist only there.
"""

from __future__ import annotations

import threading
from typing import Any, Iterator, Protocol

from .config import MlxConfig, VoiceConfig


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
    speaker_ready: bool
    speaker_model: str
    # Whether the LLM keeps the prompts it has read, so one that starts the same is read faster.
    reuses_prompts: bool

    def is_ready(self) -> bool:
        """Checks whether every engine can serve a request now."""

    def status(self) -> dict[str, Any]:
        """Gets engine details for `/health`, such as where speech is synthesized."""

    def new_vad(self) -> VadStream: ...

    def new_stt(self) -> SttStream: ...

    def rehear(self, pcm16: bytes) -> str:
        """Hears a finished utterance again with a slower, more accurate model than `new_stt`'s, and
        returns its words with capitals and punctuation; "" when it has none, or there is no such
        model."""

    def extract_speaker_embedding(self, pcm16: bytes) -> list[float] | None: ...

    def warm_speaker(self) -> None:
        return None

    def stream_llm(
        self,
        messages: list[dict[str, str]],
        cancel: threading.Event,
        max_tokens: int = 180,
        temperature: float = 0.35,
    ) -> Iterator[str]:
        """Streams the concierge model's reply, without any thinking. MLX always takes the likeliest
        token, so `temperature` counts only on Linux."""

    def stream_tts(
        self,
        text: str,
        voice: str,
        cancel: threading.Event,
    ) -> Iterator[bytes]: ...


def strip_think_stream(chunks: Iterator[str], cancel: threading.Event) -> Iterator[str]:
    """Yields streamed LLM text with any `<think>...</think>` reasoning blocks stripped,
    handling tag boundaries split across arbitrary token chunks."""
    in_think = False
    buf = ""
    for piece in chunks:
        if cancel.is_set():
            return
        if not piece:
            continue
        buf += piece
        while buf:
            if in_think:
                end = buf.find("</think>")
                if end < 0:
                    buf = buf[-8:] if len(buf) > 8 else buf
                    break
                buf = buf[end + 8 :]
                in_think = False
            else:
                start = buf.find("<think>")
                if start >= 0:
                    if start > 0:
                        yield buf[:start]
                    buf = buf[start + 7 :]
                    in_think = True
                elif "<" in buf and len(buf) - buf.rfind("<") < 7:
                    cut = buf.rfind("<")
                    if cut > 0:
                        yield buf[:cut]
                        buf = buf[cut:]
                    break
                else:
                    yield buf
                    buf = ""
    if not cancel.is_set() and not in_think and buf:
        yield buf


def load_engines(cfg: VoiceConfig) -> VoiceEngines:
    """Loads and warms this platform's engines, and returns them once ready."""
    if isinstance(cfg.engine, MlxConfig):
        from .mlx_engines import MlxVoiceEngines

        return MlxVoiceEngines(cfg.engine)
    from .cuda_engines import CudaVoiceEngines

    return CudaVoiceEngines.load(cfg.engine)
