# mobimux local voice concierge (optional)

Optional companion service for mobimux's Jarvis voice assistant and local Read aloud, on an
Apple Silicon Mac or on a Linux machine with an NVIDIA GPU. It runs local voice models (voice
detection, streaming and second-hearing speech recognition, a local concierge model and speech
synthesis) plus an optional speaker-verification model that loads only when enrollment or
verification needs it. Everything runs on the same machine as mobimux, so Jarvis can listen for a
wake word with almost no GPU work in Standby, you can talk over it to interrupt, and replies and
questions are summarized for your ears. Your voice goes to that machine only, never to a cloud
speech service.

`mobimux` does not require it: without `--voice-url`, per-reply Read aloud uses the browser's own
speech and composer dictation works as usual. If the service stops, Read aloud falls back to the
browser's speech until it is back.

## Install on macOS (Apple Silicon)

Everything (Python 3.12, its virtual environment, models, access token and logs) stays inside
`~/.local/share/mobimux-voice/`:

```bash
voice/install-macos.sh
```

Each run cleans up unused or superseded models, old cache revisions, and the temporary `uv` wheel
cache automatically, keeping the active models and token.

Models (all ungated): `mlx-community/silero-vad`, `nvidia/nemotron-speech-streaming-en-0.6b`,
`mlx-community/cohere-transcribe-2.0-nano-8bit` (second hearing for finished utterances),
`mlx-community/Qwen3.6-35B-A3B-4bit`, `mlx-community/pocket-tts` and
`1rvyn/ReDimNet2-B6-Vox2-LM-MLX`. Speech is English only. The default voice is
`eponine`; the others are `alba`, `fantine`, `cosette` and `azelma` (female) and `marius`,
`javert` and `jean` (male). To use other models or another default voice, set `MOBIMUX_VOICE_VAD_MODEL`,
`MOBIMUX_VOICE_STT_MODEL`, `MOBIMUX_VOICE_STT_FINAL_MODEL` (set empty to disable the second
hearing), `MOBIMUX_VOICE_LLM_MODEL`, `MOBIMUX_VOICE_TTS_MODEL`, `MOBIMUX_VOICE_SPEAKER_MODEL` (set
empty to disable speaker verification) or `MOBIMUX_VOICE_DEFAULT_VOICE` before running the
installer.

To uninstall:

```bash
launchctl bootout "gui/$(id -u)/mobimux-voice" 2>/dev/null || true
rm -f ~/Library/LaunchAgents/mobimux-voice.plist
rm -rf ~/.local/share/mobimux-voice
```

## Install on Linux (NVIDIA GPU)

Needs Docker with its compose plugin, the NVIDIA driver and the NVIDIA Container Toolkit, and a
GPU with 4 GiB of memory or more. The service runs in two containers that restart with Docker;
everything else (models, virtual environment, access token and keys) stays inside
`~/.local/share/mobimux-voice/`, or in `MOBIMUX_VOICE_ROOT` if you set it:

```bash
voice/install-linux.sh
```

The service runs the code in this checkout, so keep the checkout where it is. After pulling a new
version of mobimux, run the installer again to pick it up; it keeps the active downloaded models,
token and LLM key, and automatically removes stale models, partial downloads and old leftovers.

Models: Silero VAD v5, NVIDIA's streaming FastConformer and, to hear each
finished sentence again more accurately, Parakeet unified 0.6B (both English, on the CPU via
sherpa-onnx; Parakeet is under the NVIDIA Open Model License),
Qwen3-4B-Instruct-2507 (Q4_K_M, served by the official `llama.cpp` CUDA image), Kokoro-82M, and
WeSpeaker's ResNet34 speaker-verification model on the CPU (via sherpa-onnx, Apache 2.0). Speech is English only. The
default voice is `af_heart`; the others are `af_bella`, `af_sarah`, `af_nicole`, `af_sky`,
`bf_emma` and `bf_isabella` (female) and `am_michael`, `am_fenrir` and `bm_george` (male). To use different models or settings on a host, set
`MOBIMUX_VOICE_DEFAULT_VOICE`, `MOBIMUX_VOICE_LLM_MODEL` (either a GGUF already placed in
`$MOBIMUX_VOICE_ROOT/models/llm/` or paired with `MOBIMUX_VOICE_LLM_URL` and
`MOBIMUX_VOICE_LLM_SHA256`), `MOBIMUX_VOICE_LLM_CTX_SIZE`, `MOBIMUX_VOICE_VAD_MODEL`,
`MOBIMUX_VOICE_STT_MODEL`, `MOBIMUX_VOICE_STT_FINAL_MODEL`, `MOBIMUX_VOICE_TTS_MODEL` or
`MOBIMUX_VOICE_SPEAKER_MODEL` before running the installer.

