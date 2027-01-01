"""Configuration for the optional local mobimux voice concierge daemon.

The daemon runs one of two engine sets, chosen by platform: MLX on Apple Silicon Macs
(`MlxConfig`) and CUDA plus CPU on Linux with an NVIDIA GPU (`CudaConfig`). Both read the same
`MOBIMUX_VOICE_*` environment variables where they share a meaning.
"""

from __future__ import annotations

import ipaddress
import os
import sys
from dataclasses import dataclass, field
from pathlib import Path

DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 7878

DEFAULT_SAMPLE_RATE_IN = 16000
DEFAULT_SAMPLE_RATE_OUT = 24000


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


def _read_secret_file(var: str) -> str | None:
    """Returns the secret in the file that environment variable `var` names, or None if unset.

    Raises:
        ValueError: If the file is empty.
    """
    path_str = os.environ.get(var, "").strip()
    if not path_str:
        return None
    secret = Path(path_str).read_text(encoding="utf-8").strip()
    if not secret:
        raise ValueError(f"{var} names an empty file: {path_str!r}")
    return secret


def _read_token_env() -> str | None:
    raw = os.environ.get("MOBIMUX_VOICE_TOKEN", "").strip()
    return raw or _read_secret_file("MOBIMUX_VOICE_TOKEN_FILE")


def _env(name: str, default: str) -> str:
    return os.environ.get(name, "").strip() or default


def _env_optional(name: str, default: str) -> str:
    """Returns env var `name` when set (allowing explicit empty string to disable), else `default`."""
    if name in os.environ:
        return os.environ[name].strip()
    return default


def _env_int(name: str, default: int, low: int, high: int) -> int:
    """Returns integer environment variable `name`, or `default` if unset.

    Raises:
        ValueError: If the value is not an integer from `low` to `high`.
    """
    value = int(_env(name, str(default)))
    if not low <= value <= high:
        raise ValueError(f"{name} must be from {low} to {high}, not {value}")
    return value


def _in_container() -> bool:
    """Checks whether this process runs inside a Docker or Podman container."""
    return Path("/.dockerenv").exists() or Path("/run/.containerenv").exists()


# Audited Hugging Face commit hashes for the default Apple Silicon MLX models so
# upstream branch changes cannot silently swap runtime weights or speaker embeddings.
DEFAULT_MLX_MODEL_REVISIONS: dict[str, str] = {
    "mlx-community/silero-vad": "7bc17f22d3c0451bd3a6cd71e759b009271ff49a",
    "nvidia/nemotron-speech-streaming-en-0.6b": "ebe59e5a817142986528bbbee5dba8db7b38ed50",
    "mlx-community/cohere-transcribe-2.0-nano-8bit": "a672c2ff33b580749bd81473b4526a1a0b021e9f",
    "mlx-community/Qwen3.6-35B-A3B-4bit": "38740b847e4cb78f352aba30aa41c76e08e6eb46",
    "mlx-community/pocket-tts": "cbf71d5f6657bbc3f4bc02f85ee408261225bec7",
    "1rvyn/ReDimNet2-B6-Vox2-LM-MLX": "2295167c673d0244ce681ff8db3b676ea26d419f",
}


def split_hf_model_spec(model_spec: str) -> tuple[str, str | None]:
    """Splits an optional `repo@revision` spec and supplies the pinned default revision."""
    raw = model_spec.strip()
    if not raw or raw.startswith(("/", "~", ".")):
        return raw, None
    if "@" in raw:
        repo, rev = raw.split("@", 1)
        return repo.strip(), rev.strip() or None
    return raw, DEFAULT_MLX_MODEL_REVISIONS.get(raw)


def canonical_speaker_model_id(model_spec: str) -> str:
    """Stable speaker-model identity stored in voiceprints; includes any pinned revision."""
    repo, rev = split_hf_model_spec(model_spec)
    if not repo:
        return ""
    if rev:
        return f"{repo}@{rev[:12]}"
    return repo


