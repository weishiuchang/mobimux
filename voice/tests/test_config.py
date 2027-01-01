"""Tests for the daemon's settings: platform choice, Linux tuning, secrets and where it may bind."""

from __future__ import annotations

from pathlib import Path
import sys

import pytest

from mobimux_voice import config
from mobimux_voice.config import CudaConfig, MlxConfig, VoiceConfig

_ENV = (
    "MOBIMUX_VOICE_HOST",
    "MOBIMUX_VOICE_PORT",
    "MOBIMUX_VOICE_TOKEN",
    "MOBIMUX_VOICE_TOKEN_FILE",
    "MOBIMUX_VOICE_ALLOW_CONTAINER_BIND",
    "MOBIMUX_VOICE_LLM_KEY_FILE",
    "MOBIMUX_VOICE_STT_FINAL_MODEL",
    "MOBIMUX_VOICE_SPEAKER_MODEL",
)


@pytest.fixture(autouse=True)
def _clean_env(monkeypatch: pytest.MonkeyPatch) -> None:
    for name in _ENV:
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(sys, "platform", "linux")


def test_linux_settings_come_from_the_environment(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    key = tmp_path / "llm-key"
    key.write_text("k3y\n")
    monkeypatch.setenv("MOBIMUX_VOICE_TTS_MAX_PHONEMES", "120")
    monkeypatch.setenv("MOBIMUX_VOICE_TTS_GPU_MEM_MB", "600")
    monkeypatch.setenv("MOBIMUX_VOICE_LLM_URL", "http://llm:8080/")
    monkeypatch.setenv("MOBIMUX_VOICE_LLM_KEY_FILE", str(key))
    monkeypatch.setenv("MOBIMUX_VOICE_DEFAULT_VOICE", "BF_EMMA")
    monkeypatch.setenv("MOBIMUX_VOICE_SPEAKER_MODEL", "custom-speaker.onnx")

    cfg = VoiceConfig.from_env()

    assert isinstance(cfg.engine, CudaConfig)
    assert cfg.engine.tts_max_phonemes == 120
    assert cfg.engine.tts_gpu_mem_mb == 600
    assert cfg.engine.llm_url == "http://llm:8080"
    assert cfg.engine.llm_key == "k3y"
    assert cfg.engine.default_voice == "bf_emma"
    assert cfg.engine.speaker_model == "custom-speaker.onnx"
    assert cfg.engine.models()["tts"] == "kokoro-v1.0.onnx"


@pytest.mark.parametrize(
    ("name", "value"),
    [
        ("MOBIMUX_VOICE_TTS_MAX_PHONEMES", "0"),
        ("MOBIMUX_VOICE_TTS_MAX_PHONEMES", "511"),
        ("MOBIMUX_VOICE_TTS_GPU_MEM_MB", "-1"),
        ("MOBIMUX_VOICE_TTS_CPU_THREADS", "0"),
        ("MOBIMUX_VOICE_STT_THREADS", "0"),
        ("MOBIMUX_VOICE_PORT", "70000"),
    ],
)
def test_out_of_range_numbers_are_refused(monkeypatch: pytest.MonkeyPatch, name: str, value: str) -> None:
    monkeypatch.setenv(name, value)
    with pytest.raises(ValueError, match=name):
        VoiceConfig.from_env()


def test_an_empty_secret_file_is_refused(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    empty = tmp_path / "llm-key"
    empty.write_text("\n")
    monkeypatch.setenv("MOBIMUX_VOICE_LLM_KEY_FILE", str(empty))
    with pytest.raises(ValueError, match="empty"):
        VoiceConfig.from_env()


def test_secrets_stay_out_of_the_settings_repr() -> None:
    cfg = VoiceConfig(token="t0ken", engine=CudaConfig(llm_key="k3y"))
    assert "t0ken" not in repr(cfg) and "k3y" not in repr(cfg)


def test_binding_all_addresses_needs_a_container_a_token_and_the_opt_in(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(config, "_in_container", lambda: True)
    monkeypatch.setenv("MOBIMUX_VOICE_HOST", "0.0.0.0")
    monkeypatch.setenv("MOBIMUX_VOICE_TOKEN", "t0ken")
    with pytest.raises(ValueError):
        VoiceConfig.from_env()

    monkeypatch.setenv("MOBIMUX_VOICE_ALLOW_CONTAINER_BIND", "1")
    assert VoiceConfig.from_env().host == "0.0.0.0"

    monkeypatch.delenv("MOBIMUX_VOICE_TOKEN")
    with pytest.raises(ValueError):
        VoiceConfig.from_env()

    monkeypatch.setenv("MOBIMUX_VOICE_TOKEN", "t0ken")
    monkeypatch.setattr(config, "_in_container", lambda: False)
    with pytest.raises(ValueError):
        VoiceConfig.from_env()

    monkeypatch.setattr(config, "_in_container", lambda: True)
    monkeypatch.setenv("MOBIMUX_VOICE_HOST", "192.168.1.5")
    with pytest.raises(ValueError):
        VoiceConfig.from_env()


def test_speaker_model_defaults_follow_the_platform() -> None:
    mlx_cfg = MlxConfig()
    assert mlx_cfg.speaker_model == "1rvyn/ReDimNet2-B6-Vox2-LM-MLX"
    assert mlx_cfg.stt_final_model == "mlx-community/cohere-transcribe-2.0-nano-8bit"
    assert mlx_cfg.llm_model == "mlx-community/Qwen3.6-35B-A3B-4bit"
    assert mlx_cfg.models()["stt_final"] == "mlx-community/cohere-transcribe-2.0-nano-8bit"
    assert CudaConfig().speaker_model == "wespeaker_en_voxceleb_resnet34.onnx"


def test_loopback_binds_need_no_opt_in() -> None:
    assert VoiceConfig.from_env().host == "127.0.0.1"


def test_engine_settings_follow_the_platform(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(sys, "platform", "darwin")
    assert isinstance(VoiceConfig().engine, MlxConfig)
    monkeypatch.setenv("MOBIMUX_VOICE_SPEAKER_MODEL", "custom/speaker-mlx")
    monkeypatch.setenv("MOBIMUX_VOICE_STT_FINAL_MODEL", "")
    cfg = VoiceConfig.from_env().engine
    assert isinstance(cfg, MlxConfig)
    assert cfg.speaker_model == "custom/speaker-mlx"
    assert cfg.stt_final_model == ""
    assert "stt_final" not in cfg.models()
    monkeypatch.setattr(sys, "platform", "linux")
    assert isinstance(VoiceConfig().engine, CudaConfig)


def test_default_mlx_models_pin_revisions_and_canonical_speaker_id() -> None:
    cfg = MlxConfig()
    for role_model in (
        cfg.vad_model,
        cfg.stt_model,
        cfg.stt_final_model,
        cfg.llm_model,
        cfg.tts_model,
        cfg.speaker_model,
    ):
        repo, rev = config.split_hf_model_spec(role_model)
        assert repo == role_model
        assert rev is not None and len(rev) == 40

    assert config.split_hf_model_spec("org/repo@deadbeef1234") == ("org/repo", "deadbeef1234")
    assert config.split_hf_model_spec("/tmp/local-model") == ("/tmp/local-model", None)
    assert config.canonical_speaker_model_id(cfg.speaker_model).startswith(
        f"{cfg.speaker_model}@"
    )
    assert config.canonical_speaker_model_id("custom/speaker") == "custom/speaker"
    assert config.canonical_speaker_model_id("") == ""

