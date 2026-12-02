# Quickshell clipboard dialog

A [quickshell](https://quickshell.org) GUI for clipborg: fullscreen wlr-layershell
overlay, search + flat/tree list + preview pane + actions + LLM prompts + pin +
delete + bulk delete. Feature parity with `clipborg tui`, over the same IPC
socket — no shared state beyond `$XDG_RUNTIME_DIR/clipborg.sock`. It is at parity
with the GPUI popup (`crates/clipborg-gui`); see [Parity](#parity-quickshell-dialog--gpui-popup).

Tested against **quickshell 0.3.0**.

## Try it

[`example-shell/`](example-shell/) is a complete, runnable quickshell config that
hosts nothing but this dialog. With the clipborg daemon running:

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

**1. Put this directory on the QML import path**, so `import Clipborg` resolves.
From your compositor's environment, so any `qs` the session starts inherits it —
Hyprland:

```
env = QML_IMPORT_PATH,/path/to/clipborg/examples/quickshell
```

**2. Wrap the dialog** in a component of your own (copy
[`ClipboardHistory.qml`](example-shell/ClipboardHistory.qml) and edit). At minimum
it needs state to be driven by:

```qml
import Clipborg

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

The `LazyLoader` is not ceremony. `import Clipborg` is a hard failure when the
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
| `socketPath` | `$XDG_RUNTIME_DIR/clipborg.sock` | clipborg IPC socket. Without `XDG_RUNTIME_DIR`, `$XDG_DATA_HOME` (else `~/.local/share`) — the daemon's own rule on Linux. Never the shared `/tmp`: QML can't check who owns the listener, so the dialog only looks in directories that are yours. Every systemd/elogind session sets `XDG_RUNTIME_DIR`. |
| `targetScreen` | `null` (default screen) | Which monitor to appear on. |
| `theme` | bundled `Theme` | Design tokens — see below. |
| `boxEffect` | `null` | Component filled into the dialog frame. |
| `boxUnderlay` | `null` | Component placed below the frame (bind it to `boxItem`). |
| `highlightEffect` | `null` | Component drawn behind the selected row. |

Nothing here imports `Quickshell.Hyprland`, so it runs on any wlroots compositor.
`targetScreen` takes any quickshell screen object (on Hyprland,
`Hyprland.focusedMonitor?.screen`).

## Theming

Pass any object exposing the same keys as [`Clipborg/Theme.qml`](Clipborg/Theme.qml)
(`bg`, `surface`, `surfaceOpacity`, `fg`, `subtext`, `accent`, `radius`, `pad`,
`fontSize`, `fontUi`, `fontMono`, `animMed`) — typically your shell's existing
theme singleton:

```qml
ClipboardDialog { theme: Theme }   // your shell's Theme
```

**Contrast rule.** Every hint, count and shortcut label is drawn in `subtext`, so it must
reach 4.5:1 (WCAG AA) on both `bg` and `surface`. The bundled Theme does (#9399b2: 6.6:1 and
5.8:1). QuickShell cannot check a host theme for you, so check your own `subtext`. The GPUI
popup and the TUI do check it, and lighten a failing colour (see the GUI README).
Hint text is `fontSize - 2`, never below 12px, and rows follow `fontSize`.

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

The dialog has one keyboard focus — the search field never loses it, so the
`Exclusive` keyboard grab always has something to deliver Escape to — but three
logical **panes** the keys drive. It opens in **filter**: typing searches. `Tab` /
`Shift+Tab` cycle filter → list → preview; `/` (or `i` in the list) returns to the
filter. The status line at the foot of the frame shows the pane (`-- LIST --`).

| Keys | Where | Does |
|---|---|---|
| `↓`/`↑`, `Ctrl+N`/`Ctrl+P` | filter, list | next / previous row |
| `j`/`k` | list | next / previous row |
| `gg` / `G` | list | top / bottom |
| `PgDn`/`PgUp`, `Ctrl+U` | list | page (10 rows); `Ctrl+U` up only, `Ctrl+D` stays delete |
| `j`/`k`, `PgDn`/`PgUp`, `Ctrl+D`/`Ctrl+U`, `g`/`G` | preview | scroll |
| `Enter`, click a row | filter, list | copy it back and close (`close_on_select`) |
| click a tree header | — | fold / unfold it |
| `Esc` | anywhere | back out one level, then close |
| `Alt+[` `Alt+]`, `Alt+1…9`, click | — | content-type tabs |
| `Ctrl+T` | — | flat ⇄ tree (by app, or by site on the urls tab) |
| `Alt+H`/`Alt+L`, `Alt+R`/`Alt+M` | tree | fold at cursor / unfold; all / none |
| `Ctrl+A` | — | actions (open in browser, edit, tmux, curl, …) |
| `Ctrl+I` | anywhere | load the previewed clip's remote images, or a URL clip's page card (`[remote]` `ask`) |
| `Space`, `←`/`→`, `m` | preview, on a media clip | play / pause (fetching remote media first), seek 5 s, mute |
| `Ctrl+Space` | anywhere, on a media clip | the same play / pause as `Space`, from the filter, list or preview; the status line shows `▶ playing · Ctrl+Space pause` / `⏸ paused · Ctrl+Space play` / `■ ended · Ctrl+Space replay` in every pane, except while the clip is still loading or a status message is up. With no media clip selected it does nothing (no space is typed). If an input method grabs it, `:play` still works |
| `Ctrl+L` | — | LLM prompts: `Enter` run (streams), `t` background tmux, `h` pick the backend; result: `c`/`y` copy, `i` store, `j`/`k` scroll, `Enter` copy + close, `Esc` discard. Each row says where the clip goes (`— provider/model · remote`, `· local`, or `— harness <name>`); a credential-shaped clip headed anywhere not `local` asks first, and only `y` sends |
| `Alt+P` | — | pin: none / session / until (then a duration, `24h`) / forever |
| `Ctrl+D` / `Ctrl+Shift+D` | — | delete the entry / every unpinned entry from its app (asks first: `y` deletes) |
| `Ctrl+Shift+X` | — | bulk delete: `Space` toggle, `a`/`A` all/none, `Enter` → `y` confirm |
| `:` | list, preview, or an empty search | the command line (below) |
| `Ctrl+,`, click ⚙ | — | the settings panel (below) |

In the list, a letter that isn't a key above is swallowed rather than typed into a
search the list has focus over.

## Empty list

The list says why it is empty, in the same words as the TUI and the GPUI popup (the strings
are duplicated from `crates/clipborg-ipc/src/empty.rs`): `Nothing copied yet`,
`No clips match …` (the search and/or the tab, then how to widen it: `clear the search box ·
Alt+1 shows all`), `No live nvim registers`, or `clipborg daemon not running` with how to
start it (`run clipborg daemon (or: systemctl --user start clipborg)`). The last one replaces the rows as soon
as the list socket errors, and clears when the respawned socket connects. A first query
slower than 150 ms shows `Loading…`, which then stays up at least 300 ms so it never flashes.

## Preview

Text clips render as one of three things, chosen by `Clipborg/preview.js` — a port of
the GPUI popup's classifier (`src/preview.rs` there), so a clip previews the same way
in both:

| Shown as | When |
|---|---|
| **Markdown** | `filetype` is `markdown`, or the text has a standalone heading, a fence, a checkbox or a link plus enough other Markdown structure |
| **Highlighted code** | `filetype` is set, or the content sniffs as code: a shebang, valid JSON, XML/HTML, a diff, TOML/INI/YAML, keyword shapes (Rust, Python, Lua, Go, SQL, JS), or a shell command line |
| **Plain text** | everything else, and anything over 128 KiB |

Markdown is Qt's own reader (`TextEdit.MarkdownText`). Code is highlighted by KDE's
**KSyntaxHighlighting** when its QML module is installed (`syntax-highlighting` on
Arch, `qml6-module-org-kde-syntaxhighlighting` on Debian), in its dark or light theme
picked from `bg`'s luminance. It is an **optional** dependency: the highlighter lives
in `CodeHighlighter.qml`, loaded through a `Loader`, so without the module code shows
as plain monospace and nothing else changes. The preview header says what it chose
(`code (rust)`, `markdown`). Links are drawn in the theme's `accent`: Qt's Markdown reader
would paint them in the application palette's link blue, which no item property
reaches, so `[text](url)` and `<https://…>` links are rewritten to inline HTML with
an explicit colour first (code fences, code spans and indented code are left alone).

Image clips preview at the pane's size; a GIF or WebP **animates** (Qt's
`AnimatedImage`, playing only while the dialog is open).

**Nothing in the preview loads from the network.** Qt's Markdown reader fetches over the
network just to render — verified with a local listener for `![](http://…)` images and for raw
HTML carrying `background="…"` attributes or CSS `url(…)` — so previewing a copied tracking
pixel would tell its host what you copied. Outside fenced code blocks:
- every Markdown image (inline, reference, or a `[![badge](img)](url)`) is shown as a `🖼 alt`
  link instead, and raw `<img>` tags become `🖼`;
- raw HTML tags with attributes, `<style>`/`<link>`, and tags at the start of a line (which
  would open an HTML block) show as text; inline tags like `<b>` still render.

The rewrite runs over whole runs of text, not line by line, so it also catches images and tags
split across lines or sitting in a list continuation, and fences are recognised by CommonMark's
own rules. A test battery of 16 such inputs makes no request at all. The cost is fidelity in a
rare case: the same constructs inside inline code or an indented code block show rewritten.

### Remote images (opt-in)

`[remote] preview_images` in clipborg's `config.toml` (served to the dialog by the `config`
op) turns remote images on, **through the daemon**: the dialog still never fetches. It
sends the daemon's `fetch` op on a socket of its own (a slow host holds up nothing else);
the daemon applies its rules — never for a clip that looks like a credential, http(s) only,
no `user:pass@` or token-bearing URLs, no localhost / private / link-local / `.local`
addresses (on every resolved address and every redirect) unless allowlisted, a timeout, a
size cap, no cookies — downloads into a private cache under the image store, and answers
with local files. The preview then shows those images from the cache; everything else
stays a `🖼` link.

