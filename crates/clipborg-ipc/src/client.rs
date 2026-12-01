//! A small blocking client for `clipborg.sock`.
//!
//! Blocking on purpose: every op but `llm`/`llm_stream` answers in milliseconds, and a UI
//! that wants it off its main thread already has an executor to put it on. One connection
//! carries any number of request/response pairs, in order.

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::{Event, LlmFrame, LlmReq, Request};

/// Closes a [`Client`]'s connection from outside it. A read blocked on the connection
/// returns at once: an `llm_stream` iterator ends with its synthetic `error` + `done`, a
/// `call` returns `Err`. The daemon sees the connection close, which is how it learns a run
/// was abandoned.
pub struct Closer(UnixStream);

impl Closer {
    pub fn close(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// The daemon closed the connection before it answered: end of stream where a response
/// line was due. A [`Client`] returns it inside its `anyhow::Error`; [`is_unreachable`]
/// recognises it by type. The Display text is what users see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionClosed;

impl std::fmt::Display for ConnectionClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("daemon closed the connection")
    }
}

impl std::error::Error for ConnectionClosed {}

/// Whether `err` (from [`Client::connect`] or a call on it) means the daemon isn't there —
/// no socket, nobody listening, or the connection dropped ([`ConnectionClosed`]) — rather
/// than a daemon that answered with an error. Drives the "daemon not running" empty state.
pub fn is_unreachable(err: &anyhow::Error) -> bool {
    use std::io::ErrorKind::*;
    err.chain().any(|e| {
        e.is::<ConnectionClosed>()
            || e.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    NotFound | ConnectionRefused | ConnectionReset | BrokenPipe
                )
            })
    })
}

pub struct Client {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Client {
    /// Connect to the default socket ([`crate::socket_path`]). When that is the temp-dir
    /// fallback, its directory must be ours and private first
    /// ([`crate::socket::check_socket_dir`]); a missing one reads as "daemon not running".
    pub fn connect() -> Result<Self> {
        let dir = crate::socket::check_socket_dir().map_err(|e| {
            // NotFound stays an io::Error in the chain so `is_unreachable` sees it.
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow::Error::new(e)
                    .context("clipborg socket directory missing — is `clipborg daemon` running?")
            } else {
                anyhow::Error::new(e)
            }
        })?;
        Self::connect_to(&dir.join("clipborg.sock"))
    }

    /// Connect to the socket at `path`. The listener must run as our own user: another
    /// user's is refused with [`crate::socket::ForeignSocket`] before anything is sent.
    pub fn connect_to(path: &Path) -> Result<Self> {
        Self::connect_as(path, crate::socket::our_uid())
    }

    /// [`Self::connect_to`], trusting `us` instead of our real uid — lets a test stand in
    /// for another user's listener.
    fn connect_as(path: &Path, us: u32) -> Result<Self> {
        let writer = UnixStream::connect(path).with_context(|| {
            format!(
                "connecting to {} — is `clipborg daemon` running?",
                path.display()
            )
        })?;
        crate::socket::check_peer(&writer, path, us)?;
        let reader = BufReader::new(writer.try_clone()?);
        Ok(Self { writer, reader })
    }

    /// A handle that can close this connection from another thread, e.g. while
    /// [`Self::llm_stream`]'s iterator is blocked in a read. See [`Closer`].
    pub fn closer(&self) -> Result<Closer> {
        Ok(Closer(self.writer.try_clone()?))
    }

    /// Bound how long a single response may take. `None` waits forever, which only an
    /// `llm` call should want.
    pub fn set_timeout(&self, t: Option<Duration>) -> Result<()> {
        self.writer.set_read_timeout(t)?;
        self.writer.set_write_timeout(t)?;
        Ok(())
    }

    /// Send one request and read its one-line response. `{"error": ...}` becomes `Err`.
    pub fn call<T: DeserializeOwned>(&mut self, req: &Request) -> Result<T> {
        let v = self.call_raw(req)?;
        serde_json::from_value(v).context("decoding daemon response")
    }

    pub fn call_raw(&mut self, req: &Request) -> Result<Value> {
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        let v = self.read_value()?;
        if let Some(err) = v.get("error") {
            bail!("clipborg: {}", err.as_str().unwrap_or("unknown error"));
        }
        Ok(v)
    }

