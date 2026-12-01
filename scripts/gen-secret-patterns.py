#!/usr/bin/env python3
"""Regenerate src/secrets_generated.rs from betterleaks' published rule set.

clipborg refuses to store a clip that is literally a credential. The shapes come from
betterleaks (github.com/betterleaks/betterleaks, MIT), which curates them properly and
updates them when a provider changes format — the same source this repo's
.betterleaks.toml uses via `[extend] useDefault = true`.

Two different surfaces, though: that config gates what enters *this git repo*, and the
generated table gates what enters *the user's clipboard database*. No Rust crate publishes
a rule set of this size as a library — noseyparker's and kingfisher's rule crates are both
`publish = false`, and the crates.io options are either ~17 patterns or too new to lean on
for a security control — so the rules are vendored as data.

Source of truth is `config/betterleaks.toml`, the generated config betterleaks commits to
its own repo. It was `config/gitleaks.toml` until 2026-08-24; betterleaks is the same
author's successor, and the repo swapped scanners wholesale (see .betterleaks.toml). The
TOML is the committed *output* of upstream's Go generator, so it says the same thing as
`cmd/generate/config/rules/*.go` without a hand-rolled Go parser to break on the next
refactor. It also ships each rule's `keywords`, which is precisely the prefilter this table
needs (see PREFILTER below).

Run after a betterleaks release, then run the tests — they are what decide whether the new
table is acceptable:

    ./scripts/gen-secret-patterns.py              # the pinned release below
    ./scripts/gen-secret-patterns.py --tag v1.9.0
    cargo test secrets

Requires network access. Writes src/secrets_generated.rs; review the diff.

WHAT THIS TAKES, AND WHAT IT LEAVES

Only rules whose pattern stands on its own: a documented prefix and a fixed shape, matched
without needing a nearby keyword. Those cannot plausibly be anything but a credential, so a
clip carrying one can be dropped silently.

Deliberately NOT taken: upstream's identifier-proximity rules, which match an identifier
near a high-entropy string (`aws_secret… = <40 chars>`). They are right for scanning a
source file and wrong for a clipboard, where the identifier is usually absent and the 40
characters are indistinguishable from a hash. Blocking on entropy would eat ordinary clips,
and a clipboard manager that silently drops things is worse than one that stores too much.
Anyone who wants that tradeoff has `[filters] content_regex`.

Three filters do that selection, and all three are betterleaks-specific — the old gitleaks
test (the identifier preamble that GenerateSemiGenericRegex emitted) matches NOTHING in
this config and would have silently taken all 416 rules, generic-api-key included:

  * `confidence` — upstream now grades every rule. Only `high` is taken. The `medium` and
    `low` tiers are exactly the context-dependent shapes (`azure-client-id`,
    `generic-password`), and upstream's own CLI defaults to reporting all three because a
    human triages the hit. Nobody triages a dropped clip.
  * `skipReport` — set on rules upstream only surfaces as part of a composite match. Alone
    they are a fragment, not a finding.
  * ASSIGN — the operator alternation upstream's semi-generic template emits
    (`(?:=|>|:{1,3}=|…)`). It is the structural half of "identifier, then separator, then
    secret", and it is the direct replacement for the old IDIOM test. Re-check this one
    first if a regeneration suddenly takes 100 more rules than the last.

FILTERS ARE NOT PORTED

Upstream rules can carry a CEL `filter` (usually an entropy floor) and a `validate` block
that calls the provider. Neither is used here: this table is `regex.is_match` against one
clip on the `insert` path, with no network and no budget for a second pass. A rule that
leans on its entropy filter to stay quiet can therefore be noisier here than it is
upstream — which is what `ordinary_text()` in src/secrets.rs exists to catch.

PREFILTER

Each rule's `keywords` are strings the pattern cannot match without, which is exactly what
the Rust side needs: compiling all patterns costs ~180 ms — fine once in a daemon, absurd
in `clipborg insert`, which runs on every nvim yank. The regex is compiled only when a clip
contains one of the keywords, so ordinary text compiles nothing. Upstream matches keywords
case-insensitively and emits them lowercase, so the Rust side folds case for all of them;
they are lowercased again here rather than trusted.

A rule whose keywords are not implied by its pattern, and whose pattern offers no leading
literal to derive one from, is emitted with an empty prefilter, meaning "always compile" —
slower, never wrong. Three rules are in that state at v1.10.1, together ~0.2 ms per insert.
A note is printed for each; src/secrets.rs pins the list so it cannot grow unnoticed.
"""

