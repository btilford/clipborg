<!-- Logo slot: when docs/logo.svg exists, put it here, above the title. -->
<img src="docs/clipborg.png" align="right" width="300" alt="Clipborg">

# clipborg

Clipboard history daemon + CLI + TUI for Wayland, with source-app attribution,
categorization, SQLite storage, and full-text search. A macOS backend exists but has
never run on a Mac — see [Platform support](#platform-support). Built as a
[clipse](https://github.com/savedra1/clipse)/[cliphist](https://github.com/sentriz/cliphist)
replacement with richer metadata and management tooling.

**Status: early, version 0.0.1, no release yet.** Docs and a short tour:
<https://btilford.github.io/clipborg/>.

## Quick start

```sh
cargo install --locked --path .   # from a clone; see Install for prerequisites
clipborg init                     # optional: detect agent CLIs, write a starter config
clipborg daemon &                 # start capturing (use the systemd unit for real)
clipborg list -q needle           # search what you copied
clipborg tui                      # browse it
```

<br clear="right">

## Features

- Native `zwlr_data_control_manager_v1` clipboard watcher — text, images, and
  file lists, no polling.
- Source attribution via `zwlr_foreign_toplevel_management_v1` — every entry
  records the app class and window title it was copied from, compositor-agnostic
  (Hyprland, sway, river, any wlroots compositor).
- Auto-categorization: URL, color, email, file-path, code, or plain text.
- SQLite storage (WAL mode) with FTS5 full-text search over content, app,
  window title, file paths, and entry titles, notes and tags.
- Hash-based dedup with a merge window — a value copied via both the system
  clipboard and an nvim yank hook merges into one entry.
- Configurable retention caps per kind, with pinned and annotated entries exempt.
- Configurable capture-blocking filters (app, title, content regex);
  password-manager clipboard offers are always skipped, and a clip that is
  literally a credential — ~225 token shapes across GitHub, GitLab, AWS,
  Google, Azure, Cloudflare and more — is dropped by default.
- Entry metadata: a title, note, category override and tags of your own on any
  entry, searchable and kept by prune; fetched page metadata never overwrites them.
- Full management CLI: list/search/filter, get, copy-back, edit, meta/tag, pin/unpin,
  delete (by id/app/category/kind/age/regex/query), prune.
- Per-category actions (open in browser, edit file, tmux session, curl,
  web search, save to file, markdown code block, ...) plus user-defined
  `[[actions]]` in config — `{content_urlenc}` is available for URL templates, and
  `{content_shq}` (the content as one single-quoted POSIX shell word) for a `copy`
  template that builds a shell command to paste. Never wrap `{content}` in your own quotes
  for that: a `'` in the clip ends them.
- `clipborg insert` for external sources (nvim `TextYankPost` hook) with
  filetype/register/line-range metadata.
- LLM prompt actions: pipe an entry through a prompt file, on either of two
  backends. A **harness** is a subprocess (claude CLI, opencode, any argv
  template) — the right shape for work: agentic, multi-turn, tool-using. Run it
  captured (the answer comes back for you to copy/store), in a background tmux
  session, or in the foreground with the harness taking over the terminal. An
  **api** provider (`[[llm.providers]]`, `anthropic` or `openai`-shaped — the
  latter is also what Ollama, llama.cpp and vLLM serve) is one HTTPS request —
  the right shape for a question: the answer streams in token by token instead
  of arriving all at once at the end. A provider either lists its `models` or
  sets `discover = true` and is asked for them. A prompt picks one with `harness = ` or
  `api = "provider/model"`; `h` overrides it for a single run.
  CLI (`clipborg llm`), TUI (`i`), and IPC (`llm_stream` for the streamed
  answer, `llm` for tmux runs, plus `llm_prompts`, `llm_backends`,
  `llm_insert`).

## Platform support

| Platform | State |
|---|---|
| Linux / Wayland (wlroots: Hyprland, sway, river, …) | Supported. This is where clipborg is developed and used daily. |
| macOS | **Compiles, never verified on a Mac.** The NSPasteboard backend is written and typechecked from Linux (`scripts/check-macos.sh`), which proves it builds and nothing more — no macOS code has ever executed. Treat it as unreleased. |
| X11, Windows | Not implemented. |

Wayland needs a compositor with `wlr-data-control`. Foreign-toplevel support is optional —
without it, entries are stored without app/title attribution.

## Install

Prerequisites:

- Rust 1.98 or newer (`rust-version` in `Cargo.toml`). CI builds Linux on exactly 1.98 and
  macOS on stable; 1.97 and older fail to build the macOS popup.
- A C toolchain (`cc`) and `pkg-config`: SQLite (bundled), blake3, onig (via syntect) and
  ring (via ureq's TLS) compile C in their build scripts.
- For the `clipborg-gui` popup in the same workspace, the development packages for
  fontconfig, freetype, xkbcommon, wayland, xcb and GStreamer. The "System libraries" step in
  [`.github/workflows/ci.yml`](.github/workflows/ci.yml) lists the exact Debian package names. `cargo install --path .` builds only the
  daemon/CLI/TUI and does not need them.

From a clone:

```sh
cargo install --locked --path .
```

`--locked` builds against the committed `Cargo.lock`, the dependency set CI tested, instead
of resolving newer versions at install time.

That installs the daemon/CLI/TUI only. The popup is a separate crate:

```sh
cargo install --locked --path crates/clipborg-gui
```

With [mise](https://mise.jdx.dev), `mise run install` does both, then restarts the
daemon (systemd unit, or `scripts/restart-daemon.sh`) and closes any open popup, so an
update actually takes effect. `install:daemon`, `install:gui` and `restart` run the
steps one at a time.

If you work inside tmux, the title the compositor reports is tmux's
`set-titles-string`, so all clips share one title unless it names the session —
see [examples/tmux.conf](examples/tmux.conf).

## Usage

Every subcommand, from `clipborg --help` (`clipborg <command> --help` has the flags):

| Command | What it does |
|---|---|
| `daemon` | Run the capture daemon (foreground) |
| `list` | List entries, newest first. Filters: `-q`, `--app`, `--category`, `--kind`, `--pin-mode`, `--expiring-before`, `--tag`, `--sub`; `--sort`, `--group-by`, `--limit`, `--json` |
| `get <id>` | Print one entry (`--raw` for the content only) |
| `copy <id>` | Copy an entry back to the clipboard |
| `edit <id>` | Edit a text entry's content (`$EDITOR`, or `--content-from-stdin`) |
| `pin <id>` | Pin an entry: forever by default, `--session` until the daemon restarts, `--until 24h` for a while |
| `unpin <id>` | Unpin an entry (back to pin mode `none`) |
| `delete` | Delete entries by filter |
| `actions <id>` | List the actions applicable to an entry (open in browser, edit, tmux, …) |
| `act <id> <action>` | Run one of those actions against the entry |
| `insert` | Insert an entry from stdin (used by editor hooks) |
| `llm <id>` | Run one of the `[[llm.prompts]]` against an entry |
| `meta` | Show or change an entry's metadata (title, note, category override, …) |
| `tag add\|rm` | Add or remove an entry's tags |
| `prune` | Apply the retention caps now |
| `tui` | Interactive TUI |
| `init` | Detect installed harnesses and API keys, and write a starter config (`--print`, `--force`, `--path`) |

Run the daemon (add to your compositor's autostart):

```sh
clipborg daemon
```

The daemon reads its config once at startup and has no reload signal, so a config
change (e.g. new `[filters]`) needs a restart to take effect. There is also no
single-instance lock — a second daemon clobbers the control socket and you get
double captures — so always stop the running one before starting another.

### Run it under systemd (recommended)

A user unit is shipped in [packaging/linux/clipborg.service](packaging/linux/clipborg.service).
It survives logout, restarts on failure, and — unlike the script below — can be
restarted from an SSH session, because the unit carries your graphical-session
environment.

```sh
mkdir -p ~/.config/systemd/user
cp packaging/linux/clipborg.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now clipborg.service
```

The daemon needs `WAYLAND_DISPLAY` in the systemd user environment; most
compositors export it, or add
`exec systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP` to
your compositor config. See the unit's header comment for details.

**The unit is `WantedBy=graphical-session.target`, and not every session reaches that
target.** uwsm-managed sessions and compositors that start a systemd session target do.
Plain Hyprland or sway launched from a TTY or a display manager usually do not: `enable`
succeeds, `--now` starts it for this login, and at the next login the daemon silently does
not start. If `systemctl --user is-active graphical-session.target` says `inactive` inside
your session, pick one:

- start the unit from the compositor's autostart, after the environment import above —
  sway: `exec systemctl --user start clipborg.service`, Hyprland:
  `exec-once = systemctl --user start clipborg.service`;
- or have the compositor activate a session target that binds to
  `graphical-session.target` (uwsm does this for you; sway's distribution docs describe a
  `sway-session.target`).

Restart after a config change:

```sh
systemctl --user restart clipborg.service
# over SSH, point at the user bus first:
XDG_RUNTIME_DIR=/run/user/$(id -u) systemctl --user restart clipborg.service
```

### Restart without systemd

[scripts/restart-daemon.sh](scripts/restart-daemon.sh) stops every running daemon
and relaunches exactly one. It must run **inside** your Wayland session — it
refuses if `WAYLAND_DISPLAY` is unset, because it cannot relaunch a daemon that
can reach the compositor from a bare SSH shell. Use the systemd unit for
restart-over-SSH.

List recent entries:

```sh
clipborg list
clipborg list --json
clipborg list -q needle
clipborg list --app com.mitchellh.ghostty
clipborg list --category url
clipborg list --kind image
clipborg list --pin-mode forever       # also: none | session | until
clipborg list --expiring-before 24h    # `until` pins that lapse within a day
clipborg list --limit 50 --group-by app
```

Inspect and copy:

```sh
clipborg get <id>
clipborg get <id> --raw
clipborg copy <id>
```

Edit an entry (opens `$EDITOR` on a temp file, or reads stdin):

```sh
clipborg edit <id>
echo "new content" | clipborg edit <id> --content-from-stdin
```

Pin entries so they're never pruned or deleted in bulk:

```sh
clipborg pin <id>                # forever: a favorite, never expires
clipborg pin <id> --session      # only until the daemon restarts
clipborg pin <id> --until 24h    # for a while, then back to normal eligibility
clipborg unpin <id>
```

Annotate entries with a title, a note, a category override and tags. Values you
set are your own: fetched metadata (a URL's page title) never overwrites them,
and `unset` brings the fetched value back. Search matches titles, notes,
descriptions and tags as well as content. An entry you annotated (a non-empty
value, a category override or a tag) is kept by `prune`; hiding a fetched value
with an empty one is not an annotation. `delete` still removes annotated entries.
`list --tag a,b` matches entries with any of the tags:

```sh
clipborg meta get <id>
clipborg meta set <id> title='Release notes' note='read before Friday'
clipborg meta set <id> category=code      # override the detected category
clipborg meta unset <id> title
clipborg meta edit <id>                   # everything, tags too, in $EDITOR
clipborg tag add <id> work to-read
clipborg tag rm <id> to-read
clipborg list --tag work
clipborg list --sub video                 # video/youtube, video/rumble, … (from the URL alone)
clipborg meta refetch <id>                # the daemon reads the page's title now ([remote] metadata)
clipborg meta refetch --all --missing     # backfill URL clips with no fetched title/site/description (pages with none are retried)
```

Delete with filters:

```sh
clipborg delete --id 42
clipborg delete --app org.keepassxc.KeePassXC --yes
clipborg delete --category url --yes
clipborg delete --older-than 30d --yes
clipborg delete --pattern '(?i)secret' --yes
clipborg delete --all --dry-run
clipborg delete --all --include-pinned --yes
```

Prune to configured retention caps:

```sh
clipborg prune
```

Insert from an external source (used by the nvim hook, see below):

```sh
printf '%s' "$content" | clipborg insert --source nvim \
  --file-path "$file" --filetype "$ft" --line-range "$start-$end" --register '"'
```

Run an LLM prompt against an entry (see `[llm]` config below). The captured
output becomes a new entry (`source = "llm"`) and lands on the clipboard:

```sh
clipborg llm <id> --list                # prompts applicable to this entry
clipborg llm <id> --prompt summarize
clipborg llm <id> --prompt summarize --harness opencode
clipborg llm <id> --prompt summarize --edit      # tweak the composed prompt in $EDITOR first
clipborg llm <id> --prompt summarize --stdout    # print instead of insert/copy
clipborg llm <id> --prompt summarize --mode tmux # interactive: detached tmux session, no capture
```

Launch the TUI:

```sh
clipborg tui
```

In the TUI, `e` edits an entry's *source* — the file a file-path/files entry
points at, or the originating file recorded by the nvim yank hook — while `E`
edits the stored clipboard content itself (temp file, written back to the
db). Entries with no on-disk source fall back to content editing on `e`.
`m` edits the entry's title, note, category override and tags in `$EDITOR` (the
same form as `clipborg meta edit`); a title replaces the raw preview in the list,
tags show after it, and the filter prompt (`f`) takes `tag:X` (a leading `#` and case are ignored; repeat it or use `tag:a,b` to
match any of several tags). `m` works from either pane.

`i` opens the LLM prompt picker for the selected entry; a spinner
runs in the status line while the harness works and `Esc` cancels it. `t` in
the picker starts the harness interactively in a detached tmux session
instead (attach with the session name shown in the status line).
A run that fails keeps its dialog open with the error at the top in the urgent colour
(and any partial output below it, which `i` can still save); the title says `run failed`.
The same error stays in the status line, also in the urgent colour, until the next key.

An empty list says why: `Nothing copied yet`, or `No clips match …` naming the search,
filter and tab in force, with how to widen it (`Esc clears the search · 1 shows all`). The
TUI reads the database directly, so it needs no daemon to
show history and has no "daemon not running" state.

## Config

Two files, both optional. There is no config file by default — clipborg runs on built-in
defaults, which the excerpt further down shows, with one exception: it has no built-in
harness. `[llm] default_harness` and the `[[llm.harnesses]]` blocks there are what
`clipborg init` writes when it finds that CLI on `$PATH`; with no config at all, no harness
is configured.

| File | What it's for |
|---|---|
| `~/.config/clipborg/config.toml` | The base. Safe to commit to a dotfiles repo and stow. `$CLIPBORG_CONFIG` overrides the path. |
| `~/.config/clipborg/config.local.toml` | Machine-local overrides, layered over the base. API keys, per-box paths. Never commit this. |

The local file **merges** into the base rather than replacing it. Tables merge key by key,
so `[storage] max_text_bytes = ...` locally leaves `db_path` from the base alone.

**Arrays of tables merge by `id`.** `[[actions]]`, `[[llm.prompts]]` and
`[[llm.harnesses]]` all carry a string `id`; an element in the local file whose `id`
matches one in the base overrides just the fields it names, and a new `id` appends. This
is the rule worth knowing — it's what lets a local file change one prompt's model without
restating every prompt. Every *other* array (`filters.apps`, an action's `template`)
replaces wholesale, since there's no id to key on and no way to guess between "add" and
"instead of". An explicitly empty array (`actions = []`) clears the base's.

Any string in either file may contain **`${VAR}`**, expanded from the environment at load;
`$${` is a literal `${`. **`${VAR:-default}`** uses `default` when `VAR` is unset *or*
empty, as in the shell. Defaults nest, and are expanded only when used:

```toml
[storage]
db_path = "${XDG_DATA_HOME:-${HOME}/.local/share}/clipborg/db.sqlite3"
```

(That particular one is also what you get by leaving `db_path` unset.) Inside a default,
`$${` is still the escape, and any `}` that doesn't close a placeholder ends it. Only the
`:-` form exists: `${VAR-x}` without the colon is an error, as is `${}`. `storage.db_path`
and `storage.image_dir` also expand a leading `~`.

**An unset variable with no default is an error**, naming the variable and every key that
referenced it (never a value). An empty expansion is a different value, not a missing one:
`"${XDG_DATA_HOME}/clipborg"` would quietly become `/clipborg`. Write `${VAR:-}` to say a
variable may legitimately be unset.

**The exception is a secret** (`api_key`). Config load serves every subcommand, the daemon
included, so a missing `ANTHROPIC_API_KEY` must not stop clipboard history. An unset one
expands to the empty string with a warning, and is checked where it is used: an LLM run or
model discovery against that provider fails with `llm provider <id> has an empty api_key`,
not a puzzling 401.

[`examples/config.toml`](examples/config.toml) is a complete, copy-paste starting point:
a test fails the build if a key exists in the code but not in that file, so it is
exhaustive by construction. [`examples/config.local.toml`](examples/config.local.toml)
shows the shape of an override. The excerpt below is the base file, abridged.

```toml
# Terminal emulator for `terminal`-mode actions. Falls back to $TERMINAL, then
# ghostty. Note this does NOT govern `open`-mode actions: those go through
# xdg-open, which picks its own terminal for Terminal=true desktop entries
# (mimeapps.list / xdg-terminals.list), so an editor handler can still open in
# a different emulator than this.
# clipborg runs `<terminal> -e <argv...>` and expects -e to take the rest of the
# argv as the command (ghostty, kitty, alacritty, foot, wezterm, xterm,
# konsole). Emulators whose -e takes one *string* instead (xfce4-terminal,
# gnome-terminal's deprecated -e) break on any argument with a space; point
# this at a small wrapper script that execs them with the right flag.
#terminal = "ghostty"

[storage]
max_text_bytes  = 1048576   # larger text clips are not captured
max_image_bytes = 67108864  # same for images (64 MiB)

[retention]
max_text_entries  = 5000
max_image_entries = 10
max_file_entries  = 10

[capture]
dedup_window_secs = 5

[filters]
apps          = []   # app_id/class blocklist, e.g. ["org.keepassxc.KeePassXC"]
content_regex = []   # e.g. ["(?i)api[_-]?key", "-----BEGIN .*PRIVATE KEY"]
title_regex   = []   # e.g. ["(?i)incognito"]
skip_secrets  = true # drop clips matching any of ~225 known credential shapes. A switch,
                     # not entries in content_regex above, because that array replaces
                     # wholesale — one pattern of your own would delete every built-in.

# Nerd Font glyph shown per source app in the TUI list (on the row in flat view, on the
# app header in tree view). TUI-only: a glyph stands in for an icon a terminal can't
# draw, while the quickshell dialog resolves the app's real icon from the desktop entry.
# Common apps are built in; these override and extend that table.
[tui.icons]
#fallback = ""       # glyph for an app with no match ("" renders nothing)

[tui.icons.apps]
#zed = ""      # keys match on the most specific segment of a reverse-DNS id, so
#"dev.zed.Zed" = "…" # `zed` and `dev.zed.Zed` are the same key

[llm]
default_harness = "claude"
mode            = "capture" # capture:    grab stdout, route per the flags below
                            # tmux:       interactive detached session, no capture
                            # foreground: the harness takes over the terminal, no capture
copy_result     = true    # capture mode: copy the output to the clipboard
insert_result   = false   # capture mode: also store the output as a new entry
                          # (source = "llm"). Off by default — the TUI shows
                          # captured output in a result dialog where `i` stores it
                          # on demand, so nothing lands in the db unless you say so.
timeout_secs    = 120     # harness: killed after this long. api: fails once
                          # the provider is silent this long (not in total)
api_total_timeout_secs = 900  # api: cap on the whole run, however steadily
                              # it streams (a slow local model needs room)

# Harnesses are argv templates — adding one is config-only. Without a
# {prompt} placeholder the composed prompt is piped to stdin (keeps
# clipboard content out of `ps`); with one it's substituted per-element.
#
# There are NO built-in harnesses. `clipborg init` probes $PATH and writes
# the ones you actually have into this file; this list is then the whole
# list, and deleting a block removes that harness for good. Which CLIs
# exist and what they're called goes stale too fast to bake into a binary.
[[llm.harnesses]]
id = "claude"
argv = ["claude", "-p"]
argv_tmux = ["claude"]          # alternate argv for interactive tmux runs:
                                # `claude -p` prints once and exits, which
                                # would kill the session it was opened in

# Prompt files are markdown; a {content} placeholder is substituted in
# place, otherwise the entry content is appended after a `---` separator.
# `file` is absolute, ~-prefixed, or relative to ~/.config/clipborg/.
#[[llm.prompts]]
#id = "summarize"
#label = "Summarize"
#file = "prompts/summarize.md"
#categories = ["text", "code"]   # empty/omitted = all categories
#harness = "claude"              # default harness for this prompt; the TUI's `h`
                                 # key (and --harness) still override it per run
#edit_before_send = false        # open composed prompt in $EDITOR first
#mode = "capture"                # pin this prompt's mode — a capture-pinned
                                 # prompt never runs in a background tmux
                                 # session, regardless of default or the
                                 # TUI `t` key (and vice versa)
#copy_result = true              # per-prompt override of the [llm] default
#insert_result = true            # per-prompt override of the [llm] default
```

### Modes

| Mode | What happens | Output |
|------|--------------|--------|
| `capture` | clipborg runs the harness and captures stdout | Result dialog in the TUI (`c` copy, `i` store, Esc discard); `copy_result`/`insert_result` route it for CLI/IPC callers |
| `tmux` | `tmux new-session -d`, then the harness command is sent to it | Lives in the session — `tmux attach -t <session>`. Interactive, survives clipborg exiting |
| `foreground` | clipborg exec-replaces itself with the harness | The harness owns the terminal. Inside a `tmux display-popup` the popup *becomes* the harness. Rejected over IPC (needs a terminal) |

A prompt that pins `mode` in config refuses the other modes rather than silently
downgrading. Harness precedence: `--harness` / the TUI's `h` key > the prompt's
`harness` > `[llm] default_harness`.

In tmux and foreground modes the composed prompt is substituted into the argv
(`{prompt}`) or appended as the final argument — an interactive session has no
stdin pipe. Elements are shell-quoted so clipboard content can't inject commands,
but the prompt is visible in the session's command line.

### TUI keys

`i` opens the prompts matching the selected entry. In that picker: `Enter` runs it
in its configured mode, `e` edits the composed prompt in `$EDITOR` first (then asks
how to run it), `t` forces a background tmux session, `T` a foreground run, and `h`
picks a different harness for this run only. `?` anywhere in the TUI opens the help
screen, which documents all of this.

**Where the clip goes.** Every picker row, and the run's title, names the backend and
whether it leaves the machine: `Summarize — anthropic/claude-haiku-4-5 · remote`,
`Explain — ollama/qwen3 · local`, or `Rewrite — harness claude`. An api provider is
`local` when its `base_url` host is loopback (`localhost`, `127.0.0.0/8`, `::1`) and
`remote` otherwise. A harness is a local process, but what it does with the clip is up to
it (a CLI agent usually calls a remote API), so it is labelled `harness`, not `local`.

**Credential confirm.** Sending a clip that matches a built-in credential pattern (checked
whatever `skip_secrets` says) to a `remote` or `harness` backend asks first:
`This clip looks like a credential (<rule>). Send it to <backend> (<prompt>)? (y/N)`, over
`y send · any other key cancels`. A `local` backend doesn't ask. The GUI popup and the
QuickShell dialog show the same cue and ask the same question in the same words; they also
ask when the clip couldn't be checked. A row too narrow for a long `provider/model` cuts the
model with `…`; the `· remote` / `· local` after it always shows.

Database: `~/.local/share/clipborg/db.sqlite3`. Images:
`~/.local/share/clipborg/images/`.

## Privacy and data at rest

Worth knowing before you run a clipboard manager at all:

- **The database is a plain, unencrypted SQLite file** at `~/.local/share/clipborg/db.sqlite3`,
  with copied images beside it in `images/`. Anything you copied and did not delete is in
  there in the clear.
- **Its permissions are set by clipborg, not by your umask**: the data directory is `0700`
  and the database, its `-wal`/`-shm` sidecars and every stored image are `0600`. No other
  local user can read them. Existing installs are tightened in place the next time any
  clipborg command runs, so upgrading is enough — there is nothing to chmod by hand.
- **`clipborg edit` round-trips through a temp file**, created `0600` and exclusively, so a
  clip being edited is not readable by other users of a shared `/tmp` either.
- **The control socket is yours alone, from both ends.** The daemon listens on
  `$XDG_RUNTIME_DIR/clipborg.sock`; with no runtime dir (macOS, or Linux outside a
  systemd/elogind session) it sits beside the data instead (`$XDG_DATA_HOME`, else
  `~/.local/share` on Linux; `~/Library/Application Support` on macOS). Only with neither
  does it fall back to the temp dir, and then in a private `<temp>/clipborg-<uid>/`, which
  must be a real directory you own with mode `0700` — anything else is an error naming the
  path, never silently used. The socket is `0600`; the daemon refuses connections from
  other users, and the CLI and GUIs refuse a socket another user is listening on ("owned by
  uid N, not you; refusing") instead of sending it your requests. A daemon that finds
  another user's listener on its path stops with that error rather than reporting "already
  running". The QuickShell dialog can't check the listener's owner, so it only ever looks in
  the runtime or data dir — never the shared `/tmp`.
- **Password-manager offers are never read**, not merely not stored: on Wayland an offer
  carrying `x-kde-passwordManagerHint` is skipped before the content is fetched, and the
  macOS backend does the same for `org.nspasteboard.ConcealedType`. A clipboard manager that
  reads a secret and then discards it has still read the secret.
- **Credentials are dropped before they are stored.** `[filters] skip_secrets` (on by
  default) recognises ~225 token formats — GitHub, GitLab, AWS, Google/GCP, Azure,
  Cloudflare, Slack, Stripe, Docker, npm, PyPI, Anthropic, OpenAI, HuggingFace,
  DigitalOcean, Vault, 1Password, PEM private keys, and more — from
  [betterleaks](https://github.com/betterleaks/betterleaks)' own rule set. Copying a
  token out of a settings page is completely ordinary, and nobody writes a blocklist
  entry until after the token has already been captured. A skipped clip logs the rule id that matched — never the
  content.

  These are *shapes*, not guesses: a documented prefix and a fixed length, recognisable with
  no surrounding context. `GITHUB_TOKEN` the variable name is not `ghp_…` the value, and a
  git SHA is not a secret. Upstream's identifier-proximity rules (`aws_secret… = <40 chars>`)
  are deliberately **not** included — they are right for scanning a repository and wrong for
  a clipboard, where the keyword is usually absent and the 40 characters are
  indistinguishable from a hash. If you want that tradeoff, `content_regex` is where it
  goes.
- **Everything else is still captured.** Other providers' keys, one-time codes and private
  messages are ordinary clipboard text. Use `[filters]` (`apps`, `content_regex`,
  `title_regex`) for shapes you never want stored, and `clipborg delete --pattern` to
  remove what already is.
- **LLM prompt actions send entry content to whatever backend you configured.** A harness is
  a local subprocess (which may call a remote API itself); an `[[llm.providers]]` entry is an
  HTTP request to its `base_url`: a third party, unless that host is loopback. Every picker
  marks which (`· local`, `· remote`, `harness`). Nothing is sent anywhere unless you run a
  prompt.
- **Previews load nothing from the network unless you opt in.** Rendering a copied
  `![](https://tracker/pixel.gif)` would tell its host what you copied, so both GUIs show
  remote images as links, with a dim line naming the key to set (`set [remote]
  preview_images = "ask" for remote images`) on URL and remote-image previews so the option
  can be found. `[remote] preview_images = "ask"` (or `"on"`) lets the **daemon**
  fetch them — the GUIs never do — under fixed rules: never for a clip that looks like a
  credential, http(s) only, no `user:pass@` or token-bearing URLs, no localhost / private /
  link-local / `.local` addresses (checked on every resolved address and every redirect)
  unless you allowlist the host, a timeout, a size cap, no cookies, no proxy. Downloads go to
  a `0700` cache under `images/remote/`, bounded in size and deleted with their clip. See
  `examples/config.toml`. `page_thumbnails` does the same for URL clips: a screenshot taken
  by a headless browser the daemon runs with a throwaway profile, plus the page's title.
  The browser is pinned to the address the rules checked (`--host-resolver-rules`), also
  with a custom `screenshot_args` template, so that must be a Chromium-family browser.
  `media = "ask"` lets the daemon fetch a URL's video with yt-dlp — only when you press Space
  or `:play`, never on its own; the rules cover the page URL, after which yt-dlp follows
  redirects and embedded media URLs itself. Downloads merge separate video and audio (as
  YouTube serves them) with ffmpeg when it is installed; without it they are audio only.
  `metadata` saves a URL clip's page title, site
  and description on the entry (the canonical URL, thumbnail and duration are not saved on
  it): `"ask"` when you load its card or run `clipborg meta refetch`, `"on"` also in the
  background when a URL is copied, and when one is inserted or edited through the CLI or TUI
  (each such URL then reaches its site). The daemon reads every page: `clipborg meta refetch`
  asks it to, and needs it running; a refetch only waits on its own connection, other
  clients are not held up. A page that carries none of the three leaves what was saved as it
  is. Classifying URLs into `video/youtube` and the like needs no network and is always
  on; the daemon also classifies older URL clips when it starts.

## Integrations

Ready-to-use setups live in [`examples/`](examples/):

- **tmux popup** ([`examples/tmux.conf`](examples/tmux.conf)) — `prefix v` opens the
  TUI in a floating popup that closes itself on copy:

  ```tmux
  bind-key v display-popup -E -w 80% -h 75% "clipborg tui"
  ```

  The file also documents what running inside a popup implies: spawned actions
  detach (they'd otherwise hold the popup's pty open), LLM `foreground` mode turns
  the popup itself into the harness, and image previews need
  `allow-passthrough` for kitty-graphics/sixel.

- **Quickshell GUI** ([`examples/quickshell/`](examples/quickshell/)) — a `Clipborg`
  QML module with a full clipboard dialog (search, tree, preview, actions, LLM
  prompts, pin, bulk delete) over the IPC socket. Put it on `QML_IMPORT_PATH`,
  drive `shown` from your shell, and theme it with your own tokens. Written to be
  wrapped by a dotfiles shell rather than copied into one — see its README.

- **GPUI popup (prototype)** ([`crates/clipborg-gui/`](crates/clipborg-gui/)) — a
  cross-platform floating picker with the same keys as the quickshell dialog,
  talking to the daemon over the same socket. `cargo run -p clipborg-gui` summons
  it; running it again dismisses it. Follows a wallust palette live. Linux-verified
  only so far — see its README for what is and isn't ported.

## nvim integration

Add to your nvim config (requires nvim ≥ 0.10 for `vim.system`):

```lua
local group = vim.api.nvim_create_augroup("clipborg-yank", { clear = true })
vim.api.nvim_create_autocmd("TextYankPost", {
  group = group,
  callback = function()
    if vim.fn.executable("clipborg") == 0 then
      return
    end
    local event = vim.v.event
    if event.operator ~= "y" or not vim.tbl_contains({ '"', "+", "*" }, event.regname) then
      return
    end
    local content = table.concat(event.regcontents, "\n")
    if content == "" or #content > 1048576 then
      return
    end
    local file = vim.api.nvim_buf_get_name(0)
    local ft = vim.bo.filetype
    local start_line = vim.fn.getpos("'[")[2]
    local end_line = vim.fn.getpos("']")[2]
    vim.system({
      "clipborg", "insert",
      "--source", "nvim",
      "--file-path", file,
      "--filetype", ft,
      "--line-range", string.format("%d-%d", start_line, end_line),
      "--register", event.regname,
    }, { stdin = content })
  end,
})
```

This captures yanks straight from nvim's registers (works over SSH, in tmux,
without a system clipboard). If nvim's `clipboard=unnamedplus` also routes the
yank through the Wayland clipboard, both captures merge into a single entry —
the nvim fields (filetype, file path, line range) win, since they're strictly
more informative.

## Migrating from cliphist/clipse

<img src="docs/paperclip.png" align="left" width="220" alt="Paper clip">

clipborg is designed to run alongside cliphist/clipse during validation —
none of them interfere with each other since they all read the same Wayland
clipboard independently. Once you're satisfied clipborg is capturing
everything you need:

1. Remove the cliphist watcher and clipse autostart entries from your
   compositor's autostart config.
2. Rebind whatever key opened clipse to open `clipborg tui` instead.
3. Delete cliphist's database when you no longer want it. There is no importer: clipborg
   cannot backfill its history from cliphist or clipse, so history starts from the day the
   daemon first ran.

<br clear="left">

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for building, testing and pull requests, and
[SECURITY.md](SECURITY.md) to report a vulnerability privately.

## License

MIT
