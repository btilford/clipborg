use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::io::{Read, Write as _};

use crate::config::Config;
use crate::copyback;
use crate::db::{self, DeleteFilter, ListFilter};

#[derive(Parser)]
#[command(
    name = "clipborg",
    version,
    about = "Clipboard history with source attribution"
)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the capture daemon (foreground)
    Daemon,
    /// List entries, newest first
    List {
        #[arg(long)]
        json: bool,
        /// Full-text search (FTS5, prefix matching)
        #[arg(short, long)]
        query: Option<String>,
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        /// Filter by pin mode: none | session | until | forever
        #[arg(long)]
        pin_mode: Option<String>,
        /// Only entries whose `until` pin expires at or before this duration from now (e.g. 24h)
        #[arg(long)]
        expiring_before: Option<String>,
        #[arg(long, default_value = "100")]
        limit: u64,
        /// Order for grouped display: app | title | host (host groups url entries by site)
        #[arg(long)]
        group_by: Option<String>,
        /// Sort key: recent (default) | created | modified | use_count
        #[arg(long)]
        sort: Option<String>,
        /// Only entries with this tag (comma-list: any of them)
        #[arg(long)]
        tag: Option<String>,
        /// Only entries of this subcategory: video, video/youtube (comma-list: any of them)
        #[arg(long)]
        sub: Option<String>,
    },
    /// Print one entry
    Get {
        id: i64,
        /// Print raw content only (image entries: the file path)
        #[arg(long)]
        raw: bool,
    },
    /// Copy an entry back to the clipboard
    Copy { id: i64 },
    /// Edit a text entry's content
    Edit {
        id: i64,
        /// Read new content from stdin instead of $EDITOR
        #[arg(long)]
        content_from_stdin: bool,
    },
    /// Pin an entry. No flags: forever (favorite, never expires).
    Pin {
        id: i64,
        /// Protect only until the daemon restarts
        #[arg(long)]
        session: bool,
        /// Protect until this duration from now, e.g. 24h, 30m (then rejoins normal eligibility)
        #[arg(long)]
        until: Option<String>,
    },
    /// Unpin an entry (back to pin mode 'none')
    Unpin { id: i64 },
    /// Delete entries by filter
    Delete {
        #[arg(long = "id")]
        ids: Vec<i64>,
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        /// e.g. 30d, 12h, 45m, 90s
        #[arg(long)]
        older_than: Option<String>,
        /// Filter by pin mode: none | session | until | forever
        #[arg(long)]
        pin_mode: Option<String>,
        /// Only entries whose `until` pin expires at or before this duration from now
        #[arg(long)]
        expiring_before: Option<String>,
        /// Regex applied to content / preview / window title
        #[arg(long)]
        pattern: Option<String>,
        #[arg(short, long)]
        query: Option<String>,
        /// Allow deleting with no filter at all
        #[arg(long)]
        all: bool,
        /// Also delete protected (pinned/session/until-not-expired) entries
        #[arg(long)]
        include_pinned: bool,
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// List actions applicable to an entry (open in browser, edit, tmux, ...)
    Actions {
        id: i64,
        #[arg(long)]
        json: bool,
    },
    /// Run an action from `clipborg actions <id>` against an entry
    Act { id: i64, action: String },
    /// Insert an entry from stdin (used by editor hooks)
    Insert {
        #[arg(long, default_value = "cli")]
        source: String,
        #[arg(long)]
        file_path: Option<String>,
        #[arg(long)]
        filetype: Option<String>,
        #[arg(long)]
        line_range: Option<String>,
        #[arg(long)]
        register: Option<String>,
    },
    /// Run an LLM prompt against an entry
    #[command(long_about = "\
Run one of the `[[llm.prompts]]` from config.toml against entry <ID>, with the
entry's content substituted into the prompt file ({content}, or appended after
a `---` separator).

MODES (--mode, or `mode` pinned on the prompt, else `[llm] mode`)

  capture     Run the harness, capture stdout, then route it per the flags:
              copy_result (default true) copies it to the clipboard;
              insert_result (default FALSE) stores it as a new entry with
              source = \"llm\". With --stdout the output is printed instead and
              neither flag applies. The TUI shows captured output in a result
              dialog where you decide whether to keep it.

  tmux        Start a detached tmux session (`tmux new-session -d`) running the
              harness, and print the session name. The prompt goes through a
              private temp file, never parsed by a shell; when the harness exits
              the pane drops to $SHELL. Interactive and outlives clipborg:
              `tmux attach -t <session>`. No capture, so
              copy_result/insert_result are ignored.

  foreground  Exec-replace this process with the harness: it takes over the
              terminal. No capture. Requires a terminal, so it is rejected over
              the IPC socket (`{\"op\":\"llm\",\"mode\":\"foreground\"}` errors).

