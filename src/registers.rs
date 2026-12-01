use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::platform;

/// Display order for the register browser: unnamed first, then the numbered yank/delete
/// history, then named registers, then the two clipboard-backed registers.
const REGISTER_ORDER: &[&str] = &[
    "\"", "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "a", "b", "c", "d", "e", "f", "g", "h",
    "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z", "+",
    "*",
];

/// Single Lua round-trip: builds `{register -> content}` for every register we care about,
/// skipping empty ones, and returns it as JSON — avoids one `nvim --remote-expr` subprocess
/// per register (39 of them) in favor of one per running nvim instance.
const QUERY_LUA: &str = r#"luaeval('vim.json.encode((function() local regs={[["]],"0","1","2","3","4","5","6","7","8","9","a","b","c","d","e","f","g","h","i","j","k","l","m","n","o","p","q","r","s","t","u","v","w","x","y","z","+","*"} local out={} for _,r in ipairs(regs) do local ok,v=pcall(vim.fn.getreg,r) if ok and v and v~="" then out[r]=v end end return out end)())')"#;

/// Finds Neovim RPC server sockets for currently running instances. Neovim always creates one of
/// these by default (no `serverstart()` config needed); the filename is `nvim.<pid>.0` on every
/// platform, and only the directory it lands in differs — see [`platform::nvim_socket_dirs`].
fn discover_sockets() -> Vec<PathBuf> {
    let mut sockets: Vec<PathBuf> = platform::nvim_socket_dirs()
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flat_map(|read_dir| {
            read_dir
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("nvim.") && n.ends_with(".0"))
                })
                .collect::<Vec<_>>()
        })
        .collect();
    sockets.sort();
    sockets
}

/// Wall-clock budget for the whole query, across every socket tried. `nvim --remote-expr`
/// blocks the TUI event loop while it runs, so cap it well under the point a user would
/// notice a hang.
const BUDGET: Duration = Duration::from_millis(800);

/// One instance's registers, in display order.
fn query_socket(socket: &Path, timeout: Duration) -> Result<Vec<(String, String)>> {
    let mut cmd = Command::new("nvim");
    cmd.arg("--server")
        .arg(socket)
        .arg("--remote-expr")
        .arg(QUERY_LUA);
    let stdout = run_bounded(cmd, timeout)
        .with_context(|| format!("nvim --remote-expr on {}", socket.display()))?;
    let json = String::from_utf8_lossy(&stdout);
    let map: BTreeMap<String, String> =
        serde_json::from_str(json.trim()).context("parsing register JSON from nvim")?;

    Ok(REGISTER_ORDER
        .iter()
        .filter_map(|name| map.get(*name).map(|v| (name.to_string(), v.clone())))
        .collect())
}

/// Ask each socket in turn; the first that answers wins. A stale socket — nvim crashed and
/// left the file behind — just fails, and the next one is tried. Nothing answering is an
/// empty list, not an error: the register browser shows "no registers" rather than failing.
fn first_answer(
    sockets: &[PathBuf],
    mut query: impl FnMut(&Path) -> Result<Vec<(String, String)>>,
) -> Vec<(String, String)> {
    for socket in sockets {
        match query(socket) {
            Ok(regs) => return regs,
            Err(e) => tracing::debug!(error = %format!("{e:#}"), "nvim socket did not answer"),
        }
    }
    Vec::new()
}

/// Best-effort query of the live Neovim instances' registers, bounded by [`BUDGET`] in all.
pub fn query_live_registers_with_timeout() -> Vec<(String, String)> {
    let deadline = Instant::now() + BUDGET;
    first_answer(&discover_sockets(), |socket| {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("out of time");
        }
        query_socket(socket, left)
    })
}

/// Run `cmd` and return its stdout, killing it if it is still running after `timeout`.
///
/// Output is read on helper threads while the child runs, so a large register set cannot
/// fill the pipe and stall the child into a false timeout.
fn run_bounded(mut cmd: Command, timeout: Duration) -> Result<Vec<u8>> {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {:?} (is it on PATH?)", cmd.get_program()))?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as _));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as _));

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().context("waiting for child")? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait(); // reap it; the drain threads end when the pipes close
            bail!("timed out after {} ms", timeout.as_millis());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    if !status.success() {
        bail!("{status}: {}", String::from_utf8_lossy(&stderr).trim());
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Instant;

    fn regs(v: &str) -> Vec<(String, String)> {
        vec![("a".into(), v.into())]
    }

    /// A stale socket (nvim crashed, file left behind) sorts first as often as not; it must
    /// not hide the live instance behind it.
    #[test]
    fn a_dead_socket_falls_through_to_the_next() {
        let sockets: Vec<PathBuf> = ["nvim.1.0", "nvim.2.0", "nvim.3.0"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let mut asked = Vec::new();
        let got = first_answer(&sockets, |s: &Path| {
            asked.push(s.to_path_buf());
            if s == Path::new("nvim.1.0") {
                bail!("connection refused")
            }
            Ok(regs(&s.display().to_string()))
        });
        assert_eq!(got, regs("nvim.2.0"));
        assert_eq!(asked, sockets[..2]);
        assert!(first_answer(&[], |_: &Path| Ok(regs("x"))).is_empty());
        assert!(first_answer(&sockets, |_: &Path| bail!("all dead")).is_empty());
    }

    /// A hung `nvim --remote-expr` is killed at the deadline, not left running.
    #[test]
    fn a_hung_child_is_killed_at_the_deadline() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let start = Instant::now();
        let err = run_bounded(cmd, Duration::from_millis(200)).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_quick_child_returns_its_stdout() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf hello"]);
        assert_eq!(run_bounded(cmd, Duration::from_secs(5)).unwrap(), b"hello");
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo oops >&2; exit 3"]);
        let err = run_bounded(cmd, Duration::from_secs(5)).unwrap_err();
        assert!(err.to_string().contains("oops"), "{err}");
    }
}