import argparse
import pathlib
import re
import subprocess
import sys
import tomllib
import urllib.request

# Pinned rather than `master`: this table is a security control, so it should change when
# someone runs this script and reads the diff, not when upstream merges a PR. And pinned to
# the commit, not the tag: a tag is a pointer upstream can move, a commit SHA names exactly
# the file that was reviewed. The tag stays for display (the generated header names it).
# Bump both together: `git ls-remote https://github.com/betterleaks/betterleaks 'refs/tags/<tag>^{}'`
# (or without `^{}` for a lightweight tag) gives the commit.
DEFAULT_TAG = "v1.10.1"
DEFAULT_COMMIT = "39d5bdcf34db54e944facac5cf6e8b03db5e2b99"
CONFIG_URL = (
    "https://raw.githubusercontent.com/betterleaks/betterleaks/{ref}/config/betterleaks.toml"
)
OUT = pathlib.Path(__file__).resolve().parent.parent / "src" / "secrets_generated.rs"

# The operator alternation upstream's semi-generic template emits between the identifier
# and the secret. Everything carrying it needs context a clipboard does not have.
#
# This replaced gitleaks' identifier-preamble test, which betterleaks does not use at
# all — that preamble now lives in a CEL `filter` instead, so the old test matched zero
# rules and would have taken generic-api-key and friends straight into the table.
ASSIGN = r"(?:=|>|:{1,3}=|\|\||:|=>|\?=|,)"

# Upstream grades every rule. Only `high` is taken: `medium` and `low` are the
# context-dependent shapes, and upstream reports them because a human triages the hit.
KEEP_CONFIDENCE = "high"

