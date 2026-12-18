# mobimux local voice concierge (optional)

Optional companion service for mobimux's hands-free mode on Apple Silicon Macs. It runs four local
voice models in one warm loopback process so phone hands-free mode responds faster, lets you talk
to interrupt at any time, and summarizes replies and questions cleanly for your ears.

`mobimux` does not require this service: if `--voice-url` is omitted (for example on a Linux server
without local model hardware), mobimux starts no voice background work and hands-free mode uses the
browser's built-in speech as usual.

## Models (default, all ungated)

- **Voice detection**: `mlx-community/silero-vad`
- **Speech recognition**: `nvidia/nemotron-speech-streaming-en-0.6b`
- **Concierge**: `mlx-community/Qwen3-4B-Instruct-2507-4bit`
- **Speech synthesis**: `mlx-community/pocket-tts` (English-only streaming TTS; default voice `eponine`, with female voices `eponine`, `alba`, `fantine`, `cosette`, `azelma` and male voices `marius`, `javert`, `jean`)

Override any model or default voice before running the installer via `MOBIMUX_VOICE_VAD_MODEL`,
`MOBIMUX_VOICE_STT_MODEL`, `MOBIMUX_VOICE_LLM_MODEL`, `MOBIMUX_VOICE_TTS_MODEL`, or
`MOBIMUX_VOICE_DEFAULT_VOICE`.

## Install on macOS (Apple Silicon)

Everything (Python 3.12, isolated virtual environment, package cache, downloaded models, loopback
access token, and rotating logs) stays inside `~/.local/share/mobimux-voice/`:

```bash
voice/install-macos.sh
```

Then start mobimux with:

```bash
mobimux --voice-url http://127.0.0.1:7878 --voice-token-file ~/.local/share/mobimux-voice/token
```

## Uninstall

```bash
launchctl bootout "gui/$(id -u)/mobimux-voice" 2>/dev/null || true
rm -f ~/Library/LaunchAgents/mobimux-voice.plist
rm -rf ~/.local/share/mobimux-voice
```

Remove `--voice-url` and `--voice-token-file` from mobimux's arguments if set.

## Tests

```bash
~/.local/share/mobimux-voice/venv/bin/pytest voice/tests/ -v
```
