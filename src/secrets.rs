//! Built-in credential shapes that are never worth storing.
//!
//! `[filters] content_regex` has always existed, but it ships empty and nobody populates a
//! blocklist before the thing it blocks has already happened. Copying a token out of a
//! provider's UI is a completely ordinary action, and until this existed clipborg wrote it
//! into a SQLite file and kept it until retention rolled it out — long after the token was
//! pasted and forgotten.
//!
//! The table itself is generated: [`secrets_generated`](super::secrets_generated) is built
//! from gitleaks' rule set by `scripts/gen-secret-patterns.py`, which is also where the
//! curation lives — which rules are taken, which are left, and why. gitleaks is the same
//! source this repo's own `.gitleaks.toml` uses via `[extend] useDefault = true`; the two
//! gate different surfaces (that one, what enters *this repo*; this one, what enters *the
//! user's clipboard database*) and a Go tool's compiled rules cannot be shared with a Rust
//! binary, hence a generator rather than a dependency.
//!
//! **The bar for inclusion is that a pattern stands on its own**: a documented prefix and a
//! fixed shape, recognisable with no surrounding context. `ghp_` + 36 alphanumerics cannot
//! plausibly be anything but a GitHub token, so dropping it silently is safe. gitleaks'
//! keyword-plus-entropy rules (`aws_secret… = <40 chars>`) are deliberately excluded: they
//! are right for scanning a source file and wrong for a clipboard, where the keyword is
//! usually absent and 40 high-entropy characters are indistinguishable from a hash. That
//! tradeoff belongs in the user's own `content_regex`, where a false positive is their call.

mod generated {
    include!("secrets_generated.rs");
}

/// One credential shape. `id` is gitleaks' rule id, so a hit is greppable against upstream,
/// and it is the only thing ever logged — never the content that matched.
#[derive(Debug)]
pub struct SecretPattern {
    pub id: &'static str,
    pub regex: &'static str,
    /// Literal string(s) the pattern cannot match without; any one of them suffices.
    /// Empty means "no literal could be established" — compile and run it unconditionally.
    ///
    /// This exists for `clipborg insert`, which runs on every nvim yank: compiling the
    /// whole table costs ~150 ms, and a 150 ms tax on `y` is not a thing anyone would
    /// accept. Ordinary text contains none of these literals, so the common path compiles
    /// nothing at all. Generated alongside the pattern — see the generator for how it
    /// stays conservative.
    pub prefilter: &'static [&'static str],
    /// The pattern is case-insensitive, so `prefilter` is lowercase and the haystack must
    /// be folded before the check.
    pub fold_case: bool,
}

impl SecretPattern {
    /// Cheap "could this possibly match" test. No regex involved.
    ///
    /// `lowered` is the caller's cached lowercase copy of `hay`, made once for the whole
    /// table rather than once per pattern.
    pub fn could_match(&self, hay: &str, lowered: &str) -> bool {
        if self.prefilter.is_empty() {
            return true;
        }
        let hay = if self.fold_case { lowered } else { hay };
        self.prefilter.iter().any(|lit| hay.contains(lit))
    }
}

/// Every shape clipborg refuses to store, in first-match order.
pub const PATTERNS: &[SecretPattern] = generated::GENERATED;

#[cfg(test)]
mod tests {
    use super::*;
    use regex::Regex;

