# Security

clipborg stores everything you copy. A bug here can expose passwords, tokens and private
messages, so please report security problems privately.

## Reporting a vulnerability

Use GitHub's private vulnerability reporting: the **Security** tab of this repository →
**Report a vulnerability**. Only the maintainer sees the report.

Please don't open a public issue, pull request or discussion for a security problem.

Include what you can of:

- the version (`clipborg --version`) or commit, and the platform (Wayland compositor or
  macOS version);
- what an attacker can do, and what they need first (another local user, a crafted clip, a
  malicious config file, a network position for `[remote]` fetches, …);
- steps to reproduce.

**Redact before you send.** Logs, screenshots and databases from a real install contain
your clipboard history. Reproduce with throwaway content where you can.

## What counts

In scope, for example:

- anything that lets another local user, or a process outside your session, read or change
  your clipboard history, or talk to your daemon (the `clipborg.sock` socket, the database
  and image files, temp files);
- a clip that runs code or a command it shouldn't (actions, previews, the popup's `:`
  commands, LLM harness arguments);
- clipboard content leaving the machine without your say-so (`[remote]` fetches, LLM
  providers);
- the secret filter missing a credential format it claims to cover.

Out of scope: problems that need an attacker who already runs code as your user, and
the clipboard contents an app you copied from chooses to put there.

## What happens next

This is a one-person project, so there's no fixed response time. You'll get an
acknowledgement when the report has been read, and a fix or a decision before anything is
made public. Credit is given in the release notes unless you'd rather not be named.

Only the latest release and `master` get security fixes.
