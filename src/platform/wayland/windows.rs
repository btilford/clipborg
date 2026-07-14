//! zwlr_foreign_toplevel_management_v1 listener: tracks which toplevel is
//! activated so a clipboard event can be attributed without any query race.

use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

use super::State;

#[derive(Debug, Default, Clone)]
pub struct ToplevelInfo {
    pub app_id: String,
    pub title: String,
    pub activated: bool,
    // wlr protocol double-buffers: events accumulate, Done commits
    pending_app_id: Option<String>,
    pending_title: Option<String>,
    pending_activated: Option<bool>,
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state
                .toplevels
                .insert(toplevel.id(), ToplevelInfo::default());
        }
    }

    wayland_client::event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Event;
        let id = handle.id();
        match event {
            Event::AppId { app_id } => {
                if let Some(t) = state.toplevels.get_mut(&id) {
                    t.pending_app_id = Some(app_id);
                }
            }
            Event::Title { title } => {
                if let Some(t) = state.toplevels.get_mut(&id) {
                    t.pending_title = Some(title);
                }
            }
            Event::State { state: raw } => {
                const ACTIVATED: u32 = 2;
                let activated = raw
                    .chunks_exact(4)
                    .map(|c| u32::from_ne_bytes(c.try_into().unwrap()))
                    .any(|s| s == ACTIVATED);
                if let Some(t) = state.toplevels.get_mut(&id) {
                    t.pending_activated = Some(activated);
                }
            }
            Event::Done => {
                if let Some(t) = state.toplevels.get_mut(&id) {
                    if let Some(a) = t.pending_app_id.take() {
                        t.app_id = a;
                    }
                    if let Some(ti) = t.pending_title.take() {
                        t.title = ti;
                    }
                    if let Some(act) = t.pending_activated.take() {
                        t.activated = act;
                    }
                    if t.activated {
                        state.active_app = t.app_id.clone();
                        state.active_title = t.title.clone();
                    }
                }
            }
            Event::Closed => {
                if let Some(t) = state.toplevels.remove(&id) {
                    // if the active window closed, keep last-known attribution;
                    // the next activation will overwrite it
                    let _ = t;
                }
                handle.destroy();
            }
            _ => {}
        }
    }
}
