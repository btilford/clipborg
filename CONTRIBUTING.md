# Contributing

Thanks for looking. clipborg is a one-person project, so a short issue before a large change
saves both of us time: say what you want to change and why, and we can agree on the shape
before you write it.

Security problems go through private reporting, not issues or pull requests. See
[SECURITY.md](SECURITY.md).

## Build and test

```sh
cargo build
cargo test                      # no external services, no real clipboard, a few seconds
cargo clippy --all-targets
cargo fmt --all --check
mise install && mise run hooks  # betterleaks + the pre-commit hook
```

The GUI popup (`crates/clipborg-gui`) links GStreamer for its media player. Install the
GStreamer development packages, or build it without the player:
`cargo build -p clipborg-gui --no-default-features`.

On Linux, `./scripts/check-macos.sh` typechecks the macOS backend without an Apple SDK. It
proves the code compiles and nothing more; CI runs the real build and tests on a Mac.

## Pull requests

- **Keep them small.** Under about 400 changed lines, excluding generated files and
  lockfiles, or split into a stack. The template asks why if a change can't be split.
- **Tests come with the change.** A bug fix gets a test that fails without it.
- **New config keys** need a line in `examples/config.toml`, or a test fails the build.
- **Commits** follow [Conventional Commits](https://www.conventionalcommits.org/)
  (`fix(gui): …`, `feat(tui): …`). Say *why* in the body.
- **Say how it was written.** The template asks whether the change is human-written,
  AI-assisted or AI-generated. Any of the three is fine; you are the author either way,
  and you should be able to explain every line in review.

## Docs and the site

The README is the reference; check every command and flag in it against
`clipborg <command> --help`. `site/` is a short front door that links to the README instead of
copying it. Preview it with `scripts/stage-site.sh && python3 -m http.server -d _site 8000`;
CI runs `scripts/check-site.sh` and `scripts/check-images.sh`. Images are an allowlist (see the
script), and never a screenshot of a real clipboard.

Coding agents: [AGENTS.md](AGENTS.md) has the same rules in one place.

## No secrets, anywhere

The pre-commit hook scans staged changes with betterleaks, and CI scans the whole history.
Commit messages, test fixtures and screenshots count too. Use obviously fake tokens in
tests, and never paste a real clipboard dump into an issue.

## License

By contributing you agree that your work is released under the [MIT License](LICENSE).
