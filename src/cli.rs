use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::io::Read;

use crate::config::Config;
use crate::db::{self, DeleteFilter, ListFilter, NewEntry};
use crate::{categorize, copyback};

#[derive(Parser)]
#[command(
    name = "clipvault",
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
        #[arg(long)]
        pinned: bool,
        #[arg(long, default_value = "100")]
        limit: u64,
        /// Order for grouped display: app | title
        #[arg(long)]
        group_by: Option<String>,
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
    /// Pin an entry (never pruned or bulk-deleted)
    Pin { id: i64 },
    /// Unpin an entry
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
        /// Regex applied to content / preview / window title
        #[arg(long)]
        pattern: Option<String>,
        #[arg(short, long)]
        query: Option<String>,
        /// Allow deleting with no filter at all
        #[arg(long)]
        all: bool,
        /// Also delete pinned entries
        #[arg(long)]
        include_pinned: bool,
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
    },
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
    /// Apply retention caps now
    Prune,
    /// Interactive TUI
    Tui,
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    let config = Config::load()?;

    if let Command::Daemon = cli.command {
        return crate::daemon::run(&config);
    }

    let conn = db::open(&config.db_path()?)?;
    match cli.command {
        Command::Daemon => unreachable!(),
        Command::List {
            json,
            query,
            app,
            category,
            kind,
            pinned,
            limit,
            group_by,
        } => {
            let f = ListFilter {
                query: none_if_empty(query),
                app,
                category,
                kind,
                pinned_only: pinned,
                older_than_secs: None,
                limit: Some(limit),
                group_by,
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
                    println!(
                        "{:>6} {}{:<9} {:<20} {:<40} {}",
                        e.id,
                        if e.pinned { "📌" } else { "  " },
                        e.category,
                        truncate(&e.app_class, 20),
                        truncate(&e.preview, 40),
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
                edit_in_editor(e.content.as_deref().unwrap_or_default())?
            };
            db::edit_content(&conn, id, &new_content)?;
        }
        Command::Pin { id } => db::set_pinned(&conn, id, true)?,
        Command::Unpin { id } => db::set_pinned(&conn, id, false)?,
        Command::Delete {
            ids,
            app,
            category,
            kind,
            older_than,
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
                    category,
                    kind,
                    older_than_secs: older_than.as_deref().map(parse_duration).transpose()?,
                    ..Default::default()
                },
                pattern,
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
            let images = db::delete_ids(&conn, &victims)?;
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
            if content.trim().is_empty() {
                return Ok(());
            }
            if content.len() > config.storage.max_text_bytes {
                bail!("content exceeds max_text_bytes");
            }
            let filters = config.compiled_filters()?;
            if filters.blocks_content(&content) {
                return Ok(());
            }
            let entry = NewEntry {
                hash: blake3::hash(content.as_bytes()).to_hex().to_string(),
                kind: "text".into(),
                category: categorize::categorize_text(&content, filetype.as_deref()).into(),
                preview: categorize::preview_of(&content, 120),
                content: Some(content),
                source,
                file_path,
                filetype,
                line_range,
                register,
                ..Default::default()
            };
            db::insert_or_merge(&conn, &entry, config.capture.dedup_window_secs)?;
            unlink_images(&db::prune(&conn, &config.retention)?);
        }
        Command::Prune => {
            unlink_images(&db::prune(&conn, &config.retention)?);
        }
        Command::Tui => crate::tui::run(&conn, &config)?,
    }
    Ok(())
}

fn none_if_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!(
            "{}…",
            s.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}

pub fn age(ts: i64) -> String {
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
    let (num, unit) = s.split_at(s.len().saturating_sub(1));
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
    Ok(n * mult)
}

fn confirm(prompt: &str) -> Result<bool> {
    eprint!("{prompt} [y/N] ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

fn edit_in_editor(current: &str) -> Result<String> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
    let mut tmp = std::env::temp_dir();
    tmp.push(format!("clipvault-edit-{}.txt", std::process::id()));
    std::fs::write(&tmp, current)?;
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} {}", shell_quote(&tmp.to_string_lossy())))
        .status()?;
    let result = if status.success() {
        Ok(std::fs::read_to_string(&tmp)?)
    } else {
        bail!("editor exited with {status}")
    };
    let _ = std::fs::remove_file(&tmp);
    result
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn unlink_images(paths: &[String]) {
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

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30d").unwrap(), 30 * 86400);
        assert_eq!(parse_duration("12h").unwrap(), 12 * 3600);
        assert_eq!(parse_duration("90s").unwrap(), 90);
        assert!(parse_duration("5x").is_err());
        assert!(parse_duration("").is_err());
    }
}
