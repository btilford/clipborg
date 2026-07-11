# clipvault

Clipboard history daemon + CLI + TUI for Wayland, with source-app attribution,
categorization, SQLite storage, and full-text search. Built as a
[clipse](https://github.com/savedra1/clipse)/[cliphist](https://github.com/sentriz/cliphist)
replacement with richer metadata and management tooling.

## Features

- Native `zwlr_data_control_manager_v1` clipboard watcher — text, images, and
  file lists, no polling.
- Source attribution via `zwlr_foreign_toplevel_management_v1` — every entry
  records the app class and window title it was copied from, compositor-agnostic
  (Hyprland, sway, river, any wlroots compositor).
- Auto-categorization: URL, color, email, file-path, code, or plain text.
- SQLite storage (WAL mode) with FTS5 full-text search over content, app,
  window title, and file paths.
- Hash-based dedup with a merge window — a value copied via both the system
  clipboard and an nvim yank hook merges into one entry.
- Configurable retention caps per kind, with pinned entries exempt.
- Configurable capture-blocking filters (app, title, content regex);
  password-manager clipboard offers are always skipped.
- Full management CLI: list/search/filter, get, copy-back, edit, pin/unpin,
  delete (by id/app/category/kind/age/regex/query), prune.
- `clipvault insert` for external sources (nvim `TextYankPost` hook) with
  filetype/register/line-range metadata.

## Install

```sh
cargo install --path .
```

Requires a Wayland compositor with `wlr-data-control` support. Foreign-toplevel
support is optional — without it, entries are stored without app/title
attribution.

## Usage

Run the daemon (add to your compositor's autostart):

```sh
clipvault daemon
```

List recent entries:

```sh
clipvault list
clipvault list --json
clipvault list -q needle
clipvault list --app com.mitchellh.ghostty
clipvault list --category url
clipvault list --kind image
clipvault list --pinned
clipvault list --limit 50 --group-by app
```

Inspect and copy:

```sh
clipvault get <id>
clipvault get <id> --raw
clipvault copy <id>
```

Edit an entry (opens `$EDITOR` on a temp file, or reads stdin):

```sh
clipvault edit <id>
echo "new content" | clipvault edit <id> --content-from-stdin
```

Pin entries so they're never pruned or deleted in bulk:

```sh
clipvault pin <id>
clipvault unpin <id>
```

Delete with filters:

```sh
clipvault delete --id 42
clipvault delete --app org.keepassxc.KeePassXC --yes
clipvault delete --category url --yes
clipvault delete --older-than 30d --yes
clipvault delete --pattern '(?i)secret' --yes
clipvault delete --all --dry-run
clipvault delete --all --include-pinned --yes
```

Prune to configured retention caps:

```sh
clipvault prune
```

Insert from an external source (used by the nvim hook, see below):

```sh
printf '%s' "$content" | clipvault insert --source nvim \
  --file-path "$file" --filetype "$ft" --line-range "$start-$end" --register '"'
```

Launch the TUI:

```sh
clipvault tui
```

## Config

`~/.config/clipvault/config.toml` (all keys optional, defaults shown):

```toml
[storage]
max_text_bytes = 1048576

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
```

Database: `~/.local/share/clipvault/db.sqlite3`. Images:
`~/.local/share/clipvault/images/`.

## nvim integration

Add to your nvim config (requires nvim ≥ 0.10 for `vim.system`):

```lua
local group = vim.api.nvim_create_augroup("clipvault-yank", { clear = true })
vim.api.nvim_create_autocmd("TextYankPost", {
  group = group,
  callback = function()
    if vim.fn.executable("clipvault") == 0 then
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
      "clipvault", "insert",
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

clipvault is designed to run alongside cliphist/clipse during validation —
none of them interfere with each other since they all read the same Wayland
clipboard independently. Once you're satisfied clipvault is capturing
everything you need:

1. Remove the cliphist watcher and clipse autostart entries from your
   compositor's autostart config.
2. Rebind whatever key opened clipse to open `clipvault tui` instead.
3. Optionally backfill history from cliphist's database before removing it.

## License

MIT
