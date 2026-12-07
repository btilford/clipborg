#!/bin/sh
# Assemble clipborg.app (the daemon) and clipborg-gui.app (the popup), each with the clipborg
# icon. Run this on a Mac.
#
# The daemon bundle exists because TCC identity is a bundle id: a bare CLI cannot be granted
# "Paste from Other Apps" or Accessibility in any way that survives a restart, because there is
# nothing stable for the OS to attach the grant to. It is still a daemon: LSUIElement, no window,
# no dock icon. `clipborg tui`, `clipborg copy` and the rest stay a plain binary on PATH.
#
# The popup bundle gives clipborg-gui a name and an icon the OS can show, and something
# `open -a clipborg-gui` can start. It is also LSUIElement: a picker, not a dock app.
#
#   ./packaging/macos/bundle.sh [--install] [--sign IDENTITY]
#
# --install copies both bundles into /Applications (or ~/Applications if that is not writable),
# so they show up in Finder, Launchpad and Spotlight.
#
# Output: target/clipborg.app and target/clipborg-gui.app. Signed ad-hoc by default, which is
# enough for a machine you control; macOS lets you grant permissions to an ad-hoc signed bundle,
# but revokes them when the binary changes. Pass --sign with a Developer ID to keep them.
set -eu

SIGN_ID="-" # ad-hoc
INSTALL=0
while [ $# -gt 0 ]; do
    case "$1" in
    --install)
        INSTALL=1
        shift
        ;;
    --sign)
        SIGN_ID="$2"
        shift 2
        ;;
    *)
        echo "usage: $0 [--install] [--sign IDENTITY]" >&2
        exit 2
        ;;
    esac
done

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
out="$root/target"
daemon_app="$out/clipborg.app"
gui_app="$out/clipborg-gui.app"
icon_src="$root/assets/icons/flat-1024.png"

cargo build --release --manifest-path "$root/Cargo.toml" --workspace

# Icon: assets/icons/flat-1024.png -> clipborg.icns, with sips and iconutil (both ship with macOS).
iconset="$out/clipborg.iconset"
rm -rf "$iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$icon_src" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "$icon_src" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
icns="$out/clipborg.icns"
iconutil -c icns "$iconset" -o "$icns"

# The daemon bundle's executable is the same binary, invoked as the daemon. One crate, two
# products: a wrapper is what lets `clipborg.app` mean "the daemon" without a second build target.
rm -rf "$daemon_app"
mkdir -p "$daemon_app/Contents/MacOS" "$daemon_app/Contents/Resources"
cp "$root/packaging/macos/Info.plist" "$daemon_app/Contents/Info.plist"
cp "$icns" "$daemon_app/Contents/Resources/clipborg.icns"
cat >"$daemon_app/Contents/MacOS/clipborg-daemon" <<'WRAP'
#!/bin/sh
exec "$(dirname "$0")/clipborg" daemon
WRAP
chmod +x "$daemon_app/Contents/MacOS/clipborg-daemon"
cp "$out/release/clipborg" "$daemon_app/Contents/MacOS/clipborg"
codesign --force --deep --sign "$SIGN_ID" "$daemon_app"

rm -rf "$gui_app"
mkdir -p "$gui_app/Contents/MacOS" "$gui_app/Contents/Resources"
cp "$root/packaging/macos/Info-gui.plist" "$gui_app/Contents/Info.plist"
cp "$icns" "$gui_app/Contents/Resources/clipborg.icns"
cp "$out/release/clipborg-gui" "$gui_app/Contents/MacOS/clipborg-gui"
codesign --force --deep --sign "$SIGN_ID" "$gui_app"

echo "built $daemon_app"
echo "built $gui_app"

if [ "$INSTALL" = 1 ]; then
    dest=/Applications
    [ -w "$dest" ] || { dest="$HOME/Applications"; mkdir -p "$dest"; }
    for app in "$daemon_app" "$gui_app"; do
        name=$(basename "$app")
        rm -rf "$dest/$name"
        cp -R "$app" "$dest/$name"
        /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$dest/$name"
    done
    daemon_app="$dest/clipborg.app"
    gui_app="$dest/clipborg-gui.app"
    echo "installed into $dest"
fi
echo
echo "Run the daemon once so macOS learns it exists, then grant it:"
echo "  open -a $daemon_app   # or: $daemon_app/Contents/MacOS/clipborg-daemon"
echo "  System Settings → Privacy & Security → Paste from Other Apps → clipborg → allow"
echo "  System Settings → Privacy & Security → Accessibility → clipborg  (optional: window titles)"
echo
echo "Open the popup with: open -a $gui_app   (bind that to a hotkey in your launcher)"
echo
echo "To start the daemon at login, add $daemon_app to Login Items, or point a LaunchAgent at"
echo "$daemon_app/Contents/MacOS/clipborg-daemon: launchd must launch the *bundle's* executable,"
echo "not the bare binary, or the permission grants won't apply to it."
