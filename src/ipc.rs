//! Unix domain socket control plane for the running daemon: newline-delimited
//! JSON requests/responses at `$XDG_RUNTIME_DIR/clipborg.sock`, plus a
//! `subscribe` op that turns a connection into a one-way "something changed"
//! push feed. Lets a UI (quickshell) avoid spawning a `clipborg` process per
//! query and avoid polling for new captures.
//!
//! The socket is mode 0600 and every connection's peer uid is checked against the
//! daemon's own: only the user who runs the daemon can talk to it. The reverse holds too
//! (`clipborg_ipc::socket`): clients refuse a listener of another uid, the startup probe
//! won't mistake another user's listener for "already running", and without any runtime
//! dir the socket sits in a private `<temp>/clipborg-<uid>/`, never the shared temp dir.
//!
//! Each request opens its own short-lived `rusqlite::Connection` (WAL +
//! busy_timeout already make concurrent opens safe — this mirrors how the
//! CLI already talks to the db, just without the process-spawn cost). Not a
//! replacement for the CLI: `clipborg delete`/`pin`/etc. run standalone
//! still work, they just don't trigger the push notification since they
//! don't go through this server.
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use tracing::{debug, warn};

// Request shapes live in `clipborg-ipc` so clients serialize exactly what this decodes.
use clipborg_ipc::socket::{ForeignSocket, is_trusted, peer_uid};
use clipborg_ipc::{
    DeleteReq, EntryReq, FetchReq, InsertReq, ListReq, LlmReq, MetaEditReq, MetaRefetchReq,
    MetaRefetchResp, MetaRefetchResult,
};

use crate::config::Config;
use crate::db::{self, DeleteFilter, ListFilter};

/// Fan-out signal for "the db changed, you may want to requery." Carries no
/// payload — subscribers just get woken up and re-list.
#[derive(Clone)]
pub struct Subscribers(Arc<Mutex<Vec<mpsc::Sender<()>>>>);

impl Subscribers {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    fn register(&self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        self.lock().push(tx);
        rx
    }

    pub fn notify_all(&self) {
        let mut subs = self.lock();
        subs.retain(|tx| tx.send(()).is_ok());
    }

    /// A list of senders can't be left half-updated, so a thread that panicked holding the
    /// lock leaves nothing to distrust; ignoring the poison keeps one bad connection from
    /// taking every later capture notification (and the capture loop) down with it.
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<mpsc::Sender<()>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Default for Subscribers {
    fn default() -> Self {
        Self::new()
    }
}

/// Another daemon answers on the socket. The caller must not start a second capture loop.
#[derive(Debug)]
pub struct AlreadyRunning(pub PathBuf);

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a clipborg daemon is already running (it answers on {})",
            self.0.display()
        )
    }
}

impl std::error::Error for AlreadyRunning {}

/// Claim the socket at [`clipborg_ipc::socket_path`] — the one definition of where it is,
/// shared with every client. Without a runtime dir its directory is the
/// per-user `<temp>/clipborg-<uid>/`, created here and verified (ours, 0700, not a
/// symlink) — anything else is an error naming the path. See [`bind_at`].
pub fn bind() -> Result<UnixListener> {
    let dir = clipborg_ipc::socket::ensure_socket_dir().map_err(UnsafeSocketDir)?;
    let path = dir.join("clipborg.sock");
    let listener = bind_at(&path)?;
    unlink_on_exit_signals(&path);
    Ok(listener)
}

