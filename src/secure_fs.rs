//! Private-by-default filesystem helpers for everything that touches clipboard content.
//!
//! Every path clipborg writes carries what the user copied: the database, the captured
//! images beside it, and the temp file an edit round-trips through. None of that is
//! anyone else's business, and none of it was protected — `create_dir_all` and
//! `File::create` take the process umask, which is `0755`/`0644` on a stock Linux install,
//! so every local user could read the whole clipboard history.
//!
//! The rule here is that the umask is the user's business and these files are clipborg's.
//! Modes are set explicitly, not requested-and-hoped-for.
//!
//! Unix only, like the rest of clipborg (`src/ipc.rs` binds a `UnixListener`
//! unconditionally). macOS is covered by the same code, not a parallel implementation.

use anyhow::{Context, Result};
use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// `rwx------`. Directories need the execute bit to be traversable at all.
pub const DIR_MODE: u32 = 0o700;
/// `rw-------`.
pub const FILE_MODE: u32 = 0o600;

/// Create `path` and its missing parents, then make sure `path` itself is `0700`.
///
/// The chmod is unconditional rather than create-only: everyone already running clipborg
/// has a `0755` data directory, and a fix that only applies to fresh installs leaves every
/// existing user exactly as exposed as before.
///
/// Only the leaf is tightened. Intermediate parents are `~/.local/share` and friends —
/// shared XDG directories that clipborg does not own and must not re-mode.
///
/// For directories that are clipborg's whatever the config says (its own subdirectories).
/// A directory the user configured goes through [`ensure_data_dir`] instead.
pub fn create_dir_private(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    tighten_dir(path)
}

/// Make sure a configured data directory (the database's parent, the image directory)
/// exists, tightening it only where clipborg owns it. Returns whether it does — the caller
/// may sweep the files inside ([`tighten_files_in`]) only then.
///
/// clipborg owns a directory it creates here, and anything under `default_root` (its own
/// data directory, where the defaults live). Anything else already existed and was chosen
/// by the user — `db_path = "~/clip.db"` names `$HOME`, `image_dir = "~/Pictures"` a photo
/// library, `/tmp/clip.db` a directory we may not even be able to chmod. Those are left as
/// they are, with a warning if other users can read them.
pub fn ensure_data_dir(path: &Path, default_root: Option<&Path>) -> Result<bool> {
    // Lexically normalised first: `<root>/../..` starts with `<root>` component by
    // component, and names a directory clipborg doesn't own.
    let is_default = default_root.is_some_and(|root| normalise(path).starts_with(normalise(root)));
    if is_default || !path.exists() {
        create_dir_private(path)?;
        return Ok(true);
    }
    let mode = fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions()
        .mode();
    if let Some(exposure) = exposure(mode) {
        tracing::warn!(
            dir = %path.display(),
            mode = format!("{:o}", mode & 0o777),
            "clipboard data directory {exposure}; clipborg leaves the modes \
             of a directory it did not create alone — chmod it 700 or point clipborg elsewhere"
        );
    }
    Ok(false)
}

/// What a directory's group/other bits let other users do with it, worst first, or `None`
/// when they can do nothing. "Readable" was said for all of them, but a 710 `$HOME` only lets
/// the group pass through to names it already knows; it can't list anything.
fn exposure(mode: u32) -> Option<&'static str> {
    if mode & 0o022 != 0 {
        Some("is writable by other users")
    } else if mode & 0o044 != 0 {
        Some("can be listed by other users")
    } else if mode & 0o011 != 0 {
        Some("can be entered by other users (not listed: they need a file's name)")
    } else {
        None
    }
}

/// Resolve `.` and `..` by text alone. Not `canonicalize`: that needs the path to exist
/// (the data dir often doesn't yet) and follows symlinks, which would make a link from
/// inside the data dir to `~/Pictures` count as clipborg's own. A `..` at the root stays
/// at the root; a leading `..` in a relative path is kept.
fn normalise(path: &Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            other => out.push(other),
        }
    }
    out
}

/// Set `path` to `0700` if it exists. Missing path is not an error — callers use this to
/// tighten something that may or may not have been created yet.
pub fn tighten_dir(path: &Path) -> Result<()> {
    set_mode(path, DIR_MODE)
}

/// Set `path` to `0600` if it exists. Missing path is not an error.
pub fn tighten_file(path: &Path) -> Result<()> {
    set_mode(path, FILE_MODE)
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    match fs::metadata(path) {
        Ok(meta) => {
            if meta.permissions().mode() & 0o777 == mode {
                return Ok(()); // already right; skip the syscall and the ctime bump
            }
            fs::set_permissions(path, fs::Permissions::from_mode(mode))
                .with_context(|| format!("setting mode {mode:o} on {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("stat {}", path.display())),
    }
}

/// Tighten every regular file directly inside `dir` to `0600`.
///
/// For an upgrade: the directory itself going to `0700` already stops another user
/// traversing into it, but files that predate this change are still `0644` and would stay
/// that way if the directory were ever loosened again, or copied, or backed up. Cheap
/// here — image retention defaults to ten entries — so there is no reason to leave them.
///
/// A file that cannot be re-moded (someone else's, on a weird filesystem) is skipped
/// rather than aborting startup over it.
pub fn tighten_files_in(dir: &Path) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = tighten_file(&entry.path());
        }
    }
    Ok(())
}

