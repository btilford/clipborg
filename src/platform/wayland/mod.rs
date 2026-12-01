//! The Wayland (wlroots) clipboard backend.
//!
//! `zwlr_data_control_v1` gives us a real selection *event*, so this watcher blocks on the
//! Wayland queue rather than polling — the luxury macOS does not have.
//!
//! Attribution comes in on the same connection via `zwlr_foreign_toplevel_management_v1`
//! (`windows.rs`), which tracks the activated toplevel as it changes. There is no query at
//! capture time and therefore no race: by the time a selection arrives, we already know who was
//! focused.

mod watch;
mod windows;

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use tracing::warn;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ObjectId,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1;

use crate::platform::{ClipboardWatcher, Hints, Selection};

/// The mime type a password manager adds to a clipboard offer to say "do not keep this".
///
/// A KDE convention in name only — KeePassXC, Bitwarden and wl-clipboard all speak it, and it is
/// the Linux spelling of macOS's `org.nspasteboard.ConcealedType`.
const PASSWORD_HINT_MIME: &str = "x-kde-passwordManagerHint";

pub struct State {
    offers: HashMap<ObjectId, Vec<String>>,
    pending_selection: Option<ZwlrDataControlOfferV1>,
    device_finished: bool,
    toplevels: HashMap<ObjectId, windows::ToplevelInfo>,
    active_app: String,
    active_title: String,
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

pub struct WaylandWatcher {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    limits: watch::ReadLimits,
}

impl WaylandWatcher {
    pub fn connect(max_text_bytes: usize, max_image_bytes: usize) -> Result<Self> {
        let conn = Connection::connect_to_env().context("connecting to Wayland display")?;
        let (globals, queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();

        let seat: WlSeat = globals
            .bind(&qh, 1..=1, ())
            .context("no wl_seat advertised")?;
        let data_manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).context(
            "compositor does not support zwlr_data_control_manager_v1 (wlr-data-control)",
        )?;
        let toplevel_manager: Result<ZwlrForeignToplevelManagerV1, _> =
            globals.bind(&qh, 1..=3, ());
        if toplevel_manager.is_err() {
            warn!(
                "compositor lacks zwlr_foreign_toplevel_management_v1; entries will have no app/title attribution"
            );
        }
        let _device = data_manager.get_data_device(&seat, &qh, ());

        let mut watcher = Self {
            conn,
            queue,
            state: State {
                offers: HashMap::new(),
                pending_selection: None,
                device_finished: false,
                toplevels: HashMap::new(),
                active_app: String::new(),
                active_title: String::new(),
            },
            limits: watch::ReadLimits {
                max_text_bytes,
                max_image_bytes,
            },
        };

        // A new data-control device is sent the *current* selection straight away. That clip
        // was copied before this daemon existed — on a restart, it is very likely one already in
        // the db, or one the user deliberately pruned — so it is not a clipboard change and is
        // not captured. One roundtrip delivers it; then it is dropped unread. Same rule as the
        // macOS backend, which starts from the pasteboard's current `changeCount`.
        watcher.queue.roundtrip(&mut watcher.state)?;
        watcher.state.discard_pending_selection();
        Ok(watcher)
    }
}

impl State {
    /// Drop a selection that will not be captured, along with its offer and mime list.
    fn discard_pending_selection(&mut self) {
        if let Some(old) = self.pending_selection.take() {
            self.offers.remove(&old.id());
            old.destroy();
        }
    }
}

impl ClipboardWatcher for WaylandWatcher {
    type Selection<'a> = WaylandSelection<'a>;

    fn next_selection(&mut self) -> Result<WaylandSelection<'_>> {
        // Dispatch until a selection is pending, *then* build the Selection outside the loop —
        // it borrows `self.conn` for the read, and a borrow that escapes a loop body is a fight
        // with the borrow checker for no gain.
        while self.state.pending_selection.is_none() {
            self.queue.blocking_dispatch(&mut self.state)?;
            if self.state.device_finished {
                bail!("data control device finished (seat gone?)");
            }
        }
        let offer = self
            .state
            .pending_selection
            .take()
            .expect("loop exits only when a selection is pending");
        let mimes = self.state.offers.remove(&offer.id()).unwrap_or_default();
        Ok(WaylandSelection {
            conn: &self.conn,
            offer,
            mimes,
            app: self.state.active_app.clone(),
            title: self.state.active_title.clone(),
            limits: self.limits,
        })
    }
}

pub struct WaylandSelection<'a> {
    conn: &'a Connection,
    offer: ZwlrDataControlOfferV1,
    mimes: Vec<String>,
    app: String,
    title: String,
    limits: watch::ReadLimits,
}

impl Selection for WaylandSelection<'_> {
    fn mimes(&self) -> &[String] {
        &self.mimes
    }

    fn app(&self) -> &str {
        &self.app
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn hints(&self) -> Hints {
        Hints {
            sensitive: self.mimes.iter().any(|m| m == PASSWORD_HINT_MIME),
            // Wayland has no equivalent convention for either. wl-clipboard's CLIPBOARD_STATE is
            // an env var it hands its own child process, not something an offer carries, so
            // there is nothing here to read.
            transient: false,
            auto_generated: false,
        }
    }

    fn read(&self, mime: &str) -> Result<Vec<u8>> {
        watch::read_offer(self.conn, &self.offer, mime, self.limits)
    }
}

impl Drop for WaylandSelection<'_> {
    fn drop(&mut self) {
        self.offer.destroy();
    }
}
