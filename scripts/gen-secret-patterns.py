#!/usr/bin/env python3
"""Regenerate src/secrets_generated.rs from gitleaks' rule set.

clipborg blocks a clip that is literally a credential. The shapes come from gitleaks
(github.com/gitleaks/gitleaks), which curates them properly and updates them when a
provider changes format — the same source this repo's .gitleaks.toml uses via
`[extend] useDefault = true`.

Two different surfaces, though: that config gates what enters *this git repo*, and the
generated table gates what enters *the user's clipboard database*. There is no way to
share a Go tool's compiled rules with a Rust binary, hence this script rather than a
dependency.

Run it after a gitleaks release, then run `cargo test` — the tests are what actually
decide whether the new table is acceptable:

    ./scripts/gen-secret-patterns.py
    cargo test secrets

Requires network access. Writes src/secrets_generated.rs; review the diff.

WHAT THIS TAKES, AND WHAT IT LEAVES

Only gitleaks rules whose pattern stands on its own: a documented prefix and a fixed
shape, matched without needing a nearby keyword. Those cannot plausibly be anything but a
credential, so they can be dropped silently.

Deliberately NOT taken: gitleaks' `GenerateSemiGenericRegex` rules, which match on an
identifier near a high-entropy string (`aws_secret… = <40 chars>`). They are right for
scanning a source file and wrong for a clipboard, where the identifier is usually absent
and the 40 chars alone are indistinguishable from a hash. Blocking on entropy would eat
ordinary clips, and a clipboard manager that silently drops things is worse than one that
stores too much. Anyone who wants that tradeoff has `[filters] content_regex`.

The per-rule exclusions below are the judgement calls; each carries its reason.
"""

import io
import json
import pathlib
import re
import subprocess
import sys
import tarfile
import urllib.request

TARBALL = "https://github.com/gitleaks/gitleaks/archive/refs/heads/master.tar.gz"
RULES_DIR = "cmd/generate/config/rules/"
OUT = pathlib.Path(__file__).resolve().parent.parent / "src" / "secrets_generated.rs"

# Rules that are the right shape for a repo scan and the wrong shape for a clipboard.
EXCLUDE = {
    "sourcegraph-access-token": "one alternative is a bare [a-fA-F0-9]{40} — that is every git SHA",
    "jwt": "developers copy JWTs to decode them; far too routine to swallow silently",
    "curl-auth-user": "a multi-line match over a shell command, not a token shape",
    "nuget-config-password": "an XML file shape; nobody copies it as a clip",
    "freemius-secret-key": "a PHP source shape, same reason",
    "facebook-access-token": r"\d{15,16}(\||%)… is loose enough to hit ordinary URLs",
    "gitlab-pat-routable": "its prefix is already matched by gitlab-pat; a second rule would only mislabel the log line",
    "gitlab-runner-authentication-token-routable": "same, versus gitlab-runner-authentication-token",
}

# Rules kept, but with a weak alternative removed. A prefix that also occurs inside
# ordinary base64 is fine for a repo scan (a human triages the hit) and not fine for a
# clipboard (the clip just disappears).
OVERRIDE = {
    # Upstream is `(?:EAAA|sq0atp-)[\w-]{22,60}`. `EAAA` is four base64 characters, and a
    # run of zero bytes encodes to exactly that — every OpenSSH private key body contains
    # one, as does most encoded binary. Verified: the `EAAA` alternative claimed an ssh key
    # before the private-key rule could. Square's own `sq0atp-` prefix is kept.
    "square-access-token": r"sq0atp-[\w-]{22,60}",
}

# Documented prefixes with no unique-token rule upstream. Kept here rather than in the
# hand-written module so there is exactly one table, and one place to look.
EXTRA = {
    # Google issues these constantly and gitleaks only covers the AIza… API key.
    "google-oauth-access-token": r"ya29\.[\w.-]{20,}",
    "google-oauth-client-secret": r"GOCSPX-[\w-]{28}",
    "docker-hub-pat": r"dckr_pat_[A-Za-z0-9_-]{27}",
    # Google account app passwords: four lowercase quads. The bare form is a real English
    # sentence often enough ("this that then when") to be unusable, so it is anchored to
    # the assignment it is nearly always copied with.
    "google-app-password": r"(?i)(?:password|passwd|pwd)\s*[:=]\s*[\x22']?[a-z]{4}(?: [a-z]{4}){3}",
    "npmrc-auth-token": r"_authToken\s*=\s*\S{20,}",
}

