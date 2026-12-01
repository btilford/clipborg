//! Putting an entry back on the clipboard.
//!
//! The other half of the platform seam, and the half that does **not** get a trait: there is
//! exactly one writer per platform, chosen at compile time, so a trait would add dispatch that
//! nobody dispatches on. Two `cfg`'d modules with the same two functions is the same seam without
//! the ceremony. (The *watcher* does get a trait, because macOS will have two of them — a poll,
//! and a poll accelerated by an event tap.)

use anyhow::Result;

use crate::db::Entry;

/// Re-offer an entry to the clipboard with its original mime.
pub fn copy(entry: &Entry) -> Result<()> {
    imp::copy(entry)
}

/// Copy arbitrary text to the clipboard (used by action-system Copy mode).
pub fn copy_text(text: &str) -> Result<()> {
    imp::copy_text(text)
}

#[cfg(target_os = "linux")]
mod imp {
    use anyhow::{Context, Result, bail};
    use std::process::{Command, Stdio};

    use crate::db::Entry;

    /// wl-copy forks a background process that keeps serving the clipboard after
    /// we return; both spawn sites below null stdout/stderr so that fork holds no
    /// terminal fds — otherwise a tmux `display-popup -E "clipborg tui"` stays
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
}

#[cfg(target_os = "macos")]
mod imp {
    use anyhow::{Context, Result, bail};
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSData, NSString, NSURL};

    use crate::db::Entry;

    /// No subprocess, and nothing to install. Where Linux needs `wl-copy` to fork a process that
    /// stays alive to serve the selection, macOS's pasteboard *is* the store — write and return.
    pub fn copy(entry: &Entry) -> Result<()> {
        // Everything that can fail happens before the pasteboard is cleared: a missing image
        // file must leave the user's clipboard as it was, not empty it and then error.
        match entry.kind.as_str() {
            "image" => {
                let path = entry
                    .image_path
                    .as_deref()
                    .context("image entry has no stored file")?;
                let bytes = std::fs::read(path).with_context(|| format!("opening {path}"))?;
                let uti = match entry.image_mime.as_deref() {
                    Some("image/jpeg") => "public.jpeg",
                    Some("image/tiff") => "public.tiff",
                    _ => "public.png",
                };
                let data = NSData::with_bytes(&bytes);
                let pb = owned_pasteboard();
                pb.setData_forType(Some(&data), &NSString::from_str(uti));
                Ok(())
            }
            "files" => {
                let content = entry
                    .content
                    .as_deref()
                    .context("files entry has no content")?;
                // A uri-list is what the db holds, because that is what Wayland offered. macOS
                // wants one NSURL per file, written as separate pasteboard items: a single
                // public.file-url holding every line is one bogus URL to a paste target.
                let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = content
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .filter_map(|l| NSURL::URLWithString(&NSString::from_str(l)))
                    .map(ProtocolObject::from_retained)
                    .collect();
                if urls.is_empty() {
                    bail!("files entry has no file URLs");
                }
                let pb = owned_pasteboard();
                if !pb.writeObjects(&NSArray::from_retained_slice(&urls)) {
                    bail!("the pasteboard refused the file URLs");
                }
                Ok(())
            }
            _ => {
                let content = entry.content.as_deref().context("entry has no content")?;
                set_string(&owned_pasteboard(), content, "public.utf8-plain-text");
                Ok(())
            }
        }
    }

    /// The general pasteboard, cleared. Writing to a pasteboard means owning it: clear first,
    /// or the old types linger and a paste can hand back a stale flavor of the previous clip.
    fn owned_pasteboard() -> Retained<NSPasteboard> {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        pb
    }

    pub fn copy_text(text: &str) -> Result<()> {
        set_string(&owned_pasteboard(), text, "public.utf8-plain-text");
        Ok(())
    }

    fn set_string(pb: &NSPasteboard, text: &str, uti: &str) {
        pb.setString_forType(&NSString::from_str(text), &NSString::from_str(uti));
    }
}
