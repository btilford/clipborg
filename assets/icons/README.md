# clipborg icons

clipborg's head: the hooded Cyborg from the clipborg comic, with the steel clip plate over his
eyes (clip slot at the top, broken lower edge) and his grin bare.

Every variant can be the popup's header icon (`icon = "…"` under `[theme]` in gui.toml, the
settings panel, or `:set icon=…`) and the desktop app icon (`install.sh`, below). Line art is
`currentColor`: the popup draws it in the theme's accent, `install.sh --color` picks one.
**The default is provisional** — `flat` for now; `shaded` vs `flat` is to be decided after trying
both on real desktops.

| Variant | File | What |
|---|---|---|
| `shaded` | `shaded-1024.png` | The Venice render, background removed. Diagonal highlight on the plate, tonal hood. |
| `flat` | `flat-1024.png` | **Current default.** Shading flattened: every area between the ink lines is one solid fill. Crispest at 16–48 px. |
| `duotone` | `duotone-1024.png` | The shaded render mapped to warm black → orange. Reads as rust. |
| `ink` | `ink.svg` | Colourless: black ink on a white silhouette. Holds on light and dark backgrounds. |
| `orange` | `orange.svg` | Orange (`#ff6600`) silhouette with warm-black ink. |
| `line-ink` | `line/line-ink.svg` | Line art: the comic ink traced — varying weight, solid shadow masses. 48 px and up. |
| `claude-line-{thin,medium,bold}` | `line/` | Hand-drawn monoline, full detail (tooth line, inner hood). |
| `claude-line-s1-{medium,bold}` | `line/` | Simplified: plate, rivets, three jags, chin, grin. |
| `claude-line-s2-{medium,bold}` | `line/` | Simpler: hood, plate with clip slot, one notch, grin. |
| `claude-line-s3-{medium,bold}` | `line/` | Simplest: S2 with the grin reduced to an arc. |
| `none` | — | No header icon. |

`header/*-64.png` are the raster variants at the size the popup embeds. `hicolor/` is the
default variant pre-rendered at 16–512 px, for packaging.

## Desktop testing

```sh
assets/icons/install.sh --list
assets/icons/install.sh shaded            # then look at the launcher / dock / task switcher
assets/icons/install.sh flat
assets/icons/install.sh claude-line-s2-bold --color '#ff6600'
```

Each run replaces the previous one under `$XDG_DATA_HOME/icons/hicolor/` and installs two
launcher entries, both `Icon=clipborg`:

- `clipborg-gui.desktop`, "clipborg GUI": the GPUI popup. Named after the GUI's Wayland app id, so
  docks and task switchers match the window to it.
- `clipborg.desktop`, "clipborg TUI": `clipborg tui`, `Terminal=true`. A launcher that ignores
  `Terminal=true` (QuickShell's `DesktopEntry.execute()` does) still works: `clipborg tui`
  started without a terminal opens one itself — `[terminal]`, then `$TERMINAL`, then ghostty.

## Where the icon appears

| Front-end | How |
|---|---|
| Launchers, docks, task switchers | the installed `clipborg` theme icon, via the two `.desktop` entries |
| GPUI popup header | embedded; `[theme] icon = "…"` in gui.toml picks the variant |
| QuickShell dialog header | `brandIcon` defaults to the installed `clipborg` theme icon (none if not installed) |
| TUI tab row | embedded `flat`, drawn only on a terminal with a graphics protocol (kitty, ghostty, wezterm, sixel, iTerm2); `[tui] brand_icon = false` turns it off |

## Provenance

- `shaded`: cropped from the comic's locked character reference and redrawn as a flat icon by
  a single image-edit call (Venice / FireRed). Editing the reference rather than generating from
  a text prompt is deliberate — a text prompt draws him as a full welder's helmet and loses the
  jaw, the character's one human feature.
- `flat`, `duotone`, `ink`, `orange`, `line-ink`: processed from `shaded` by script —
  background removal, per-region flattening, colour mapping, potrace.
- `claude-line-*`: drawn by hand as SVG paths over a grid on `flat` (by Claude, hence the
  prefix). Automatic tracing lost the grin every way it was tried.
