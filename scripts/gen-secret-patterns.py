#!/usr/bin/env python3
"""Regenerate src/secrets_generated.rs from gitleaks' published rule set.

clipborg refuses to store a clip that is literally a credential. The shapes come from
gitleaks (github.com/gitleaks/gitleaks, MIT), which curates them properly and updates them
when a provider changes format — the same source this repo's .gitleaks.toml uses via
`[extend] useDefault = true`.

Two different surfaces, though: that config gates what enters *this git repo*, and the
generated table gates what enters *the user's clipboard database*. No Rust crate publishes
a rule set of this size as a library — noseyparker's and kingfisher's rule crates are both
`publish = false`, and the crates.io options are either ~17 patterns or too new to lean on
for a security control — so the rules are vendored as data.

Source of truth is `config/gitleaks.toml`, the generated config gitleaks commits to its own
repo. Earlier versions of this script parsed `cmd/generate/config/rules/*.go` instead; the
TOML is the committed *output* of that same generator, so it says the same thing without a
hand-rolled Go parser to break on the next refactor. It also ships each rule's `keywords`,
which is precisely the prefilter this table needs (see PREFILTER below).

Run after a gitleaks release, then run the tests — they are what decide whether the new
table is acceptable:

    ./scripts/gen-secret-patterns.py              # the pinned release below
    ./scripts/gen-secret-patterns.py --tag v8.31.0
    cargo test secrets

Requires network access. Writes src/secrets_generated.rs; review the diff.

WHAT THIS TAKES, AND WHAT IT LEAVES

Only rules whose pattern stands on its own: a documented prefix and a fixed shape, matched
without needing a nearby keyword. Those cannot plausibly be anything but a credential, so a
clip carrying one can be dropped silently.

Deliberately NOT taken: gitleaks' semi-generic rules, which match an identifier near a
high-entropy string (`aws_secret… = <40 chars>`). They are right for scanning a source file
and wrong for a clipboard, where the identifier is usually absent and the 40 characters are
indistinguishable from a hash. Blocking on entropy would eat ordinary clips, and a
clipboard manager that silently drops things is worse than one that stores too much. Anyone
who wants that tradeoff has `[filters] content_regex`.

Those rules are recognised by the identifier-proximity idiom `[\\w.-]{0,50}?(?:…)` that
gitleaks' GenerateSemiGenericRegex helper emits — 101 of 222 rules at v8.30.1. That is a
shape test rather than the constructor name the old Go-parsing version could read, so IDIOM
below is the one thing to re-check if upstream changes that helper.

PREFILTER

Each rule's `keywords` are strings the pattern cannot match without, which is exactly what
the Rust side needs: compiling all ~110 patterns costs ~150 ms — fine once in a daemon,
absurd in `clipborg insert`, which runs on every nvim yank. The regex is compiled only when
a clip contains one of the keywords, so ordinary text compiles nothing. gitleaks matches
keywords case-insensitively and emits them lowercase, so the Rust side folds case for all
of them.

A rule with no keywords is emitted with an empty prefilter, meaning "always compile" —
slower, never wrong.
"""

import argparse
import pathlib
import re
import subprocess
import sys
import tomllib
import urllib.request

# Pinned rather than `master`: this table is a security control, so it should change when
# someone runs this script and reads the diff, not when upstream merges a PR.
DEFAULT_TAG = "v8.30.1"
CONFIG_URL = "https://raw.githubusercontent.com/gitleaks/gitleaks/{tag}/config/gitleaks.toml"
OUT = pathlib.Path(__file__).resolve().parent.parent / "src" / "secrets_generated.rs"

# The signature of gitleaks' GenerateSemiGenericRegex: match an identifier, skip up to 50
# characters, then the secret. Everything carrying it needs context a clipboard does not
# have.
IDIOM = r"[\w.-]{0,50}?"

# Rules that are the right shape for a repo scan and the wrong shape for a clipboard.
EXCLUDE = {
    "sourcegraph-access-token": "one alternative is a bare [a-fA-F0-9]{40} — that is every git SHA",
    "jwt": "developers copy JWTs to decode them; far too routine to swallow silently",
    "curl-auth-user": "a multi-line match over a shell command, not a token shape",
    # The trailing pragma (same line, as the scanner requires) exempts a rule ID that
    # contains the word "password" followed by prose — no credential is present.
    "nuget-config-password": "an XML file shape; nobody copies it as a clip",  # betterleaks:allow
    "freemius-secret-key": "a PHP source shape, same reason",
    "facebook-access-token": r"\d{15,16}(\||%)… is loose enough to hit ordinary URLs",
    "gitlab-pat-routable": "its prefix is already matched by gitlab-pat; a second rule would only mislabel the log line",
    "gitlab-runner-authentication-token-routable": "same, versus gitlab-runner-authentication-token",
}

