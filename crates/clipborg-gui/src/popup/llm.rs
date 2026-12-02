//! The LLM panel, ported from the QuickShell dialog (`openLlm`, `runLlm`, `openLlmBackend`,
//! `guardUnavailable`, `insertLlmResult` and the llm socket handler in
//! `ClipboardDialog.qml`).
//!
//! Three overlays, one after another:
//!
//! 1. **Prompts** (Ctrl-L): `llm_prompts` for the selected clip. A prompt the daemon reports
//!    `available: false` is greyed with its reason, and choosing it shows the reason in the
//!    result view instead of starting a run that can only fail.
//! 2. **Backends** (`h` on a prompt): `llm_backends`, so this one run can go to another
//!    harness or a provider/model. The row's `kind` says whether its key is sent as
//!    `harness` or `api`.
//!
//! Every prompt and backend row names where the clip goes (`provider/model · remote`,
//! `· local`, or `harness <name>`) from the daemon's optional `backend` / `locality`
//! fields. A run whose backend isn't known to be local first asks the daemon (`inspect`)
//! whether the clip looks like a credential; if so — or if it couldn't be checked — the
//! **confirm** overlay asks first, and only `y` sends.
//!
//! 3. **Result**: the answer. Enter on a prompt streams it (`llm_stream`) on a connection of
//!    its own, so the main requests never wait behind a run. `t` runs it in a background
//!    tmux session instead (the blocking `llm` op), which has nothing to show: the user is
//!    told where it went and the popup closes.

use std::sync::{Arc, Mutex};

use clipborg_ipc::client::{Client, Closer};
use clipborg_ipc::{
    EntryReq, InspectResp, LlmBackend, LlmBackendKind, LlmBackendsResp, LlmFrame, LlmInsertResp,
    LlmPrompt, LlmPromptsResp, LlmReq, LlmResp, OkResp, Request, SEND_CONFIRM_KEYS, cue_text,
    harness_target, send_confirm_ask, send_confirm_reason, split_locality,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Popup, hsla};
use crate::keymap::Overlay;
use crate::theme::Tokens;
use clipborg_ipc::theme::{hint_size, preview_line};

/// The result view's state: one run, streaming or finished.
pub(super) struct LlmRun {
    /// Prompt label, plus the backend and `tmux` when those were chosen.
    label: String,
    body: String,
    running: bool,
    /// Set when the answer is stored: by the prompt's `insert_result`, or by `i`.
    entry_id: Option<i64>,
    copied: bool,
}

#[derive(Default)]
pub(super) struct LlmState {
    /// The clip the prompts are for.
    for_id: i64,
    prompts: Vec<LlmPrompt>,
    index: usize,
    backends: Vec<LlmBackend>,
    backend_index: usize,
    backend_default: String,
    /// The prompt `h` was pressed on, waiting for its backend.
    pending: Option<LlmPrompt>,
    /// A run waiting on the credential confirm.
    confirm: Option<PendingRun>,
    /// Bumped by every `inspect` a run starts and by every reopen of the list, so a reply
    /// that arrives after the user moved on is recognised as stale and dropped.
    check_seq: u64,
    /// An `inspect` for a run is in flight: Enter is ignored until it answers, so a
    /// double Enter can't start two runs.
    inspecting: bool,
    run: Option<LlmRun>,
    /// Bumped by every run and every discard. A stream's frames are dropped once it no
    /// longer matches, and dropping the stream closes its connection.
    seq: u64,
    /// The connection of the run in flight, so a discard (or the next run) closes it at
    /// once rather than after its next frame.
    cancel: Cancel,
    scroll: ScrollHandle,
    /// The prompt list's or backend picker's rows, which scroll when there are more than
    /// fit (a discovering provider can list dozens of models); the selection is kept in view.
    list_scroll: ScrollHandle,
    /// Keep the tail of a running stream in view. Off once the user scrolls, so reading
    /// back up isn't yanked down by the next line.
    follow: bool,
}

impl LlmState {
    /// Start an `inspect`: its token, current until the next check or [`Self::forget_check`].
    fn begin_check(&mut self) -> u64 {
        self.check_seq += 1;
        self.inspecting = true;
        self.check_seq
    }

    /// Forget any `inspect` in flight: its reply will be dropped as stale.
    fn forget_check(&mut self) {
        self.check_seq += 1;
        self.inspecting = false;
    }
}

/// A run held back by the credential confirm, with what the confirm says.
pub(super) struct PendingRun {
    /// The clip that was checked — the one the run sends, whatever is selected by then.
    id: i64,
    prompt: LlmPrompt,
    mode: Option<String>,
    backend: Option<LlmBackend>,
    /// "looks like a credential (rule)" or "couldn't be checked for secrets".
    reason: String,
}