@dataclass(frozen=True)
class MlxConfig:
    """Models and tuning for the Apple Silicon MLX engines; models are Hugging Face repo ids."""

    vad_model: str = "mlx-community/silero-vad"
    stt_model: str = "nvidia/nemotron-speech-streaming-en-0.6b"
    stt_final_model: str = "mlx-community/cohere-transcribe-2.0-nano-8bit"
    llm_model: str = "mlx-community/Qwen3.6-35B-A3B-4bit"
    tts_model: str = "mlx-community/pocket-tts"
    speaker_model: str = "1rvyn/ReDimNet2-B6-Vox2-LM-MLX"
    default_voice: str = "eponine"
    stt_delay_ms: int = 160
    tts_streaming_interval: float = 0.25

    @classmethod
    def from_env(cls) -> "MlxConfig":
        """Creates the MLX settings from `MOBIMUX_VOICE_*` variables, defaulting unset ones."""
        d = cls()
        return cls(
            vad_model=_env("MOBIMUX_VOICE_VAD_MODEL", d.vad_model),
            stt_model=_env("MOBIMUX_VOICE_STT_MODEL", d.stt_model),
            stt_final_model=_env_optional("MOBIMUX_VOICE_STT_FINAL_MODEL", d.stt_final_model),
            llm_model=_env("MOBIMUX_VOICE_LLM_MODEL", d.llm_model),
            tts_model=_env("MOBIMUX_VOICE_TTS_MODEL", d.tts_model),
            speaker_model=_env_optional("MOBIMUX_VOICE_SPEAKER_MODEL", d.speaker_model),
            default_voice=_env("MOBIMUX_VOICE_DEFAULT_VOICE", d.default_voice).lower(),
            stt_delay_ms=int(_env("MOBIMUX_VOICE_STT_DELAY_MS", str(d.stt_delay_ms))),
            tts_streaming_interval=float(
                _env("MOBIMUX_VOICE_TTS_STREAMING_INTERVAL", str(d.tts_streaming_interval))
            ),
        )

    def models(self) -> dict[str, str]:
        """Gets the model names by role, as `/health` reports them."""
        out = {"vad": self.vad_model, "stt": self.stt_model}
        if self.stt_final_model:
            out["stt_final"] = self.stt_final_model
        out["llm"] = self.llm_model
        out["tts"] = self.tts_model
        return out


@dataclass(frozen=True)
class CudaConfig:
    """Models and tuning for the Linux engines: VAD and STT on the CPU, Kokoro TTS on an NVIDIA
    GPU with the CPU as fallback, and the concierge LLM in a llama.cpp server.

    Models are file or folder names under `models_dir`, in its `vad`, `stt`, `tts` and `speaker`
    folders.
    The LLM is the llama.cpp server's own, and the engines report the model it says it serves.

    `llm_key` is the llama.cpp server's API key, read from the file `MOBIMUX_VOICE_LLM_KEY_FILE`
    names, so that only this daemon can use the server.

    Kokoro's GPU working memory grows with the length of each synthesis run. Measured on a 4 GiB
    GTX 1650 (fp32 model, cuDNN "DEFAULT" algorithms, seven mixed prose and digit runs in a row),
    runs of at most 120 phonemes need a 580 MiB arena, 150 need 620 MiB, 180 need 700 MiB, and 220
    do not fit in 860 MiB. Text is split into runs of at most `tts_max_phonemes`, and the default
    `tts_gpu_mem_mb` leaves room for a 180-phoneme run.
    """

    models_dir: str = "/app/models"
    vad_model: str = "silero_vad_v5.onnx"
    stt_model: str = "sherpa-onnx-nemo-streaming-fast-conformer-transducer-en-80ms-int8"
    stt_final_model: str = "sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-non-streaming"
    llm_url: str = "http://mobimux-llm:8080"
    llm_key: str | None = field(default=None, repr=False)
    tts_model: str = "kokoro-v1.0.onnx"
    speaker_model: str = "wespeaker_en_voxceleb_resnet34.onnx"
    default_voice: str = "af_heart"
    stt_threads: int = 4
    tts_gpu_mem_mb: int = 720
    tts_max_phonemes: int = 150
    tts_cpu_threads: int = 8

    @classmethod
    def from_env(cls) -> "CudaConfig":
        """Creates the Linux settings from `MOBIMUX_VOICE_*` variables, defaulting unset ones."""
        d = cls()
        return cls(
            models_dir=_env("MOBIMUX_VOICE_MODELS_DIR", d.models_dir),
            vad_model=_env("MOBIMUX_VOICE_VAD_MODEL", d.vad_model),
            stt_model=_env("MOBIMUX_VOICE_STT_MODEL", d.stt_model),
            stt_final_model=_env("MOBIMUX_VOICE_STT_FINAL_MODEL", d.stt_final_model),
            llm_url=_env("MOBIMUX_VOICE_LLM_URL", d.llm_url).rstrip("/"),
            llm_key=_read_secret_file("MOBIMUX_VOICE_LLM_KEY_FILE"),
            tts_model=_env("MOBIMUX_VOICE_TTS_MODEL", d.tts_model),
            speaker_model=_env("MOBIMUX_VOICE_SPEAKER_MODEL", d.speaker_model),
            default_voice=_env("MOBIMUX_VOICE_DEFAULT_VOICE", d.default_voice).lower(),
            stt_threads=_env_int("MOBIMUX_VOICE_STT_THREADS", d.stt_threads, 1, 64),
            tts_gpu_mem_mb=_env_int("MOBIMUX_VOICE_TTS_GPU_MEM_MB", d.tts_gpu_mem_mb, 64, 65536),
            # Kokoro takes at most 510 phonemes in one pass.
            tts_max_phonemes=_env_int("MOBIMUX_VOICE_TTS_MAX_PHONEMES", d.tts_max_phonemes, 20, 510),
            tts_cpu_threads=_env_int("MOBIMUX_VOICE_TTS_CPU_THREADS", d.tts_cpu_threads, 1, 64),
        )

    def models(self) -> dict[str, str]:
        """Gets the names of the models the daemon loads itself, by role, as `/health` reports them;
        the engines' status names the model llama.cpp serves."""
        return {
            "vad": self.vad_model,
            "stt": self.stt_model,
            "stt_final": self.stt_final_model,
            "tts": self.tts_model,
        }


