#!/bin/sh
# Does the macOS backend actually capture a clip? Nobody knows yet. This finds out.
#
# Meant for a GitHub macOS runner (see .github/workflows/ci.yml), but it runs on any Mac. It is
# the Linux smoke test we already do by hand — start a daemon on a scratch db, copy something,
# assert a row — with pbcopy standing in for wl-copy.
#
# What it can prove: the changeCount poll notices a change, the type list is read, the UTI→mime
# mapping picks text, the content read works, and the row lands with an app attributed.
#
# What it CANNOT prove, and must not be read as proving: whether the pasteboard permission alert
# appears. A CI runner has no one to look at a dialog, and an unattended machine may be granted
# access implicitly. The alert questions in docs/PLAN-macos-capture.md still need a human at a
# real Mac. This test failing means the backend is broken; this test passing means only that it
# works *here*.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
bin="$root/target/debug/clipborg"
[ -x "$bin" ] || bin="$root/target/release/clipborg"
[ -x "$bin" ] || {
    echo "no clipborg binary; run cargo build first" >&2
    exit 1
}

scratch=$(mktemp -d)
# The IPC socket lives under the runtime dir, and AF_UNIX paths are short. macOS $TMPDIR is long,
# so point the daemon somewhere with room.
run=$(mktemp -d /tmp/cbsmoke.XXXX)
cleanup() {
    [ -n "${daemon_pid:-}" ] && kill "$daemon_pid" 2>/dev/null
    rm -rf "$scratch" "$run"
}
trap cleanup EXIT

cat >"$scratch/config.toml" <<EOF
[storage]
db_path = "$scratch/db.sqlite3"
image_dir = "$scratch/images"
EOF

marker="clipborg-smoke-$$-$(date +%s)"

echo "== starting daemon"
CLIPBORG_CONFIG="$scratch/config.toml" XDG_RUNTIME_DIR="$run" RUST_LOG=clipborg=debug \
    "$bin" daemon >"$scratch/daemon.log" 2>&1 &
daemon_pid=$!
sleep 2

kill -0 "$daemon_pid" 2>/dev/null || {
    echo "daemon died at startup:" >&2
    cat "$scratch/daemon.log" >&2
    exit 1
}

echo "== copying"
printf '%s' "$marker" | pbcopy
# Default poll interval is 400ms; give it room on a loaded runner.
sleep 3

echo "== daemon log"
cat "$scratch/daemon.log"

echo "== entries"
CLIPBORG_CONFIG="$scratch/config.toml" "$bin" list || true

if CLIPBORG_CONFIG="$scratch/config.toml" "$bin" list | grep -q "$marker"; then
    echo "PASS: the pasteboard poll captured a clip"
else
    echo "FAIL: nothing captured. The clip was copied and never landed." >&2
    exit 1
fi
