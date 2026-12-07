# Install and set up on macOS

## Build

Xcode command line tools, Rust 1.98 or newer, and GStreamer for the popup
(`brew install gstreamer gst-plugins-base gst-plugins-good pkgconf`).

```sh
# from a clone of this repository
cargo install --locked --path .                      # daemon, CLI, TUI
cargo install --locked --path crates/clipborg-gui    # optional popup
```

## Run the daemon at login

Install the LaunchAgent in this folder:

```sh
sed "s|@HOME@|$HOME|g" examples/macos/clipborg.daemon.plist > ~/Library/LaunchAgents/clipborg.daemon.plist
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/clipborg.daemon.plist
```

Stop it with `launchctl bootout "gui/$(id -u)" ~/Library/LaunchAgents/clipborg.daemon.plist`.
The daemon's log is `~/Library/Logs/clipborg.log`. To try it first, run `clipborg daemon` in
a terminal.

## Config location

A LaunchAgent does not see your shell's environment, so on macOS the config is read from
`~/Library/Application Support/clipborg/config.toml` (and `config.local.toml` beside it), not
`~/.config/clipborg/`. To use `~/.config`, add `XDG_CONFIG_HOME` under an
`EnvironmentVariables` key in the plist. `clipborg init --print` shows what it would write.

## Permissions

- **Accessibility** (System Settings → Privacy & Security → Accessibility) gives each entry
  its window title. Without it, entries are attributed to the app only.
- **Paste from Other Apps** (macOS 15): allow it if macOS asks when the daemon first reads
  the clipboard.

The grant is tied to the binary, so macOS may ask again after you reinstall.

## Try it

```sh
clipborg init     # optional: write a starter config
clipborg list
clipborg tui
```

Bind `clipborg-gui` to a hotkey in your launcher to open the popup.
