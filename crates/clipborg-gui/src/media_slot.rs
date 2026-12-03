//! The previewed clip's player slot. [`MediaPlayer`] has the same API in both builds: with the
//! `media` feature it holds a GStreamer-backed player; without it every method is a no-op that
//! reports "nothing open", so the popup needs no `cfg` of its own. [`MediaPlayer::AVAILABLE`]
//! is the one thing a caller may branch on (to say the build has no player).

use gpui_kit::*;

use crate::keymap::Cmd;

/// What the open player is doing, for the status line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "media"), allow(dead_code))]
pub enum PlayState {
    /// Space was pressed; it hasn't started yet.
    Loading,
    Playing,
    Paused,
    /// Ran to the end; Space starts it over.
    Ended,
    /// It could not be opened or decoded. The preview says why; the status line offers
    /// nothing to play.
    Failed,
}

impl PlayState {
    /// The status-line hint, `""` while loading. Same text as the QuickShell dialog's
    /// `mediaStateHint`.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Loading | Self::Failed => "",
            Self::Playing => "▶ playing · Ctrl+Space pause",
            Self::Paused => "⏸ paused · Ctrl+Space play",
            Self::Ended => "■ ended · Ctrl+Space replay",
        }
    }
}

#[cfg(feature = "media")]
pub use with_media::MediaPlayer;
#[cfg(not(feature = "media"))]
pub use without_media::MediaPlayer;

#[cfg(feature = "media")]
mod with_media {
    use std::sync::Arc;

    use super::*;
    use crate::preview;

    /// A frame on screen: its sequence number and its texture.
    type PaintedFrame = (u64, Arc<RenderImage>);

    /// The previewed clip's open player, and the frame it last painted.
    struct MediaSlot {
        id: i64,
        uri: String,
        player: std::rc::Rc<std::cell::RefCell<crate::player::Player>>,
        /// The frame on screen (its sequence number and texture), dropped from the atlas when the
        /// next one replaces it.
        image: std::rc::Rc<std::cell::RefCell<Option<PaintedFrame>>>,
    }

    /// The popup's player: at most one open slot, belonging to one clip.
    #[derive(Default)]
    pub struct MediaPlayer {
        slot: Option<MediaSlot>,
    }

    impl MediaPlayer {
        /// Whether this build can play media at all.
        pub const AVAILABLE: bool = true;

        /// No player open.
        pub fn new() -> Self {
            Self { slot: None }
        }

        /// A player is open for clip `id`.
        pub fn is_open_for(&self, id: i64) -> bool {
            self.slot.as_ref().is_some_and(|s| s.id == id)
        }

        /// Close a player that belongs to another clip than `keep`.
        pub fn sync<T: 'static>(&mut self, keep: Option<i64>, cx: &mut Context<T>) {
            if self.slot.as_ref().is_some_and(|s| Some(s.id) != keep)
                && let Some(slot) = self.slot.take()
            {
                // its last frame's texture: out of the atlas once this update has finished
                if let Some((_, img)) = slot.image.borrow_mut().take() {
                    cx.defer(move |cx| cx.drop_image(img, None));
                }
            }
        }

        /// Open the player for clip `id` unless it is already open on `uri`. `Ok(true)` when it
        /// was opened just now.
        pub fn ensure_open(&mut self, id: i64, uri: String) -> Result<bool, String> {
            if self
                .slot
                .as_ref()
                .is_none_or(|s| s.id != id || s.uri != uri)
            {
                self.slot = Some(MediaSlot::open(id, uri)?);
                return Ok(true);
            }
            Ok(false)
        }

        /// What clip `id`'s open player is doing; `None` when it has no player open.
        pub fn state_for(&self, id: i64) -> Option<PlayState> {
            self.slot
                .as_ref()
                .filter(|s| s.id == id)
                .map(|s| s.player.borrow().state())
        }

        /// Play or pause.
        pub fn toggle(&self) {
            if let Some(s) = &self.slot {
                s.player.borrow_mut().toggle();
            }
        }

        /// Drain the bus of clip `id`'s player; false when it has none (so a ticker can stop).
        pub fn poll_for(&self, id: i64) -> bool {
            let Some(s) = self.slot.as_ref().filter(|s| s.id == id) else {
                return false;
            };
            s.player.borrow_mut().poll();
            true
        }

        /// A seek or mute key, for the open player.
        pub fn key(&self, cmd: &Cmd) {
            if let Some(s) = &self.slot {
                let mut p = s.player.borrow_mut();
                match cmd {
                    Cmd::MediaSeek(ms) => p.seek(*ms),
                    Cmd::MediaMute => p.toggle_mute(),
                    _ => {}
                }
            }
        }