    fn read_value(&mut self) -> Result<Value> {
        let mut buf = String::new();
        if self.reader.read_line(&mut buf)? == 0 {
            return Err(ConnectionClosed.into());
        }
        serde_json::from_str(&buf).context("daemon sent malformed JSON")
    }

    /// Turn this connection into an `llm_stream` run. The iterator yields each frame as the
    /// daemon writes it and ends after `done`. Anything that would leave a reader waiting
    /// forever ends it with a synthetic `error` + `done` instead: a daemon too old for the op
    /// (`{"error": …}`), a malformed line, or the connection dropping (including a
    /// [`Closer`]). An event kind this client doesn't know is skipped. No read timeout — the
    /// daemon enforces `[llm] timeout_secs` and always sends `done`.
    pub fn llm_stream(mut self, req: LlmReq) -> Result<impl Iterator<Item = LlmFrame>> {
        self.set_timeout(None)?;
        let mut line = serde_json::to_string(&Request::LlmStream(req))?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        let mut pending: Vec<LlmFrame> = Vec::new();
        let mut finished = false;
        Ok(std::iter::from_fn(move || {
            if let Some(f) = pending.pop() {
                return Some(f);
            }
            if finished {
                return None;
            }
            let frame = loop {
                break match self.read_value() {
                    Ok(v) if v.get("event").is_some() => {
                        match serde_json::from_value::<LlmFrame>(v) {
                            // A newer daemon's event: nothing to show, keep reading.
                            Ok(LlmFrame::Unknown) => continue,
                            Ok(f) => Ok(f),
                            Err(e) => Err(format!("malformed llm_stream frame: {e}")),
                        }
                    }
                    Ok(v) => Err(match v.get("error").and_then(Value::as_str) {
                        Some(e) => format!("clipborg: {e}"),
                        None => "unexpected llm_stream reply".to_string(),
                    }),
                    Err(e) => Err(format!("{e:#}")),
                };
            };
            match frame {
                Ok(f) => {
                    finished = matches!(f, LlmFrame::Done { .. });
                    Some(f)
                }
                Err(message) => {
                    finished = true;
                    pending.push(LlmFrame::Done {
                        entry_id: None,
                        copied: None,
                    });
                    Some(LlmFrame::Error { message })
                }
            }
        }))
    }

