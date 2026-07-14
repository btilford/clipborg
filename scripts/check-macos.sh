#!/bin/sh
# Typecheck the macOS build from Linux.
#
# The macOS backend is written and compiler-verified on Linux (see docs/PLAN-macos-capture.md);
# the Mac is reserved for the questions a compiler can't answer. This is what keeps that honest:
# a stray `use` in ipc.rs or a wrong AppKit signature fails here, not on a borrowed laptop.
#
# Why it isn't just `cargo check --target aarch64-apple-darwin`: three dependencies build C in a
# build script (libsqlite3-sys, blake3, onig_sys — and ring, via ureq's TLS), and the system cc
# cannot target Darwin. zig can: it ships macOS libc headers and cross-compiles C with no Apple
# SDK. `cc-rs` then hands zig its own `--target=arm64-apple-macosx`, which zig rejects
# ("unknown architecture: 'arm64'"), so the CC has to be a wrapper that spells the target the way
# zig wants. cargo-zigbuild's `zig cc` shim does exactly that rewriting; the wrappers below are
# the same four lines it generates, written here so this script doesn't depend on the layout of
# somebody's cache directory.
#
# This is a *check*, not a test run: nothing macOS-specific executes on Linux, and it does not
# link — linking a Mac binary needs Apple's frameworks (libobjc), which zig does not ship.
#
# Requires: rustup target add aarch64-apple-darwin
#           zig (mise use -g zig@latest)
#           cargo install cargo-zigbuild
set -eu

TARGET=aarch64-apple-darwin

command -v zig >/dev/null 2>&1 || {
    echo "zig not found. Install it: mise use -g zig@latest" >&2
    exit 1
}
command -v cargo-zigbuild >/dev/null 2>&1 || {
    echo "cargo-zigbuild not found. Install it: cargo install cargo-zigbuild" >&2
    exit 1
}
rustup target list --installed | grep -qx "$TARGET" || {
    echo "rust std for $TARGET not installed. Install it: rustup target add $TARGET" >&2
    exit 1
}

wrappers=$(mktemp -d)
trap 'rm -rf "$wrappers"' EXIT

for tool in cc c++ ranlib; do
    # `zig ranlib` takes no target; cc and c++ do.
    case "$tool" in
    ranlib) args="" ;;
    *) args="-target aarch64-macos-none" ;;
    esac
    cat >"$wrappers/$tool" <<EOF
#!/bin/sh
exec cargo-zigbuild zig $tool -- $args "\$@"
EOF
    chmod +x "$wrappers/$tool"
done

exec env \
    CC_aarch64_apple_darwin="$wrappers/cc" \
    CXX_aarch64_apple_darwin="$wrappers/c++" \
    RANLIB_aarch64_apple_darwin="$wrappers/ranlib" \
    cargo check --target "$TARGET" "$@"
