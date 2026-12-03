use anyhow::{Context, Result, anyhow};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::actions::Action;

/// The override layer, always alongside the base file. One well-known name rather than a
/// `conf.d/` directory: there is exactly one override layer, so there is no ordering
/// question a directory would answer.
const LOCAL_FILE: &str = "config.local.toml";

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Terminal emulator for `terminal`-mode actions. Falls back to `$TERMINAL`,
    /// then `ghostty`. Does not affect `open`-mode actions — those go through
    /// xdg-open, which picks a terminal from the mimeapps/xdg-terminals config.
    pub terminal: Option<String>,
    pub storage: Storage,
    pub retention: Retention,
    pub capture: Capture,
    pub filters: Filters,
    pub actions: Vec<Action>,
    pub theme: ThemeConfig,
    pub features: Features,
    pub tui: TuiConfig,
    pub llm: crate::llm::LlmConfig,
    pub remote: Remote,
}

pub use clipborg_ipc::RemoteMode;

/// Remote content in previews: what clipborg may download, and under which rules. **Off by
/// default**: previewing a copied tracking pixel must not tell its host what you copied.
///
/// Only the daemon reads the network (the `fetch` op, [`crate::remote`]); the front-ends get
/// local files back. The modes are served by the `config` op so both GUIs obey one switch;
/// the host lists and limits are the daemon's business and are not.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Remote {
    /// Markdown / `<img>` images in a text clip's preview.
    pub preview_images: RemoteMode,
    /// When non-empty, the **only** hosts fetched from (each entry also matches its
    /// subdomains). A listed host is also exempt from the private-address rule, which is how
    /// a LAN server is opted in.
    pub allow_hosts: Vec<String>,
    /// Never fetched from, with their subdomains. Wins over `allow_hosts`.
    pub deny_hosts: Vec<String>,
    /// Per-URL limit for the whole request, redirects included.
    pub timeout_secs: u64,
    /// Largest body one URL may return.
    pub max_bytes: u64,
    /// Bound on everything cached under `<image_dir>/remote/`; the oldest files go first.
    pub cache_max_bytes: u64,
    /// URL clips: a viewport screenshot of the page plus its title / site / description.
    pub page_thumbnails: RemoteMode,
    /// The browser that takes page thumbnails: a name on `PATH` or an absolute path. Unset =
    /// the first of chromium / google-chrome / brave on `PATH`; none = the page's `og:image`.
    pub screenshot_browser: Option<String>,
    /// Replaces the built-in Chromium-family arguments, for a browser with other flags. One
    /// argv element each, never through a shell; placeholders `{url}` `{out}` `{width}`
    /// `{height}` `{profile}` (a throwaway profile directory), also inside an argument. The
    /// daemon still prepends `--host-resolver-rules` pinning the checked address (dropping the
    /// template's own), so the browser must accept that Chromium flag.
    pub screenshot_args: Vec<String>,
    /// CSS width the page is laid out at (1280, 1366, 1440 or 1920); the height follows the
    /// preview pane's shape.
    pub screenshot_width: u32,
    /// Kill the browser after this long.
    pub screenshot_timeout_secs: u64,
    /// Remote video / audio for URL clips, resolved by `yt-dlp`. `off` or `ask` only: media is
    /// fetched when you press Space (or `:play`) in the preview, never on selection, and it
    /// never autoplays.
    pub media: RemoteMode,
    /// `download` (default): the daemon downloads the media into the cache and the GUI plays
    /// the local file, so no GUI touches the network. `stream`: the daemon only resolves a
    /// stream URL (`yt-dlp -g`) and the GUI's player fetches it — quicker to start, but the
    /// player's own requests are outside the address rules. In both, the rules cover the page
    /// URL only: yt-dlp follows redirects and embedded media URLs on its own.
    pub media_delivery: MediaDelivery,
    /// The `yt-dlp` to run: a name on `PATH` or an absolute path.
    pub ytdlp: String,
    /// The `ffmpeg` yt-dlp merges separate video and audio with (`download` only): a name on
    /// `PATH` or an absolute path. Without it a download is one file with both, or audio only.
    pub ffmpeg: String,
    /// Largest media file downloaded (and cached); at most `cache_max_bytes`.
    pub media_max_bytes: u64,
    /// Tallest video format allowed (a hard limit; with none that short, audio only).
    pub media_height: u32,
    /// Kill `yt-dlp` after this long.
    pub media_timeout_secs: u64,
    /// URL clips: save the page's title / site / description on the entry (fetched metadata:
    /// it never overwrites a value you set). `ask` = when you load the card (Ctrl+I /
    /// `:fetch`) or run `clipborg meta refetch`; `on` = also in the background when a URL is
    /// copied. HTML (or a video host's oEmbed) only: no browser, no images.
    pub metadata: RemoteMode,
    /// Extra site rules for the subcategory (`video/youtube`, …), checked before the built-in
    /// video hosts. No network: the URL alone decides.
    pub sites: Vec<SiteRule>,
}

/// `[[remote.sites]] host = "tube.example.org", path = "/w/", subcategory = "video/peertube"`
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SiteRule {
    /// Matches the host and its subdomains.
    pub host: String,
    /// Only URLs whose path starts with this.
    #[serde(default)]
    pub path: Option<String>,
    /// `kind/site`: lowercase letters, digits, `-` and `.`, at most one `/`.
    pub subcategory: String,
}

/// How remote media reaches the GUI's player.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MediaDelivery {
    #[default]
    Download,
    Stream,
}

impl Default for Remote {
    fn default() -> Self {
        Self {
            preview_images: RemoteMode::Off,
            allow_hosts: Vec::new(),
            deny_hosts: Vec::new(),
            timeout_secs: 5,
            max_bytes: 8 * 1024 * 1024,
            cache_max_bytes: 128 * 1024 * 1024,
            page_thumbnails: RemoteMode::Off,
            screenshot_browser: None,
            screenshot_args: Vec::new(),
            screenshot_width: 1280,
            screenshot_timeout_secs: 20,
            media: RemoteMode::Off,
            media_delivery: MediaDelivery::Download,
            ytdlp: "yt-dlp".into(),
            ffmpeg: "ffmpeg".into(),
            media_max_bytes: 100 * 1024 * 1024,
            media_height: 720,
            media_timeout_secs: 120,
            metadata: RemoteMode::Off,
            sites: Vec::new(),
        }
    }
}

impl Remote {
    fn validate(&self) -> Result<()> {
        for (key, hosts) in [
            ("allow_hosts", &self.allow_hosts),
            ("deny_hosts", &self.deny_hosts),
        ] {
            for h in hosts {
                let ok = !h.is_empty()
                    && h.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
                    && !h.starts_with('.');
                if !ok {
                    anyhow::bail!(
                        "remote.{key}: {h:?} is not a host name (write `example.com`, no scheme, path or `*.`)"
                    );
                }
            }
        }
        if !(1..=120).contains(&self.timeout_secs) {
            anyhow::bail!(
                "remote.timeout_secs must be 1..=120, got {}",
                self.timeout_secs
            );
        }
        if self.max_bytes == 0 {
            anyhow::bail!("remote.max_bytes must be more than 0");
        }
        if self.cache_max_bytes < self.max_bytes {
            anyhow::bail!(
                "remote.cache_max_bytes ({}) must be at least remote.max_bytes ({})",
                self.cache_max_bytes,
                self.max_bytes
            );
        }
        if ![1280, 1366, 1440, 1920].contains(&self.screenshot_width) {
            anyhow::bail!(
                "remote.screenshot_width must be 1280, 1366, 1440 or 1920, got {}",
                self.screenshot_width
            );
        }
        if !(1..=120).contains(&self.screenshot_timeout_secs) {
            anyhow::bail!(
                "remote.screenshot_timeout_secs must be 1..=120, got {}",
                self.screenshot_timeout_secs
            );
        }
        if let Some(b) = &self.screenshot_browser
            && b.trim().is_empty()
        {
            anyhow::bail!("remote.screenshot_browser is empty (leave it out to auto-detect)");
        }
        if self.media == RemoteMode::On {
            anyhow::bail!(
                "remote.media = \"on\" is not a mode: media is only ever fetched when you ask (Space or :play in the preview), so use \"ask\""
            );
        }
        for s in &self.sites {
            let host_ok = !s.host.is_empty()
                && s.host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
                && !s.host.starts_with('.');
            if !host_ok {
                anyhow::bail!(
                    "remote.sites: {:?} is not a host name (write `example.com`, no scheme or path)",
                    s.host
                );
            }
            if s.path.as_deref().is_some_and(|p| !p.starts_with('/')) {
                anyhow::bail!("remote.sites: path {:?} must start with /", s.path);
            }
            if !crate::sites::valid_subcategory(&s.subcategory) {
                anyhow::bail!(
                    "remote.sites: subcategory {:?} must look like video/example (lowercase, one /)",
                    s.subcategory
                );
            }
        }
        if self.ytdlp.trim().is_empty() {
            anyhow::bail!("remote.ytdlp is empty (the default is \"yt-dlp\")");
        }
        if self.ffmpeg.trim().is_empty() {
            anyhow::bail!("remote.ffmpeg is empty (the default is \"ffmpeg\")");
        }
        if self.media_max_bytes == 0 || self.media_max_bytes > self.cache_max_bytes {
            anyhow::bail!(
                "remote.media_max_bytes must be more than 0 and at most remote.cache_max_bytes ({})",
                self.cache_max_bytes
            );
        }
        if !(144..=4320).contains(&self.media_height) {
            anyhow::bail!(
                "remote.media_height must be 144..=4320, got {}",
                self.media_height
            );
        }
        if !(5..=1800).contains(&self.media_timeout_secs) {
            anyhow::bail!(
                "remote.media_timeout_secs must be 5..=1800, got {}",
                self.media_timeout_secs
            );
        }
        if !self.screenshot_args.is_empty() {
            for a in &self.screenshot_args {
                let mut rest = a.as_str();
                while let Some(i) = rest.find('{') {
                    let Some(j) = rest[i..].find('}') else { break };
                    let name = &rest[i + 1..i + j];
                    if !["url", "out", "width", "height", "profile"].contains(&name) {
                        anyhow::bail!(
                            "remote.screenshot_args: unknown placeholder {{{name}}} in {a:?} (known: {{url}} {{out}} {{width}} {{height}} {{profile}})"
                        );
                    }
                    rest = &rest[i + j + 1..];
                }
            }
            for needed in ["{url}", "{out}"] {
                if !self.screenshot_args.iter().any(|a| a.contains(needed)) {
                    anyhow::bail!("remote.screenshot_args must contain {needed}");
                }
            }
        }
        Ok(())
    }
}