A prompt that pins a `mode` in config refuses the other modes rather than
silently downgrading.

HARNESS  precedence: --harness > the prompt's `harness` > `[llm] default_harness`.
A harness is an argv template. Without a {prompt} placeholder the composed
prompt is piped to the harness's stdin (keeping clipboard content out of `ps`);
with one it is substituted per-element. `argv_tmux` gives interactive modes
(tmux/foreground) a different argv — a `claude` harness wants `claude -p` for
capture and bare `claude` interactively. There are no built-in harnesses:
`clipborg init` detects what is on $PATH and writes it into config.toml.

EXAMPLES
  clipborg llm 42 --list                  # prompts that match entry 42
  clipborg llm 42 -p summarize --stdout   # print the answer, touch nothing
  clipborg llm 42 -p explain --mode tmux  # background session to attach to
  clipborg llm 42 -p refactor --edit --harness opencode --mode foreground")]
    Llm {
        id: i64,
        /// Prompt id from `[[llm.prompts]]` in config.toml
        #[arg(long, short)]
        prompt: Option<String>,
        /// Harness override (default: prompt's harness, then default_harness)
        #[arg(long)]
        harness: Option<String>,
        /// Open the composed prompt in $EDITOR before sending
        #[arg(long)]
        edit: bool,
        /// Execution mode: capture (grab output), tmux (interactive detached
        /// session), or foreground (exec-replace, takes over this terminal).
        /// A prompt with a pinned `mode` in config wins.
        #[arg(long, value_enum)]
        mode: Option<crate::llm::LlmMode>,
        /// Print the output instead of inserting/copying it
        #[arg(long)]
        stdout: bool,
        /// List prompts applicable to this entry instead of running one
        #[arg(long)]
        list: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show or change an entry's metadata (title, note, category override, …)
    #[command(long_about = "\
Show or change an entry's metadata.

Values you set are your own: a fetched value (a URL's page title, say) never
overwrites them, and `unset` brings the fetched one back. Setting a value to
the empty string hides a fetched one. `category` overrides the detected
category (one of url, color, file-path, email, code, text, image, files).

Entries you have annotated (any value of your own, or a tag) are kept by
`prune`; `delete` still removes them.

EXAMPLES
  clipborg meta get 42
  clipborg meta set 42 title='Release notes' note='read before Friday'
  clipborg meta set 42 category=code
  clipborg meta unset 42 title
  clipborg meta edit 42          # all of it, and the tags, in $EDITOR")]
    Meta {
        #[command(subcommand)]
        action: MetaCmd,
    },
    /// Add or remove an entry's tags
    Tag {
        #[command(subcommand)]
        action: TagCmd,
    },
    /// Apply retention caps now
    Prune,
    /// Interactive TUI
    Tui,
    /// Detect installed harnesses and API keys, and write a starter config
    ///
    /// clipborg ships no built-in harness or provider list. This probes $PATH and the
    /// environment and *writes* what it finds, so the result is a file you can read, edit
    /// and delete — not a table baked into the binary.
    Init {
        /// Overwrite an existing config
        #[arg(long)]
        force: bool,
        /// Write to stdout instead of the config file
        #[arg(long)]
        print: bool,
        /// Write somewhere other than $CLIPBORG_CONFIG, else $XDG_CONFIG_HOME/clipborg/config.toml
        #[arg(long)]
        path: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
enum MetaCmd {
    /// Print the entry's metadata: each value with its source, then the tags
    Get {
        id: i64,
        #[arg(long)]
        json: bool,
    },
    /// Set values of your own: key=value ...
    Set {
        id: i64,
        #[arg(required = true)]
        pairs: Vec<String>,
    },
    /// Remove values of your own (a fetched value shows again)
    Unset {
        id: i64,
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Have the daemon read URL clips' page metadata now ([remote] metadata = "ask" or "on")
    Refetch {
        ids: Vec<i64>,
        /// Every URL clip
        #[arg(long, conflicts_with = "ids")]
        all: bool,
        /// With --all: only clips that have no fetched title yet
        #[arg(long, requires = "all")]
        missing: bool,
    },
    /// Edit the metadata and tags in $EDITOR
    Edit { id: i64 },
}

#[derive(Subcommand)]
enum TagCmd {
    /// Add tags to an entry
    Add {
        id: i64,
        #[arg(required = true)]
        tags: Vec<String>,
    },
    /// Remove tags from an entry
    Rm {
        id: i64,
        #[arg(required = true)]
        tags: Vec<String>,
    },
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();

    // Before `Config::load`, deliberately: a missing config is the normal reason to run this,
    // and a config that fails to load (an unset `${API_KEY}`, say) is a good one.
    if let Command::Init { force, print, path } = cli.command {
        let found = crate::init::run(path, force, print)?;
        if let Some(written) = &found.written_to {
            println!("wrote {}", written.display());
            let list = |what: &str, ids: &[String]| {
                if ids.is_empty() {
                    println!("  no {what} detected");
                } else {
                    println!("  {what}: {}", ids.join(", "));
                }
            };
            list("harnesses", &found.harnesses);
            list("providers", &found.providers);
        }
        return Ok(());
    }

    let config = Config::load()?;

    if let Command::Daemon = cli.command {
        return crate::daemon::run(&config);
    }

    // Commands that only print to stdout and touch no other pipe. Keep this list in step with
    // new print-only commands; see `restore_default_sigpipe`.
    if matches!(
        cli.command,
        Command::List { .. }
            | Command::Get { .. }
            | Command::Actions { .. }
            | Command::Delete { .. }
    ) {
        restore_default_sigpipe();
    }

    let conn = db::open(&config.db_path()?)?;
    match cli.command {
        // Both are handled above, before the config is loaded.
        Command::Daemon | Command::Init { .. } => unreachable!(),
        Command::List {
            json,
            query,
            app,
            category,
            kind,
            pin_mode,
            expiring_before,
            limit,
            group_by,
            sort,
            tag,
            sub,
        } => {
            let f = ListFilter {
                query: none_if_empty(query),
                app,
                category,
                kind,
                pin_mode,
                expiring_before: expiring_before
                    .as_deref()
                    .map(parse_duration)
                    .transpose()?
                    .map(|secs| db::now() + secs),
                older_than_secs: None,
                limit: Some(limit),
                group_by,
                sort,
                tag,
                subcategory: sub,
            };
            let mut entries = db::list(&conn, &f)?;
            if json {
                // keep list payloads light; `get` returns full content
                for e in &mut entries {
                    e.content = None;
                }
                println!("{}", serde_json::to_string(&entries)?);
            } else {
                for e in &entries {
                    let glyph = match e.pin_mode.as_str() {
                        "forever" => "📌",
                        "until" => "⏳",
                        "session" => "🕐",
                        _ => "  ",
                    };
                    println!(
                        "{:>6} {}{:<9} {:<20} {:<40} {}",
                        e.id,
                        glyph,
                        e.category,
                        truncate(&e.app_class, 20),
                        truncate(e.title().unwrap_or(&e.preview), 40),
                        age(e.last_used_at),
                    );
                }
            }
        }
        Command::Get { id, raw } => {
            let e = db::get(&conn, id)?;
            if raw {
                if e.kind == "image" {
                    println!("{}", e.image_path.unwrap_or_default());
                } else {
                    print!("{}", e.content.unwrap_or_default());
                }
            } else {
                println!("{}", serde_json::to_string_pretty(&e)?);
            }
        }
        Command::Copy { id } => {
            let e = db::get(&conn, id)?;
            copyback::copy(&e)?;
            db::touch(&conn, id)?;
        }
        Command::Edit {
            id,
            content_from_stdin,
        } => {
            let new_content = if content_from_stdin {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s)?;
                s
            } else {
                let e = db::get(&conn, id)?;
                crate::editing::edit_in_editor(e.content.as_deref().unwrap_or_default())?
            };
            crate::remote::edit_content(&conn, &config, id, &new_content)?;
        }
        Command::Actions { id, json } => {
            let e = db::get(&conn, id)?;
            let acts = config.actions_for(&e);
            if json {
                let out: Vec<_> = acts
                    .iter()
                    .map(|a| serde_json::json!({"id": a.id, "label": a.label}))
                    .collect();
                println!("{}", serde_json::to_string(&out)?);
            } else if acts.is_empty() {
                eprintln!("no actions for category {:?}", e.category);
            } else {
                for a in &acts {
                    println!("{:<20} {}", a.id, a.label);
                }
            }
        }
        Command::Act { id, action } => {
            let e = db::get(&conn, id)?;
            let act = config.action_for(&e, &action)?;
            crate::actions::run(&act, &e, config.terminal.as_deref())?;
            db::touch(&conn, id)?;
        }
        Command::Pin { id, session, until } => {
            let (mode, expires_at) = match (session, until) {
                (true, None) => (db::PinMode::Session, None),
                (false, Some(d)) => (db::PinMode::Until, Some(db::now() + parse_duration(&d)?)),
                (false, None) => (db::PinMode::Forever, None),
                (true, Some(_)) => bail!("--session and --until are mutually exclusive"),
            };
            db::set_pin_mode(&conn, id, mode, expires_at)?
        }
        Command::Unpin { id } => db::set_pin_mode(&conn, id, db::PinMode::None, None)?,
        Command::Delete {
            ids,
            app,
            category,
            kind,
            older_than,
            pin_mode,
            expiring_before,
            pattern,
            query,
            all,
            include_pinned,
            dry_run,
            yes,
        } => {
            let f = DeleteFilter {
                ids,
                list: ListFilter {
                    query: none_if_empty(query),
                    app,
                    category: none_if_empty(category),
                    kind,
                    pin_mode,
                    expiring_before: expiring_before
                        .as_deref()
                        .map(parse_duration)
                        .transpose()?
                        .map(|secs| db::now() + secs),
                    older_than_secs: older_than.as_deref().map(parse_duration).transpose()?,
                    ..Default::default()
                },
                // an empty regex matches everything; `delete_candidates` refuses it too
                pattern: pattern.filter(|p| !p.is_empty()),
                all,
                include_pinned,
            };
            let victims = db::delete_candidates(&conn, &f)?;
            if victims.is_empty() {
                eprintln!("nothing matches");
                return Ok(());
            }
            if dry_run {
                for e in &victims {
                    println!(
                        "{:>6} {:<9} {:<20} {}",
                        e.id,
                        e.category,
                        truncate(&e.app_class, 20),
                        truncate(&e.preview, 60)
                    );
                }
                eprintln!("{} entries would be deleted (dry run)", victims.len());
                return Ok(());
            }
            if !yes && !confirm(&format!("delete {} entries?", victims.len()))? {
                return Ok(());
            }
            let images = crate::remote::delete_ids(&conn, &config, &victims)?;
            unlink_images(&images);
            eprintln!("deleted {} entries", victims.len());
        }
        Command::Insert {
            source,
            file_path,
            filetype,
            line_range,
            register,
        } => {
            let mut content = String::new();
            std::io::stdin().read_to_string(&mut content)?;
            crate::insert::insert_text(
                &conn,
                &config,
                content,
                crate::insert::Meta {
                    source,
                    file_path,
                    filetype,
                    line_range,
                    register,
                },
            )?;
        }
        Command::Llm {
            id,
            prompt,
            harness,
            edit,
            mode,
            stdout,
            list,
            json,
        } => {
            let e = db::get(&conn, id)?;
            if list {
                let prompts = config.llm.prompts_for(&e);
                if json {
                    // `available` + `reason` so a scripting caller sees the same greyed state
                    // the interactive front-ends do, rather than a silently shorter list.
                    let out: Vec<_> = prompts
                        .iter()
                        .map(|o| {
                            serde_json::json!({
                                "id": o.prompt.id,
                                "label": o.prompt.label,
                                "available": o.unavailable.is_none(),
                                "reason": o.unavailable.as_ref().map(|u| u.reason()),
                            })
                        })
                        .collect();
                    println!("{}", serde_json::to_string(&out)?);
                } else if prompts.is_empty() {
                    eprintln!("no llm prompts for category {:?}", e.category);
                } else {
                    for o in &prompts {
                        match &o.unavailable {
                            None => println!("{:<20} {}", o.prompt.id, o.prompt.label),
                            // Greyed: mark it and say why, so `--list` shows a misconfigured
                            // prompt instead of quietly dropping it.
                            Some(u) => println!(
                                "{:<20} {}  (unavailable: {})",
                                o.prompt.id,
                                o.prompt.label,
                                u.reason()
                            ),
                        }
                    }
                }
                return Ok(());
            }
            let prompt_id = prompt.context("--prompt is required (or use --list)")?;
            let p = config.llm.prompt(&prompt_id)?;
            let backend = config.llm.effective_backend(p, harness.as_deref(), None)?;
            let mut composed = crate::llm::compose_for(p, &e)?;
            if edit || config.llm.effective_edit_before_send(p) {
                composed = crate::editing::edit_in_editor(&composed)?;
            }
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let timeout = std::time::Duration::from_secs(config.llm.timeout_secs);
            use std::io::IsTerminal;
            let to_terminal = std::io::stdout().is_terminal();

            let output = match backend {
                // An api prompt has no mode — `--mode` is a statement about a
                // subprocess, and validation already guarantees the prompt never
                // pins one — so an api run always captures.
                crate::llm::Backend::Api(target) => {
                    let rx = crate::llm::api::run_prompt_streaming(
                        target,
                        composed,
                        config.llm.api_timeouts(),
                        cancel,
                    );
                    let mut buf = String::new();
                    for delta in rx {
                        match delta {
                            crate::llm::api::Delta::Text(text) => {
                                // Under --stdout the answer *is* the output, so write
                                // each token as it lands instead of sitting silent for
                                // the length of the completion.
                                if stdout {
                                    print!("{}", terminal_safe(&text, to_terminal));
                                    std::io::stdout().flush()?;
                                }
                                buf.push_str(&text);
                            }
                            crate::llm::api::Delta::Done => break,
                            crate::llm::api::Delta::Error(msg) => bail!("llm api error: {msg}"),
                        }
                    }
                    if stdout {
                        // Already printed, token by token.
                        return Ok(());
                    }
                    buf
                }
                crate::llm::Backend::Harness(h) => {
                    // --stdout always captures (printing is the point); otherwise the
                    // prompt pin > --mode > [llm] default resolution applies.
                    let effective = if stdout {
                        crate::llm::LlmMode::Capture
                    } else {
                        config.llm.effective_mode(p, mode)
                    };
                    if effective == crate::llm::LlmMode::Tmux {
                        let session = crate::llm::run_in_tmux(&h, &composed, e.id)?;
                        eprintln!("llm: started tmux session {session} (tmux attach -t {session})");
                        return Ok(());
                    }
                    if effective == crate::llm::LlmMode::Foreground {
                        use std::os::unix::process::CommandExt;
                        let argv = crate::llm::foreground_argv(&h, &composed);
                        let Some((program, rest)) = argv.split_first() else {
                            bail!("llm harness has an empty argv");
                        };
                        let err = std::process::Command::new(program).args(rest).exec();
                        bail!("exec failed for foreground harness {program}: {err}");
                    }
                    // The harness runs in its own process group, out of reach of the
                    // terminal's Ctrl-C; route SIGINT/SIGTERM/SIGHUP to the cancel flag so
                    // `run_harness` kills that group instead of orphaning it.
                    cancel_on_signals();
                    let result = crate::llm::run_harness(
                        &h.argv,
                        &composed,
                        timeout,
                        config.llm.max_output_bytes,
                        &INTERRUPTED,
                    );
                    // The harness is gone, so a signal from here on may end the
                    // process as usual — including mid-`route_result`.
                    restore_default_signals();
                    unless_interrupted(&INTERRUPTED, result)?
                }
            };
            if stdout {
                print!("{}", terminal_safe(&output, to_terminal));
            } else {
                let outcome = crate::llm::route_result(
                    &conn,
                    &config,
                    &output,
                    config.llm.effective_insert(p),
                    config.llm.effective_copy(p),
                )?;
                if let Some(why) = outcome.blocked {
                    // The rule's name only: the matched text is what must not leak. An error,
                    // not a note: the run produced nothing usable, and a script chaining on
                    // `clipborg llm` must not take the clipboard as the result.
                    bail!("llm output not stored or copied — blocked by the filter ({why})");
                }
                match outcome.entry_id {
                    Some(id) => eprintln!(
                        "llm: inserted #{id}{}",
                        if outcome.copied { " (copied)" } else { "" }
                    ),
                    None if outcome.copied => eprintln!(
                        "llm: copied to the clipboard (not stored — insert_result = true stores it, --stdout prints it)"
                    ),
                    None if !config.llm.effective_insert(p) && !config.llm.effective_copy(p) => {
                        eprintln!("llm: done (insert/copy disabled — use --stdout to see output)")
                    }
                    None => eprintln!("llm: empty output, nothing to do"),
                }
            }
        }
        Command::Meta { action } => match action {
            MetaCmd::Get { id, json } => {
                let m = db::meta_rows(&conn, id)?;
                if json {
                    println!("{}", serde_json::to_string(&m)?);
                } else {
                    for r in &m.rows {
                        let src = match r.source {
                            clipborg_ipc::MetaSource::User => "user",
                            clipborg_ipc::MetaSource::Fetched => "fetched",
                        };
                        println!("{:<12} {:<8} {}", r.key, src, printable(&r.value));
                    }
                    if !m.tags.is_empty() {
                        println!("{:<12} {:<8} {}", "tags", "user", m.tags.join(", "));
                    }
                }
            }
            MetaCmd::Set { id, pairs } => {
                let edit = clipborg_ipc::MetaEditReq {
                    set: crate::metaedit::parse_pairs(&pairs)?,
                    ..Default::default()
                };
                db::edit_meta(&conn, id, &edit)?;
            }
            MetaCmd::Unset { id, keys } => {
                let edit = clipborg_ipc::MetaEditReq {
                    unset: keys,
                    ..Default::default()
                };
                db::edit_meta(&conn, id, &edit)?;
            }
            MetaCmd::Refetch { ids, all, missing } => {
                let ids = if all {
                    let f = ListFilter {
                        category: Some("url".into()),
                        ..Default::default()
                    };
                    db::list(&conn, &f)?
                        .into_iter()
                        .filter(|e| {
                            !missing || !crate::remote::metadata::has_page_metadata(&conn, e.id)
                        })
                        .map(|e| e.id)
                        .collect()
                } else {
                    ids
                };
                if ids.is_empty() {
                    bail!("nothing to refetch: give entry ids, or --all");
                }
                // the daemon reads the pages: it is the one process that touches the network,
                // and it tells the front-ends to requery. One id per call, so each prints as it
                // finishes; no read timeout, the daemon applies `[remote] timeout_secs`.
                let mut client = clipborg_ipc::client::Client::connect()?;
                client.set_timeout(None)?;
                let mut failed = 0;
                for id in ids {
                    let resp: clipborg_ipc::MetaRefetchResp = client.call(
                        &clipborg_ipc::Request::MetaRefetch(clipborg_ipc::MetaRefetchReq {
                            ids: vec![id],
                            queue: false,
                        }),
                    )?;
                    for r in resp.results {
                        match (r.error, r.changed) {
                            (Some(why), _) => {
                                failed += 1;
                                eprintln!("{}: {}", r.id, printable(&why));
                            }
                            (None, true) => println!("{}: updated", r.id),
                            (None, false) => println!("{}: unchanged", r.id),
                        }
                    }
                }
                if failed > 0 {
                    bail!("{failed} not fetched");
                }
            }
            MetaCmd::Edit { id } => {
                let before = db::meta_rows(&conn, id)?;
                let detected = db::detected_category(&conn, id)?;
                let text = crate::metaedit::buffer(id, &before, &detected);
                let saved = crate::editing::edit_in_editor(&text)?;
                let edit = crate::metaedit::diff(&before, &saved)?;
                if !edit.is_empty() {
                    db::edit_meta(&conn, id, &edit)?;
                }
            }
        },
        Command::Tag { action } => {
            let edit = match action {
                TagCmd::Add { id, tags } => (
                    id,
                    clipborg_ipc::MetaEditReq {
                        tag_add: tags,
                        ..Default::default()
                    },
                ),
                TagCmd::Rm { id, tags } => (
                    id,
                    clipborg_ipc::MetaEditReq {
                        tag_remove: tags,
                        ..Default::default()
                    },
                ),
            };
            db::edit_meta(&conn, edit.0, &edit.1)?;
        }
        Command::Prune => {
            unlink_images(&crate::remote::prune(&conn, &config)?);
        }
        Command::Tui => {
            use std::io::IsTerminal;
            // Started from a launcher that ignores the .desktop file's `Terminal=true` (the
            // QuickShell launcher does): there is no terminal to draw in, so open one — the
            // same terminal chain as the terminal-mode actions — and run in that instead.
            if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
                return relaunch_in_terminal(&config, &["tui"]);
            }
            // Log lines would draw over the interface; they're printed once it has exited.
            let _logs = crate::logging::hold();
            crate::tui::run(&conn, &config)?
        }
    }
    Ok(())
}

/// Re-run this binary with `args` in a terminal window: `[terminal]` config, then `$TERMINAL`,
/// then ghostty, as `TERMINAL -e …`. Detached in its own session; this process then exits.
/// Rust ignores SIGPIPE, so `println!` into a closed pipe (`clipborg list | head -1`) panics
/// with exit 101. Restoring the default makes print-only commands die quietly, like `ls`.
///
/// Deliberately not applied to the daemon (client sockets), the TUI, or commands that write
/// to a child's stdin (copy, llm): there a broken pipe must stay an error, not a silent kill.
/// `llm` stdout and `init` output are therefore still exposed to the panic.
fn restore_default_sigpipe() {
    // SAFETY: `signal` with SIG_DFL installs no handler and is idempotent.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

/// Set by [`cancel_on_signals`]'s handler; the cancel flag of a CLI harness run.
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_interrupt(_: libc::c_int) {
    // An atomic store is async-signal-safe; everything else happens in `run_harness`.
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Turn SIGINT, SIGTERM and SIGHUP into a set [`INTERRUPTED`] instead of process death.
///
/// `run_harness` puts the harness in its own process group so a timeout can kill
/// whatever it spawned — which also takes it out of the terminal's foreground group, so
/// Ctrl-C reaches only clipborg. Without this, clipborg died and the harness ran on
/// (spending tokens) until it next wrote to the closed pipe. With it, `run_harness` sees
/// the flag within 50 ms, kills the group, and the command fails with "cancelled".
///
/// CLI only: the daemon and TUI cancel through their own flags. `libc` rather than a
/// signal crate, because a flag store is all the handler does and `libc` is already here.
fn cancel_on_signals() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: `action` is zeroed plain data with only the handler and flags set; the
        // handler does one atomic store, which is async-signal-safe.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

/// Undo [`cancel_on_signals`] once the harness has returned: past that point there is
/// nothing to kill, and a Ctrl-C must stop clipborg rather than be noted and ignored
/// while the output is stored and copied.
fn restore_default_signals() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: `signal` with SIG_DFL installs no handler.
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
        }
    }
}

/// The harness's result, unless a signal arrived after `run_harness` last checked the
/// flag and before [`restore_default_signals`] ran. A cancelled run stores and copies
/// nothing, and the command fails.
fn unless_interrupted(
    flag: &std::sync::atomic::AtomicBool,
    result: Result<String>,
) -> Result<String> {
    if flag.load(std::sync::atomic::Ordering::Relaxed) {
        bail!("llm run cancelled");
    }
    result
}

fn relaunch_in_terminal(config: &Config, args: &[&str]) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let terminal = config
        .terminal
        .clone()
        .or_else(|| std::env::var("TERMINAL").ok().filter(|t| !t.is_empty()))
        .unwrap_or_else(|| "ghostty".into());
    let mut words = terminal.split_whitespace();
    let program = words.next().unwrap_or("ghostty");
    let exe = std::env::current_exe().context("locating the clipborg binary")?;
    let mut cmd = std::process::Command::new(program);
    cmd.args(words)
        .arg("-e")
        .arg(&exe)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches nothing in the parent.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()
        .with_context(|| format!("opening a terminal ({program}) for clipborg tui"))?;
    Ok(())
}

