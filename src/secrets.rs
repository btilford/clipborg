//! Built-in credential shapes that are never worth storing.
//!
//! `[filters] content_regex` has always existed, but it is empty by default and nobody
//! populates a blocklist before the thing it blocks has already happened. Copying a token
//! out of a forge's UI is a completely ordinary action, and until now clipborg wrote it
//! into a SQLite file and kept it until retention rolled it out — long after the token was
//! pasted and forgotten.
//!
//! These are *shapes*, not a heuristic: every pattern here is a documented, prefixed token
//! format that cannot plausibly be anything else. That is the bar for inclusion. A rule
//! like "looks high-entropy" belongs in the user's own `content_regex`, where a false
//! positive is their call rather than ours.
//!
//! Patterns are taken from gitleaks' own rule set (`cmd/generate/config/rules/`), which is
//! the same source the repo's `.gitleaks.toml` uses via `[extend] useDefault = true`. Two
//! different surfaces — that config gates what enters *this git repo*, this module gates
//! what enters *the user's clipboard database* — and there is no way to share one list
//! between a Go tool's compiled rules and a Rust binary, so they are kept in sync by hand.
//! When updating, re-read the gitleaks rules rather than inventing a pattern.

/// One credential shape. `id` matches gitleaks' rule id so a match is greppable against
/// upstream, and is the only thing ever logged — never the content that matched.
pub struct SecretPattern {
    pub id: &'static str,
    pub regex: &'static str,
}