/// What's switched on. **Global by construction** — every one of these is a capability a user
/// would name, so every one has to be visible to both front-ends. The terminal-only knobs live
/// in `[tui]`; nothing here belongs there.
///
/// Defaults are all-on: an empty config behaves exactly as clipborg did before this section
/// existed.
///
/// Turning a feature off is **subtractive, not an error**. The config that mentions a disabled
/// feature still loads, and `validate` skips the checks that only matter when it's on. That is
/// what lets one committed base config describe every machine while the local layer switches
/// off whatever *this* machine lacks.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Features {
    /// Vim/nvim register ingest. The capability, not the presentation: the terminal surfaces
    /// it as the `R` popup and the quickshell dialog as a tab, and each decides that for
    /// itself. Off means neither offers it.
    pub registers: bool,
    pub pinning: bool,
    /// The action menu. Off means `[[actions]]` is ignored entirely.
    pub actions: bool,
    /// App/content/title blocklists. Off means the user's own lists are ignored.
    ///
    /// It does NOT disable the two protections clipborg applies on its own behalf: a
    /// password manager's offer is never read, and `filters.skip_secrets` still drops a
    /// clip that is literally a forge token. Both have their own switch — the second is
    /// `skip_secrets = false` — so turning either off stays an explicit act rather than a
    /// side effect of disabling a feature.
    pub filters: bool,
    pub llm: LlmFeatures,
}

impl Default for Features {
    fn default() -> Self {
        Self {
            registers: true,
            pinning: true,
            actions: true,
            filters: true,
            llm: LlmFeatures::default(),
        }
    }
}

/// The LLM cluster. Its own table rather than five `llm_*` keys — it is the one group big
/// enough that a flat namespace would just be a prefix repeated five times.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmFeatures {
    /// Master switch. Off hides every LLM affordance in both front-ends, whatever the
    /// sub-flags say.
    pub enabled: bool,
    /// Subprocess backends (`[[llm.harnesses]]`).
    pub harnesses: bool,
    /// HTTPS providers (`[[llm.providers]]`).
    pub api: bool,
    pub tmux: bool,
    pub foreground: bool,
    /// Open the composed prompt in `$EDITOR` before sending.
    pub edit_before_send: bool,
    /// The runtime backend override. Off means a prompt always runs on the backend it
    /// configures, and no picker is offered.
    pub backend_picker: bool,
}

impl Default for LlmFeatures {
    fn default() -> Self {
        Self {
            enabled: true,
            harnesses: true,
            api: true,
            tmux: true,
            foreground: true,
            edit_before_send: true,
            backend_picker: true,
        }
    }
}

/// A content-type tab in the TUI's tab bar, as config spells it. Every field but `id` is
/// optional, so changing one thing about a builtin tab doesn't mean restating the whole tab:
///
/// ```toml
/// [[tui.tabs]]
/// id = "colors"
/// enabled = false     # drop the tab
///
/// [[tui.tabs]]
/// id = "urls"
/// label = "links"     # keep its categories and by_host, rename it
/// ```
///
/// An unrecognized `id` appends a new tab, which then needs `label` and `categories` — there
/// is no builtin to inherit them from.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Tab {
    pub id: String,
    pub label: Option<String>,
    /// Comma-list of entry categories; `""` means all of them. Some tabs span several —
    /// "images" is a pasted bitmap *and* a path to an image file, which are different
    /// categories but the same thing to a user.
    pub categories: Option<String>,
    /// Group this tab's entries by hostname (the urls tab).
    pub by_host: Option<bool>,
    /// Unset = on. `false` removes the tab.
    pub enabled: Option<bool>,
}

/// A tab with every field settled: what the list pane actually draws. Separate from `Tab`
/// because config's job is to say what *changes*, and a renderer's job needs it all resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedTab {
    pub id: String,
    pub label: String,
    pub categories: String,
    pub by_host: bool,
}

/// The TUI's tab bar, before config has its say. Was a `const TABS` in `src/tui/`; it lives
/// here now only so that config can override it, not because anything outside the terminal
/// reads it.
///
/// There is no registers tab: the terminal reaches live nvim registers through the `R` popup,
/// which is a different thing from clipboard history and renders nothing like it. The
/// quickshell dialog does surface them as a tab — that is its own UX call, made in its own
/// QML. What the two front-ends must agree on is `[features] registers`, the capability.
fn builtin_tabs() -> Vec<ResolvedTab> {
    let tab = |id: &str, label: &str, categories: &str| ResolvedTab {
        id: id.into(),
        label: label.into(),
        categories: categories.into(),
        by_host: false,
    };
    vec![
        tab("all", "all", ""),
        tab("text", "📝 text", "text"),
        tab("code", "💻 code", "code"),
        ResolvedTab {
            by_host: true,
            ..tab("urls", "🔗 urls", "url")
        },
        tab("images", "🖼 images", "image,image-path"),
        tab("files", "🗂 files", "files,file-path"),
        tab("colors", "🎨 colors", "color"),
        tab("emails", "✉ emails", "email"),
    ]
}

/// Settings only the terminal front-end reads.
///
/// The line between this and the global sections is **capability vs. presentation**. A global
/// section says what clipborg *can do* — what it captures, what backends exist, what features
/// are on — and both front-ends honour it (the quickshell dialog gets it over IPC, since it
/// never reads this file). `[tui]` says what the terminal *draws*, and nothing outside the
/// terminal has any business reading it.
///
/// The tab bar is presentation, so it lives here. The quickshell dialog has its own tab bar in
/// its own QML — that is *its* UX, not a copy of this one. What the two genuinely share is
/// `[features]`: whether register ingest is on at all is a capability, and both must agree on
/// it. Whether registers are reached by a tab or by a keypress is each front-end's own call.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TuiConfig {
    pub icons: Icons,
    /// Overrides and additions to the builtin content-type tabs.
    pub tabs: Vec<Tab>,
    /// Draw clipborg's icon at the start of the tab row. Only on a terminal with a graphics
    /// protocol (kitty, sixel, iTerm2) — the half-block fallback is unreadable at one row.
    pub brand_icon: bool,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            icons: Icons::default(),
            tabs: Vec::new(),
            brand_icon: true,
        }
    }
}

/// App glyphs for the TUI list. **Terminal-only, by design.** A glyph is a workaround for
/// a terminal not being able to draw a real icon — the quickshell dialog (and any future
/// GUI) resolves the actual app icon from the platform and must not read this. Hence
/// `[tui.icons]` rather than a top-level section.
///
/// The builtin table (`tui/appicon.rs`) covers common apps; this extends and overrides it,
/// since no builtin table will ever know every app.
///
/// ```toml
/// [tui.icons]
/// fallback = ""          # glyph for apps with no match; "" renders nothing
///
/// [tui.icons.apps]
/// zed = ""          # bare app_id
/// "com.example.Thing" = "🦀"  # reverse-DNS id: matched on its most specific segment,
///                             # so `thing = "🦀"` is equivalent
/// ```
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Icons {
    /// app id -> glyph. Keys are normalized the same way app_class is, so a bare id and
    /// its reverse-DNS form are the same key.
    pub apps: std::collections::HashMap<String, String>,
    /// Glyph for an app with no builtin and no override. `None` keeps the builtin
    /// generic-window glyph; `Some("")` renders nothing at all.
    pub fallback: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub db_path: Option<PathBuf>,
    pub image_dir: Option<PathBuf>,
    pub max_text_bytes: usize,
    /// Images larger than this are not captured. Separate from `max_text_bytes` because a
    /// screenshot is routinely tens of megabytes and a text clip that size is a mistake; and
    /// it has to exist at all because a source can offer an image of any size, which the
    /// daemon would otherwise buffer whole.
    pub max_image_bytes: usize,
}

impl Default for Storage {
    fn default() -> Self {
        Self {
            db_path: None,
            image_dir: None,
            max_text_bytes: 1024 * 1024,
            max_image_bytes: 64 * 1024 * 1024,
        }
    }
}

