//! `clipborg list | head -1` must exit quietly when the reader closes the pipe, not panic
//! with "failed printing to stdout: Broken pipe" (exit 101).

use std::io::{Read, Write};
use std::process::{Command, Stdio};

fn clipborg(root: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clipborg"));
    cmd.env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"));
    cmd
}

#[test]
fn list_into_closed_pipe_does_not_panic() {
    // Short path: XDG_RUNTIME_DIR holds a unix socket path.
    let root = std::env::temp_dir().join(format!("cb-bp-{}", std::process::id()));
    for d in ["run", "data", "config"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }

    // Enough output to overflow the pipe buffer, so the writer is still printing after the
    // reader has gone.
    let blob = "x".repeat(2000);
    for i in 0..300 {
        let mut child = clipborg(&root)
            .arg("insert")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "line {i} {blob}").unwrap();
        assert!(child.wait().unwrap().success(), "insert {i} failed");
    }

    let mut child = clipborg(&root)
        .args(["list", "--limit", "300"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Read a little, then close our end, like `head -1`.
    let mut out = child.stdout.take().unwrap();
    let mut buf = [0u8; 16];
    out.read_exact(&mut buf).unwrap();
    drop(out);

    let mut err = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    let status = child.wait().unwrap();
    let _ = std::fs::remove_dir_all(&root);

    assert!(!err.contains("panicked"), "panicked on closed pipe: {err}");
    assert_ne!(status.code(), Some(101), "exit 101 (panic) on closed pipe");
}