/// GitHub and GitLab token formats.
///
/// The `-routable` variants gitleaks lists separately (`glpat-…\.\w{2}\w{7}`,
/// `glrt-t\d_…`) are deliberately absent: their prefixes are already matched by the plain
/// `glpat-`/`glrt-` rules below, so adding them would only produce a second match on the
/// same string and a misleading rule id in the log.
pub const PATTERNS: &[SecretPattern] = &[
    // --- GitHub -------------------------------------------------------------------
    SecretPattern {
        id: "github-pat",
        regex: r"ghp_[0-9a-zA-Z]{36}",
    },
    SecretPattern {
        id: "github-fine-grained-pat",
        regex: r"github_pat_\w{82}",
    },
    SecretPattern {
        id: "github-oauth",
        regex: r"gho_[0-9a-zA-Z]{36}",
    },
    SecretPattern {
        // ghu = user-to-server, ghs = server-to-server.
        id: "github-app-token",
        regex: r"(?:ghu|ghs)_[0-9a-zA-Z]{36}",
    },
    SecretPattern {
        id: "github-refresh-token",
        regex: r"ghr_[0-9a-zA-Z]{36}",
    },
    // --- GitLab -------------------------------------------------------------------
    SecretPattern {
        id: "gitlab-pat",
        regex: r"glpat-[\w-]{20}",
    },
    SecretPattern {
        id: "gitlab-oauth-app-secret",
        regex: r"gloas-[0-9a-zA-Z_\-]{64}",
    },
    SecretPattern {
        id: "gitlab-deploy-token",
        regex: r"gldt-[0-9a-zA-Z_\-]{20}",
    },
    SecretPattern {
        id: "gitlab-feed-token",
        regex: r"glft-[0-9a-zA-Z_\-]{20}",
    },
    SecretPattern {
        id: "gitlab-feature-flag-client-token",
        regex: r"glffct-[0-9a-zA-Z_\-]{20}",
    },
    SecretPattern {
        id: "gitlab-incoming-mail-token",
        regex: r"glimt-[0-9a-zA-Z_\-]{25}",
    },
    SecretPattern {
        id: "gitlab-kubernetes-agent-token",
        regex: r"glagent-[0-9a-zA-Z_\-]{50}",
    },
    SecretPattern {
        id: "gitlab-scim-token",
        regex: r"glsoat-[0-9a-zA-Z_\-]{20}",
    },
    SecretPattern {
        id: "gitlab-runner-authentication-token",
        regex: r"glrt-[0-9a-zA-Z_\-]{20}",
    },
    SecretPattern {
        id: "gitlab-runner-registration-token",
        regex: r"GR1348941[\w-]{20}",
    },
    SecretPattern {
        id: "gitlab-pipeline-trigger-token",
        regex: r"glptt-[0-9a-f]{40}",
    },
    SecretPattern {
        id: "gitlab-cicd-job-token",
        regex: r"glcbt-[0-9a-zA-Z]{1,5}_[0-9a-zA-Z_-]{20}",
    },
    SecretPattern {
        id: "gitlab-session-cookie",
        regex: r"_gitlab_session=[0-9a-z]{32}",
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use regex::Regex;

    fn matches(sample: &str) -> Option<&'static str> {
        PATTERNS
            .iter()
            .find(|p| Regex::new(p.regex).unwrap().is_match(sample))
            .map(|p| p.id)
    }

    #[test]
    fn every_pattern_compiles() {
        // A pattern that does not compile would be silently dropped from the filter, which
        // is the worst failure mode available: the protection reports as present and is not.
        for p in PATTERNS {
            Regex::new(p.regex).unwrap_or_else(|e| panic!("{}: {e}", p.id));
        }
    }

    #[test]
    fn ids_are_unique() {
        let mut ids: Vec<_> = PATTERNS.iter().map(|p| p.id).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(before, ids.len(), "duplicate rule id");
    }

    #[test]
    fn github_shapes_match() {
        assert_eq!(
            matches(&format!("ghp_{}", "a1B2c3D4e5".repeat(3) + "abcdef")),
            Some("github-pat")
        );
        assert_eq!(
            matches(&format!("github_pat_{}", "a".repeat(82))),
            Some("github-fine-grained-pat")
        );
        assert_eq!(matches(&format!("gho_{}", "b".repeat(36))), Some("github-oauth"));
        assert_eq!(
            matches(&format!("ghs_{}", "c".repeat(36))),
            Some("github-app-token")
        );
        assert_eq!(
            matches(&format!("ghu_{}", "c".repeat(36))),
            Some("github-app-token")
        );
        assert_eq!(
            matches(&format!("ghr_{}", "d".repeat(36))),
            Some("github-refresh-token")
        );
    }

    #[test]
    fn gitlab_shapes_match() {
        assert_eq!(matches(&format!("glpat-{}", "x".repeat(20))), Some("gitlab-pat"));
        assert_eq!(
            matches(&format!("glrt-{}", "x".repeat(20))),
            Some("gitlab-runner-authentication-token")
        );
        assert_eq!(
            matches(&format!("gldt-{}", "x".repeat(20))),
            Some("gitlab-deploy-token")
        );
        assert_eq!(
            matches(&format!("gloas-{}", "x".repeat(64))),
            Some("gitlab-oauth-app-secret")
        );
        assert_eq!(
            matches(&format!("glptt-{}", "a1b2c3d4e5".repeat(4))),
            Some("gitlab-pipeline-trigger-token")
        );
        assert_eq!(
            matches(&format!("GR1348941{}", "x".repeat(20))),
            Some("gitlab-runner-registration-token")
        );
        assert_eq!(
            matches(&format!("_gitlab_session={}", "a1b2c3d4".repeat(4))),
            Some("gitlab-session-cookie")
        );
    }

    #[test]
    fn a_routable_token_matches_its_plain_rule() {
        // Why the -routable variants are not listed separately.
        let routable = format!("glpat-{}.01abcdefg", "x".repeat(27));
        assert_eq!(matches(&routable), Some("gitlab-pat"));
    }

    #[test]
    fn a_token_embedded_in_a_command_still_matches() {
        // The realistic copy is not a bare token — it is the line someone pasted it into.
        let line = format!("git remote set-url origin https://oauth2:glpat-{}@gitlab.example.com/x/y.git", "x".repeat(20));
        assert_eq!(matches(&line), Some("gitlab-pat"));
    }

    #[test]
    fn ordinary_text_is_not_a_secret() {
        // The variable NAME is not the value. This is the exact string that prompted the
        // feature: an entry whose preview read GITHUB_PUSH_PAT and held nothing else.
        for sample in [
            "GITHUB_PUSH_PAT",
            "export GITLAB_TOKEN=$(pass show gitlab)",
            "ghp_short",
            "glpat-tooshort",
            "https://github.com/btilford/clipborg",
            "the ghost of a token past",
        ] {
            assert_eq!(matches(sample), None, "false positive on {sample:?}");
        }
    }
}