impl Storage {
    /// The storage paths must be absolute (after `~`): a relative one would resolve against
    /// whatever directory the daemon happened to start in, and quietly create a database or
    /// image directory there. That includes one an empty `${VAR:-}` left relative.
    fn validate(&self) -> Result<()> {
        for (key, path) in [("db_path", &self.db_path), ("image_dir", &self.image_dir)] {
            if let Some(p) = path
                && !expand_home(p).is_absolute()
            {
                anyhow::bail!(
                    "storage.{key} must be an absolute path (or start with `~/`), got {}",
                    p.display()
                );
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Retention {
    pub max_text_entries: u64,
    pub max_image_entries: u64,
    pub max_file_entries: u64,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            max_text_entries: 5000,
            max_image_entries: 10,
            max_file_entries: 10,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capture {
    pub dedup_window_secs: i64,
    /// Which kinds the daemon ingests. These live here rather than in `[features]` so that
    /// every statement about capture is in the one section — a `[features] capture_images`
    /// would split the subject across two tables to satisfy a naming scheme.
    pub text: bool,
    pub images: bool,
    pub files: bool,
    /// **macOS only, and it really is a poll.** `NSPasteboard` has no change notification —
    /// none, not a private one — so the daemon asks `changeCount` on a timer. Wayland gets a
    /// real selection event and ignores this value entirely.
    ///
    /// Lower means a clip is noticed sooner and is less likely to be missed if an app replaces
    /// the clipboard twice in quick succession; higher means fewer wakeups. `changeCount` is an
    /// integer read, not a content read, so the cost is small either way.
    pub poll_interval_ms: u64,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            dedup_window_secs: 5,
            text: true,
            images: true,
            files: true,
            poll_interval_ms: 400,
        }
    }
}

impl Capture {
    /// The shortest poll interval honoured. Zero would make the macOS watcher a busy loop on
    /// one core; anything under this buys nothing a person could notice.
    pub const MIN_POLL_INTERVAL_MS: u64 = 50;

    /// Raise a too-short `poll_interval_ms` to the floor, and say so.
    fn clamp_poll_interval(&mut self) {
        if self.poll_interval_ms < Self::MIN_POLL_INTERVAL_MS {
            tracing::warn!(
                configured = self.poll_interval_ms,
                used = Self::MIN_POLL_INTERVAL_MS,
                "capture.poll_interval_ms is below the minimum; using the minimum"
            );
            self.poll_interval_ms = Self::MIN_POLL_INTERVAL_MS;
        }
    }

    /// Whether an offer of this mime may be ingested. Applied to the offered mime *list*
    /// before one is chosen, not to the choice afterwards: a clipboard that offers both
    /// `image/png` and `text/plain` with images switched off should still capture the text,
    /// and filtering after the fact would drop the whole offer instead.
    pub fn allows_mime(&self, mime: &str) -> bool {
        if mime.starts_with("image/") {
            self.images
        } else if mime == "text/uri-list" {
            self.files
        } else {
            self.text
        }
    }
}

/// Lives in `clipborg-ipc`: the `config` op serves it, and the GUI resolves colours from it.
pub use clipborg_ipc::theme::ThemeConfig;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filters {
    pub apps: Vec<String>,
    pub content_regex: Vec<String>,
    pub title_regex: Vec<String>,
    /// Drop clips matching a known credential shape: the vendored betterleaks
    /// high-confidence rule set, ~225 token formats ([`crate::secrets`], generated by
    /// `scripts/gen-secret-patterns.py`). On by default.
    ///
    /// Separate from `content_regex` rather than seeded into it, because that array
    /// replaces wholesale when a local config restates it: anyone adding one pattern of
    /// their own would silently delete every built-in. This is a switch, not a list.
    pub skip_secrets: bool,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            apps: Vec::new(),
            content_regex: Vec::new(),
            title_regex: Vec::new(),
            skip_secrets: true,
        }
    }
}

impl Config {
    /// Base config plus the machine-local override next to it. Both optional; neither
    /// present is `Config::default()`.
    pub fn load() -> Result<Self> {
        let base = base_path()?;
        let local = base.with_file_name(LOCAL_FILE);
        Self::load_layered(&[base, local])
    }

    /// Split out so tests can drive it with temp paths — the merge rules are the thing
    /// worth testing, and they shouldn't need a home directory to exercise.
    ///
    /// Layers apply in order: later files override earlier ones. Missing files are skipped.
    pub fn load_layered(paths: &[PathBuf]) -> Result<Self> {
        let mut layers: Vec<(&Path, toml::Value)> = Vec::new();
        for path in paths {
            if !path.exists() {
                continue;
            }
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            let value =
                toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
            layers.push((path.as_path(), value));
        }
        if layers.is_empty() {
            return Ok(Self::default());
        }

        let mut merged = toml::Value::Table(toml::Table::new());
        for (_, value) in &layers {
            merged = merge(merged, value.clone());
        }

        // Features are read *before* expansion, and drive it: a switched-off subtree is not
        // expanded at all, so a base config naming `${ANTHROPIC_API_KEY}` loads quietly on
        // the machine whose local layer turns the api backend off — no warning about a key
        // that machine never meant to have.
        //
        // They are plain bools, so they need no expansion themselves.
        let features: Features = merged
            .get("features")
            .cloned()
            .map(toml::Value::try_into)
            .transpose()
            .map_err(|e: toml::de::Error| attribute(&e.to_string(), &layers))?
            .unwrap_or_default();

        let skip = disabled_paths(&features);
        let mut unset = Vec::new();
        expand_env(
            &mut merged,
            "",
            &skip,
            &|name| std::env::var(name).ok(),
            &mut unset,
        )?;
        // Only a secret may be left unset (it expands to empty and fails where it is used);
        // anything else unset is an error, not a silently emptied path or URL.
        let (secret, missing): (Vec<_>, Vec<_>) =
            unset.into_iter().partition(|u| is_secret_key(&u.at));
        if !missing.is_empty() {
            return Err(unset_error(&missing));
        }
        warn_unset(&secret);

        // Deserializing the *merged* value keeps `deny_unknown_fields` working, at the cost
        // of losing which file a bad key came from. `attribute` puts that back.
        let mut config: Config = merged
            .try_into()
            .map_err(|e: toml::de::Error| attribute(&e.to_string(), &layers))?;
        // `[features.llm]` is a different section from `[llm]`, but every gate it controls is
        // resolved inside `LlmConfig`. Hand it over once, here, so no caller has to remember
        // to consult both.
        config.llm.features = config.features.llm.clone();
        // Same for the storage cap: a harness answer bigger than this could never be stored.
        config.llm.max_output_bytes = config.storage.max_text_bytes;
        config.llm.validate()?;
        config.storage.validate()?;
        config.remote.validate()?;
        config.capture.clamp_poll_interval();
        Ok(config)
    }

    pub fn db_path(&self) -> Result<PathBuf> {
        if let Some(p) = &self.storage.db_path {
            return Ok(expand_home(p));
        }
        Ok(data_dir()?.join("db.sqlite3"))
    }

    pub fn image_dir(&self) -> Result<PathBuf> {
        if let Some(p) = &self.storage.image_dir {
            return Ok(expand_home(p));
        }
        Ok(data_dir()?.join("images"))
    }

    /// The TUI's tab bar: builtins with `[[tui.tabs]]` merged in by id, minus the ones
    /// switched off. Always at least one tab — emptying the bar entirely is taken as a
    /// mistake rather than a request, since there would be nothing left to draw.
    ///
    /// Field-wise merge rather than the whole-element replace `merged_actions` does, because a
    /// tab override is nearly always about *one* thing — rename this, drop that — and an
    /// `Action` override has to restate the action anyway to be a legal `Action`.
    pub fn tabs(&self) -> Vec<ResolvedTab> {
        let mut tabs = builtin_tabs();
        let mut disabled: Vec<&str> = Vec::new();

        for user in &self.tui.tabs {
            if user.enabled == Some(false) {
                disabled.push(&user.id);
                continue;
            }
            match tabs.iter_mut().find(|t| t.id == user.id) {
                Some(tab) => {
                    if let Some(label) = &user.label {
                        tab.label = label.clone();
                    }
                    if let Some(categories) = &user.categories {
                        tab.categories = categories.clone();
                    }
                    if let Some(by_host) = user.by_host {
                        tab.by_host = by_host;
                    }
                }
                // A new id has no builtin to inherit from, so it stands on what it states.
                None => tabs.push(ResolvedTab {
                    id: user.id.clone(),
                    label: user.label.clone().unwrap_or_else(|| user.id.clone()),
                    categories: user.categories.clone().unwrap_or_default(),
                    by_host: user.by_host.unwrap_or(false),
                }),
            }
        }

        tabs.retain(|t| !disabled.contains(&t.id.as_str()));
        if tabs.is_empty() {
            tabs.push(ResolvedTab {
                id: "all".into(),
                label: "all".into(),
                categories: String::new(),
                by_host: false,
            });
        }
        tabs
    }

    /// Built-in actions with `[[actions]]` overrides/additions from config merged in.
    /// Empty when the feature is off — the config is ignored, not rejected.
    pub fn all_actions(&self) -> Vec<Action> {
        if !self.features.actions {
            return Vec::new();
        }
        crate::actions::merged_actions(&self.actions)
    }

    /// Actions applicable to a specific entry (filtered by category).
    pub fn actions_for(&self, entry: &crate::db::Entry) -> Vec<Action> {
        let all = self.all_actions();
        crate::actions::applicable(&all, entry)
            .into_iter()
            .cloned()
            .collect()
    }

    /// The action `id` for `entry`, if its category offers it — what `act` may run. An
    /// action of another category is an error, not a run: a file action on a text clip
    /// would open `""`.
    pub fn action_for(&self, entry: &crate::db::Entry, id: &str) -> Result<Action> {
        let all = self.all_actions();
        let Some(action) = all.iter().find(|a| a.id == id) else {
            anyhow::bail!("no such action: {id}");
        };
        if crate::actions::applicable(std::slice::from_ref(action), entry).is_empty() {
            anyhow::bail!(
                "action {id} does not apply to a {:?} entry (see `actions` for the ones that do)",
                entry.category
            );
        }
        Ok(action.clone())
    }