EngineConfig = MlxConfig | CudaConfig


def _platform_engine_config() -> EngineConfig:
    return MlxConfig() if sys.platform == "darwin" else CudaConfig()


@dataclass(frozen=True)
class VoiceConfig:
    """Daemon settings: where it listens, its bearer token, its log, and its engines' settings.

    Attributes:
        engine: The settings of this platform's engines. Default: `MlxConfig` on macOS,
            `CudaConfig` elsewhere.
    """

    host: str = DEFAULT_HOST
    port: int = DEFAULT_PORT
    token: str | None = field(default=None, repr=False)
    log_file: str | None = None
    engine: EngineConfig = field(default_factory=_platform_engine_config)

    @classmethod
    def from_env(cls) -> "VoiceConfig":
        """Creates the daemon settings from `MOBIMUX_VOICE_*` variables.

        Host `0.0.0.0` is allowed only inside a container, with a token, and with
        `MOBIMUX_VOICE_ALLOW_CONTAINER_BIND=1`, for a container whose port is published on the
        host's loopback only.

        Raises:
            ValueError: If the host is not loopback (or an allowed container bind), a number is
                out of range, or a secret file is empty.
        """
        host = _env("MOBIMUX_VOICE_HOST", DEFAULT_HOST)
        token = _read_token_env()
        if not is_loopback_host(host):
            allow_container = os.environ.get("MOBIMUX_VOICE_ALLOW_CONTAINER_BIND", "").strip() == "1"
            if not (host == "0.0.0.0" and allow_container and _in_container() and token):
                raise ValueError(
                    f"refusing to bind mobimux-voice to non-loopback host {host!r}; it is "
                    "loopback-only, except 0.0.0.0 inside a container with a token and "
                    "MOBIMUX_VOICE_ALLOW_CONTAINER_BIND=1"
                )
        port = _env_int("MOBIMUX_VOICE_PORT", DEFAULT_PORT, 1, 65535)
        return cls(
            host=host,
            port=port,
            token=token,
            log_file=os.environ.get("MOBIMUX_VOICE_LOG_FILE", "").strip() or None,
            engine=MlxConfig.from_env() if sys.platform == "darwin" else CudaConfig.from_env(),
        )