fn none_if_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}

/// A list column: control characters become spaces (a stored value must never reach the
/// terminal as an escape sequence), then cut to `max`.
fn truncate(s: &str, max: usize) -> String {
    let s = &printable(s);
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!(
            "{}…",
            s.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}

/// LLM output bound for a terminal, with every control character except `\n` and
/// `\t` dropped. The output can be steered by whatever was in the clip, and ESC
/// (ANSI/OSC sequences: retitle the window, write the clipboard via OSC 52,
/// hyperlinks), C1 controls and `\r` (overwrite what was printed) all act on the
/// terminal rather than showing. Dropping ESC leaves a sequence's printable tail
/// visible, which is the honest rendering. Piped output is left untouched.
fn terminal_safe(s: &str, to_terminal: bool) -> std::borrow::Cow<'_, str> {
    let unsafe_char = |c: char| c.is_control() && c != '\n' && c != '\t';
    if !to_terminal || !s.contains(unsafe_char) {
        return s.into();
    }
    s.chars()
        .filter(|&c| !unsafe_char(c))
        .collect::<String>()
        .into()
}

/// `s` with every control character (newlines and ESC included) shown as a space.
fn printable(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub(crate) fn age(ts: i64) -> String {
    let d = (db::now() - ts).max(0);
    match d {
        0..60 => format!("{d}s"),
        60..3600 => format!("{}m", d / 60),
        3600..86400 => format!("{}h", d / 3600),
        _ => format!("{}d", d / 86400),
    }
}

pub fn parse_duration(s: &str) -> Result<i64> {
    let s = s.trim();
    // Split before the last *char*: a byte split panics inside a multi-byte unit (`5µ`).
    let split = s.char_indices().next_back().map_or(0, |(i, _)| i);
    let (num, unit) = s.split_at(split);
    let n: i64 = num
        .parse()
        .with_context(|| format!("invalid duration: {s}"))?;
    let mult = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        "w" => 604800,
        _ => bail!("invalid duration unit in {s:?} (use s/m/h/d/w)"),
    };
    if n <= 0 {
        bail!("duration must be positive: {s:?}");
    }
    // Every caller adds this to now(); half of i64 leaves that addition room to spare.
    n.checked_mul(mult)
        .filter(|secs| *secs <= i64::MAX / 2)
        .with_context(|| format!("duration too long: {s:?}"))
}

