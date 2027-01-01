#!/usr/bin/env bash
# Installer for mobimux's optional local voice concierge on Linux with an NVIDIA GPU.
#
# Runs two containers in the compose project "mobimux-voice": the official llama.cpp CUDA server
# for the concierge LLM (no published port, and it answers only requests with the key that the
# voice daemon holds), and the voice daemon, run from this checkout, for voice detection, speech to
# text and speech synthesis (published on loopback only). Everything else (venv, models, CUDA
# kernel caches, token, LLM key, compose file) stays inside $MOBIMUX_VOICE_ROOT, by default
# ~/.local/share/mobimux-voice. Run it again to upgrade: models already present with the right
# checksum are kept, and so are the token and key.
#
# Needs Docker with the compose plugin, an NVIDIA driver with the NVIDIA Container Toolkit, curl,
# sha256sum, python3, and tar with bzip2. The settings fit a 4 GiB GPU.
#
# Uninstall cleanly:
#   docker compose -p mobimux-voice down
#   rm -rf ~/.local/share/mobimux-voice

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VOICE_ROOT="${MOBIMUX_VOICE_ROOT:-$HOME/.local/share/mobimux-voice}"
PORT="${MOBIMUX_VOICE_PORT:-7878}"
DEFAULT_VOICE="${MOBIMUX_VOICE_DEFAULT_VOICE:-af_heart}"
# Images pinned by digest: the daemon runs, and its venv is built, in exactly the image tested, and
# the LLM server's flags and GPU memory use are those measured. Raise a pin deliberately.
PYTHON_IMAGE="python:3.12-slim@sha256:5b5fe805d367f8f5a359ded6ab2652b7f9a206453ee6ee789c0045ba6ec15016"
LLM_IMAGE="ghcr.io/ggml-org/llama.cpp:server-cuda-b13449@sha256:f332d5c5c4e4372fdd5c9fa44e8de2f8fc26a238e0ac6129c4d1080a8cfeccc4"
UV_IMAGE="ghcr.io/astral-sh/uv:0.14.0@sha256:63f073253f2826c7776cfd6072c08003422c4ada0ed87c7edc734ad2358f2c7f"
COMPOSE_FILE="$VOICE_ROOT/compose.yml"
TOKEN_FILE="$VOICE_ROOT/token"
LLM_KEY_FILE="$VOICE_ROOT/llm-key"
USER_ID="$(id -u)"
GROUP_ID="$(id -g)"

