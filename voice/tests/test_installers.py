from __future__ import annotations

from dataclasses import dataclass
import os
from pathlib import Path
import re
import subprocess
import sys
from types import ModuleType

import pytest

VOICE = Path(__file__).resolve().parents[1]
MACOS_INSTALLER = VOICE / "install-macos.sh"
LINUX_INSTALLER = VOICE / "install-linux.sh"
ACTIVE_MODELS = ["vad/model", "stt/model", "stt-final/model", "llm/model", "tts/model", "speaker/model"]


@pytest.mark.parametrize("installer", [MACOS_INSTALLER, LINUX_INSTALLER], ids=lambda path: path.name)
def test_installers_have_valid_bash_syntax(installer: Path) -> None:
    subprocess.run(["bash", "-n", str(installer)], check=True)


def test_linux_llm_flags() -> None:
    installer = LINUX_INSTALLER.read_text()

    assert '"--no-ui"' in installer
    assert '"--no-webui"' not in installer
    assert re.search(r'"--cache-ram",\s*"512"', installer)


def _linux_cleanup_function() -> str:
    match = re.search(
        r"^cleanup_voice_root\(\) \{\n.*?^\}\n",
        LINUX_INSTALLER.read_text(),
        flags=re.MULTILINE | re.DOTALL,
    )
    assert match is not None
    return match.group(0)


def _write_file(root: Path, relative_path: str) -> Path:
    path = root / relative_path
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(relative_path)
    return path


def test_linux_cleanup_removes_stale_files_and_preserves_active_install(tmp_path: Path) -> None:
    root = tmp_path / "voice root"
    stale = [
        "models/vad/stale.onnx",
        "models/vad/vad-active.onnx.part",
        "models/stt/stale-model",
        "models/stt/.unpack.incomplete",
        "models/llm/stale.gguf",
        "models/llm/llm-active.gguf.part",
        "models/tts/stale.onnx",
        "models/tts/voices-v1.0.bin.part",
        "models/speaker/stale.onnx",
        "cuda-cache/legacy",
        "cuda-cache/old-kernel",
        "venv.pip-old",
        "venv.pip-directory",
        "mobimux_voice.old",
        "mobimux_voice.service",
    ]
    for relative_path in stale:
        path = root / relative_path
        if relative_path in {
            "models/stt/stale-model",
            "models/stt/.unpack.incomplete",
            "cuda-cache/legacy",
            "venv.pip-directory",
            "mobimux_voice.old",
        }:
            _write_file(root, f"{relative_path}/contents")
        else:
            _write_file(root, relative_path)

    preserved = [
        "models/vad/vad-active.onnx",
        "models/stt/stt-active/encoder.onnx",
        "models/llm/llm-active.gguf",
        "models/tts/tts-active.onnx",
        "models/tts/voices-v1.0.bin",
        "models/speaker/speaker-active.onnx",
        "cuda-cache/llm/kernel",
        "cuda-cache/voice/kernel",
        "token",
        "llm-key",
        "compose.yml",
        "venv/bin/python",
    ]
    for relative_path in preserved:
        _write_file(root, relative_path)

    env = os.environ.copy()
    env.update(
        {
            "VOICE_ROOT": str(root),
            "VAD_NAME": "vad-active.onnx",
            "STT_NAME": "stt-active",
            "STT_FINAL_NAME": "stt-final-active",
            "LLM_NAME": "llm-active.gguf",
            "TTS_NAME": "tts-active.onnx",
            "SPEAKER_MODEL": "speaker-active.onnx",
        }
    )
    subprocess.run(
        ["bash", "-c", f"set -euo pipefail\n{_linux_cleanup_function()}\ncleanup_voice_root\n"],
        check=True,
        capture_output=True,
        env=env,
        text=True,
    )

    for relative_path in stale:
        assert not (root / relative_path).exists(), relative_path
    for relative_path in preserved:
        assert (root / relative_path).is_file(), relative_path


def _linux_safe_model_name_function() -> str:
    match = re.search(
        r"^safe_model_name\(\) \{.*?\n\}\n",
        LINUX_INSTALLER.read_text(),
        flags=re.MULTILINE | re.DOTALL,
    )
    assert match is not None
    return match.group(0)