# Rules kept, but with a weak alternative removed. A prefix that also occurs inside ordinary
# base64 is fine for a repo scan (a human triages the hit) and not fine for a clipboard (the
# clip just disappears).
OVERRIDE = {
    # Upstream is `(?:EAAA|sq0atp-)[\w-]{22,60}`, keyword `eaaa`. `EAAA` is four base64
    # characters, and a run of zero bytes encodes to exactly that — every OpenSSH private
    # key body contains one, as does most encoded binary. Verified: the `EAAA` alternative
    # claimed an ssh key before the private-key rule could. Square's `sq0atp-` is kept.
    "square-access-token": (r"sq0atp-[\w-]{22,60}", ["sq0atp-"]),
}

# Documented prefixes with no rule upstream. Kept here rather than in the hand-written
# module so there is exactly one table, and one place to look.
EXTRA = {
    # Google issues these constantly and gitleaks only covers the AIza… API key.
    "google-oauth-access-token": (r"ya29\.[\w.-]{20,}", ["ya29."]),
    "google-oauth-client-secret": (r"GOCSPX-[\w-]{28}", ["gocspx-"]),
    "docker-hub-pat": (r"dckr_pat_[A-Za-z0-9_-]{27}", ["dckr_pat_"]),
    # Google account app passwords: four lowercase quads. The bare form is a real English
    # sentence often enough ("this that then when") to be unusable, so it is anchored to the
    # assignment it is nearly always copied with.
    "google-app-password": (
        r"(?i)(?:password|passwd|pwd)\s*[:=]\s*[\x22']?[a-z]{4}(?: [a-z]{4}){3}",
        ["password", "passwd", "pwd"],
    ),
    "npmrc-auth-token": (r"_authToken\s*=\s*\S{20,}", ["_authtoken"]),
    # A GCP service-account key is a JSON blob, and people copy the whole thing. gitleaks
    # v8.30.1 carries this as a filename rule, which is no use to a clipboard — so it is
    # matched on the marker every one of those files contains, with the spacing relaxed
    # because a pretty-printer will have moved it.
    "gcp-service-account": (
        r'"type"\s*:\s*"service_account"',
        ["service_account"],
    ),
}

# Presentation only — grouping keeps a 110-line table readable. Order is first-match.
GROUPS = [
    # First on purpose. A PEM block is the least ambiguous thing in this table, and its
    # base64 body will incidentally contain other providers' prefixes; first-match order is
    # what keeps the logged rule id honest.
    ("Private keys", ["private-key"]),
    ("GitHub", ["github-"]),
    ("GitLab", ["gitlab-"]),
    ("AWS", ["aws-"]),
    ("Google Cloud / Google", ["gcp-", "google-"]),
    ("Azure", ["azure-"]),
    ("Cloudflare", ["cloudflare-"]),
    ("AI providers", ["anthropic-", "openai-", "perplexity-", "huggingface-"]),
    ("Package registries", ["npm", "pypi-", "rubygems-", "clojars-", "artifactory-", "docker-"]),
    ("Chat & comms", ["slack-", "sendgrid-", "sendinblue-", "twilio-"]),
    ("Payments & commerce", ["stripe-", "square-", "shopify-", "shippo-", "duffel-", "flutterwave-"]),
    ("Secrets managers & identity", ["1password-", "age-", "vault-", "authress-", "openshift-", "intra42-"]),
    (
        "Infrastructure & platforms",
        ["digitalocean-", "heroku-", "scalingo-", "flyio-", "pulumi-", "hashicorp-", "harness-",
         "databricks-", "planetscale-", "clickhouse-", "alibaba-"],
    ),
    (
        "Observability & dev tooling",
        ["grafana-", "sentry-", "datadog-", "dynatrace-", "doppler-", "postman-", "linear-",
         "airtable-", "asana-", "atlassian-", "adobe-", "octopus-", "prefect-", "readme-",
         "settlemint-", "infracost-", "maxmind-", "frameio-", "easypost-", "sidekiq-"],
    ),
]

