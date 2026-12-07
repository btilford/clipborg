//! The clipborg daemon's socket protocol, as types.
//!
//! Newline-delimited JSON over a unix socket at `$XDG_RUNTIME_DIR/clipborg.sock`. Every
//! request is one object with an `op` field; every response is one object, either the op's
//! payload or `{"error": "..."}`. The exceptions are `subscribe` (one `{"ok":true}`, then a
//! `{"event":"changed"}` line per change, forever) and `llm_stream` (delta frames ending in
//! exactly one `done`).
//!
//! The daemon still dispatches on the `op` string and reads each request out of a
//! `serde_json::Value`; these structs are what it deserializes into, and what a client
//! serializes from. Sharing them is the whole point of this crate: the protocol is described
//! once, in Rust, instead of once in the daemon and again by every front-end.
//!
//! Wire-format stability is tested in `tests/wire.rs` against literal JSON — a field rename
//! here would otherwise silently break the QuickShell dialog, which speaks the same protocol
//! from QML and links none of this.

#[cfg(unix)]
pub mod client;
pub mod empty;
pub mod meta;
pub mod remote;
#[cfg(unix)]
pub mod socket;
pub mod theme;

pub use remote::RemoteMode;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// One clipboard history row, as the daemon serializes it.
///
/// This is the daemon's own `db::Entry` (it re-exports this type), so the wire shape and the
/// storage shape cannot drift apart. `content` is omitted from `list` responses to keep them
/// light; `get` fills it.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Entry {
    pub id: i64,
    pub hash: String,
    pub kind: String,
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    pub preview: String,
    pub image_path: Option<String>,
    pub image_mime: Option<String>,
    pub app_class: String,
    pub window_title: String,
    pub source: String,
    pub file_path: Option<String>,
    pub filetype: Option<String>,
    pub line_range: Option<String>,
    pub register: Option<String>,
    pub pin_mode: String,
    pub expires_at: Option<i64>,
    pub created_at: i64,
    pub modified_at: i64,
    pub last_used_at: i64,
    pub use_count: i64,
    /// The entry's metadata (`title`, `note`, `description`, `site`, …), one value per key: a
    /// value the user set wins over a fetched one. A user can hide a fetched value by setting it
    /// to `""`, which is sent as `""` (hidden, not missing: a card must not show a live fetch's
    /// title instead); [`Entry::title`] and [`Entry::meta`] read it as unset. `category`, when overridden, is already
    /// applied to the `category` field above.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, String>,
    /// User tags, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl Entry {
    /// The entry's metadata title, if it has one: what a list row shows instead of the raw
    /// preview.
    pub fn title(&self) -> Option<&str> {
        self.meta
            .get("title")
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
    }

    /// One metadata value, if set and not empty.
    pub fn meta(&self, key: &str) -> Option<&str> {
        self.meta
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// True if under any protection level (favorite, session, or a not-yet-expired
    /// manual pin). Convenience for call sites that only care "is this protected at all",
    /// not which mode. The one true predicate used for query filtering lives in SQL
    /// (`PROTECTED_SQL` in the daemon) since expiry depends on "now" at query time, not
    /// read time.
    pub fn is_pinned(&self) -> bool {
        self.pin_mode != "none"
    }
}

