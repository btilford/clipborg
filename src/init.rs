//! `clipborg init` — probe the machine and *write* a starter config.
//!
//! This is where clipborg's knowledge of the LLM ecosystem lives, and the distinction from a
//! runtime table is the whole point. The tables below are **generator input**: they are read
//! once, by this command, to produce TOML the user can see, edit, and delete. Nothing here is
//! consulted at run time. Delete a `[[llm.harnesses]]` block from your config and that harness
//! is gone — there is no builtin of the same id waiting behind it to take over.
//!
//! That is what "100% config driven" has to mean to be worth anything. A baked-in list that
//! config merely *overrides* fails the test: you can never remove an entry, only shadow it,
//! and the list rots in the binary where a release can't fix it.
//!
//! Probes are deliberately cheap and local: is this binary on `$PATH`, is this variable set,
//! is something listening on Ollama's port. No network calls to vendors, no telemetry.
use anyhow::{Context, Result, bail};
use std::fmt::Write as _;
use std::path::PathBuf;

/// A CLI that can act as a harness, and how to invoke it. `bin` is what we look for on
/// `$PATH`; everything else is what gets written out if we find it.
struct HarnessProbe {
    id: &'static str,
    label: &'static str,
    bin: &'static str,
    argv: &'static [&'static str],
    /// argv for an interactive tmux run, when the headless invocation is wrong for a live
    /// session. `None` = reuse `argv`.
    argv_tmux: Option<&'static [&'static str]>,
}

/// The CLIs we know how to spell. Being absent from this list costs a user three lines of
/// TOML, which is the correct price — it is not a gate on what clipborg can run.
const HARNESSES: &[HarnessProbe] = &[
    HarnessProbe {
        id: "claude",
        label: "Claude CLI",
        bin: "claude",
        argv: &["claude", "-p"],
        // `claude -p` prints once and exits, which would kill the tmux session the moment it
        // opened; bare `claude` seeded with the prompt stays interactive.
        argv_tmux: Some(&["claude"]),
    },
    HarnessProbe {
        id: "opencode",
        label: "opencode",
        bin: "opencode",
        argv: &["opencode", "run", "{prompt}"],
        argv_tmux: None,
    },
    HarnessProbe {
        id: "codex",
        label: "Codex CLI",
        bin: "codex",
        argv: &["codex", "exec", "{prompt}"],
        argv_tmux: Some(&["codex"]),
    },
    HarnessProbe {
        id: "gemini",
        label: "Gemini CLI",
        bin: "gemini",
        argv: &["gemini", "-p", "{prompt}"],
        argv_tmux: Some(&["gemini"]),
    },
    HarnessProbe {
        id: "aider",
        label: "aider",
        bin: "aider",
        argv: &["aider", "--no-auto-commits", "--message", "{prompt}"],
        argv_tmux: Some(&["aider"]),
    },
];

/// An HTTPS endpoint, keyed by the environment variable that would hold its credential.
struct ProviderProbe {
    id: &'static str,
    kind: &'static str,
    env: &'static str,
    base_url: Option<&'static str>,
}

/// Providers are detected by the presence of an API key in the environment, and written with
/// the variable *named*, never its value — `api_key = "${ANTHROPIC_API_KEY}"`. Config load
/// expands it (an unset *secret* becomes empty, with a warning), so the generated file is safe
/// to commit to a dotfiles repo, and a missing key fails naming the provider when that
/// provider is used instead of becoming a 401 three layers down.
///
/// Every one is written with `discover = true`: the provider is asked what it can run, so no
/// model list is baked in here either.
const PROVIDERS: &[ProviderProbe] = &[
    ProviderProbe {
        id: "anthropic",
        kind: "anthropic",
        env: "ANTHROPIC_API_KEY",
        base_url: None,
    },
    ProviderProbe {
        id: "openai",
        kind: "openai",
        env: "OPENAI_API_KEY",
        base_url: None,
    },
    ProviderProbe {
        id: "openrouter",
        kind: "openai",
        env: "OPENROUTER_API_KEY",
        base_url: Some("https://openrouter.ai/api/v1"),
    },
    ProviderProbe {
        id: "groq",
        kind: "openai",
        env: "GROQ_API_KEY",
        base_url: Some("https://api.groq.com/openai/v1"),
    },
    ProviderProbe {
        id: "deepseek",
        kind: "openai",
        env: "DEEPSEEK_API_KEY",
        base_url: Some("https://api.deepseek.com"),
    },
];

