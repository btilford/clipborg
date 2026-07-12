use anyhow::{Result, bail};

/// Open `current` in `$EDITOR` (default `vi`) via a temp file and return the
/// edited content. Caller is responsible for terminal state around this call.
pub fn edit_in_editor(current: &str) -> Result<String> {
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