# Presentation only — grouping keeps a 100-line table readable. Order is first-match.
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

# `Regex: regexp.MustCompile(`…`)` — a literal, taken as-is.
LITERAL = re.compile(r"Regex:\s*regexp\.MustCompile\(`([^`]*)`\)")
# `utils.GenerateUniqueTokenRegex(pattern, ci)` — wrapped in \b(…)(?:['"\s;]|\\[nr]|$)
# upstream. Only the inner pattern is taken: a clip is usually the bare token with no
# trailing delimiter, and Rust's regex crate needs no help finding it mid-string.
UNIQUE = re.compile(r'GenerateUniqueTokenRegex\(\s*(?:`([^`]*)`|"((?:[^"\\]|\\.)*)")', re.S)
RULE_ID = re.compile(r'RuleID:\s*"([^"]+)"')


def fetch_rules() -> dict[str, str]:
    print(f"fetching {TARBALL}", file=sys.stderr)
    with urllib.request.urlopen(TARBALL, timeout=120) as r:
        blob = r.read()
    rules: dict[str, str] = {}
    with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as tar:
        for member in tar.getmembers():
            if RULES_DIR not in member.name or not member.name.endswith(".go"):
                continue
            f = tar.extractfile(member)
            if f is None:
                continue
            src = f.read().decode()
            # Split on the struct literal so a RuleID is paired with its own Regex.
            for block in re.split(r"config\.Rule\{", src)[1:]:
                rid = RULE_ID.search(block)
                if not rid:
                    continue
                if m := LITERAL.search(block):
                    rules[rid.group(1)] = m.group(1)
                elif m := UNIQUE.search(block):
                    raw = m.group(1)
                    if raw is None:
                        raw = m.group(2).encode().decode("unicode_escape")
                    rules[rid.group(1)] = raw
    return rules


# Rust's regex crate compiles to a DFA with a hard size budget, and a bounded repetition
# with a large ceiling expands to that many states: `[\w-]{50,1000}` alone blows past
# 10 MB. Go's RE2 does not care, so upstream writes these freely. An open-ended `{50,}`
# matches exactly the same strings here — the ceiling only ever mattered as a performance
# hint — and costs nothing to compile.
BIG_REPEAT = re.compile(r"\{(\d+),(\d{3,})\}")


def relax_big_repeats(pattern: str) -> str:
    return BIG_REPEAT.sub(
        lambda m: f"{{{m.group(1)},}}" if int(m.group(2)) > 200 else m.group(0), pattern
    )


# --- literal prefilters -------------------------------------------------------------
#
# Compiling all ~110 patterns costs ~150 ms, which is fine once in a daemon and absurd in
# `clipborg insert` — that runs on every nvim yank. So each pattern also carries the
# literal string(s) it cannot match without, extracted here, and the regex is compiled
# lazily only when the clip contains one of them. Ordinary text contains none, so the
# common path compiles nothing at all.
#
# Correctness rests on the extraction being *conservative*: emit a prefilter only when the
# literal is genuinely required, and emit nothing when that cannot be established. An
# empty prefilter means "always compile", which is slow but never wrong. The Rust tests
# check the whole table against both corpora, so an over-eager prefilter shows up as a
# missed detection there.

METACHARS = set("[]{}()^$|?*+.")
ESCAPED_LITERAL = set(".-+*?[]{}()^$|/\\\"'")


def literal_run(p: str, i: int) -> tuple[str, int]:
    """Longest literal string starting at i, and where it stopped."""
    out = []
    while i < len(p):
        c = p[i]
        if c == "\\" and i + 1 < len(p) and p[i + 1] in ESCAPED_LITERAL:
            out.append(p[i + 1])
            i += 2
            continue
        if c == "\\" or c in METACHARS:
            break
        out.append(c)
        i += 1
    return "".join(out), i