    /// Compiled blocklists, or nothing at all when the feature is off. Still compiles the
    /// regexes when it's on, so a bad pattern is a load error either way it's used.
    pub fn compiled_filters(&self) -> Result<CompiledFilters> {
        // The built-in credential shapes are not part of the `filters` feature: that flag
        // governs the user's own blocklists, and a token is not something anyone meant to
        // keep. `skip_secrets = false` is the way to turn this off.
        let secrets = if self.filters.skip_secrets {
            crate::secrets::PATTERNS
                .iter()
                .map(LazySecret::new)
                .collect()
        } else {
            Vec::new()
        };
        if !self.features.filters {
            return Ok(CompiledFilters {
                secrets,
                ..CompiledFilters::default()
            });
        }
        let compile = |pats: &[String]| -> Result<Vec<Regex>> {
            pats.iter()
                .map(|p| Regex::new(p).with_context(|| format!("invalid filter regex: {p}")))
                .collect()
        };
        Ok(CompiledFilters {
            apps: self.filters.apps.clone(),
            content: compile(&self.filters.content_regex)?,
            title: compile(&self.filters.title_regex)?,
            secrets,
        })
    }
}

#[derive(Default)]
pub struct CompiledFilters {
    pub apps: Vec<String>,
    pub content: Vec<Regex>,
    pub title: Vec<Regex>,
    /// Built-in credential shapes. Compiled on demand — see [`LazySecret`].
    pub secrets: Vec<LazySecret>,
}

impl CompiledFilters {
    pub fn blocks_app(&self, app: &str) -> bool {
        self.apps.iter().any(|a| a.eq_ignore_ascii_case(app))
    }
    pub fn blocks_title(&self, title: &str) -> bool {
        self.title.iter().any(|r| r.is_match(title))
    }
    pub fn blocks_content(&self, content: &str) -> bool {
        self.content.iter().any(|r| r.is_match(content))
    }
    /// The id of the first built-in credential shape `content` matches, if any.
    ///
    /// Returns the id rather than a bool so the caller can say *which* shape it was
    /// without ever touching the content — a log line naming the clip would recreate the
    /// leak the filter exists to prevent.
    ///
    /// The lowercase copy is made once here rather than once per pattern, and only when
    /// there is a case-insensitive pattern to serve.
    pub fn secret_shape(&self, content: &str) -> Option<&'static str> {
        if self.secrets.is_empty() {
            return None;
        }
        let lowered = content.to_lowercase();
        self.secrets
            .iter()
            .find(|s| s.matches(content, &lowered))
            .map(|s| s.pattern.id)
    }
}

/// A built-in credential pattern whose regex is compiled the first time a clip could
/// plausibly match it.
///
/// Compiling every pattern eagerly measured 150 ms back at ~110 of them, which is
/// unnoticeable once in a daemon and unacceptable in `clipborg insert` — the nvim yank hook
/// runs it on every `y`.
/// The literal prefilter answers "could this match" without touching a regex engine, so
/// ordinary text compiles nothing; a clip that does carry a token pays for exactly the one
/// pattern it tripped.
///
/// A pattern that fails to compile is treated as non-matching and reported once, rather
/// than failing the capture: `secrets::tests::every_pattern_compiles` is what actually
/// guarantees the table is valid, and losing a whole clip at runtime over a bad regex
/// would be a worse trade than losing one rule.
#[derive(Debug)]
pub struct LazySecret {
    pattern: &'static crate::secrets::SecretPattern,
    compiled: std::sync::OnceLock<Option<Regex>>,
}

impl LazySecret {
    fn new(pattern: &'static crate::secrets::SecretPattern) -> Self {
        Self {
            pattern,
            compiled: std::sync::OnceLock::new(),
        }
    }

    fn matches(&self, content: &str, lowered: &str) -> bool {
        if !self.pattern.could_match(lowered) {
            return false;
        }
        self.compiled
            .get_or_init(|| match Regex::new(self.pattern.regex) {
                Ok(re) => Some(re),
                Err(e) => {
                    tracing::warn!(
                        rule = self.pattern.id,
                        "built-in secret pattern is invalid: {e}"
                    );
                    None
                }
            })
            .as_ref()
            .is_some_and(|re| re.is_match(content))
    }
}

/// clipborg's own data directory, where the default database and image directory live. Only
/// what is under it is clipborg's to re-mode (see [`crate::secure_fs::ensure_data_dir`]).
pub(crate) fn data_dir() -> Result<PathBuf> {
    Ok(crate::platform::data_dir()
        .context("no data dir")?
        .join("clipborg"))
}

/// `$CLIPBORG_CONFIG`, else the platform default (which honors `XDG_CONFIG_HOME` even on macOS —
/// see `platform::config_dir`). The local layer is always `config.local.toml` beside whatever
/// this resolves to.
///
/// On macOS without `XDG_CONFIG_HOME`, a config that exists only at `~/.config/clipborg/` is
/// used: see [`macos_dotconfig_fallback`].
pub(crate) fn base_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("CLIPBORG_CONFIG") {
        return Ok(PathBuf::from(p));
    }
    let primary = crate::platform::config_dir()
        .context("no config dir")?
        .join("clipborg/config.toml");
    #[cfg(target_os = "macos")]
    let primary = macos_dotconfig_fallback(
        primary,
        std::env::var_os("XDG_CONFIG_HOME").is_some_and(|v| !v.is_empty()),
        dirs::home_dir().map(|h| h.join(".config/clipborg/config.toml")),
    );
    Ok(primary)
}

/// The directory relative paths in the config (a prompt's `file`) resolve against: the one the
/// base config file is in.
pub(crate) fn base_dir() -> Result<PathBuf> {
    let base = base_path()?;
    Ok(base
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(".")))
}

/// A shell that exports `XDG_CONFIG_HOME=~/.config` finds the config there, and
/// `platform::config_dir` honors it. But anything launched outside a login shell (Finder,
/// Spotlight, a launchd agent) has no `XDG_*` and would look in `~/Library/Application Support`
/// instead, silently running on defaults while the real config sits in `~/.config`. So when the
/// variable is unset and only the dotfile location has a config, use that one. A config in the
/// platform location always wins, and so does an explicit `XDG_CONFIG_HOME`.
#[cfg(any(target_os = "macos", test))]
fn macos_dotconfig_fallback(primary: PathBuf, xdg_set: bool, dot: Option<PathBuf>) -> PathBuf {
    match dot {
        Some(dot) if !xdg_set && !primary.exists() && dot.exists() => dot,
        _ => primary,
    }
}

/// Deep-merge `over` onto `under`. Three rules, in full:
///
/// 1. Tables merge recursively — setting one key leaves its siblings alone.
/// 2. Arrays of tables that all carry a string `id` merge **by that id**: a matching element
///    is merged field-wise, a new id is appended. This is the rule that makes a local file
///    worth having — changing one prompt's model should not mean restating every prompt.
/// 3. Every other array replaces. There is no id to key on and no way to guess between
///    "add" and "instead of", so take the predictable answer.
///
/// An explicitly empty array always replaces, which is how you clear a base array.
fn merge(under: toml::Value, over: toml::Value) -> toml::Value {
    use toml::Value::{Array, Table};
    match (under, over) {
        (Table(mut under), Table(over)) => {
            for (key, over_val) in over {
                let merged = match under.remove(&key) {
                    Some(under_val) => merge(under_val, over_val),
                    None => over_val,
                };
                under.insert(key, merged);
            }
            Table(under)
        }
        (Array(under), Array(over)) => {
            if !over.is_empty() && keyed_by_id(&under) && keyed_by_id(&over) {
                Array(merge_by_id(under, over))
            } else {
                Array(over)
            }
        }
        (_, over) => over,
    }
}

fn keyed_by_id(items: &[toml::Value]) -> bool {
    items
        .iter()
        .all(|v| v.get("id").and_then(toml::Value::as_str).is_some())
}

fn merge_by_id(under: Vec<toml::Value>, over: Vec<toml::Value>) -> Vec<toml::Value> {
    let id_of = |v: &toml::Value| {
        v.get("id")
            .and_then(toml::Value::as_str)
            .map(str::to_string)
    };
    let mut out = under;
    for over_val in over {
        let id = id_of(&over_val);
        match out.iter_mut().find(|u| id_of(u) == id) {
            Some(slot) => *slot = merge(slot.clone(), over_val),
            None => out.push(over_val),
        }
    }
    out
}

/// Config subtrees belonging to a switched-off feature. Their strings are left exactly as
/// written — an unexpanded `${VAR}` in one is inert, because nothing reads it, and skipping
/// it keeps the unset-variable warning to keys this machine actually uses.
fn disabled_paths(features: &Features) -> Vec<&'static str> {
    let mut skip = Vec::new();
    if !features.actions {
        skip.push("actions");
    }
    if !features.filters {
        skip.push("filters");
    }
    if !features.llm.enabled {
        skip.push("llm");
        return skip; // the master switch subsumes the rest
    }
    if !features.llm.api {
        skip.push("llm.providers");
    }
    if !features.llm.harnesses {
        skip.push("llm.harnesses");
    }
    skip
}

/// Whether `at` names a key inside one of the disabled subtrees. Prefix match on a key path,
/// so `llm.providers` covers `llm.providers[0].api_key`.
fn is_skipped(at: &str, skip: &[&str]) -> bool {
    skip.iter().any(|prefix| {
        at == *prefix
            || at
                .strip_prefix(*prefix)
                .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
    })
}

/// Expand `${VAR}` in every string of the merged value. Strings-everywhere rather than a
/// list of fields: "strings expand, `$${` escapes" is one sentence where a field list goes
/// stale. What an *unset* variable means does depend on the key: see [`is_secret_key`].
///
/// `at` is the key path, recorded with each unset variable pushed onto `unset`. `lookup` is
/// injected so tests don't have to mutate the process environment.
fn expand_env(
    value: &mut toml::Value,
    at: &str,
    skip: &[&str],
    lookup: &dyn Fn(&str) -> Option<String>,
    unset: &mut Vec<UnsetVar>,
) -> Result<()> {
    if is_skipped(at, skip) {
        return Ok(());
    }
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table.iter_mut() {
                let path = if at.is_empty() {
                    key.clone()
                } else {
                    format!("{at}.{key}")
                };
                expand_env(child, &path, skip, lookup, unset)?;
            }
        }
        toml::Value::Array(items) => {
            for (i, child) in items.iter_mut().enumerate() {
                expand_env(child, &format!("{at}[{i}]"), skip, lookup, unset)?;
            }
        }
        toml::Value::String(s) => *s = expand_str(s, at, lookup, unset)?,
        _ => {}
    }
    Ok(())
}

