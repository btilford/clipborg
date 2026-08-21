use anyhow::{Result, bail};

/// Open `current` in `$EDITOR` (default `vi`) via a temp file and return the
/// edited content. Caller is responsible for terminal state around this call.
pub fn edit_in_editor(current: &str) -> Result<String> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
    let tmp = new_scratch_file(current)?;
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
fn new_scratch_file(contents: &str) -> Result<std::path::PathBuf> {
    use std::io::Write;

    let dir = std::env::temp_dir();
    for attempt in 0..64 {
        let path = dir.join(format!(
            "clipborg-edit-{}-{}.txt",
            std::process::id(),
            attempt
        ));
        match crate::secure_fs::create_new_private(&path) {
            Ok(mut f) => {
                f.write_all(contents.as_bytes())?;
                return Ok(path);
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