# Model files, from their publishers' releases, with the checksums those publishers list.
# Override per host with MOBIMUX_VOICE_LLM_MODEL (+ optional MOBIMUX_VOICE_LLM_URL and
# MOBIMUX_VOICE_LLM_SHA256, or place the GGUF in $VOICE_ROOT/models/llm/), MOBIMUX_VOICE_LLM_CTX_SIZE,
# MOBIMUX_VOICE_VAD_MODEL, MOBIMUX_VOICE_STT_MODEL, MOBIMUX_VOICE_STT_FINAL_MODEL,
# MOBIMUX_VOICE_TTS_MODEL, and MOBIMUX_VOICE_SPEAKER_MODEL.
DEFAULT_VAD_NAME="silero_vad_v5.onnx"
VAD_NAME="${MOBIMUX_VOICE_VAD_MODEL:-$DEFAULT_VAD_NAME}"
VAD_URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad_v5.onnx"
VAD_SHA256="6b99cbfd39246b6706f98ec13c7c50c6b299181f2474fa05cbc8046acc274396"
DEFAULT_STT_NAME="sherpa-onnx-nemo-streaming-fast-conformer-transducer-en-80ms-int8"
STT_NAME="${MOBIMUX_VOICE_STT_MODEL:-$DEFAULT_STT_NAME}"
STT_URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/$DEFAULT_STT_NAME.tar.bz2"
STT_SHA256="7bd33a914e93370a1ba9c2066d9e841bdcad8613fa2a00537c1ae15d851a14d8"
STT_ENCODER_SHA256="8b982c67b45e3b735d3fee49a4fea525b3149b450ba437f4c8a933f4aa6744c0"
# Hears each finished sentence again, more accurately.
DEFAULT_STT_FINAL_NAME="sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-non-streaming"
STT_FINAL_NAME="${MOBIMUX_VOICE_STT_FINAL_MODEL:-$DEFAULT_STT_FINAL_NAME}"
STT_FINAL_URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/$DEFAULT_STT_FINAL_NAME.tar.bz2"
STT_FINAL_SHA256="b27b56caa981ab573c6768ba1fb54a00775b34634ac69d8950059f0b3f790eeb"
STT_FINAL_ENCODER_SHA256="f1cf4caab697aaa20988a590f8c85f9ad9f45858f5f80a5715e1aed758198523"
DEFAULT_LLM_NAME="Qwen3-4B-Instruct-2507-Q4_K_M.gguf"
LLM_NAME="${MOBIMUX_VOICE_LLM_MODEL:-$DEFAULT_LLM_NAME}"
LLM_URL="${MOBIMUX_VOICE_LLM_URL:-}"
LLM_SHA256="${MOBIMUX_VOICE_LLM_SHA256:-}"
if [ "$LLM_NAME" = "$DEFAULT_LLM_NAME" ] && [ -z "$LLM_URL" ]; then
  LLM_URL="https://huggingface.co/unsloth/Qwen3-4B-Instruct-2507-GGUF/resolve/main/$DEFAULT_LLM_NAME"
  LLM_SHA256="3605803b982cb64aead44f6c1b2ae36e3acdb41d8e46c8a94c6533bc4c67e597"
fi
LLM_CTX_SIZE="${MOBIMUX_VOICE_LLM_CTX_SIZE:-2048}"
# kokoro-onnx's v1.1 export of Kokoro v1.0, which also reports when each phoneme is spoken.
DEFAULT_TTS_NAME="kokoro-v1.0.onnx"
TTS_NAME="${MOBIMUX_VOICE_TTS_MODEL:-$DEFAULT_TTS_NAME}"
TTS_URL="https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.1/kokoro-v1.0.onnx"
TTS_SHA256="beb0d1848dee9a49da392cc3df26958d46cfa35d321edf434f52949153f0df3a"
VOICES_URL="https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.1/voices-v1.0.bin"
VOICES_SHA256="bca610b8308e8d99f32e6fe4197e7ec01679264efed0cac9140fe9c29f1fbf7d"
DEFAULT_SPEAKER_NAME="wespeaker_en_voxceleb_resnet34.onnx"
SPEAKER_MODEL="${MOBIMUX_VOICE_SPEAKER_MODEL:-$DEFAULT_SPEAKER_NAME}"
SPEAKER_URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/wespeaker_en_voxceleb_resnet34.onnx"
SPEAKER_SHA256="6928c40c3b5c695352998c261cb6f2250c4e52a991e324c0f63c2e10fe7c31f8"

safe_model_name() {  # safe_model_name <var_name> <value>
  if [[ ! "$2" =~ ^[A-Za-z0-9._-]+$ || "$2" == "." || "$2" == ".." ]]; then
    echo "$1 must be a plain file or folder name under models/ (got: $2)" >&2
    exit 1
  fi
}
safe_model_name MOBIMUX_VOICE_VAD_MODEL "$VAD_NAME"
safe_model_name MOBIMUX_VOICE_STT_MODEL "$STT_NAME"
safe_model_name MOBIMUX_VOICE_STT_FINAL_MODEL "$STT_FINAL_NAME"
safe_model_name MOBIMUX_VOICE_LLM_MODEL "$LLM_NAME"
safe_model_name MOBIMUX_VOICE_TTS_MODEL "$TTS_NAME"
safe_model_name MOBIMUX_VOICE_SPEAKER_MODEL "$SPEAKER_MODEL"
safe_model_name MOBIMUX_VOICE_DEFAULT_VOICE "$DEFAULT_VOICE"
if [[ ! "$PORT" =~ ^[0-9]+$ ]] || [ "$PORT" -lt 1 ] || [ "$PORT" -gt 65535 ]; then
  echo "MOBIMUX_VOICE_PORT must be an integer from 1 to 65535 (got: $PORT)" >&2
  exit 1
