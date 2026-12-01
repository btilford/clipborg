#!/usr/bin/env bash
# Restart the clipborg daemon after a config change.
#
# The daemon reads config once at startup and has no reload signal, so a config edit
# (e.g. new [filters]) needs a restart to take effect. There is also no single-instance
# lock: a second daemon just clobbers the control socket and you get double captures.
# So this kills every running `clipborg daemon` before relaunching exactly one.
#
# Run it from inside your Wayland session (a terminal in the session), so the relaunched
# daemon inherits WAYLAND_DISPLAY / XDG_RUNTIME_DIR. If you use the systemd user unit
# instead, use `systemctl --user restart clipborg.service` — not this.
set -euo pipefail

# Refuse to run without a Wayland session. `kill` would work over SSH, but the relaunch
# needs WAYLAND_DISPLAY / XDG_RUNTIME_DIR to reach the compositor — without them we would
# kill the working daemon and replace it with a dead one. To restart from an SSH session,
# use the systemd user unit instead: `systemctl --user restart clipborg.service`.
[ -n "${WAYLAND_DISPLAY:-}" ] || {
    echo "no WAYLAND_DISPLAY — refusing to restart." >&2
    echo "run this inside your Wayland session, or over SSH use:" >&2
    echo "  XDG_RUNTIME_DIR=/run/user/\$(id -u) systemctl --user restart clipborg.service" >&2
    exit 1
}

bin="${CLIPBORG_BIN:-$(command -v clipborg || echo "$HOME/.cargo/bin/clipborg")}"
[ -x "$bin" ] || { echo "clipborg not found (set CLIPBORG_BIN)" >&2; exit 1; }

log="${CLIPBORG_LOG:-${XDG_STATE_HOME:-$HOME/.local/state}/clipborg/daemon.log}"
mkdir -p "$(dirname "$log")"

# Match the daemon, not this script or an editor. pgrep -f matches the full cmdline;
# -x would not, since the cmdline is "clipborg daemon". Only this user's processes
# (another user's daemon is theirs to restart, and kill would fail on it anyway), and
# anchored: the binary name starts the cmdline or follows a `/`, and `daemon` ends it,
# so `nvim clipborg daemon.md` or `grep 'clipborg daemon'` never matches.
daemon_pids() {
    pgrep -u "$(id -u)" -f '(^|/)clipborg daemon$'
}

pids=$(daemon_pids || true)
if [ -n "$pids" ]; then
    echo "stopping: $pids"
    # shellcheck disable=SC2086
    kill $pids 2>/dev/null || true
    for _ in $(seq 1 25); do
        daemon_pids >/dev/null || break
        sleep 0.2
    done
    remaining=$(daemon_pids || true)
    if [ -n "$remaining" ]; then
        echo "force killing: $remaining"
        # shellcheck disable=SC2086
        kill -9 $remaining 2>/dev/null || true
        sleep 0.3
    fi
fi

setsid "$bin" daemon >>"$log" 2>&1 </dev/null &
disown || true

# Confirm it came up (config errors exit immediately).
sleep 1
if pid=$(daemon_pids); then
    echo "started: $pid  (log: $log)"
else
    echo "daemon failed to start — last log lines:" >&2
    tail -n 20 "$log" >&2 || true
    exit 1
fi
