#!/bin/sh
# Install one clipborg icon variant as the app icon for the current user, so variants can be
# compared where an app icon actually shows: launcher, dock, task switcher.
#
#   assets/icons/install.sh flat                  # or: shaded, duotone, ink, orange, line-ink,
#   assets/icons/install.sh claude-line-s2-bold   #     claude-line-*  (see README.md)
#   assets/icons/install.sh claude-line-s2-bold --color '#c4622d'   # line art colour
#   assets/icons/install.sh --list
#
# Writes $XDG_DATA_HOME/icons/hicolor/{16..512}/apps/clipborg.png (and scalable/ for vector
# variants) plus the .desktop entries for the GUI popup and the TUI, replacing whichever
# variant was installed before. The
# popup's header icon is set separately: `icon = "…"` in gui.toml, or `:set icon=…`.
#
# Needs rsvg-convert for SVG variants and ImageMagick (`magick`) for PNG ones.
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
color='#ff6600'
variant=

while [ $# -gt 0 ]; do
    case $1 in
    --color) color=$2; shift 2 ;;
    --list)
        echo "shaded flat duotone ink orange line-ink"
        for f in "$here"/line/claude-line-*.svg; do basename "$f" .svg; done | tr '\n' ' '; echo
        exit 0 ;;
    -h|--help) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) variant=$1; shift ;;
    esac
done
[ -n "$variant" ] || { echo "usage: $0 VARIANT [--color HEX] | --list" >&2; exit 2; }

case $variant in
    shaded|flat|duotone) src="$here/$variant-1024.png"; kind=png ;;
    ink|orange)          src="$here/$variant.svg"; kind=svg ;;
    line-ink|claude-line-*) src="$here/line/$variant.svg"; kind=line ;;
    *) echo "unknown variant: $variant (try --list)" >&2; exit 2 ;;
esac
[ -f "$src" ] || { echo "missing $src" >&2; exit 1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if [ "$kind" = line ]; then
    sed "s/currentColor/$color/g" "$src" > "$tmp/clipborg.svg"
    src="$tmp/clipborg.svg"; kind=svg
fi

for s in 16 24 32 48 64 128 256 512; do
    dir="$data/icons/hicolor/${s}x${s}/apps"
    mkdir -p "$dir"
    if [ "$kind" = png ]; then
        magick "$src" -filter Lanczos -resize "${s}x${s}" -strip "$dir/clipborg.png"
    else
        rsvg-convert -w "$s" -h "$s" "$src" -o "$dir/clipborg.png"
    fi
done
scalable="$data/icons/hicolor/scalable/apps/clipborg.svg"
if [ "$kind" = svg ]; then
    mkdir -p "$(dirname "$scalable")"; cp "$src" "$scalable"
else
    rm -f "$scalable"   # a stale vector would win over the PNGs just written
fi

mkdir -p "$data/applications"
# Both front-ends get a launcher entry with the icon: the popup and the TUI.
cp "$here/../clipborg-gui.desktop" "$data/applications/clipborg-gui.desktop"
cp "$here/../clipborg.desktop" "$data/applications/clipborg.desktop"
gtk-update-icon-cache -f -t "$data/icons/hicolor" >/dev/null 2>&1 || true
update-desktop-database "$data/applications" >/dev/null 2>&1 || true
echo "installed $variant as the clipborg app icon ($data/icons/hicolor)"