fi
if [[ ! "$LLM_CTX_SIZE" =~ ^[0-9]+$ ]] || [ "$LLM_CTX_SIZE" -lt 1024 ] || [ "$LLM_CTX_SIZE" -gt 65536 ]; then
  echo "MOBIMUX_VOICE_LLM_CTX_SIZE must be an integer from 1024 to 65536 (got: $LLM_CTX_SIZE)" >&2
  exit 1
fi
for p in "$VOICE_ROOT" "$SCRIPT_DIR"; do
  if [[ "$p" == *$'\n'* || "$p" == *$'\r'* ]]; then
    echo "Install path cannot contain newline characters." >&2
    exit 1
  fi
done
yaml_quote() {  # JSON string literals are valid YAML 1.2 double-quoted scalars.
  python3 -c 'import json, sys; print(json.dumps(sys.argv[1]))' "$1"
}

for tool in docker curl sha256sum python3 tar; do
  if ! command -v "$tool" >/dev/null; then
    echo "$tool is required." >&2
    exit 1
  fi
done
if ! docker compose version >/dev/null 2>&1; then
  echo "Docker's compose plugin is required." >&2
  exit 1
fi

for name in mobimux-llm mobimux-voice; do
  project="$(docker container inspect --format '{{index .Config.Labels "com.docker.compose.project"}}' "$name" 2>/dev/null || true)"
  if docker container inspect "$name" >/dev/null 2>&1 && [ "$project" != "mobimux-voice" ]; then
    echo "A container named $name already exists outside this installer's compose project" \
      "(project: ${project:-none}). Remove it (and its compose service) first." >&2
    exit 1
  fi
done

has_sha256() {  # has_sha256 <file> <sha256>
  [ -f "$1" ] && echo "$2  $1" | sha256sum --check --status -
}

fetch() {  # fetch <url> <dest> <sha256>
  if has_sha256 "$2" "$3"; then
    echo "  -> $(basename "$2") (already present)"
    return
  fi
  echo "  -> $(basename "$2")"
  curl --fail --location --retry 3 --output "$2.part" "$1"
  if ! has_sha256 "$2.part" "$3"; then
    rm -f "$2.part"
    echo "Checksum mismatch for $1" >&2
    exit 1
  fi
  mv "$2.part" "$2"
}

fetch_stt() {  # fetch_stt <name> <url> <sha256> <file that proves it is there> <its sha256>
  local folder="$VOICE_ROOT/models/stt/$1" unpack
  if has_sha256 "$folder/$4" "$5"; then
    echo "  -> $1 (already present)"
    return
  fi
  fetch "$2" "$folder.tar.bz2" "$3"
  # Unpacked beside the model and moved into place whole, so a cut-short unpack is redone.
  unpack="$(mktemp -d "$VOICE_ROOT/models/stt/.unpack.XXXXXX")"
  tar -xjf "$folder.tar.bz2" -C "$unpack"
  rm -rf "${folder:?}"
  mv "$unpack/$1" "$folder"
  rm -rf "$unpack" "$folder.tar.bz2"
}

cleanup_voice_root() {
  find "$VOICE_ROOT/models/vad" -mindepth 1 -maxdepth 1 ! -name "$VAD_NAME" -exec rm -rf -- {} +
  find "$VOICE_ROOT/models/stt" -mindepth 1 -maxdepth 1 ! -name "$STT_NAME" ! -name "$STT_FINAL_NAME" -exec rm -rf -- {} +
  find "$VOICE_ROOT/models/llm" -mindepth 1 -maxdepth 1 ! -name "$LLM_NAME" -exec rm -rf -- {} +
  find "$VOICE_ROOT/models/tts" -mindepth 1 -maxdepth 1 ! -name "$TTS_NAME" ! -name voices-v1.0.bin -exec rm -rf -- {} +
  find "$VOICE_ROOT/models/speaker" -mindepth 1 -maxdepth 1 ! -name "$SPEAKER_MODEL" -exec rm -rf -- {} +
  find "$VOICE_ROOT/cuda-cache" -mindepth 1 -maxdepth 1 ! -name llm ! -name voice -exec rm -rf -- {} +
  find "$VOICE_ROOT" -mindepth 1 -maxdepth 1 \( -name 'venv.pip-*' -o -name 'mobimux_voice.*' \) -exec rm -rf -- {} +
}