/// Where a run goes, for its title and the confirm: the override's key and locality, or
/// the prompt's own backend. `None` from an older daemon that sends neither.
fn run_cue(prompt: &LlmPrompt, backend: Option<&LlmBackend>) -> Option<String> {
    match backend {
        Some(b) => cue_text(
            Some(if b.kind == LlmBackendKind::Harness {
                harness_target(&b.label)
            } else {
                b.key.clone()
            })
            .as_deref(),
            b.locality.as_deref(),
        ),
        None => cue_text(prompt.backend.as_deref(), prompt.locality.as_deref()),
    }
}

/// Whether an `inspect` reply still belongs to what is on screen: the same check (no newer
/// one, no reopen since), the same clip, and the prompt list or backend picker still open.
/// Anything else — Esc while it was in flight, another clip, another Ctrl-L — drops it,
/// so a reply about one clip never sends, or asks about, another.
fn inspect_still_wanted(
    token: u64,
    check_seq: u64,
    checked_id: i64,
    for_id: i64,
    overlay: Overlay,
) -> bool {
    token == check_seq
        && checked_id == for_id
        && matches!(overlay, Overlay::LlmPrompts | Overlay::LlmBackends)
}

/// What the confirm needs to say, given the `inspect` answer: `None` = send without asking.
fn confirm_reason(res: &anyhow::Result<InspectResp>) -> Option<String> {
    match res {
        Ok(InspectResp { secret: Some(rule) }) => Some(format!("looks like a credential ({rule})")),
        Ok(_) => None,
        // A daemon too old to answer, or not answering: assume the worst.
        Err(_) => Some("couldn't be checked for secrets".to_string()),
    }
}

type Frames = Box<dyn Iterator<Item = LlmFrame> + Send>;

/// Cancels one run's connection from the UI thread while a background read is blocked on
/// it. Closing it ends that read at once (a stream with its synthetic `error` + `done`) and
/// tells the daemon the run was abandoned, so neither a pool thread nor the harness is left
/// running until the next frame.
#[derive(Clone, Default)]
pub(super) struct Cancel(Arc<Mutex<CancelSlot>>);

#[derive(Default)]
struct CancelSlot {
    cancelled: bool,
    closer: Option<Closer>,
}

impl Cancel {
    fn slot(&self) -> std::sync::MutexGuard<'_, CancelSlot> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Register a run's connection. `false` when the run was discarded before it connected:
    /// the caller must not start it.
    fn arm(&self, c: &Client) -> bool {
        let mut slot = self.slot();
        if slot.cancelled {
            return false;
        }
        slot.closer = c.closer().ok();
        true
    }

    fn cancel(&self) {
        let mut slot = self.slot();
        slot.cancelled = true;
        if let Some(c) = slot.closer.take() {
            c.close();
        }
    }
}

/// Connect for one run, registered with `cancel`.
fn connect_run(cancel: &Cancel) -> anyhow::Result<Client> {
    let c = Client::connect()?;
    if !cancel.arm(&c) {
        anyhow::bail!("discarded");
    }
    Ok(c)
}

/// One request with no read timeout: the blocking `llm` op holds the connection for as long
/// as the harness takes (the daemon enforces `[llm] timeout_secs`).
fn call_untimed<T: serde::de::DeserializeOwned>(
    req: &Request,
    cancel: &Cancel,
) -> anyhow::Result<T> {
    let mut c = connect_run(cancel)?;
    c.set_timeout(None)?;
    c.call(req)
}

