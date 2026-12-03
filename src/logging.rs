//! Where log lines go: stderr, except while the TUI owns the terminal.
//!
//! The TUI draws on the alternate screen of the same terminal stderr writes to, so a log line
//! written meanwhile lands on top of the interface (a refused edit's `INFO clipborg::insert`
//! line overwrote the TUI's top row). While [`hold`] is alive, lines are kept instead, and
//! printed when it drops, after the TUI has restored the screen.

use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static HOLDING: AtomicBool = AtomicBool::new(false);
static HELD: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// More than a session's worth of log lines; past it the oldest output is kept and the rest
/// dropped, with a note, so a log storm can't grow without bound behind the TUI.
const HELD_MAX: usize = 256 * 1024;

/// The `tracing_subscriber` writer: stderr, or the held buffer while the TUI is up.
pub struct Writer;

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if HOLDING.load(Ordering::Relaxed) {
            let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
            if held.len() < HELD_MAX {
                held.extend_from_slice(buf);
                if held.len() >= HELD_MAX {
                    held.extend_from_slice(b"\n(further log output dropped)\n");
                }
            }
            return Ok(buf.len());
        }
        std::io::stderr().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()
    }
}

/// Hold log output until the returned guard drops, then print it to stderr.
#[must_use = "the logs are held only while the guard lives"]
pub fn hold() -> Hold {
    HOLDING.store(true, Ordering::Relaxed);
    Hold(())
}

pub struct Hold(());

impl Drop for Hold {
    fn drop(&mut self) {
        HOLDING.store(false, Ordering::Relaxed);
        let held = std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()));
        let _ = std::io::stderr().write_all(&held);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_lines_wait_for_the_guard() {
        let guard = hold();
        Writer.write_all(b"held line\n").unwrap();
        assert_eq!(
            HELD.lock().unwrap().as_slice(),
            b"held line\n",
            "kept, not written"
        );
        drop(guard);
        assert!(
            HELD.lock().unwrap().is_empty(),
            "printed and cleared on drop"
        );
        assert!(!HOLDING.load(Ordering::Relaxed));
    }
}