def split_alternatives(body: str) -> list[str]:
    """Split on `|` at depth 0 — a `|` inside a group or class is not an alternative."""
    parts, depth, cls, cur = [], 0, False, []
    i = 0
    while i < len(body):
        c = body[i]
        if c == "\\":
            cur.append(body[i : i + 2])
            i += 2
            continue
        if cls:
            cls = c != "]"
        elif c == "[":
            cls = True
        elif c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
        elif c == "|" and depth == 0:
            parts.append("".join(cur))
            cur = []
            i += 1
            continue
        cur.append(c)
        i += 1
    parts.append("".join(cur))
    return parts


def prefilter_for(pattern: str) -> tuple[list[str], bool]:
    """Literals the pattern cannot match without (any-of), and whether to fold case.

    Conservative by construction: anything not clearly a required literal yields `[]`,
    which means "always compile" — slower, never wrong.
    """
    ci = False
    i = 0
    alternation = False
    # Skip leading constructs that consume no characters.
    while i < len(pattern):
        if pattern.startswith("(?i)", i):
            ci = True
            i += 4
        elif pattern.startswith("\\b", i):
            i += 2
        elif pattern.startswith("(?:", i):
            i += 3
            alternation = True
            break
        elif pattern[i] == "(":
            i += 1
        else:
            break

    if alternation:
        # Take the group body, so `(?:ghu|ghs)_…` yields both prefixes.
        depth, j = 1, i
        while j < len(pattern) and depth:
            if pattern[j] == "\\":
                j += 2
                continue
            if pattern[j] == "(":
                depth += 1
            elif pattern[j] == ")":
                depth -= 1
            j += 1
        if depth:
            return [], ci
        alts = split_alternatives(pattern[i : j - 1])
    else:
        alts = [pattern[i:]]

    lits = []
    for alt in alts:
        lit, _ = literal_run(alt, 0)
        # Two characters is the floor: shorter is a weak filter and more likely a
        # mis-parse than a genuinely required literal.
        if len(lit) < 2:
            return [], ci
        lits.append(lit.lower() if ci else lit)
    return sorted(set(lits)), ci


def rust_raw(s: str) -> str:
    return f'r#"{s}"#' if '"' in s else f'r"{s}"'


def main() -> int:
    rules = fetch_rules()
    if len(rules) < 80:
        print(f"only {len(rules)} rules parsed — upstream layout probably changed", file=sys.stderr)
        return 1
    print(f"{len(rules)} rules parsed", file=sys.stderr)

    for rid in EXCLUDE:
        if rid not in rules:
            print(f"note: exclusion '{rid}' no longer exists upstream — drop it", file=sys.stderr)

    merged = {k: relax_big_repeats(v) for k, v in rules.items() if k not in EXCLUDE}
    for rid, pattern in OVERRIDE.items():
        if rid not in merged:
            print(f"note: override '{rid}' no longer exists upstream — drop it", file=sys.stderr)
        merged[rid] = pattern
    merged.update(EXTRA)

    def emit(rid: str, pattern: str) -> str:
        lits, ci = prefilter_for(pattern)
        pre = "&[" + ", ".join(rust_raw(l) for l in lits) + "]"
        return (
            f'    SecretPattern {{ id: "{rid}", regex: {rust_raw(pattern)}, '
            f"prefilter: {pre}, fold_case: {str(ci).lower()} }},"
        )

    out: list[str] = [
        "// @generated by scripts/gen-secret-patterns.py — DO NOT EDIT BY HAND.",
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
        out += [emit(i, merged[i]) for i in ids]
    if rest := sorted(set(merged) - used):
        out.append("    // --- Other " + "-" * 67)
        out += [emit(i, merged[i]) for i in rest]
    out += ["];", ""]

    OUT.write_text("\n".join(out))
    print(f"wrote {OUT} — {len(merged)} patterns", file=sys.stderr)
    # rustfmt directly, NOT `cargo fmt -- <file>`: that formats every target in the crate
    # regardless of the paths given, and this tree is not rustfmt-clean (docs/publish-audit.md
    # 7b). One run of it reflowed 8 unrelated files into a security commit.
    subprocess.run(["rustfmt", "--edition", "2024", str(OUT)], check=False)
    print("now run: cargo test secrets", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