    /// Compile the whole table once for the test module. Doing it per call turned a
    /// half-second suite into a twenty-second one.
    fn compiled() -> &'static [(&'static str, Regex)] {
        static ALL: std::sync::OnceLock<Vec<(&'static str, Regex)>> = std::sync::OnceLock::new();
        ALL.get_or_init(|| {
            PATTERNS
                .iter()
                .map(|p| (p.id, Regex::new(p.regex).unwrap()))
                .collect()
        })
    }

    /// What the runtime does: prefilter, then regex.
    fn matches(sample: &str) -> Option<&'static str> {
        let lowered = sample.to_lowercase();
        PATTERNS
            .iter()
            .zip(compiled())
            .find(|(p, (_, re))| p.could_match(sample, &lowered) && re.is_match(sample))
            .map(|(p, _)| p.id)
    }

    /// What the runtime would do with no prefilter at all.
    fn matches_unfiltered(sample: &str) -> Option<&'static str> {
        compiled()
            .iter()
            .find(|(_, re)| re.is_match(sample))
            .map(|(id, _)| *id)
    }

    #[test]
    fn every_pattern_compiles() {
        // Rust's regex crate has no lookaround, so a pattern that is valid in Go can be
        // rejected here. A rejected pattern must fail the build rather than be dropped at
        // runtime: the worst failure mode available is protection that reports as present
        // and is not.
        for p in PATTERNS {
            Regex::new(p.regex).unwrap_or_else(|e| panic!("{}: {e}", p.id));
        }
    }

    #[test]
    fn the_table_is_not_suspiciously_small() {
        // Guards the generator: an upstream layout change that silently parses zero rules
        // would otherwise ship as "no secrets are credentials".
        assert!(PATTERNS.len() > 90, "only {} patterns", PATTERNS.len());
    }

    #[test]
    fn ids_are_unique() {
        let mut ids: Vec<_> = PATTERNS.iter().map(|p| p.id).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(before, ids.len(), "duplicate rule id");
    }

    /// Named explicitly so a regeneration that drops one fails loudly. Every literal is a
    /// fake built to the documented shape.
    fn provider_samples() -> &'static [(&'static str, &'static str)] {
        &[
            // GitHub
            ("ghp_000000000000000000000000000000000000", "github-pat"),
            ("gho_000000000000000000000000000000000000", "github-oauth"),
            (
                "ghs_000000000000000000000000000000000000",
                "github-app-token",
            ),
            (
                "ghr_000000000000000000000000000000000000",
                "github-refresh-token",
            ),
            // GitLab
            ("glpat-00000000000000000000", "gitlab-pat"),
            (
                "glrt-00000000000000000000",
                "gitlab-runner-authentication-token",
            ),
            (
                "gloas-0000000000000000000000000000000000000000000000000000000000000000",
                "gitlab-oauth-app-secret",
            ),
            // AWS — the access key id; the *secret* is entropy-only and excluded by design.
            ("AKIAZZZZZZZZZZZZZZZZ", "aws-access-token"),
            ("ASIAZZZZZZZZZZZZZZZZ", "aws-access-token"),
            // Google / GCP
            ("AIza00000000000000000000000000000000000", "gcp-api-key"),
            (
                "ya29.a0AfB_byC0000000000000000000",
                "google-oauth-access-token",
            ),
            (
                "GOCSPX-0000000000000000000000000000",
                "google-oauth-client-secret",
            ),
            (
                r#"{"type": "service_account", "project_id": "x"}"#,
                "gcp-service-account",
            ),
            // Cloudflare
            (
                "v1.0-000000000000000000000000-0000000000000000000000000000000000000000000000000000\
                 0000000000000000000000000000000000000000000000000000000000000000000000",
                "cloudflare-origin-ca-key",
            ),
            // Docker, npm, PyPI
            ("dckr_pat_000000000000000000000000000", "docker-hub-pat"),
            (
                "npm_000000000000000000000000000000000000",
                "npm-access-token",
            ),
            // Slack, Stripe, Twilio, SendGrid
            ("xoxb-1111111111-1111111111aaaaaaaaaa", "slack-bot-token"),
            ("sk_live_0000000000000000", "stripe-access-token"),
            ("SK00000000000000000000000000000000", "twilio-api-key"),
            // AI providers — the ones this project itself talks to.
            (
                "sk-ant-api03-000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000AA",
                "anthropic-api-key",
            ),
            (
                "hf_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "huggingface-access-token",
            ),
            // DigitalOcean, Heroku, Vault
            (
                "dop_v1_0000000000000000000000000000000000000000000000000000000000000000",
                "digitalocean-pat",
            ),
            // Private keys, in any of their forms.
            (
                "-----BEGIN OPENSSH PRIVATE KEY-----\n\
                 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\
                 -----END OPENSSH PRIVATE KEY-----",
                "private-key",
            ),
        ]
    }

    #[test]
    fn the_providers_that_were_asked_for_are_covered() {
        for (sample, expect) in provider_samples() {
            assert_eq!(
                matches(sample),
                Some(*expect),
                "expected {expect} for {:.24}…",
                sample
            );
        }
    }

    #[test]
    fn the_prefilter_never_hides_a_match() {
        // The prefilter is an optimisation, and an optimisation that changes the answer is
        // a security bug: a literal wrongly believed to be required means that pattern
        // silently stops working. Every sample this module knows about must reach the same
        // verdict with the prefilter as without it.
        for sample in provider_samples()
            .iter()
            .map(|(s, _)| *s)
            .chain(ordinary_text().iter().copied())
        {
            assert_eq!(
                matches(sample),
                matches_unfiltered(sample),
                "prefilter changed the verdict for {:.32}…",
                sample
            );
        }
    }

    #[test]
    fn every_prefilter_literal_is_lowercase_when_folding() {
        // `could_match` compares against a lowercased haystack, so an uppercase literal in
        // a fold_case pattern could never match anything.
        for p in PATTERNS.iter().filter(|p| p.fold_case) {
            for lit in p.prefilter {
                assert_eq!(*lit, lit.to_lowercase(), "{}: {lit:?}", p.id);
            }
        }
    }

    #[test]
    fn a_token_embedded_in_a_line_still_matches() {
        // The realistic copy is not a bare token — it is the line someone pasted it into.
        let line = "git remote set-url origin https://oauth2:glpat-00000000000000000000@gitlab.example.com/x/y.git";
        assert_eq!(matches(line), Some("gitlab-pat"));
    }

    /// The corpus that decides whether this feature is usable. A clipboard manager that
    /// silently swallows ordinary clips is worse than one that stores too much, so every
    /// false positive found in real use belongs here before it is fixed.
    fn ordinary_text() -> &'static [&'static str] {
        &[
            // The string that prompted the whole feature: the NAME is not the value.
            "GITHUB_PUSH_PAT",
            "export GITLAB_TOKEN=$(pass show gitlab)",
            "AWS_SECRET_ACCESS_KEY",
            "api_key = \"${ANTHROPIC_API_KEY}\"",
            // Hashes and ids, which the entropy-based rules would have eaten.
            "6b61b5e4d3c2a1908f7e6d5c4b3a29180f7e6d5c",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "3d3c42e5aac5ba805825da76410c181273ba90b1",
            "550e8400-e29b-41d4-a716-446655440000",
            // Ordinary prose and code.
            "the ghost of a token past",
            "https://github.com/btilford/clipborg",
            "SELECT * FROM entries WHERE app_class = 'brave-browser'",
            "cargo install --path . --locked",
            "this that then when",
            "Password: correct horse battery staple",
            // Truncated or malformed near-misses.
            "ghp_short",
            "glpat-tooshort",
            "AKIA",
            "-----BEGIN PUBLIC KEY-----",
            // Encoded binary. A run of zero bytes base64s to `AAAA`, so a naive prefix
            // rule (square's `EAAA`, before it was overridden) eats these.
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
            "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7",
        ]
    }

    #[test]
    fn ordinary_clipboard_text_is_never_a_secret() {
        for sample in ordinary_text() {
            assert_eq!(matches(sample), None, "false positive on {sample:?}");
        }
    }
}
