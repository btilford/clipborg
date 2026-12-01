use image::DynamicImage;
use ratatui_image::Resize;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};

/// Longest edge, in pixels, an image is downscaled to before it reaches the terminal
/// protocol. The detail pane is a few hundred cells at most; a 4K source costs ~7ms to
/// encode full-res and <1ms once thumbnailed, and `Resize::Fit` scales it again anyway.
const MAX_PREVIEW_PX: u32 = 1024;

/// How many encoded previews to keep. Re-selecting a cached entry is ~2µs instead of a
/// ~45ms decode+encode; a handful covers the entries reachable by a few keypresses.
const CACHE_CAP: usize = 8;

/// Wraps the one-time terminal graphics-protocol detection (`Picker`) plus a decode worker
/// thread. Decoding a multi-megapixel image takes tens of milliseconds — far too long for
/// the draw thread — so `get` hands the path to the worker and picks the result up on a
/// later loop iteration.
pub struct ImagePreview {
    picker: Picker,
    tx: Sender<Request>,
    rx: Receiver<Response>,
    /// Encoded protocols by entry id, with insertion order for eviction.
    cache: HashMap<i64, StatefulProtocol>,
    order: Vec<i64>,
    /// Entries whose decode failed — remembered so a broken path isn't re-queued every draw.
    failed: HashSet<i64>,
    /// Entry id currently in flight with the worker, if any.
    pending: Option<i64>,
}

struct Request {
    id: i64,
    path: String,
}

struct Response {
    id: i64,
    image: Option<DynamicImage>,
}

/// Outcome of asking for an entry's preview.
pub enum Preview<'a> {
    Ready(&'a mut StatefulProtocol),
    Loading,
    Failed,
}

impl ImagePreview {
    /// Queries the terminal for graphics protocol support. Per `ratatui-image`'s docs this
    /// must be called after entering the alternate screen but before reading terminal
    /// events — callers must construct this after `EnterAlternateScreen`, before the event
    /// loop starts.
    pub fn new() -> Self {
        Self::with_picker(Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks()))
    }

    /// Like `new`, with a given picker instead of one queried from the terminal (tests).
    pub fn with_picker(picker: Picker) -> Self {
        let (req_tx, req_rx) = channel::<Request>();
        let (res_tx, res_rx) = channel::<Response>();
        std::thread::spawn(move || {
            while let Ok(Request { id, path }) = req_rx.recv() {
                let image = decode_downscaled(&path);
                if res_tx.send(Response { id, image }).is_err() {
                    break;
                }
            }
        });
        Self {
            picker,
            tx: req_tx,
            rx: res_rx,
            cache: HashMap::new(),
            order: Vec::new(),
            failed: HashSet::new(),
            pending: None,
        }
    }

    /// clipborg's icon as an image protocol for the tab row, or `None` on a terminal with no
    /// graphics protocol: there the fallback is half-block characters, and at one row tall
    /// that is two smudges, not an icon.
    pub fn brand_icon(&self) -> Option<StatefulProtocol> {
        if self.picker.protocol_type() == ratatui_image::picker::ProtocolType::Halfblocks {
            return None;
        }
        let png = include_bytes!("../assets/icons/header/flat-64.png");
        let img = image::load_from_memory(png).ok()?;
        Some(self.picker.new_resize_protocol(img))
    }

    /// Returns the cached protocol for `id`, or queues a decode of `path` and reports
    /// `Loading`. Requests are keyed by entry id, so scrolling back onto an entry whose
    /// decode is already in flight does not queue a second one.
    pub fn get(&mut self, id: i64, path: &str) -> Preview<'_> {
        self.drain();
        if self.failed.contains(&id) {
            return Preview::Failed;
        }
        if !self.cache.contains_key(&id) {
            if self.pending != Some(id) {
                self.pending = Some(id);
                let _ = self.tx.send(Request {
                    id,
                    path: path.to_string(),
                });
            }
            return Preview::Loading;
        }
        match self.cache.get_mut(&id) {
            Some(proto) => Preview::Ready(proto),
            None => Preview::Failed,
        }
    }

    /// True while a decode is outstanding — the event loop shortens its poll timeout so the
    /// image appears as soon as it lands instead of up to a full tick later.
    pub fn is_loading(&self) -> bool {
        self.pending.is_some()
    }

    /// Moves any finished decodes from the worker into the cache.
    fn drain(&mut self) {
        while let Ok(Response { id, image }) = self.rx.try_recv() {
            if self.pending == Some(id) {
                self.pending = None;
            }
            match image {
                Some(image) => {
                    let proto = self.picker.new_resize_protocol(image);
                    self.insert(id, proto);
                }
                None => {
                    self.failed.insert(id);
                }
            }
        }
    }

    fn insert(&mut self, id: i64, proto: StatefulProtocol) {
        if self.cache.insert(id, proto).is_none() {
            self.order.push(id);
        }
        while self.order.len() > CACHE_CAP {
            let evicted = self.order.remove(0);
            self.cache.remove(&evicted);
        }
    }
}

/// Decodes and downscales on the worker thread. `None` on any error (missing file, corrupt
/// image, unsupported format) — the detail pane falls back to the plain `[path]` text.
fn decode_downscaled(path: &str) -> Option<DynamicImage> {
    let image = image::ImageReader::open(path).ok()?.decode().ok()?;
    // `thumbnail` would also *upscale* a small image into the box, wasting encode work on
    // interpolated pixels — only shrink.
    if image.width() > MAX_PREVIEW_PX || image.height() > MAX_PREVIEW_PX {
        return Some(image.thumbnail(MAX_PREVIEW_PX, MAX_PREVIEW_PX));
    }
    Some(image)
}

pub const RESIZE: Resize = Resize::Fit(None);

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(name: &str, w: u32, h: u32) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("clipborg-test-{}-{name}.png", std::process::id()));
        DynamicImage::new_rgb8(w, h).save(&path).unwrap();
        path
    }

    #[test]
    fn oversized_image_is_downscaled_but_small_one_is_left_alone() {
        let big = write_png("big", 3000, 1500);
        let out = decode_downscaled(big.to_str().unwrap()).unwrap();
        assert_eq!((out.width(), out.height()), (MAX_PREVIEW_PX, 512));
        let _ = std::fs::remove_file(&big);

        let small = write_png("small", 64, 32);
        let out = decode_downscaled(small.to_str().unwrap()).unwrap();
        assert_eq!((out.width(), out.height()), (64, 32));
        let _ = std::fs::remove_file(&small);
    }

    #[test]
    fn missing_file_decodes_to_none() {
        assert!(decode_downscaled("/nonexistent/nope.png").is_none());
    }
}
