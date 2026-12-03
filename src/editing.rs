use anyhow::{Result, bail};

/// Open `current` in `$EDITOR` (default `vi`) via a temp file and return the
/// edited content. Caller is responsible for terminal state around this call.
pub fn edit_in_editor(current: &str) -> Result<String> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
    edit_with(&editor, current)
}

fn edit_with(editor: &str, current: &str) -> Result<String> {
    let tmp = new_scratch_file(current)?;
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!(
            "{editor} {}",
            shell_quote(&tmp.0.to_string_lossy())
        ))
        .status()?;
    if !status.success() {
        bail!("editor exited with {status}");
    }
    Ok(std::fs::read_to_string(&tmp.0)?)
}

/// The scratch file holding the content being edited — clipboard content, so it is removed
/// on every way out of an edit (`:cq`, a failed read-back, a failed spawn), not just success.
struct ScratchFile(std::path::PathBuf);

impl Drop for ScratchFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Create a fresh `0600` scratch file in the temp dir holding `contents`.
///
/// This file is the clipboard entry, in a world-writable directory. Two things had to
/// change from a plain `fs::write` to a pid-named path:
///
/// - **Mode.** It was `0644`, so every local user could read whatever was being edited.
/// - **Exclusive create.** The name was just the pid, which is guessable and recycles, so
///   another user could pre-create it — or plant a symlink at it — and either read the
///   content or have clipborg write through into a file of their choosing. `O_EXCL` makes
///   an already-occupied name an error instead. The counter is there so a genuine
///   leftover from a crashed run does not wedge editing until someone clears /tmp.
fn new_scratch_file(contents: &str) -> Result<ScratchFile> {
    use std::io::Write;

    // A process-wide counter, not a per-call attempt number: names restarting at 0 let a
    // second edit in this process take the name an earlier one just removed, so anything
    // still holding the old path (the tests, run in parallel) sees the new file there.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("clipborg-edit-{}-{n}.txt", std::process::id()));
        match crate::secure_fs::create_new_private(&path) {
            Ok(mut f) => {
                let file = ScratchFile(path);
                f.write_all(contents.as_bytes())?;
                return Ok(file);
            }
            Err(_) => continue,
        }
    }
    bail!("could not create a scratch file in {}", dir.display())
}

/// Open an existing file in `$EDITOR` in place — no temp file, no read-back.
/// Used to edit an entry's *source* file rather than its stored content.
/// Caller is responsible for terminal state around this call.
pub fn open_in_editor(path: &str) -> Result<()> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} {}", shell_quote(path)))
        .status()?;
    if !status.success() {
        bail!("editor exited with {status}");
    }
    Ok(())
}

pub(crate) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An "editor" that records the scratch path it was handed (in `marker`), then runs
    /// `then`. Records rather than globbing the temp dir, so parallel tests can't race.
    fn recording_editor(marker: &std::path::Path, then: &str) -> String {
        format!(
            "f() {{ printf %s \"$1\" > {}; {then}; }}; f",
            shell_quote(&marker.to_string_lossy())
        )
    }

    /// Where the editor records its scratch path, inside a directory removed when the
    /// guard drops — on a failed assertion too. The marker itself is not pre-created, so
    /// an editor that never ran still fails `scratch_path`.
    fn marker(tag: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::Builder::new()
            .prefix(&format!("clipborg-edit-test-{tag}-"))
            .tempdir()
            .unwrap();
        let path = dir.path().join("marker");
        (dir, path)
    }

    fn scratch_path(marker: &std::path::Path) -> std::path::PathBuf {
        let p = std::fs::read_to_string(marker).expect("editor never ran");
        let _ = std::fs::remove_file(marker);
        std::path::PathBuf::from(p)
    }

    #[test]
    fn a_failed_editor_still_removes_the_scratch_file() {
        let (_guard, m) = marker("fail");
        let err = edit_with(&recording_editor(&m, "exit 1"), "secret").unwrap_err();
        assert!(err.to_string().contains("editor exited"), "{err:#}");
        let scratch = scratch_path(&m);
        assert!(!scratch.exists(), "left behind: {}", scratch.display());
    }

    #[test]
    fn an_unreadable_result_still_removes_the_scratch_file() {
        // The editor exits 0 but swaps the file for a link to a directory, so the read-back
        // fails (EISDIR) — even as root, which `chmod 000` would not stop.
        let (_guard, m) = marker("unreadable");
        let editor = recording_editor(&m, "rm -f \"$1\"; ln -s / \"$1\"");
        assert!(edit_with(&editor, "secret").is_err());
        let scratch = scratch_path(&m);
        assert!(!scratch.exists(), "left behind: {}", scratch.display());
    }

    #[test]
    fn a_successful_edit_returns_the_content_and_removes_the_scratch_file() {
        let (_guard, m) = marker("ok");
        let editor = recording_editor(&m, "printf edited > \"$1\"");
        assert_eq!(edit_with(&editor, "secret").unwrap(), "edited");
        let scratch = scratch_path(&m);
        assert!(!scratch.exists(), "left behind: {}", scratch.display());
    }
}
