# AGENTS.md

Guidance for coding agents working in this repo. `CLAUDE.md` points here; keep this file the
single source so every harness reads the same rules.

Maintainers may have a git-excluded `docs/agents/` folder with local workflow config (issue
tracker, triage). If it exists, read `docs/agents/AGENTS.md` and follow it; it is never committed.

## What this repo is

clipborg is a clipboard-history daemon, CLI, TUI and popup. It watches the Wayland clipboard
(`zwlr_data_control_manager_v1`) and the macOS clipboard (NSPasteboard) as equals, records
which app each clip came from, categorizes it, and stores it in SQLite with FTS5 search. Both
backends are built and tested in CI, macOS on a real Mac runner.

Version is **0.0.1** everywhere until the first real release. Do not bump it.

The repo is public (or about to be): everything you write, including commit messages, is
published. Read "Gates" before your first commit.

## Layout

| Path | What |
|---|---|
| `src/` | The `clipborg` binary: `cli.rs` (clap), `daemon/`, `db.rs` + `schema*.sql`, `platform/` (`wayland/`, `macos/`, `fake.rs`), `tui/`, `llm/`, `remote/` (opt-in fetchers), `secrets*.rs`, `config.rs` |
| `crates/clipborg-ipc/` | IPC request/response types shared by the daemon and the popup |
| `crates/clipborg-gui/` | GPUI popup; talks to the daemon only over the socket, never opens the DB |
| `examples/` | `config.toml` (exhaustive, test-enforced), `config.local.toml`, `tmux.conf`, the Quickshell QML module |
| `packaging/` | systemd user unit, Homebrew formula, macOS `.app` bundle script |
| `scripts/` | Gates and helpers (`check-images.sh`, `no-local-values.sh`, `check-macos.sh`, `stage-site.sh`, `check-site.sh`) |
| `docs/` | README illustrations only (`clipborg.png`, `paperclip.png`) |
| `site/` | Hand-written static site, published to GitHub Pages. No build step |
| `assets/icons/` | App icon variants |

## Build, test, lint

```sh
cargo build --workspace --locked
cargo test --workspace --locked      # no daemon, no real clipboard; a few seconds
cargo clippy --workspace --all-targets --locked
cargo fmt --all --check
cargo check -p clipborg-gui --no-default-features   # the popup without GStreamer
./scripts/check-macos.sh             # typecheck the macOS backend from Linux (needs zig)
```

The popup links GStreamer, fontconfig, freetype, xkbcommon, wayland and xcb. The exact
Debian package list is in `.github/workflows/ci.yml` ("System libraries"). The root package
alone (`cargo build`, `cargo install --path .`) does not need them.

MSRV is Rust 1.98 (`rust-version` in `Cargo.toml`); macOS needs it.

## Conventions

- **A new config key needs a line in `examples/config.toml`.** A test fails the build
  otherwise; do not work around it.
- A bug fix gets a test that fails without it.
- Conventional Commits (`feat:`, `fix(gui):`, `docs:`, `chore:`). The body says *why*.
- Keep PRs under about 400 changed lines (generated files and lockfiles excluded), or split.
- Exact dependency versions and a committed `Cargo.lock`; use `--locked`.
- Do not add crate-level `#![allow(clippy::...)]` to reach green.
- Code that is not Linux-only must stay portable: platform APIs go behind `cfg` and live in
  `src/platform/`.
- Tests never touch the real clipboard, the real config or `~/.local/share/clipborg`. Use the
  fake platform, `CLIPBORG_CONFIG` with a scratch path, and temp dirs.

## Docs: where each fact lives

- `README.md` is the reference. Every command and flag in it must match
  `clipborg <command> --help` and the source; check before editing.
- `site/` is a short front door that links to the README and `examples/` for depth. Do not
  copy README sections into it; link. A fact stated in two places drifts.
