<!-- Logo slot: when docs/logo.svg exists, put it here, above the title. -->
<img src="docs/clipborg.png" align="right" width="300" alt="Clipborg">

# clipborg

Clipboard history for Wayland and macOS: a daemon, CLI, TUI and popup. Every clip is stored
in SQLite with the app and window it came from, a category, and full-text search.

Version 0.0.1, no release yet. Docs: <https://btilford.github.io/clipborg/>

## Quick start

```sh
cargo install --locked --path .   # from a clone; prerequisites below
clipborg init                     # optional: write a starter config
clipborg daemon &                 # start capturing
clipborg list -q needle           # search what you copied
clipborg tui                      # browse it
```

<br clear="right">

## Install

| Platform | Status |
|---|---|
| Linux, Wayland with `wlr-data-control` (Hyprland, sway, river, …) | Supported |
| macOS | Supported |
| X11, Windows | Not implemented |

Prerequisites: Rust 1.98 or newer, a C toolchain and `pkg-config`. The popup
(`clipborg-gui`) also needs development packages for fontconfig, freetype, xkbcommon,
wayland, xcb and GStreamer; the Debian names are in the "System libraries" step of
[`.github/workflows/ci.yml`](.github/workflows/ci.yml).

```sh
cargo install --locked --path .                      # daemon, CLI, TUI
cargo install --locked --path crates/clipborg-gui    # optional popup
```

With [mise](https://mise.jdx.dev), `mise run install` does both and restarts the daemon.

**Linux, systemd user unit** (recommended):

```sh
mkdir -p ~/.config/systemd/user
cp packaging/linux/clipborg.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now clipborg.service
```

The unit needs `WAYLAND_DISPLAY` in the systemd user environment and starts with
`graphical-session.target`. If `systemctl --user is-active graphical-session.target` says
`inactive` in your session, start the unit from your compositor's autostart instead
(sway: `exec systemctl --user start clipborg.service`; Hyprland:
`exec-once = systemctl --user start clipborg.service`). Restart after a config change with
`systemctl --user restart clipborg.service`, or run `scripts/restart-daemon.sh` inside your
Wayland session.

**macOS:** run `clipborg daemon` at login. Window titles need the Accessibility permission.

Inside tmux, see [examples/tmux.conf](examples/tmux.conf) for per-session window titles.

## Usage

`clipborg <command> --help` lists every flag.

| Command | What it does |
|---|---|
| `daemon` | Run the capture daemon (foreground) |
| `list` | List entries, newest first. Filters: `-q`, `--app`, `--category`, `--kind`, `--pin-mode`, `--expiring-before`, `--tag`, `--sub`; `--sort`, `--group-by`, `--limit`, `--json` |
| `get <id>` | Print one entry (`--raw` for the content only) |
| `copy <id>` | Copy an entry back to the clipboard |
| `edit <id>` | Edit a text entry's content (`$EDITOR`, or `--content-from-stdin`) |
| `pin <id>` / `unpin <id>` | Keep an entry forever, `--session`, or `--until 24h` |
| `meta`, `tag add\|rm` | Your own title, note, category override and tags |
| `delete` | Delete entries by filter (`--id`, `--app`, `--category`, `--kind`, `--older-than`, `--pattern`, `--all`, `--dry-run`, `--yes`) |
| `prune` | Apply the retention caps now |
| `actions <id>` / `act <id> <action>` | List and run actions: open in browser, edit file, tmux, curl, save, your own |
| `llm <id>` | Run a prompt from `[[llm.prompts]]` against an entry |
| `insert` | Insert an entry from stdin (editor hooks) |
| `tui` | Interactive TUI; `?` shows the keys |
| `init` | Detect agent CLIs and API keys, write a starter config (`--print`, `--force`, `--path`) |

```sh
clipborg list --category url --limit 20
clipborg list --tag work
clipborg get 42 --raw
clipborg pin 42 --until 24h
clipborg meta set 42 title='Release notes' note='read before Friday'
clipborg tag add 42 work to-read
clipborg delete --older-than 30d --yes
clipborg llm 42 -p summarize --stdout
```

In the TUI: `e` edits an entry's source file, `E` its stored content, `m` its metadata and
tags, `i` runs an LLM prompt, `f` filters (`tag:work`), `?` opens help.

## Config

Both files are optional:

| File | Purpose |
|---|---|
| `~/.config/clipborg/config.toml` | Base config. `$CLIPBORG_CONFIG` overrides the path. |
| `~/.config/clipborg/config.local.toml` | Machine-local overrides (API keys, paths), merged over the base. |

Tables merge key by key. `[[actions]]`, `[[llm.prompts]]` and `[[llm.harnesses]]` merge by
`id`. Other arrays replace. Strings accept `${VAR}` and `${VAR:-default}`. The daemon reads
config at startup; restart it after a change.

[`examples/config.toml`](examples/config.toml) lists every key with its default;
[`examples/config.local.toml`](examples/config.local.toml) shows an override. Common settings:

```toml
[retention]
max_text_entries = 5000

[filters]
apps = ["org.keepassxc.KeePassXC"]   # never capture from these apps
skip_secrets = true                  # drop clips that are credentials (default)
```

LLM prompts run through a harness (an agent CLI such as `claude`, started from
`[[llm.harnesses]]`) or an API provider (`[[llm.providers]]`, `anthropic` or
`openai`-shaped, including Ollama). `clipborg init` writes the ones it finds.

## Data

The database is `~/.local/share/clipborg/db.sqlite3` (images in `images/` beside it),
unencrypted and readable only by you. Nothing leaves the machine unless you enable a
`[remote]` feature or run an LLM prompt.

## Integrations

- **tmux popup:** `bind-key v display-popup -E -w 80% -h 75% "clipborg tui"`
- **Quickshell dialog:** [`examples/quickshell/`](examples/quickshell/)
- **GPUI popup:** `clipborg-gui`, see [`crates/clipborg-gui/`](crates/clipborg-gui/README.md)

## nvim integration

<img src="docs/paperclip.png" align="left" width="220" alt="Paper clip">

This adds one autocmd to your nvim config. On every yank into the unnamed, `+` or `*`
register, it sends the yanked text to `clipborg insert`, along with the file path, filetype,
line range and register. The entry is stored with source `nvim`, so you can search by where
in your code it came from. Deletes and other registers are ignored. If your clipboard also
captures the yank, the two merge into one entry that keeps the nvim details. clipborg never
reads nvim's registers itself.

Needs nvim 0.10 or newer. Add to your config:

```lua
vim.api.nvim_create_autocmd("TextYankPost", {
  group = vim.api.nvim_create_augroup("clipborg-yank", { clear = true }),
  callback = function()
    local event = vim.v.event
    if event.operator ~= "y" or not vim.tbl_contains({ '"', "+", "*" }, event.regname) then
      return
    end
    local content = table.concat(event.regcontents, "\n")
    if content == "" or #content > 1048576 then
      return
    end
    vim.system({
      "clipborg", "insert", "--source", "nvim",
      "--file-path", vim.api.nvim_buf_get_name(0),
      "--filetype", vim.bo.filetype,
      "--line-range", string.format("%d-%d", vim.fn.getpos("'[")[2], vim.fn.getpos("']")[2]),
      "--register", event.regname,
    }, { stdin = content })
  end,
})
```

<br clear="left">

## License

MIT. Report vulnerabilities as described in [SECURITY.md](SECURITY.md).
