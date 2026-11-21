//! A small blocking client for `clipborg.sock`.
//!
//! Blocking on purpose: every op but `llm`/`llm_stream` answers in milliseconds, and a UI
//! that wants it off its main thread already has an executor to put it on. One connection
//! carries any number of request/response pairs, in order.

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::{Event, LlmFrame, LlmReq, Request};

pub struct Client {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Client {
    /// Connect to the default socket ([`crate::socket_path`]).
    pub fn connect() -> Result<Self> {
        Self::connect_to(&crate::socket_path())
    }

    pub fn connect_to(path: &Path) -> Result<Self> {
        let writer = UnixStream::connect(path).with_context(|| {
            format!(
                "connecting to {} — is `clipborg daemon` running?",
                path.display()
            )
        })?;
        let reader = BufReader::new(writer.try_clone()?);
        Ok(Self { writer, reader })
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
            bail!("daemon closed the connection");
        }
        serde_json::from_str(&buf).context("daemon sent malformed JSON")
    }

    /// Turn this connection into an `llm_stream` run. The iterator yields each frame as the
    /// daemon writes it and ends after `done`. Anything that would leave a reader waiting
    /// forever ends it with a synthetic `error` + `done` instead: a daemon too old for the op
    /// (`{"error": …}`), a malformed line, or the connection dropping. No read timeout — the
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
