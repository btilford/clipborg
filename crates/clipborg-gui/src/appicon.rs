//! Per-row app icons: app_class (a Wayland app_id or X11 class) → `.desktop` entry →
//! `Icon=` → a file in the icon theme.
//!
//! The QuickShell dialog gets this from Quickshell's `DesktopEntries.heuristicLookup` and
//! `Quickshell.iconPath`; this is the same lookup without Qt. The entry's `Icon=` is what is
//! wanted, not the app_id: `brave-browser` has the icon `brave-desktop`, and the theme has
//! nothing named `brave-browser`.
//!
//! * **Matching is lenient**, because app_ids and desktop-file ids disagree on case and on
//!   reverse-DNS prefixes: an exact id, then a case-insensitive id, then `StartupWMClass`,
//!   then the last reverse-DNS component (`org.gnome.Nautilus` ~ `nautilus`).
//! * **Themes**: the current one (KDE's `kdeglobals`, GTK's `settings.ini`, then
//!   `gsettings`) and what it inherits, then `hicolor`, `Adwaita` and `breeze`, then
//!   `pixmaps`. Each theme's `index.theme` says which directories hold which sizes.
//! * **An absolute `Icon=`** is used as it is.
//!
//! The scan reads every `.desktop` file once per process, so [`lookup`] blocks: call it off
//! the UI thread. Results are cached. Off freedesktop platforms (macOS, Windows) it always
//! answers `None`, and the row keeps its category glyph.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The size the rows draw at (16 px) doubled, for HiDPI. Scalable icons beat any fixed size.
const WANT_SIZE: u32 = 32;
/// Formats GPUI's `img` can decode. XPM can't be, so it is never offered.
const EXTS: [&str; 2] = ["png", "svg"];
const FALLBACK_THEMES: [&str; 3] = ["hicolor", "Adwaita", "breeze"];

/// The parts of a `.desktop` file the lookup needs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DesktopEntry {
    /// The desktop-file id: the path under `applications/`, `/` → `-`, without `.desktop`.
    pub id: String,
    pub icon: Option<String>,
    pub wm_class: Option<String>,
}

/// `[Desktop Entry]` keys, ignoring every other group and localised keys. `Hidden=true`
/// means "deleted" in the spec, so it is no entry at all.
pub fn parse_desktop(id: &str, text: &str) -> Option<DesktopEntry> {
    let mut e = DesktopEntry {
        id: id.to_string(),
        ..Default::default()
    };
    let mut in_main = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "Icon" if !v.is_empty() => e.icon = Some(v.to_string()),
            "StartupWMClass" if !v.is_empty() => e.wm_class = Some(v.to_string()),
            "Hidden" if v == "true" => return None,
            _ => {}
        }
    }
    Some(e)
}

/// `kde/org.kde.foo.desktop` (relative to an `applications` dir) → `kde-org.kde.foo`.
pub fn desktop_id(rel: &Path) -> String {
    let s = rel.to_string_lossy().replace(['/', '\\'], "-");
    s.strip_suffix(".desktop").unwrap_or(&s).to_string()
}

fn last_component(s: &str) -> &str {
    s.rsplit('.').next().unwrap_or(s)
}

/// How well `e` matches `app`; lower is better, `None` is no match.
fn rank(app: &str, e: &DesktopEntry) -> Option<u8> {
    if e.id == app {
        return Some(0);
    }
    if e.id.eq_ignore_ascii_case(app) {
        return Some(1);
    }
    if e.wm_class
        .as_deref()
        .is_some_and(|w| w.eq_ignore_ascii_case(app))
    {
        return Some(2);
    }
    // Reverse-DNS either way round: id `org.gnome.Nautilus` for app `nautilus`, or app
    // `org.mozilla.firefox` for id `firefox`. A bare word has itself as last component,
    // so require a dot on the side being shortened.
    if e.id.contains('.') && last_component(&e.id).eq_ignore_ascii_case(app) {
        return Some(3);
    }
    if app.contains('.') && last_component(app).eq_ignore_ascii_case(&e.id) {
        return Some(4);
    }
    None
}