@pytest.mark.parametrize("bad_name", [".", "..", "../escape", "sub/dir", ""])
def test_linux_safe_model_name_rejects_dot_and_path_traversal(bad_name: str, tmp_path: Path) -> None:
    stt_dir = tmp_path / "models" / "stt" / "keep-custom"
    stt_dir.mkdir(parents=True)
    marker = stt_dir / "encoder.onnx"
    marker.write_text("active")

    result = subprocess.run(
        [
            "bash",
            "-c",
            (
                f"set -euo pipefail\n"
                f"{_linux_safe_model_name_function()}\n"
                f"{_linux_cleanup_function()}\n"
                f'safe_model_name MOBIMUX_VOICE_STT_MODEL "$1"\n'
                f"cleanup_voice_root\n"
            ),
            "_",
            bad_name,
        ],
        capture_output=True,
        env={
            **os.environ,
            "VOICE_ROOT": str(tmp_path),
            "VAD_NAME": "vad.onnx",
            "STT_NAME": bad_name,
            "STT_FINAL_NAME": "stt-final",
            "LLM_NAME": "llm.gguf",
            "TTS_NAME": "tts.onnx",
            "SPEAKER_MODEL": "spk.onnx",
        },
        text=True,
    )

    assert result.returncode != 0
    assert marker.is_file()


@dataclass(frozen=True)
class FakeCachedRevisionInfo:
    commit_hash: str
    last_modified: int
    refs: frozenset[str] = frozenset()


@dataclass(frozen=True)
class FakeIncompleteFileInfo:
    file_path: Path
    size_on_disk: int = 1024


@dataclass
class FakeCachedRepoInfo:
    repo_id: str
    revisions: tuple[FakeCachedRevisionInfo, ...]


class FakeDeleteStrategy:
    expected_freed_size_str = "128 MiB"

    def __init__(self, cache: FakeCacheInfo, hashes: tuple[str, ...]) -> None:
        self.cache = cache
        self.hashes = hashes

    def execute(self) -> None:
        self.cache.deleted = self.hashes


class FakeCacheInfo:
    def __init__(
        self,
        repos: list[FakeCachedRepoInfo],
        incomplete_files: tuple[FakeIncompleteFileInfo, ...] = (),
    ) -> None:
        self.repos = repos
        self.incomplete_files = frozenset(incomplete_files)
        self.deleted: tuple[str, ...] = ()

    def delete_revisions(self, *revisions: str) -> FakeDeleteStrategy:
        assert all(isinstance(commit_hash, str) for commit_hash in revisions)
        return FakeDeleteStrategy(self, revisions)


def _macos_pruning_snippet() -> str:
    snippets = re.findall(
        r"<<'PY'\n(.*?)^PY$",
        MACOS_INSTALLER.read_text(),
        flags=re.MULTILINE | re.DOTALL,
    )
    return next(snippet for snippet in snippets if "scan_cache_dir" in snippet)


def test_macos_cache_pruning_keeps_active_revisions_and_removes_incomplete_files(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], tmp_path: Path
) -> None:
    incomplete = tmp_path / "partial.incomplete"
    incomplete.write_text("partial bytes")
    repos = [
        FakeCachedRepoInfo(
            "vad/model",
            (
                FakeCachedRevisionInfo("vad-old", 1),
                FakeCachedRevisionInfo("vad-current", 2, frozenset({"main"})),
            ),
        ),
        FakeCachedRepoInfo("stt/model", (FakeCachedRevisionInfo("stt-only", 3),)),
        FakeCachedRepoInfo(
            "stt-final/model",
            (FakeCachedRevisionInfo("stt-final-current", 3, frozenset({"main"})),),
        ),
        FakeCachedRepoInfo(
            "llm/model",
            (
                FakeCachedRevisionInfo("llm-old", 4),
                FakeCachedRevisionInfo("llm-newest", 5),
            ),
        ),
        FakeCachedRepoInfo("tts/model", (FakeCachedRevisionInfo("tts-current", 6, frozenset({"main"})),)),
        FakeCachedRepoInfo(
            "speaker/model",
            (FakeCachedRevisionInfo("speaker-current", 7, frozenset({"main"})),),
        ),
        FakeCachedRepoInfo(
            "unused/model",
            (
                FakeCachedRevisionInfo("unused-old", 8),
                FakeCachedRevisionInfo("unused-current", 9, frozenset({"main"})),
            ),
        ),
    ]
    cache = FakeCacheInfo(repos, incomplete_files=(FakeIncompleteFileInfo(incomplete),))
    huggingface_hub = ModuleType("huggingface_hub")
    huggingface_hub.scan_cache_dir = lambda: cache  # type: ignore[attr-defined]
    monkeypatch.setitem(sys.modules, "huggingface_hub", huggingface_hub)
    monkeypatch.setattr(sys, "argv", ["prune-cache", *ACTIVE_MODELS])

    exec(compile(_macos_pruning_snippet(), str(MACOS_INSTALLER), "exec"), {})

    deleted = set(cache.deleted)
    all_revisions = {revision.commit_hash for repo in repos for revision in repo.revisions}
    assert deleted == {"vad-old", "llm-old", "unused-old", "unused-current"}
    assert all_revisions - deleted == {
        "vad-current",
        "stt-only",
        "stt-final-current",
        "llm-newest",
        "tts-current",
        "speaker-current",
    }
    assert not incomplete.exists()
    out = capsys.readouterr().out
    assert "freed 128 MiB" in out
    assert "1 incomplete download file" in out


