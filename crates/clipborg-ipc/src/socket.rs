//! Who may be at the other end of `clipborg.sock`, and where it may live.
//!
//! The daemon already refuses peers of another uid (`src/ipc.rs`). This is the other half:
//! a client — and a daemon probing for a running instance — must not trust a socket another
//! user owns. Two layers:
//!
//! 1. **The directory.** `$XDG_RUNTIME_DIR` (or the per-user data dir on macOS and on Linux
//!    without a runtime dir) is private to the user already. Only when there is neither does
//!    the socket fall back to the temp dir, and there it lives in `<temp>/clipborg-<uid>/`,
//!    which must be a real directory (not a symlink), owned by us, mode `0700`. The daemon
//!    creates it ([`ensure_socket_dir`]); clients only verify it ([`check_socket_dir`]).
//! 2. **The peer.** After connecting, the listener's uid ([`peer_uid`]) must be ours
//!    ([`is_trusted`]), whatever directory the socket is in — this is what stops a client
//!    sending an `insert` to another user's listener.

use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

/// The effective uid of this process.
pub fn our_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Whether a peer with uid `peer` may be talked to by a process running as `us`. Only the
/// same user: the socket carries the whole clipboard history and accepts inserts.
pub fn is_trusted(peer: u32, us: u32) -> bool {
    peer == us
}

/// The uid of the process at the other end of `stream`.
#[cfg(target_os = "linux")]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are live, correctly sized out-parameters for SO_PEERCRED.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.uid)
}

/// The uid of the process at the other end of `stream`.
#[cfg(target_os = "macos")]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: `uid` and `gid` are live out-parameters.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!(
    "clipborg-ipc: `peer_uid` (the socket owner check) is implemented for Linux \
     (SO_PEERCRED) and macOS (getpeereid) only; add this platform's peer-credential call \
     before building here"
);

/// A listener of another user answers on the socket. Neither a client nor the daemon may
/// use it, and the daemon must not remove it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignSocket {
    pub path: PathBuf,
    pub uid: u32,
}

impl std::fmt::Display for ForeignSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "clipborg socket {} is owned by uid {}, not you; refusing",
            self.path.display(),
            self.uid
        )
    }
}

impl std::error::Error for ForeignSocket {}

/// Fail with [`ForeignSocket`] unless the peer of `stream` (connected to `path`) is `us`.
/// A peer whose uid can't be read is refused too.
pub fn check_peer(stream: &UnixStream, path: &Path, us: u32) -> anyhow::Result<()> {
    let uid = peer_uid(stream).map_err(|e| {
        anyhow::anyhow!(
            "clipborg socket {}: can't identify its owner ({e}); refusing",
            path.display()
        )
    })?;
    if !is_trusted(uid, us) {
        return Err(ForeignSocket {
            path: path.to_path_buf(),
            uid,
        }
        .into());
    }
    Ok(())
}

/// The last-resort socket directory: `<temp>/clipborg-<uid>`.
pub fn fallback_dir_in(temp: &Path, uid: u32) -> PathBuf {
    temp.join(format!("clipborg-{uid}"))
}

/// Where the socket directory is, and whether it is the shared-temp fallback that needs
/// [`verify_private_dir`]. `runtime` is [`crate::runtime_dir`].
fn locate(runtime: Option<PathBuf>, temp: &Path, uid: u32) -> (PathBuf, bool) {
    match runtime {
        Some(dir) => (dir, false),
        None => (fallback_dir_in(temp, uid), true),
    }
}

/// The directory `clipborg.sock` (and the GUI's `clipborg-gui.sock`) lives in. See the
/// module docs. Path only: nothing is created or checked.
pub fn socket_dir() -> PathBuf {
    locate(crate::runtime_dir(), &std::env::temp_dir(), our_uid()).0
}

/// `dir` must be a real directory (not a symlink), owned by `uid`, mode exactly `0700`.
/// Anything else is an error naming the path; a missing directory is `NotFound`, so a client
/// reports "daemon not running" rather than a security error.
pub fn verify_private_dir(dir: &Path, uid: u32) -> io::Result<()> {
    let bad = |why: String| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "clipborg socket directory {} {why}; refusing to use it \
                 (remove it, or set XDG_RUNTIME_DIR)",
                dir.display()
            ),
        )
    };
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        return Err(bad("is a symlink".into()));
    }
    if !meta.is_dir() {
        return Err(bad("is not a directory".into()));
    }
    if meta.uid() != uid {
        return Err(bad(format!("is owned by uid {}, not {uid}", meta.uid())));
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode != 0o700 {
        return Err(bad(format!("has mode {mode:o}, not 700")));
    }
    Ok(())
}

