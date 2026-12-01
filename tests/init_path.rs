//! `clipborg init` must write the file the loader reads: `$CLIPBORG_CONFIG` when it is set,
//! not the platform default beside it.

use std::process::Command;

/// Scratch root, removed on drop so a failing assertion still cleans up.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn init_writes_where_clipborg_config_points() {
    let root = std::env::temp_dir().join(format!("cb-init-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _scratch = Scratch(root.clone());
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("elsewhere/clipborg.toml");
    let default = root.join("config/clipborg/config.toml");

    let run = || {
        Command::new(env!("CARGO_BIN_EXE_clipborg"))
            .arg("init")
            .env("CLIPBORG_CONFIG", &target)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .output()
            .unwrap()
    };
    let out = run();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(target.is_file(), "init did not write $CLIPBORG_CONFIG");
    assert!(!default.exists(), "init wrote the default path instead");

    // The clobber guard checks the same file.
    let again = run();
    assert!(!again.status.success());
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("already exists"),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
}