def test_macos_cache_pruning_keeps_pinned_revision_over_moved_main(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    pinned_rev = "2295167c673d0244ce681ff8db3b676ea26d419f"
    repos = [
        FakeCachedRepoInfo(
            "1rvyn/ReDimNet2-B6-Vox2-LM-MLX",
            (
                FakeCachedRevisionInfo(pinned_rev, 1),
                FakeCachedRevisionInfo("newer-unpinned-main", 2, frozenset({"main"})),
            ),
        ),
    ]
    cache = FakeCacheInfo(repos)
    huggingface_hub = ModuleType("huggingface_hub")
    huggingface_hub.scan_cache_dir = lambda: cache  # type: ignore[attr-defined]
    monkeypatch.setitem(sys.modules, "huggingface_hub", huggingface_hub)
    monkeypatch.setattr(sys, "argv", ["prune-cache", "1rvyn/ReDimNet2-B6-Vox2-LM-MLX"])

    exec(compile(_macos_pruning_snippet(), str(MACOS_INSTALLER), "exec"), {})

    assert set(cache.deleted) == {"newer-unpinned-main"}


def test_macos_launchagent_plist_escapes_xml_special_characters(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    import plistlib

    snippets = re.findall(
        r"<<'PY'\n(.*?)^PY$",
        MACOS_INSTALLER.read_text(),
        flags=re.MULTILINE | re.DOTALL,
    )
    plist_snippet = next(snippet for snippet in snippets if "plistlib.dump" in snippet)
    target = tmp_path / "mobimux-voice.plist"
    weird_model = "org/model & <tag> \"quote\" 'apos' — café"
    weird_dir = str(tmp_path / "dir & <sub'dir>")
    env_values = {
        "PLIST_PATH": str(target),
        "PLIST_PROGRAM": f"{weird_dir}/bin/mobimux-voice",
        "PLIST_HF_HOME": f"{weird_dir}/hf-cache",
        "PLIST_CA_BUNDLE": f"{weird_dir}/ca.pem",
        "PLIST_PORT": "7878",
        "PLIST_DEFAULT_VOICE": "eponine & <test>",
        "PLIST_VAD_MODEL": weird_model,
        "PLIST_STT_MODEL": "nvidia/nemotron",
        "PLIST_STT_FINAL_MODEL": weird_model,
        "PLIST_LLM_MODEL": weird_model,
        "PLIST_TTS_MODEL": "mlx-community/pocket-tts",
        "PLIST_SPEAKER_MODEL": "",
        "PLIST_TOKEN_FILE": f"{weird_dir}/token",
        "PLIST_LOG_FILE": f"{weird_dir}/voice.log",
    }
    for k, v in env_values.items():
        monkeypatch.setenv(k, v)

    exec(compile(plist_snippet, str(MACOS_INSTALLER), "exec"), {})

    parsed = plistlib.loads(target.read_bytes())
    assert parsed["Label"] == "mobimux-voice"
    assert parsed["ProgramArguments"] == [env_values["PLIST_PROGRAM"]]
    env = parsed["EnvironmentVariables"]
    assert env["MOBIMUX_VOICE_STT_FINAL_MODEL"] == weird_model
    assert env["MOBIMUX_VOICE_DEFAULT_VOICE"] == "eponine & <test>"
    assert env["MOBIMUX_VOICE_SPEAKER_MODEL"] == ""
    assert env["HF_HOME"] == env_values["PLIST_HF_HOME"]