mkdir -p "$VOICE_ROOT"/models/{vad,stt,llm,tts,speaker} "$VOICE_ROOT"/cuda-cache/{llm,voice}

# Generate the loopback bearer token mobimux sends the daemon, and the key the daemon sends the
# LLM server, once each, and keep them across upgrades, readable by this user only.
for secret in "$TOKEN_FILE" "$LLM_KEY_FILE"; do
  if [ ! -s "$secret" ]; then
    (umask 077 && python3 -c 'import secrets; print(secrets.token_hex(32))' > "$secret")
  fi
  chmod 600 "$secret"
done

echo "==> Downloading the models into $VOICE_ROOT/models"
if [ "$VAD_NAME" = "$DEFAULT_VAD_NAME" ]; then
  fetch "$VAD_URL" "$VOICE_ROOT/models/vad/$VAD_NAME" "$VAD_SHA256"
elif [ ! -f "$VOICE_ROOT/models/vad/$VAD_NAME" ]; then
  echo "Custom VAD model not found at $VOICE_ROOT/models/vad/$VAD_NAME" >&2
  exit 1
fi
if [ "$STT_NAME" = "$DEFAULT_STT_NAME" ]; then
  fetch_stt "$STT_NAME" "$STT_URL" "$STT_SHA256" encoder.int8.onnx "$STT_ENCODER_SHA256"
elif [ ! -d "$VOICE_ROOT/models/stt/$STT_NAME" ]; then
  echo "Custom STT model folder not found at $VOICE_ROOT/models/stt/$STT_NAME" >&2
  exit 1
fi
if [ "$STT_FINAL_NAME" = "$DEFAULT_STT_FINAL_NAME" ]; then
  fetch_stt "$STT_FINAL_NAME" "$STT_FINAL_URL" "$STT_FINAL_SHA256" encoder.int8.weights "$STT_FINAL_ENCODER_SHA256"
elif [ ! -d "$VOICE_ROOT/models/stt/$STT_FINAL_NAME" ]; then
  echo "Custom final STT model folder not found at $VOICE_ROOT/models/stt/$STT_FINAL_NAME" >&2
  exit 1
fi
if [ -n "$LLM_URL" ]; then
  if [ -z "$LLM_SHA256" ]; then
    echo "MOBIMUX_VOICE_LLM_SHA256 is required when MOBIMUX_VOICE_LLM_URL is set." >&2
    exit 1
  fi
  fetch "$LLM_URL" "$VOICE_ROOT/models/llm/$LLM_NAME" "$LLM_SHA256"
elif [ ! -f "$VOICE_ROOT/models/llm/$LLM_NAME" ]; then
  echo "Custom LLM GGUF not found at $VOICE_ROOT/models/llm/$LLM_NAME (place it there or set MOBIMUX_VOICE_LLM_URL + MOBIMUX_VOICE_LLM_SHA256)." >&2
  exit 1
else
  echo "  -> $LLM_NAME (custom local file)"
fi
if [ "$TTS_NAME" = "$DEFAULT_TTS_NAME" ]; then
  fetch "$TTS_URL" "$VOICE_ROOT/models/tts/$TTS_NAME" "$TTS_SHA256"
  fetch "$VOICES_URL" "$VOICE_ROOT/models/tts/voices-v1.0.bin" "$VOICES_SHA256"
elif [ ! -f "$VOICE_ROOT/models/tts/$TTS_NAME" ]; then
  echo "Custom TTS model not found at $VOICE_ROOT/models/tts/$TTS_NAME" >&2
  exit 1
