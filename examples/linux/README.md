# Install and set up on Linux

Needs a Wayland compositor with `wlr-data-control` (Hyprland, sway, river, …).

## Build

Rust 1.98 or newer, a C toolchain and `pkg-config`. The popup (`clipborg-gui`) also needs
development packages for fontconfig, freetype, xkbcommon, wayland, xcb and GStreamer; the
Debian names are in the "System libraries" step of
[`.github/workflows/ci.yml`](../../.github/workflows/ci.yml).

```sh
# from a clone of this repository
cargo install --locked --path .                      # daemon, CLI, TUI
cargo install --locked --path crates/clipborg-gui    # optional popup
```

## Run the daemon

Install the systemd user unit:

```sh
mkdir -p ~/.config/systemd/user
cp packaging/linux/clipborg.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now clipborg.service
```

The unit needs `WAYLAND_DISPLAY` in the systemd user environment. Most compositors export
it; otherwise add this to your compositor config before other autostart lines:

```sh
exec systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
```

If `systemctl --user is-active graphical-session.target` says `inactive` in your session,
start the unit from the compositor's autostart instead:

```sh
# sway
exec systemctl --user start clipborg.service
# Hyprland
exec-once = systemctl --user start clipborg.service
```

Restart after a config change: `systemctl --user restart clipborg.service` (over SSH, set
`XDG_RUNTIME_DIR=/run/user/$(id -u)` first). Without systemd, run `scripts/restart-daemon.sh`
inside your Wayland session.

## Try it

```sh
clipborg init     # optional: write a starter config
clipborg list
clipborg tui
```

Bind the popup (`clipborg-gui`) to a key in your compositor, or use the tmux popup in
[`examples/tmux.conf`](../tmux.conf). Window titles inside tmux need a `set-titles-string`
that names the session; that file shows how.
