#!/bin/bash
# Renders the README's screenshots (home.png, chat.png beside this file) from an invented scene:
# stand-in agents on a private tmux server, a throwaway mobimux on port 7899 with its own state and
# home folder, and headless Chrome as a phone. Touches nothing of yours. Needs tmux, python3, Node
# with playwright-core (PLAYWRIGHT=<path to its index.mjs> when it is not installed where Node
# finds it), Chrome (CHROME, default /usr/bin/google-chrome), and a debug build (cargo build).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
bin="$repo/target/debug/mobimux"
port=7899
tmp=$(mktemp -d)
home="$tmp/home"
export TMUX_TMPDIR="$tmp/tmux"
mkdir -p "$TMUX_TMPDIR" "$tmp/state/mobimux" "$tmp/sessions" "$home/.pi/agent" "$tmp/bin"
mkdir -p "$home/projects/mobimux" "$home/projects/docs" "$home/projects/garden"
t() { tmux -L screenshots "$@"; }
cleanup() {
  [ -n "${server:-}" ] && kill "$server" 2>/dev/null
  t kill-server 2>/dev/null || true
  rm -rf "$tmp"
}
trap cleanup EXIT

cp "$here/stand-in/pi" "$here/stand-in/claude" "$tmp/bin/"
# pi's model catalog, for the context meter.
echo '{"anthropic":{"models":[{"id":"claude-opus-5-5","contextWindow":1000000}]}}' > "$home/.pi/agent/models-store.json"
python3 -I "$here/sessions.py" "$tmp/sessions" "$home/projects"
cat > "$tmp/state/mobimux/state.json" <<J
{"labels":["work","home"],"sessions":{"screenshots/config-parser":["work"],"screenshots/api-docs":["work"],"screenshots/release":["work"],"screenshots/garden":["home"]},"settings":{"theme":"light","prompts":["continue","run the tests"],"suggest":{"on":false,"commands":{}}}}
J
pi="HOME=$home $tmp/bin/pi"
t -f /dev/null new-session -d -s config-parser -x 100 -y 40 -c "$home/projects/mobimux" "SESSION=$tmp/sessions/parser.jsonl $pi"
t new-session -d -s release -x 100 -y 40 -c "$home/projects/mobimux" "$tmp/bin/claude"
t new-session -d -s api-docs -x 100 -y 40 -c "$home/projects/docs" "WORK=1 SESSION=$tmp/sessions/docs.jsonl $pi"
t new-session -d -s garden -x 100 -y 40 -c "$home/projects/garden" "SESSION=$tmp/sessions/garden.jsonl $pi"
sleep 1

HOME="$home" PATH="$tmp/bin:$PATH" XDG_STATE_HOME="$tmp/state" "$bin" --port $port > "$tmp/server.log" 2>&1 &
server=$!
sleep 2
code=$(XDG_STATE_HOME="$tmp/state" "$bin" enroll | sed -n 's/.*Setup code: \(\S*\).*/\1/p')
node "$here/shoot.mjs" "http://localhost:$port" "$code" "$here"