// ---- requests -------------------------------------------------------------------------
//
// Every field is optional on the wire and `#[serde(default)]` on the way in, which is what
// lets the QML client leave keys out (`undefined` never reaches JSON). `skip_serializing_if`
// on the way out keeps a Rust client's requests the same shape a QML client sends.

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct ListReq {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Comma-list; the daemon matches it with `category IN (...)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiring_before: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    /// Unset = the daemon's default of 100.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// `"app"` or `"host"`: clusters rows server-side so a tree view can build headers in
    /// one pass.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by: Option<String>,
    /// Only entries carrying this tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Only entries of this subcategory (`video`, `video/youtube`; comma-list = any).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subcategory: Option<String>,
}

/// The request shape shared by every single-entry op (`get`, `copy`, `actions`, `act`,
/// `pin`, `llm_prompts`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct EntryReq {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl EntryReq {
    pub fn id(id: i64) -> Self {
        Self {
            id: Some(id),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct LlmReq {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Per-run backend override in `api = "provider/model"` form — the IPC
    /// equivalent of picking an api row in the TUI's `h` menu.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    /// "capture" | "tmux"; unset = config default. A prompt's pinned mode wins.
    /// "foreground" is rejected here — exec-replace needs a real terminal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// Bulk-delete request, mirroring `clipborg delete`'s filter shape. `dry_run`
/// lets a UI ask "how many would this delete" before showing a confirm step, without
/// actually deleting anything.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct DeleteReq {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiring_before: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub all: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub include_pinned: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub dry_run: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// `insert`: store text that didn't come off the clipboard — the GUI's `:save` of a command's
/// output. Passes the same credential and blocklist gates as `clipborg insert`.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct InsertReq {
    pub text: String,
    /// Shown as the entry's source; unset = `"ipc"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filetype: Option<String>,
}

/// Where a metadata value came from. A user value always wins, and a refetch only ever
/// replaces `fetched` rows, so it can't overwrite what the user wrote.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum MetaSource {
    #[default]
    User,
    Fetched,
}

impl MetaSource {
    /// The stored form (`entry_meta.source`), the same as the wire form. The one mapping:
    /// SQL binds this, and [`MetaSource::parse`] reads it back.
    pub const fn as_str(self) -> &'static str {
        match self {
            MetaSource::User => "user",
            MetaSource::Fetched => "fetched",
        }
    }

    /// Inverse of [`MetaSource::as_str`]; `None` for anything else.
    pub fn parse(s: &str) -> Option<Self> {
        [MetaSource::User, MetaSource::Fetched]
            .into_iter()
            .find(|m| m.as_str() == s)
    }
}

/// One stored metadata value (`meta` op).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct MetaRow {
    pub key: String,
    pub value: String,
    pub source: MetaSource,
    #[serde(default)]
    pub updated_at: i64,
}

/// `meta`: every stored metadata row of an entry, both sources, plus its tags. What an editor
/// needs to say which values are the user's own.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct MetaResp {
    #[serde(default)]
    pub rows: Vec<MetaRow>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// `meta_edit`: change an entry's user metadata and tags in one transaction. `set` writes user
/// values (`""` hides a fetched value), `unset` removes user values (a fetched one shows
/// again). Applied in the order unset, set, tag_remove, tag_add.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct MetaEditReq {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unset: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tag_add: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tag_remove: Vec<String>,
}

/// `meta_refetch`: read URL clips' page metadata now (`[remote] metadata` `ask` or `on`).
/// Always done by the daemon, the one process that touches the network: `clipborg meta
/// refetch` and a CLI / TUI content edit ask for it here. `queue` hands the ids to the
/// background worker and answers at once (`on` only; the ids are dropped otherwise);
/// without it each one is read in turn and answered in [`MetaRefetchResp`].
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct MetaRefetchReq {
    pub ids: Vec<i64>,
    #[serde(skip_serializing_if = "is_false")]
    pub queue: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct MetaRefetchResp {
    pub results: Vec<MetaRefetchResult>,
}

/// One entry's refetch: `changed` when its saved metadata changed, `error` when it was not
/// fetched (a refusal names the rule or the status, never the clip).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct MetaRefetchResult {
    pub id: i64,
    pub changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl MetaEditReq {
    pub fn is_empty(&self) -> bool {
        self.set.is_empty()
            && self.unset.is_empty()
            && self.tag_add.is_empty()
            && self.tag_remove.is_empty()
    }
}

/// What a `fetch` loads. Unknown kinds (a newer client) are refused by the daemon.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FetchKind {
    /// The clip's Markdown / `<img>` images (`[remote] preview_images`).
    #[default]
    Image,
    /// A URL clip's page card: a viewport screenshot plus title / site / description
    /// (`[remote] page_thumbnails`).
    PageThumb,
    /// A URL clip's video or audio, resolved by `yt-dlp` (`[remote] media`): a cached file in
    /// `path`, or with `media_delivery = "stream"` a URL in `stream`.
    Media,
    #[serde(other)]
    Unknown,
}

