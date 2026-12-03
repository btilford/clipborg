//! Summon-on-hotkey as a toggle: running `clipborg-gui` while a popup is open closes it.
//!
//! The first instance binds `clipborg-gui.sock` beside the daemon's `clipborg.sock`
//! (`$XDG_RUNTIME_DIR`, or the per-user fallback directory — see `clipborg_ipc::socket`); a
//! second launch finds it, connects, says `toggle` and exits. No resident process: each
//! summon is a fresh, short-lived window, so a hotkey bound to `clipborg-gui` behaves like
//! the QuickShell `qs ipc call clipboard toggle`.
//!
//! Only our own user counts on either end: a launch won't toggle another user's listener,
//! and the popup ignores a toggle from another user.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clipborg_ipc::socket::{check_peer, ensure_socket_dir, is_trusted, our_uid, peer_uid};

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
    /// Block until the next toggle request from our own user arrives. `None` when the
    /// listener fails.
    pub fn wait_for_toggle(&self) -> Option<()> {
        let us = our_uid();
        loop {
            let (stream, _) = self.listener.accept().ok()?;
            if !peer_uid(&stream).is_ok_and(|uid| is_trusted(uid, us)) {
                tracing::warn!("ignored a toggle from another user");
                continue;
            }
            let mut line = String::new();
            let _ = BufReader::new(stream).read_line(&mut line);
            return Some(());
        }
    }
}

pub fn claim() -> Result<Launch> {
    let dir = ensure_socket_dir().context("preparing the clipborg socket directory")?;
    claim_at(&dir.join("clipborg-gui.sock"), our_uid())
}

fn claim_at(path: &Path, us: u32) -> Result<Launch> {
    if let Ok(mut s) = UnixStream::connect(path) {
        check_peer(&s, path, us)?;
        s.write_all(b"toggle\n")?;
        return Ok(Launch::Toggled);
    }
    // Nobody answered: whatever is at the path is a stale socket from a crashed popup —
    // ours to remove only if it is ours at all.
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        anyhow::ensure!(
            meta.uid() == us,
            "{} is owned by uid {}, not you; refusing",
            path.display(),
            meta.uid()
        );
        let _ = std::fs::remove_file(path);
    }
    let listener =
        UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    // 0600 like the daemon's `clipborg.sock`, not whatever the umask gives (0755 on macOS):
    // the directory is private, but the socket shouldn't lean on that alone.
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restricting {}", path.display()))?;
    }
    Ok(Launch::Primary(Instance {
        listener,
        path: path.to_path_buf(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under `/tmp`, not the long worktree `target/` path: `sun_path` is 104–108 bytes.
    fn scratch(tag: &str) -> PathBuf {
        let d = Path::new("/tmp").join(format!("cb-inst-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_second_launch_toggles_the_first() {
        let d = scratch("toggle");
        let sock = d.join("gui.sock");
        let Launch::Primary(first) = claim_at(&sock, our_uid()).unwrap() else {
            panic!("first launch must be primary");
        };
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&sock).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        }
        assert!(matches!(
            claim_at(&sock, our_uid()).unwrap(),
            Launch::Toggled
        ));
        assert!(first.wait_for_toggle().is_some());
        drop(first);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Another user's popup (simulated: we claim as a uid that isn't the listener's) is
    /// neither toggled nor replaced.
    #[test]
    fn another_users_popup_is_left_alone() {
        let d = scratch("foreign");
        let sock = d.join("gui.sock");
        let Launch::Primary(theirs) = claim_at(&sock, our_uid()).unwrap() else {
            panic!("first launch must be primary");
        };
        let not_us = our_uid().wrapping_add(1);
        let err = claim_at(&sock, not_us).err().unwrap();
        assert!(err.is::<clipborg_ipc::socket::ForeignSocket>(), "{err:#}");
        drop(theirs); // removes the socket file; leaves a dead one of "theirs" below
        drop(UnixListener::bind(&sock).unwrap());
        let err = claim_at(&sock, not_us).err().unwrap();
        assert!(err.to_string().contains("not you; refusing"), "{err}");
        assert!(sock.exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
