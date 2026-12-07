#!/bin/sh
# Runs the steps of examples/macos/README.md on a macOS CI runner: install the binary, load the
# LaunchAgent, copy a clip, and check the daemon captured it. CI only: it installs into
# ~/.cargo/bin and ~/Library/LaunchAgents, so it refuses to run anywhere CI is not set.
set -eu
[ "${CI:-}" = "true" ] || { echo "refusing to touch ~/Library outside CI" >&2; exit 2; }

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
domain="gui/$(id -u)"
agent="$HOME/Library/LaunchAgents/clipborg.daemon.plist"
log="$HOME/Library/Logs/clipborg.log"
mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"

echo "== cargo install (guide step)"
cargo install --locked --path .

echo "== install the LaunchAgent (guide step)"
sed "s|@HOME@|$HOME|g" examples/macos/clipborg.daemon.plist >"$agent"
launchctl bootstrap "$domain" "$agent"
launchctl print "$domain/clipborg.daemon" | head -20

cleanup() {
    launchctl bootout "$domain" "$agent" 2>/dev/null || true
}
trap cleanup EXIT

sleep 3
echo "== log"
cat "$log" || true

marker="clipborg-guide-$$-$(date +%s)"
printf '%s' "$marker" | pbcopy
i=0
while [ "$i" -lt 20 ]; do
    if "$HOME/.cargo/bin/clipborg" list | grep -q "$marker"; then
        echo "PASS: LaunchAgent daemon captured a clip"
        "$HOME/.cargo/bin/clipborg" list | head -3
        exit 0
    fi
    i=$((i + 1))
    sleep 1
done
echo "FAIL: the LaunchAgent daemon did not capture the clip" >&2
cat "$log" >&2 || true
launchctl print "$domain/clipborg.daemon" >&2 || true
exit 1