/// The preview pane's size in pixels, so a page thumbnail has the pane's shape.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

/// What a page says about itself (`og:` / `twitter:` / `<title>` / `description`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct PageMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `fetch`: have the daemon download a clip's remote content under the `[remote]` policy and
/// hand back local files. The front-ends never touch the network themselves.
///
/// The URLs always come from the clip itself: `urls` can only narrow the set the daemon finds
/// in the entry ([`remote::image_urls`]); a URL that isn't in the clip is refused.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct FetchReq {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub kind: FetchKind,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
    /// `page_thumb` only: the pane size the thumbnail should match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport: Option<Viewport>,
}

/// One URL's outcome: a local `path`, the reason it was `refused` (policy, size, timeout,
/// HTTP status, not an image, …), or a `stream` URL. Exactly one of the three is set.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct FetchItem {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    /// `media` with `media_delivery = "stream"`: the URL the player streams (instead of `path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
}

// The ways to build a `FetchItem`, one per outcome, so a producer can't set two at once. Not an
// enum: the item is a wire type whose flat JSON (`url` plus whichever optional key is set) the
// QML dialog and the GUI read, and an enum would need custom serde to keep that byte-identical.
impl FetchItem {
    /// `url` was fetched to the local file `path`.
    pub fn fetched(url: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            path: Some(path.into()),
            ..Self::default()
        }
    }

    /// `url` was not fetched, for `why`.
    pub fn refused(url: impl Into<String>, why: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            refused: Some(why.into()),
            ..Self::default()
        }
    }

    /// `url` is not downloaded: the player streams `stream` instead.
    pub fn streaming(url: impl Into<String>, stream: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            stream: Some(stream.into()),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct FetchResp {
    #[serde(default)]
    pub items: Vec<FetchItem>,
    /// `page_thumb`: the page's metadata, when its HTML could be read. The thumbnail is the
    /// one item (the page URL's screenshot, or its `og:image` without a browser).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<PageMeta>,
}

impl FetchResp {
    /// The cached file for `url`, if it was fetched.
    pub fn path_for(&self, url: &str) -> Option<&str> {
        self.items
            .iter()
            .find(|i| i.url == url)
            .and_then(|i| i.path.as_deref())
    }
}

/// A whole request, `op` included — what a client writes to the socket.
///
/// The daemon doesn't deserialize this enum: it reads `op` first and then the matching
/// struct above out of the same object, which is equivalent and predates this crate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Config,
    List(ListReq),
    Get(EntryReq),
    Copy(EntryReq),
    Actions(EntryReq),
    Act(EntryReq),
    Pin(EntryReq),
    Delete(DeleteReq),
    LlmPrompts(EntryReq),
    Llm(LlmReq),
    LlmStream(LlmReq),
    LlmBackends(LlmReq),
    Registers,
    CopyText {
        text: String,
    },
    Insert(InsertReq),
    /// Does this entry look like a credential? Asked before running a command on it.
    Inspect(EntryReq),
    LlmInsert {
        text: String,
    },
    /// Download a clip's remote content under `[remote]`; answers with local paths.
    Fetch(FetchReq),
    /// Every metadata row and tag of one entry ([`MetaResp`]).
    Meta(EntryReq),
    /// Change one entry's user metadata and tags ([`MetaEditReq`]); answers [`OkResp`].
    MetaEdit(MetaEditReq),
    /// Read URL clips' page metadata in the daemon ([`MetaRefetchReq`]).
    MetaRefetch(MetaRefetchReq),
    Subscribe,
}

