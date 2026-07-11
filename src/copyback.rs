use anyhow::{Context, Result, bail};
use std::process::{Command, Stdio};

use crate::db::Entry;

/// Re-offer an entry to the clipboard via wl-copy with its original mime.
///
/// wl-copy forks a background process that keeps serving the clipboard after
/// we return; both spawn sites below null stdout/stderr so that fork holds no
/// terminal fds — otherwise a tmux `display-popup -E "clipvault tui"` stays
/// open after the TUI exits, waiting on the inherited pty.
pub fn copy(entry: &Entry) -> Result<()> {
    match entry.kind.as_str() {
        "image" => {
            let path = entry
                .image_path
                .as_deref()
                .context("image entry has no stored file")?;
            let mime = entry.image_mime.as_deref().unwrap_or("image/png");
            let file = std::fs::File::open(path).with_context(|| format!("opening {path}"))?;
            run_wl_copy(&["-t", mime], Stdio::from(file))
        }
        "files" => {
            let content = entry
                .content
                .as_deref()
                .context("files entry has no content")?;
            pipe_wl_copy(&["-t", "text/uri-list"], content)
        }
        _ => {
            let content = entry.content.as_deref().context("entry has no content")?;
            pipe_wl_copy(&[], content)
        }
    }
}

/// Copy arbitrary text to the clipboard (used by action-system Copy mode).
pub fn copy_text(text: &str) -> Result<()> {
    pipe_wl_copy(&[], text)
}

fn pipe_wl_copy(args: &[&str], content: &str) -> Result<()> {
    use std::io::Write;
    let mut child = Command::new("wl-copy")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawning wl-copy (is wl-clipboard installed?)")?;
    child
        .stdin
        .take()
        .context("no stdin on wl-copy")?
        .write_all(content.as_bytes())?;
    wait(child)
}

fn run_wl_copy(args: &[&str], stdin: Stdio) -> Result<()> {
    let child = Command::new("wl-copy")
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawning wl-copy (is wl-clipboard installed?)")?;
    wait(child)
}

fn wait(mut child: std::process::Child) -> Result<()> {
    let status = child.wait()?;
    if !status.success() {
        bail!("wl-copy exited with {status}");
    }
    Ok(())
}
