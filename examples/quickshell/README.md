# Quickshell clipboard dialog

A [quickshell](https://quickshell.org) GUI for clipvault: fullscreen wlr-layershell
overlay, search + flat/tree list + preview pane + actions + LLM prompts + pin +
delete + bulk delete. Feature parity with `clipvault tui`, over the same IPC
socket — no shared state beyond `$XDG_RUNTIME_DIR/clipvault.sock`.

Tested against **quickshell 0.3.0**.

## Use it

Put this directory on the QML import path, so `import Clipvault` resolves:

```sh
QML_IMPORT_PATH=/path/to/clipvault/examples/quickshell qs
```

(Export it from your compositor's environment instead if the shell is started by
the session — Hyprland: `env = QML_IMPORT_PATH,/path/to/...`.)

Then instantiate the dialog in your shell. It does not own its own visibility:
you drive `shown`, and it asks to be dismissed via `closeRequested`.

```qml
import Quickshell
import Clipvault

ShellRoot {
    ClipboardDialog {
        shown: Clipboard.shown            // your own state singleton
        onCloseRequested: Clipboard.close()
    }

    IpcHandler {
        target: "clipboard"
        function toggle(): void { Clipboard.toggle(); }
    }
}
```

`qs ipc call clipboard toggle` now opens the history — bind that to a key
(Hyprland: `bind = SUPER, V, exec, qs ipc call clipboard toggle`).

## Properties

| Property | Default | Purpose |
|---|---|---|
| `shown` | `false` | Host-driven visibility. The dialog never hides itself. |
| `closeRequested()` | — | Signal: Escape, click-away, or an action that dismisses. |
| `socketPath` | `$XDG_RUNTIME_DIR/clipvault.sock` | clipvault IPC socket. |
| `targetScreen` | `null` (default screen) | Which monitor to appear on. |
| `theme` | bundled `Theme` | Design tokens — see below. |
| `boxEffect` | `null` | Component filled into the dialog frame. |
| `boxUnderlay` | `null` | Component placed below the frame (bind it to `boxItem`). |
| `highlightEffect` | `null` | Component drawn behind the selected row. |

Nothing here imports `Quickshell.Hyprland`, so it runs on any wlroots compositor.
`targetScreen` takes any quickshell screen object (on Hyprland,
`Hyprland.focusedMonitor?.screen`).

## Theming

Pass any object exposing the same keys as [`Clipvault/Theme.qml`](Clipvault/Theme.qml)
(`bg`, `surface`, `surfaceOpacity`, `fg`, `subtext`, `accent`, `radius`, `pad`,
`fontSize`, `fontUi`, `fontMono`, `animMed`) — typically your shell's existing
theme singleton:

```qml
ClipboardDialog { theme: Theme }   // your shell's Theme
```

The three `*Effect` hooks exist so a shell can paint the dialog in its own idiom
(shaders, glows, reflections) without forking the QML. Left null the dialog
renders plain. `boxUnderlay` gets the frame via `boxItem`:

```qml
ClipboardDialog {
    id: dialog
    highlightEffect: Component { MyGlow { radius: 4 } }
    boxUnderlay:     Component { MyReflection { sourceItem: dialog.boxItem } }
}
```

## Wrapping this from a dotfiles repo

Keep this repo canonical and let your dotfiles hold only host glue — where the
dialog shows, what drives it, how it's painted. A wrapper component that
subclasses `ClipboardDialog` and fills in `shown`/`theme`/effects is enough; the
dialog's behaviour, keys and IPC then arrive with `git pull` instead of being
re-diffed by hand.

Two things that make this survive real machines:

- **Load the wrapper through a `LazyLoader`.** `import Clipvault` is a hard
  failure if the clone isn't there, and a failed import in an inlined component
  takes down the entire shell config. Inside a `LazyLoader` it only costs you the
  dialog.
- **Point `QML_IMPORT_PATH` at the clone from the session environment**, with an
  escape hatch for machines that keep the checkout elsewhere.

If something can't be expressed through the seams above, widen the seams here —
don't fork the dialog back into your dotfiles.

## Keys

`?`-free by design: the footer is context-aware. Search is the default input;
`Enter` copies and closes; `Ctrl+A` actions; `Ctrl+L` LLM prompts (`h` overrides
the harness, `t` runs it in a background tmux session, `c`/`i` copy or store a
result); `Ctrl+T` tree mode; `Alt+P` pin; `Ctrl+D` delete; `Ctrl+Shift+X` bulk
delete; `Tab` focuses the preview; `Esc` backs out one level, then closes.
