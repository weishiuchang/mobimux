#!/usr/bin/env bash
# Self-contained installer for mobimux's optional Apple Silicon MLX voice concierge.
# Everything (Python 3.12, venv, uv cache, HF model weights, token, rotating logs) stays
# inside ~/.local/share/mobimux-voice.
# Uninstall cleanly:
#   launchctl bootout "gui/$(id -u)/mobimux-voice" 2>/dev/null || true
#   rm -f ~/Library/LaunchAgents/mobimux-voice.plist
#   rm -rf ~/.local/share/mobimux-voice

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VOICE_ROOT="${MOBIMUX_VOICE_ROOT:-$HOME/.local/share/mobimux-voice}"
VENV="$VOICE_ROOT/venv"
PLIST="$HOME/Library/LaunchAgents/mobimux-voice.plist"
LOG_FILE="$VOICE_ROOT/logs/mobimux-voice.log"
TOKEN_FILE="$VOICE_ROOT/token"
PORT="${MOBIMUX_VOICE_PORT:-7878}"
DEFAULT_VOICE="${MOBIMUX_VOICE_DEFAULT_VOICE:-eponine}"
VAD_MODEL="${MOBIMUX_VOICE_VAD_MODEL:-mlx-community/silero-vad}"
STT_MODEL="${MOBIMUX_VOICE_STT_MODEL:-nvidia/nemotron-speech-streaming-en-0.6b}"
STT_FINAL_MODEL="${MOBIMUX_VOICE_STT_FINAL_MODEL-mlx-community/cohere-transcribe-2.0-nano-8bit}"
LLM_MODEL="${MOBIMUX_VOICE_LLM_MODEL:-mlx-community/Qwen3.6-35B-A3B-4bit}"
TTS_MODEL="${MOBIMUX_VOICE_TTS_MODEL:-mlx-community/pocket-tts}"
SPEAKER_MODEL="${MOBIMUX_VOICE_SPEAKER_MODEL-1rvyn/ReDimNet2-B6-Vox2-LM-MLX}"

export UV_CACHE_DIR="$VOICE_ROOT/uv-cache"
export UV_PYTHON_INSTALL_DIR="$VOICE_ROOT/python"
export UV_SYSTEM_CERTS=true
export HF_HOME="$VOICE_ROOT/hf-cache"

UV_BIN="$(command -v uv || true)"
if [ -z "$UV_BIN" ] && [ -x /opt/homebrew/bin/uv ]; then
  UV_BIN=/opt/homebrew/bin/uv
fi
if [ -z "$UV_BIN" ]; then
  echo "uv is required (install via Homebrew or https://astral.sh/uv)." >&2
  exit 1
fi

mkdir -p "$VOICE_ROOT" "$VOICE_ROOT/logs" "$UV_CACHE_DIR" "$UV_PYTHON_INSTALL_DIR" "$HF_HOME" "$HOME/Library/LaunchAgents"
trap 'rm -rf "$UV_CACHE_DIR"' EXIT

# Generate a per-install loopback bearer token (0600) once and reuse across upgrades.
if [ ! -s "$TOKEN_FILE" ]; then
  umask 077
  python3 -c 'import secrets; print(secrets.token_hex(32))' > "$TOKEN_FILE"
  chmod 600 "$TOKEN_FILE"
fi

# Build a combined CA bundle (macOS system trust + certifi) so corporate TLS proxies work cleanly.
CA_BUNDLE="$VOICE_ROOT/ca-bundle.pem"
security find-certificate -a -p /Library/Keychains/System.keychain /System/Library/Keychains/SystemRootCertificates.keychain > "$CA_BUNDLE"
export SSL_CERT_FILE="$CA_BUNDLE"
export REQUESTS_CA_BUNDLE="$CA_BUNDLE"

echo "==> Creating isolated Python 3.12 venv under $VENV"
"$UV_BIN" venv --python 3.12 --allow-existing "$VENV"