// ---- responses ------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ListResp {
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GetResp {
    pub entry: Entry,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct OkResp {
    #[serde(default)]
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ActionRef {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ActionsResp {
    pub actions: Vec<ActionRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct DeleteResp {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub deleted: usize,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Register {
    pub register: String,
    pub preview: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct RegistersResp {
    pub registers: Vec<Register>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct InsertResp {
    #[serde(default)]
    pub ok: bool,
    /// Set when stored (or merged into an existing entry).
    #[serde(default)]
    pub entry_id: Option<i64>,
    /// Set when refused: `"empty"`, `"filtered"`, or the credential rule it matched.
    #[serde(default)]
    pub skipped: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct InspectResp {
    /// The built-in credential rule the content matches, whatever `skip_secrets` says.
    #[serde(default)]
    pub secret: Option<String>,
}

/// The `config` op: what clipborg can *do*, for a front-end that can't read config.toml.
///
/// `features` stays a `Value`: the daemon's `Features` struct carries LLM sub-switches that
/// grow with the config, and a client that only asks "is X on" shouldn't have to be rebuilt
/// every time one is added. [`ConfigResp::feature`] reads it.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ConfigResp {
    #[serde(default)]
    pub features: serde_json::Value,
    #[serde(default)]
    pub capture: serde_json::Value,
    #[serde(default)]
    pub theme: theme::ThemeConfig,
    /// The daemon's `terminal` (unset = `$TERMINAL`, then ghostty), run as `TERMINAL -e …`.
    #[serde(default)]
    pub terminal: Option<String>,
    /// The `[remote]` modes (`preview_images`, …), as `"off" | "ask" | "on"`. A `Value` for
    /// the same reason as `features`; [`ConfigResp::remote_mode`] reads it, and anything
    /// missing or unknown reads as off.
    #[serde(default)]
    pub remote: serde_json::Value,
}

impl ConfigResp {
    /// `remote_mode("preview_images")`. Missing = off, unlike [`ConfigResp::feature`]: a daemon
    /// too old to serve `[remote]` can't fetch anything either.
    pub fn remote_mode(&self, key: &str) -> RemoteMode {
        RemoteMode::from_wire(self.remote.get(key))
    }

    /// `feature("pinning")`, `feature("llm.enabled")`. Missing = on, matching the QML
    /// dialog's all-on defaults: a front-end should be fully usable before (or without) an
    /// answer, and a daemon too old to know a switch can't have turned it off.
    pub fn feature(&self, path: &str) -> bool {
        let mut v = &self.features;
        for part in path.split('.') {
            match v.get(part) {
                Some(next) => v = next,
                None => return true,
            }
        }
        match v {
            serde_json::Value::Bool(b) => *b,
            // `llm` is a table; "is llm on" means its `enabled` switch.
            serde_json::Value::Object(o) => {
                o.get("enabled").and_then(|e| e.as_bool()).unwrap_or(true)
            }
            _ => true,
        }
    }
}

// ---- llm ------------------------------------------------------------------------------

/// One prompt from `llm_prompts`: the `[[llm.prompts]]` that apply to the entry's category.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LlmPrompt {
    pub id: String,
    pub label: String,
    /// `false` = configured but can't run (an api prompt whose provider is missing, no
    /// harness at all). Omitted by older daemons, which only listed runnable prompts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<bool>,
    /// Why it can't run, when `available` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Where the prompt runs with no override: `provider/model` or `harness <name>`.
    /// Omitted by older daemons, and for a prompt that can't run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// `local`, `remote` or `harness` — see [`Locality`]. Omitted with `backend`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locality: Option<String>,
}

impl LlmPrompt {
    /// Missing `available` means runnable, so an older daemon doesn't grey everything out.
    pub fn is_available(&self) -> bool {
        self.available != Some(false)
    }

    pub fn locality(&self) -> Locality {
        Locality::parse(self.locality.as_deref())
    }

    /// `label — backend · locality`, or the bare label from an older daemon.
    pub fn display(&self) -> String {
        match cue_text(self.backend.as_deref(), self.locality.as_deref()) {
            Some(cue) => format!("{} — {cue}", self.label),
            None => self.label.clone(),
        }
    }

    /// [`Self::display`] in two parts, `label — backend` and ` · locality`, so a narrow row
    /// can cut the first with `…` and keep the second whole (see [`cue_parts`]).
    pub fn display_parts(&self) -> (String, String) {
        match cue_parts(self.backend.as_deref(), self.locality.as_deref()) {
            Some((target, tail)) => (format!("{} — {target}", self.label), tail),
            None => (self.label.clone(), String::new()),
        }
    }
}

/// Where an llm backend sends the clip, as far as clipborg can tell. The daemon classifies
/// each backend (`clipborg::llm::locality_of_url`) and reports it as `locality` on
/// `llm_prompts` and `llm_backends` rows; one type on both sides of the wire (ADR-001).
/// Parsed leniently: a value this client doesn't know, or none at all (an older daemon),
/// is [`Locality::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locality {
    /// An api provider whose endpoint host is loopback (`localhost`, `127.0.0.0/8`, // ip-gate-allow
    /// `::1`): the clip stays on this machine.
    Local,
    /// An api provider anywhere else.
    Remote,
    /// A subprocess clipborg spawns. It runs here, but what it does with the clip is up
    /// to it — a CLI agent usually calls a remote API itself — so it is neither `Local`
    /// nor provably `Remote`, and is treated like `Remote` where it matters.
    Harness,
    /// Client side only: the daemon sent nothing this client understands.
    Unknown,
}

impl Locality {
    /// The wire / display name: `local`, `remote`, `harness`.
    pub fn as_str(self) -> &'static str {
        match self {
            Locality::Local => "local",
            Locality::Remote => "remote",
            Locality::Harness => "harness",
            Locality::Unknown => "unknown",
        }
    }

    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("local") => Locality::Local,
            Some("remote") => Locality::Remote,
            Some("harness") => Locality::Harness,
            _ => Locality::Unknown,
        }
    }

    /// Whether a credential-shaped clip needs a `y` before it goes to this backend:
    /// anything not known to be local does. The one copy of this rule: the daemon's
    /// `clipborg::llm::send_needs_confirm` calls it too.
    pub fn needs_secret_confirm(self) -> bool {
        self != Locality::Local
    }

    /// Whether a backend cue names this locality after its target (` · remote`). A harness's
    /// doesn't: its target, [`harness_target`], already says `harness`. The one copy of this
    /// rule for Rust; the QML dialog's `llmCueParts` and backend rows repeat it.
    pub fn shows_in_cue(self) -> bool {
        self != Locality::Harness
    }
}

/// A harness's cue target: `harness <label>`. The one place it is spelled for Rust; the
/// QML dialog's `llmCueParts` repeats it.
pub fn harness_target(label: &str) -> String {
    format!("harness {label}")
}

/// The cue a picker shows after a label: `provider/model · remote`, `… · local`, or
/// `harness <name>`. `None` when the daemon sent no backend.
pub fn cue_text(backend: Option<&str>, locality: Option<&str>) -> Option<String> {
    cue_parts(backend, locality).map(|(target, tail)| target + &tail)
}

/// [`cue_text`] split where a narrow row may cut it: the target, which can be cut (with
/// `…`), and the ` · locality` tail, which must always show — it is the part that says the
/// clip leaves the machine. The tail is empty for a harness (see [`Locality::shows_in_cue`])
/// and for an older daemon that sends no locality.
pub fn cue_parts(backend: Option<&str>, locality: Option<&str>) -> Option<(String, String)> {
    let backend = backend.filter(|b| !b.is_empty())?;
    let tail = match locality.filter(|l| Locality::parse(Some(l)).shows_in_cue()) {
        Some(l) => format!(" · {l}"),
        None => String::new(),
    };
    Some((backend.to_string(), tail))
}

/// A finished title such as `Summarize — provider/model · remote`, split before its ` ·
/// locality` tail (one word after the last ` · `), so a narrow title can cut the head and
/// keep the tail. A title with no such tail (a harness, an older daemon) is all head.
pub fn split_locality(title: &str) -> (&str, &str) {
    match title.rfind(" · ") {
        Some(i)
            if !title[i + " · ".len()..].is_empty() && !title[i + " · ".len()..].contains(' ') =>
        {
            title.split_at(i)
        }
        _ => (title, ""),
    }
}

/// The llm send confirm, in the same words on every surface (the QML dialog duplicates
/// these next to a comment pointing here). The keys line under the question.
pub const SEND_CONFIRM_KEYS: &str = "y send · any other key cancels";

/// The confirm's first sentence: why it asks. `reason` is "looks like a credential (<rule>)"
/// or "couldn't be checked for secrets".
pub fn send_confirm_reason(reason: &str) -> String {
    format!("This clip {reason}.")
}

/// The confirm's question: where the clip goes (`target`, a [`cue_text`]) and for which
/// prompt. `(y/N)`: only `y` sends, so anything else is the default, no.
pub fn send_confirm_ask(target: &str, prompt: &str) -> String {
    format!("Send it to {target} ({prompt})? (y/N)")
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LlmPromptsResp {
    #[serde(default)]
    pub prompts: Vec<LlmPrompt>,
}

/// Which request field a backend's `key` goes back in: `harness` or `api`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LlmBackendKind {
    #[default]
    Harness,
    Api,
    /// A kind this client doesn't know (a newer daemon). Shown, never sent.
    #[serde(other)]
    Unknown,
}

/// One row of `llm_backends`: every harness, and every provider/model pair.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LlmBackend {
    pub kind: LlmBackendKind,
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// `local`, `remote` or `harness` — see [`Locality`]. Omitted by older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locality: Option<String>,
}

impl LlmBackend {
    pub fn locality(&self) -> Locality {
        Locality::parse(self.locality.as_deref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LlmBackendsResp {
    #[serde(default)]
    pub backends: Vec<LlmBackend>,
    /// The key the prompt would resolve to with no override; empty when none is configured.
    #[serde(default)]
    pub default_key: String,
}

/// The blocking `llm` op's answer. A tmux run sets `tmux_session` and nothing else; a
/// capture run carries the text in `output`, and `entry_id` / `copied` say where it went.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LlmResp {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub entry_id: Option<i64>,
    #[serde(default)]
    pub copied: bool,
    #[serde(default)]
    pub tmux_session: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
}

/// One line of an `llm_stream` answer: deltas, any number of errors, then exactly one
/// `done` — after an error too, so a reader can always wait for it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LlmFrame {
    Delta {
        #[serde(default)]
        text: String,
    },
    Error {
        #[serde(default)]
        message: String,
    },
    /// `entry_id` / `copied` are present only when there was text to route.
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entry_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copied: Option<bool>,
    },
    /// An event this client doesn't know (a newer daemon). [`crate::client::Client::llm_stream`]
    /// skips it rather than ending the stream as malformed.
    #[serde(other)]
    Unknown,
}

/// `llm_insert`: an already-shown result stored after the fact (the result view's `i`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LlmInsertResp {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub entry_id: Option<i64>,
}