/// Create `dir` as `0700` if it is missing — only the last component, so a missing temp
/// dir is an error rather than something we build — then [`verify_private_dir`] it. An
/// existing directory is never re-moded: if it isn't already right, someone else may have
/// made it.
pub fn create_private_dir(dir: &Path, uid: u32) -> io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {
            // The umask may have cleared bits of 0700 (never added any); set it exactly.
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    verify_private_dir(dir, uid)
}

/// The socket directory for a process about to bind in it (the daemon, the GUI's
/// single-instance socket): the fallback dir is created and verified; a runtime dir is
/// returned as is.
pub fn ensure_socket_dir() -> io::Result<PathBuf> {
    let uid = our_uid();
    let (dir, fallback) = locate(crate::runtime_dir(), &std::env::temp_dir(), uid);
    if fallback {
        create_private_dir(&dir, uid)?;
    }
    Ok(dir)
}

/// The socket directory for a client about to connect: the fallback dir is verified, never
/// created.
pub fn check_socket_dir() -> io::Result<PathBuf> {
    let uid = our_uid();
    let (dir, fallback) = locate(crate::runtime_dir(), &std::env::temp_dir(), uid);
    if fallback {
        verify_private_dir(&dir, uid)?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh scratch dir under the workspace's `target/`, not the shared temp dir.
    /// Short name: macOS `sun_path` is 104 bytes.
    fn scratch(tag: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/sock-test")
            .join(format!("{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn only_our_own_uid_is_trusted() {
        assert!(is_trusted(1000, 1000));
        assert!(!is_trusted(1001, 1000));
        assert!(!is_trusted(0, 1000), "not even root");
    }

    #[test]
    fn the_runtime_dir_wins_and_the_fallback_is_per_user() {
        let tmp = Path::new("/t");
        assert_eq!(
            locate(Some("/run/user/7".into()), tmp, 7),
            ("/run/user/7".into(), false)
        );
        assert_eq!(locate(None, tmp, 7), ("/t/clipborg-7".into(), true));
        assert_ne!(locate(None, tmp, 7).0, locate(None, tmp, 8).0);
    }

    #[test]
    fn a_fresh_fallback_dir_is_created_0700_and_passes() {
        let d = scratch("create").join("clipborg-x");
        create_private_dir(&d, our_uid()).unwrap();
        let mode = std::fs::metadata(&d).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o700, "{mode:o}");
        // idempotent
        create_private_dir(&d, our_uid()).unwrap();
    }

    #[test]
    fn a_missing_parent_is_not_built() {
        let d = scratch("noparent").join("missing/clipborg-x");
        assert_eq!(
            create_private_dir(&d, our_uid()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_wrong_mode_is_refused_and_left_alone() {
        let d = scratch("mode").join("clipborg-x");
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = create_private_dir(&d, our_uid()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        let msg = err.to_string();
        assert!(
            msg.contains("mode 755") && msg.contains(&*d.to_string_lossy()),
            "{msg}"
        );
        let mode = std::fs::metadata(&d).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "not re-moded");
    }

    #[test]
    fn a_symlink_is_refused_even_to_a_good_dir() {
        let base = scratch("link");
        let real = base.join("real");
        create_private_dir(&real, our_uid()).unwrap();
        let link = base.join("clipborg-x");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = verify_private_dir(&link, our_uid()).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
    }

    #[test]
    fn a_file_is_refused() {
        let f = scratch("file").join("clipborg-x");
        std::fs::write(&f, b"").unwrap();
        let err = verify_private_dir(&f, our_uid()).unwrap_err();
        assert!(err.to_string().contains("not a directory"), "{err}");
    }

    /// Another user's directory, simulated by expecting a uid that isn't the owner's.
    #[test]
    fn a_dir_owned_by_someone_else_is_refused() {
        let d = scratch("owner").join("clipborg-x");
        create_private_dir(&d, our_uid()).unwrap();
        let err = verify_private_dir(&d, our_uid().wrapping_add(1)).unwrap_err();
        assert!(err.to_string().contains("owned by uid"), "{err}");
    }

    #[test]
    fn a_missing_dir_reads_as_not_found() {
        let d = scratch("missing").join("clipborg-x");
        assert_eq!(
            verify_private_dir(&d, our_uid()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    /// A listener of "another user" (simulated: we check against a uid that isn't ours) is
    /// refused with a [`ForeignSocket`]; our own is accepted.
    #[test]
    fn check_peer_refuses_a_listener_of_another_uid() {
        let sock = Path::new("clipborg.sock");
        let (s, _other) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&s).unwrap(), our_uid());
        check_peer(&s, sock, our_uid()).unwrap();
        let err = check_peer(&s, sock, our_uid().wrapping_add(1)).unwrap_err();
        let foreign = err.downcast_ref::<ForeignSocket>().unwrap();
        assert_eq!(foreign.uid, our_uid());
        assert!(err.to_string().contains("not you; refusing"), "{err}");
    }
}
