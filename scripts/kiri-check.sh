#!/usr/bin/env bash
# Step 1 of RECORD/2026-12-13.kiri-as-a-runtime.completed.md, run rather than described:
# whether kiri carries luu's worker with no code at all, through Docker's own CLI
# pointed at kiri's context. luu does not clear the environment of the runtime it
# spawns, so DOCKER_CONTEXT reaches every `docker` it runs.
#
#   scripts/kiri-check.sh            # the seven checks, then container-check.sh
#   scripts/kiri-check.sh mem        # the runtimes' VM memory, now (run it beside a session)
#
#   KIRI_CONTEXT=kiri                # the context's name, if kiri named it otherwise
#   SKIP_BUILD=1                     # the image is already built on kiri
#
# On macOS. It asserts what the worker needs and prints what is measured; the
# numbers belong in the record, not in an assertion.
set -euo pipefail

cd "$(dirname "$0")/.."

context="${KIRI_CONTEXT:-kiri}"
image="${LUU_IMAGE:-luu-worker:dev}"

say() { printf '\n\033[1m== %s\033[0m\n' "$1"; }
fail() { echo "FAIL: $1"; exit 1; }

# The VM's resident memory, per runtime: the processes each one runs its Linux
# VM as, summed. Process names are matched, not assumed, so the list is printed
# too - a name that matches nothing is a pattern to fix, not a zero.
if [ "${1:-}" = "mem" ]; then
  say "resident memory of the runtimes' VMs ($(date '+%F %T'))"
  for pattern in 'kiri' 'com\.docker|Docker Desktop' 'Virtualization\.VirtualMachine'; do
    { ps -axo rss=,comm= | grep -E "$pattern" | grep -v grep || true; } \
      | awk -v p="$pattern" '{ kb += $1; print "  " $0 } END { printf "%-40s %8.1f MB\n", p, kb / 1024 }'
  done
  exit 0
fi

command -v docker >/dev/null || fail "no docker CLI: kiri is reached through it"
[ -x "${LUU_BIN:-target/release/luu}" ] || fail "no luu binary at ${LUU_BIN:-target/release/luu}: cargo build --release --bin luu"
docker context inspect "$context" >/dev/null 2>&1 || fail "no docker context named $context (KIRI_CONTEXT=...)"
export DOCKER_CONTEXT="$context"

say "the daemon behind context $context"
docker version --format 'client {{.Client.Version}}  server {{.Server.Version}} ({{.Server.Os}}/{{.Server.Arch}})' \
  || fail "the context does not answer: is kiri running?"

if [ "${SKIP_BUILD:-0}" != "1" ]; then
  say "build, on kiri (item 7)"
  docker build -t "$image" -f Containerfile .
fi
docker image inspect "$image" >/dev/null || fail "image inspect $image (item 7)"

base="$PWD"
probe=".tmp/kiri-probe-$$"
mkdir -p .tmp
trap 'rm -f "$probe"; docker rm -f "luu-kiri-probe-$$" >/dev/null 2>&1 || true' EXIT

# The worker's own run line, as runtime.rs writes it, with a shell in place of
# `luu worker`
run() {
  docker run --rm -i --init \
    --mount "type=bind,source=$base,target=$base" --workdir "$base" \
    --network none --user "$(id -u):$(id -g)" -e "HOME=$HOME" \
    "$image" sh -c "$1"
}

say "1. --rm -i: stdin in, stdout out, and nothing left behind"
[ "$(echo hello | run 'cat')" = "hello" ] || fail "stdin did not come back on stdout"
[ -z "$(docker ps -aq --filter "ancestor=$image")" ] || echo "note: containers of $image still listed: $(docker ps -aq --filter "ancestor=$image" | tr '\n' ' ')"

say "2. --network none"
# interfaces are the symlinks: a kernel with bonding built in also lists a
# regular file, bonding_masters, which is not one (kiri's 6.18 does)
ifaces="$(run 'find /sys/class/net -mindepth 1 -maxdepth 1 -type l -exec basename {} \; | tr "\n" " "')"
echo "interfaces: $ifaces"
[ "$(echo $ifaces)" = "lo" ] || fail "--network none left more than lo: Runtime::cannot would have to say so"

say "3. the base at its own absolute path, and HOME"
run "test -f '$base/AGENTS.md'" || fail "$base is not mounted at $base"
[ "$(run 'printf %s "$HOME"')" = "$HOME" ] || fail "HOME did not cross"

say "4. --user uid:gid, and what it writes is the person's"
run "touch '$probe'"
# BSD stat on macOS, GNU stat elsewhere: their -f mean different things
if [ "$(uname -s)" = "Darwin" ]; then owner="$(stat -f '%u:%g' "$probe")"; else owner="$(stat -c '%u:%g' "$probe")"; fi
echo "written as $owner, expected $(id -u):$(id -g)"
[ "$owner" = "$(id -u):$(id -g)" ] || fail "a file written in the container is not the person's"

say "5. the kernel, and Landlock in it"
run 'uname -r; cat /sys/kernel/security/lsm 2>/dev/null || echo "(no /sys/kernel/security/lsm)"'
run 'grep -qw landlock /sys/kernel/security/lsm 2>/dev/null' || echo "note: no landlock in the LSM list - container-check.sh says what held"

say "6. exec into a named container (the page's terminal)"
docker run -d --rm --name "luu-kiri-probe-$$" --network none "$image" sleep 30 >/dev/null
[ "$(docker exec "luu-kiri-probe-$$" echo inside)" = "inside" ] || fail "exec"
docker rm -f "luu-kiri-probe-$$" >/dev/null

say "the worker itself: scripts/container-check.sh, on context $context"
SKIP_BUILD=1 scripts/container-check.sh

say "every item held on kiri; now the memory: scripts/kiri-check.sh mem, beside a session"
