use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

/// Display order for the register browser: unnamed first, then the numbered yank/delete
/// history, then named registers, then the two clipboard-backed registers.
const REGISTER_ORDER: &[&str] = &[
    "\"", "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "a", "b", "c", "d", "e", "f", "g",
    "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z",
    "+", "*",
];

/// Single Lua round-trip: builds `{register -> content}` for every register we care about,
/// skipping empty ones, and returns it as JSON — avoids one `nvim --remote-expr` subprocess
/// per register (39 of them) in favor of one per running nvim instance.
const QUERY_LUA: &str = r#"luaeval('vim.json.encode((function() local regs={[["]],"0","1","2","3","4","5","6","7","8","9","a","b","c","d","e","f","g","h","i","j","k","l","m","n","o","p","q","r","s","t","u","v","w","x","y","z","+","*"} local out={} for _,r in ipairs(regs) do local ok,v=pcall(vim.fn.getreg,r) if ok and v and v~="" then out[r]=v end end return out end)())')"#;

/// Finds Neovim RPC server sockets for currently running instances. Neovim always creates
/// one of these by default (no `serverstart()` config needed) at
/// `$XDG_RUNTIME_DIR/nvim.<pid>.0`.
fn discover_sockets() -> Vec<PathBuf> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(format!("/run/user/{}", current_uid())));
    let Ok(read_dir) = std::fs::read_dir(&runtime_dir) else {
        return Vec::new();
    };
    let mut sockets: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("nvim.") && n.ends_with(".0"))
        })
        .collect();
    sockets.sort();
    sockets
}

// Avoids a `libc` crate dependency just for getuid — read it from `/proc/self/status`
// instead (Linux-only, matches the rest of this project's target).
fn current_uid() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
        })
        .unwrap_or(0)
}

/// Queries the first live Neovim instance's registers. Returns an empty list (not an error)
/// if no Neovim instance is running — the register browser should just show "no registers"
/// rather than fail the whole TUI.
pub fn query_live_registers() -> Result<Vec<(String, String)>> {
    let sockets = discover_sockets();
    let Some(socket) = sockets.first() else {
        return Ok(Vec::new());
    };

    let output = Command::new("nvim")
        .arg("--server")
        .arg(socket)
        .arg("--remote-expr")
        .arg(QUERY_LUA)
        .output()
        .context("running `nvim --server ... --remote-expr` (is nvim on PATH?)")?;
    if !output.status.success() {
        bail!(
            "nvim --remote-expr failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let json = String::from_utf8_lossy(&output.stdout);
    let map: BTreeMap<String, String> =
        serde_json::from_str(json.trim()).context("parsing register JSON from nvim")?;

    Ok(REGISTER_ORDER
        .iter()
        .filter_map(|name| map.get(*name).map(|v| (name.to_string(), v.clone())))
        .collect())
}

/// Best-effort query with a hard wall-clock budget — `nvim --remote-expr` blocks the TUI
/// event loop while it runs, so cap it well under the point a user would notice a hang.
pub fn query_live_registers_with_timeout() -> Vec<(String, String)> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(query_live_registers());
    });
    match rx.recv_timeout(Duration::from_millis(800)) {
        Ok(Ok(regs)) => regs,
        _ => Vec::new(),
    }
}
