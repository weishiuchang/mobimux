#!/bin/bash
# Renders the README's screenshots (home.png, chat.png beside this file) from an invented scene:
# stand-in agents on a private tmux server, a throwaway mobimux on port 7899 with its own state and
# home folder, and headless Chrome as a phone. Touches nothing of yours. Needs tmux, a C compiler,
# python3, Node with playwright-core (PLAYWRIGHT=<path to its index.mjs> when it is not installed
# where Node finds it), Chrome (CHROME, default /usr/bin/google-chrome), and a debug build
# (cargo build).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
bin="$repo/target/debug/mobimux"
port=7899
tmp=$(cd "$(mktemp -d /tmp/mobimux-test-screenshots.XXXXXX)" && pwd -P)
home="$tmp/home"
export TMUX_TMPDIR="$tmp/tmux"
mkdir -p "$TMUX_TMPDIR" "$tmp/state/mobimux" "$tmp/sessions" "$home/.pi/agent" "$tmp/bin"
mkdir -p "$home/projects/mobimux" "$home/projects/docs" "$home/projects/garden"
t() { tmux -L screenshots "$@"; }
cleanup() {
  [ -n "${server:-}" ] && kill "$server" 2>/dev/null
  t kill-server 2>/dev/null || true
  for d in /run/user/$(id -u)/mobimux-pi /tmp/mobimux-$(id -u)-pi; do
    for f in "$d"/*.json; do
      [ -f "$f" ] && grep -q "$tmp/sessions" "$f" 2>/dev/null && rm -f "$f"
    done
  done
  rm -rf "$tmp"
}
trap cleanup EXIT

cc -O2 -o "$tmp/bin/pi" "$here/stand-in/stand-in.c"
cp "$tmp/bin/pi" "$tmp/bin/claude"
# pi's model catalog, for the context meter.
echo '{"anthropic":{"models":[{"id":"claude-opus-5-5","contextWindow":1000000}]}}' > "$home/.pi/agent/models-store.json"
python3 -I "$here/sessions.py" "$tmp/sessions" "$home/projects"
cat > "$tmp/state/mobimux/state.json" <<J
{"labels":["work","home"],"sessions":{"screenshots/config-parser":["work"],"screenshots/api-docs":["work"],"screenshots/release":["work"],"screenshots/garden":["home"]},"settings":{"prompts":["continue","run the tests"],"suggest":{"on":false}}}
J
pi="HOME=$home $tmp/bin/pi"
claude="HOME=$home $tmp/bin/claude"
t -f /dev/null new-session -d -s config-parser -x 100 -y 40 -c "$home/projects/mobimux" "SESSION=$tmp/sessions/parser.jsonl $pi"
t new-session -d -s release -x 100 -y 40 -c "$home/projects/mobimux" "$claude"
t new-window -t release -n tools -c "$home/projects/mobimux" "TOOL=1 SESSION=$tmp/sessions/tools.jsonl $pi"
t new-session -d -s api-docs -x 100 -y 40 -c "$home/projects/docs" "WORK=1 SESSION=$tmp/sessions/docs.jsonl $pi"
t new-session -d -s garden -x 100 -y 40 -c "$home/projects/garden" "SESSION=$tmp/sessions/garden.jsonl $pi"
# Follow-ups switched on, for the rows' follow-up icons: neither agent stops, so none runs.
t set-option -t api-docs @mobimux-followups "{\"reviewers\":{\"r0\":{\"enabled\":true},\"r2\":{\"enabled\":true}},\"actions\":{\"commit\":{\"enabled\":true},\"push\":{\"enabled\":true}},\"project_dir\":\"$home/projects/docs\"}"
t set-option -t release @mobimux-followups "{\"reviewers\":{\"r0\":{\"enabled\":true}},\"actions\":{\"shell\":{\"enabled\":true}},\"files_changed\":false,\"project_dir\":\"$home/projects/mobimux\"}"
# api-docs' project folder is a git repository with uncommitted changes, for its status icon.
git -C "$home/projects/docs" init -q
git -C "$home/projects/docs" config user.email "screenshots@example.invalid"
git -C "$home/projects/docs" config user.name "Screenshots"
echo "# API docs" > "$home/projects/docs/README.md"
git -C "$home/projects/docs" add README.md
git -C "$home/projects/docs" commit -qm "Document the API"
echo "Draft" >> "$home/projects/docs/README.md"
sleep 1

HOME="$home" PATH="$tmp/bin:$PATH" XDG_STATE_HOME="$tmp/state" "$bin" --port $port > "$tmp/server.log" 2>&1 &
server=$!
sleep 2
code=$(XDG_STATE_HOME="$tmp/state" "$bin" enroll | awk '/Setup code:/{print $3}')
node "$here/shoot.mjs" "http://localhost:$port" "$code" "$here"
