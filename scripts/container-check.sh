#!/usr/bin/env bash
# Level 3, run rather than described: the image, the handshake, and the same
# tool calls answered inside the container as outside it.
#
# Every contained run this repository had until now was Docker Desktop on macOS,
# by hand, once — RECORD/2026-09-03.the-container-observed.completed.md. This is
# the same walk, on Linux, in a script, so CI can take it and a person can too:
#
#   scripts/container-check.sh                 # builds the image, uses target/release/luu
#   LUU_BIN=target/debug/luu scripts/container-check.sh
#   SKIP_BUILD=1 scripts/container-check.sh    # against an image already built
#
# It asserts what must hold and *prints* what is measured — which kernel held
# the call is a fact about the machine it ran on, and belongs in a record rather
# than in an assertion.
set -euo pipefail

cd "$(dirname "$0")/.."

luu="${LUU_BIN:-target/release/luu}"
image="${LUU_IMAGE:-luu-worker:dev}"
policy="luu.container.toml"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
# A state directory of its own, empty, for every `luu` this script runs that
# does not name one: without it a `luu chat` reads the `config.toml` of whoever
# runs the script, and on a machine with a default provider the read below
# went to a real model, which answered in prose instead of the call the mock
# was given. CI has no config, which is why it never showed there.
export LUU_HOME="$work/empty-home"
mkdir -p "$LUU_HOME"

[ -x "$luu" ] || { echo "no luu binary at $luu — cargo build --release --bin luu"; exit 1; }

luu_path="$(realpath "$luu")"

say() { printf '\n\033[1m== %s\033[0m\n' "$1"; }
has() { grep -qF "$2" "$1" || { echo "expected to find: $2"; echo "--- in ---"; cat "$1"; exit 1; }; }
hasnt() { grep -qF "$2" "$1" && { echo "did not expect: $2"; echo "--- in ---"; cat "$1"; exit 1; }; return 0; }

if [ "${SKIP_BUILD:-0}" != "1" ]; then
  say "docker build"
  docker build -t "$image" -f Containerfile .
fi

# 1. The handshake, and the image's manifest against the policy's `commands`.
#    `absent` is the third failure mode — granted by the policy, absent from the
#    image — and an image that has drifted from the file says so here.
say "the resolved sandbox, through the container"
"$luu" tools --sandbox "$policy" >"$work/tools.txt" 2>&1 || { cat "$work/tools.txt"; exit 1; }
cat "$work/tools.txt"
has "$work/tools.txt" "worker     docker ($image)"
has "$work/tools.txt" "enforce    kernel"
hasnt "$work/tools.txt" "absent"

