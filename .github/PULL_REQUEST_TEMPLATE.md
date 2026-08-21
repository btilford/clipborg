## What and why

<!-- What changes, and what problem it solves. Link the issue if there is one. -->

## How this was written

<!-- Tick one. Not a judgement — a reviewer reads AI-written code differently from
     hand-written code, and guessing wrong wastes both our time. -->

- [ ] **Human-written** — I wrote this; any tooling was autocomplete-scale
- [ ] **AI-assisted** — an agent drafted or refactored parts, I directed and reviewed every line
- [ ] **AI-generated** — an agent produced substantially all of it; I have read it and I
      understand it well enough to defend it in review

Whichever applies: you are the author. "The model wrote it" is not an answer to a review
comment, and an explanation you cannot give without re-prompting means the change is not
ready.

## Size

<!-- Aim for **under ~400 changed lines**, excluding generated files and lockfiles. That is
     roughly the point past which review quality falls off a cliff, and it is a guideline,
     not a gate — a mechanical rename or a regenerated table can be far larger and still be
     reviewable in one sitting. If this is over that and cannot be split, say why here. -->

- [ ] Under ~400 changed lines, or split into a stack, or the reason it can't be is below

## Testing

<!-- What you ran, and what a reviewer should run. `cargo test` is the floor.
     Wayland/macOS behaviour that only a human can see: say so and say what you saw. -->

## Checklist

- [ ] `cargo test` and `cargo clippy --all-targets` pass
- [ ] Touching the macOS backend? `./scripts/check-macos.sh` typechecks it from Linux
- [ ] New config key? `examples/config.toml` documents it — a test fails the build otherwise
- [ ] No secret, credential, hostname, private IP or personal email in the diff **or the
      commit message** (the hooks check both; nothing checks a force-push that skipped them)
- [ ] Changing a subsystem that has design notes? Their rationale still holds, or you updated them