Limitations you may notice:

- Speech recognition can mishear names of tools and people (it may hear "tmux" as something else).
  The words shown while you speak are rougher than the ones Jarvis then acts on.
- If the GPU runs short of memory, the service speaks on the processor instead. That is about
  half as fast, still well ahead of real time.
- Agent updates are capped to their first 3,000 characters. On Linux (llama.cpp), when a prompt
  exceeds the model's context, older history is dropped first, then the middle of the agent context
  or user speech is elided where possible.

To uninstall:

```bash
docker compose -p mobimux-voice down
rm -rf ~/.local/share/mobimux-voice
```

## Speaker verification

`POST /speaker_embed` turns up to 10 seconds of base64-encoded 16 kHz PCM16 speech into an
enrollment embedding, keeping voiced audio and requiring at least 800 ms of speech. Store up to 16
embeddings from the same speaker and pass them with their model name as `speaker_profile` when
starting or configuring a Jarvis session; a valid profile warms the optional model in the
background. The profile may also hold `learned`, one embedding of the voice as heard since, which
can only raise a score; the session sends `voice_lesson` with an embedding worth learning from.
`POST /speaker_verify` scores audio against supplied embeddings; live turns also
include their verdict on dispatched actions. `/health` reports whether the optional model is
available and which model it is. A missing or failed speaker model does not stop the other voice
features. Set `speaker_required` when verification is expected but `speaker_profile` must be null,
such as when the voiceprint cannot be read. Turns then receive an unavailable verdict and dialog
gating fails closed. A valid non-null profile always requires verification; when the flag is
omitted, verification follows whether a valid profile is present.

Set `speaker_gate_threshold` to 0 to disable dialog gating, or from 30 to 95 (default 60) to require
that confidence before voice can answer, advance, or go back in a dialog. Cancelling always remains
available. Below the threshold Jarvis asks you to confirm on screen; short or unavailable
verification is blocked too, unless mobimux vouches for a short reply: before it refuses a dialog
answer, Jarvis sends `short_reply` (`id`, `pane`, and `words`, how many were said) and goes ahead if
the `action_result` is `ok`. Actions carry `words` too. Unless the match is high-confidence, Jarvis avoids sharing private
details aloud. These local similarity scores are an additional check, not proof of identity.

## Alarms and timers

With `clock: true` in a session's `start` or `set_config`, Jarvis handles alarms and timers itself.
It sends `clock` frames (`id`, `tool`, `args`, and the `speaker` verdict when verification is on),
and expects an `action_result` for each: `status` (`ok`, `error`, `timeout` or `unavailable`), the
tool's `text`, and `now`, the local time as `HH:MM:SS`. mobimux runs the tools; this service holds
no address or sign-in. Below the speaker threshold Jarvis says so before asking for anything.

## Use it

Start mobimux with:

```bash
mobimux --voice-url http://127.0.0.1:7878 --voice-token-file ~/.local/share/mobimux-voice/token
```

To stop using it, remove `--voice-url` and `--voice-token-file` from mobimux's arguments.

## Tests

On macOS:

```bash
~/.local/share/mobimux-voice/venv/bin/pytest voice/tests/ -v
```

On Linux, inside the running service, which uses this checkout:

```bash
docker exec -w /tmp mobimux-voice /app/venv/bin/python -m pytest -p no:cacheprovider /src/tests -v
```
