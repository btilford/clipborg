//! The preview's media player: GStreamer decodes, GPUI paints.
//!
//! `playbin` plays the file (or stream) with its own audio sink; its video goes through
//! `videoconvert` into an `appsink` that asks for BGRA — the byte order gpui's `RenderImage`
//! uploads — so no frame is converted in Rust. The appsink keeps at most two buffers and drops
//! late ones, and the newest frame waits in a shared slot for the next paint.
//!
//! **Nothing autoplays, and nothing is opened before it is asked for.** The popup calls
//! [`Player::open`] only on the first Space / `:play`, and straight away [`Player::toggle`]s
//! it, so no still frame is ever shown before play. `open` itself leaves the pipeline at
//! `Paused` (which prerolls the first frame and plays no sound); `toggle` is what starts it.
//! Built only with the `media` feature (GStreamer); without it there is no player and the
//! popup says so.
//!
//! Written for clipborg rather than vendored: the crates.io GPUI video player pins a different
//! `gpui-pre` than ours. Painting a new `RenderImage` per frame uploads a texture each time,
//! so the previous one is dropped from the atlas right after the new one is painted
//! (`popup.rs`, `media_view`) — the same lifetime rule that player follows.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use crate::media_slot::PlayState;

/// One decoded frame, BGRA, tightly packed.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    /// Bumped per frame, so a painter can tell a new one from the one it already has.
    pub seq: u64,
}

pub struct Player {
    playbin: gst::Element,
    frame: Arc<Mutex<Option<Frame>>>,
    ended: bool,
    error: Option<String>,
}