- `examples/config.toml` is the config reference; the README excerpt is abridged from it.
- The mascot is "the paper clip". Never give it the name of the old office-suite assistant,
  in the repo, site, alt text, filenames or commit messages.

## Images

Images are an allowlist: `assets/icons/**`, `docs/clipborg.png`, `docs/paperclip.png`, the eleven comic pages `site/comic/act[12]-pNN.jpg`, and
`site/assets/**`. `scripts/check-images.sh` enforces it in CI. Never commit a screenshot of
a real clipboard. To add an image, add it to the allowlist in that script.

## Gates: read before your first commit

1. **betterleaks** (`.betterleaks.toml`): credentials. `mise run lint:secrets`,
   `mise run lint:history`. The pre-commit hook runs it on staged changes and the
   commit-msg hook on the message.
2. **`scripts/no-local-values.sh`** (`mise run lint:private`): generic private-content
   shapes (IP addresses, infrastructure hostnames, internal DNS names, MAC addresses,
   home-directory paths, emails, phone numbers) in the tree (`--all`), the staged diff
   (pre-commit) and commit messages (`--message`). The script is a byte-identical vendored
   copy of a canonical one: never edit it here; `--check-pin` (run in CI) compares it to
   `scripts/no-local-values.sha256`. To update it, re-copy the canonical script and
   refresh the `.sha256` pin together; never hand-edit either. Optional
   `.no-local-values.exclude` lists literal paths to skip. Values and patterns that are
   private by identity live in untracked local files and are only checked on a dev box.
   CI runs `--range BASE [HEAD]`, which gates every commit message in the range plus the
   PR title and body (env `GATE_TITLE` / `GATE_BODY`) and prints only commit SHAs.
   The per-line marker `gate-allow` is a documented exception to "fix the content": it
   applies to one line, suppresses the shape checks only, and is never for a local value.
   Prefer an exempt documentation value; keep a marker out of rustdoc and any
   user-visible string.
3. **`scripts/check-images.sh`**: the image allowlist above.
4. **`scripts/check-site.sh`**: the staged site has no broken local links and no external
   hosts or trackers.

Rules:

- **Never commit with `--no-verify`.** If a gate fires, fix the content.
- Commit messages are scanned like files. No paths, hostnames, emails or log output with
  real values.
- Use placeholders in docs, tests and examples: `/path/to/project`, `$HOME/...`, `my-host`,
  `example.com`, `user@example.com`, and the RFC 5737 ranges `192.0.2.x`, `198.51.100.x`,
  `203.0.113.x`.
- Never paste a real clipboard dump, database or log into an issue, PR or commit.
- No `.env`, `.mcp.json`, `config.local.toml` or `.claude/settings.local.json` in commits.
  They are gitignored for that reason.

## Git and releases

- Default branch `master`. It is protected: changes land by pull request with all checks
  green. Never push to `master`, never force-push.
- Branch from fetched `master`, open the PR as a draft first.
- Do not create tags or releases, and do not change repository settings, visibility, the
  `PAGES_PUBLISH` variable or Pages itself. Those are the maintainer's call.

## Site

`site/` is plain HTML and one stylesheet. No framework, no bundler, no CDN, no web fonts,
no analytics. `scripts/stage-site.sh` copies `site/` plus the allowed images into `_site/`
(gitignored); `.github/workflows/pages.yml` builds and checks it on every PR and deploys it
only on `master` and only when the repository variable `PAGES_PUBLISH` is `'true'`. Preview
locally (site pages write `@REPO@` for the repo URL; `stage-site.sh` fills it from
`GITHUB_REPOSITORY`, so an owner move needs no site edits):

```sh
scripts/stage-site.sh && python3 -m http.server -d _site 8000
```

## What not to do

- Do not treat macOS as second-class: a change to shared code must keep both backends
  building and their tests passing.
- Do not add telemetry, update checks or any network call that is not opt-in under
  `[remote]` or an LLM provider the user configured.
- Do not log clip content. Log rule ids and ids, never values.
