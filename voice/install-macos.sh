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
LLM_MODEL="${MOBIMUX_VOICE_LLM_MODEL:-mlx-community/Qwen3-4B-Instruct-2507-4bit}"
TTS_MODEL="${MOBIMUX_VOICE_TTS_MODEL:-mlx-community/pocket-tts}"
SPEAKER_MODEL="${MOBIMUX_VOICE_SPEAKER_MODEL:-aufklarer/SpeechBrain-ECAPA-VoxCeleb-20M-MLX}"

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

echo "==> Pre-downloading the 4 core ungated MLX models and speaker model into $HF_HOME"
"$VENV/bin/python" - "$VAD_MODEL" "$STT_MODEL" "$LLM_MODEL" "$TTS_MODEL" "$SPEAKER_MODEL" <<'PY'
import sys
from huggingface_hub import hf_hub_download, snapshot_download

vad, stt, llm, tts, speaker = sys.argv[1:6]
for repo, ignore in [
    (vad, None),
    (stt, ["*.nemo", "*.gguf"]),
    (llm, None),
    (tts, None),
]:
    print(f"  -> {repo}", flush=True)
    snapshot_download(repo_id=repo, ignore_patterns=ignore)
print(f"  -> {speaker}", flush=True)
hf_hub_download(speaker, "model.safetensors")
print("All models downloaded cleanly.")
PY

echo "==> Pruning unused models and old cache revisions"
"$VENV/bin/python" - "$VAD_MODEL" "$STT_MODEL" "$LLM_MODEL" "$TTS_MODEL" "$SPEAKER_MODEL" <<'PY'
import sys
from huggingface_hub import scan_cache_dir

active = set(sys.argv[1:6])
info = scan_cache_dir()
stale = []
for repo in info.repos:
    revisions = sorted(repo.revisions, key=lambda revision: revision.last_modified)
    if repo.repo_id not in active:
        stale.extend(revisions)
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
cat > "$PLIST" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>mobimux-voice</string>
  <key>ProgramArguments</key>
  <array>
    <string>$VENV/bin/mobimux-voice</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>HF_HOME</key>
    <string>$HF_HOME</string>
    <key>SSL_CERT_FILE</key>
    <string>$CA_BUNDLE</string>
    <key>REQUESTS_CA_BUNDLE</key>
    <string>$CA_BUNDLE</string>
    <key>MOBIMUX_VOICE_HOST</key>
    <string>127.0.0.1</string>
    <key>MOBIMUX_VOICE_PORT</key>
    <string>$PORT</string>
    <key>MOBIMUX_VOICE_DEFAULT_VOICE</key>
    <string>$DEFAULT_VOICE</string>
    <key>MOBIMUX_VOICE_VAD_MODEL</key>
    <string>$VAD_MODEL</string>
    <key>MOBIMUX_VOICE_STT_MODEL</key>
    <string>$STT_MODEL</string>
    <key>MOBIMUX_VOICE_LLM_MODEL</key>
    <string>$LLM_MODEL</string>
    <key>MOBIMUX_VOICE_TTS_MODEL</key>
    <string>$TTS_MODEL</string>
    <key>MOBIMUX_VOICE_SPEAKER_MODEL</key>
    <string>$SPEAKER_MODEL</string>
    <key>MOBIMUX_VOICE_TOKEN_FILE</key>
    <string>$TOKEN_FILE</string>
    <key>MOBIMUX_VOICE_LOG_FILE</key>
    <string>$LOG_FILE</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
</dict>
</plist>
PLIST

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