# Rules that are the right shape for a repo scan and the wrong shape for a clipboard.
EXCLUDE = {
    "sourcegraph-access-token": "one alternative is a bare [a-fA-F0-9]{40} — that is every git SHA",
    "jwt": "developers copy JWTs to decode them; far too routine to swallow silently",
    "curl-auth-user": "a multi-line match over a shell command, not a token shape",
    # The trailing pragma (same line, as the scanner requires) exempts a rule ID that
    # contains the word "password" followed by prose — no credential is present.
    "nuget-config-password": "an XML file shape; nobody copies it as a clip",  # betterleaks:allow
    "facebook-access-token": r"\d{15,16}(\||%)… is loose enough to hit ordinary URLs",
    "gitlab-pat-routable": "its prefix is already matched by gitlab-pat; a second rule would only mislabel the log line",
    "gitlab-pat-routable-versioned": "same, and it is a second spelling of the routable form",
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

# Prefilters read off the pattern by hand, for rules whose upstream keywords are not implied
# by the pattern AND whose leading literal cannot be derived (the pattern opens with an
# alternation whose branches do not share one). Without an entry here such a rule is
# compiled on every insert, which is safe. An entry must list a literal that EVERY branch
# requires, or the rule silently stops matching — re-read the upstream regex on every bump.
PREFILTER = {
    # `\b(?:AccountKey|(?:azure…)?(?:storage…)?(?:account…)?(?:access…)?key)\b…` — every
    # branch ends in `key` (case-insensitive). v1.10.0 dropped `key` from upstream's keywords.
    "azure-storage-account-key": ["key"],
    # `(?:hvs\.…|s\.(?i:[a-z0-9]{24}))` — the legacy `s.` form has no other literal. `s.` is
    # in most prose, so this rule compiles for most clips; it is listed here only so the
    # `hvs.` keyword alone can never be mistaken for a complete prefilter again.
    "vault-service-token": ["hvs.", "s."],
}

# Documented prefixes with no rule upstream. Kept here rather than in the hand-written
# module so there is exactly one table, and one place to look.
EXTRA = {
    # Google issues these constantly and upstream only covers the AIza… API key.
    "google-oauth-access-token": (r"ya29\.[\w.-]{20,}", ["ya29."]),
    "google-oauth-client-secret": (r"GOCSPX-[\w-]{28}", ["gocspx-"]),
    # Google account app passwords: four lowercase quads. The bare form is a real English
    # sentence often enough ("this that then when") to be unusable, so it is anchored to the
    # assignment it is nearly always copied with.
    "google-app-password": (
        r"(?i)(?:password|passwd|pwd)\s*[:=]\s*[\x22']?[a-z]{4}(?: [a-z]{4}){3}",
        ["password", "passwd", "pwd"],
    ),
    "npmrc-auth-token": (r"_authToken\s*=\s*\S{20,}", ["_authtoken"]),
    # A GCP service-account key is a JSON blob, and people copy the whole thing.
    # betterleaks v1.8.1 DOES carry a `gcp-service-account` rule, but it requires the
    # private_key body and the x509 URL to be present in the same blob — true of the file,
    # false of the header someone copies out of it. This entry deliberately shadows that
    # rule (same id) and matches the marker every one of those files contains, with the
    # spacing relaxed because a pretty-printer will have moved it.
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
    (
        "Package registries",
        ["npm", "pypi-", "rubygems-", "clojars-", "artifactory-", "docker-", "dockerhub-",
         "crates-io-", "deno-", "thunderstore-"],
    ),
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


# A keyword is only useful as a prefilter if the regex CANNOT match without it. Upstream
# does not promise that — betterleaks' keywords are scan hints, and several are the provider
# NAME for a rule whose pattern never contains it: `twilio-api-key` is `SK[0-9a-fA-F]{32}`
# with the keyword `twilio`, and `cloudflare-origin-ca-key` carries `cloudflare`. Copying
# those through would silently disable the rule for every clip that is just the token —
# which is exactly the failure `the_prefilter_never_hides_a_match` caught on the first run
# of this against betterleaks.
#
# So a keyword is kept only when it is visible as a literal in the pattern, and otherwise
# the prefilter is DERIVED from the pattern's own leading literals. Both are conservative:
# they can filter less than upstream's keywords, never more.
DEESCAPE = re.compile(r"\\([.\-_/~])")
LEADING_NOOP = re.compile(r"\(\?[a-zA-Z]+\)|\\b|\\A|\^|\((?:\?:)?(?=[^?])")
LITERAL_ALTERNATION = re.compile(r"\((?:\?:)?([A-Za-z0-9_.+\-]+(?:\|[A-Za-z0-9_.+\-]+)+)\)")
REGEX_META = set(".^$*+?()[]{}|\\")
MAX_DERIVED = 8


def keyword_is_implied(keyword: str, pattern: str) -> bool:
    """Is this keyword a literal the pattern must match?

    Escapes are unwrapped first, so an escaped `v1.0-` in the pattern counts as containing
    the keyword `v1.0-`.
    """
    return keyword.lower() in DEESCAPE.sub(r"\1", pattern).lower()


def has_top_level_alternation(body: str) -> bool:
    """Does the group whose body starts here have a `|` outside any nested group or class?"""
    depth = 0
    in_class = False
    i = 0
    while i < len(body):
        char = body[i]
        if char == "\\":
            i += 2
            continue
        if in_class:
            in_class = char != "]"
        elif char == "[":
            in_class = True
            # `[]…]` and `[^]…]`: a leading `]` is a member, not the end of the class.
            if body[i + 1 : i + 2] == "^":
                i += 1
            if body[i + 1 : i + 2] == "]":
                i += 1
        elif char == "(":
            depth += 1
        elif char == ")":
            if depth == 0:
                return False
            depth -= 1
        elif char == "|" and depth == 0:
            return True
        i += 1
    return False


def leading_literals(pattern: str) -> list[str]:
    """The literal strings every match must START with, as far as they can be read off.

    Walks the head of the pattern, stepping over anchors, inline flags and group openers,
    expanding a pure-literal alternation (`(?:sk|rk)_`) into one candidate per branch, and
    stopping at the first real metacharacter. Whatever it returns is implied by the pattern
    by construction, so it is always a safe prefilter.
    """
    candidates = [""]
    rest = pattern
    while True:
        # Alternation FIRST. `(?:` is also a group opener, and stepping over it would leave
        # `sk|rk)_…` behind — the literal walk below then stops at the `|` and yields `sk`
        # alone, quietly dropping every `rk_live_…` token from the prefilter.
        alternation = LITERAL_ALTERNATION.match(rest)
        if alternation:
            branches = alternation.group(1).split("|")
            if len(candidates) * len(branches) > MAX_DERIVED:
                break
            candidates = [c + b for c in candidates for b in branches]
            rest = rest[alternation.end() :]
            continue
        noop = LEADING_NOOP.match(rest)
        if noop:
            # Stepping into a group is only safe if the group has ONE branch. In
            # `(?:AccountKey|(?:azure…)?key)` the walk below would read `AccountKey` and
            # stop at the `|`, and in `(?:hvs\.…|s\.…)` it reads `hvs.` and stops at a
            # class — either way the literal belongs to the first branch only, and every
            # match through the others would be hidden by the prefilter.
            if noop.group().startswith("(") and has_top_level_alternation(rest[noop.end() :]):
                return []
            rest = rest[noop.end() :]
            continue
        break

    literal = ""
    i = 0
    while i < len(rest):
        char = rest[i]
        if char == "\\" and i + 1 < len(rest) and rest[i + 1] in ".-_/~+":
            literal += rest[i + 1]
            i += 2
            continue
        if char in REGEX_META:
            break
        literal += char
        i += 1

    out = sorted({(c + literal).lower() for c in candidates})
    return [c for c in out if len(c) >= 2]


def prefilter_for(rule_id: str, pattern: str, keywords: list[str]) -> list[str]:
    if keywords and all(keyword_is_implied(k, pattern) for k in keywords):
        return keywords
    derived = leading_literals(pattern)
    unsupported = [k for k in keywords if not keyword_is_implied(k, pattern)]
    print(
        f"note: {rule_id}: upstream keywords {unsupported} are not implied by the pattern; "
        + (f"using {derived}" if derived else "no prefilter (always compiled)"),
        file=sys.stderr,
    )
    return derived


def relax_big_repeats(pattern: str) -> str:
    return BIG_REPEAT.sub(
        lambda m: f"{{{m.group(1)},}}" if int(m.group(2)) > 200 else m.group(0), pattern
    )


def fetch_rules(tag: str) -> dict[str, tuple[str, list[str]]]:
    # The pinned tag is fetched by its commit; any other --tag is fetched by name, unpinned,
    # which is fine for trying a release out and the reason to pin it before committing.
    ref = DEFAULT_COMMIT if tag == DEFAULT_TAG else tag
    url = CONFIG_URL.format(ref=ref)
    print(f"fetching {url}" + ("" if ref != tag else " (unpinned tag)"), file=sys.stderr)
    with urllib.request.urlopen(url, timeout=120) as r:
        config = tomllib.loads(r.read().decode())

    rules: dict[str, tuple[str, list[str]]] = {}
    dropped = {"no-regex": 0, "semi-generic": 0, "low-confidence": 0, "skip-report": 0}
    for rule in config["rules"]:
        # `pkcs12-file` and friends match on path, not content — nothing here to run.
        if "regex" not in rule:
            dropped["no-regex"] += 1
            continue
        # A composite fragment. Upstream only surfaces it as part of a larger match.
        if rule.get("skipReport"):
            dropped["skip-report"] += 1
            continue
        if rule.get("confidence") != KEEP_CONFIDENCE:
            dropped["low-confidence"] += 1
            continue
        if ASSIGN in rule["regex"]:
            dropped["semi-generic"] += 1
            continue
        keywords = sorted({k.lower() for k in rule.get("keywords", [])})
        if rule["id"] in PREFILTER:
            prefilter = PREFILTER[rule["id"]]
            missing = [k for k in prefilter if not keyword_is_implied(k, rule["regex"])]
            if missing:
                sys.exit(f"PREFILTER['{rule['id']}']: {missing} no longer in the upstream regex")
        else:
            prefilter = prefilter_for(rule["id"], rule["regex"], keywords)
        rules[rule["id"]] = (rule["regex"], prefilter)
    print(
        f"{len(config['rules'])} rules upstream: {len(rules)} self-standing; skipped "
        + ", ".join(f"{n} {why}" for why, n in dropped.items() if n),
        file=sys.stderr,
    )
    return rules


def rust_raw(s: str) -> str:
    return f'r#"{s}"#' if '"' in s else f'r"{s}"'


def main() -> int:
    ap = argparse.ArgumentParser(description="Regenerate src/secrets_generated.rs.")
    ap.add_argument(
        "--tag", default=DEFAULT_TAG, help=f"betterleaks release tag (default {DEFAULT_TAG})"
    )
    args = ap.parse_args()

    rules = fetch_rules(args.tag)
    if len(rules) < 120:
        print(f"only {len(rules)} usable rules — upstream layout probably changed", file=sys.stderr)
        return 1

    for rid in PREFILTER:
        if rid not in rules:
            print(f"note: prefilter '{rid}' is no longer taken upstream — drop it", file=sys.stderr)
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
        f"// Source: betterleaks {args.tag}, config/betterleaks.toml (MIT).",
        "//",
        "// Regenerate after a betterleaks release:  ./scripts/gen-secret-patterns.py",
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
