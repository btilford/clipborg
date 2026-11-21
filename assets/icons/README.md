# clipborg icons

clipborg's head: the hooded Cyborg from the clipborg comic, with the steel clip plate over his
eyes (clip slot at the top, broken lower edge) and his grin bare.

| File | What |
|---|---|
| `clipborg-flat-1024.png` | **The app icon.** Flat colour, no shading — every area between the ink lines is one solid fill. Source of the `hicolor/` set. |
| `clipborg-shaded-1024.png` | The same head with its shading (diagonal highlight on the plate, tonal hood). |
| `clipborg-ink.svg` | Colourless: black line art on a white silhouette. Holds on light and dark backgrounds. |
| `clipborg-orange.svg` | Orange (`#ff6600`) silhouette with warm-black ink — the popup's accent colour. |
| `hicolor/NxN/apps/clipborg.png` | The flat icon at 16–512 px, laid out for `$XDG_DATA_HOME/icons/hicolor/`. |

Install for the current user (Linux):

```sh
cp -r assets/icons/hicolor ~/.local/share/icons/
cp assets/clipborg-gui.desktop ~/.local/share/applications/
gtk-update-icon-cache ~/.local/share/icons/hicolor 2>/dev/null || true
```

## Provenance

Cropped from the comic's locked character reference and redrawn as a flat icon by a single
image-edit call (Venice / FireRed), then finished by hand-written scripts: background removed,
flattened per ink-enclosed region, and traced with potrace for the SVGs. Editing the reference
rather than generating from a text prompt is deliberate — a text prompt draws him as a full
welder's helmet and loses the jaw, which is the character's one human feature.