/// Write `contents` to `path` with mode `0600` from the moment it exists.
///
/// `fs::write` followed by a chmod would leave a window in which the file is readable —
/// short, but a clipboard manager writes on every capture, so "short" happens thousands of
/// times a day. `OpenOptions::mode` is applied by `open(2)` itself, so there is no window.
///
/// `mode` only applies to a file this call creates. An existing file keeps its own
/// permissions, so tighten it too rather than trusting whatever put it there.
pub fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;

    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(contents)
        .with_context(|| format!("writing {}", path.display()))?;
    drop(f);
    tighten_file(path)
}

/// Create a new file at `path` with mode `0600`, failing if anything is already there.
///
/// For temp files in a world-writable directory, where the danger is not permissions but
/// *whose* file you end up writing to: `O_EXCL` means a symlink an attacker planted at the
/// predictable name is an error rather than a redirect into a file they can read.
pub fn create_new_private(path: &Path) -> Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn exposure_names_what_others_can_do() {
        assert_eq!(exposure(0o700), None);
        assert_eq!(
            exposure(0o710),
            Some("can be entered by other users (not listed: they need a file's name)")
        );
        assert_eq!(exposure(0o750), Some("can be listed by other users"));
        assert_eq!(exposure(0o755), Some("can be listed by other users"));
        assert_eq!(exposure(0o775), Some("is writable by other users"));
    }

    fn scratch() -> std::path::PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "clipborg-perm-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn created_dir_is_private() {
        let dir = scratch().join("nested/data");
        create_dir_private(&dir).unwrap();
        assert_eq!(mode_of(&dir), DIR_MODE);
    }

    #[test]
    fn existing_world_readable_dir_is_tightened() {
        // The case that matters: everyone already running clipborg has one of these.
        let dir = scratch().join("data");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        create_dir_private(&dir).unwrap();
        assert_eq!(mode_of(&dir), DIR_MODE);
    }

    #[test]
    fn a_missing_configured_dir_is_created_private() {
        let root = scratch().join("default");
        let dir = scratch().join("mine/clips");
        assert!(ensure_data_dir(&dir, Some(&root)).unwrap());
        assert_eq!(mode_of(&dir), DIR_MODE);
    }

    #[test]
    fn an_existing_default_dir_is_tightened() {
        let root = scratch().join("default");
        let dir = root.join("images");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_data_dir(&dir, Some(&root)).unwrap());
        assert_eq!(mode_of(&dir), DIR_MODE);
    }

    /// `<data_dir>/../..` starts with the data dir as text, and names a directory above it.
    #[test]
    fn a_path_climbing_out_of_the_default_root_is_not_default() {
        let base = scratch();
        let outside = base.join("x");
        let root = outside.join("y/default");
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!ensure_data_dir(&root.join("../.."), Some(&root)).unwrap());
        assert_eq!(mode_of(&outside), 0o755);
        // a `..` that stays inside still counts
        assert!(ensure_data_dir(&root.join("images/../db"), Some(&root)).unwrap());
    }

    #[test]
    fn normalise_resolves_dots_lexically() {
        assert_eq!(
            normalise(Path::new("/a/./b/../c/")),
            std::path::PathBuf::from("/a/c")
        );
        assert_eq!(
            normalise(Path::new("/a/../../b")),
            std::path::PathBuf::from("/b")
        );
        assert_eq!(
            normalise(Path::new("a/../../b")),
            std::path::PathBuf::from("../b")
        );
    }

    /// `image_dir = "~/Pictures"` or `db_path = "~/clip.db"`: the directory is the user's,
    /// not clipborg's. Re-moding it (or every photo in it) is not ours to do.
    #[test]
    fn an_existing_configured_dir_is_left_alone() {
        let root = scratch().join("default");
        let dir = scratch().join("Pictures");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let photo = dir.join("photo.jpg");
        fs::write(&photo, b"x").unwrap();
        fs::set_permissions(&photo, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!ensure_data_dir(&dir, Some(&root)).unwrap());
        assert_eq!(mode_of(&dir), 0o755);
        assert_eq!(mode_of(&photo), 0o644);
        // with no default root known at all, the same holds
        assert!(!ensure_data_dir(&dir, None).unwrap());
        assert_eq!(mode_of(&dir), 0o755);
    }

    #[test]
    fn write_private_never_exposes_the_file() {
        let path = scratch().join("clip.png");
        write_private(&path, b"bytes").unwrap();
        assert_eq!(mode_of(&path), FILE_MODE);
        assert_eq!(fs::read(&path).unwrap(), b"bytes");
    }

    #[test]
    fn write_private_tightens_a_file_it_did_not_create() {
        let path = scratch().join("clip.png");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"new").unwrap();
        assert_eq!(mode_of(&path), FILE_MODE);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn tighten_files_in_sweeps_an_upgraded_image_dir() {
        let dir = scratch();
        for name in ["a.png", "b.png"] {
            let path = dir.join(name);
            fs::write(&path, b"x").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let sub = dir.join("sub");
        fs::create_dir(&sub).unwrap();
        tighten_files_in(&dir).unwrap();
        assert_eq!(mode_of(&dir.join("a.png")), FILE_MODE);
        assert_eq!(mode_of(&dir.join("b.png")), FILE_MODE);
        // Directories are not files; the sweep leaves them to tighten_dir.
        assert!(fs::metadata(&sub).unwrap().is_dir());
    }

    #[test]
    fn tighten_is_quiet_about_a_missing_path() {
        let path = scratch().join("never-existed");
        tighten_file(&path).unwrap();
        tighten_dir(&path).unwrap();
    }

    #[test]
    fn create_new_private_refuses_an_existing_path() {
        let path = scratch().join("taken");
        fs::write(&path, b"someone else's").unwrap();
        assert!(create_new_private(&path).is_err());
    }
}