fn confirm(prompt: &str) -> Result<bool> {
    eprint!("{prompt} [y/N] ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

pub(crate) fn unlink_images(paths: &[String]) {
    for p in paths {
        if let Err(e) = std::fs::remove_file(p)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("warning: failed to unlink {p}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ctrl-C during a CLI harness run must become the cancel flag, not process death.
    #[test]
    fn a_signal_sets_the_cli_cancel_flag() {
        use std::sync::atomic::Ordering;
        INTERRUPTED.store(false, Ordering::Relaxed);
        cancel_on_signals();
        // SAFETY: the handler installed above only stores to an atomic.
        unsafe {
            libc::raise(libc::SIGINT);
        }
        // Also what keeps the test binary's normal Ctrl-C behaviour.
        restore_default_signals();
        assert!(INTERRUPTED.swap(false, Ordering::Relaxed));
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: a null new action only reads the current disposition.
            let current = unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                libc::sigaction(sig, std::ptr::null(), &mut old);
                old.sa_sigaction
            };
            assert_eq!(current, libc::SIG_DFL, "signal {sig} still caught");
        }
    }

    /// A signal that lands after `run_harness`'s last look at the flag, but before the
    /// handlers are gone, still cancels: nothing is stored, nothing copied, exit non-zero.
    #[test]
    fn a_flag_set_after_the_harness_returned_cancels_the_run() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = AtomicBool::new(true);
        let err = unless_interrupted(&flag, Ok("answer".into())).unwrap_err();
        assert!(format!("{err:#}").contains("cancelled"), "{err:#}");
        flag.store(false, Ordering::Relaxed);
        assert_eq!(
            unless_interrupted(&flag, Ok("answer".into())).unwrap(),
            "answer"
        );
    }

    #[test]
    fn llm_output_to_a_terminal_loses_its_escapes() {
        let hostile = "ok\x1b]52;c;SGVsbG8=\x07 \x1b[2J\rred\u{9b}31m\n\tend";
        assert_eq!(
            terminal_safe(hostile, true),
            "ok]52;c;SGVsbG8= [2Jred31m\n\tend"
        );
        // Piped output is data, not a terminal: byte-for-byte.
        assert_eq!(terminal_safe(hostile, false), hostile);
        assert!(matches!(
            terminal_safe("plain\ntext", true),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30d").unwrap(), 30 * 86400);
        assert_eq!(parse_duration("12h").unwrap(), 12 * 3600);
        assert_eq!(parse_duration("90s").unwrap(), 90);
        assert!(parse_duration("5x").is_err());
        assert!(parse_duration("").is_err());
    }

    /// Errors, never panics: a multi-byte unit, an overflowing count, and a duration that
    /// isn't in the future.
    #[test]
    fn bad_durations_are_errors() {
        for bad in ["5µ", "µ", "9223372036854775807w", "-5m", "0s", "+0h", "s"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_duration(" 2w ").unwrap(), 2 * 604800);
        // whatever parses is safe to add to now()
        let long = format!("{}s", i64::MAX / 2);
        if let Ok(secs) = parse_duration(&long) {
            assert!(db::now().checked_add(secs).is_some());
        }
    }
}