fi
if [ "$SPEAKER_MODEL" = "$DEFAULT_SPEAKER_NAME" ]; then
  fetch "$SPEAKER_URL" "$VOICE_ROOT/models/speaker/$SPEAKER_MODEL" "$SPEAKER_SHA256"
elif [ ! -f "$VOICE_ROOT/models/speaker/$SPEAKER_MODEL" ]; then
  echo "Custom speaker model not found at $VOICE_ROOT/models/speaker/$SPEAKER_MODEL" >&2
  exit 1
fi

echo "==> Removing stale models and installer leftovers"
cleanup_voice_root

echo "==> Installing mobimux-voice into $VOICE_ROOT/venv (inside $PYTHON_IMAGE)"
# The venv is built from uv.lock in the image the daemon runs in, at the paths it runs from: the
# install root at /app and this checkout at /src, installed editable so the daemon runs this
# checkout. uv, not pip: the lock keeps the CPU onnxruntime that kokoro-onnx asks for from
# overwriting onnxruntime-gpu, and pins the CUDA libraries the GPU memory cap was measured with.
# Bytecode is compiled now, because the daemon's mounts are read-only and it cannot save its own.
UV_DIR="$(mktemp -d)"
uv_container=""
trap 'rm -rf "$UV_DIR"; [ -z "$uv_container" ] || docker rm -f "$uv_container" >/dev/null 2>&1' EXIT
uv_container="$(docker create "$UV_IMAGE")"
docker cp --quiet "$uv_container:/uv" "$UV_DIR/uv"
docker rm "$uv_container" >/dev/null
uv_container=""
docker run --rm --user "$USER_ID:$GROUP_ID" -e HOME=/tmp -e UV_CACHE_DIR=/tmp/uv-cache \
  -e UV_PROJECT_ENVIRONMENT=/app/venv -e UV_PYTHON_DOWNLOADS=never \
  -v "$VOICE_ROOT:/app" -v "$SCRIPT_DIR:/src:ro" -v "$UV_DIR:/uv-bin:ro" "$PYTHON_IMAGE" \
  /uv-bin/uv sync --quiet --frozen --compile-bytecode --extra dev --project /src \
  --python /usr/local/bin/python3

