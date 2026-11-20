//! Summon-on-hotkey as a toggle: running `clipborg-gui` while a popup is open closes it.
//!
//! The first instance binds `$XDG_RUNTIME_DIR/clipborg-gui.sock`; a second launch finds it,
//! connects, says `toggle` and exits. No resident process: each summon is a fresh, short-lived
//! window, so a hotkey bound to `clipborg-gui` behaves like the QuickShell
//! `qs ipc call clipboard toggle`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use anyhow::{Context, Result};

pub fn socket_path() -> PathBuf {
    clipborg_ipc::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("clipborg-gui.sock")
}

pub enum Launch {
    /// We are the popup. Each accepted connection is a toggle request: close.
    Primary(Instance),
    /// Another popup was open and has been told to close.
    Toggled,
}

pub struct Instance {
    pub listener: UnixListener,
    path: PathBuf,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Instance {
    /// Block until the next toggle request arrives. `None` when the listener fails.
    pub fn wait_for_toggle(&self) -> Option<()> {
        let (stream, _) = self.listener.accept().ok()?;
        let mut line = String::new();
        let _ = BufReader::new(stream).read_line(&mut line);
        Some(())
    }
}

pub fn claim() -> Result<Launch> {
    let path = socket_path();
    if let Ok(mut s) = UnixStream::connect(&path) {
        s.write_all(b"toggle\n")?;
        return Ok(Launch::Toggled);
    }
    // Nobody answered: whatever is at the path is a stale socket from a crashed popup.
    let _ = std::fs::remove_file(&path);
    let listener =
        UnixListener::bind(&path).with_context(|| format!("binding {}", path.display()))?;
    Ok(Launch::Primary(Instance { listener, path }))
}