/// The socket path for [`on_exit_signal`], leaked once: a signal handler may not allocate.
static SOCKET_TO_UNLINK: std::sync::atomic::AtomicPtr<libc::c_char> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Remove the socket when SIGTERM, SIGINT or SIGHUP ends the daemon (`systemctl stop`, `kill`,
/// Ctrl-C), then die of that signal as before, so a supervisor sees the same exit. The next
/// start would reclaim a stale socket anyway; this just doesn't leave one lying around.
fn unlink_on_exit_signals(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    SOCKET_TO_UNLINK.store(c.into_raw(), Ordering::SeqCst);
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: `action` is zeroed plain data with only the handler and mask set; the
        // handler calls only async-signal-safe functions (unlink, signal, raise).
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction =
                on_exit_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

extern "C" fn on_exit_signal(sig: libc::c_int) {
    let path = SOCKET_TO_UNLINK.swap(std::ptr::null_mut(), Ordering::SeqCst);
    // SAFETY: `path` is null or the leaked CString from `unlink_on_exit_signals`; unlink,
    // signal and raise are async-signal-safe. Restoring the default action and re-raising
    // ends the process with the signal's own status.
    unsafe {
        if !path.is_null() {
            libc::unlink(path);
        }
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// The per-user fallback socket directory exists but isn't ours, isn't 0700, or is a
/// symlink (or couldn't be created). The message names the path.
#[derive(Debug)]
pub struct UnsafeSocketDir(pub std::io::Error);

impl std::fmt::Display for UnsafeSocketDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for UnsafeSocketDir {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// Bind failures the daemon must stop on rather than run on without its socket: another
/// daemon of ours already answers ([`AlreadyRunning`]), another user holds the socket
/// ([`ForeignSocket`]), or its directory is unsafe ([`UnsafeSocketDir`]). In the last two a
/// daemon running on would leave every client facing someone else's socket.
pub fn refuses_start(e: &anyhow::Error) -> bool {
    e.is::<AlreadyRunning>() || e.is::<ForeignSocket>() || e.is::<UnsafeSocketDir>()
}

/// Bind the ipc socket at `path`. If our own daemon already answers there this fails with
/// [`AlreadyRunning`]; if another user's listener answers, or the socket file is another
/// user's, it fails with [`ForeignSocket`]. Either way the socket is left alone; only our
/// own socket nobody answers on (a crashed daemon's) is removed first.
///
/// Two daemons started in the same instant can both see no answer; the check only rules out
/// the case that matters in practice, a second start while one is running.
pub fn bind_at(path: &Path) -> Result<UnixListener> {
    bind_as(path, clipborg_ipc::socket::our_uid())
}

/// [`bind_at`], as uid `us` — lets a test stand in for another user's socket.
fn bind_as(path: &Path, us: u32) -> Result<UnixListener> {
    if let Ok(probe) = UnixStream::connect(path) {
        clipborg_ipc::socket::check_peer(&probe, path, us)?;
        return Err(AlreadyRunning(path.to_path_buf()).into());
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.uid() != us => {
            return Err(ForeignSocket {
                path: path.to_path_buf(),
                uid: meta.uid(),
            }
            .into());
        }
        // a stale socket from a crashed daemon
        Ok(_) => std::fs::remove_file(path)
            .with_context(|| format!("removing stale ipc socket {}", path.display()))?,
        Err(_) => {}
    }
    let listener = UnixListener::bind(path)
        .with_context(|| format!("binding ipc socket at {}", path.display()))?;
    // Not left to the umask or to the directory being 0700: `XDG_RUNTIME_DIR` is whatever
    // the environment says, and on macOS the socket sits beside the data. `serve` also checks
    // every peer's uid, which covers the instant between bind and chmod.
    crate::secure_fs::tighten_file(path)?;
    debug!(path = %path.display(), "ipc socket listening");
    Ok(listener)
}

/// Only this daemon's own user may talk to it: the socket serves the whole clipboard
/// history and runs actions.
fn peer_is_us(stream: &UnixStream) -> bool {
    let us = clipborg_ipc::socket::our_uid();
    match peer_uid(stream) {
        Ok(uid) if is_trusted(uid, us) => true,
        Ok(uid) => {
            warn!(uid, "ipc: refused a connection from another user");
            false
        }
        Err(e) => {
            warn!("ipc: refused a connection whose peer can't be identified: {e}");
            false
        }
    }
}

/// Serve on a listener from [`bind`] forever. Meant to run on its own thread.
pub fn serve(listener: UnixListener, db_path: &Path, config: &Config, subs: Subscribers) {
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        if !peer_is_us(&stream) {
            continue;
        }
        let db_path = db_path.to_path_buf();
        let config = config.clone();
        let subs = subs.clone();
        std::thread::spawn(move || handle_conn(stream, &db_path, &config, &subs));
    }
}

/// The floor of [`max_request_bytes`]. Without a cap one endless line would grow the read
/// buffer until the daemon runs out of memory.
const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// The ceiling of [`max_request_bytes`]. Every connection gets its own thread and buffer,
/// so a cap that follows an enormous `max_text_bytes` is no cap at all.
const REQUEST_BYTES_CEILING: usize = 64 * 1024 * 1024;

/// The longest request line the daemon reads. Requests are small JSON objects except
/// `insert`, which carries one clip of up to `max_text_bytes`. JSON escaping can grow that
/// up to six times (`\u001f` for one control byte), so the cap follows the setting rather
/// than refusing a clip the daemon would store — between [`MAX_REQUEST_BYTES`] and
/// [`REQUEST_BYTES_CEILING`].
fn max_request_bytes(config: &Config) -> usize {
    config
        .storage
        .max_text_bytes
        .saturating_mul(6)
        .saturating_add(64 * 1024)
        .clamp(MAX_REQUEST_BYTES, REQUEST_BYTES_CEILING)
}

enum Request {
    Line(String),
    TooLong,
    Eof,
}

/// Read one newline-terminated request of at most `max` bytes, without the line ending.
/// `buf` is reused across calls.
fn read_request(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Request> {
    use std::io::Read;
    buf.clear();
    let n = reader.take(max as u64 + 1).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(Request::Eof);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    if buf.len() > max {
        return Ok(Request::TooLong);
    }
    String::from_utf8(std::mem::take(buf))
        .map(Request::Line)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// One thread per connection, for the life of the connection. Clients are the user's own
/// front-ends (the peer uid is checked), a handful at a time, so there is no pool.
fn handle_conn(mut stream: UnixStream, db_path: &Path, config: &Config, subs: &Subscribers) {
    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    let mut buf = Vec::new();
    let max = max_request_bytes(config);
    loop {
        let line = match read_request(&mut reader, &mut buf, max) {
            Ok(Request::Line(line)) => line,
            Ok(Request::Eof) | Err(_) => break,
            Ok(Request::TooLong) => {
                // The rest of the line is still unread, so there is no next request to
                // find: answer, then close.
                let msg = format!("request too long (over {max} bytes)");
                let _ = write_line(&mut stream, &json!({"error": msg}));
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = write_line(&mut stream, &json!({"error": e.to_string()}));
                continue;
            }
        };
        let op = req.get("op").and_then(|v| v.as_str()).unwrap_or("");

        if op == "subscribe" {
            if write_line(&mut stream, &json!({"ok": true})).is_err() {
                return;
            }
            let rx = subs.register();
            for () in rx {
                if write_line(&mut stream, &json!({"event": "changed"})).is_err() {
                    return;
                }
            }
            return;
        }

        // The one op whose answer is more than one line. It stays out of
        // `handle_op` for that reason: that function's contract is a single
        // response Value, and a stream isn't one.
        if op == "llm_stream" {
            if stream_llm(&mut stream, &req, db_path, config, subs).is_err() {
                return;
            }
            continue;
        }

        let (resp, changed) = handle_op(op, &req, db_path, config);
        if changed {
            subs.notify_all();
        }
        if write_line(&mut stream, &resp).is_err() {
            return;
        }
    }
}

/// Run a prompt and write the completion out as it arrives:
/// `{"event":"delta","text":"…"}` lines, then exactly one `{"event":"done"}`.
///
/// The `done` frame is unconditional — it is emitted after an error too. A client
/// keeps this request at the head of its queue for the whole stream (the replies
/// are no longer one-per-request), so a stream that could end without `done`
/// would wedge that queue forever.
///
/// Returns `Err` only when the socket itself is gone, which ends the connection.
fn stream_llm(
    stream: &mut UnixStream,
    req: &Value,
    db_path: &Path,
    config: &Config,
    subs: &Subscribers,
) -> std::io::Result<()> {
    let mut done = json!({"event": "done"});

    // Everything up to the first token can still fail as one plain error frame.
    let prepared = (|| -> Result<(db::Entry, crate::llm::Prompt, crate::llm::Backend, String)> {
        let r: LlmReq = serde_json::from_value(req.clone())?;
        let (Some(id), Some(prompt_id)) = (r.id, r.prompt) else {
            anyhow::bail!("missing id/prompt");
        };
        let conn = db::open(db_path)?;
        let entry = db::get(&conn, id)?;
        let prompt = config.llm.prompt(&prompt_id)?.clone();
        let backend =
            config
                .llm
                .effective_backend(&prompt, r.harness.as_deref(), r.api.as_deref())?;
        // A harness pinned to tmux or foreground has nothing to stream. Say so
        // rather than silently running it as a capture.
        if let crate::llm::Backend::Harness(_) = &backend
            && config.llm.effective_mode(&prompt, None) != crate::llm::LlmMode::Capture
        {
            anyhow::bail!(
                "prompt {} does not run in capture mode; use the `llm` op",
                prompt.id
            );
        }
        let composed = crate::llm::compose_for(&prompt, &entry)?;
        Ok((entry, prompt, backend, composed))
    })();

    let (_entry, prompt, backend, composed) = match prepared {
        Ok(v) => v,
        Err(e) => {
            write_line(
                stream,
                &json!({"event": "error", "message": format!("{e:#}")}),
            )?;
            return write_line(stream, &done);
        }
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let timeout = std::time::Duration::from_secs(config.llm.timeout_secs);
    let rx = match backend {
        crate::llm::Backend::Api(target) => crate::llm::api::run_prompt_streaming(
            target,
            composed,
            config.llm.api_timeouts(),
            cancel.clone(),
        ),
        crate::llm::Backend::Harness(harness) => crate::llm::run_harness_streaming(
            harness,
            composed,
            timeout,
            config.llm.max_output_bytes,
            cancel.clone(),
        ),
    };

    let (buf, failure) = relay_deltas(stream, &rx, &cancel)?;

    if let Some(msg) = failure {
        write_line(stream, &json!({"event": "error", "message": msg}))?;
        return write_line(stream, &done);
    }

    // Same routing a capture-mode harness has always had, so `copy_result` /
    // `insert_result` mean the same thing over IPC as anywhere else.
    let text = buf.trim();
    if !text.is_empty() {
        match db::open(db_path).and_then(|conn| {
            crate::llm::route_result(
                &conn,
                config,
                text,
                config.llm.effective_insert(&prompt),
                config.llm.effective_copy(&prompt),
            )
        }) {
            Ok(outcome) => {
                if outcome.entry_id.is_some() {
                    subs.notify_all();
                }
                done["entry_id"] = json!(outcome.entry_id);
                done["copied"] = json!(outcome.copied);
            }
            Err(e) => {
                write_line(
                    stream,
                    &json!({"event": "error", "message": format!("{e:#}")}),
                )?;
            }
        }
    }
    write_line(stream, &done)
}

/// Sets the run's cancel flag when dropped, so every way out of [`relay_deltas`] (a failed
/// write, a hung-up client) stops the harness or the HTTP stream. After a normal finish the
/// producer is already done and the flag is moot.
struct CancelOnDrop<'a>(&'a AtomicBool);

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// How often a stream that has nothing to write checks whether its client is still there.
const HANGUP_POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// Write each text delta to the client as it arrives. Returns the whole text and the
/// producer's error, if it sent one; `Err` only when the client is gone, which cancels the
/// run.
///
/// A harness sends nothing until it exits, and a model can think for a long time before its
/// first token, so a failed write alone would notice a disconnect only at the very end, after
/// the tokens were spent. The wait therefore also polls the socket for a hang-up.
fn relay_deltas(
    stream: &mut UnixStream,
    rx: &mpsc::Receiver<crate::llm::api::Delta>,
    cancel: &AtomicBool,
) -> std::io::Result<(String, Option<String>)> {
    use crate::llm::api::Delta;
    let _cancel = CancelOnDrop(cancel);
    let mut buf = String::new();
    loop {
        match rx.recv_timeout(HANGUP_POLL) {
            Ok(Delta::Text(text)) => {
                write_line(stream, &json!({"event": "delta", "text": text}))?;
                buf.push_str(&text);
            }
            Ok(Delta::Done) | Err(mpsc::RecvTimeoutError::Disconnected) => return Ok((buf, None)),
            Ok(Delta::Error(msg)) => return Ok((buf, Some(msg))),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if peer_hung_up(stream) {
                    return Err(std::io::ErrorKind::BrokenPipe.into());
                }
            }
        }
    }
}

/// Whether the client closed its end. `POLLHUP` only, not end-of-input: a client that is
/// done *sending* (`shutdown(SHUT_WR)`, as `socat` does at the end of its stdin) is still
/// reading the answer.
///
/// `events` asks for `POLLOUT`, not nothing. Linux reports `POLLHUP` whatever `events` asks
/// for, but macOS reports nothing at all for a closed AF_UNIX peer unless an event is
/// requested. Asking for `POLLIN` doesn't work either: macOS then sets `POLLHUP` for a peer
/// that only shut down its write half, which is exactly the client to keep. With `POLLOUT`,
/// a half-closed peer stays writable (`POLLOUT`) and a gone one is `POLLHUP`, on both.
fn peer_hung_up(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut pfd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: one live pollfd, count 1, zero timeout.
    let n = unsafe { libc::poll(&mut pfd, 1, 0) };
    n > 0 && pfd.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

fn write_line(stream: &mut UnixStream, v: &Value) -> std::io::Result<()> {
    let mut s = serde_json::to_string(v).unwrap_or_else(|_| "{}".into());
    s.push('\n');
    stream.write_all(s.as_bytes())
}

/// Returns (response, whether-a-subscriber-notification-is-warranted).
fn handle_op(op: &str, req: &Value, db_path: &Path, config: &Config) -> (Value, bool) {
    let conn = match db::open(db_path) {
        Ok(c) => c,
        Err(e) => return (json!({"error": e.to_string()}), false),
    };

    match op {
        // What clipborg can *do*, for a front-end that can't read config.toml. The quickshell
        // dialog calls this once at startup and hides the affordances it gets back as off.
        //
        // Deliberately global-only: no `[tui]` key is served here. The dialog draws its own
        // UI from its own QML — the terminal's tab bar and glyph table are none of its
        // business, and serving them would only invite the two to drift into each other.
        "config" => (
            json!({
                "features": config.features,
                "capture": {
                    "text": config.capture.text,
                    "images": config.capture.images,
                    "files": config.capture.files,
                },
                "theme": config.theme,
                // How the daemon's terminal-mode actions open a terminal. Served so a GUI's
                // `:term` / `:gedit` open the same one — not presentation, so it belongs here.
                "terminal": config.terminal,
                // The `[remote]` modes only: both GUIs must obey the same switch. Host lists
                // and limits are applied by the daemon itself (`fetch`) and stay private.
                "remote": {
                    "preview_images": config.remote.preview_images,
                    "page_thumbnails": config.remote.page_thumbnails,
                    "media": config.remote.media,
                    "metadata": config.remote.metadata,
                },
            }),
            false,
        ),
        "list" => {
            let r: ListReq = match serde_json::from_value(req.clone()) {
                Ok(r) => r,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            let filter = ListFilter {
                query: r.query.filter(|s| !s.trim().is_empty()),
                app: r.app,
                category: r.category,
                kind: r.kind,
                pin_mode: r.pin_mode,
                expiring_before: r.expiring_before,
                older_than_secs: None,
                limit: r.limit.or(Some(100)),
                group_by: r.group_by,
                sort: r.sort,
                tag: r.tag,
                subcategory: r.subcategory,
            };
            match db::list(&conn, &filter) {
                Ok(mut entries) => {
                    for e in &mut entries {
                        e.content = None; // keep list payloads light, like `clipborg list --json`
                    }
                    (json!({"entries": entries}), false)
                }
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        "get" => {
            let r: EntryReq = serde_json::from_value(req.clone()).unwrap_or_default();
            let Some(id) = r.id else {
                return (json!({"error": "missing id"}), false);
            };
            match db::get(&conn, id) {
                Ok(e) => (json!({"entry": e}), false),
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        "actions" => {
            let r: EntryReq = serde_json::from_value(req.clone()).unwrap_or_default();
            let Some(id) = r.id else {
                return (json!({"error": "missing id"}), false);
            };
            match db::get(&conn, id) {
                Ok(e) => {
                    let acts = config.actions_for(&e);
                    let out: Vec<Value> = acts
                        .iter()
                        .map(|a| json!({"id": a.id, "label": a.label}))
                        .collect();
                    (json!({"actions": out}), false)
                }
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        "act" => {
            let r: EntryReq = serde_json::from_value(req.clone()).unwrap_or_default();
            let (Some(id), Some(action_id)) = (r.id, r.action) else {
                return (json!({"error": "missing id/action"}), false);
            };
            let entry = match db::get(&conn, id) {
                Ok(e) => e,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            let action = match config.action_for(&entry, &action_id) {
                Ok(a) => a,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            match crate::actions::run(&action, &entry, config.terminal.as_deref()) {
                Ok(()) => {
                    let _ = db::touch(&conn, id);
                    (json!({"ok": true}), true)
                }
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        "copy" => {
            let r: EntryReq = serde_json::from_value(req.clone()).unwrap_or_default();
            let Some(id) = r.id else {
                return (json!({"error": "missing id"}), false);
            };
            let entry = match db::get(&conn, id) {
                Ok(e) => e,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            match crate::copyback::copy(&entry) {
                Ok(()) => {
                    let _ = db::touch(&conn, id);
                    (json!({"ok": true}), true)
                }
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        "pin" => {
            if !config.features.pinning {
                return (json!({"error": "pinning is disabled"}), false);
            }
            let r: EntryReq = serde_json::from_value(req.clone()).unwrap_or_default();
            let (Some(id), Some(mode_str)) = (r.id, r.pin_mode) else {
                return (json!({"error": "missing id/pin_mode"}), false);
            };
            let mode = match mode_str.parse::<db::PinMode>() {
                Ok(m) => m,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            match db::set_pin_mode(&conn, id, mode, r.expires_at) {
                Ok(()) => (json!({"ok": true}), true),
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        "delete" => {
            let r: DeleteReq = match serde_json::from_value(req.clone()) {
                Ok(r) => r,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            // Blank filters are no filters (the "all" tab sends `category: ""`);
            // `delete_candidates` then refuses them without `all`.
            let blank = |s: &String| s.trim().is_empty();
            let filter = DeleteFilter {
                ids: r.ids,
                list: ListFilter {
                    app: r.app,
                    category: r.category.filter(|s| !blank(s)),
                    kind: r.kind,
                    pin_mode: r.pin_mode,
                    expiring_before: r.expiring_before,
                    query: r.query.filter(|s| !blank(s)),
                    ..Default::default()
                },
                pattern: r.pattern.filter(|p| !p.is_empty()),
                all: r.all,
                include_pinned: r.include_pinned,
            };
            let victims = match db::delete_candidates(&conn, &filter) {
                Ok(v) => v,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            if r.dry_run {
                return (json!({"dry_run": true, "count": victims.len()}), false);
            }
            let n = victims.len();
            match db::delete_ids(&conn, &victims) {
                Ok(images) => {
                    for p in images {
                        let _ = std::fs::remove_file(p);
                    }
                    // and whatever `fetch` downloaded for them
                    if let Ok(dir) = config.image_dir() {
                        let cache = crate::remote::Cache::new(&dir);
                        for v in &victims {
                            cache.remove_entry(v.id);
                        }
                    }
                    (json!({"ok": true, "deleted": n}), n > 0)
                }
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        "llm_prompts" => {
            let r: EntryReq = serde_json::from_value(req.clone()).unwrap_or_default();
            let Some(id) = r.id else {
                return (json!({"error": "missing id"}), false);
            };
            match db::get(&conn, id) {
                Ok(e) => {
                    // `available` + `reason` travel with each prompt so the QS dialog greys a
                    // misconfigured prompt (api on, no provider) exactly as the TUI does,
                    // instead of it silently vanishing from the list.
                    let out: Vec<Value> = config
                        .llm
                        .prompts_for(&e)
                        .iter()
                        .map(|o| {
                            // Where it runs and whether that leaves the machine, so a GUI
                            // shows the same cue as the TUI and knows when to confirm a
                            // credential-shaped clip. Both optional on the wire.
                            let cue = o
                                .unavailable
                                .is_none()
                                .then(|| config.llm.prompt_cue(o.prompt))
                                .flatten();
                            json!({
                                "id": o.prompt.id,
                                "label": o.prompt.label,
                                "available": o.unavailable.is_none(),
                                "reason": o.unavailable.as_ref().map(|u| u.reason()),
                                "backend": cue.as_ref().map(|c| c.target.clone()),
                                "locality": cue.as_ref().map(|c| c.locality.as_str()),
                            })
                        })
                        .collect();
                    (json!({"prompts": out}), false)
                }
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        // Runs synchronously in this connection's thread (each connection gets its
        // own), so a slow harness blocks only this client. No edit-before-send over
        // IPC — editing is TUI/CLI-only.
        "llm" => {
            let r: LlmReq = match serde_json::from_value(req.clone()) {
                Ok(r) => r,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            let (Some(id), Some(prompt)) = (r.id, r.prompt) else {
                return (json!({"error": "missing id/prompt"}), false);
            };
            let entry = match db::get(&conn, id) {
                Ok(e) => e,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            let mode = match r.mode.as_deref() {
                None => None,
                Some("capture") => Some(crate::llm::LlmMode::Capture),
                Some("tmux") => Some(crate::llm::LlmMode::Tmux),
                Some("foreground") => {
                    return (
                        json!({"error": "foreground mode requires a terminal (use the CLI or TUI)"}),
                        false,
                    );
                }
                Some(other) => {
                    return (
                        json!({"error": format!("invalid mode: {other} (capture|tmux|foreground)")}),
                        false,
                    );
                }
            };
            match crate::llm::run_prompt_blocking(
                &conn,
                config,
                &entry,
                &prompt,
                r.harness.as_deref(),
                mode,
            ) {
                Ok(outcome) => (
                    json!({
                        "ok": true,
                        "entry_id": outcome.entry_id,
                        "copied": outcome.copied,
                        "tmux_session": outcome.tmux_session,
                        "output": outcome.output,
                    }),
                    outcome.entry_id.is_some(),
                ),
                Err(e) => (json!({"error": format!("{e:#}")}), false),
            }
        }
        // Every backend a run could go to — each harness, and each provider/model
        // pair — with the one this prompt would resolve to marked, so a GUI can
        // offer the same per-run override as the TUI's `h` key. Replaces the
        // harness-only `llm_harnesses`, which could no longer name the default of
        // an api prompt. `prompt` is optional; without it the default is the
        // `[llm]` default_harness.
        //
        // `key` is what the caller sends back: as `harness` for a harness row, as
        // `api` for an api row. The `kind` field says which.
        "llm_backends" => {
            let r: LlmReq = serde_json::from_value(req.clone()).unwrap_or_default();
            let default_key = match r.prompt.as_deref() {
                Some(id) => match config.llm.prompt(id) {
                    Ok(p) => config.llm.default_backend_key(p),
                    Err(e) => return (json!({"error": e.to_string()}), false),
                },
                // No prompt named: the default is what a prompt with no opinion would get —
                // `default_harness`, or the first harness configured. Empty when none is.
                None => config
                    .llm
                    .default_harness
                    .clone()
                    .or_else(|| config.llm.all_harnesses().first().map(|h| h.id.clone()))
                    .unwrap_or_default(),
            };
            let out: Vec<Value> = config
                .llm
                .backends()
                .iter()
                .map(|b| {
                    let locality = config.llm.backend_ref_cue(b).locality.as_str();
                    match b {
                        crate::llm::BackendRef::Harness { id, label } => json!({
                            "kind": "harness",
                            "key": id,
                            "label": label,
                            "locality": locality,
                        }),
                        crate::llm::BackendRef::Api { provider, model } => json!({
                            "kind": "api",
                            "key": b.key(),
                            "label": format!("{provider} ▸ {model}"),
                            "provider": provider,
                            "model": model,
                            "locality": locality,
                        }),
                    }
                })
                .collect();
            (json!({"backends": out, "default_key": default_key}), false)
        }
        // Live nvim registers, same source as the TUI's `R` browser: queried fresh from a
        // running nvim's RPC socket, never the db. A GUI has no other way to reach them —
        // they aren't entries and never will be.
        //
        // No nvim running is an empty list, not an error: "nothing to show" is the honest
        // answer, and it keeps the caller from having to special-case the common case.
        "registers" => {
            if !config.features.registers {
                return (json!({"registers": []}), false);
            }
            let regs: Vec<Value> = crate::registers::query_live_registers_with_timeout()
                .into_iter()
                .map(|(register, content)| {
                    json!({
                        "register": register,
                        "preview": crate::categorize::preview_of(&content, 120),
                        "content": content,
                    })
                })
                .collect();
            (json!({"registers": regs}), false)
        }
        // Put arbitrary text on the clipboard. `copy` only works on entries; a register
        // isn't one, so the register browser needs this to be useful at all.
        "copy_text" => {
            let Some(text) = req.get("text").and_then(Value::as_str) else {
                return (json!({"error": "missing text"}), false);
            };
            match crate::copyback::copy_text(text) {
                Ok(()) => (json!({"ok": true}), false),
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        // Store text that didn't come off the clipboard (the GUI's `:save` of a command's
        // output). Same gates as `clipborg insert`, so a credential is refused, by name.
        "insert" => {
            let r: InsertReq = match serde_json::from_value(req.clone()) {
                Ok(r) => r,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            let meta = crate::insert::Meta {
                source: r.source.unwrap_or_else(|| "ipc".into()),
                filetype: r.filetype,
                ..Default::default()
            };
            match crate::insert::insert_text(&conn, config, r.text, meta) {
                Ok(crate::insert::Inserted::Stored(id)) => {
                    (json!({"ok": true, "entry_id": id}), true)
                }
                Ok(crate::insert::Inserted::Skipped(why)) => {
                    (json!({"ok": true, "skipped": why}), false)
                }
                Err(e) => (json!({"error": format!("{e:#}")}), false),
            }
        }
        // Whether an entry looks like a credential — the GUI asks before running a shell
        // command on it. Checked against the built-in patterns even when `skip_secrets` is
        // off: that switch decides what is stored, not what deserves a warning.
        "inspect" => {
            let r: EntryReq = serde_json::from_value(req.clone()).unwrap_or_default();
            let Some(id) = r.id else {
                return (json!({"error": "missing id"}), false);
            };
            match db::get(&conn, id) {
                Ok(e) => {
                    let secret = e.content.as_deref().and_then(crate::insert::secret_rule);
                    (json!({"secret": secret}), false)
                }
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        // Store an already-displayed llm result. The TUI's result dialog does this
        // with its `i` key; over IPC a GUI needs the same after-the-fact insert,
        // since `insert_result` defaults to false and the output only ever lived
        // in the `llm` response.
        "llm_insert" => {
            let Some(text) = req.get("text").and_then(Value::as_str) else {
                return (json!({"error": "missing text"}), false);
            };
            match crate::llm::route_result(&conn, config, text, true, false) {
                Ok(outcome) => (
                    json!({"ok": true, "entry_id": outcome.entry_id}),
                    outcome.entry_id.is_some(),
                ),
                Err(e) => (json!({"error": format!("{e:#}")}), false),
            }
        }
        // A clip's remote content, downloaded by the daemon under `[remote]` and handed back
        // as local paths: the front-ends never touch the network. Blocks this connection for
        // up to `timeout_secs` (URLs run in parallel), so a GUI sends it on a connection of
        // its own rather than queueing list/get behind it.
        "fetch" => {
            let r: FetchReq = match serde_json::from_value(req.clone()) {
                Ok(r) => r,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            let (id, kind) = (r.id, r.kind);
            // the content the card is fetched for: a screenshot takes seconds, and the entry
            // may be edited or deleted (and its id reused) meanwhile
            let hash = id.and_then(|id| db::get(&conn, id).ok()).map(|e| e.hash);
            match crate::remote::handle_fetch(&conn, config, r) {
                Ok(resp) => {
                    // the card's metadata is saved on the entry (`[remote] metadata`), and the
                    // front-ends requery when that changed it
                    let saved = kind == clipborg_ipc::FetchKind::PageThumb
                        && match (id, hash.as_deref()) {
                            (Some(id), Some(hash)) => {
                                crate::remote::metadata::save_card(&conn, config, id, hash, &resp)
                            }
                            _ => false,
                        };
                    (json!(resp), saved)
                }
                Err(e) => (json!({"error": e}), false),
            }
        }
        // An entry's stored metadata, both sources, and its tags: what an editor needs to tell
        // the user's own values from fetched ones. `list` / `get` carry only the merged view.
        "meta" => {
            let r: EntryReq = serde_json::from_value(req.clone()).unwrap_or_default();
            let Some(id) = r.id else {
                return (json!({"error": "missing id"}), false);
            };
            match db::meta_rows(&conn, id) {
                Ok(resp) => (json!(resp), false),
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        "meta_edit" => {
            let r: MetaEditReq = match serde_json::from_value(req.clone()) {
                Ok(r) => r,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            let Some(id) = r.id else {
                return (json!({"error": "missing id"}), false);
            };
            match db::edit_meta(&conn, id, &r) {
                Ok(()) => (json!({"ok": true}), true),
                Err(e) => (json!({"error": e.to_string()}), false),
            }
        }
        // URL metadata read now, here: the CLI and TUI ask the daemon rather than fetch
        // themselves. Without `queue` this answers after every page was read (seconds each).
        // Every connection has its own thread and database handle, so only the asking
        // connection waits; other clients' requests are not held up. A client still sends it
        // on a connection of its own so its other requests don't queue behind it.
        "meta_refetch" => {
            let r: MetaRefetchReq = match serde_json::from_value(req.clone()) {
                Ok(r) => r,
                Err(e) => return (json!({"error": e.to_string()}), false),
            };
            if r.queue {
                for id in r.ids {
                    crate::remote::metadata::enqueue(config, id);
                }
                return (json!({"ok": true}), false);
            }
            let mut results = Vec::with_capacity(r.ids.len());
            for id in r.ids {
                let (changed, error) =
                    match crate::remote::metadata::refetch(&conn, config, id, true) {
                        Ok(c) => (c, None),
                        Err(e) => (false, Some(e)),
                    };
                results.push(MetaRefetchResult { id, changed, error });
            }
            let changed = results.iter().any(|r| r.changed);
            (json!(MetaRefetchResp { results }), changed)
        }
        other => {
            warn!(op = other, "ipc: unknown op");
            (json!({"error": format!("unknown op: {other}")}), false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Makes each scratch dir unique within this process (tests run in parallel).
    static NEXT_SCRATCH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// Scratch database file, removed on drop. `handle_op` opens by path, like the daemon.
    struct ScratchDb(std::path::PathBuf);

    impl ScratchDb {
        fn new(tag: &str) -> Self {
            // Under `/tmp`, not `temp_dir()`: some of these hold a socket, `sun_path` is 104
            // bytes on macOS, and its `$TMPDIR` (`/var/folders/…/T/`) is already ~50.
            let dir = std::path::Path::new("/tmp").join(format!(
                "cbipc-{tag}-{}-{}",
                std::process::id(),
                NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> std::path::PathBuf {
            self.0.join("db.sqlite3")
        }
    }

    impl Drop for ScratchDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn seed(db: &Path) {
        let conn = db::open(db).unwrap();
        for text in ["alpha", "beta"] {
            let e = db::NewEntry {
                hash: blake3::hash(text.as_bytes()).to_hex().to_string(),
                kind: "text".into(),
                category: "text".into(),
                preview: text.into(),
                content: Some(text.into()),
                ..Default::default()
            };
            db::insert_or_merge(&conn, &e, 5).unwrap();
        }
    }

    /// A second daemon must not take over the socket of a live one: it would wipe the
    /// first one's session pins and both would capture.
    #[test]
    fn a_second_bind_is_refused_while_the_first_daemon_answers() {
        let scratch = ScratchDb::new("second-bind");
        let sock = scratch.0.join("clipborg.sock");
        let first = bind_at(&sock).unwrap();

        let err = bind_at(&sock).unwrap_err();
        assert!(format!("{err:#}").contains("already running"), "{err:#}");
        // the first daemon's socket is still there and still accepts
        let _client = UnixStream::connect(&sock).unwrap();
        assert!(first.accept().is_ok());
    }

    /// The socket is the user's alone, whatever the umask, and a same-user peer is let in.
    #[test]
    fn the_socket_is_private_and_admits_its_own_user() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDb::new("private-bind");
        let sock = scratch.0.join("clipborg.sock");
        let listener = bind_at(&sock).unwrap();
        let mode = std::fs::metadata(&sock).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");

        let _client = UnixStream::connect(&sock).unwrap();
        let (server_side, _) = listener.accept().unwrap();
        assert_eq!(peer_uid(&server_side).unwrap(), unsafe { libc::geteuid() });
        assert!(peer_is_us(&server_side));
    }

    /// A client that hangs up while nothing is being written (a harness still running, a
    /// model still thinking) cancels the run instead of letting it burn tokens to the end.
    #[test]
    fn a_hung_up_client_cancels_a_silent_stream() {
        let (mut server, client) = UnixStream::pair().unwrap();
        drop(client);
        // On its own thread: if the hang-up goes unnoticed, `relay_deltas` waits forever (as it
        // did on macOS with `events: 0`), and the test must fail, not hang the suite.
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (_tx, rx) = mpsc::channel::<crate::llm::api::Delta>();
            let cancel = AtomicBool::new(false);
            let r = relay_deltas(&mut server, &rx, &cancel);
            let _ = done_tx.send((r.is_err(), cancel.load(Ordering::Relaxed)));
        });
        let (errored, cancelled) = done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("relay_deltas did not notice the hang-up within 2 s");
        assert!(errored);
        assert!(cancelled);
    }

    #[test]
    fn a_failed_write_cancels_the_stream() {
        let (mut server, client) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        drop(client);
        tx.send(crate::llm::api::Delta::Text("token".into()))
            .unwrap();
        assert!(relay_deltas(&mut server, &rx, &cancel).is_err());
        assert!(cancel.load(Ordering::Relaxed));
    }

    /// Done-sending is not gone: a client that shut down its write half still gets the answer.
    #[test]
    fn a_half_closed_client_still_gets_the_stream() {
        let (mut server, client) = UnixStream::pair().unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let (tx, rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let producer = std::thread::spawn(move || {
            std::thread::sleep(HANGUP_POLL * 2);
            tx.send(crate::llm::api::Delta::Text("late".into()))
                .unwrap();
            tx.send(crate::llm::api::Delta::Done).unwrap();
        });
        let (text, failure) = relay_deltas(&mut server, &rx, &cancel).unwrap();
        producer.join().unwrap();
        assert_eq!((text.as_str(), failure), ("late", None));
        let mut reply = String::new();
        BufReader::new(&client).read_line(&mut reply).unwrap();
        assert!(reply.contains("late"), "{reply}");
    }

    /// `act` runs only an action the entry's category offers, as `actions` lists them: a
    /// file action on a text clip would run `xdg-open ""`.
    #[test]
    fn act_refuses_an_action_for_another_category() {
        let scratch = ScratchDb::new("act-category");
        let db = scratch.path();
        seed(&db);
        let config = Config::default();
        let (resp, changed) = handle_op(
            "act",
            &json!({"op": "act", "id": 1, "action": "open-file"}),
            &db,
            &config,
        );
        assert!(!changed);
        assert!(
            resp["error"]
                .as_str()
                .is_some_and(|e| e.contains("does not apply")),
            "{resp}"
        );
        let (resp, _) = handle_op(
            "act",
            &json!({"op": "act", "id": 1, "action": "no-such"}),
            &db,
            &config,
        );
        assert!(
            resp["error"]
                .as_str()
                .is_some_and(|e| e.contains("no such action")),
            "{resp}"
        );
    }

    #[test]
    fn a_poisoned_subscriber_list_still_notifies() {
        let subs = Subscribers::new();
        let rx = subs.register();
        let poisoner = subs.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.0.lock().unwrap();
            panic!("poison the subscriber mutex");
        })
        .join();
        assert!(subs.0.is_poisoned());

        subs.notify_all();
        assert!(rx.try_recv().is_ok());
        let _late = subs.register();
    }

    #[test]
    fn request_lines_are_bounded() {
        let max = 64;
        let mut r = std::io::Cursor::new(b"{\"op\":\"get\"}\r\n\nlast".to_vec());
        let mut buf = Vec::new();
        let mut next = |r: &mut std::io::Cursor<Vec<u8>>| read_request(r, &mut buf, max).unwrap();
        assert!(matches!(next(&mut r), Request::Line(l) if l == "{\"op\":\"get\"}"));
        assert!(matches!(next(&mut r), Request::Line(l) if l.is_empty()));
        assert!(matches!(next(&mut r), Request::Line(l) if l == "last"));
        assert!(matches!(next(&mut r), Request::Eof));

        let mut exact = vec![b'x'; max];
        exact.push(b'\n');
        let mut r = std::io::Cursor::new(exact);
        assert!(matches!(next(&mut r), Request::Line(l) if l.len() == max));

        let mut r = std::io::Cursor::new(vec![b'x'; max + 1]);
        assert!(matches!(next(&mut r), Request::TooLong));
    }

    /// The cap never refuses an `insert` of a clip the daemon would store.
    #[test]
    fn the_request_cap_fits_the_largest_storable_clip() {
        let mut config = Config::default();
        assert!(max_request_bytes(&config) >= MAX_REQUEST_BYTES);
        config.storage.max_text_bytes = 10;
        assert_eq!(max_request_bytes(&config), MAX_REQUEST_BYTES);

        config.storage.max_text_bytes = 1000;
        let clip = "\u{1f}".repeat(1000);
        let req = serde_json::to_string(&json!({"op": "insert", "text": clip})).unwrap();
        config.storage.max_text_bytes = MAX_REQUEST_BYTES;
        let big = "\u{1f}".repeat(MAX_REQUEST_BYTES);
        let big_req = serde_json::to_string(&json!({"op": "insert", "text": big})).unwrap();
        assert!(req.len() <= max_request_bytes(&config));
        assert!(
            big_req.len() <= max_request_bytes(&config),
            "{}",
            big_req.len()
        );
    }

    /// A huge `max_text_bytes` must not let one request line grow without bound.
    #[test]
    fn the_request_cap_has_a_ceiling() {
        let mut config = Config::default();
        config.storage.max_text_bytes = usize::MAX;
        assert_eq!(max_request_bytes(&config), REQUEST_BYTES_CEILING);
        config.storage.max_text_bytes = 1024 * 1024 * 1024;
        assert_eq!(max_request_bytes(&config), REQUEST_BYTES_CEILING);
        // the default is far below it
        assert!(max_request_bytes(&Config::default()) < REQUEST_BYTES_CEILING);
    }

    /// An endless line gets an error reply and the connection is closed, instead of the
    /// daemon buffering it until it runs out of memory.
    #[test]
    fn an_over_long_request_is_answered_with_an_error_and_closed() {
        let scratch = ScratchDb::new("long-line");
        let db = scratch.path();
        let (server, mut client) = UnixStream::pair().unwrap();
        let config = Config::default();
        let max = max_request_bytes(&config);
        let subs = Subscribers::new();
        let t = std::thread::spawn(move || handle_conn(server, &db, &config, &subs));

        let writer = {
            let mut client = client.try_clone().unwrap();
            // the server stops reading at the cap, so this write may fail midway: fine
            std::thread::spawn(move || {
                let _ = client.write_all(&vec![b'x'; max * 2]);
            })
        };
        let mut reply = String::new();
        BufReader::new(&mut client).read_line(&mut reply).unwrap();
        assert!(reply.contains("too long"), "{reply}");
        t.join().unwrap();
        drop(client);
        writer.join().unwrap();
    }

    /// A socket file nobody listens on is what a crashed daemon leaves behind: reclaim it.
    #[test]
    fn a_stale_socket_is_reclaimed() {
        let scratch = ScratchDb::new("stale-bind");
        let sock = scratch.0.join("clipborg.sock");
        drop(UnixListener::bind(&sock).unwrap());
        assert!(sock.exists(), "a dropped listener leaves its socket file");

        let _listener = bind_at(&sock).unwrap();
        assert!(UnixStream::connect(&sock).is_ok());
    }

    /// Another user's listener on our socket path (simulated: we bind as a uid that isn't
    /// the listener's). Before the owner check this read as "already running"; now it is its
    /// own error, fatal to the daemon, and the other socket is left alone.
    #[test]
    fn another_users_listener_is_not_already_running() {
        let scratch = ScratchDb::new("foreign-bind");
        let sock = scratch.0.join("clipborg.sock");
        let theirs = bind_at(&sock).unwrap();
        let not_us = clipborg_ipc::socket::our_uid().wrapping_add(1);

        let err = bind_as(&sock, not_us).unwrap_err();
        assert!(err.is::<ForeignSocket>(), "{err:#}");
        assert!(!err.is::<AlreadyRunning>());
        assert!(refuses_start(&err));
        assert!(format!("{err}").contains("not you; refusing"), "{err}");
        let _client = UnixStream::connect(&sock).unwrap();
        assert!(theirs.accept().is_ok(), "their socket is untouched");
    }

    /// A dead socket file of another user's isn't ours to reclaim.
    #[test]
    fn another_users_stale_socket_is_not_removed() {
        let scratch = ScratchDb::new("foreign-stale");
        let sock = scratch.0.join("clipborg.sock");
        drop(UnixListener::bind(&sock).unwrap());
        let not_us = clipborg_ipc::socket::our_uid().wrapping_add(1);

        let err = bind_as(&sock, not_us).unwrap_err();
        assert!(err.is::<ForeignSocket>(), "{err:#}");
        assert!(sock.exists());
    }

    #[test]
    fn an_ordinary_bind_failure_does_not_stop_the_daemon() {
        let err = bind_at(Path::new("/nonexistent/dir/clipborg.sock")).unwrap_err();
        assert!(!refuses_start(&err), "{err:#}");
        let unsafe_dir = anyhow::Error::new(UnsafeSocketDir(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "x",
        )));
        assert!(refuses_start(&unsafe_dir));
    }

    /// The GUI's "all" tab sends `category: ""`. Listing with it shows everything; a bulk
    /// delete with it must not *delete* everything unless `all` says so.
    #[test]
    fn empty_filters_list_everything_but_delete_nothing_without_all() {
        let scratch = ScratchDb::new("empty-filter");
        let db = scratch.path();
        seed(&db);
        let config = Config::default();

        let (list, _) = handle_op("list", &json!({"op": "list", "category": ""}), &db, &config);
        assert_eq!(list["entries"].as_array().map(Vec::len), Some(2), "{list}");

        for req in [
            json!({"op": "delete", "category": ""}),
            json!({"op": "delete", "category": ","}),
            json!({"op": "delete", "query": ""}),
            json!({"op": "delete", "query": "  ", "category": " "}),
            json!({"op": "delete", "pattern": ""}),
        ] {
            let (resp, changed) = handle_op("delete", &req, &db, &config);
            assert!(!changed, "{req}");
            assert!(
                resp["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("unconstrained")),
                "{req}: {resp}"
            );
        }
        let (list, _) = handle_op("list", &json!({"op": "list"}), &db, &config);
        assert_eq!(list["entries"].as_array().map(Vec::len), Some(2), "{list}");

        let (resp, _) = handle_op(
            "delete",
            &json!({"op": "delete", "category": "", "all": true, "dry_run": true}),
            &db,
            &config,
        );
        assert_eq!(resp["count"], 2, "{resp}");
    }
}
