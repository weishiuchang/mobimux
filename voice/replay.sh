#!/bin/bash
# Plays the clips saved with "That went wrong" through this checkout's code, and prints what Jarvis
# did then and would do now. Linux only. The clips are only read, and nothing leaves this machine.
#
#   voice/replay.sh            every saved clip
#   voice/replay.sh <id>...    these
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VOICE_ROOT="${MOBIMUX_VOICE_ROOT:-$HOME/.local/share/mobimux-voice}"
CLIPS="${MOBIMUX_CLIPS:-${XDG_STATE_HOME:-$HOME/.local/state}/mobimux/jarvis-history}"
IMAGE="$(sed -n 's/^PYTHON_IMAGE="\(.*\)"$/\1/p' "$HERE/install-linux.sh")"

ids=("$@")
if [ ${#ids[@]} = 0 ]; then
  for f in "$CLIPS"/*.mic; do [ -e "$f" ] && ids+=("$(basename "$f" .mic)"); done
fi
[ ${#ids[@]} -gt 0 ] || { echo "No saved clips in $CLIPS"; exit 0; }

umask 077
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
(cd "$HERE/../web" && rm -rf .test-build && npx tsc -p tsconfig.test.json)
args=()
for id in "${ids[@]}"; do
  node "$HERE/../web/replay.mjs" "$CLIPS/$id" "$tmp/$id"
  args+=("/clips/$id.mic" "/prepared/$id.pcm")
done
docker run --rm --init --network none --cpus 4 --memory 3g --user "$(id -u):$(id -g)" \
  -v "$VOICE_ROOT:/app:ro" -v "$HERE:/src:ro" -v "$CLIPS:/clips:ro" -v "$tmp:/prepared:ro" \
  -e HOME=/tmp -e PYTHONDONTWRITEBYTECODE=1 -e PYTHONPATH=/src "$IMAGE" \
  /app/venv/bin/python /src/replay.py /app/models "${args[@]}"
