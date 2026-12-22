#!/usr/bin/env bash
# A luu to write a program in, through its page: an empty project, a state
# directory of its own (this machine's ~/.luu is not touched), and a provider
# on a model server that is already running.
#
#   scripts/ui-program.sh NAME             # serve it; leaves the page on :7979
#   scripts/ui-program.sh NAME check [N]   # what came out, checked (stage 1-3)
#   scripts/ui-program.sh NAME stop
#
#   URL=http://127.0.0.1:8080/v1   the server, OpenAI-compatible
#   MODEL=…                        the name it lists; absent, the first it lists
#   WINDOW=32768                   the window it was started with
#   TOOL_CALLS=native              or fenced
#   KEY_FILE=…                     a hosted server's key; none for a local one
#   PORT=7979
#
# NAME is one run: .tmp/ui-program/NAME/{project,home,serve.log}. Then
# scripts/ui.mjs, with the prompts in scripts/tasks/ui-program/prompts.txt.
# See RECORD/2026-12-22.a-program-through-the-page.WIP.md.
set -euo pipefail
cd "$(dirname "$0")/.."

name="${1:?a name for the run}"
case "$name" in *[!A-Za-z0-9._-]*|.*) echo "NAME is letters, digits, - _ and ."; exit 1;; esac
run="$PWD/.tmp/ui-program/$name"
port="${PORT:-7979}"

case "${2:-serve}" in
  check) exec python3 scripts/tasks/ui-program/check.py "$run/project" "${3:-3}" ;;
  stop)
    [ -f "$run/pid" ] || { echo "not running"; exit 0; }
    pid="$(cat "$run/pid")"
    # The number may be another program's by now.
    case "$(ps -o command= -p "$pid" 2>/dev/null)" in *"$run/project"*) kill "$pid" ;; esac
    rm "$run/pid"; exit 0 ;;
  serve) ;;
  *) echo "serve, check or stop"; exit 1 ;;
esac

url="${URL:-http://127.0.0.1:8080/v1}"
bin="${LUU_BIN:-target/release/luu}"
[ -x "$bin" ] || { echo "no luu at $bin: cargo build --release --bin luu, or LUU_BIN="; exit 1; }
[ ! -e "$run" ] || { echo "$run is there already: another NAME, or remove it"; exit 1; }
auth=()
[ -z "${KEY_FILE:-}" ] || auth=(-H "authorization: Bearer $(cat "$KEY_FILE")")
listed="$(curl -fsS -m 10 ${auth[@]+"${auth[@]}"} "$url/models")" || { echo "no model server at $url"; exit 1; }
model="${MODEL:-$(printf %s "$listed" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"][0]["id"])')}"

mkdir -p "$run/project" "$run/home"
git -C "$run/project" init -q
cat > "$run/home/config.toml" <<TOML
default = "local"

[provider.local]
backend = "openai"
url = "$url"
model = "$model"
context-limit = ${WINDOW:-32768}
tool-calls = "${TOOL_CALLS:-native}"
TOML
if [ -n "${KEY_FILE:-}" ]; then
  # Named by whoever ran this, which is what `remote` says.
  printf 'key-file = "%s"\nremote = true\n' "$(cd "$(dirname "$KEY_FILE")" && pwd)/$(basename "$KEY_FILE")" >> "$run/home/config.toml"
fi
LUU_HOME="$run/home" nohup "$bin" --workdir "$run/project" serve --bind "127.0.0.1:$port" \
  > "$run/serve.log" 2>&1 &
echo $! > "$run/pid"
for _ in $(seq 50); do
  curl -fsS -o /dev/null "http://127.0.0.1:$port/api/settings" 2>/dev/null && break
  kill -0 "$(cat "$run/pid")" 2>/dev/null || { cat "$run/serve.log"; exit 1; }
  sleep 0.2
done
echo "$model on http://127.0.0.1:$port — $run"
echo "node scripts/ui.mjs open http://127.0.0.1:$port"