/// The best entry for `app`. On a tie the earlier entry wins, and entries come in data-dir
/// precedence order (the user's own first), so an override beats the system file.
pub fn best_match<'a>(app: &str, entries: &'a [DesktopEntry]) -> Option<&'a DesktopEntry> {
    if app.is_empty() {
        return None;
    }
    let mut best: Option<(u8, &DesktopEntry)> = None;
    for e in entries {
        if let Some(r) = rank(app, e)
            && best.is_none_or(|(b, _)| r < b)
        {
            best = Some((r, e));
            if r == 0 {
                break;
            }
        }
    }
    best.map(|(_, e)| e)
}

/// One `[subdir]` group of an `index.theme`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeDir {
    pub path: String,
    pub size: u32,
    pub scalable: bool,
    /// `Context=Applications`, or a path that says `apps`.
    pub apps: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ThemeIndex {
    pub dirs: Vec<ThemeDir>,
    pub inherits: Vec<String>,
}

/// The `Directories`, `Inherits` and per-directory `Size`/`Type`/`Context` of an
/// `index.theme`. Directories are kept in `Directories=` order.
pub fn parse_index_theme(text: &str) -> ThemeIndex {
    let mut groups: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(g) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = g.to_string();
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            groups
                .entry(group.clone())
                .or_default()
                .insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let list = |v: Option<&String>| -> Vec<String> {
        v.map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
    };
    let main = groups.get("Icon Theme");
    let dirs = list(main.and_then(|m| m.get("Directories")))
        .into_iter()
        .map(|path| {
            let g = groups.get(&path);
            let get = |k: &str| g.and_then(|g| g.get(k));
            ThemeDir {
                size: get("Size").and_then(|s| s.parse().ok()).unwrap_or(0),
                scalable: get("Type").is_some_and(|t| t == "Scalable"),
                apps: get("Context").is_some_and(|c| c == "Applications")
                    || path.split('/').any(|p| p == "apps"),
                path,
            }
        })
        .collect();
    ThemeIndex {
        dirs,
        inherits: list(main.and_then(|m| m.get("Inherits"))),
    }
}

/// The directories worth looking in, best first: app directories only (when the theme has
/// any), scalable ones first, then fixed sizes by distance from `want`, larger before
/// smaller on a tie (downscaling looks better than upscaling).
pub fn ranked_dirs(index: &ThemeIndex, want: u32) -> Vec<&str> {
    let any_apps = index.dirs.iter().any(|d| d.apps);
    let mut dirs: Vec<&ThemeDir> = index.dirs.iter().filter(|d| d.apps || !any_apps).collect();
    dirs.sort_by_key(|d| {
        let dist = if d.scalable {
            0
        } else {
            d.size.abs_diff(want) + 1
        };
        (dist, d.size < want)
    });
    dirs.into_iter().map(|d| d.path.as_str()).collect()
}

/// `Icon=` values sometimes carry an extension, which the spec says not to; drop it.
pub fn icon_name(icon: &str) -> &str {
    for ext in ["png", "svg", "xpm"] {
        if let Some(stem) = icon.strip_suffix(ext).and_then(|s| s.strip_suffix('.')) {
            return stem;
        }
    }
    icon
}