/// One line of a `subscribe` feed after the initial `{"ok":true}`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Changed,
}

// ---- where the socket lives -----------------------------------------------------------

/// XDG first, platform default second — the daemon's `platform::xdg_or`, duplicated here
/// because a GUI must find the socket the daemon bound without linking the daemon.
///
/// `dirs` knows the platform-correct answer but on macOS ignores `XDG_*`; a person who syncs
/// one set of dotfiles across Linux and a Mac has `XDG_RUNTIME_DIR` set on both, and the
/// daemon honours it, so the client must too.
fn xdg_or(var: &str, fallback: Option<PathBuf>) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or(fallback)
}

/// Where the IPC socket lives. macOS has no runtime dir, so it lands beside the data.
pub fn runtime_dir() -> Option<PathBuf> {
    xdg_or(
        "XDG_RUNTIME_DIR",
        dirs::runtime_dir().or_else(dirs::data_dir),
    )
}

/// `$XDG_RUNTIME_DIR/clipborg.sock` (or beside the data where there is no runtime dir), or
/// `<temp>/clipborg-<uid>/clipborg.sock` when there is neither. The one definition of the
/// path, for the daemon and every Rust client; see [`socket`] for the checks around it.
#[cfg(unix)]
pub fn socket_path() -> PathBuf {
    socket::socket_dir().join("clipborg.sock")
}