echo "==> Installing mobimux-voice + MLX dependencies"
"$UV_BIN" pip install --python "$VENV/bin/python" --editable "$SCRIPT_DIR[dev]"
rm -rf "$UV_CACHE_DIR"

echo "==> Pre-downloading the ungated MLX models and speaker model into $HF_HOME"
"$VENV/bin/python" - "$VAD_MODEL" "$STT_MODEL" "$STT_FINAL_MODEL" "$LLM_MODEL" "$TTS_MODEL" "$SPEAKER_MODEL" <<'PY'
from pathlib import Path
import sys
from huggingface_hub import hf_hub_download, snapshot_download
from mobimux_voice.config import split_hf_model_spec

vad, stt, stt_final, llm, tts, speaker = sys.argv[1:7]
for spec, ignore in [
    (vad, None),
    (stt, ["*.nemo", "*.gguf"]),
    (stt_final, None),
    (llm, None),
    (tts, None),
]:
    if not spec or Path(spec).expanduser().exists():
        continue
    repo, rev = split_hf_model_spec(spec)
    print(f"  -> {repo}" + (f"@{rev[:12]}" if rev else ""), flush=True)
    snapshot_download(repo_id=repo, revision=rev, ignore_patterns=ignore)
if speaker and not Path(speaker).expanduser().exists():
    repo, rev = split_hf_model_spec(speaker)
    print(f"  -> {repo}" + (f"@{rev[:12]}" if rev else ""), flush=True)
    hf_hub_download(repo, "model.safetensors", revision=rev)
print("All models downloaded cleanly.")
PY

echo "==> Pruning unused models and old cache revisions"
"$VENV/bin/python" - "$VAD_MODEL" "$STT_MODEL" "$STT_FINAL_MODEL" "$LLM_MODEL" "$TTS_MODEL" "$SPEAKER_MODEL" <<'PY'
import sys
from huggingface_hub import scan_cache_dir
from mobimux_voice.config import split_hf_model_spec

active: dict[str, set[str]] = {}
for spec in sys.argv[1:]:
    if not spec:
        continue
    repo, rev = split_hf_model_spec(spec)
    if not repo or repo.startswith(("/", "~", ".")):
        continue
    revs = active.setdefault(repo, set())
    if rev:
        revs.add(rev)

info = scan_cache_dir()
stale = []
for repo in info.repos:
    revisions = sorted(repo.revisions, key=lambda revision: revision.last_modified)
    if repo.repo_id not in active:
        stale.extend(revisions)
        continue
    pinned = active[repo.repo_id]
    if pinned and any(r.commit_hash in pinned for r in revisions):
        stale.extend(r for r in revisions if r.commit_hash not in pinned)
    elif any(revision.refs for revision in revisions):
        stale.extend(revision for revision in revisions if not revision.refs)
    elif len(revisions) > 1:
        stale.extend(revisions[:-1])
if stale:
    strategy = info.delete_revisions(*(revision.commit_hash for revision in stale))
    freed = strategy.expected_freed_size_str
    strategy.execute()
    print(f"Removed {len(stale)} stale cache revisions; freed {freed}.")
incomplete = list(getattr(info, "incomplete_files", ()))
for item in incomplete:
    item.file_path.unlink(missing_ok=True)
if incomplete:
    print(f"Removed {len(incomplete)} incomplete download file(s).")
PY

if [ -e "$VOICE_ROOT/hf" ] && [ "$VOICE_ROOT/hf" != "$HF_HOME" ]; then
  rm -rf "$VOICE_ROOT/hf"
fi

