#!/bin/sh
# Assemble clipborg.app around the daemon. Run this on a Mac.
#
# The bundle exists for one reason: TCC identity is a bundle id (see docs/PLAN-macos-capture.md,
# Decision 2). A bare CLI cannot be granted "Paste from Other Apps" or Accessibility in any way
# that survives a restart, because there is nothing stable for the OS to attach the grant to.
#
# The result is still a daemon — LSUIElement, no window, no dock icon. Only the *daemon* is
# bundled; `clipborg tui`, `clipborg copy` and the rest stay a plain binary on PATH, because
# nothing else reads the pasteboard and nothing else needs the OS to have an opinion about it.
#
#   ./packaging/macos/bundle.sh [--sign IDENTITY]
#
# Unsigned is fine for a machine you control: macOS will still let you grant permissions to an
# ad-hoc signed bundle. It is signed here anyway (ad-hoc by default) because an *unsigned* binary
# gets its TCC grants revoked every time the binary changes, which during development is
# constantly.
#
# NOT YET RUN ON A MAC. This is written from the docs; treat the first execution as part of the
# hardware checklist, not as a step that is known to work.
set -eu

SIGN_ID="-" # ad-hoc
while [ $# -gt 0 ]; do
    case "$1" in
    --sign)
        SIGN_ID="$2"
        shift 2
        ;;
    *)
        echo "usage: $0 [--sign IDENTITY]" >&2
        exit 2
        ;;
    esac
done

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
app="$root/target/clipborg.app"

cargo build --release --manifest-path "$root/Cargo.toml"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$root/packaging/macos/Info.plist" "$app/Contents/Info.plist"

# The bundle's executable is the same binary, invoked as the daemon. One crate, two products:
# a wrapper is what lets `clipborg.app` mean "the daemon" without a second build target.
cat >"$app/Contents/MacOS/clipborg-daemon" <<'EOF'
#!/bin/sh
exec "$(dirname "$0")/clipborg" daemon
EOF
chmod +x "$app/Contents/MacOS/clipborg-daemon"
cp "$root/target/release/clipborg" "$app/Contents/MacOS/clipborg"

codesign --force --deep --sign "$SIGN_ID" "$app"

echo "built $app"
echo
echo "Run it once so macOS learns it exists, then grant it:"
echo "  open -a $app          # or: $app/Contents/MacOS/clipborg-daemon"
echo "  System Settings → Privacy & Security → Paste from Other Apps → clipborg → allow"
echo "  System Settings → Privacy & Security → Accessibility → clipborg  (optional: window titles)"
echo
echo "To have it start at login, add it to Login Items, or write a launchd plist pointing at"
echo "$app/Contents/MacOS/clipborg-daemon — launchd must launch the *bundle's* executable, not"
echo "the bare binary, or the permission grants won't apply to it."
