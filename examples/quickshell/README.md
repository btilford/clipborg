# Quickshell clipboard dialog

A [quickshell](https://quickshell.org) GUI for clipvault: fullscreen wlr-layershell
overlay, search + flat/tree list + preview pane + actions + LLM prompts + pin +
delete + bulk delete. Feature parity with `clipvault tui`, over the same IPC
socket — no shared state beyond `$XDG_RUNTIME_DIR/clipvault.sock`.

Tested against **quickshell 0.3.0**.

## Try it

[`example-shell/`](example-shell/) is a complete, runnable quickshell config that
hosts nothing but this dialog. With the clipvault daemon running:

```sh
QML_IMPORT_PATH=$PWD/examples/quickshell qs -p examples/quickshell/example-shell
qs -p examples/quickshell/example-shell ipc call clipboard toggle
```

Four small files, and each one is a thing you'll need in your own shell:

| File | What it's for |
|---|---|
| [`Clipboard.qml`](example-shell/Clipboard.qml) + [`qmldir`](example-shell/qmldir) | A singleton holding `shown`. The dialog doesn't own its visibility — you do. |
| [`ClipboardHistory.qml`](example-shell/ClipboardHistory.qml) | **The customization point.** A wrapper that fills in state, screen, theme and decoration. |
| [`shell.qml`](example-shell/shell.qml) | Loads the wrapper and exposes an `IpcHandler` so a keybind can toggle it. |

## Add it to your own shell

**1. Put this directory on the QML import path**, so `import Clipvault` resolves.
From your compositor's environment, so any `qs` the session starts inherits it —
Hyprland:

```
env = QML_IMPORT_PATH,/path/to/clipvault/examples/quickshell
```

**2. Wrap the dialog** in a component of your own (copy
[`ClipboardHistory.qml`](example-shell/ClipboardHistory.qml) and edit). At minimum
it needs state to be driven by:

```qml
import Clipvault

ClipboardDialog {
    shown: Clipboard.shown              // your singleton
    onCloseRequested: Clipboard.close() // Escape, click-away, action taken
}
```

Everything else — `targetScreen`, `theme`, the effect hooks — is optional; see
[Properties](#properties) below. Keeping your changes *in the wrapper* is the
point: the dialog's behaviour, keys and IPC then arrive with `git pull` instead
of being re-diffed by hand against a fork.

**3. Load the wrapper from your shell, through a `LazyLoader`:**

```qml
ShellRoot {
    LazyLoader {
        loading: true
        source: "ClipboardHistory.qml"
    }

    IpcHandler {
        target: "clipboard"
        function toggle(): void { Clipboard.toggle(); }
    }
}
```

The `LazyLoader` is not ceremony. `import Clipvault` is a hard failure when the
module isn't on the import path (a machine where you haven't cloned this repo,
a typo'd env var), and a failed import inside an *inlined* component aborts the
entire config — your bar, your launcher, everything. Inside a `LazyLoader` it
costs you the dialog and nothing else.

**4. Bind a key.** Hyprland:

```
bind = SUPER, V, exec, qs ipc call clipboard toggle
```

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

## Keeping it in dotfiles

If your shell is stow-managed dotfiles, the wrapper is the only file that belongs
there; this repo stays canonical for the dialog itself. Two things learned doing
exactly that:

- **Make the import-path env idempotent.** `hyprctl reload` re-runs the Hyprland
  config with the env it exported last time already set, so appending to
  `QML_IMPORT_PATH` unconditionally stacks a duplicate copy on every reload. Check
  before you append.
- **Give the clone path an escape hatch** (an env var the session can override), so
  a machine that keeps the checkout somewhere else — or doesn't have it at all —
  degrades to "no clipboard dialog" instead of "no shell".

If something you need can't be expressed through the properties above, widen the
seams here and send it upstream — don't fork the dialog back into your dotfiles.

## Keys

`?`-free by design: the footer is context-aware. Search is the default input;
`Enter` copies and closes; `Ctrl+A` actions; `Ctrl+L` LLM prompts (`h` overrides
the harness, `t` runs it in a background tmux session, `c`/`i` copy or store a
result); `Ctrl+T` tree mode; `Alt+P` pin; `Ctrl+D` delete; `Ctrl+Shift+X` bulk
delete; `Tab` focuses the preview; `Esc` backs out one level, then closes.
