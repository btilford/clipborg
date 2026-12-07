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

Only one daemon can run. If another clipborg daemon is already running (a different LaunchAgent or
`brew services`), the new one exits with "a clipborg daemon is already running" and launchd keeps
restarting it; stop the other one first.

Stop it with `launchctl bootout "gui/$(id -u)" ~/Library/LaunchAgents/clipborg.daemon.plist`.
The daemon's log is `~/Library/Logs/clipborg.log`. To try it first, run `clipborg daemon` in
a terminal.

## Config location

On macOS clipborg reads `~/Library/Application Support/clipborg/config.toml`. If `XDG_CONFIG_HOME`
is not set and only `~/.config/clipborg/config.toml` exists, it uses that one, so a config kept
in `~/.config` works from the LaunchAgent too. `config.local.toml` is read beside whichever
file is used.

## Permissions

- **Accessibility** (System Settings → Privacy & Security → Accessibility) gives each entry
  its window title. Without it, entries are attributed to the app only.
- **Paste from Other Apps** (macOS 15): allow it if macOS asks when the daemon first reads
  the clipboard.

The grant is tied to the binary, so macOS may ask again after you reinstall.

## App bundles (icon, Applications)

To get `clipborg` and `clipborg-gui` as apps with the clipborg icon, in Finder, Launchpad and
Spotlight, build and install the bundles:

```sh
./packaging/macos/bundle.sh --install
open -a clipborg-gui          # the popup; bind this to a hotkey in your launcher
```

The daemon bundle (`clipborg.app`) is the one to grant Accessibility and "Paste from Other Apps"
to, because macOS ties those grants to a bundle. To run the daemon from it at login, point the
LaunchAgent at `/Applications/clipborg.app/Contents/MacOS/clipborg-daemon`.

## Try it

```sh
clipborg init     # optional: write a starter config
clipborg list
clipborg tui
```

Bind `clipborg-gui` to a hotkey in your launcher to open the popup.