/// Ollama serves the OpenAI wire format, so it needs no special kind — just a `base_url` and
/// a dummy key (it wants none, but `api_key` is required and must be non-empty).
const OLLAMA_URL: &str = "http://localhost:11434/v1";

fn on_path(bin: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join(bin);
        // Executable-ness matters: a directory or a stray data file named `claude` is not a
        // harness, and writing it into config would produce a spawn failure at first use.
        std::fs::metadata(&candidate).is_ok_and(|m| {
            use std::os::unix::fs::PermissionsExt;
            m.is_file() && m.permissions().mode() & 0o111 != 0
        })
    })
}

/// Is something listening on Ollama's default port? A TCP connect, not an HTTP request — we
/// only need to know whether writing the provider is worth the user's time.
fn ollama_running() -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;
    "localhost:11434"
        .to_socket_addrs()
        .ok()
        .into_iter()
        .flatten()
        .any(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok())
}

/// What the probe found. Returned rather than printed so the caller decides how loud to be.
pub struct Detected {
    pub harnesses: Vec<String>,
    pub providers: Vec<String>,
    /// Where it was actually written — `None` for `--print`. Carried back rather than
    /// re-derived by the caller, which is how the success message came to name the default
    /// path even when `--path` had sent the file somewhere else entirely.
    pub written_to: Option<PathBuf>,
}

fn toml_argv(argv: &[&str]) -> String {
    let items: Vec<String> = argv.iter().map(|a| format!("{a:?}")).collect();
    format!("[{}]", items.join(", "))
}

/// Render the `[llm]` section for whatever this machine has. Returns the TOML and what went
/// into it.
fn render_llm(
    lookup: &dyn Fn(&str) -> bool,
    has_bin: &dyn Fn(&str) -> bool,
    ollama: bool,
) -> (String, Detected) {
    let mut out = String::new();
    let mut found = Detected {
        harnesses: Vec::new(),
        providers: Vec::new(),
        written_to: None,
    };

    let harnesses: Vec<&HarnessProbe> = HARNESSES.iter().filter(|h| has_bin(h.bin)).collect();
    let providers: Vec<&ProviderProbe> = PROVIDERS.iter().filter(|p| lookup(p.env)).collect();

    out.push_str("# ── LLM ───────────────────────────────────────────────────────────────────────────────\n");
    out.push_str(
        "# Written by `clipborg init` from what this machine had: harnesses found on $PATH,\n",
    );
    out.push_str("# providers whose API key was set in the environment.\n");
    out.push_str("#\n");
    out.push_str(
        "# There are no built-in harnesses or providers. This list is the whole list — delete a\n",
    );
    out.push_str(
        "# block and that backend is gone. Add one and it exists; nothing here is privileged.\n",
    );
    out.push_str("[llm]\n");
    if let Some(first) = harnesses.first() {
        let _ = writeln!(
            out,
            "default_harness = {:?}   # unset = the first one below",
            first.id
        );
    }
    out.push_str("timeout_secs = 120\n");
    out.push_str("mode = \"capture\"\n");

    for h in &harnesses {
        found.harnesses.push(h.id.to_string());
        let _ = write!(
            out,
            "\n[[llm.harnesses]]\nid = {:?}\nlabel = {:?}\nargv = {}\n",
            h.id,
            h.label,
            toml_argv(h.argv)
        );
        if let Some(tmux) = h.argv_tmux {
            let _ = writeln!(out, "argv_tmux = {}", toml_argv(tmux));
        }
    }

    // The key is *named*, never inlined: this file is meant to be committable.
    for p in &providers {
        found.providers.push(p.id.to_string());
        let _ = write!(
            out,
            "\n[[llm.providers]]\nid = {:?}\nkind = {:?}\napi_key = \"${{{}}}\"\n",
            p.id, p.kind, p.env
        );
        if let Some(url) = p.base_url {
            let _ = writeln!(out, "base_url = {url:?}");
        }
        out.push_str("discover = true              # ask the provider what it can run\n");
    }

    if ollama {
        found.providers.push("ollama".to_string());
        let _ = write!(
            out,
            "\n# Ollama speaks the OpenAI wire format, so it needs no special kind. It wants no key,\n\
             # but `api_key` must be non-empty — hence the dummy.\n\
             [[llm.providers]]\nid = \"ollama\"\nkind = \"openai\"\nbase_url = {OLLAMA_URL:?}\n\
             api_key = \"ollama\"\ndiscover = true\n"
        );
    }

    if harnesses.is_empty() && providers.is_empty() && !ollama {
        out.push_str(
            "\n# Nothing detected: no harness CLI on $PATH, no API key in the environment.\n\
             # Add a [[llm.harnesses]] or [[llm.providers]] block by hand, or set a key and\n\
             # re-run `clipborg init --force`. See examples/config.toml for every field.\n",
        );
    }

    (out, found)
}