    /// Turn this connection into the `subscribe` push feed. The returned iterator yields one
    /// item per change and ends when the daemon goes away.
    pub fn subscribe(mut self) -> Result<impl Iterator<Item = Event>> {
        self.set_timeout(None)?;
        self.call_raw(&Request::Subscribe)?;
        Ok(std::iter::from_fn(move || {
            let v = self.read_value().ok()?;
            // An event kind this client has never heard of (a newer daemon) is read as a
            // change rather than ending the feed: requerying is always safe.
            serde_json::from_value::<Event>(v)
                .ok()
                .or(Some(Event::Changed))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use std::time::Instant;

    /// A one-connection fake daemon on a fresh socket. `serve` gets the accepted stream
    /// after the request line has been read.
    ///
    /// The socket lives under `/tmp`, not `temp_dir()`: on macOS `$TMPDIR` alone is ~50 bytes
    /// and `sun_path` holds 104, so a descriptive name there fails `bind` with `InvalidInput`.
    /// pid + a counter keep it unique across processes and parallel test threads.
    fn fake_daemon(
        serve: impl FnOnce(UnixStream) + Send + 'static,
    ) -> (std::path::PathBuf, std::thread::JoinHandle<()>) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::path::Path::new("/tmp").join(format!("cb-ipc-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sock");
        let listener = UnixListener::bind(&path).unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            serve(stream);
        });
        (path, handle)
    }

    #[test]
    fn a_missing_socket_is_unreachable() {
        let err = Client::connect_to(std::path::Path::new("/nonexistent/clipborg.sock"))
            .err()
            .unwrap();
        assert!(is_unreachable(&err));
    }

    #[test]
    fn a_daemon_error_reply_is_not_unreachable() {
        let (path, daemon) = fake_daemon(|mut s| {
            s.write_all(b"{\"error\":\"no such op\"}\n").unwrap();
        });
        let err = Client::connect_to(&path)
            .unwrap()
            .call_raw(&Request::Registers)
            .unwrap_err();
        assert!(!is_unreachable(&err));
        daemon.join().unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A daemon that hangs up instead of answering: the typed error, still worded for the
    /// user as before, and unreachable by type rather than by its text.
    #[test]
    fn a_closed_connection_is_unreachable_by_type() {
        let (path, daemon) = fake_daemon(drop);
        let err = Client::connect_to(&path)
            .unwrap()
            .call_raw(&Request::Registers)
            .unwrap_err();
        daemon.join().unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        assert!(err.is::<ConnectionClosed>());
        assert_eq!(err.to_string(), "daemon closed the connection");
        assert!(is_unreachable(&err));
        // wrapped in context it is still the same error underneath
        assert!(is_unreachable(&err.context("listing entries")));
    }

    /// Another user's listener on the socket path (simulated: we claim a uid that isn't the
    /// listener's). Before the owner check the client connected and would have sent its
    /// request — an `insert` included. Now it refuses before writing a byte, with an error
    /// that says why rather than "daemon not running".
    #[test]
    fn a_listener_of_another_user_is_refused_before_anything_is_sent() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (path, daemon) = fake_daemon(move |mut s| {
            // fake_daemon already read up to the first newline; anything at all means the
            // client wrote to a socket it should not trust.
            let mut rest = Vec::new();
            let _ = s.read_to_end(&mut rest);
            tx.send(rest).unwrap();
        });
        let ours = crate::socket::our_uid();
        // our own listener is accepted
        assert!(Client::connect_as(&path, ours).is_ok());
        daemon.join().unwrap();
        assert!(rx.recv().unwrap().is_empty());

        let (path2, daemon2) = fake_daemon(|_| {});
        let err = Client::connect_as(&path2, ours.wrapping_add(1))
            .err()
            .unwrap();
        daemon2.join().unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let _ = std::fs::remove_dir_all(path2.parent().unwrap());
        assert!(err.is::<crate::socket::ForeignSocket>(), "{err:#}");
        assert!(err.to_string().contains("not you; refusing"), "{err}");
        assert!(!is_unreachable(&err));
    }

    /// Unreachable is decided by type: an error that merely says the same words is not it.
    #[test]
    fn the_closed_wording_alone_is_not_unreachable() {
        assert!(!is_unreachable(&anyhow::anyhow!(
            "daemon closed the connection"
        )));
    }

    #[test]
    fn unknown_stream_events_are_skipped() {
        let (path, daemon) = fake_daemon(|mut s| {
            s.write_all(
                b"{\"event\":\"delta\",\"text\":\"a\"}\n\
                  {\"event\":\"progress\",\"pct\":50}\n\
                  {\"event\":\"delta\",\"text\":\"b\"}\n\
                  {\"event\":\"done\"}\n",
            )
            .unwrap();
        });
        let frames: Vec<LlmFrame> = Client::connect_to(&path)
            .unwrap()
            .llm_stream(LlmReq::default())
            .unwrap()
            .collect();
        daemon.join().unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        assert_eq!(
            frames,
            [
                LlmFrame::Delta { text: "a".into() },
                LlmFrame::Delta { text: "b".into() },
                LlmFrame::Done {
                    entry_id: None,
                    copied: None
                },
            ]
        );
    }

    #[test]
    fn closer_ends_a_blocked_stream_with_one_done() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (path, daemon) = fake_daemon(move |mut s| {
            // Never answer; report when the client's side goes away.
            let mut buf = [0u8; 16];
            let n = s.read(&mut buf).unwrap_or(0);
            tx.send(n).unwrap();
        });
        let client = Client::connect_to(&path).unwrap();
        let closer = client.closer().unwrap();
        let mut frames = client.llm_stream(LlmReq::default()).unwrap();
        let reader = std::thread::spawn(move || {
            let first = frames.next();
            let rest: Vec<LlmFrame> = frames.collect();
            (first, rest)
        });
        std::thread::sleep(Duration::from_millis(50));
        let start = Instant::now();
        closer.close();
        let (first, rest) = reader.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(matches!(first, Some(LlmFrame::Error { .. })));
        assert_eq!(
            rest,
            [LlmFrame::Done {
                entry_id: None,
                copied: None
            }]
        );
        // The daemon saw the connection close (EOF), not a hang.
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 0);
        daemon.join().unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
