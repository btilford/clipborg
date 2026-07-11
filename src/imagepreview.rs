use ratatui_image::Resize;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;

/// Wraps the one-time terminal graphics-protocol detection (`Picker`) and decodes images
/// lazily, only when the selected entry is actually an image — decoding+resizing is not
/// free and must not happen on every frame.
pub struct ImagePreview {
    picker: Picker,
}

impl ImagePreview {
    /// Queries the terminal for graphics protocol support. Per `ratatui-image`'s docs this
    /// must be called after entering the alternate screen but before reading terminal
    /// events — callers must construct this after `EnterAlternateScreen`, before the event
    /// loop starts.
    pub fn new() -> Self {
        let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
        Self { picker }
    }

    /// Decodes `path` and wraps it in a fresh stateful protocol. Returns `None` on any
    /// decode error (missing file, corrupt image, unsupported format) — the detail pane
    /// falls back to the plain `[path]` text in that case.
    pub fn load(&self, path: &str) -> Option<StatefulProtocol> {
        let image = image::ImageReader::open(path).ok()?.decode().ok()?;
        Some(self.picker.new_resize_protocol(image))
    }
}

pub const RESIZE: Resize = Resize::Fit(None);