/// The current icon theme names, most authoritative first: kdeglobals on KDE, else
/// gsettings; GTK's settings.ini either way. All of them, deduplicated — whichever one has
/// the icon wins.
fn current_themes() -> Vec<String> {
    let config = dirs::config_dir();
    let ini_value = |file: &str, group: &str, key: &str| -> Option<String> {
        let text = std::fs::read_to_string(config.as_ref()?.join(file)).ok()?;
        let mut in_group = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_group = line == group;
            } else if in_group
                && let Some((k, v)) = line.split_once('=')
                && k.trim() == key
            {
                return Some(v.trim().to_string()).filter(|v| !v.is_empty());
            }
        }
        None
    };
    let kde = || ini_value("kdeglobals", "[Icons]", "Theme");
    let gtk = || ini_value("gtk-3.0/settings.ini", "[Settings]", "gtk-icon-theme-name");
    let gsettings = || {
        let mut cmd = std::process::Command::new("gsettings");
        cmd.args(["get", "org.gnome.desktop.interface", "icon-theme"]);
        output_within(cmd, GSETTINGS_TIMEOUT)
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().trim_matches('\'').to_string())
            .filter(|s| !s.is_empty())
    };
    let on_kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("KDE"));
    let found = if on_kde {
        [kde(), gtk(), gsettings()]
    } else {
        [gsettings(), gtk(), kde()]
    };
    let mut out: Vec<String> = Vec::new();
    for t in found.into_iter().flatten() {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// How long `gsettings` may take. It runs inside the icon cache's `OnceLock` init, so a
/// hung D-Bus would otherwise block every icon lookup forever.
const GSETTINGS_TIMEOUT: Duration = Duration::from_millis(500);

/// Run `cmd` (stdout piped, stdin and stderr null) and collect its output, or kill it and
/// return `None` if it has not exited within `timeout`.
fn output_within(
    mut cmd: std::process::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// `$XDG_DATA_HOME`, then `$XDG_DATA_DIRS` (default `/usr/local/share:/usr/share`).
fn data_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(h) = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
    {
        out.push(h);
    }
    let sys = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    out.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    out
}

fn scan_applications(dirs: &[PathBuf]) -> Vec<DesktopEntry> {
    fn walk(
        root: &Path,
        dir: &Path,
        depth: u8,
        seen: &mut HashSet<String>,
        out: &mut Vec<DesktopEntry>,
    ) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for ent in rd.flatten() {
            let path = ent.path();
            if path.is_dir() {
                if depth < 3 {
                    walk(root, &path, depth + 1, seen, out);
                }
                continue;
            }
            if path.extension().is_none_or(|e| e != "desktop") {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let id = desktop_id(rel);
            // An id seen in an earlier (higher-precedence) dir shadows this one, even if
            // the earlier one was Hidden.
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(e) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| parse_desktop(&id, &t))
            {
                out.push(e);
            }
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for d in dirs {
        let root = d.join("applications");
        walk(&root, &root, 0, &mut seen, &mut out);
    }
    out
}

struct Resolver {
    entries: Vec<DesktopEntry>,
    /// Icon base dirs: `~/.local/share/icons`, `~/.icons`, `$XDG_DATA_DIRS/icons`.
    icon_bases: Vec<PathBuf>,
    pixmaps: Vec<PathBuf>,
    /// The themes to search, in order, inherits already expanded.
    themes: Vec<(String, ThemeIndex)>,
}

impl Resolver {
    fn new() -> Self {
        let data = data_dirs();
        let mut icon_bases: Vec<PathBuf> = Vec::new();
        if let Some(first) = data.first() {
            icon_bases.push(first.join("icons"));
        }
        if let Some(h) = dirs::home_dir() {
            icon_bases.push(h.join(".icons"));
        }
        icon_bases.extend(data.iter().skip(1).map(|d| d.join("icons")));
        let mut pixmaps: Vec<PathBuf> = data.iter().map(|d| d.join("pixmaps")).collect();
        pixmaps.push(PathBuf::from("/usr/share/pixmaps"));
        pixmaps.dedup();

        let mut r = Self {
            entries: scan_applications(&data),
            icon_bases,
            pixmaps,
            themes: Vec::new(),
        };
        // The current themes and everything they inherit (breadth-first) come before the
        // fallbacks, so `Papirus-Dark → Papirus` is searched ahead of hicolor.
        let mut seen = HashSet::new();
        let fallbacks: Vec<String> = FALLBACK_THEMES.iter().map(|s| s.to_string()).collect();
        for start in [current_themes(), fallbacks] {
            let mut queue: std::collections::VecDeque<String> = start.into();
            while let Some(name) = queue.pop_front() {
                if !seen.insert(name.clone()) {
                    continue;
                }
                // The first index.theme found wins, as in the spec.
                let Some(index) = r.icon_bases.iter().find_map(|b| {
                    std::fs::read_to_string(b.join(&name).join("index.theme"))
                        .ok()
                        .map(|t| parse_index_theme(&t))
                }) else {
                    continue;
                };
                queue.extend(index.inherits.iter().cloned());
                r.themes.push((name, index));
            }
        }
        r
    }

    fn find_icon(&self, icon: &str) -> Option<PathBuf> {
        let p = Path::new(icon);
        if p.is_absolute() {
            return p.is_file().then(|| p.to_path_buf());
        }
        let name = icon_name(icon);
        for (theme, index) in &self.themes {
            for dir in ranked_dirs(index, WANT_SIZE) {
                for base in &self.icon_bases {
                    let d = base.join(theme).join(dir);
                    for ext in EXTS {
                        let f = d.join(format!("{name}.{ext}"));
                        if f.is_file() {
                            return Some(f);
                        }
                    }
                }
            }
        }
        self.pixmaps.iter().find_map(|d| {
            EXTS.iter()
                .map(|ext| d.join(format!("{name}.{ext}")))
                .find(|f| f.is_file())
        })
    }

    fn resolve(&self, app: &str) -> Option<PathBuf> {
        let entry = best_match(app, &self.entries);
        // No entry, or one whose Icon= the themes lack: the app_id itself is often an icon
        // name too (QML does the same).
        entry
            .and_then(|e| e.icon.as_deref())
            .and_then(|i| self.find_icon(i))
            .or_else(|| self.find_icon(app))
            .or_else(|| self.find_icon(&app.to_lowercase()))
    }
}

/// The icon file for `app_class`, or `None` (the caller keeps its glyph). Blocking — the
/// first call scans every `.desktop` file — so call it off the UI thread.
pub fn lookup(app_class: &str) -> Option<PathBuf> {
    if !cfg!(all(unix, not(target_os = "macos"))) || app_class.is_empty() {
        return None;
    }
    static RESOLVER: OnceLock<Resolver> = OnceLock::new();
    static CACHE: OnceLock<Mutex<HashMap<String, Option<PathBuf>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(app_class)
    {
        return hit.clone();
    }
    let found = RESOLVER.get_or_init(Resolver::new).resolve(app_class);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(app_class.to_string(), found.clone());
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, icon: &str, wm: Option<&str>) -> DesktopEntry {
        DesktopEntry {
            id: id.into(),
            icon: Some(icon.into()),
            wm_class: wm.map(String::from),
        }
    }

    #[test]
    fn a_hung_command_is_killed_at_the_timeout() {
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("5");
        let start = Instant::now();
        assert!(output_within(cmd, Duration::from_millis(100)).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_quick_command_returns_its_output() {
        let mut cmd = std::process::Command::new("echo");
        cmd.arg("Papirus");
        let out = output_within(cmd, Duration::from_secs(5)).expect("echo runs");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "Papirus");
    }

    #[test]
    fn parses_the_main_group_only() {
        let text = "\
# comment
[Desktop Entry]
Name=Brave
Icon=brave-desktop
StartupWMClass=brave-browser
Exec=brave %U

[Desktop Action new-window]
Icon=other
";
        let e = parse_desktop("brave-browser", text).unwrap();
        assert_eq!(e.icon.as_deref(), Some("brave-desktop"));
        assert_eq!(e.wm_class.as_deref(), Some("brave-browser"));
        assert!(parse_desktop("x", "[Desktop Entry]\nHidden=true\nIcon=x\n").is_none());
        assert_eq!(
            parse_desktop("x", "[Desktop Entry]\nIcon=\n").unwrap().icon,
            None
        );
    }

    #[test]
    fn desktop_ids_follow_the_spec() {
        assert_eq!(desktop_id(Path::new("firefox.desktop")), "firefox");
        assert_eq!(
            desktop_id(Path::new("kde/org.kde.konsole.desktop")),
            "kde-org.kde.konsole"
        );
    }

    #[test]
    fn matching_is_lenient_and_ranked() {
        let entries = vec![
            entry("org.gnome.Nautilus", "org.gnome.Nautilus", None),
            entry("Alacritty", "Alacritty", None),
            entry("brave-browser", "brave-desktop", Some("Brave-browser")),
            entry("code-oss", "code-oss", Some("code")),
            entry("firefox", "firefox", None),
            entry("com.mitchellh.ghostty", "com.mitchellh.ghostty", None),
        ];
        let icon = |app: &str| best_match(app, &entries).and_then(|e| e.icon.clone());
        assert_eq!(icon("brave-browser").as_deref(), Some("brave-desktop"));
        assert_eq!(
            icon("alacritty").as_deref(),
            Some("Alacritty"),
            "case-insensitive id"
        );
        assert_eq!(icon("code").as_deref(), Some("code-oss"), "StartupWMClass");
        assert_eq!(
            icon("nautilus").as_deref(),
            Some("org.gnome.Nautilus"),
            "reverse-DNS id"
        );
        assert_eq!(
            icon("org.mozilla.firefox").as_deref(),
            Some("firefox"),
            "reverse-DNS app"
        );
        assert_eq!(
            icon("com.mitchellh.ghostty").as_deref(),
            Some("com.mitchellh.ghostty")
        );
        assert_eq!(icon("nonesuch"), None);
        assert_eq!(icon(""), None);
    }

    #[test]
    fn exact_beats_lenient_and_earlier_beats_later() {
        let entries = vec![
            entry("foo", "user-foo", None),
            entry("Foo", "exact", None),
            entry("foo", "system-foo", None),
        ];
        assert_eq!(
            best_match("Foo", &entries).unwrap().icon.as_deref(),
            Some("exact")
        );
        assert_eq!(
            best_match("foo", &entries).unwrap().icon.as_deref(),
            Some("user-foo")
        );
    }

    #[test]
    fn index_theme_dirs_rank_by_size() {
        let text = "\
[Icon Theme]
Name=Test
Inherits=breeze,hicolor
Directories=16x16/apps,32x32/apps,48x48/apps,scalable/apps,32x32/actions

[16x16/apps]
Size=16
Context=Applications
Type=Fixed

[32x32/apps]
Size=32
Context=Applications

[48x48/apps]
Size=48
Context=Applications

[scalable/apps]
Size=128
Context=Applications
Type=Scalable

[32x32/actions]
Size=32
Context=Actions
";
        let idx = parse_index_theme(text);
        assert_eq!(idx.inherits, vec!["breeze", "hicolor"]);
        assert_eq!(idx.dirs.len(), 5);
        assert_eq!(
            ranked_dirs(&idx, 32),
            vec!["scalable/apps", "32x32/apps", "48x48/apps", "16x16/apps"],
            "apps only, scalable first, larger before smaller"
        );
    }

    #[test]
    fn breeze_layout_counts_as_apps_by_path() {
        let idx = parse_index_theme(
            "[Icon Theme]\nDirectories=apps/48,actions/22\n[apps/48]\nSize=48\n[actions/22]\nSize=22\n",
        );
        assert_eq!(ranked_dirs(&idx, 32), vec!["apps/48"]);
    }

    #[test]
    fn icon_names_lose_their_extension() {
        assert_eq!(icon_name("foo.png"), "foo");
        assert_eq!(icon_name("foo.svg"), "foo");
        assert_eq!(icon_name("org.gnome.Nautilus"), "org.gnome.Nautilus");
        assert_eq!(icon_name("png"), "png");
    }
}