| Mode | Behaviour |
|---|---|
| `off` (default) | nothing is fetched; a dim line over the preview says `set [remote] preview_images = "ask" for remote images`, and `Ctrl+I` / `:fetch` say the same |
| `ask` | a line over the preview says `🖼 3 remote images · Ctrl+I or :fetch to load`; nothing loads until you ask |
| `on` | the clip's images are fetched as soon as it is previewed |

Refusals are reported per image (`1 of 3 remote images loaded · 2 refused: private
address`). The image set is `Clipborg/preview.js`'s `imageUrls` — inline `![](…)` images and
`<img src>` tags outside fenced code, at most 16 — and matches the daemon's own
(`clipborg-ipc`'s `remote::image_spans`), so the images fetched and the images swapped in
are the same ones. Reference-style images stay links. Images show at their natural size.
Qt's rich text only draws the first frame of an animation, so each fetched GIF or WebP gets
an `AnimatedImage` laid exactly over it: the n-th image character in the laid-out text is the
n-th swapped file (`preview.js` `swappedPaths`), and its rectangle comes from the layout
(`positionToRectangle`).

### URL cards (opt-in)

A `url` clip (one http(s) URL) gets a card instead: a screenshot of the page's first screen
(at most half the pane), then its title, `site · host` and description, over the URL itself.
`[remote] page_thumbnails` (`off`/`ask`/`on`, same keys: `Ctrl+I` / `:fetch`) governs it; while
it is `off` a URL clip shows `set [remote] page_thumbnails = "ask" for page previews`,
in the slot the `ask` line uses over the card, so it costs the pane no more height than `ask`.
**There is no embedded web view** — QtWebEngine crashes QuickShell (and the GPUI popup's
`gpui-webview` refuses native Wayland) — so the card is an image in both GUIs. The daemon
makes it: it reads the page's `og:` / `twitter:` / `<title>` metadata under the fetch rules,
then runs a headless Chromium-family browser (`[remote] screenshot_browser`, or the first of
chromium / google-chrome / brave on `PATH`) with a throwaway profile and the sandbox on,
pinned to the address the rules checked, at `screenshot_width` CSS pixels by the pane's
shape. Without a browser the card uses the page's `og:image`. The page's own subresources
and any further navigation it makes (a script or meta redirect) are the browser's, as in any
browser; the rules cover the page URL and its redirects. The card's text is shown as plain text, never rich text, so a page title can't
smuggle in markup. Open the page with `Ctrl+A`.

With `[remote] metadata = "ask"` or `"on"` the card's title, site and description are also
saved on the entry: the list row shows the title, search finds it, and the card shows them
before any fetch (the thumbnail still needs `Ctrl+I`). `"on"` also reads a newly copied URL's
page in the background. A title you set (`:title`) is never replaced.

Video pages are different: a screenshot of a player (or a consent wall) is the wrong picture.
YouTube, Rumble and Vimeo cards come from their oEmbed endpoints (title, channel, thumbnail),
asked with a canonical URL so share trackers like `?si=` never leave the machine; YouTube falls
back to its per-video thumbnail. Twitch, Dailymotion, Odysee and other video hosts use their
page metadata — OpenGraph, Twitter cards, JSON-LD (`VideoObject`) or schema.org microdata —
and every video card shows the site's own image, with the screenshot as the fallback.

### Media (optional)

A clip that is a path to a local media file (`.mp4`, `.webm`, `.mkv`, `.mov`, `.mp3`, `.ogg`,
`.opus`, `.flac`, `.wav`, `.m4a`, …) gets a player in the preview, `MediaPreview.qml` on
**QtMultimedia** (`qt6-multimedia` on Arch, `qml6-module-qtmultimedia` on Debian). Like the
code highlighter it is loaded through a `Loader`, so without the module the dialog works and
simply has no player. **Nothing is opened until you press `Space`** (opening a stream is
already a network request) and nothing autoplays: the first `Space` opens and starts it, then
`Space` plays / pauses (`Ctrl+Space` does the same from any pane), `←`/`→` seek 5 s and `m` mutes; `:play` does what `Space` does.
Moving to another clip closes it.

A URL clip (YouTube, Rumble, a direct `.mp4` link, …) can play too when `[remote] media =
"ask"`: `Space` (or `:play`) asks the daemon, which checks the page URL against the fetch
rules and resolves it with **yt-dlp** (`--ignore-config`, no cookies, at most
`media_height` and `media_max_bytes`, killed as soon as it writes more, then a lower height
when the video is too big: 480, 360, 240) and downloads it into
the clip's cache; the player then plays the local file. Where the site serves video and audio
separately, as YouTube does, yt-dlp merges them into one `.mp4` with **ffmpeg** (`[remote]
ffmpeg`); without ffmpeg such a clip plays as audio only. With `media_delivery = "stream"` the
daemon only resolves a stream URL, which the
player fetches itself — quicker to start, but outside the daemon's address rules, and never
merged: a site with only separate video and audio is refused there, with a pointer to
`download`. `media` has
no `on`: nothing is fetched until you press the key. Media fetches use a socket of their own,
one at a time. The address rules stop at the page URL: yt-dlp follows redirects and embedded
media URLs on its own. A download is cached only if its first bytes are a media container, so
a playlist saved as `.mp4` can't send the player out to the network.

## Command line

`:` opens a vim-style command line in the status line — from the list, the preview,
or the search field **while it is empty** (mid-search, `:` is just a character, so
`foo:bar` still searches). `Enter` runs, `Esc`/`Ctrl+C` cancels, `Backspace` on an
empty line leaves, `Tab` completes a command, `:set` option or `:tab` name, `↑`/`↓`
recall this session's history, `Ctrl+U`/`Ctrl+W` clear the line / a word. Errors use
vim's wording (`E492`, `E518`, `E37`, …). It is the GPUI popup's command line, same
names and forms (`src/command.rs` there, `Clipborg/command.js` here).

| Command | Does |
|---|---|
| `:set opt=v`, `:set opt v`, `:set opt:v` | change a setting (below); it applies at once |
| `:set opt+=n` / `opt-=n` | step a number (`limit`) |
| `:set opt?` (or bare `:set limit`) | show the value, and whether it's the default |
| `:set opt&` | back to the default |
| `:set tree` / `notree` / `tree!` / `invtree` | switches: on / off / toggle |
| `:w` | save the settings to `dialog.json` |
| `:wq`, `:x` | save and close |
| `:q` | close; refused with E37 while `:set` changes are unsaved |
| `:q!` | discard and close |
| `:tab urls`, `:tab 3` | switch tab by name or number |
| `:tree` | flat ⇄ tree, for this dialog only |
| `:pin forever\|session\|none`, `:pin 24h` | pin the selected clip |
| `:delete`, `:d` | delete the selected clip (a pinned one is refused with a hint) |
| `:settings` | open the settings panel |
| `:!cmd` | run a shell command on the selected clip (below) |
| `:yank`, `:save` | keep the last command's output: copy it, or store it as a clip |
| `:term cmd` | run a command in a terminal window (for interactive ones) |
| `:edit [editor]`, `:e` / `:gedit [editor]`, `:ge` | edit the clip in your terminal / graphical editor; saved as a new clip |
| `:fetch`, `:fe` | load the clip's remote images now (`Ctrl+I`); see Remote images |
| `:play`, `:pl` | play / pause the clip's media (Space in the preview); see Media |
| `:title [text]`, `:ti` / `:note [text]` / `:category [cat]`, `:cat` | the clip's own title, note or category override; no argument unsets it (a fetched title shows again). Stored by the daemon (`meta_edit`), the same values as `clipborg meta` and the TUI's `m` |
| `:tag TAG…` / `:untag TAG…` | add / remove tags (no spaces or commas; a leading `#` is dropped). `tag:X` in the search box filters by tag (`tag:a,b` = either), `sub:X` by subcategory (`sub:video` = every video site) |
| `:help` | one-line summary |

### `:!cmd` — run a shell command on the selected clip

The same feature as the GPUI popup's, ported from its `shell.rs` into
`Clipborg/shell.js`:

```
:!jq . %          pretty-print a JSON clip
:!wc -l           the clip arrives on stdin too
:!bat %           % is a file with the right extension
```

**The clip never becomes part of the command text.** It reaches the command as `%`
(the single-quoted path of a private temp file — `$XDG_RUNTIME_DIR/clipborg-dialog/`,
directory 0700, file 0600, deleted when the command exits — or the image file of an
image clip), as stdin, and as `$CLIPBORG_ID`, `_KIND`, `_CATEGORY`, `_APP`, `_TITLE`,
`_SOURCE`, `_FILETYPE`, `_FILE_PATH`, `_LINE_RANGE`, `_IMAGE`, `_FILE`. Only a `%`
standing as its own word expands (`printf %s`, `date +%Y`, `50%` reach the shell
untouched); `\%` is a literal `%`. The temp file is written by a fixed runner script
that takes the clip on stdin, so no clip byte is ever inside a string a shell parses.

- **Confirm first.** The dialog asks the daemon (`inspect`) whether the clip looks
  like a credential. A credential-shaped or pinned clip, or one that couldn't be
  checked, gets a prompt where only `y` runs. This applies to `:term`/`:edit`/`:gedit`
  too.
- **Output** appears in a block above the command line, which stays open: it grows to
  ~260 px then scrolls (`PgUp`/`PgDn`), its header has the exit status, stderr is
  tinted. It is **discarded by default** — `Esc` (or `Backspace` on an empty line)
  drops it. `Ctrl+Y` / `:yank` copies stdout (the clipboard captures it like any copy);
  `Ctrl+S` / `:save` stores it as a clip (source `dialog-command`) through the daemon's
  `insert` op, which refuses a credential by name.
- `Ctrl+C` stops a running command — its whole process group. Commands time out after
  30 s; each stream keeps its first 256 KiB.
- **Interactive programs need a terminal.** `:!` refuses `nvim`, `less`, `htop`, `fzf`,
  `ssh`, `tmux`, … up front and suggests `:term` (or `:edit`). A `%` glued to other
  characters in a command with no standalone `%` gets a note under the output.

### `:term`, `:edit`, `:gedit`

| Command | Does |
|---|---|
| `:term cmd` | runs `cmd` in a terminal window, with `%` and `$CLIPBORG_*` as for `:!`; the window stays open on `[exit N — press Enter to close]`. The dialog closes. |
| `:edit [editor]` | edits the clip in your terminal editor (`editor` setting, then `$EDITOR`), in a terminal. |
| `:gedit [editor]` | edits it in your graphical editor (`gui_editor` setting; no fallback, `$VISUAL` is a terminal editor as often as not), opened directly. |

The terminal is the `terminal` setting, then the daemon's `terminal` (the `config`
op), then `$TERMINAL`, then `ghostty`, run as `TERMINAL -e sh -c …`. All three run
detached and outlive the dialog. An edit that changed the file is stored as a **new**
clip by `clipborg insert --source dialog-edit` (so the daemon's credential gate
applies, and `clipborg` must be on `PATH`); an unchanged one is not. Graphical editors
must block until closed: `--wait` / `-f` / `--block` is added for code, codium, zed,
subl, gvim, mvim, kate, gnome-text-editor and the JetBrains launchers, exactly as in
the GPUI popup. The GPUI popup's built-in editor (`:edit builtin`) is deliberately
not part of the dialog: an external editor covers it.

