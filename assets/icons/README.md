# clipborg icons

clipborg's head: the hooded Cyborg from the clipborg comic, with the steel clip plate over his
eyes (clip slot at the top, broken lower edge) and his grin bare.

All `line/` SVGs use `currentColor`, so one file renders in any colour (CSS, a theme, or `sed`).

| File | What |
|---|---|
| `clipborg-flat-1024.png` | **The app icon.** Flat colour, no shading — every area between the ink lines is one solid fill. Source of the `hicolor/` set. |
| `clipborg-shaded-1024.png` | The same head with its shading (diagonal highlight on the plate, tonal hood). |
| `clipborg-ink.svg` | Colourless: black line art on a white silhouette. Holds on light and dark backgrounds. |
| `clipborg-orange.svg` | Orange (`#ff6600`) silhouette with warm-black ink — the popup's accent colour. |
| `line/clipborg-line-ink.svg` | Line art: the comic's ink traced — varying line weight, solid shadow masses. 48 px and up. |
| `line/clipborg-line-s{1,2,3}-{medium,bold}.svg` | Line art, hand-drawn monoline, simplest at S3. **S1**: plate, rivets, three jags, chin, grin. **S2**: hood, plate with clip slot, one notch, grin. **S3**: S2 with the grin reduced to an arc. Bold for 16–24 px and tray/status use, medium above that. |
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
flattened per ink-enclosed region, and traced with potrace for the filled SVGs and the ink line art. The monoline line art is drawn by hand (SVG paths over a grid on the flat icon): automatic tracing lost the grin every way it was tried. Editing the reference
rather than generating from a text prompt is deliberate — a text prompt draws him as a full
welder's helmet and loses the jaw, which is the character's one human feature.