impl Player {
    /// Load `uri` (`file://…` or `http(s)://…`) and preroll to `Paused`; it does not play.
    pub fn open(uri: &str) -> Result<Self> {
        gst::init().context("GStreamer")?;
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", uri)
            .build()
            .context("GStreamer's playbin (gst-plugins-base) is missing")?;
        let video = gst::parse::bin_from_description(
            "videoconvert ! videoscale ! appsink name=frames caps=video/x-raw,format=BGRA,pixel-aspect-ratio=1/1 max-buffers=2 drop=true",
            true,
        )
        .context("GStreamer's videoconvert / videoscale are missing")?;
        let sink = video
            .by_name("frames")
            .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
            .ok_or_else(|| anyhow!("appsink"))?;

        let frame: Arc<Mutex<Option<Frame>>> = Arc::new(Mutex::new(None));
        let slot = frame.clone();
        let take = move |sink: &gst_app::AppSink,
                         preroll: bool|
              -> Result<gst::FlowSuccess, gst::FlowError> {
            let sample = if preroll {
                sink.pull_preroll()
            } else {
                sink.pull_sample()
            }
            .map_err(|_| gst::FlowError::Eos)?;
            let caps = sample.caps().ok_or(gst::FlowError::Error)?;
            let s = caps.structure(0).ok_or(gst::FlowError::Error)?;
            let (w, h) = (
                s.get::<i32>("width").map_err(|_| gst::FlowError::Error)? as u32,
                s.get::<i32>("height").map_err(|_| gst::FlowError::Error)? as u32,
            );
            let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
            let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
            let want = (w as usize) * (h as usize) * 4;
            if map.len() < want {
                return Err(gst::FlowError::Error);
            }
            // a poisoned slot only ever holds a whole frame or none: keep using it
            let mut f = slot.lock().unwrap_or_else(|p| p.into_inner());
            let seq = f.as_ref().map_or(0, |f| f.seq + 1);
            *f = Some(Frame {
                width: w,
                height: h,
                data: map[..want].to_vec(),
                seq,
            });
            Ok(gst::FlowSuccess::Ok)
        };
        let take2 = take.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| take(s, false))
                .new_preroll(move |s| take2(s, true))
                .build(),
        );
        playbin.set_property("video-sink", &video);
        playbin
            .set_state(gst::State::Paused)
            .context("GStreamer could not open it")?;
        Ok(Self {
            playbin,
            frame,
            ended: false,
            error: None,
        })
    }

    pub fn frame(&self) -> Arc<Mutex<Option<Frame>>> {
        self.frame.clone()
    }

    pub fn playing(&self) -> bool {
        self.playbin.current_state() == gst::State::Playing
            || self.playbin.pending_state() == gst::State::Playing
    }

    /// For the status-line hint. `Loading` is a start that hasn't reached `Playing` yet from
    /// the beginning (the first Space, or a replay); a resume mid-clip counts as playing at
    /// once, so the hint doesn't blink on every unpause.
    pub fn state(&self) -> PlayState {
        // checked first: a player that failed to open sits in neither Playing nor a pending
        // Playing, and would otherwise read as "paused", offering to play what can't
        if self.error.is_some() {
            PlayState::Failed
        } else if self.ended {
            PlayState::Ended
        } else if self.playbin.current_state() == gst::State::Playing {
            PlayState::Playing
        } else if self.playbin.pending_state() != gst::State::Playing {
            PlayState::Paused
        } else if self.try_position().is_none_or(|p| p.is_zero()) {
            PlayState::Loading
        } else {
            PlayState::Playing
        }
    }

    /// Play / pause. At the end, play starts over.
    pub fn toggle(&mut self) {
        if self.playing() {
            let _ = self.playbin.set_state(gst::State::Paused);
        } else {
            if self.ended {
                self.ended = false;
                self.seek_to(Duration::ZERO);
            }
            if let Err(e) = self.playbin.set_state(gst::State::Playing) {
                self.error = Some(e.to_string());
            }
        }
    }

    /// Relative seek in milliseconds, clamped to the media. Does nothing while the position is
    /// unknown (still prerolling): seeking relative to a guessed 0 would jump to the start.
    pub fn seek(&mut self, ms: i64) {
        let Some(pos) = self.try_position().map(|p| p.as_millis() as i64) else {
            return;
        };
        let dur = self.duration().map_or(i64::MAX, |d| d.as_millis() as i64);
        self.ended = false;
        self.seek_to(Duration::from_millis((pos + ms).clamp(0, dur.max(0)) as u64));
    }

    fn seek_to(&self, at: Duration) {
        let _ = self.playbin.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
            gst::ClockTime::from_nseconds(at.as_nanos() as u64),
        );
    }

    pub fn toggle_mute(&self) {
        let muted: bool = self.playbin.property("mute");
        self.playbin.set_property("mute", !muted);
    }

    pub fn muted(&self) -> bool {
        self.playbin.property("mute")
    }

    /// The playback position, or `None` while GStreamer cannot say (prerolling).
    pub fn try_position(&self) -> Option<Duration> {
        self.playbin
            .query_position::<gst::ClockTime>()
            .map(|t| Duration::from_nanos(t.nseconds()))
    }

    /// For display: `0:00` while the position is unknown.
    pub fn position(&self) -> Duration {
        self.try_position().unwrap_or(Duration::ZERO)
    }

    pub fn duration(&self) -> Option<Duration> {
        self.playbin
            .query_duration::<gst::ClockTime>()
            .map(|t| Duration::from_nanos(t.nseconds()))
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Drain the bus: the end of the media pauses it (Space starts over), an error is kept
    /// for the status line. Called from paint and from the popup's tick while a player is
    /// open, so an end or error that arrives while paused is still seen; no thread of its own.
    pub fn poll(&mut self) {
        let Some(bus) = self.playbin.bus() else {
            return;
        };
        while let Some(msg) = bus.pop() {
            match msg.view() {
                gst::MessageView::Eos(_) => {
                    self.ended = true;
                    let _ = self.playbin.set_state(gst::State::Paused);
                }
                gst::MessageView::Error(e) => {
                    self.error = Some(e.error().to_string());
                }
                _ => {}
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

/// `m:ss` for the progress line.
pub fn fmt_time(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(fmt_time(Duration::from_millis(0)), "0:00");
        assert_eq!(fmt_time(Duration::from_millis(61_500)), "1:01");
        assert_eq!(fmt_time(Duration::from_secs(3600)), "60:00");
    }

    /// Decodes a real file without a window or a sound card: a synthetic clip made by
    /// GStreamer itself, prerolled (a frame arrives, nothing plays), then played muted.
    #[test]
    fn prerolls_without_playing_then_plays() {
        gst::init().unwrap();
        let dir = std::env::temp_dir().join(format!("clipborg-player-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.webm");
        let make = gst::parse::launch(&format!(
            "videotestsrc num-buffers=20 ! video/x-raw,width=64,height=48,framerate=10/1 ! vp8enc ! webmmux ! filesink location={}",
            file.display()
        ));
        let make = match make {
            Ok(m) => m,
            // CI installs the plugins, so a missing one there is a broken job, not a skip
            Err(e) if std::env::var_os("CI").is_some() => {
                panic!("CI must provide vp8enc and webmmux for the decode test: {e}")
            }
            Err(_) => {
                eprintln!("skipping: no vp8enc/webmmux");
                return;
            }
        };
        make.set_state(gst::State::Playing).unwrap();
        let bus = make.bus().unwrap();
        bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(10),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        make.set_state(gst::State::Null).unwrap();

        let mut p = Player::open(&format!("file://{}", file.display())).unwrap();
        // preroll: a still frame, paused, nothing playing
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while p.frame.lock().unwrap().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        {
            let f = p.frame.lock().unwrap();
            let f = f.as_ref().expect("a prerolled frame");
            assert_eq!((f.width, f.height), (64, 48));
            assert_eq!(f.data.len(), 64 * 48 * 4);
        }
        assert!(!p.playing());
        p.toggle_mute();
        assert!(p.muted());
        p.toggle();
        std::thread::sleep(Duration::from_millis(400));
        p.poll();
        let seq = p.frame.lock().unwrap().as_ref().unwrap().seq;
        assert!(seq > 0, "frames kept coming while playing");
        p.toggle();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!p.playing());
        drop(p);
        std::fs::remove_dir_all(dir).ok();
    }

    /// A file that can't be decoded is Failed, not Paused: the status line must not offer
    /// "⏸ paused · Ctrl+Space play" for it.
    #[test]
    fn an_undecodable_file_is_failed_not_paused() {
        gst::init().unwrap();
        let dir = std::env::temp_dir().join(format!("clipborg-player-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("broken.mp4");
        std::fs::write(&file, b"\0\0\0\x20ftypisom-then-nothing-playable").unwrap();
        let Ok(mut p) = Player::open(&format!("file://{}", file.display())) else {
            // refusing at open is fine too: there's no player to call paused
            return;
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while p.error().is_none() && std::time::Instant::now() < deadline {
            p.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(p.error().is_some(), "a garbage file must report an error");
        assert_eq!(p.state(), PlayState::Failed);
        assert_eq!(p.state().hint(), "");
        drop(p);
        std::fs::remove_dir_all(dir).ok();
    }
}
