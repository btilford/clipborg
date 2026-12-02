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

/// Which toplevel the clipboard should be attributed to, and what it was called.
///
/// Generic over the id only so it can be tested without a compositor.
#[derive(Debug)]
pub struct Focus<K> {
    active: Option<K>,
    pub app: String,
    pub title: String,
}

impl<K> Default for Focus<K> {
    fn default() -> Self {
        Self {
            active: None,
            app: String::new(),
            title: String::new(),
        }
    }
}

impl<K: PartialEq> Focus<K> {
    /// Apply one toplevel's committed (`Done`) state.
    ///
    /// Focus moving to something that is *not* a toplevel — a layer-shell launcher such as
    /// rofi or wofi, or an empty workspace — arrives only as the old toplevel losing
    /// `activated`, with no new one gaining it. Keeping the old attribution then would file
    /// whatever is copied there under a window that wasn't focused, and an app filter written
    /// for the picker would never match. So deactivation of the tracked toplevel clears it.
    pub fn commit(&mut self, id: K, info: &ToplevelInfo) {
        if info.activated {
            self.app.clone_from(&info.app_id);
            self.title.clone_from(&info.title);
            self.active = Some(id);
        } else if self.active.as_ref() == Some(&id) {
            self.clear();
        }
    }

    /// A toplevel was closed. If it was the tracked one, clear attribution for the same
    /// reason as deactivation: focus may now be on a launcher that is not a toplevel, and
    /// whatever is copied there must not be filed under a window that no longer exists.
    pub fn close(&mut self, id: &K) {
        if self.active.as_ref() == Some(id) {
            self.clear();
        }
    }

    fn clear(&mut self) {
        self.active = None;
        self.app.clear();
        self.title.clear();
    }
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
                    state.focus.commit(id, t);
                }
            }
            Event::Closed => {
                state.focus.close(&id);
                state.toplevels.remove(&id);
                handle.destroy();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app: &str, title: &str, activated: bool) -> ToplevelInfo {
        ToplevelInfo {
            app_id: app.into(),
            title: title.into(),
            activated,
            ..Default::default()
        }
    }

    #[test]
    fn activation_sets_attribution() {
        let mut focus = Focus::default();
        focus.commit(1, &window("foot", "~", true));
        assert_eq!((focus.app.as_str(), focus.title.as_str()), ("foot", "~"));
    }

    #[test]
    fn deactivating_the_tracked_window_clears_attribution() {
        // e.g. a layer-shell picker took focus: no toplevel is activated in its place
        let mut focus = Focus::default();
        focus.commit(1, &window("foot", "~", true));
        focus.commit(1, &window("foot", "~", false));
        assert_eq!((focus.app.as_str(), focus.title.as_str()), ("", ""));
    }

    #[test]
    fn another_window_deactivating_leaves_attribution_alone() {
        let mut focus = Focus::default();
        focus.commit(1, &window("foot", "~", false));
        focus.commit(2, &window("firefox", "page", true));
        // the old window's deactivation can arrive after the new one's activation
        focus.commit(1, &window("foot", "~", false));
        assert_eq!(focus.app, "firefox");
    }

    #[test]
    fn a_title_change_on_the_active_window_follows() {
        let mut focus = Focus::default();
        focus.commit(1, &window("foot", "a", true));
        focus.commit(1, &window("foot", "b", true));
        assert_eq!(focus.title, "b");
    }

    #[test]
    fn closing_the_tracked_window_clears_attribution() {
        // a closed window cannot be where the next copy comes from; a launcher may be
        let mut focus = Focus::default();
        focus.commit(1, &window("foot", "~", true));
        focus.close(&1);
        assert_eq!((focus.app.as_str(), focus.title.as_str()), ("", ""));
    }

    #[test]
    fn closing_another_window_leaves_attribution_alone() {
        let mut focus = Focus::default();
        focus.commit(1, &window("foot", "~", false));
        focus.commit(2, &window("firefox", "page", true));
        focus.close(&1);
        assert_eq!(focus.app, "firefox");
    }
}