echo "==> Writing $COMPOSE_FILE"
Q_LLM_MODELS="$(yaml_quote "$VOICE_ROOT/models/llm")"
Q_LLM_KEY="$(yaml_quote "$LLM_KEY_FILE")"
Q_LLM_CACHE="$(yaml_quote "$VOICE_ROOT/cuda-cache/llm")"
Q_VOICE_ROOT="$(yaml_quote "$VOICE_ROOT")"
Q_SCRIPT_DIR="$(yaml_quote "$SCRIPT_DIR")"
Q_VOICE_CACHE="$(yaml_quote "$VOICE_ROOT/cuda-cache/voice")"
cat > "$COMPOSE_FILE" <<COMPOSE
# Written by mobimux's voice/install-linux.sh; run it again rather than editing this file.
name: mobimux-voice
services:
  llm:
    image: $LLM_IMAGE
    container_name: mobimux-llm
    restart: always
    logging:
      driver: local
    # Runs as the installing user and keeps NVIDIA's compiled kernels, so restarts take seconds.
    user: "$USER_ID:$GROUP_ID"
    environment:
      - HOME=/tmp
      - CUDA_CACHE_PATH=/cuda-cache
      - CUDA_CACHE_MAXSIZE=2147483648
    volumes:
      - type: bind
        source: $Q_LLM_MODELS
        target: /models
        read_only: true
      - type: bind
        source: $Q_LLM_KEY
        target: /llm-key
        read_only: true
      - type: bind
        source: $Q_LLM_CACHE
        target: /cuda-cache
    # No published port, but the host and other containers can still reach its bridge address, so
    # it answers only requests with the daemon's key, and offers no chat page or slot list. Cache
    # reuse keeps the conversation it has already read when the oldest turn drops off the front.
    # Flash attention fixes its GPU memory at load: without it, a long prompt grows it while the
    # GPU is shared with speech synthesis, and a failed allocation aborts the server. With the
    # 8-bit KV cache it also leaves ~200 MiB more free, and reads and writes faster on this GPU.
    command:
      [
        "--model", "/models/$LLM_NAME", "--host", "0.0.0.0", "--port", "8080",
        "--api-key-file", "/llm-key", "--no-ui", "--no-slots", "--cache-reuse", "256",
        "--cache-ram", "512", "--n-gpu-layers", "99", "--ctx-size", "$LLM_CTX_SIZE", "--batch-size", "512",
        "--ubatch-size", "256", "--flash-attn", "on", "--cache-type-k", "q8_0",
        "--cache-type-v", "q8_0", "--fit", "off", "--parallel", "1"
      ]
    deploy:
      resources:
        reservations:
          devices:
            - driver: nvidia
              count: 1
              capabilities: [gpu]
  voice:
    image: $PYTHON_IMAGE
    container_name: mobimux-voice
    restart: always
    logging:
      driver: local
    # Runs as the installing user, who owns the 0600 token and key.
    user: "$USER_ID:$GROUP_ID"
    depends_on:
      - llm
    ports:
      - "127.0.0.1:$PORT:7878"
    working_dir: /app
    environment:
      - HOME=/tmp
      - PYTHONUNBUFFERED=1
      - PYTHONDONTWRITEBYTECODE=1
      - CUDA_CACHE_PATH=/cuda-cache
      - CUDA_CACHE_MAXSIZE=2147483648
      - MOBIMUX_VOICE_HOST=0.0.0.0
      - MOBIMUX_VOICE_ALLOW_CONTAINER_BIND=1
      - MOBIMUX_VOICE_PORT=7878
      - MOBIMUX_VOICE_MODELS_DIR=/app/models
      - "MOBIMUX_VOICE_VAD_MODEL=$VAD_NAME"
      - "MOBIMUX_VOICE_STT_MODEL=$STT_NAME"
      - "MOBIMUX_VOICE_STT_FINAL_MODEL=$STT_FINAL_NAME"
      - "MOBIMUX_VOICE_TTS_MODEL=$TTS_NAME"
      - "MOBIMUX_VOICE_SPEAKER_MODEL=$SPEAKER_MODEL"
      - MOBIMUX_VOICE_LLM_URL=http://mobimux-llm:8080
      - MOBIMUX_VOICE_LLM_KEY_FILE=/app/llm-key
      - "MOBIMUX_VOICE_DEFAULT_VOICE=$DEFAULT_VOICE"
      - MOBIMUX_VOICE_TOKEN_FILE=/app/token
    volumes:
      - type: bind
        source: $Q_VOICE_ROOT
        target: /app
        read_only: true
      - type: bind
        source: $Q_SCRIPT_DIR
        target: /src
        read_only: true
      - type: bind
        source: $Q_VOICE_CACHE
        target: /cuda-cache
    command: ["/app/venv/bin/mobimux-voice"]
    deploy:
      resources:
        reservations:
          devices:
            - driver: nvidia
              count: 1
              capabilities: [gpu]
COMPOSE

echo "==> Starting the containers"
docker compose -f "$COMPOSE_FILE" up -d --force-recreate

health() {  # The token goes to curl on stdin, never on its command line, where ps would show it.
  printf 'header = "Authorization: Bearer %s"\n' "$(cat "$TOKEN_FILE")" |
    curl --silent --fail --config - "http://127.0.0.1:$PORT/health"
}

echo "==> Waiting for the voice models to warm up"
for _ in $(seq 1 90); do
  if health | grep -q '"ready":true'; then
    echo "mobimux-voice is ready on http://127.0.0.1:$PORT"
    echo "Start mobimux with: --voice-url http://127.0.0.1:$PORT --voice-token-file $TOKEN_FILE"
    exit 0
  fi
  sleep 2
done
echo "mobimux-voice did not become ready; see: docker logs mobimux-voice" >&2
exit 1