echo "==> Writing LaunchAgent $PLIST"
PLIST_PATH="$PLIST" \
PLIST_PROGRAM="$VENV/bin/mobimux-voice" \
PLIST_HF_HOME="$HF_HOME" \
PLIST_CA_BUNDLE="$CA_BUNDLE" \
PLIST_PORT="$PORT" \
PLIST_DEFAULT_VOICE="$DEFAULT_VOICE" \
PLIST_VAD_MODEL="$VAD_MODEL" \
PLIST_STT_MODEL="$STT_MODEL" \
PLIST_STT_FINAL_MODEL="$STT_FINAL_MODEL" \
PLIST_LLM_MODEL="$LLM_MODEL" \
PLIST_TTS_MODEL="$TTS_MODEL" \
PLIST_SPEAKER_MODEL="$SPEAKER_MODEL" \
PLIST_TOKEN_FILE="$TOKEN_FILE" \
PLIST_LOG_FILE="$LOG_FILE" \
"$VENV/bin/python" - <<'PY'
import os
from pathlib import Path
import plistlib

payload = {
    "Label": "mobimux-voice",
    "ProgramArguments": [os.environ["PLIST_PROGRAM"]],
    "EnvironmentVariables": {
        "HF_HOME": os.environ["PLIST_HF_HOME"],
        "SSL_CERT_FILE": os.environ["PLIST_CA_BUNDLE"],
        "REQUESTS_CA_BUNDLE": os.environ["PLIST_CA_BUNDLE"],
        "MOBIMUX_VOICE_HOST": "127.0.0.1",
        "MOBIMUX_VOICE_PORT": os.environ["PLIST_PORT"],
        "MOBIMUX_VOICE_DEFAULT_VOICE": os.environ["PLIST_DEFAULT_VOICE"],
        "MOBIMUX_VOICE_VAD_MODEL": os.environ["PLIST_VAD_MODEL"],
        "MOBIMUX_VOICE_STT_MODEL": os.environ["PLIST_STT_MODEL"],
        "MOBIMUX_VOICE_STT_FINAL_MODEL": os.environ["PLIST_STT_FINAL_MODEL"],
        "MOBIMUX_VOICE_LLM_MODEL": os.environ["PLIST_LLM_MODEL"],
        "MOBIMUX_VOICE_TTS_MODEL": os.environ["PLIST_TTS_MODEL"],
        "MOBIMUX_VOICE_SPEAKER_MODEL": os.environ["PLIST_SPEAKER_MODEL"],
        "MOBIMUX_VOICE_TOKEN_FILE": os.environ["PLIST_TOKEN_FILE"],
        "MOBIMUX_VOICE_LOG_FILE": os.environ["PLIST_LOG_FILE"],
    },
    "RunAtLoad": True,
    "KeepAlive": True,
}
target = Path(os.environ["PLIST_PATH"])
tmp = target.with_suffix(".plist.tmp")
with tmp.open("wb") as fh:
    plistlib.dump(payload, fh, fmt=plistlib.FMT_XML, sort_keys=False)
tmp.replace(target)
PY

UID_NUM="$(id -u)"
launchctl bootout "gui/$UID_NUM/mobimux-voice" 2>/dev/null || true
for _ in $(seq 1 30); do
  launchctl print "gui/$UID_NUM/mobimux-voice" >/dev/null 2>&1 || break
  sleep 0.25
done
launchctl bootstrap "gui/$UID_NUM" "$PLIST"
launchctl kickstart -k "gui/$UID_NUM/mobimux-voice"

echo "==> Waiting for http://127.0.0.1:$PORT/health (loading MLX models into memory)..."
for _ in $(seq 1 180); do
  # Pass the Authorization header via curl's stdin config so the token never appears in argv/ps.
  if resp="$(printf 'header = "Authorization: Bearer %s"\n' "$(cat "$TOKEN_FILE")" | curl -fsS -K - "http://127.0.0.1:$PORT/health" 2>/dev/null)"; then
    if echo "$resp" | grep -q '"ready":true\|"ready": true'; then
      echo "READY: $resp"
      exit 0
    fi
  fi
  sleep 1
done

echo "Timed out waiting for mobimux-voice readiness. Check $LOG_FILE" >&2
tail -n 40 "$LOG_FILE" 2>/dev/null >&2 || true
exit 1