# 2. A read of a file in the tree, executed on the far side of the pipe.
say "a read, inside the container"
"$luu" chat "read it" --sandbox "$policy" --mock-delay-ms 0 \
  --record "$work/contained.jsonl" \
  --mock-reply '```tool
{"name":"read_file","arguments":{"path":"AGENTS.md","max_lines":3}}
```' \
  --mock-reply 'done' >"$work/contained.txt" 2>&1 || { cat "$work/contained.txt"; exit 1; }
cat "$work/contained.txt"
has "$work/contained.txt" "[1] ← ok"

# 3. The same call on the host. A contained call and a host call must answer the
#    same bytes: that is what makes a run under this policy comparable with one
#    without it, and it is the property the `direct` tests assert without a
#    runtime installed.
say "the same read, on the host"
"$luu" chat "read it" --worker host --mock-delay-ms 0 \
  --record "$work/host.jsonl" \
  --mock-reply '```tool
{"name":"read_file","arguments":{"path":"AGENTS.md","max_lines":3}}
```' \
  --mock-reply 'done' >"$work/host.txt" 2>&1 || { cat "$work/host.txt"; exit 1; }

python3 - "$work/contained.jsonl" "$work/host.jsonl" <<'PY'
import json, sys

def result(path):
    """The first `tool_result` of a recording. Lines are `{channel, at_ms,
    message}` around the protocol message, and the header line has neither."""
    for line in open(path):
        message = json.loads(line).get("message") or {}
        if message.get("type") == "tool_result":
            return message
    raise SystemExit(f"no tool_result in {path}")

contained, host = result(sys.argv[1]), result(sys.argv[2])
for field in ("output", "truncated", "error"):
    if contained.get(field) != host.get(field):
        raise SystemExit(
            f"the container and the host disagree on `{field}`:\n"
            f"  contained: {contained.get(field)!r}\n"
            f"  host:      {host.get(field)!r}"
        )
print(f"same bytes both sides: {len(contained.get('output') or '')} of them")
print("contained verdict:", json.dumps(contained.get("verdict")))
print("host verdict:      ", json.dumps(host.get("verdict")))
PY

# 4. A denial is a denial on the far side too — and it is the *sandbox* that
#    refuses, not the container's own filesystem being different.
say "a read outside the tree, inside the container"
"$luu" chat "read it" --sandbox "$policy" --mock-delay-ms 0 \
  --mock-reply '```tool
{"name":"read_file","arguments":{"path":"/etc/passwd"}}
```' \
  --mock-reply 'done' >"$work/denied.txt" 2>&1 || { cat "$work/denied.txt"; exit 1; }
cat "$work/denied.txt"
has "$work/denied.txt" "denied"

# 5. A child process, which is the whole reason level 3 exists: on a Mac there
#    is no Landlock and this is the call that could not be held.
say "run_command, inside the container"
"$luu" chat "list it" --sandbox "$policy" --mock-delay-ms 0 \
  --mock-reply '```tool
{"name":"run_command","arguments":{"argv":["ls","-1","AGENTS.md"]}}
```' \
  --mock-reply 'done' >"$work/command.txt" 2>&1 || { cat "$work/command.txt"; exit 1; }
cat "$work/command.txt"
has "$work/command.txt" "[1] ← ok"
has "$work/command.txt" "held by"

# 5b. Ports of its own: a command that listens and connects to itself, with the
#     container's network off. Without `localhost` the same command has no
#     sockets at all. `perl` because the image has it and has no node.
say "a command with ports of its own, inside the container"
ports="$work/ports"
mkdir -p "$ports"
cat > "$ports/ports.pl" <<'PERL'
use IO::Socket::INET;
my $server = IO::Socket::INET->new(Listen => 1, LocalAddr => "127.0.0.1")
  or do { print "no sockets: $!\n"; exit };
my $client = IO::Socket::INET->new(PeerAddr => "127.0.0.1", PeerPort => $server->sockport)
  or do { print "no loopback: $!\n"; exit };
print "reached itself\n";
print IO::Socket::INET->new(PeerAddr => "1.1.1.1:80", Timeout => 5)
  ? "reached the internet\n" : "nothing outside: $!\n";
PERL
for localhost in false true; do
  cat > "$ports/policy.toml" <<TOML
[worker]
runtime = "docker"
image = "$image"
timeout-ms = 60000

[sandbox]
enforcement = "kernel"
network = false
localhost = $localhost
commands = ["perl"]

[[sandbox.paths]]
path = "."
access = "read-write"
TOML
  (cd "$ports" && "$luu_path" chat "try it" --sandbox policy.toml --mock-delay-ms 0 \
    --record "$work/ports-$localhost.jsonl" \
    --mock-reply '```tool
{"name":"run_command","arguments":{"argv":["perl","ports.pl"]}}
```' \
    --mock-reply 'done') >"$work/ports-$localhost.txt" 2>&1 || { cat "$work/ports-$localhost.txt"; exit 1; }
  grep "← " "$work/ports-$localhost.txt"
done
has "$work/ports-false.jsonl" "no sockets"
has "$work/ports-true.jsonl" "reached itself"
has "$work/ports-true.jsonl" "nothing outside"
has "$work/ports-true.txt" "localhost, nothing else"

# 6. The whole point of the surface work: a *session* choosing the container,
#    the way a person does it in the browser — an image and lists in
#    config.toml, a PUT or a POST, and a tool call that runs on the far side of
#    the pipe. `serve` reads no policy file: a session is a runtime and three
#    lists it copied.
say "a session moved into a container, and one started in it"
home="$work/home"
mkdir -p "$home"
cat > "$home/config.toml" <<TOML
[provider.here]
backend = "mock"
model = "mock"

[image.dev]
ref = "$image"

[shell.tools]
allow = ["ls"]

[files.tree]
allow = [{ path = ".", access = "read-write" }]
TOML

port=7893
# Four replies, in the order the turns take them: a prompt runs in the draft
# it opens and answers there, the plan is a call of its own when it is asked
# for, the approved job makes the tool call, and the answer comes after its
# result. It was three replies, written before every prompt opened a draft —
# the draft's answer took the plan, and the call never came.
LUU_HOME="$home" "$luu" serve --bind "127.0.0.1:$port" --no-store --mock-delay-ms 0 \
  --mock-reply 'I will list it.' \
  --mock-reply '```plan
{"objective":"list a file","steps":["run ls"],"files":[],"commands":["ls"]}
```' \
  --mock-reply '```tool
{"name":"run_command","arguments":{"argv":["ls","-1","AGENTS.md"]}}
```' \
  --mock-reply 'done' >"$work/serve.log" 2>&1 &
serving=$!
trap 'kill $serving 2>/dev/null; rm -rf "$work"' EXIT

for waited in $(seq 1 60); do
  curl -fsS --max-time 5 "http://127.0.0.1:$port/api/settings" >/dev/null 2>&1 && break
  sleep 0.5
done

# It starts on this machine, with three empty lists.
curl -fsS --max-time 10 "http://127.0.0.1:$port/api/settings" >"$work/before.json"
python3 -c "
import json, sys
before = json.load(open('$work/before.json'))
assert before['posture'].get('name') == 'empty', before['posture']
assert before['posture']['runtime'] == 'host', before['posture']
print('before:', json.dumps(before['posture']))
"

# The places the page is offered — the image, on Docker — and then the session.
curl -fsS --max-time 10 "http://127.0.0.1:$port/api/postures" >"$work/postures.json"
grep -qF "\"$image\"" "$work/postures.json" || { cat "$work/postures.json"; exit 1; }

# The live session *moved* into the container, which is what the Runtime
# dialog does: it keeps its lists and its backend, and with it the replies
# above. A session *started* there builds its destination afresh, and a
# destination built mid-run has no fixtures (`backend_for`) — so the tool call
# below ran against the mock's default text, never made a call, and waited out
# its two minutes. That one is still started, after the call, for its own
# assertions. The calls that start a container are the only ones here allowed
# to take seconds; bounded like the rest, because everything this script talks
# to is a server it started itself.
curl -fsS --max-time 120 -X PUT "http://127.0.0.1:$port/api/session/runtime" \
  -H 'content-type: application/json' \
  -d "{\"runtime\":\"docker\",\"image\":\"$image\"}" >/dev/null \
  || { cat "$work/serve.log"; exit 1; }

curl -fsS --max-time 10 "http://127.0.0.1:$port/api/settings" >"$work/after.json"
python3 -c "
import json
after = json.load(open('$work/after.json'))
posture = after['posture']
assert posture['name'] == 'empty', posture
assert 'docker' in posture['runtime'], posture
print('after: ', json.dumps(posture))
"

# And a tool call under it, over the socket the page uses. This step is the
# whole ladder in one line: the same prompt on this machine is refused on
# a machine without Landlock — "the kernel cannot hold this child" — and it runs
# here because the container is what provides one. Node is on every
# GitHub runner and is not a build dependency of this repository, so its absence
# is said out loud rather than failing the check: everything above this line has
# already proved the container.
if ! command -v node >/dev/null 2>&1; then
  echo "no node on PATH: the session's own tool call is not exercised here"
else
timeout 180 node - "$port" <<'NODE' || { cat "$work/serve.log"; exit 1; }
const port = process.argv[2]
const ws = new WebSocket(`ws://127.0.0.1:${port}/ws`)
let job = null
// Cleared on the way out: a pending timer keeps node alive after the answer
// arrives, which is two minutes of a CI job spent waiting for nothing.
let patience
const done = new Promise((resolve, reject) => {
  patience = setTimeout(() => reject(new Error("the turn never finished")), 120000)
  ws.addEventListener("open", () => {
    ws.send(JSON.stringify({ type: "prompt", text: "list it" }))
  })
  ws.addEventListener("message", event => {
    const message = JSON.parse(event.data)
    // A prompt runs in the draft it opens, and a plan reaches the table only
    // when the model suggests one or somebody asks. This asks.
    if (message.type === "draft_opened") {
      ws.send(JSON.stringify({ type: "request_plan" }))
    }
    // The approval names no job: an id is what it hands out, and
    // `job_approved` below is where it arrives.
    if (message.type === "plan_proposed") {
      ws.send(JSON.stringify({
        type: "approve_plan", files: [], writes: [],
        commands: ["ls"], closes_on: null,
      }))
    }
    // The job the approval opened. The work starts on the next prompt, which
    // lands inside it.
    if (message.type === "job_approved") {
      job = message.job
      ws.send(JSON.stringify({ type: "prompt", text: "now list it" }))
    }
    if (message.type === "tool_result") {
      console.log("  contained call:", JSON.stringify(message.verdict))
      if (message.error) reject(new Error(`the call failed: ${message.error}`))
      resolve()
    }
    if (message.type === "failed") reject(new Error(message.message))
  })
})
await done
clearTimeout(patience)
ws.close()
NODE
fi

# And a session started there from lists, which is the starter's way.
curl -fsS --max-time 120 -X POST "http://127.0.0.1:$port/api/sessions" \
  -H 'content-type: application/json' \
  -d "{\"runtime\":\"docker\",\"image\":\"$image\",\"lists\":{\"shell\":\"tools\",\"files\":\"tree\"}}" \
  >/dev/null || { cat "$work/serve.log"; exit 1; }
curl -fsS --max-time 10 "http://127.0.0.1:$port/api/settings" >"$work/started.json"
python3 -c "
import json
posture = json.load(open('$work/started.json'))['posture']
assert posture['name'] == 'tools · empty · tree', posture
assert 'docker' in posture['runtime'], posture
print('started:', json.dumps(posture))
"

kill $serving 2>/dev/null || true
trap 'rm -rf "$work"' EXIT

say "what held it, on this machine"
grep -o "held by [^·]*" "$work/command.txt" | head -1

say "level 3 holds on $(uname -s) $(uname -r)"