/// The full starter config.
fn render(
    lookup: &dyn Fn(&str) -> bool,
    has_bin: &dyn Fn(&str) -> bool,
    ollama: bool,
) -> (String, Detected) {
    let (llm, found) = render_llm(lookup, has_bin, ollama);
    let mut out = String::new();
    out.push_str(
        "# clipborg config, generated by `clipborg init`.\n\
         #\n\
         # This is the *base* layer, meant to be committed to a dotfiles repo: it names API keys\n\
         # as ${ENV} placeholders rather than holding them. Machine-local overrides go beside it\n\
         # in config.local.toml, which should never be committed.\n\
         #\n\
         # Every key clipborg reads is documented in examples/config.toml.\n\n",
    );
    out.push_str(&llm);
    (out, found)
}

/// Write a starter config to `path`, refusing to clobber an existing one unless `force`.
pub fn run(path: Option<PathBuf>, force: bool, print: bool) -> Result<Detected> {
    let (text, mut found) = render(
        &|env| std::env::var_os(env).is_some_and(|v| !v.is_empty()),
        &on_path,
        ollama_running(),
    );

    if print {
        print!("{text}");
        return Ok(found);
    }

    let path = match path {
        Some(p) => p,
        // The file the loader reads, or init writes one nothing ever looks at.
        None => crate::config::base_path()?,
    };
    if path.exists() && !force {
        bail!(
            "{} already exists; pass --force to overwrite it, or --print to see what would be \
             written",
            path.display()
        );
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(&path, &text).with_context(|| format!("writing {}", path.display()))?;
    found.written_to = Some(path);
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn nothing(_: &str) -> bool {
        false
    }

    /// The generated file has to be a config clipborg would actually accept — a starter that
    /// fails to load is worse than no starter at all.
    #[test]
    fn a_generated_config_parses_and_validates() {
        let (text, found) = render(&|_| true, &|_| true, true);
        let mut cfg: Config = toml::from_str(&text).expect("generated config must parse");
        cfg.llm.features = cfg.features.llm.clone();
        // `${ANTHROPIC_API_KEY}` is a placeholder, not a key — expansion happens at load, so
        // fill it here the way the loader would before asking for validation.
        for p in &mut cfg.llm.providers {
            p.api_key = "sk-test".into();
        }
        cfg.llm.validate().expect("generated config must validate");

        assert!(found.written_to.is_none()); // render alone writes nothing
        assert!(found.harnesses.contains(&"claude".to_string()));
        assert!(found.providers.contains(&"anthropic".to_string()));
        assert!(found.providers.contains(&"ollama".to_string()));
    }

    /// A key is *named*, never inlined. This is the property that makes the generated file
    /// safe to commit, so it gets a test of its own rather than an eyeball.
    #[test]
    fn an_api_key_is_written_as_a_placeholder() {
        let (text, _) = render(&|env| env == "ANTHROPIC_API_KEY", &nothing, false);
        assert!(
            text.contains(r#"api_key = "${ANTHROPIC_API_KEY}""#),
            "{text}"
        );
        // The value of the variable must never reach the file, whatever it happens to be.
        assert!(!text.contains("sk-"), "{text}");
    }

    /// A machine with none of it still gets a loadable file, and is told what to do next.
    #[test]
    fn an_empty_machine_still_generates_a_valid_config() {
        let (text, found) = render(&nothing, &nothing, false);
        let cfg: Config = toml::from_str(&text).expect("must parse");
        assert!(cfg.llm.harnesses.is_empty());
        assert!(cfg.llm.providers.is_empty());
        assert!(found.harnesses.is_empty() && found.providers.is_empty());
        assert!(text.contains("Nothing detected"), "{text}");
    }

    /// Only what was found is written: an absent CLI must not appear, or the first run of a
    /// prompt is a spawn failure.
    #[test]
    fn only_detected_harnesses_are_written() {
        let (text, found) = render(&nothing, &|bin| bin == "opencode", false);
        assert_eq!(found.harnesses, ["opencode"]);
        assert!(text.contains(r#"id = "opencode""#));
        assert!(!text.contains(r#"id = "claude""#), "{text}");
        // With one harness found, it becomes the default.
        assert!(text.contains(r#"default_harness = "opencode""#), "{text}");
    }
}