/// An unset `${VAR}` met during expansion: the variable's name and the key path that
/// referenced it. Never a value: there isn't one, and neither the warning nor the error may
/// grow one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UnsetVar {
    name: String,
    at: String,
}

/// Keys an unset variable may leave empty. A secret is the one thing a config legitimately
/// references without every machine having it (the daemon never calls an LLM, so one missing
/// API key must not take clipboard history down; ADR-002). The empty value then fails where
/// it is used, naming the provider (`Provider::key`). Anywhere else an empty expansion is a
/// different value, not a missing one (`"${XDG_DATA_HOME}/clipborg"` would become
/// `/clipborg`), so an unset variable there is a load error. Matched on the last key segment.
const SECRET_KEYS: &[&str] = &["api_key"];

fn is_secret_key(at: &str) -> bool {
    let last = at.rsplit('.').next().unwrap_or(at);
    SECRET_KEYS.contains(&last)
}

/// The load error for unset variables outside a secret: each variable with the key paths that
/// referenced it, and the way out.
fn unset_error(missing: &[UnsetVar]) -> anyhow::Error {
    let mut names: Vec<&str> = missing.iter().map(|u| u.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let list: Vec<String> = names
        .iter()
        .map(|name| {
            let at: Vec<&str> = missing
                .iter()
                .filter(|u| u.name == *name)
                .map(|u| u.at.as_str())
                .collect();
            format!("{name} (at {})", at.join(", "))
        })
        .collect();
    anyhow!(
        "config references unset environment variable{}: {}. Set it, or give a default: \
         ${{{}:-…}} (an empty default, `${{VAR:-}}`, means \"may be unset\")",
        if names.len() == 1 { "" } else { "s" },
        list.join("; "),
        names[0]
    )
}

/// `~` and `~/…` become the home directory, for the path-valued keys (`storage.db_path`,
/// `storage.image_dir`). Anything else, or no home directory, is returned as written.
pub(crate) fn expand_home(p: &Path) -> PathBuf {
    match (p.strip_prefix("~"), dirs::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => p.to_path_buf(),
    }
}

/// One warning per unset secret, naming every key path that referenced it.
fn warn_unset(unset: &[UnsetVar]) {
    let mut names: Vec<&str> = unset.iter().map(|u| u.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        let at: Vec<&str> = unset
            .iter()
            .filter(|u| u.name == name)
            .map(|u| u.at.as_str())
            .collect();
        tracing::warn!(
            var = name,
            at = at.join(", "),
            "config references an unset environment variable for a secret; it is empty until set"
        );
    }
}

/// `${VAR}` → its value; `${VAR:-default}` → its value, or `default` when it is unset *or*
/// empty (shell semantics); `$${` → a literal `${` (action templates and filter regexes are
/// strings too, so they need a way out).
///
/// A default is expanded in turn, so defaults nest: `${XDG_DATA_HOME:-${HOME}/.local/share}`.
/// It is expanded only when it is used, and braces are matched, so a default may hold `${…}`
/// placeholders (but no other `}`). `$${` inside one is still the escape.
///
/// An unset `${VAR}` with no default expands to the empty string and is recorded in `unset`;
/// the caller decides what that means for the key (see [`is_secret_key`]). A name that isn't
/// an environment-variable name is an error here: that is how `${VAR-x}` (the shell's
/// colon-less form, not supported) and `${}` are caught instead of being read as unset.
fn expand_str(
    s: &str,
    at: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    unset: &mut Vec<UnsetVar>,
) -> Result<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(dollar) = rest.find('$') {
        out.push_str(&rest[..dollar]);
        let tail = &rest[dollar..];
        if let Some(after) = tail.strip_prefix("$${") {
            out.push_str("${");
            rest = after;
        } else if let Some(after) = tail.strip_prefix("${") {
            let end = closing_brace(after)
                .with_context(|| format!("`{at}`: unterminated `${{` in {s:?}"))?;
            let body = &after[..end];
            let (name, default) = match body.split_once(":-") {
                Some((name, default)) => (name, Some(default)),
                None => (body, None),
            };
            if !is_var_name(name) {
                anyhow::bail!(
                    "`{at}`: `${{{body}}}` is not a placeholder clipborg understands. Write \
                     `${{NAME}}` or `${{NAME:-default}}` (the colon is required), or `$${{` \
                     for a literal `${{`"
                );
            }
            match (lookup(name), default) {
                (Some(v), _) if !v.is_empty() => out.push_str(&v),
                (_, Some(default)) => out.push_str(&expand_str(default, at, lookup, unset)?),
                (Some(_), None) => {} // set but empty: the value is the empty string
                (None, None) => unset.push(UnsetVar {
                    name: name.to_string(),
                    at: at.to_string(),
                }),
            }
            rest = &after[end + 1..];
        } else {
            out.push('$');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// The index of the `}` that closes a placeholder whose body starts at `s[0]`. Nested `${`
/// count; `$${` (a literal) doesn't.
fn closing_brace(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let (mut depth, mut i) = (0usize, 0);
    while i < b.len() {
        if b[i..].starts_with(b"$${") {
            i += 3;
        } else if b[i..].starts_with(b"${") {
            depth += 1;
            i += 2;
        } else {
            if b[i] == b'}' {
                if depth == 0 {
                    return Some(i);
                }
                depth -= 1;
            }
            i += 1;
        }
    }
    None
}

/// An environment-variable name, POSIX-style: a letter or `_`, then letters, digits or `_`.
fn is_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Name the file a bad key came from. The common failure is a typo in the local file, and
/// "unknown field `icon`" with no path is a bad way to learn that.
fn attribute(msg: &str, layers: &[(&Path, toml::Value)]) -> anyhow::Error {
    let Some(field) = msg
        .split_once("unknown field `")
        .and_then(|(_, rest)| rest.split_once('`'))
        .map(|(name, _)| name)
    else {
        return anyhow!("{msg}");
    };

    let mut hits = Vec::new();
    for (path, value) in layers {
        let mut paths = Vec::new();
        find_key(value, field, "", &mut paths);
        hits.extend(
            paths
                .into_iter()
                .map(|key_path| format!("{} ({key_path})", path.display())),
        );
    }
    if hits.is_empty() {
        anyhow!("{msg}")
    } else {
        anyhow!("{msg}\n  in: {}", hits.join(", "))
    }
}

/// Every key path in `value` whose final segment is `field`.
fn find_key(value: &toml::Value, field: &str, at: &str, out: &mut Vec<String>) {
    let child_path = |key: &str| {
        if at.is_empty() {
            key.to_string()
        } else {
            format!("{at}.{key}")
        }
    };
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table {
                let path = child_path(key);
                if key == field {
                    out.push(path.clone());
                }
                find_key(child, field, &path, out);
            }
        }
        toml::Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                find_key(child, field, &format!("{at}[{i}]"), out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../examples/config.toml");

    /// The macOS `~/.config` fallback: only when `XDG_CONFIG_HOME` is unset, the platform file
    /// is missing, and the dotfile exists.
    #[test]
    fn macos_dotconfig_fallback_only_fills_a_gap() {
        let dir =
            std::env::temp_dir().join(format!("clipborg-cfg-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let primary = dir.join("platform.toml");
        let dot = dir.join("dot.toml");
        let pick = |xdg_set| macos_dotconfig_fallback(primary.clone(), xdg_set, Some(dot.clone()));

        // neither exists: the platform path, so `init` and the "not found" log name it
        assert_eq!(pick(false), primary);
        std::fs::write(&dot, "").unwrap();
        // only the dotfile exists: use it
        assert_eq!(pick(false), dot);
        // an explicit XDG_CONFIG_HOME is never second-guessed
        assert_eq!(pick(true), primary);
        // both exist: the platform location wins
        std::fs::write(&primary, "").unwrap();
        assert_eq!(pick(false), primary);
        assert_eq!(
            macos_dotconfig_fallback(primary.clone(), false, None),
            primary
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The shipped example must still parse. `deny_unknown_fields` makes this catch the
    /// example going stale: a renamed or deleted key fails here rather than silently
    /// doing nothing in a user's config.
    #[test]
    fn example_config_parses() {
        let config: Config =
            toml::from_str(EXAMPLE).expect("examples/config.toml must parse into Config");
        // And must be a config the loader would actually accept — an example that
        // documents an illegal combination is worse than no example.
        config
            .llm
            .validate()
            .expect("examples/config.toml must validate");
    }

    /// The example must document *every* key the code reads — the other direction of
    /// drift, where a new key is added and the example never learns about it.
    ///
    /// Serializing `Config::default()` wouldn't be enough: the toml serializer omits
    /// `None`, so every `Option` key would vanish from the expectation. Hence a
    /// fully-populated value — its serialization is exactly the set of key paths a
    /// config file can contain.
    #[test]
    fn example_config_documents_every_key() {
        let expected = toml::Value::try_from(fully_populated()).unwrap();
        let actual: toml::Value = toml::from_str(EXAMPLE).unwrap();

        let mut missing = Vec::new();
        walk(&expected, &actual, "", &mut missing);
        assert!(
            missing.is_empty(),
            "examples/config.toml is missing keys that clipborg reads: {missing:?}"
        );
    }

    /// Recurse the expected key tree, recording paths absent from the example.
    /// For arrays of tables ([[actions]] etc.) the entries are checked as a union:
    /// each field need only appear on *some* entry. It can't be "the first entry
    /// shows everything" — mutually exclusive keys (a prompt's `harness` and `api`)
    /// can never appear on the same one.
    fn walk(expected: &toml::Value, actual: &toml::Value, path: &str, missing: &mut Vec<String>) {
        match (expected, actual) {
            (toml::Value::Table(exp), toml::Value::Table(act)) => {
                for (k, v) in exp {
                    let child = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    match act.get(k) {
                        Some(a) => walk(v, a, &child, missing),
                        None => missing.push(child),
                    }
                }
            }
            (toml::Value::Array(exp), toml::Value::Array(act)) => {
                let Some(e) = exp.first() else { return };
                if act.is_empty() {
                    missing.push(format!("{path}[0]"));
                    return;
                }
                let union = act
                    .iter()
                    .fold(toml::Value::Table(toml::Table::new()), |acc, entry| {
                        merge(acc, entry.clone())
                    });
                walk(e, &union, path, missing);
            }
            // A leaf present in both: the example documents it. Values may differ freely.
            _ => {}
        }
    }

    // --- layering ---------------------------------------------------------------------

    /// Write the given layers to a scratch dir and load them. `files` are (name, contents);
    /// a `None` body means "this layer doesn't exist", which is a case the loader must
    /// tolerate on either side.
    fn load_files(files: &[(&str, Option<&str>)]) -> Result<Config> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);

        let dir = std::env::temp_dir().join(format!(
            "clipborg-cfg-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let paths: Vec<PathBuf> = files
            .iter()
            .map(|(name, body)| {
                let path = dir.join(name);
                if let Some(body) = body {
                    std::fs::write(&path, body).unwrap();
                }
                path
            })
            .collect();

        let loaded = Config::load_layered(&paths);
        std::fs::remove_dir_all(&dir).ok();
        loaded
    }

    #[test]
    fn a_zero_poll_interval_is_raised_to_the_minimum() {
        let cfg =
            load_files(&[("config.toml", Some("[capture]\npoll_interval_ms = 0\n"))]).unwrap();
        assert_eq!(cfg.capture.poll_interval_ms, Capture::MIN_POLL_INTERVAL_MS);
    }

    #[test]
    fn a_poll_interval_at_or_above_the_minimum_is_kept() {
        let cfg =
            load_files(&[("config.toml", Some("[capture]\npoll_interval_ms = 50\n"))]).unwrap();
        assert_eq!(cfg.capture.poll_interval_ms, 50);
        let cfg =
            load_files(&[("config.toml", Some("[capture]\npoll_interval_ms = 400\n"))]).unwrap();
        assert_eq!(cfg.capture.poll_interval_ms, 400);
    }

    fn layered(base: &str, local: &str) -> Result<Config> {
        load_files(&[
            ("config.toml", Some(base)),
            ("config.local.toml", Some(local)),
        ])
    }

    #[test]
    fn tables_merge_key_by_key() {
        let cfg = layered(
            r#"
            terminal = "ghostty"
            [storage]
            db_path = "/base/db.sqlite3"
            max_text_bytes = 1000
            "#,
            r#"
            [storage]
            max_text_bytes = 2000000
            "#,
        )
        .unwrap();

        assert_eq!(cfg.storage.max_text_bytes, 2_000_000);
        // Siblings of the overridden key, and sections the local file never mentions, survive.
        assert_eq!(
            cfg.storage.db_path.unwrap().to_str().unwrap(),
            "/base/db.sqlite3"
        );
        assert_eq!(cfg.terminal.as_deref(), Some("ghostty"));
    }

    #[test]
    fn arrays_of_tables_merge_by_id() {
        let cfg = layered(
            r#"
            [[actions]]
            id = "open"
            label = "Open"
            mode = "exec"
            template = ["xdg-open", "{content}"]

            [[actions]]
            id = "edit"
            label = "Edit"
            mode = "terminal"
            template = ["nvim", "{file}"]
            "#,
            r#"
            # Change one field of one element...
            [[actions]]
            id = "edit"
            template = ["hx", "{file}"]

            # ...and add a new one.
            [[actions]]
            id = "mine"
            label = "Mine"
            mode = "exec"
            template = ["true"]
            "#,
        )
        .unwrap();

        let by_id = |id: &str| cfg.actions.iter().find(|a| a.id == id).unwrap();

        // Matching id: named fields override, unnamed ones survive.
        assert_eq!(by_id("edit").template, vec!["hx", "{file}"]);
        assert_eq!(by_id("edit").label, "Edit");
        // New id appends; base-only elements are untouched.
        assert_eq!(by_id("mine").label, "Mine");
        assert_eq!(by_id("open").template, vec!["xdg-open", "{content}"]);
        assert_eq!(cfg.actions.len(), 3);
    }

    #[test]
    fn plain_arrays_replace() {
        let cfg = layered(
            r#"
            [filters]
            apps = ["keepassxc", "1password"]
            "#,
            r#"
            [filters]
            apps = ["bitwarden"]
            "#,
        )
        .unwrap();

        assert_eq!(cfg.filters.apps, vec!["bitwarden"]);
    }

    /// The escape hatch from merge-by-id: an explicitly empty array clears the base's.
    #[test]
    fn empty_array_clears() {
        let cfg = layered(
            r#"
            [[actions]]
            id = "open"
            label = "Open"
            mode = "exec"
            template = ["xdg-open", "{content}"]
            "#,
            "actions = []",
        )
        .unwrap();

        assert!(cfg.actions.is_empty());
    }

    #[test]
    fn either_layer_alone_is_enough() {
        let base_only = load_files(&[
            ("config.toml", Some("terminal = \"kitty\"")),
            ("config.local.toml", None),
        ])
        .unwrap();
        assert_eq!(base_only.terminal.as_deref(), Some("kitty"));

        let local_only = load_files(&[
            ("config.toml", None),
            ("config.local.toml", Some("terminal = \"wezterm\"")),
        ])
        .unwrap();
        assert_eq!(local_only.terminal.as_deref(), Some("wezterm"));

        let neither = load_files(&[("config.toml", None), ("config.local.toml", None)]).unwrap();
        assert_eq!(neither.terminal, None);
    }

    // --- tabs -------------------------------------------------------------------------

    fn tabs_of(toml: &str) -> Vec<String> {
        let cfg: Config = toml::from_str(toml).unwrap();
        cfg.tabs().into_iter().map(|t| t.id).collect()
    }

    #[test]
    fn tabs_default_to_the_builtin_bar() {
        assert_eq!(
            tabs_of(""),
            [
                "all", "text", "code", "urls", "images", "files", "colors", "emails"
            ]
        );
    }

    /// The point of the optional fields: change one thing about a tab without restating it.
    #[test]
    fn a_tab_override_merges_field_wise() {
        let cfg: Config = toml::from_str(
            r#"
            [[tui.tabs]]
            id = "urls"
            label = "links"
            "#,
        )
        .unwrap();
        let urls = cfg.tabs().into_iter().find(|t| t.id == "urls").unwrap();
        assert_eq!(urls.label, "links");
        // Untouched fields survive — this is what a whole-element replace would have lost.
        assert_eq!(urls.categories, "url");
        assert!(urls.by_host);
    }

    #[test]
    fn a_tab_can_be_switched_off_and_a_new_one_appended() {
        let ids = tabs_of(
            r#"
            [[tui.tabs]]
            id = "colors"
            enabled = false

            [[tui.tabs]]
            id = "notes"
            label = "📓 notes"
            categories = "text,code"
            "#,
        );
        assert!(!ids.contains(&"colors".to_string()));
        assert_eq!(ids.last().unwrap(), "notes");
    }

    /// Emptying the bar entirely leaves nothing to draw, so it's read as a mistake rather
    /// than a request.
    #[test]
    fn the_tab_bar_is_never_empty() {
        let every_builtin = builtin_tabs()
            .iter()
            .map(|t| format!("[[tui.tabs]]\nid = \"{}\"\nenabled = false\n", t.id))
            .collect::<String>();
        assert_eq!(tabs_of(&every_builtin), ["all"]);
    }

    // --- features ---------------------------------------------------------------------

    #[test]
    fn features_default_to_all_on() {
        let cfg = Config::default();
        assert!(cfg.features.registers && cfg.features.pinning);
        assert!(cfg.features.actions && cfg.features.filters);
        assert!(cfg.features.llm.enabled && cfg.features.llm.api);
        assert!(cfg.capture.text && cfg.capture.images && cfg.capture.files);
    }

    /// Off means "ignored", not "rejected" — and not "hidden but still applied".
    #[test]
    fn disabling_actions_and_filters_empties_them() {
        let cfg: Config = toml::from_str(
            r#"
            [features]
            actions = false
            filters = false

            [filters]
            apps = ["keepassxc"]

            [[actions]]
            id = "mine"
            label = "Mine"
            mode = "exec"
            template = ["true"]
            "#,
        )
        .unwrap();

        assert!(cfg.all_actions().is_empty());
        // The blocklist is still *in* the config; it just stops blocking anything.
        assert_eq!(cfg.filters.apps, ["keepassxc"]);
        assert!(!cfg.compiled_filters().unwrap().blocks_app("keepassxc"));
    }

    #[test]
    fn secret_shapes_are_filtered_by_default() {
        let cfg = Config::default();
        let f = cfg.compiled_filters().unwrap();
        let token = format!("glpat-{}", "x".repeat(20));
        assert_eq!(f.secret_shape(&token), Some("gitlab-pat"));
        assert_eq!(f.secret_shape("GITLAB_TOKEN"), None);
    }

    #[test]
    fn disabling_the_filters_feature_does_not_disable_the_secret_shapes() {
        // `features.filters` governs the user's own blocklists. A token is not something
        // anyone meant to keep, so it survives that switch — see Features::filters.
        let cfg = load_files(&[(
            "config.toml",
            Some("[features]\nfilters = false\n[filters]\napps = [\"ghostty\"]\n"),
        )])
        .unwrap();
        let f = cfg.compiled_filters().unwrap();
        assert!(!f.blocks_app("ghostty"), "user list should be off");
        assert_eq!(
            f.secret_shape(&format!("ghp_{}", "a".repeat(36))),
            Some("github-pat")
        );
    }

    #[test]
    fn skip_secrets_false_is_the_way_to_turn_it_off() {
        let cfg =
            load_files(&[("config.toml", Some("[filters]\nskip_secrets = false\n"))]).unwrap();
        let f = cfg.compiled_filters().unwrap();
        assert_eq!(f.secret_shape(&format!("ghp_{}", "a".repeat(36))), None);
    }

    #[test]
    fn a_local_content_regex_does_not_wipe_the_built_in_shapes() {
        // The reason skip_secrets is a switch and not seeded entries in content_regex:
        // arrays replace wholesale, so this local file would have deleted every built-in.
        let cfg = load_files(&[
            (
                "config.toml",
                Some("[filters]\ncontent_regex = [\"^base$\"]\n"),
            ),
            (
                "config.local.toml",
                Some("[filters]\ncontent_regex = [\"^local$\"]\n"),
            ),
        ])
        .unwrap();
        let f = cfg.compiled_filters().unwrap();
        assert!(f.blocks_content("local"));
        assert!(!f.blocks_content("base"), "arrays replace wholesale");
        assert_eq!(
            f.secret_shape(&format!("glpat-{}", "x".repeat(20))),
            Some("gitlab-pat"),
            "built-ins must survive a local content_regex"
        );
    }

    /// A disabled kind's bytes must never be read, so the check happens on the offered mime
    /// list — and an offer carrying both an image and a text fallback still yields the text.
    #[test]
    fn capture_kinds_gate_by_mime() {
        let cfg: Config = toml::from_str("[capture]\nimages = false\n").unwrap();
        assert!(!cfg.capture.allows_mime("image/png"));
        assert!(cfg.capture.allows_mime("text/plain"));
        assert!(cfg.capture.allows_mime("text/uri-list"));

        let no_files: Config = toml::from_str("[capture]\nfiles = false\n").unwrap();
        assert!(!no_files.capture.allows_mime("text/uri-list"));
        assert!(no_files.capture.allows_mime("text/plain"));
    }

    /// A switched-off feature's subtree is never expanded: a committed base config naming
    /// `${ANTHROPIC_API_KEY}` loads on the laptop whose local layer turns the api backend
    /// off, with the placeholder left inert (and no warning about a key it never wanted).
    #[test]
    fn a_disabled_features_env_placeholders_are_not_expanded() {
        let base = r#"
            [[llm.providers]]
            id = "anthropic"
            kind = "anthropic"
            api_key = "${NOPE_NOT_SET_ANYWHERE}"
            models = ["claude-opus-4-8"]
        "#;

        // Off: loads, and the unexpanded placeholder is inert because nothing reads it.
        let cfg = layered(base, "[features.llm]\napi = false\n").unwrap();
        assert!(cfg.llm.all_providers().is_empty());

        // On: still loads — an unset key expands to empty and is warned about, and the
        // failure moves to the point the key is used (`Provider::key`).
        let cfg = layered(base, "[features.llm]\napi = true\n").unwrap();
        let p = cfg.llm.provider("anthropic").unwrap();
        assert_eq!(p.api_key, "");
        assert!(p.key().is_err());
    }

    /// The outage this rule exists for: the daemon was down for days because one LLM key
    /// was unset at login. A config with an unset provider key must load — the daemon never
    /// calls an LLM — and only a run against that provider fails, naming it.
    #[test]
    fn an_unset_provider_key_does_not_stop_config_load() {
        let cfg = load_files(&[(
            "config.toml",
            Some(
                r#"
                [[llm.providers]]
                id = "pi"
                kind = "openai"
                base_url = "http://localhost:1/v1"
                api_key = "${NOPE_CLIPBORG_TEST_UNSET_KEY}"
                models = ["m"]
                "#,
            ),
        )])
        .unwrap();
        let err = cfg.llm.api_target("pi").unwrap_err().to_string();
        assert!(err.contains("llm provider pi"), "{err}");
        assert!(err.contains("empty api_key"), "{err}");
    }

    /// The skip is a key-path prefix, so it has to cover the array elements under it without
    /// also swallowing a sibling that merely starts with the same letters.
    #[test]
    fn skipping_matches_whole_path_segments() {
        let skip = ["llm.providers"];
        assert!(is_skipped("llm.providers", &skip));
        assert!(is_skipped("llm.providers[0].api_key", &skip));
        assert!(!is_skipped("llm.prompts[0].file", &skip));
        assert!(!is_skipped("llm.providers_extra", &skip));
    }

    /// `[features.llm]` is a different section from `[llm]`, and the gates all resolve inside
    /// `LlmConfig` — so the loader has to hand it over, or every flag silently reads as on.
    #[test]
    fn load_hands_llm_features_to_the_llm_config() {
        let cfg = load_files(&[(
            "config.toml",
            Some("[features.llm]\napi = false\ntmux = false\n"),
        )])
        .unwrap();
        assert!(!cfg.llm.features.api);
        assert!(!cfg.llm.features.tmux);
        assert!(cfg.llm.features.enabled); // untouched flags keep their default
    }

    #[test]
    fn load_hands_the_storage_cap_to_the_llm_config() {
        let cfg =
            load_files(&[("config.toml", Some("[storage]\nmax_text_bytes = 2000\n"))]).unwrap();
        assert_eq!(cfg.llm.max_output_bytes, 2000);
    }

    // --- ${ENV} expansion -------------------------------------------------------------
    //
    // Driven through `expand_env`'s injected lookup rather than the real environment: these
    // tests run in parallel in one process, and mutating the environment out from under the
    // other threads is exactly the kind of flake that isn't worth the fidelity.

    fn expand_recording(s: &str, env: &[(&str, &str)]) -> Result<(String, Vec<UnsetVar>)> {
        let mut value = toml::Value::String(s.to_string());
        let lookup = |name: &str| {
            env.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        };
        let mut unset = Vec::new();
        expand_env(&mut value, "storage.db_path", &[], &lookup, &mut unset)?;
        Ok((value.as_str().unwrap().to_string(), unset))
    }

    fn expand(s: &str, env: &[(&str, &str)]) -> Result<String> {
        expand_recording(s, env).map(|(out, _)| out)
    }

    #[test]
    fn env_placeholders_expand() {
        assert_eq!(
            expand("${HOME}/clipborg", &[("HOME", "/home/me")]).unwrap(),
            "/home/me/clipborg"
        );
        assert_eq!(
            expand("${A}-${B}", &[("A", "1"), ("B", "2")]).unwrap(),
            "1-2"
        );
        // A bare `$` is not a placeholder — regexes are full of them.
        assert_eq!(expand("^secret$", &[]).unwrap(), "^secret$");
    }

    #[test]
    fn double_dollar_is_a_literal_placeholder() {
        // What an action template needs to say "{content}"-style `${...}` through to a shell.
        assert_eq!(
            expand("$${NOT_ENV}", &[("NOT_ENV", "x")]).unwrap(),
            "${NOT_ENV}"
        );
    }

    #[test]
    fn unset_env_expands_to_empty_and_is_recorded_with_its_key_path() {
        let (out, unset) = expand_recording("a${NOPE_UNSET}b", &[]).unwrap();
        assert_eq!(out, "ab");
        assert_eq!(
            unset,
            vec![UnsetVar {
                name: "NOPE_UNSET".into(),
                at: "storage.db_path".into(),
            }]
        );
    }

    #[test]
    fn set_but_empty_env_is_not_reported_as_unset() {
        let (out, unset) = expand_recording("${EMPTY}", &[("EMPTY", "")]).unwrap();
        assert_eq!(out, "");
        assert!(unset.is_empty());
    }

    #[test]
    fn default_applies_when_unset_or_empty_like_the_shell() {
        // Unset → default, and a default means nothing is worth warning about.
        let (out, unset) = expand_recording("${NOPE:-fallback}", &[]).unwrap();
        assert_eq!(out, "fallback");
        assert!(unset.is_empty());
        // Empty → default (`:-`, not `-`).
        assert_eq!(expand("${E:-fallback}", &[("E", "")]).unwrap(), "fallback");
        // Set → the value.
        assert_eq!(expand("${S:-fallback}", &[("S", "v")]).unwrap(), "v");
        // An empty default is the explicit "this may be unset" spelling.
        let (out, unset) = expand_recording("${NOPE:-}", &[]).unwrap();
        assert_eq!(out, "");
        assert!(unset.is_empty());
    }

    /// Defaults nest, so a path can fall back the way the XDG spec does, and are expanded
    /// only when used.
    #[test]
    fn defaults_nest_and_expand_lazily() {
        let env = [("HOME", "/home/me")];
        assert_eq!(
            expand("${XDG_DATA_HOME:-${HOME}/.local/share}/clipborg", &env).unwrap(),
            "/home/me/.local/share/clipborg"
        );
        assert_eq!(
            expand(
                "${XDG_DATA_HOME:-${HOME}/.local/share}/clipborg",
                &[("XDG_DATA_HOME", "/data"), ("HOME", "/home/me")]
            )
            .unwrap(),
            "/data/clipborg"
        );
        // Two levels deep.
        assert_eq!(expand("${A:-${B:-${C}}}", &[("C", "c")]).unwrap(), "c");
        // Not used, so an unset variable in it isn't recorded.
        let (out, unset) = expand_recording("${S:-${NOPE}}", &[("S", "v")]).unwrap();
        assert_eq!(out, "v");
        assert!(unset.is_empty());
        // Used: the nested unset is recorded against the same key.
        let (_, unset) = expand_recording("${A:-${NOPE}}", &[]).unwrap();
        assert_eq!(unset.len(), 1);
        assert_eq!(unset[0].name, "NOPE");
    }

    /// Inside a default, everything that isn't a placeholder stays literal, and `$${` is
    /// still the escape.
    #[test]
    fn a_default_keeps_literals_and_the_escape() {
        assert_eq!(expand("${NOPE:-$B}", &[("B", "b")]).unwrap(), "$B");
        assert_eq!(expand("${NOPE:-a$$b}", &[]).unwrap(), "a$$b");
        assert_eq!(expand("${NOPE:-a:-b}", &[]).unwrap(), "a:-b");
        assert_eq!(expand("${NOPE:-$${B}}", &[("B", "b")]).unwrap(), "${B}");
        // A `}` that isn't a placeholder's closes the default; what follows is text.
        assert_eq!(expand("${NOPE:-x}y}", &[]).unwrap(), "xy}");
    }

    /// The shell's colon-less `${VAR-x}` and an empty `${}` are not read as an unset
    /// variable with a strange name: they are errors that say what to write instead.
    #[test]
    fn a_placeholder_that_isnt_a_variable_name_is_an_error() {
        for bad in ["${VAR-x}", "${}", "${1X}", "${A B}"] {
            let err = expand(bad, &[]).unwrap_err().to_string();
            assert!(err.contains("storage.db_path"), "{bad}: {err}");
            assert!(err.contains("NAME:-default"), "{bad}: {err}");
        }
        assert_eq!(expand("${_ok_1}", &[("_ok_1", "y")]).unwrap(), "y");
    }

    #[test]
    fn secret_keys_are_matched_on_the_last_segment() {
        assert!(is_secret_key("llm.providers[0].api_key"));
        assert!(is_secret_key("api_key"));
        assert!(!is_secret_key("storage.db_path"));
        assert!(!is_secret_key("llm.providers[0].base_url"));
        assert!(!is_secret_key("llm.providers[0].api_key_hint"));
    }

    /// The footgun this rule exists for: an unset `${XDG_DATA_HOME}` silently turning
    /// `db_path` into `/clipborg`. Outside a secret, an unset variable fails the load, naming
    /// the variable, the key, and the way out.
    #[test]
    fn an_unset_variable_outside_a_secret_fails_the_load() {
        let err = load_files(&[(
            "config.toml",
            Some("[storage]\ndb_path = \"${NOPE_CLIPBORG_TEST_DATA}/clipborg/db.sqlite3\"\n"),
        )])
        .unwrap_err()
        .to_string();
        assert!(err.contains("NOPE_CLIPBORG_TEST_DATA"), "{err}");
        assert!(err.contains("storage.db_path"), "{err}");
        assert!(err.contains(":-"), "{err}");
    }

    /// An empty default is the way to say "this may be unset" anywhere.
    #[test]
    fn an_empty_default_makes_any_key_optional() {
        let cfg = load_files(&[(
            "config.toml",
            Some("[storage]\ndb_path = \"/tmp/x${NOPE_CLIPBORG_TEST_SUFFIX:-}/db.sqlite3\"\n"),
        )])
        .unwrap();
        assert_eq!(cfg.db_path().unwrap(), PathBuf::from("/tmp/x/db.sqlite3"));
    }

    /// A relative storage path would create a database or image directory wherever the
    /// daemon started; the load refuses it, including one an empty default left relative.
    #[test]
    fn relative_storage_paths_are_refused() {
        for toml in [
            "[storage]\ndb_path = \"clipborg/db.sqlite3\"\n",
            "[storage]\nimage_dir = \"${NOPE_CLIPBORG_TEST_ROOT:-}images\"\n",
        ] {
            let err = load_files(&[("config.toml", Some(toml))])
                .unwrap_err()
                .to_string();
            assert!(err.contains("must be an absolute path"), "{toml}: {err}");
        }
    }

    #[test]
    fn storage_paths_expand_the_home_directory() {
        let home = dirs::home_dir().expect("tests need a home directory");
        let cfg = load_files(&[(
            "config.toml",
            Some("[storage]\ndb_path = \"~/clip/db.sqlite3\"\nimage_dir = \"~\"\n"),
        )])
        .unwrap();
        assert_eq!(cfg.db_path().unwrap(), home.join("clip/db.sqlite3"));
        assert_eq!(cfg.image_dir().unwrap(), home);
        // Only a leading `~`.
        assert_eq!(
            expand_home(Path::new("/srv/~/db")),
            PathBuf::from("/srv/~/db")
        );
    }

    #[test]
    fn unterminated_placeholder_is_still_an_error() {
        let err = expand("${NOPE", &[]).unwrap_err().to_string();
        assert!(err.contains("storage.db_path"), "{err}");
    }

    /// Merged-value deserialization loses the file a bad key came from; the error must put
    /// it back, or a typo in the local file reads as a mystery.
    #[test]
    fn unknown_field_names_the_file_it_came_from() {
        let err = layered("terminal = \"ghostty\"", "[tui]\nicon = \"x\"\n")
            .unwrap_err()
            .to_string();

        assert!(err.contains("unknown field `icon`"), "{err}");
        assert!(err.contains("config.local.toml"), "{err}");
        assert!(
            !err.contains("in: ") || !err.contains("/config.toml ("),
            "{err}"
        );
    }

    /// A Config with every `Option` set and every collection non-empty, so serializing it
    /// yields the complete key surface. Values are irrelevant — only the shape is checked.
    fn fully_populated() -> Config {
        Config {
            terminal: Some("ghostty".into()),
            storage: Storage {
                db_path: Some("/tmp/db.sqlite3".into()),
                image_dir: Some("/tmp/images".into()),
                max_text_bytes: 1,
                max_image_bytes: 2,
            },
            retention: Retention::default(),
            capture: Capture::default(),
            filters: Filters::default(),
            actions: vec![crate::actions::Action {
                id: "a".into(),
                label: "A".into(),
                categories: vec!["url".into()],
                template: vec!["true".into()],
                mode: crate::actions::ActionMode::Exec,
                cwd: Some("~".into()),
            }],
            theme: ThemeConfig::default(),
            features: Features::default(),
            tui: TuiConfig {
                icons: Icons {
                    apps: [("zed".to_string(), "z".to_string())].into_iter().collect(),
                    fallback: Some(String::new()),
                },
                tabs: vec![Tab {
                    id: "urls".into(),
                    label: Some("🔗 urls".into()),
                    categories: Some("url".into()),
                    by_host: Some(true),
                    enabled: Some(true),
                }],
                brand_icon: true,
            },
            llm: crate::llm::LlmConfig {
                default_harness: Some("h".into()),
                harnesses: vec![crate::llm::Harness {
                    id: "h".into(),
                    label: Some("H".into()),
                    argv: vec!["true".into()],
                    argv_tmux: Some(vec!["true".into()]),
                }],
                prompts: vec![crate::llm::Prompt {
                    id: "p".into(),
                    label: "P".into(),
                    file: "p.md".into(),
                    categories: vec!["text".into()],
                    harness: Some("h".into()),
                    api: None,
                    edit_before_send: false,
                    mode: Some(crate::llm::LlmMode::Capture),
                    copy_result: Some(true),
                    insert_result: Some(false),
                }],
                ..Default::default()
            },
            remote: Remote::default(),
        }
    }

    // --- [remote] -----------------------------------------------------------------------

    #[test]
    fn remote_is_off_by_default() {
        let cfg = load_files(&[("config.toml", Some("[storage]\nmax_text_bytes = 10\n"))]).unwrap();
        assert_eq!(cfg.remote.preview_images, RemoteMode::Off);
        let cfg =
            load_files(&[("config.toml", Some("[remote]\npreview_images = \"ask\"\n"))]).unwrap();
        assert_eq!(cfg.remote.preview_images, RemoteMode::Ask);
    }

    #[test]
    fn remote_rejects_bad_values() {
        let err = |body: &str| {
            load_files(&[("config.toml", Some(body))])
                .unwrap_err()
                .to_string()
        };
        assert!(err("[remote]\npreview_images = \"maybe\"\n").contains("unknown variant"));
        assert!(
            err("[remote]\nallow_hosts = [\"https://x.com\"]\n").contains("remote.allow_hosts")
        );
        assert!(err("[remote]\ndeny_hosts = [\"*.x.com\"]\n").contains("remote.deny_hosts"));
        assert!(err("[remote]\ntimeout_secs = 0\n").contains("timeout_secs"));
        assert!(err("[remote]\nmax_bytes = 0\n").contains("max_bytes"));
        assert!(
            err("[remote]\nmax_bytes = 100\ncache_max_bytes = 10\n").contains("cache_max_bytes")
        );
    }

    #[test]
    fn screenshot_settings_are_checked() {
        let load = |body: &str| load_files(&[("config.toml", Some(body))]);
        let err = |body: &str| load(body).unwrap_err().to_string();
        let ok = load(
            "[remote]\npage_thumbnails = \"ask\"\nscreenshot_browser = \"chromium\"\nscreenshot_width = 1440\n\
             screenshot_args = [\"--screenshot={out}\", \"--window-size={width},{height}\", \"{url}\"]\n",
        )
        .unwrap();
        assert_eq!(ok.remote.page_thumbnails, RemoteMode::Ask);
        assert_eq!(ok.remote.screenshot_width, 1440);
        assert!(err("[remote]\nscreenshot_width = 1000\n").contains("screenshot_width"));
        assert!(err("[remote]\nscreenshot_timeout_secs = 0\n").contains("screenshot_timeout_secs"));
        assert!(err("[remote]\nscreenshot_browser = \" \"\n").contains("screenshot_browser"));
        assert!(err("[remote]\nscreenshot_args = [\"{out}\", \"{uri}\"]\n").contains("{uri}"));
        assert!(err("[remote]\nscreenshot_args = [\"{out}\"]\n").contains("{url}"));
        assert!(err("[remote]\nscreenshot_args = [\"{url}\"]\n").contains("{out}"));
    }
}