## Settings

The dialog keeps its own settings in `$XDG_CONFIG_HOME/clipborg/dialog.json` — not
the daemon's `config.toml`, not the GPUI popup's `gui.toml`. There is **no theming**
in it: colours, fonts and opacity are the host shell's business, through the
`theme` property. A key that's absent means the default, and the file is watched, so
an edit applies to an open dialog.

| Option | Default | |
|---|---|---|
| `icon` | `theme` | header icon: `theme` (clipborg's icon from the icon theme), a variant from `assets/icons/` (`flat`, `shaded`, `duotone`, `ink`, `orange`, `line-ink`, `claude-line-*`), or `none` |
| `tab` | `all` | the tab the dialog opens on (`text`, `code`, `urls`, …) |
| `tree` | off | open in tree mode |
| `preview` | on | show the preview pane |
| `close_on_select` | on | `Enter` / a click closes after copying; off = copy and stay |
| `limit` | 100 | rows fetched per query (10–1000) |
| `editor` | (unset) | `:edit`'s terminal editor; unset = `$EDITOR` |
| `gui_editor` | (unset) | `:gedit`'s graphical editor (`code`, `zed`, `idea`, …) |
| `terminal` | (unset) | for `:term` / `:edit`; unset = the daemon's, `$TERMINAL`, `ghostty` |

`:set` changes preview live and last for that dialog only; `:w` writes them. The
status line shows `[+]` while there are unsaved changes.

**The settings panel** — `Ctrl+,`, the ⚙ in the header, or `:settings` — edits the
same options, the way the GPUI popup's panel does. `Enter` everywhere else means
"copy and close", so it never saves here:

| Keys | Does |
|---|---|
| `j`/`k`, `g`/`G` | move |
| `h`/`l` (`←`/`→`, `Space`), or click `◂`/`▸` | step the value: a switch flips, a choice cycles, `limit` moves by 50 |
| `Enter` / `i` | type a value; `Enter` applies (checked, not clamped), empty = default, `Esc` cancels |
| `r` | back to the default |
| `:` | the command line; `:w` saves, and `:q` / `:wq` / `:q!` close the **panel**, not the dialog |
| `Esc` | close the panel — refused while there are unsaved changes |

Values set in `dialog.json` show in the accent colour; defaults are muted and say so.

```json
{ "tab": "code", "tree": true, "close_on_select": false }
```

## Testing it without a keyboard grab

The dialog takes the keyboard exclusively, so a broken build can lock the session.
Don't iterate on it in your live shell. Every key goes through one function,
`handleKey(e)`, so a throwaway `qs -p probe.qml` can drive it with synthetic events
while it stays hidden (no grab), against a throwaway daemon:

```qml
ClipboardDialog { id: dlg; shown: false }
// …
dlg.handleKey({ key: Qt.Key_Colon, text: ":", modifiers: 0, accepted: false });
```

To look at it, show it from the probe with the grab turned off:
`WlrLayershell.keyboardFocus: WlrKeyboardFocus.None` on the instance.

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