#[cfg(test)]
mod llm_cue_tests {
    use super::*;

    #[test]
    fn prompt_display_carries_the_backend_and_locality() {
        let p: LlmPrompt = serde_json::from_str(
            r#"{"id":"s","label":"Summarize","backend":"anthropic/m","locality":"remote"}"#,
        )
        .unwrap();
        assert_eq!(p.display(), "Summarize — anthropic/m · remote");
        assert_eq!(p.locality(), Locality::Remote);
        let h: LlmPrompt = serde_json::from_str(
            r#"{"id":"s","label":"Summarize","backend":"harness claude","locality":"harness"}"#,
        )
        .unwrap();
        assert_eq!(h.display(), "Summarize — harness claude");
    }

    #[test]
    fn an_older_daemon_shows_the_label_and_confirms_secrets() {
        let p: LlmPrompt = serde_json::from_str(r#"{"id":"s","label":"Summarize"}"#).unwrap();
        assert_eq!(p.display(), "Summarize");
        assert_eq!(p.locality(), Locality::Unknown);
        assert!(p.locality().needs_secret_confirm());
        let b: LlmBackend =
            serde_json::from_str(r#"{"kind":"api","key":"a/m","label":"a"}"#).unwrap();
        assert_eq!(b.locality(), Locality::Unknown);
        assert_eq!(Locality::parse(Some("martian")), Locality::Unknown);
    }

    /// A narrow row cuts the first part and keeps the locality: the two parts are always the
    /// whole of `display()`.
    #[test]
    fn display_parts_keep_the_locality_apart() {
        for json in [
            r#"{"id":"s","label":"S","backend":"anthropic/m","locality":"remote"}"#,
            r#"{"id":"s","label":"S","backend":"harness claude","locality":"harness"}"#,
            r#"{"id":"s","label":"S"}"#,
        ] {
            let p: LlmPrompt = serde_json::from_str(json).unwrap();
            let (head, tail) = p.display_parts();
            assert_eq!(format!("{head}{tail}"), p.display(), "{json}");
        }
        assert_eq!(
            cue_parts(Some("anthropic/m"), Some("remote")),
            Some(("anthropic/m".into(), " · remote".into()))
        );
        assert_eq!(
            cue_parts(Some("harness claude"), Some("harness")),
            Some(("harness claude".into(), String::new()))
        );
        assert_eq!(cue_parts(None, Some("remote")), None);
    }

    #[test]
    fn a_title_splits_before_its_locality() {
        assert_eq!(
            split_locality("Summarize — anthropic/m · remote"),
            ("Summarize — anthropic/m", " · remote")
        );
        assert_eq!(
            split_locality("Rewrite — harness claude"),
            ("Rewrite — harness claude", "")
        );
        // a ` · ` inside the label is not a locality
        assert_eq!(split_locality("a · b c"), ("a · b c", ""));
        assert_eq!(split_locality("S"), ("S", ""));
    }

    #[test]
    fn the_send_confirm_reads_the_same_everywhere() {
        assert_eq!(
            format!(
                "{} {}",
                send_confirm_reason("looks like a credential (gitlab-pat)"),
                send_confirm_ask("anthropic/m · remote", "Summarize")
            ),
            "This clip looks like a credential (gitlab-pat). \
             Send it to anthropic/m · remote (Summarize)? (y/N)"
        );
        assert_eq!(SEND_CONFIRM_KEYS, "y send · any other key cancels");
    }

    #[test]
    fn only_local_skips_the_secret_confirm() {
        assert!(!Locality::Local.needs_secret_confirm());
        assert!(Locality::Remote.needs_secret_confirm());
        assert!(Locality::Harness.needs_secret_confirm());
    }
}