        /// The video and its progress line, when clip `id` has a player open.
        pub fn view_for(
            &self,
            id: i64,
            width: Pixels,
            max_h: Pixels,
            small: Pixels,
            sub: Hsla,
            accent: Hsla,
        ) -> Option<AnyElement> {
            self.slot
                .as_ref()
                .filter(|s| s.id == id)
                .map(|s| s.view(width, max_h, small, sub, accent))
        }
    }

    impl MediaSlot {
        fn open(id: i64, uri: String) -> Result<Self, String> {
            // A file is opened only if it is a media container by its bytes: GStreamer picks its
            // demuxer from the content, so a playlist saved as `.mp4` would fetch its segments.
            if let Some(path) = preview::local_image_path(&uri) {
                let mut head = [0u8; 16];
                let n = std::fs::File::open(&path)
                    .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
                    .map_err(|e| format!("player: {}: {e}", path.display()))?;
                if !clipborg_ipc::remote::is_media_container(&head[..n]) {
                    return Err(format!(
                        "player: {} is not a media file (by its contents)",
                        path.display()
                    ));
                }
            }
            let player = crate::player::Player::open(&uri).map_err(|e| format!("player: {e:#}"))?;
            Ok(Self {
                id,
                uri,
                player: std::rc::Rc::new(std::cell::RefCell::new(player)),
                image: Default::default(),
            })
        }

        /// The video, fitted to `width` (and at most `max_h` tall), and the progress line under it.
        fn view(
            &self,
            width: Pixels,
            max_h: Pixels,
            small: Pixels,
            sub: Hsla,
            accent: Hsla,
        ) -> AnyElement {
            let p = self.player.borrow();
            let frame = p.frame();
            let (fw, fh) = frame
                .lock()
                .ok()
                .and_then(|f| f.as_ref().map(|f| (f.width, f.height)))
                .unwrap_or((0, 0));
            let h = if fw > 0 {
                (width * (fh as f32 / fw as f32)).min(max_h)
            } else {
                px(0.)
            };
            let pos = p.position();
            let dur = p.duration();
            let frac = dur
                .filter(|d| !d.is_zero())
                .map_or(0., |d| (pos.as_secs_f32() / d.as_secs_f32()).clamp(0., 1.));
            let label = format!(
                "{}{} {} / {}{}  ·  Space play/pause · ←/→ seek · m mute",
                p.error().map(|e| format!("⚠ {e}  ·  ")).unwrap_or_default(),
                if p.playing() { "⏸" } else { "▶" },
                crate::player::fmt_time(pos),
                dur.map_or("?".into(), crate::player::fmt_time),
                if p.muted() { "  ·  muted" } else { "" },
            );
            drop(p);
            let (player, image) = (self.player.clone(), self.image.clone());
            let video = canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| {
                    let mut p = player.borrow_mut();
                    p.poll();
                    let next = p.frame().lock().ok().and_then(|f| {
                        f.as_ref().and_then(|f| {
                            let painted = image.borrow().as_ref().map(|(seq, _)| *seq);
                            (painted != Some(f.seq)).then(|| {
                                let buf = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
                                    f.width,
                                    f.height,
                                    f.data.clone(),
                                );
                                (f.seq, buf)
                            })
                        })
                    });
                    let mut old = None;
                    if let Some((seq, Some(buf))) = next {
                        let fresh = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));
                        old = image.borrow_mut().replace((seq, fresh)).map(|(_, i)| i);
                    }
                    if let Some((_, img)) = image.borrow().as_ref() {
                        let _ = window.paint_image(
                            bounds,
                            bounds,
                            Corners::default(),
                            img.clone(),
                            0,
                            false,
                        );
                    }
                    // the texture the new frame replaced: out of the atlas, or it grows per frame
                    if let Some(old) = old {
                        cx.drop_image(old, Some(window));
                    }
                    if p.playing() {
                        window.request_animation_frame();
                    }
                },
            )
            .w(width)
            .h(h);
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .mb(px(8.))
                .child(video)
                .child(
                    div()
                        .h(px(3.))
                        .w(width)
                        .bg(sub.opacity(0.35))
                        .child(div().h_full().w(width * frac).bg(accent)),
                )
                .child(div().text_size(small).text_color(sub).child(label))
                .into_any_element()
        }
    }
}

#[cfg(not(feature = "media"))]
mod without_media {
    use super::*;

    /// No player in this build: nothing is ever open.
    #[derive(Default)]
    pub struct MediaPlayer;

    impl MediaPlayer {
        /// Whether this build can play media at all.
        pub const AVAILABLE: bool = false;

        /// No player open.
        pub fn new() -> Self {
            Self
        }

        pub fn is_open_for(&self, _id: i64) -> bool {
            false
        }

        pub fn sync<T: 'static>(&mut self, _keep: Option<i64>, _cx: &mut Context<T>) {}

        pub fn ensure_open(&mut self, _id: i64, _uri: String) -> Result<bool, String> {
            Err("player: this build has no media player".into())
        }

        pub fn state_for(&self, _id: i64) -> Option<super::PlayState> {
            None
        }

        pub fn toggle(&self) {}

        pub fn poll_for(&self, _id: i64) -> bool {
            false
        }

        pub fn key(&self, _cmd: &Cmd) {}

        pub fn view_for(
            &self,
            _id: i64,
            _width: Pixels,
            _max_h: Pixels,
            _small: Pixels,
            _sub: Hsla,
            _accent: Hsla,
        ) -> Option<AnyElement> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PlayState;

    #[test]
    fn the_hint_says_ended_and_stays_out_of_the_way_while_loading() {
        assert_eq!(PlayState::Loading.hint(), "");
        assert_eq!(PlayState::Playing.hint(), "▶ playing · Ctrl+Space pause");
        assert_eq!(PlayState::Paused.hint(), "⏸ paused · Ctrl+Space play");
        assert_eq!(PlayState::Ended.hint(), "■ ended · Ctrl+Space replay");
        assert_eq!(PlayState::Failed.hint(), "");
    }

    /// The QuickShell dialog builds the same hint in QML; keep the two in step.
    #[test]
    fn the_quickshell_dialog_says_the_same() {
        let qml = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/quickshell/Clipborg/ClipboardDialog.qml"
        ))
        .unwrap();
        for s in [PlayState::Playing, PlayState::Paused, PlayState::Ended] {
            assert!(
                qml.contains(&format!("\"{}\"", s.hint())),
                "{s:?} hint missing from ClipboardDialog.qml"
            );
        }
    }
}