# Rust's regex crate compiles to a DFA with a hard size budget, and a bounded repetition with
# a large ceiling expands to that many states: `[\w-]{50,1000}` alone blows past 10 MB. Go's
# RE2 does not care, so upstream writes these freely. An open-ended `{50,}` matches exactly
# the same strings here — the ceiling only ever mattered as a performance hint.
BIG_REPEAT = re.compile(r"\{(\d+),(\d{3,})\}")


def relax_big_repeats(pattern: str) -> str:
    return BIG_REPEAT.sub(
        lambda m: f"{{{m.group(1)},}}" if int(m.group(2)) > 200 else m.group(0), pattern
    )


def fetch_rules(tag: str) -> dict[str, tuple[str, list[str]]]:
    url = CONFIG_URL.format(tag=tag)
    print(f"fetching {url}", file=sys.stderr)
    with urllib.request.urlopen(url, timeout=120) as r:
        config = tomllib.loads(r.read().decode())

    rules: dict[str, tuple[str, list[str]]] = {}
    semi_generic = 0
    for rule in config["rules"]:
        # `pkcs12-file` and friends match on path, not content — nothing here to run.
        if "regex" not in rule:
            continue
        if IDIOM in rule["regex"]:
            semi_generic += 1
            continue
        rules[rule["id"]] = (rule["regex"], sorted(set(rule.get("keywords", []))))
    print(
        f"{len(config['rules'])} rules upstream: {len(rules)} self-standing, "
        f"{semi_generic} semi-generic (skipped)",
        file=sys.stderr,
    )
    return rules


def rust_raw(s: str) -> str:
    return f'r#"{s}"#' if '"' in s else f'r"{s}"'


def main() -> int:
    ap = argparse.ArgumentParser(description="Regenerate src/secrets_generated.rs.")
    ap.add_argument(
        "--tag", default=DEFAULT_TAG, help=f"gitleaks release tag (default {DEFAULT_TAG})"
    )
    args = ap.parse_args()

    rules = fetch_rules(args.tag)
    if len(rules) < 80:
        print(f"only {len(rules)} usable rules — upstream layout probably changed", file=sys.stderr)
        return 1

    for rid in EXCLUDE:
        if rid not in rules:
            print(f"note: exclusion '{rid}' is no longer taken upstream — drop it", file=sys.stderr)

    merged = {
        rid: (relax_big_repeats(rx), kw) for rid, (rx, kw) in rules.items() if rid not in EXCLUDE
    }
    for rid, entry in OVERRIDE.items():
        if rid not in merged:
            print(f"note: override '{rid}' is no longer taken upstream — drop it", file=sys.stderr)
        merged[rid] = entry
    merged.update(EXTRA)

    def emit(rid: str) -> str:
        pattern, keywords = merged[rid]
        pre = "&[" + ", ".join(rust_raw(k) for k in keywords) + "]"
        return f'    SecretPattern {{ id: "{rid}", regex: {rust_raw(pattern)}, prefilter: {pre} }},'

    out: list[str] = [
        "// @generated by scripts/gen-secret-patterns.py — DO NOT EDIT BY HAND.",
        f"// Source: gitleaks {args.tag}, config/gitleaks.toml (MIT).",
        "//",
        "// Regenerate after a gitleaks release:  ./scripts/gen-secret-patterns.py",
        "// The curation — what is taken, what is left, and why — lives in that script.",
        "",
        "use super::SecretPattern;",
        "",
        "pub(super) const GENERATED: &[SecretPattern] = &[",
    ]
    used: set[str] = set()
    for title, prefixes in GROUPS:
        ids = sorted(k for k in merged if k not in used and any(k.startswith(p) for p in prefixes))
        if not ids:
            continue
        used |= set(ids)
        out.append(f"    // --- {title} " + "-" * max(3, 74 - len(title)))
        out += [emit(i) for i in ids]
    if rest := sorted(set(merged) - used):
        out.append("    // --- Other " + "-" * 67)
        out += [emit(i) for i in rest]
    out += ["];", ""]

    OUT.write_text("\n".join(out))
    print(f"wrote {OUT} — {len(merged)} patterns", file=sys.stderr)
    # rustfmt directly, NOT `cargo fmt -- <file>`: that formats every target in the crate
    # regardless of the paths given, and this tree is not rustfmt-clean. One run of it
    # reflowed 8 unrelated files into a security commit.
    subprocess.run(["rustfmt", "--edition", "2024", str(OUT)], check=False)
    print("now run: cargo test secrets", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