/// The desktop notification QML sends for a tmux run. `false` when nothing could be sent, so
/// the caller keeps the popup open and says it there instead.
fn notify_tmux(session: &str) -> bool {
    if cfg!(target_os = "macos") {
        return false;
    }
    std::process::Command::new("notify-send")
        .args([
            "-a",
            "clipborg",
            "LLM running in tmux",
            &format!("tmux attach -t {session}"),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

impl Popup {
    pub(super) fn llm_is_open(&self) -> bool {
        matches!(
            self.overlay,
            Overlay::LlmPrompts | Overlay::LlmBackends | Overlay::LlmResult | Overlay::LlmConfirm
        )
    }

    /// Ctrl-L: the prompts for the selected clip.
    pub(super) fn open_llm(&mut self, cx: &mut Context<Self>) {
        if !self.config.feature("llm.enabled") {
            return self.say("LLM prompts are disabled in clipborg's config");
        }
        let Some(id) = self.model.current_clip().map(|e| e.id) else {
            return self.say("E35: no clip selected");
        };
        self.llm.for_id = id;
        self.llm.forget_check();
        self.request(
            Request::LlmPrompts(EntryReq::id(id)),
            cx,
            |this, r: LlmPromptsResp, _| {
                if r.prompts.is_empty() {
                    return this.say("no LLM prompts apply to this clip");
                }
                this.llm.prompts = r.prompts;
                this.llm.index = 0;
                this.llm.list_scroll.set_offset(point(px(0.), px(0.)));
                this.overlay = Overlay::LlmPrompts;
            },
        );
    }

    /// `:llm [PROMPT [?|BACKEND]]`: the list, or straight to one prompt — run, run on a
    /// backend (looked up in `llm_backends` for its kind), or the backend picker for it.
    /// A prompt is named by id or, case-insensitively, by label.
    pub(super) fn llm_command(
        &mut self,
        prompt: Option<String>,
        backend: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(want) = prompt else {
            return self.open_llm(cx);
        };
        if !self.config.feature("llm.enabled") {
            return self.say("LLM prompts are disabled in clipborg's config");
        }
        let Some(id) = self.model.current_clip().map(|e| e.id) else {
            return self.say("E35: no clip selected");
        };
        self.llm.for_id = id;
        self.llm.forget_check();
        self.request(
            Request::LlmPrompts(EntryReq::id(id)),
            cx,
            move |this, r: LlmPromptsResp, cx| {
                let Some(i) = r
                    .prompts
                    .iter()
                    .position(|p| p.id == want || p.label.eq_ignore_ascii_case(&want))
                else {
                    let ids: Vec<&str> = r.prompts.iter().map(|p| p.id.as_str()).collect();
                    return this.say(format!(
                        "E: no prompt {want} for this clip ({})",
                        ids.join(", ")
                    ));
                };
                let p = r.prompts[i].clone();
                this.llm.prompts = r.prompts;
                this.llm.index = i;
                match backend.as_deref() {
                    None => {
                        if !this.guard_unavailable(&p) {
                            this.run_llm(p, None, None, cx);
                        }
                    }
                    Some("?") => this.llm_backend_picker(cx),
                    Some(_) if !this.config.feature("llm.backend_picker") => {
                        this.say("the backend picker is disabled in clipborg's config")
                    }
                    Some(key) => {
                        let key = key.to_string();
                        let req = Request::LlmBackends(LlmReq {
                            prompt: Some(p.id.clone()),
                            ..Default::default()
                        });
                        this.request(req, cx, move |this, r: LlmBackendsResp, cx| {
                            match r.backends.into_iter().find(|b| b.key == key) {
                                Some(b) => this.run_llm(p, None, Some(b), cx),
                                None => this.say(format!("E: no LLM backend {key}")),
                            }
                        });
                    }
                }
            },
        );
    }

    fn selected_prompt(&self) -> Option<LlmPrompt> {
        self.llm.prompts.get(self.llm.index).cloned()
    }

    /// A greyed prompt can't run: show why in the result view (where a run's error would
    /// land) rather than dispatching a run that would only fail. True when it was blocked.
    fn guard_unavailable(&mut self, p: &LlmPrompt) -> bool {
        if p.is_available() {
            return false;
        }
        self.llm.run = Some(LlmRun {
            label: p.label.clone(),
            body: p
                .reason
                .clone()
                .unwrap_or_else(|| "this prompt can't run with the current config".into()),
            running: false,
            entry_id: None,
            copied: false,
        });
        self.overlay = Overlay::LlmResult;
        true
    }

    /// Enter (or a click) on the prompt list or the backend picker.
    pub(super) fn llm_accept(&mut self, cx: &mut Context<Self>) {
        match self.overlay {
            Overlay::LlmPrompts => {
                if let Some(p) = self.selected_prompt()
                    && !self.guard_unavailable(&p)
                {
                    self.run_llm(p, None, None, cx);
                }
            }
            Overlay::LlmBackends => {
                if let (Some(p), Some(b)) = (
                    self.llm.pending.clone(),
                    self.llm.backends.get(self.llm.backend_index).cloned(),
                ) {
                    self.run_llm(p, None, Some(b), cx);
                }
            }
            _ => {}
        }
    }

    /// `t`: run the prompt in a background tmux session.
    pub(super) fn llm_tmux(&mut self, cx: &mut Context<Self>) {
        if !self.config.feature("llm.tmux") {
            return self.say("tmux runs are disabled in clipborg's config");
        }
        if let Some(p) = self.selected_prompt()
            && !self.guard_unavailable(&p)
        {
            self.run_llm(p, Some("tmux"), None, cx);
        }
    }

    /// `h`: pick the backend for this run. Allowed on a greyed prompt too — choosing a
    /// configured backend is how such a prompt can still run.
    pub(super) fn llm_backend_picker(&mut self, cx: &mut Context<Self>) {
        if !self.config.feature("llm.backend_picker") {
            return self.say("the backend picker is disabled in clipborg's config");
        }
        let Some(p) = self.selected_prompt() else {
            return;
        };
        // An `inspect` still in flight from Enter belongs to the prompt's own backend: its
        // reply must not start that run once the picker is up.
        self.llm.forget_check();
        let req = Request::LlmBackends(LlmReq {
            prompt: Some(p.id.clone()),
            ..Default::default()
        });
        self.llm.pending = Some(p);
        self.request(req, cx, |this, r: LlmBackendsResp, _| {
            if r.backends.is_empty() {
                return this.say("no LLM backends are configured");
            }
            this.llm.backend_index = r
                .backends
                .iter()
                .position(|b| b.key == r.default_key)
                .unwrap_or(0);
            this.llm.backends = r.backends;
            this.llm.backend_default = r.default_key;
            this.llm.list_scroll.set_offset(point(px(0.), px(0.)));
            // the default may sit far down a long list
            this.llm.list_scroll.scroll_to_item(this.llm.backend_index);
            this.overlay = Overlay::LlmBackends;
        });
    }

    /// Run `prompt`, unless its backend isn't known to be local and the clip looks like a
    /// credential (or couldn't be checked): then the confirm asks first.
    fn run_llm(
        &mut self,
        prompt: LlmPrompt,
        mode: Option<&str>,
        backend: Option<LlmBackend>,
        cx: &mut Context<Self>,
    ) {
        // A second Enter while the clip is being checked would start a second run.
        if self.llm.inspecting {
            return;
        }
        let id = self.llm.for_id;
        let locality = backend
            .as_ref()
            .map_or_else(|| prompt.locality(), LlmBackend::locality);
        if !locality.needs_secret_confirm() {
            return self.start_run(id, prompt, mode, backend, cx);
        }
        let token = self.llm.begin_check();
        let mode = mode.map(String::from);
        let check = cx
            .background_executor()
            .spawn(async move { super::call::<InspectResp>(&Request::Inspect(EntryReq::id(id))) });
        cx.spawn(async move |this, cx| {
            let res = check.await;
            let _ = this.update(cx, |this, cx| {
                if token == this.llm.check_seq {
                    this.llm.inspecting = false;
                }
                if !inspect_still_wanted(
                    token,
                    this.llm.check_seq,
                    id,
                    this.llm.for_id,
                    this.overlay,
                ) {
                    return;
                }
                match confirm_reason(&res) {
                    Some(reason) => {
                        this.llm.pending = None;
                        this.llm.confirm = Some(PendingRun {
                            id,
                            prompt,
                            mode,
                            backend,
                            reason,
                        });
                        this.overlay = Overlay::LlmConfirm;
                    }
                    None => this.start_run(id, prompt, mode.as_deref(), backend, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `y` on the confirm: send it.
    pub(super) fn llm_confirm_accept(&mut self, cx: &mut Context<Self>) {
        self.overlay = Overlay::None;
        if let Some(p) = self.llm.confirm.take() {
            self.start_run(p.id, p.prompt, p.mode.as_deref(), p.backend, cx);
        }
    }

    /// Any other key on the confirm.
    pub(super) fn llm_confirm_cancel(&mut self) {
        self.llm.confirm = None;
        self.say("not sent");
    }

    /// Send the run for clip `id` — passed in, never read from `for_id` here, so a run is
    /// always for the clip that was checked.
    fn start_run(
        &mut self,
        id: i64,
        prompt: LlmPrompt,
        mode: Option<&str>,
        backend: Option<LlmBackend>,
        cx: &mut Context<Self>,
    ) {
        let mut req = LlmReq {
            id: Some(id),
            prompt: Some(prompt.id.clone()),
            mode: mode.map(String::from),
            ..Default::default()
        };
        if let Some(b) = &backend {
            match b.kind {
                LlmBackendKind::Harness => req.harness = Some(b.key.clone()),
                LlmBackendKind::Api => req.api = Some(b.key.clone()),
                LlmBackendKind::Unknown => {
                    return self.say(format!("{}: a backend kind this popup can't send", b.key));
                }
            }
        }
        let mut label = prompt.label.clone();
        if let Some(cue) = run_cue(&prompt, backend.as_ref()) {
            label.push_str(&format!(" — {cue}"));
        }
        if mode == Some("tmux") {
            label.push_str("  ·  tmux");
        }
        self.llm.seq += 1;
        let seq = self.llm.seq;
        // A run still in flight is superseded: close it now, not at its next frame.
        self.llm.cancel.cancel();
        self.llm.cancel = Cancel::default();
        self.llm.pending = None;
        self.llm.run = Some(LlmRun {
            label,
            body: String::new(),
            running: true,
            entry_id: None,
            copied: false,
        });
        self.llm.follow = true;
        self.llm.scroll.set_offset(point(px(0.), px(0.)));
        self.overlay = Overlay::LlmResult;

        if mode == Some("tmux") {
            self.run_blocking(req, seq, cx);
        } else {
            self.run_stream(req, seq, cx);
        }
    }

    /// The blocking `llm` op, for tmux: the conversation lives in the session, so there is
    /// nothing to stream. A prompt pinned to capture mode ignores the tmux request and
    /// answers here instead, so that case shows its output like a stream would.
    fn run_blocking(&mut self, req: LlmReq, seq: u64, cx: &mut Context<Self>) {
        let cancel = self.llm.cancel.clone();
        let task = cx
            .background_executor()
            .spawn(async move { call_untimed::<LlmResp>(&Request::Llm(req), &cancel) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.llm.seq != seq {
                    return;
                }
                let Some(run) = this.llm.run.as_mut() else {
                    return;
                };
                run.running = false;
                match res {
                    Err(e) => run.body = format!("error: {e:#}"),
                    Ok(LlmResp {
                        tmux_session: Some(session),
                        ..
                    }) => {
                        if notify_tmux(&session) {
                            this.llm.run = None;
                            this.overlay = Overlay::None;
                            return this.close(cx);
                        }
                        run.body = format!("running in tmux:  tmux attach -t {session}");
                    }
                    Ok(r) => {
                        run.body = r
                            .output
                            .filter(|o| !o.is_empty())
                            .unwrap_or_else(|| "(empty result)".into());
                        run.entry_id = r.entry_id;
                        run.copied = r.copied;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `llm_stream` on a connection of its own: each frame is read on the background
    /// executor and applied here, until `done` (which the client guarantees, even when the
    /// connection fails) or until this run is discarded.
    fn run_stream(&mut self, req: LlmReq, seq: u64, cx: &mut Context<Self>) {
        let cancel = self.llm.cancel.clone();
        cx.spawn(async move |this, cx| {
            let mut req = Some(req);
            let mut frames: Option<Frames> = None;
            loop {
                let pending = req.take();
                let cancel = cancel.clone();
                let (next, frame) = cx
                    .background_executor()
                    .spawn(async move {
                        let mut it: Frames = match (frames, pending) {
                            (Some(it), _) => it,
                            (None, Some(req)) => {
                                match connect_run(&cancel).and_then(|c| c.llm_stream(req)) {
                                    Ok(it) => Box::new(it),
                                    Err(e) => Box::new(
                                        [
                                            LlmFrame::Error {
                                                message: format!("{e:#}"),
                                            },
                                            LlmFrame::Done {
                                                entry_id: None,
                                                copied: None,
                                            },
                                        ]
                                        .into_iter(),
                                    ),
                                }
                            }
                            (None, None) => return (None, None),
                        };
                        let f = it.next();
                        (Some(it), f)
                    })
                    .await;
                frames = next;
                let keep_going = this.update(cx, |this, cx| {
                    if this.llm.seq != seq {
                        return false;
                    }
                    let Some(frame) = frame else {
                        return false;
                    };
                    let done = matches!(frame, LlmFrame::Done { .. });
                    this.apply_frame(frame);
                    cx.notify();
                    !done
                });
                if !matches!(keep_going, Ok(true)) {
                    // Dropping `frames` closes the connection, which tells the daemon too. A
                    // discard has already shut it down, which is what ended a blocked read.
                    return;
                }
            }
        })
        .detach();
    }

    fn apply_frame(&mut self, frame: LlmFrame) {
        let Some(run) = self.llm.run.as_mut() else {
            return;
        };
        match frame {
            LlmFrame::Delta { text } => run.body.push_str(&text),
            LlmFrame::Error { message } => {
                if !run.body.is_empty() {
                    run.body.push_str("\n\n");
                }
                run.body.push_str("error: ");
                run.body.push_str(&message);
            }
            LlmFrame::Done { entry_id, copied } => {
                run.running = false;
                if run.body.is_empty() {
                    run.body = "(empty result)".into();
                }
                run.entry_id = entry_id;
                run.copied = copied.unwrap_or(false);
            }
            // The client skips these; nothing to show if one gets here.
            LlmFrame::Unknown => {}
        }
        if self.llm.follow {
            self.llm.scroll.scroll_to_bottom();
        }
    }

    /// The answer, when there is one worth copying or storing.
    fn llm_answer(&self) -> Option<String> {
        self.llm
            .run
            .as_ref()
            .map(|r| r.body.clone())
            .filter(|b| !b.trim().is_empty())
    }

    /// `c` / `y`: put the answer on the clipboard. Through the daemon's `copy_text`, which
    /// owns the clipboard source, so the copy outlives this process.
    pub(super) fn llm_copy(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.llm_answer() else {
            return;
        };
        let seq = self.llm.seq;
        self.request(Request::CopyText { text }, cx, move |this, _: OkResp, _| {
            if this.llm.seq == seq
                && let Some(run) = this.llm.run.as_mut()
            {
                run.copied = true;
            }
        });
    }

    /// Enter: copy and close.
    pub(super) fn llm_copy_close(&mut self, cx: &mut Context<Self>) {
        match self.llm_answer() {
            Some(text) => self.fire_and_quit(Request::CopyText { text }, cx),
            None => self.close(cx),
        }
    }

    /// `i`: store the answer as a clip (`llm_insert`). Once only, and not mid-stream, where
    /// it would store half an answer.
    pub(super) fn llm_insert(&mut self, cx: &mut Context<Self>) {
        let Some(run) = self.llm.run.as_ref() else {
            return;
        };
        if let Some(id) = run.entry_id {
            return self.say(format!("already saved as #{id}"));
        }
        if run.running {
            return self.say("still running — save it once the answer is complete");
        }
        let Some(text) = self.llm_answer() else {
            return;
        };
        let seq = self.llm.seq;
        self.request(
            Request::LlmInsert { text },
            cx,
            move |this, r: LlmInsertResp, cx| {
                if this.llm.seq == seq
                    && let Some(run) = this.llm.run.as_mut()
                {
                    run.entry_id = r.entry_id;
                    if r.entry_id.is_none() {
                        this.say("not saved");
                    }
                }
                this.requery(cx);
            },
        );
    }

    /// Esc in the result view: the answer is discarded unless it was copied or stored, and a
    /// running stream's connection is closed at once, which frees its reader and tells the
    /// daemon to stop.
    pub(super) fn llm_discard(&mut self) {
        self.llm.cancel.cancel();
        self.llm.seq += 1;
        self.llm.run = None;
        self.overlay = Overlay::None;
    }

    pub(super) fn llm_scroll_by(&mut self, dy: Pixels) {
        self.llm.follow = false;
        let s = &self.llm.scroll;
        let off = s.offset();
        let max = s.max_offset();
        let y = (off.y - dy).clamp(-max.y, px(0.));
        s.set_offset(point(off.x, y));
    }

    pub(super) fn llm_scroll(&mut self, lines: f32) {
        self.llm_scroll_by(px(preview_line(self.tokens.font_size) * lines));
    }

    pub(super) fn llm_page(&mut self, f: f32) {
        let h = self.llm.scroll.bounds().size.height;
        self.llm_scroll_by(h * f);
    }

    pub(super) fn llm_move(&mut self, d: isize) {
        let (idx, len) = match self.overlay {
            Overlay::LlmPrompts => (&mut self.llm.index, self.llm.prompts.len()),
            Overlay::LlmBackends => (&mut self.llm.backend_index, self.llm.backends.len()),
            _ => return,
        };
        *idx = (*idx as isize + d).clamp(0, len.saturating_sub(1) as isize) as usize;
        let i = *idx;
        self.llm.list_scroll.scroll_to_item(i);
    }

    /// A click on item `i` of the prompt list or backend picker: select and accept.
    pub(super) fn llm_click(&mut self, i: usize, cx: &mut Context<Self>) {
        match self.overlay {
            Overlay::LlmPrompts if i < self.llm.prompts.len() => self.llm.index = i,
            Overlay::LlmBackends if i < self.llm.backends.len() => self.llm.backend_index = i,
            _ => return,
        }
        self.llm_accept(cx);
    }

    // ---- rendering --------------------------------------------------------------------

    /// The box inside the scrim for whichever LLM overlay is open.
    /// A picker's rows: they shrink to the space the card leaves under the title and scroll,
    /// rather than growing the card past the popup's edge. The rows are the scroll handle's
    /// items, so `scroll_to_item(index)` keeps the selection in view.
    fn picker_rows(&self, id: &'static str, rows: Vec<impl IntoElement>) -> impl IntoElement {
        div()
            .id(id)
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .overflow_y_scroll()
            .track_scroll(&self.llm.list_scroll)
            .children(rows)
    }

    pub(super) fn render_llm(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (fg, sub, accent, urgent) =
            (hsla(t.fg), hsla(t.subtext), hsla(t.accent), hsla(t.urgent));
        let small = px(hint_size(t.font_size));
        let row = |id: &'static str, i: usize, sel: bool, cx: &mut Context<Self>| {
            div()
                .id((id, i))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(4.))
                .cursor_pointer()
                .when(sel, |d| d.bg(accent.opacity(0.2)))
                .hover(|d| d.bg(accent.opacity(0.1)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.llm_click(i, cx);
                    cx.notify();
                }))
        };
        // QML's key-hint header: small and muted, so the rows carry the weight.
        let title = |text: String| {
            div()
                .text_size(small)
                .text_color(sub)
                .pb(px(6.))
                .child(text)
        };
        match self.overlay {
            Overlay::LlmPrompts => {
                let mut hint = String::from("llm  ·  Enter run");
                if self.config.feature("llm.tmux") {
                    hint.push_str("  ·  t tmux (background)");
                }
                if self.config.feature("llm.backend_picker") {
                    hint.push_str("  ·  h backend");
                }
                hint.push_str("  ·  Esc");
                let rows: Vec<_> = self
                    .llm
                    .prompts
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let sel = i == self.llm.index;
                        let ok = p.is_available();
                        // `label — provider/model` is what a long name cuts (with `…`); the
                        // ` · remote` after it never shrinks, so the locality always shows.
                        let (head, tail) = p.display_parts();
                        row("llm-prompt", i, sel, cx)
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .min_w_0()
                                    .text_color(if ok && sel { fg } else { sub })
                                    .child(div().min_w_0().truncate().child(head))
                                    .child(div().flex_none().child(tail)),
                            )
                            .children(p.reason.clone().filter(|_| !ok).map(|r| {
                                div()
                                    .truncate()
                                    .text_size(small)
                                    .text_color(urgent)
                                    .child(r)
                            }))
                    })
                    .collect();
                Some(
                    div()
                        .w(px(480.))
                        .max_h_full()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(title(hint))
                        .child(self.picker_rows("llm-prompt-list", rows))
                        .into_any_element(),
                )
            }
            Overlay::LlmBackends => {
                let label = self
                    .llm
                    .pending
                    .as_ref()
                    .map(|p| p.label.clone())
                    .unwrap_or_default();
                let rows: Vec<_> = self
                    .llm
                    .backends
                    .iter()
                    .enumerate()
                    .map(|(i, b)| {
                        let sel = i == self.llm.backend_index;
                        let kind = match b.kind {
                            LlmBackendKind::Harness => "Harness",
                            LlmBackendKind::Api => "API",
                            LlmBackendKind::Unknown => "?",
                        };
                        let default = if b.key == self.llm.backend_default {
                            " (default)"
                        } else {
                            ""
                        };
                        // A harness row already says "Harness"; an api row says where it is.
                        let place = match b.locality.as_deref() {
                            Some(l) if b.kind != LlmBackendKind::Harness => format!(" · {l}"),
                            _ => String::new(),
                        };
                        // The name is what a long one cuts (with `…`), never the marker or
                        // the locality after it.
                        row("llm-backend", i, sel, cx)
                            .flex()
                            .gap(px(8.))
                            .text_color(if sel { fg } else { sub })
                            .child(div().w(px(70.)).flex_none().text_color(sub).child(kind))
                            .child(
                                div()
                                    .flex()
                                    .min_w_0()
                                    .child(div().min_w_0().truncate().child(b.label.clone()))
                                    .child(div().flex_none().child(format!("{default}{place}"))),
                            )
                    })
                    .collect();
                Some(
                    div()
                        .w(px(420.))
                        .max_h_full()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(title(format!("Backend for {label}  ·  j/k  Enter  Esc")))
                        .child(self.picker_rows("llm-backend-list", rows))
                        .into_any_element(),
                )
            }
            // Same shape and words as the shell confirm.
            Overlay::LlmConfirm => {
                let p = self.llm.confirm.as_ref()?;
                let target = run_cue(&p.prompt, p.backend.as_ref())
                    .unwrap_or_else(|| "its backend".to_string());
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .max_w(px(560.))
                        .child(
                            div()
                                .text_color(urgent)
                                .font_weight(FontWeight::BOLD)
                                .child(send_confirm_reason(&p.reason)),
                        )
                        .child(
                            div()
                                .text_color(fg)
                                .child(send_confirm_ask(&target, &p.prompt.label)),
                        )
                        .child(
                            div()
                                .text_size(small)
                                .text_color(sub)
                                .child(SEND_CONFIRM_KEYS),
                        )
                        .into_any_element(),
                )
            }
            Overlay::LlmResult => {
                let run = self.llm.run.as_ref()?;
                let state = if run.running {
                    "running …".to_string()
                } else {
                    let saved = match (run.entry_id, run.copied) {
                        (Some(id), true) => format!("saved as #{id}, copied"),
                        (Some(id), false) => format!("saved as #{id}"),
                        (None, true) => "copied, not saved".into(),
                        (None, false) => "not saved".into(),
                    };
                    format!("{saved}  ·  c copy  ·  i save  ·  Enter copy + close")
                };
                let body: AnyElement = if run.body.is_empty() && run.running {
                    div().text_color(sub).child("…").into_any_element()
                } else {
                    div()
                        .whitespace_normal()
                        .text_color(fg)
                        .child(run.body.clone())
                        .into_any_element()
                };
                Some(
                    div()
                        .w(px(760.))
                        .h(px(460.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .gap(px(12.))
                                .text_size(small)
                                .child({
                                    // A long model is cut (`…`), the ` · remote` kept whole.
                                    let (head, tail) = split_locality(&run.label);
                                    div()
                                        .flex()
                                        .min_w_0()
                                        .text_color(accent)
                                        .font_weight(FontWeight::BOLD)
                                        .child(div().min_w_0().truncate().child(head.to_string()))
                                        .child(div().flex_none().child(tail.to_string()))
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(if run.running { accent } else { sub })
                                        .child(state),
                                ),
                        )
                        .child(div().h(px(1.)).bg(accent.opacity(0.35)))
                        .child(
                            div()
                                .id("llm-result")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&self.llm.scroll)
                                .child(body),
                        )
                        .child(
                            div()
                                .text_size(small)
                                .text_color(sub)
                                .child("j/k ^d/^u scroll  ·  Esc discards"),
                        )
                        .into_any_element(),
                )
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod cue_tests {
    use super::{LlmState, confirm_reason, inspect_still_wanted, run_cue};
    use crate::keymap::Overlay;

    #[test]
    fn opening_the_backend_picker_drops_an_inspect_in_flight() {
        // Enter on a prompt starts a check; `h` before it answers forgets it, so the reply
        // can't start the prompt's own run under the picker — and Enter works again.
        let mut llm = LlmState::default();
        let token = llm.begin_check();
        assert!(llm.inspecting);
        llm.forget_check();
        assert!(!llm.inspecting);
        assert!(!inspect_still_wanted(
            token,
            llm.check_seq,
            7,
            7,
            Overlay::LlmBackends
        ));
        // A check started from the picker itself is current again.
        let token = llm.begin_check();
        assert!(inspect_still_wanted(
            token,
            llm.check_seq,
            7,
            7,
            Overlay::LlmBackends
        ));
    }

    #[test]
    fn a_stale_inspect_reply_is_dropped() {
        // Still on the same check, clip and list: act on it.
        assert!(inspect_still_wanted(3, 3, 7, 7, Overlay::LlmPrompts));
        assert!(inspect_still_wanted(3, 3, 7, 7, Overlay::LlmBackends));
        // Esc while it was in flight.
        assert!(!inspect_still_wanted(3, 3, 7, 7, Overlay::None));
        // Another clip selected and its list opened before the reply.
        assert!(!inspect_still_wanted(3, 3, 7, 8, Overlay::LlmPrompts));
        // Reopened on the same clip, or a newer check started: a newer token.
        assert!(!inspect_still_wanted(3, 4, 7, 7, Overlay::LlmPrompts));
        // A run or confirm already took over the overlay.
        assert!(!inspect_still_wanted(3, 3, 7, 7, Overlay::LlmResult));
        assert!(!inspect_still_wanted(3, 3, 7, 7, Overlay::LlmConfirm));
    }
    use clipborg_ipc::{InspectResp, LlmBackend, LlmPrompt};

    fn prompt(json: &str) -> LlmPrompt {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn the_run_title_names_the_backend_it_goes_to() {
        let p = prompt(r#"{"id":"s","label":"S","backend":"anthropic/m","locality":"remote"}"#);
        assert_eq!(run_cue(&p, None).as_deref(), Some("anthropic/m · remote"));
        let local: LlmBackend = serde_json::from_str(
            r#"{"kind":"api","key":"ollama/q","label":"ollama ▸ q","locality":"local"}"#,
        )
        .unwrap();
        assert_eq!(
            run_cue(&p, Some(&local)).as_deref(),
            Some("ollama/q · local")
        );
        let h: LlmBackend = serde_json::from_str(
            r#"{"kind":"harness","key":"claude","label":"Claude","locality":"harness"}"#,
        )
        .unwrap();
        assert_eq!(run_cue(&p, Some(&h)).as_deref(), Some("harness Claude"));
        // An older daemon: no cue, the title stays the bare label.
        assert_eq!(run_cue(&prompt(r#"{"id":"s","label":"S"}"#), None), None);
    }

    #[test]
    fn a_secret_or_an_unchecked_clip_asks() {
        let rule = Ok(InspectResp {
            secret: Some("gitlab-pat".into()),
        });
        assert_eq!(
            confirm_reason(&rule).as_deref(),
            Some("looks like a credential (gitlab-pat)")
        );
        assert_eq!(confirm_reason(&Ok(InspectResp { secret: None })), None);
        assert!(confirm_reason(&Err(anyhow::anyhow!("gone"))).is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::{Cancel, Client};
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    /// A listener on a fresh socket under `/tmp`, not `temp_dir()`: on macOS `$TMPDIR` alone is
    /// ~50 bytes and `sun_path` holds 104, so a descriptive name there fails `bind` with
    /// `InvalidInput`. pid + a counter keep it unique across processes and parallel test threads.
    fn listener() -> (std::path::PathBuf, UnixListener) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::path::Path::new("/tmp").join(format!("cb-llm-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sock");
        let l = UnixListener::bind(&path).unwrap();
        (path, l)
    }

    #[test]
    fn cancel_closes_an_armed_connection() {
        let (path, l) = listener();
        let c = Client::connect_to(&path).unwrap();
        let (mut server, _) = l.accept().unwrap();
        let cancel = Cancel::default();
        assert!(cancel.arm(&c));
        cancel.cancel();
        // The daemon side sees EOF even though `c` itself is still alive.
        let mut buf = [0u8; 8];
        assert_eq!(server.read(&mut buf).unwrap(), 0);
        drop(c);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_run_discarded_before_it_connects_does_not_start() {
        let (path, _l) = listener();
        let cancel = Cancel::default();
        cancel.cancel();
        let c = Client::connect_to(&path).unwrap();
        assert!(!cancel.arm(&c));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
