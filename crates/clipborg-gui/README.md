# clipborg-gui

A cross-platform, keyboard-driven clipboard-history popup for the clipborg daemon,
built in [GPUI](https://www.gpui.rs/). It is modelled on the QuickShell dialog
(`examples/quickshell/Clipborg/ClipboardDialog.qml`) and does not replace it.

**Status: prototype.** It runs on Linux under Wayland (verified on Hyprland). X11 and macOS
are written for but have not run. The shader effects are out of scope.

```sh
cargo run -p clipborg-gui            # summon; run again to dismiss
clipborg-gui --help
```

It talks to the daemon **only** over `clipborg.sock`, using the request and response types in
`crates/clipborg-ipc`. It never opens the database.

## Summon model

`clipborg-gui` is a toggle. The first launch opens the popup and binds
`$XDG_RUNTIME_DIR/clipborg-gui.sock`. A second launch finds that socket, tells the open popup
to close, and exits. No process stays resident: each summon is a fresh window. Launch to mapped surface measured
~200 ms for a release build and ~430 ms for a debug build on Hyprland. That is good enough
for a prototype; a resident mode that shows and hides one window is the obvious next step if
it isn't. Bind it to the same key you would bind to
`qs ipc call clipboard toggle`.

The popup closes on **Esc** (from the top level; each sub-mode's Esc only leaves the sub-mode),
on **Enter** (after copying), and when it **loses focus**. Pass `--no-close-on-blur` while
debugging.

**Icon and launcher.** The icon is clipborg's head, in fifteen variants (see
`assets/icons/README.md`). All are embedded; `icon = "…"` under `[theme]` (or the settings
panel, or `:set icon=…`) picks the one in the popup's header, and line-art variants are drawn in
the theme's accent. `assets/icons/install.sh VARIANT` installs one as the desktop app icon. `assets/clipborg-gui.desktop`
is named after the window's Wayland app id, so docks and task switchers match the popup to it.

## Popup approach per platform

| Platform | How it floats | Verified |
|---|---|---|
| **Wayland (Hyprland, wlroots, KDE)** | `zwlr_layer_shell_v1` surface: `Layer::Overlay`, no anchors (the compositor centres it), namespace `clipborg-gui`, `KeyboardInteractivity::OnDemand`. **No window rule needed:** a layer surface is not a toplevel, so tiling, decoration and z-order rules don't apply. Use `layerrule` with namespace `clipborg-gui` for blur or animation. | Hyprland 0.57: surface on the overlay layer, centred, gets keyboard focus on map, closes on focus loss. |
| **Wayland without layer-shell** (GNOME) | falls back to the X11 route below: an xdg toplevel | not yet run |
| **X11** (no `WAYLAND_DISPLAY`), or `--window` | `WindowKind::Dialog` without a parent: a WM-managed, undecorated, focusable window. **Not** `PopUp`: on X11, GPUI makes that an override-redirect NOTIFICATION window, and the WM never gives such a window keyboard focus. Staying on top is up to the WM. | `--window` on Hyprland: opens and toggles, but is **tiled**. Hyprland doesn't float a parentless dialog, so this route needs the rule below. X11 itself has not been run. |
| **macOS** | `WindowKind::PopUp` (GPUI makes it a floating panel) plus `ActivationPolicy::Accessory`, so the app has no Dock icon and no menu bar. | **Not type-checked.** `scripts/check-macos.sh -p clipborg-gui` fails inside `gpui-pre-apple`: its build.rs is `#[cfg(target_os = "macos")]` on the *build host*, so on Linux it never writes `stitched_shaders.metal`, and its `include_str!` breaks. GPUI for macOS can only be checked on a Mac. `clipborg-ipc` and the daemon do check for macOS. |
| **Windows** | Not supported yet. The daemon socket is a unix socket, and `clipborg-ipc`'s client is `cfg(unix)`. | — |

Why `OnDemand` and not `Exclusive`: `Exclusive` holds the keyboard. It is the setting that
locked the whole session when the QuickShell dialog failed to activate (see that file's
header comment). `OnDemand` still receives focus on map on Hyprland, and it is the mode that
lets focus leave, which close-on-blur depends on. `--window` forces an ordinary toplevel
instead of the layer surface. On Hyprland that toplevel needs a rule (app id `clipborg-gui`),
written here in the Lua config shape:

```lua
hl.window_rule({
  name = "clipborg-gui",
  match = { class = "^(clipborg-gui)$" },
  float = true,
  center = true,
  pin = true,              -- every workspace, above tiled windows
  no_screen_share = true,  -- it shows clipboard history
})
```

The default layer-surface route needs none of this. Blur comes from the app itself (below).
Keeping it out of screen sharing is a layer rule keyed on the namespace `clipborg-gui`.

## Theming

The tokens are the `Theme.qml` set: `bg`, `surface`, `surface_opacity`, `fg`, `subtext`,
`accent`, `radius`, `pad`, `font_size`, `font_ui`, `font_mono`, `anim_med`, plus `urgent` for
destructive confirms. **Sizing:** hint text is `font_size - 2`, never under 12px; row height, preview scroll step and the shell/settings overlay offsets grow with `font_size` (`clipborg_ipc::theme::{row_height, preview_line, overlay_top, overlay_bottom}`). The window default size is unchanged.
**Contrast guard:** after every layer, a `subtext` under 4.5:1 (WCAG AA)
on `bg` or `surface` is lightened towards `fg` until it passes both (`Colors::ensure_aa` in
`clipborg-ipc`, shared with the TUI), so hints stay readable on any wallust palette. The guard
runs after the wallust mapping and never changes it. Three layers apply, and later layers win:

1. **Defaults:** the values in `examples/quickshell/Clipborg/Theme.qml`.
2. **wallust:** a `colors.json` palette. It is mapped by `clipborg_ipc::theme::Colors::resolve`,
   the same code the TUI uses. It keeps the same slots as the dotfiles Theme.qml
   (`background`/`color0`/`foreground`/`color8`/`color12`/`color9`), the same `warm_base` and
   `pin_accent` pins, and the same per-slot fallbacks. The file is polled every 400 ms, so a
   wallpaper switch recolours the open popup. Polling rather than inotify, because wallust
   replaces the file by rename and polling works unchanged on macOS.
3. **`gui.toml` `[theme]`:** any token you set explicitly. `gui.toml` is watched too, so an
   edit applies to the open popup, opacity and backdrop included. A file that fails to parse
   keeps the last good config and shows the error in the status line.

**Translucency and backdrop.** The frame paints `surface` at `surface_opacity`. `backdrop`
decides what shows through, and changes apply live (GPUI's `set_background_appearance`):

| `backdrop` | Wayland | macOS | Windows | X11 |
|---|---|---|---|---|
| `blur` (default) | `ext-background-effect-v1`, else KDE blur; none on GNOME | `NSVisualEffectView` | GPUI's blur-behind | compositor's call |
| `mica`, `mica-alt` | = `blur` | = `blur` | Windows 11 Mica / Mica Alt | = `blur` |
| `none` | plain alpha | plain alpha | plain alpha | plain alpha |

Verified on Hyprland 0.57, which advertises `ext-background-effect-v1`, so no compositor rule
is needed. The blur region is rounded to `radius`. No protocol lets an app choose blur
**strength**: on Hyprland it is `decoration:blur:size` and `passes`, for every window. At
`surface_opacity = 1` the frame is opaque and no backdrop is requested.

Two gpui-kit defaults would otherwise get in the way, and both are overridden:
- Client-side decorations make its `Root` pad the window with a 20 px shadow inset and draw a
  1 px light window border, which shows as a white line round the frame. The popup asks for
  server decorations instead.
- `Root` paints the theme background opaque under everything, which would cancel
  `surface_opacity`. That token is set transparent.

`$XDG_CONFIG_HOME/clipborg/gui.toml`, every key optional:

```toml
[theme]
accent = "#ff6600"
surface_opacity = 0.85
backdrop = "blur"              # none | blur | mica | mica-alt
icon = "flat"                  # header icon: shaded, flat, duotone, ink, orange, line-ink, claude-line-*, none

font_mono = "JetBrains Mono"   # "monospace"/"sans-serif" are resolved through fontconfig

[wallust]
enabled = true                 # default: on when the palette file exists (TUI behaviour)
path = "~/.config/quickshell/wallust/colors.json"   # default: ~/.config/clipborg/colors.json
warm_base = true               # default: the daemon's [theme] warm_base
pin_accent = true              # default: the daemon's [theme] pin_accent
```

## Settings screen

Open it with `Ctrl-,`, the ⚙ in the header, or `clipborg-gui --settings`. It edits:
- opacity, backdrop, font size, corner radius, padding;
- the UI and mono fonts;
- the six colours: accent, background, surface, text, muted text, urgent;
- the wallust switches (follow wallust, which file, warm base, pin accent).

It works the way vim does. Enter in this popup means "copy and close" everywhere else, so it
never saves here:

| Mode | Keys |
|---|---|
| normal | `j`/`k` move (the list scrolls to follow) · `h`/`l` (←/→) step a number or choice · `Enter`/`i` type a value into any field · `r` reset to inherited · `:` command line · `Esc` leave (refused while edits are unsaved) |
| editing a field | a full text input (cursor, selection, paste), previewed live while the text parses. `Enter` applies, `Esc` restores, empty means inherited. Numbers are range-checked, not clamped (opacity 0.1–1, font size 8–32, radius 0–32, padding 0–48). Colours are `#rrggbb`, backdrop is `none`/`blur`/`mica`/`mica-alt`, and switches are `on`/`off`/`inherit` |
| `:` command line | the shared command line below. In the panel, `:q` & co. close the panel rather than the popup |

- Every change previews live on the popup itself. The panel sits over the preview pane with
  no dimming, so the list and frame behind it stay visible. `[+]` in the title means unsaved
  edits.
- Values set in gui.toml show in the accent colour. Inherited ones say where they come from:
  `(wallust)`, `(default)`, `(daemon)`, `(auto)`. Colours have a swatch.
- `:w` writes with `toml_edit`. Only this panel's keys are rewritten, an unchanged value is
  left alone, and a changed one keeps its inline comment. Comments, ordering and keys the
  panel doesn't manage survive. A gui.toml that doesn't parse is reported, not overwritten.
  The write goes through a temp file and a rename.

**Why in the popup and not a tray icon:** a tray icon needs a resident process, and the popup
deliberately has none; each summon is a fresh, short-lived window. The popup is also the thing
being themed, so it is the best preview there is.

## Command line

`:` opens a vim-style command line from anywhere: the list, the preview, the settings panel,
and the search field **while it is empty**. Typed mid-search, `:` is just a character, so
`foo:bar` still searches. While open it
takes every key. `Enter` runs, `Esc` / `Ctrl-C` cancels, `Tab` completes the command or option
name, and `↑`/`↓` recall this session's history. Errors use vim's wording (`E492`, `E518`,
`E37`, …).

| Command | Does |
|---|---|
| `:set opt=v`, `:set opt v`, `:set opt:v` | set an option, same names and checks as the settings panel, previewed at once |
| `:set opt+=n` / `opt-=n` | step a number (`opacity`, `fontsize`, `radius`, `padding`) |
| `:set opt?` (or bare `:set opacity`) | show the effective value and where it comes from |
| `:set opt&` | back to inherited |
| `:set wallust` / `nowallust` / `wallust!` / `invwallust` | switches: on / off / toggle |
| `:w` | save to gui.toml (same comment-preserving writer as the panel) |
| `:wq`, `:x` | save and close |
| `:q` | close; refused with E37 while `:set` changes are unsaved |
| `:q!` | discard and close |
| `:settings` | open the settings panel |
| `:tab urls`, `:tab 3` | switch tab by name or number |
| `:tree` | flat ⇄ tree |
| `:pin forever\|session\|none`, `:pin 24h` | pin the selected clip |
| `:delete`, `:d` | delete the selected clip |
| `:!cmd` | run a shell command on the selected clip, see below |
| `:yank`, `:save` | keep the last command's output: copy it, or store it as a clip |
| `:term cmd` | run a command in a terminal window (for interactive ones) |
| `:edit [editor\|builtin]` / `:gedit [editor]` | edit the clip in your terminal editor (or the popup's own) / your graphical editor; saved as a new clip |
| `:llm [PROMPT [?\|BACKEND]]` | LLM prompt list, or run a prompt (on a backend, or pick one with `?`); see LLM panel |
| `:fetch`, `:fe` | load the clip's remote images now (Ctrl-I); see Remote images |
| `:play`, `:pl` | play / pause the clip's media (Space in the preview); see Media |
| `:title [text]`, `:ti` / `:note [text]` / `:category [cat]`, `:cat` | the clip's own title, note or category override; no argument unsets it (a fetched title shows again). Stored by the daemon (`meta_edit`), the same values as `clipborg meta` and the TUI's `m` |
| `:tag TAG…` / `:untag TAG…` | add / remove tags (no spaces or commas; a leading `#` is dropped). `tag:X` in the search box filters by tag (`tag:a,b` = either), `sub:X` by subcategory (`sub:video` = every video site) |
| `:help` | one-line summary |

Options: `opacity`, `backdrop`, `fontsize` (`fs`), `radius`, `padding`, `font`, `mono`,
`accent`, `bg`, `surface`, `fg`, `subtext`, `urgent`, `wallust`, `wallust_path`, `warm_base`,
`pin_accent`. `:set` changes the open popup only, until `:w`.

### `:!cmd` — run a shell command on the selected clip

```
:!jq . %                  pretty-print a JSON clip
:!wc -l                   the clip arrives on stdin too
:!bat %                   % is a file with the right extension (.rs, .json, .md, …)
:!convert % -resize 50% /tmp/small.png     image clips: % is the image file
:!printf '%s\n' "$CLIPBORG_FILETYPE"         % inside a word is left for the shell
```

**The clip never becomes part of the command text.** It is untrusted data (anything ever
copied), and splicing it into `sh -c` would let a clip run itself. It reaches the command
three ways, none of them parsed by the shell:
- `%` becomes the single-quoted path of a file holding the clip. That is a private temp
  file (`$XDG_RUNTIME_DIR/clipborg-gui/`, directory 0700, file 0600, deleted when the
  command exits), or the image file for an image clip. Only a `%` standing as its own word
  expands (`cat %`, `<%`, `"$(cat %)"`), so `printf %s`, `date +%Y`, `50%` and `%20` reach
  the shell untouched. `\%` is always a literal `%`.
- stdin carries the clip's text.
- The environment carries `$CLIPBORG_ID`, `_KIND`, `_CATEGORY`, `_APP`, `_TITLE`, `_SOURCE`,
  `_FILETYPE`, `_FILE_PATH`, `_LINE_RANGE`, `_IMAGE`, and `_FILE` (what `%` expanded to).

A test feeds a clip of `$(touch …); echo pwned` through all three, and checks that it comes
out as text and that the file is never created.

**Confirm first.** Before running, the GUI asks the daemon (`inspect`) whether the clip
matches a credential pattern. That check always runs, whatever `skip_secrets` says. A
credential-shaped or pinned clip, or one the daemon couldn't check, gets a prompt: only `y`
runs; Enter and every other key cancel.

**Output.** Output appears in a block directly above the command line, which stays open. The
block grows to about 260 px, then scrolls (PgUp/PgDn). Its header shows the exit status, and
stderr is tinted. The output is **discarded by default**: `Esc` (or Backspace on an empty
line) closes the block, and nothing is stored or logged. To keep it:
- `Ctrl-Y` or `:yank` copies it. The clipboard then captures it like any copy, through the
  same credential filter.
- `Ctrl-S` or `:save` stores it as a clip with source `gui-command`. This goes through the
  daemon's `insert` op, which applies the same gates as `clipborg insert`, so a
  credential-shaped output is refused by name.

`Ctrl-C` stops a running command. Commands time out after 30 s, and each stream is capped at
256 KiB (drained past the cap, so a chatty command never blocks).

**Interactive programs need a terminal.** `:!` runs commands with piped input and output, so
anything that wants a terminal (`vim`/`nvim`, `less`, `man`, `htop`, `fzf`, `ssh`, `tmux`, …)
would sit there until the timeout. `:!` refuses those up front and suggests `:term` (or,
for a terminal editor, `:edit`). The check looks at the first word of each `|`/`&&`/`;` segment, after
`sudo`/`env`/`VAR=` prefixes. `command nvim …` gets past it on purpose. A `%` glued to other
characters (`%s`, `%:p`) in a command with no standalone `%` gets a note under the output,
because it is passed through untouched and is usually a typo for the clip.

### `:term`, `:edit`, `:gedit`

| Command | What it does |
|---|---|
| `:term cmd` | Runs `cmd` in a terminal window, with `%` and `$CLIPBORG_*` handled exactly as for `:!`. The window stays open on `[exit N — press Enter to close]`, like vim's `:terminal`. The popup closes, since the terminal takes the focus anyway. |
| `:edit [editor]`, `:e` | Edits the clip in your **terminal editor**: `[commands] editor`, then `$EDITOR`. It opens in the terminal and the popup closes. `:e hx` overrides the editor for one run. |
| `:edit builtin` | Edits it **in the popup**: gpui-component's code editor with line numbers, syntax highlighting, undo and search. `Ctrl-S` stores the text as a **new** clip (history is append-only; the original stays). `Esc` closes, and asks for a second `Esc` if there are unsaved edits. This is also what `:edit` does when no editor is configured at all (e.g. a fresh Mac), or with `editor = "builtin"`. |
| `:gedit [editor]`, `:ge` | Edits it in your **graphical editor**: `[commands] gui_editor` (IntelliJ, zed, code, …), opened directly. There is no environment fallback, because `$VISUAL` is a terminal editor as often as not. |

`:term`, `:gedit` and an external `:edit` run **detached**, in their own session, and outlive the popup. Their temp
file is handed over and removed by the terminal script or by the editor's tail:
`clipborg-gui --store-edit FILE --hash H`. That helper compares the file with the original,
stores it through the daemon's `insert` op (so a credential is refused, and the reason stays
on screen for 3 s), and deletes the file. `:edit` runs its editor in a terminal unless it is
one of the graphical editors listed below; `:gedit` runs its editor directly unless it is a
known terminal one (nvim, hx, …). Graphical editors
must **block until closed**, or the file is read back before you've edited it. `--wait` / `-f`
/ `--block` is added automatically for the JetBrains launchers (idea, pycharm, rustrover,
goland, webstorm, clion, phpstorm, rider, datagrip, and their `bin/*.sh`), code, codium, zed, subl, gvim,
mvim, kate and gnome-text-editor. JetBrains' `--wait` returns when the file's tab closes, not
when the IDE quits. The `$CLIPBORG_*`
variables travel inside the script as quoted `export`s, because a single-instance terminal may
not pass its environment through.

```toml
[commands]
terminal = "ghostty"   # run as `ghostty -e sh -c …`; unset = the daemon's `terminal`, $TERMINAL, ghostty
editor = "nvim"        # :edit — terminal editor; "builtin" = the popup's; unset = $EDITOR, then builtin
gui_editor = "idea"    # :gedit — graphical editor; no fallback
```

The daemon's `config` op now also serves its `terminal`, so `:term` opens the same terminal as
your terminal-mode actions.

Tested end to end with stand-in scripts named `nvim` and `idea`, plus a fake terminal. `nvim`
was routed through the terminal, `idea` ran directly with `--wait`, and both edits were stored
with source `gui-edit` and the clip's filetype. The test also covered `:term`'s script with `jq`
reading `%` and the env, the unchanged-edit no-op, and the temp-file cleanup.

`clipborg-gui -c CMD` runs a command once the history has loaded, like vim's `-c`. It can be
repeated: `-c 'set opacity 0.6' -c '!wc -l %'`.

The `inspect` and `insert` ops are new in this branch. Against an older daemon, every `:!`
asks for confirmation ("couldn't be checked") and `:save` fails.

## Components

[gpui-kit](https://gpui-kit.com) `=0.10.0` provides GPUI (`gpui-pre =0.3.12`), gpui-base and
gpui-component. From gpui-component this crate uses the **Input** (the search field: IME,
selection, clipboard, caret) and the **Theme** global (the input and scrollbars take their
colours from the tokens), and the **Markdown `TextView`** with its **syntect** highlighter
backend for the preview (see Preview below). The list is GPUI's own `uniform_list`, which is virtualised. It is
not gpui-component's `List`, because that delegate owns its own search box and key handling,
and both would fight the QML key map. Everything else is plain `div`s.

## Preview

With the preview focused (`Tab` from the list), only its own keys act: `j`/`k`/arrows,
`PgUp`/`PgDn`, `Ctrl-D`/`Ctrl-U`, `g`/`G` scroll, `/` returns to the filter, and media clips add
Space / `←` `→` / `m`. Everything else, including `Enter` and the `Ctrl`/`Alt` bindings, is
swallowed on purpose, exactly as in the QuickShell dialog. `Tab`, `Esc`, `:`, `Ctrl-I` and
`Ctrl-Space` (media play / pause) still work. `Shift-Tab` goes back to the list, `Tab` or `/` to the filter.

Text clips render as one of three things, chosen by `src/preview.rs`:

| Shown as | When |
|---|---|
| **Markdown** | `filetype` is `markdown`, or the text has a standalone heading, a fence, a checkbox or a link plus enough other Markdown structure. A run of `#` lines is a comment block, not headings, and bullets alone are not enough, because YAML lists look the same. |
| **Highlighted code** | `filetype` is set (nvim yanks, the TUI's rule), or the content sniffs as code: a shebang, valid JSON, XML/HTML, a diff, config files (TOML / INI / YAML), keyword shapes (Rust, Python, Lua, Go, SQL, JS), or a shell command line. A `code` clip that names no language still gets a code block. |
| **Plain text** | everything else, and anything over 128 KiB |

Markdown and code both go through gpui-component's Markdown `TextView`. Code is wrapped in a
fence whose info string is the language, and the fence is longer than any backtick run inside
the clip. The **syntect** backend (cargo feature `syntect` on gpui-component) highlights it,
in gpui-component's dark or light syntax palette, picked from `bg`'s luminance. Syntect is
already in the workspace for the TUI, and it covers every language with one feature, where
the tree-sitter backend would need a grammar crate for each. Images render from the entry's
`image_path`.

**Images never load from the network in the preview.** GPUI's `img()` would otherwise fetch a
URI through the app's HTTP client, so previewing a copied tracking pixel would tell its host what
you copied. Two guards, the structural one first: the preview's Markdown `TextView` resolves an
image only when it names a local file (an absolute path or a `file://` URI) and refuses every
other scheme — `http`, `https`, `data`, `ftp`, … (`preview::local_image_path`). Before that, the
Markdown is rewritten with the same rules as the QuickShell dialog (`preview::disarm_images`).
Only true fenced code blocks stay literal, by CommonMark's strict rules (opener: up to 3 spaces,
then 3+ backticks with no backtick later on the line, or 3+ tildes; closer: the same character,
at least as long, only whitespace after; an unclosed fence runs to the end). Everywhere else,
indented lines and inline code spans included, a `[![badge](img)](url)` becomes `[🖼 badge](url)`,
any other `![` not preceded by `\` becomes `[🖼 `, and raw `<img>` tags, in any case and even
spanning lines, become `🖼`. Then raw HTML is escaped: the `<` of any tag with attributes (Qt's
reader fetches `background="…"` and CSS `url(…)`), of `<style>` / `<link>`, and of any tag at
the start of a line (it would open an HTML block, turning a following fence into raw HTML)
becomes `&lt;`; inline tags without attributes, like `<b>` or `<br>`, stay. Seeing `[🖼 x](y)`
inside a code span is the accepted cost. Image clips that are GIF or WebP animate (GPUI's
`img()` plays their frames, unless the system asks for reduced motion).

### Remote images (opt-in)

`[remote] preview_images` in clipborg's `config.toml` (served by the `config` op, so both GUIs
obey one switch) turns remote images on, **through the daemon**: this process still never opens
a network connection. Ctrl-I / `:fetch` (or, in `on` mode, selecting the clip) sends the
daemon's `fetch` op on its own connection; the daemon applies its rules — never for a clip that
looks like a credential, http(s) only, no `user:pass@` or token-bearing URLs, no localhost /
private / link-local / `.local` addresses (on every resolved address and every redirect) unless
allowlisted, a timeout, a size cap, no cookies — downloads into a private cache under the image
store (deleted with the clip), and answers with local paths. `preview::disarm_images_with`
then keeps exactly those images, as `file://` URIs of the cached files, which the
`local_image_path` guard already accepts; everything else stays a `🖼` link.

| Mode | Behaviour |
|---|---|
| `off` (default) | nothing is fetched; a dim line over the preview says `set [remote] preview_images = "ask" for remote images`, and Ctrl-I / `:fetch` say the same |
| `ask` | a line over the preview says `🖼 3 remote images · Ctrl+I or :fetch to load`; nothing loads until you ask |
| `on` | the clip's images are fetched as soon as it is previewed |

The image set is `clipborg-ipc`'s `remote::image_spans` (inline `![](…)` images and `<img src>`
tags outside fenced code, at most 16) — the same function the daemon fetches from, so what is
fetched and what is swapped in cannot disagree. Reference-style images stay links. Pressing
Ctrl-I while a clip's preview is still loading fetches once it lands, which is also what makes
`-c fetch` work.

### URL cards (opt-in)

A `url` clip (one http(s) URL) gets a card instead: a screenshot of the page's first screen,
then its title, `site · host` and description, over the URL itself. `[remote] page_thumbnails`
(`off`/`ask`/`on`, same keys as images: Ctrl-I / `:fetch`) governs it; while it is `off` a URL
clip shows `set [remote] page_thumbnails = "ask" for page previews`. **There is no embedded
web view** — `gpui-webview` refuses native Wayland, and the QuickShell dialog's QtWebEngine
crashes QuickShell — so the card is an image in both GUIs. The daemon makes it: it reads the
page's `og:` / `twitter:` / `<title>` metadata under the fetch rules, then runs a headless
Chromium-family browser (`[remote] screenshot_browser`, or the first of chromium /
google-chrome / brave on `PATH`) with a throwaway profile and the sandbox on, pinned to the
address the rules checked, at `screenshot_width` CSS pixels by the pane's shape. Without a
browser the card uses the page's `og:image`. The page's own subresources, and any further
navigation it makes (a script or meta redirect), are the browser's, as in any browser; the
rules cover the page URL and its redirects. Open the page
with Ctrl-A. With `[remote] metadata = "ask"` or `"on"` the card's title, site and
description are also saved on the entry: the list row shows the title, search finds it, and
the card shows them before any fetch (the thumbnail still needs Ctrl-I). `"on"` also reads a
newly copied URL's page in the background. A title you set (`:title`) is never replaced.

Video pages are different: a screenshot of a player (or a consent wall) is the wrong picture.
YouTube, Rumble and Vimeo cards come from their oEmbed endpoints (title, channel, thumbnail),
asked with a canonical URL so share trackers like `?si=` never leave the machine; YouTube falls
back to its per-video thumbnail. Twitch, Dailymotion, Odysee and other video hosts use their
page metadata — OpenGraph, Twitter cards, JSON-LD (`VideoObject`) or schema.org microdata —
and every video card shows the site's own image, with the screenshot as the fallback.

### Media

A clip that is a path to a local media file (`.mp4`, `.webm`, `.mkv`, `.mov`, `.mp3`, `.ogg`,
`.opus`, `.flac`, `.wav`, `.m4a`, …) gets a player in the preview (`player.rs`): GStreamer's
`playbin` plays it with its own audio sink, and its video goes through `videoconvert` into an
`appsink` that asks for BGRA — the byte order gpui uploads — so each frame is painted as a
`RenderImage` with no conversion in Rust; the texture a new frame replaces is dropped from the
atlas right away, and the last one when the player closes. **Nothing is opened until you
press Space** — opening a stream is already a network request, and a file is opened only if
its first bytes are a media container (a playlist saved as `.mp4` would make GStreamer fetch
its segments) — and nothing autoplays: in preview focus the first Space opens and starts it,
then Space plays / pauses, ←/→ seek 5 s and m mutes; `:play` does what Space does. Moving to
another clip closes it, and a Space pressed while a preview was loading is forgotten if you
move on.

**Ctrl-Space does what Space does from any pane** — filter, list or preview — on the selected
media clip (the player only ever holds the selected clip, so that is also the one playing). With
no media clip selected it does nothing and the filter gets no space. While a clip is open the
status line, in every pane, says `▶ playing · Ctrl+Space pause`, `⏸ paused · Ctrl+Space play`
or, once it has run out, `■ ended · Ctrl+Space replay`, which also covers audio-only clips, which
have no video surface. The hint stays out of the way while a clip is still loading (Space pressed,
not started yet) and while a status message is up. If an input method (fcitx5,
ibus) grabs `Ctrl-Space`, `:play` / `:pl` still works.

A URL clip plays too when `[remote] media = "ask"`: Space asks the daemon (`fetch kind=media`,
yt-dlp under the fetch rules), which downloads into the clip's cache, and the player opens the
local file (separate video and audio merged by ffmpeg, if installed — else audio only); with
`media_delivery = "stream"` it opens the stream URL instead. A stream is only
ever opened on that key press, because even a paused stream fetches. The rules cover the page
URL; yt-dlp follows redirects and embedded media URLs itself.

The player is the `media` feature, on by default. It needs GStreamer 1.x at build time
(`gstreamer`, `gst-plugins-base` development files) and at run time, plus decoders for what
you play (`gst-plugins-good`, `gst-libav` for H.264 / AAC). `cargo build --no-default-features`
builds the popup without it; Space then says so. It is written for clipborg rather than taken
from `gpui-video-player`, which pins a different `gpui-pre` than this crate.

## App icons

Each row carries the icon of the app it was copied from, found the freedesktop way, as the
QuickShell dialog does (`src/appicon.rs`): app_class (the Wayland app id) → `.desktop` entry →
its `Icon=` → a file in the icon theme. The `Icon=` matters: `brave-browser`'s icon is
`brave-desktop`. Matching is lenient, since app ids and desktop-file ids disagree on case and
reverse-DNS prefixes: exact id, then case-insensitive id, then `StartupWMClass`, then the last
reverse-DNS component (`org.gnome.Nautilus` for `nautilus`). The themes searched are the
current one (kdeglobals, GTK's settings.ini, gsettings) and what it inherits, then `hicolor`,
`Adwaita`, `breeze`, then `pixmaps`; each theme's `index.theme` says where each size lives, and
scalable or ~32 px icons are preferred. PNG and SVG only (GPUI can't draw XPM). An absolute
`Icon=` path is used as is.

The first lookup reads every `.desktop` file, so lookups run on the background executor and are
cached for the life of the process; a row shows only its category glyph until its icon lands.
Placement follows QML: flat rows show the app icon; in tree mode the app header carries it
and the rows under it don't repeat it; under a urls-tab site header (which names no app) the
row keeps it. No match, macOS, or Windows: just the glyph.

## Empty list

The list pane says why it is empty, in the same words as the TUI and the QuickShell dialog
(they live in `clipborg_ipc::empty`):

- `Nothing copied yet`: no clips, nothing narrowing the list.
- `No clips match "foo" in images`: the search, the tab, or both, match nothing. Under it,
  how to widen the list: `clear the search box · Alt+1 shows all`.
- `clipborg daemon not running`, with how to start it (`run clipborg daemon (or:
  systemctl --user start clipborg)`). Shown when a request cannot reach the socket, and
  it replaces the rows, which are stale by then. The raw connect error is not repeated in
  the status line meanwhile. The `subscribe` feed notices the daemon
  going and coming back, so the list recovers by itself.
- `No live nvim registers` on the registers tab.

The first query of an open shows nothing for 150 ms and then `Loading…`, so a fast answer
never flashes it; once shown, `Loading…` stays at least 300 ms, so a slightly slower one
doesn't either.

## Open and close

The popup fades in over `anim_med` when it opens and fades out over `anim_med` when it closes
(Esc, Enter, a click, focus loss, a second launch), like the QML dialog's opacity behaviour.
The fade is the content only: the compositor's blur behind it appears and goes at once. Closing
is not delayed by it — a copy or action has reached the daemon before the fade starts, and keys
are ignored while it runs. `anim_med = 0` turns both off.

## Key map

The handler is `src/keymap.rs`, a pure function with unit tests. Its structure follows the
QML `Keys.onPressed`: each sub-mode takes all input until it closes, and the global keys come
after.

**Focus.** The filter, the list and the preview are separate focus states, as in the TUI, so
that `j`/`k`/`gg`/`G` work in the list without taking letters away from the search. The popup
opens in **filter** focus, so you can type to search at once. `Tab` and `Shift-Tab` cycle
filter → list → preview, and `/` (or `i` in the list) returns to the filter. The QML dialog
now has the same three panes (there, keyboard focus stays on its search field and the panes
are logical, because of its exclusive keyboard grab).

**macOS.** Every Alt binding below also answers to Command, so it stays on the key beside
Ctrl whether that key sends Option or Command (it sends Command on a Mac keyboard, and on
any keyboard where Option and Command are swapped in System Settings). Command only counts
as Alt for the popup's own shortcuts, so Cmd+V, Cmd+C and Cmd+A still reach the search
field. The hints spell Alt as `⌘`.

| QML binding | Meaning | Ported | Notes |
|---|---|---|---|
| ↓ / Ctrl-N | next row | ✅ | filter + list focus |
| ↑ / Ctrl-P | previous row | ✅ | |
| j / k | next / previous row | ✅ | list focus |
| gg / G | top / bottom | ✅ | list focus |
| PageDown / PageUp | page the list | ✅ | 10 rows a step |
| Ctrl-U | page up | ✅ | list focus. Ctrl-D stays **delete**, as in QML. |
| Enter | copy back (`copy` op, `copy_text` for a register) and close | ✅ | |
| Esc | close; inside a sub-mode, leave it | ✅ | |
| Tab | list ⇄ preview focus | ✅ | cycles filter → list → preview |
| j/k, ↑/↓ (preview) | scroll preview 40 px | ✅ | |
| PgDn/PgUp, Ctrl-D/U (preview) | page the preview | ✅ | |
| g / G (preview) | preview top / bottom | ✅ | |
| Alt-1…9 | jump to tab | ✅ | |
| Alt-] / Alt-[ | next / previous tab | ✅ | tabs are also clickable |
| Ctrl-T | flat ⇄ tree (`group_by` app, or host on the urls tab) | ✅ | |
| Alt-H / Alt-L | fold, or step out / unfold, or step in (tree) | ✅ | |
| Alt-R / Alt-M | unfold all / fold all | ✅ | |
| Ctrl-D | delete entry | ✅ | sends `ids: [id]` |
| Ctrl-Shift-D | delete every unpinned entry from this app (asks first: `y` deletes, any other key cancels) | ✅ | |
| Ctrl-Shift-X | bulk-delete mode | ✅ | |
| Space / a / A (bulk) | toggle / all / none | ✅ | |
| Enter → y (bulk) | confirm and delete | ✅ | any other key cancels (Enter too) |
| Alt-P | pin picker: none/session/until/forever | ✅ | gated on `features.pinning` |
| "until" → duration | `30m`, `24h`, `7d`, `1w` | ✅ | Backspace edits, Esc cancels |
| Ctrl-A | actions sub-list, Enter runs (`act`) and closes | ✅ | gated on `features.actions` |
| registers tab | live nvim registers, Enter copies | ✅ | gated on `features.registers` |
| `:` | command line: `:set`, `:w`, `:q`, `:tab`, `:pin`, … | ✅ | anywhere, incl. an empty search; see Command line. QML has it too (its `:set` sets dialog settings, not a theme) |
| Ctrl-, / ⚙ | settings panel | ✅ | `--settings` opens on it; vim keys, `:w` saves; see Settings screen. QML's panel has no theming |
| click a row | copy back and close (Enter's path) | ✅ | in bulk mode a click toggles the row's mark instead |
| click a tree header | fold / unfold it | ✅ | |
| click an action or pin mode | run it / set it | ✅ | QML's pin picker only selects on click; here it sets, like Enter |
| click a tab / ⚙ | switch tab / settings | ✅ | |
| Ctrl-I | load the previewed clip's remote images, or a URL clip's page card (`fetch`) | ✅ | any focus; `[remote]` ask/on; also `:fetch` |
| Space, ←/→, m (preview, media clip) | play / pause (fetching remote media first), seek 5 s, mute | ✅ | only on a media clip in preview focus; also `:play`; never autoplays |
| Ctrl-Space | play / pause the selected media clip | ✅ | any focus; playing / paused / ended hint in the status line (hidden while loading or while a status shows); also `:play` |
| Ctrl-L | LLM prompt list (`llm_prompts`) | ✅ | gated on `features.llm.enabled`; greyed rows show their reason; also `:llm` |
| Enter / click (LLM list) | run, streamed into the result view (`llm_stream`) | ✅ | a greyed prompt shows its reason instead of running |
| t (LLM list) | run in a background tmux session (`llm` op, `mode: tmux`) | ✅ | gated on `features.llm.tmux`; notify-send, then the popup closes |
| h (LLM list) | backend picker (`llm_backends`), Enter / click runs on it | ✅ | gated on `features.llm.backend_picker`; also `:llm PROMPT ?` |
| c/y, i, Enter, Esc (LLM result) | copy / store (`llm_insert`) / copy + close / discard | ✅ | `i` refuses a second store, and waits for the stream to end |
| j/k, PgUp/PgDn, ^d/^u (LLM result) | scroll / page | ✅ | the view follows a running stream's tail until you scroll |

## LLM panel

A port of the QML dialog's (`src/popup/llm.rs`), on the same ops:

- **Ctrl-L** asks `llm_prompts` for the selected clip. A prompt the daemon marks
  `available: false` is greyed with its `reason`; choosing it shows the reason in the result
  view rather than starting a run that can only fail.
- **Where the clip goes.** Each prompt row reads `label — provider/model · remote`,
  `… · local`, or `label — harness <name>`, from the daemon's optional `backend` and
  `locality` fields; backend-picker rows carry `locality` too, and the result view's title
  repeats the cue. `local` means the provider's `base_url` host is loopback; a harness may
  call a remote API itself, so it is never called local. An older daemon sends neither
  field: the rows show the bare label.
- **Credential confirm.** Before a run whose backend isn't `local` (including an older
  daemon that doesn't say), the popup asks the daemon (`inspect`) whether the clip matches a
  credential pattern. If it does, or couldn't be checked, a confirm says
  `This clip looks like a credential (<rule>). Send it to <backend> (<prompt>)? (y/N)` over
  `y send · any other key cancels` — only `y` sends; Enter and every other key cancel, as
  with the shell confirm.
- **Enter** (or a click) runs it with `llm_stream` on a **connection of its own**, so the list,
  preview and other requests never queue behind a run. Delta frames append as they arrive,
  errors append as `error: …`, and the one `done` frame sets the saved/copied state. The
  client (`Client::llm_stream`) turns anything that could leave it waiting — a daemon too old
  for the op, a malformed line, a dropped connection — into an `error` + `done`, so the view
  can't hang on "running". Esc mid-run drops the stream and closes its connection.
- **t** runs it with the blocking `llm` op and `mode: "tmux"`. There's nothing to show: the
  popup sends a `notify-send` naming the session and closes. Where nothing could be sent (macOS,
  no notify-send) it stays open and says `tmux attach -t …` in the result view instead. A
  prompt pinned to capture mode answers in place, as in QML.
- **h** asks `llm_backends` for this prompt and preselects `default_key`; the chosen row's key
  goes back as `harness` or `api` according to its `kind`.
- **Result view:** the header says running / `saved as #N` / copied. `c`/`y` copy through the
  daemon's `copy_text` (so the copy outlives the popup), `i` stores it with `llm_insert`,
  Enter copies and closes, Esc discards. The answer is plain text, as in QML.
- **`:llm`** opens the list; `:llm PROMPT` runs a prompt (by id or label) on the selected
  clip, `:llm PROMPT ?` opens its backend picker, `:llm PROMPT BACKEND` runs it on that
  backend. With `-c` this drives the panel without a keyboard.

Harness runs stream as one delta: the daemon captures a harness's output whole and sends it
when the process exits. API providers stream token by token.

## Known gaps

- **Preview.** Language detection without a `filetype` is a heuristic: a wrong guess shows
  wrong colours, never wrong text. Syntax colours are gpui-component's stock dark/light
  palette, not derived from wallust.
- **No shader effects** (EnergyBorder, Shimmer, Reflection).
- **Copy and act block the UI thread** for the one round trip before exit, a few ms. Every
  other request runs on the background executor.
- **macOS blur corners.** `NSVisualEffectView` fills the window rectangle, so blur may show
  outside the rounded frame. That needs a Mac to fix and verify.
- **Not run on X11, macOS or Windows yet**, and the macOS build isn't even type-checked. See the table above.

## Parity: QuickShell dialog ↔ GPUI popup

The two front-ends speak the same socket protocol and aim for the same features. Where
they differ, it is on purpose and listed here; keep this table identical in
`examples/quickshell/README.md` and `crates/clipborg-gui/README.md`.

| Feature | QuickShell dialog | GPUI popup |
|---|---|---|
| LLM panel: `Ctrl+L` prompts, streamed run, `t` tmux, `h` backend picker, result view | ✅ | ✅ (plus a `:llm` command) |
| Per-row app icons (app id → `.desktop` → `Icon=` → icon theme) | ✅ | ✅ Linux; category glyph elsewhere |
| Mouse: click row = copy, click header = fold, click an action / pin mode | ✅ | ✅ |
| Open/close fade (`anim_med`) | ✅ | ✅ |
| `:` command line (`:set`, `:w`/`:q`, `:tab`, `:tree`, `:pin`, `:delete`, `:help`) | ✅ | ✅ |
| `:!cmd`, `:term`, `:edit`, `:gedit`, `:yank`/`:save`, interactive guard, secret/pinned confirm | ✅ (no `:edit builtin`: not needed, an external editor covers it) | ✅ |
| Settings panel (`Ctrl+,`, ⚙, `:settings`) | ✅ icon + basic items in `dialog.json`; **no theming** — the host shell themes the dialog | ✅ full theme in `gui.toml` |
| List / preview focus with vim keys (`j`/`k`, `gg`/`G`, `/`) | ✅ | ✅ |
| Preview: Markdown + syntax-highlighted code | ✅ (code needs KSyntaxHighlighting, optional) | ✅ |
| Header icon variant | ✅ `icon` setting | ✅ `[theme] icon` |
| `Ctrl+D` delete | ✅ | ✅ |
| Preview never loads remote images itself (Markdown images shown as `🖼` links) | ✅ | ✅ |
| Opt-in remote images: `[remote] preview_images = off\|ask\|on`; `Ctrl+I` / `:fetch`; the daemon downloads (`fetch` op), the preview shows its cached files | ✅ | ✅ |
| URL card: page screenshot (headless Chromium, run by the daemon) + title / site / description; `[remote] page_thumbnails`, `Ctrl+I` / `:fetch`; `og:image` without a browser; no embedded web view | ✅ | ✅ |
| Video-site cards: YouTube / Rumble / Vimeo from oEmbed, other video hosts from `og:` / JSON-LD / microdata; the site's image, not a screenshot | ✅ | ✅ |
| Animated GIF / WebP previews: image clips, fetched remote images (from the daemon's cache) and card thumbnails | ✅ `AnimatedImage` (laid over each remote image in the text layout) | ✅ `img()` frames |
| Media player for local media files and `[remote] media = "ask"` URL clips (yt-dlp via the daemon; never autoplays): Space play/pause (Ctrl+Space from any pane, with a playing/paused status hint), ←/→ seek, m mute, `:play` | ✅ QtMultimedia, optional | ✅ GStreamer, the `media` feature (default on) |
| Entry metadata: `:title`, `:note`, `:category`, `:tag` / `:untag`; list rows show the title and `#tags`, the preview leads with them; `tag:X` in the search filters by tag (`meta_edit` op) | ✅ | ✅ |
| URL metadata (`[remote] metadata = off\|ask\|on`): the card's title / site / description saved on the entry and shown before any fetch; rows show the subcategory (`video/youtube`); `sub:X` in the search filters by it | ✅ | ✅ |
| Shader decorations, blur | out of scope: the host wrapper's `*Effect` hooks / the compositor | out of scope: the in-app backdrop only |
