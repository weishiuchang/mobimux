"""Configuration for the optional local mobimux voice concierge daemon."""

from __future__ import annotations

import ipaddress
import os
from dataclasses import dataclass
from pathlib import Path

DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 7878
DEFAULT_VOICE = "eponine"

DEFAULT_VAD_MODEL = "mlx-community/silero-vad"
DEFAULT_STT_MODEL = "nvidia/nemotron-speech-streaming-en-0.6b"
DEFAULT_LLM_MODEL = "mlx-community/Qwen3-4B-Instruct-2507-4bit"
DEFAULT_TTS_MODEL = "mlx-community/pocket-tts"

DEFAULT_SAMPLE_RATE_IN = 16000
DEFAULT_SAMPLE_RATE_OUT = 24000
DEFAULT_STT_DELAY_MS = 160
DEFAULT_TTS_STREAMING_INTERVAL = 0.25


def is_loopback_host(host: str) -> bool:
    """True only for localhost or a loopback IP literal (127.0.0.0/8 or ::1)."""
    h = host.strip().lower()
    if h == "localhost":
        return True
    if h.startswith("[") and h.endswith("]"):
        h = h[1:-1]
    try:
        return ipaddress.ip_address(h).is_loopback
    except ValueError:
        return False


def is_loopback_host_header(header: str | None) -> bool:
    """Validates an HTTP/WebSocket Host header points only at a loopback host."""
    if not header:
        return False
    h = header.strip()
    if h.startswith("["):
        end = h.find("]")
        if end < 0:
            return False
        host_part = h[: end + 1]
        rest = h[end + 1 :]
        if rest and not (rest.startswith(":") and rest[1:].isdigit()):
            return False
        return is_loopback_host(host_part)
    if ":" in h:
        host_part, port_part = h.rsplit(":", 1)
        if not port_part.isdigit():
            return False
        return is_loopback_host(host_part)
    return is_loopback_host(h)


def _read_token_env() -> str | None:
    raw = os.environ.get("MOBIMUX_VOICE_TOKEN", "").strip()
    if raw:
        return raw
    path_str = os.environ.get("MOBIMUX_VOICE_TOKEN_FILE", "").strip()
    if path_str:
        token = Path(path_str).read_text(encoding="utf-8").strip()
        if not token:
            raise ValueError(f"voice token file {path_str!r} is empty")
        return token
    return None


@dataclass(frozen=True)
class VoiceConfig:
    host: str = DEFAULT_HOST
    port: int = DEFAULT_PORT
    vad_model: str = DEFAULT_VAD_MODEL
    stt_model: str = DEFAULT_STT_MODEL
    llm_model: str = DEFAULT_LLM_MODEL
    tts_model: str = DEFAULT_TTS_MODEL
    default_voice: str = DEFAULT_VOICE
    stt_delay_ms: int = DEFAULT_STT_DELAY_MS
    tts_streaming_interval: float = DEFAULT_TTS_STREAMING_INTERVAL
    token: str | None = None
    log_file: str | None = None

    @classmethod
    def from_env(cls) -> "VoiceConfig":
        host = os.environ.get("MOBIMUX_VOICE_HOST", DEFAULT_HOST).strip() or DEFAULT_HOST
        if not is_loopback_host(host):
            raise ValueError(
                f"refusing to bind mobimux-voice to non-loopback host {host!r}; "
                "mobimux-voice is loopback-only"
            )
        port = int(os.environ.get("MOBIMUX_VOICE_PORT", str(DEFAULT_PORT)))
        if not (1 <= port <= 65535):
            raise ValueError(f"invalid MOBIMUX_VOICE_PORT: {port}")
        return cls(
            host=host,
            port=port,
            vad_model=os.environ.get("MOBIMUX_VOICE_VAD_MODEL", DEFAULT_VAD_MODEL).strip(),
            stt_model=os.environ.get("MOBIMUX_VOICE_STT_MODEL", DEFAULT_STT_MODEL).strip(),
            llm_model=os.environ.get("MOBIMUX_VOICE_LLM_MODEL", DEFAULT_LLM_MODEL).strip(),
            tts_model=os.environ.get("MOBIMUX_VOICE_TTS_MODEL", DEFAULT_TTS_MODEL).strip(),
            default_voice=os.environ.get("MOBIMUX_VOICE_DEFAULT_VOICE", DEFAULT_VOICE)
            .strip()
            .lower()
            or DEFAULT_VOICE,
            stt_delay_ms=int(os.environ.get("MOBIMUX_VOICE_STT_DELAY_MS", str(DEFAULT_STT_DELAY_MS))),
            tts_streaming_interval=float(
                os.environ.get(
                    "MOBIMUX_VOICE_TTS_STREAMING_INTERVAL",
                    str(DEFAULT_TTS_STREAMING_INTERVAL),
                )
            ),
            token=_read_token_env(),
            log_file=os.environ.get("MOBIMUX_VOICE_LOG_FILE", "").strip() or None,
        )
