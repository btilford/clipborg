## What and why

<!-- What changes, and what problem it solves. Link the issue if there is one. -->

## Testing

<!-- What you ran, and what a reviewer should run. `cargo test` is the floor.
     Wayland/macOS behaviour that only a human can see: say so and say what you saw. -->

## Checklist

- [ ] `cargo test` and `cargo clippy --all-targets` pass
- [ ] Touching the macOS backend? `./scripts/check-macos.sh` typechecks it from Linux
- [ ] New config key? `examples/config.toml` documents it — a test fails the build otherwise
- [ ] No secret, credential, hostname, private IP or personal email in the diff **or the
      commit message** (the pre-commit hook checks the diff; nothing checks the message)
- [ ] Changing a subsystem with a `docs/PLAN-*.md`? Its rationale still holds, or you updated it
