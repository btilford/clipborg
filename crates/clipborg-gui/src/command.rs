//! The `:` command line — vim's, for the popup.
//!
//! One parser for both places it opens: the main popup (`:` in list or preview focus) and the
//! settings panel. Parsing is pure and tested here; the popup decides what each command means
//! where it was typed (`:q` closes the panel inside settings, the popup outside it).
//!
//! Error wording is vim's own (`E492`, `E518`, …) since the convention is borrowed from there.

use crate::settings::{FIELDS, Field};

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `:w`
    Write,
    /// `:wq`, `:x`
    WriteQuit,
    /// `:q` — refused while settings are unsaved.
    Quit,
    /// `:q!`
    ForceQuit,
    Set(SetOp),
    /// `:settings` — open the panel.
    Settings,
    /// `:tab urls`, `:tab 3`
    Tab(String),
    /// `:tree` — flat ⇄ tree.
    Tree,
    /// `:pin forever|session|none`, `:pin 24h` (= until now + 24h)
    Pin(Pin),
    /// `:delete`, `:d`
    Delete,
    Help,
    /// `:!cmd` — run a shell command on the selected clip (see `shell.rs`).
    Shell(String),
    /// `:yank`, `:y` — copy the last command's output.
    Yank,
    /// `:save`, `:sav` — store the last command's output as a new clip.
    SaveOutput,
    /// `:term cmd`, `:terminal` — run a command in a terminal window (for interactive ones).
    Term(String),
    /// `:edit [editor]`, `:e` — edit the clip in the terminal editor (`[commands] editor`, then
    /// `$EDITOR`); `builtin` (or nothing configured) = the popup's own editor.
    Edit(Option<String>),
    /// `:gedit [editor]`, `:ge` — edit it in the graphical editor (`[commands] gui_editor`).
    GEdit(Option<String>),
    /// `:fetch` — load the clip's remote images now (Ctrl-I), when `[remote] preview_images`
    /// is `ask` or `on`.
    Fetch,
    /// `:play` — play / pause the clip's media (Space in the preview).
    Play,
    /// `:title [text]`, `:note [text]`, `:category [cat]`, `:tag t…`, `:untag t…` — the clip's
    /// metadata. No argument unsets the value (a fetched one shows again).
    Meta(clipborg_ipc::MetaEditReq),
    /// `:llm` — the prompt list (Ctrl-L); `:llm PROMPT` runs it; `:llm PROMPT ?` picks its
    /// backend first; `:llm PROMPT BACKEND` runs it on that harness or provider/model.
    Llm {
        prompt: Option<String>,
        backend: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pin {
    Mode(&'static str),
    UntilSecs(i64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SetOp {
    pub field: Field,
    pub action: SetAction,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SetAction {
    /// `opt=v`, `opt v`, `opt:v`
    Assign(String),
    /// `opt+=n` / `opt-=n` — numbers only.
    Add(f32),
    /// `opt?`, or a bare non-switch `opt`
    Show,
    /// `opt&` — back to inherited.
    Reset,
    /// bare switch `opt` → on, `noopt` → off, `opt!`/`invopt` → toggle
    Switch(Option<bool>),
}

/// `:set` names. Each field's own label works too (`font size` aside — it has a space), so
/// what the settings panel shows and what `:set` takes are the same words.
const OPTION_NAMES: &[(&str, Field)] = &[
    ("icon", Field::Icon),
    ("opacity", Field::Opacity),
    ("op", Field::Opacity),
    ("backdrop", Field::Backdrop),
    ("fontsize", Field::FontSize),
    ("font_size", Field::FontSize),
    ("fs", Field::FontSize),
    ("radius", Field::Radius),
    ("padding", Field::Pad),
    ("pad", Field::Pad),
    ("font", Field::FontUi),
    ("font_ui", Field::FontUi),
    ("guifont", Field::FontUi),
    ("mono", Field::FontMono),
    ("font_mono", Field::FontMono),
    ("accent", Field::Accent),
    ("bg", Field::Bg),
    ("background", Field::Bg),
    ("surface", Field::Surface),
    ("fg", Field::Fg),
    ("text", Field::Fg),
    ("subtext", Field::Subtext),
    ("muted", Field::Subtext),
    ("urgent", Field::Urgent),
    ("wallust", Field::Wallust),
    ("wallust_path", Field::PalettePath),
    ("palette", Field::PalettePath),
    ("warm_base", Field::WarmBase),
    ("warmbase", Field::WarmBase),
    ("pin_accent", Field::PinAccent),
    ("pinaccent", Field::PinAccent),
];

/// Commands, for completion and `:help`.
pub const COMMANDS: &[&str] = &[
    "set", "w", "wq", "x", "q", "q!", "settings", "tab", "tree", "pin", "delete", "help", "yank",
    "save", "term", "edit", "gedit", "llm", "fetch", "play", "title", "note", "category", "tag",
    "untag",
];

pub fn field_by_name(name: &str) -> Option<Field> {
    let name = name.to_ascii_lowercase();
    OPTION_NAMES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, f)| *f)
}

/// The canonical `:set` name for a field — the first entry in `OPTION_NAMES`.
pub fn option_name(f: Field) -> &'static str {
    OPTION_NAMES
        .iter()
        .find(|(_, g)| *g == f)
        .map(|(n, _)| *n)
        .unwrap_or("?")
}

fn is_switch(f: Field) -> bool {
    matches!(f, Field::Wallust | Field::WarmBase | Field::PinAccent)
}

pub fn parse(line: &str) -> Result<Command, String> {
    let line = line.trim().trim_start_matches(':').trim();
    if line.is_empty() {
        return Err(String::new());
    }
    if let Some(cmd) = line.strip_prefix('!') {
        let cmd = cmd.trim();
        return if cmd.is_empty() {
            Err("E471: Argument required: :!command  (% = the clip as a file)".into())
        } else {
            Ok(Command::Shell(cmd.to_string()))
        };
    }
    let (cmd, rest) = match line.find(char::is_whitespace) {
        Some(i) => (&line[..i], line[i..].trim()),
        None => (line, ""),
    };
    match cmd {
        "w" | "write" => Ok(Command::Write),
        "wq" | "x" | "xit" | "wq!" | "x!" => Ok(Command::WriteQuit),
        "q" | "quit" => Ok(Command::Quit),
        "q!" | "quit!" => Ok(Command::ForceQuit),
        "se" | "set" => parse_set(rest).map(Command::Set),
        "settings" | "options" | "opt" => Ok(Command::Settings),
        "tab" | "tabn" if !rest.is_empty() => Ok(Command::Tab(rest.to_ascii_lowercase())),
        "tab" | "tabn" => Err("E471: Argument required".into()),
        "tree" => Ok(Command::Tree),
        "pin" => parse_pin(rest).map(Command::Pin),
        "d" | "delete" => Ok(Command::Delete),
        "h" | "help" => Ok(Command::Help),
        "y" | "yank" => Ok(Command::Yank),
        "te" | "ter" | "term" | "terminal" if !rest.is_empty() => Ok(Command::Term(rest.into())),
        "te" | "ter" | "term" | "terminal" => {
            Err("E471: Argument required: :term command  (e.g. :term nvim %)".into())
        }
        "e" | "edit" => Ok(Command::Edit((!rest.is_empty()).then(|| rest.to_string()))),
        "ge" | "gedit" => Ok(Command::GEdit((!rest.is_empty()).then(|| rest.to_string()))),
        "sav" | "save" => Ok(Command::SaveOutput),
        "fe" | "fetch" => Ok(Command::Fetch),
        "pl" | "play" => Ok(Command::Play),
        "ti" | "title" => Ok(Command::Meta(meta_value("title", rest)?)),
        "note" => Ok(Command::Meta(meta_value("note", rest)?)),
        "cat" | "category" => Ok(Command::Meta(meta_value("category", rest)?)),
        "tag" | "untag" => Ok(Command::Meta(meta_tags(cmd == "tag", rest)?)),
        "llm" => {
            let mut words = rest.split_whitespace().map(String::from);
            let (prompt, backend) = (words.next(), words.next());
            match words.next() {
                Some(extra) => Err(format!("E488: Trailing characters: {extra}")),
                None => Ok(Command::Llm { prompt, backend }),
            }
        }
        other => Err(format!("E492: Not an editor command: {other}")),
    }
}

fn parse_pin(arg: &str) -> Result<Pin, String> {
    match arg {
        "" => Err("E471: Argument required: forever, session, none, or a duration like 24h".into()),
        "forever" | "session" | "none" => Ok(Pin::Mode(match arg {
            "forever" => "forever",
            "session" => "session",
            _ => "none",
        })),
        d => crate::model::parse_duration_secs(d)
            .map(Pin::UntilSecs)
            .ok_or_else(|| format!("E474: Invalid argument: {d}")),
    }
}

fn parse_set(arg: &str) -> Result<SetOp, String> {
    if arg.is_empty() {
        return Err("E471: Argument required (see :help)".into());
    }
    // The option name is the leading word; what follows decides the operation. Splitting on
    // the first `=` anywhere would cut `:set palette /a=b` in the wrong place.
    let n = arg
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(arg.len());
    let (name, rest) = arg.split_at(n);
    let number = |op: &str, v: &str| -> Result<f32, String> {
        v.trim()
            .parse()
            .map_err(|_| format!("E521: Number required after {op}: {}", v.trim()))
    };
    let (name, action) = if rest.is_empty() {
        if let Some(n) = name
            .strip_prefix("inv")
            .filter(|n| field_by_name(n).is_some())
        {
            (n, SetAction::Switch(None))
        } else if let Some(n) = name
            .strip_prefix("no")
            .filter(|n| field_by_name(n).is_some())
        {
            (n, SetAction::Switch(Some(false)))
        } else {
            (name, SetAction::Switch(Some(true)))
        }
    } else if rest == "?" {
        (name, SetAction::Show)
    } else if rest == "&" {
        (name, SetAction::Reset)
    } else if rest == "!" {
        (name, SetAction::Switch(None))
    } else if let Some(v) = rest.strip_prefix("+=") {
        (name, SetAction::Add(number("+=", v)?))
    } else if let Some(v) = rest.strip_prefix("-=") {
        (name, SetAction::Add(-number("-=", v)?))
    } else if let Some(v) = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':')) {
        (name, SetAction::Assign(v.trim().to_string()))
    } else if rest.starts_with(char::is_whitespace) {
        // `:set opacity 0.5` — not vim, but what people type.
        (name, SetAction::Assign(rest.trim().to_string()))
    } else {
        return Err(format!("E518: Unknown option: {arg}"));
    };
    let field = field_by_name(name).ok_or_else(|| format!("E518: Unknown option: {name}"))?;
    let action = match action {
        // A bare non-switch shows its value, as in vim.
        SetAction::Switch(Some(true)) if !is_switch(field) => SetAction::Show,
        SetAction::Switch(_) if !is_switch(field) => {
            return Err(format!("E474: Invalid argument: {arg} (not a switch)"));
        }
        SetAction::Add(_)
            if !matches!(
                field,
                Field::Opacity | Field::FontSize | Field::Radius | Field::Pad
            ) =>
        {
            return Err(format!("E474: Invalid argument: {arg} (not a number)"));
        }
        a => a,
    };
    Ok(SetOp { field, action })
}

/// Tab completion: complete the command, or a `:set` option name. Returns the new line, or
/// `None` when nothing (or nothing unambiguous) completes — like vim's first <Tab>, minus
/// the menu.
pub fn complete(line: &str) -> Option<String> {
    let common = |cands: Vec<&str>, prefix: &str| -> Option<String> {
        let first = *cands.first()?;
        let mut len = first.len();
        for c in &cands[1..] {
            len = len.min(
                first
                    .bytes()
                    .zip(c.bytes())
                    .take_while(|(a, b)| a == b)
                    .count(),
            );
        }
        (len > prefix.len()).then(|| first[..len].to_string())
    };
    if let Some(rest) = line
        .strip_prefix("set ")
        .or_else(|| line.strip_prefix("se "))
    {
        let (head, word) = match rest.rfind(' ') {
            Some(i) => (&rest[..=i], &rest[i + 1..]),
            None => ("", rest),
        };
        let (neg, word) = match word.strip_prefix("no") {
            Some(w) if field_by_name(w).is_none() && !w.is_empty() => ("no", w),
            _ => ("", word),
        };
        // Canonical names only: aliases (`warmbase` beside `warm_base`) would make every
        // prefix ambiguous.
        let cands: Vec<&str> = FIELDS
            .iter()
            .map(|f| option_name(*f))
            .filter(|n| n.starts_with(word))
            .collect();
        let done = common(cands, word)?;
        let cmd = &line[..line.len() - rest.len()];
        return Some(format!("{cmd}{head}{neg}{done}"));
    }
    if line.contains(' ') {
        return None;
    }
    let cands: Vec<&str> = COMMANDS
        .iter()
        .copied()
        .filter(|c| c.starts_with(line))
        .collect();
    if cands.len() == 1 {
        return Some(format!("{} ", cands[0]));
    }
    common(cands, line)
}

/// `:title Some text` sets the clip's own title; `:title` alone unsets it.
fn meta_value(key: &str, rest: &str) -> Result<clipborg_ipc::MetaEditReq, String> {
    let mut edit = clipborg_ipc::MetaEditReq::default();
    if rest.is_empty() {
        edit.unset.push(key.into());
    } else {
        let value = if key == "category" {
            rest.to_ascii_lowercase()
        } else {
            rest.to_string()
        };
        clipborg_ipc::meta::check_value(key, &value).map_err(|e| format!("E474: {e}"))?;
        edit.set.insert(key.into(), value);
    }
    Ok(edit)
}

/// `:tag a b` / `:untag a b`.
fn meta_tags(add: bool, rest: &str) -> Result<clipborg_ipc::MetaEditReq, String> {
    let name = if add { "tag" } else { "untag" };
    let mut tags = Vec::new();
    for t in rest.split_whitespace() {
        tags.push(
            clipborg_ipc::meta::normalize_tag(t)
                .ok_or_else(|| format!("E474: invalid tag {t:?}"))?,
        );
    }
    if tags.is_empty() {
        return Err(format!("E471: Argument required: :{name} TAG…"));
    }
    let mut edit = clipborg_ipc::MetaEditReq::default();
    if add {
        edit.tag_add = tags;
    } else {
        edit.tag_remove = tags;
    }
    Ok(edit)
}

pub fn help() -> String {
    let opts: Vec<&str> = FIELDS.iter().map(|f| option_name(*f)).collect();
    format!(
        ":!cmd (% = clip file)  ·  :yank :save  ·  :term cmd  ·  :edit [editor|builtin]  ·  :gedit [editor]  ·  :llm [PROMPT [?|BACKEND]]  ·  Ctrl-I / :fetch (remote images, page card; needs [remote] … = ask or on in config.toml)  ·  :play (media)  ·  :title :note :category [v]  ·  :tag :untag TAG…  ·  :set {{{}}} [=v | +=n | -=n | ? | &]  ·  :w :wq :q :q!  ·  :settings  ·  :tab NAME|N  ·  :tree  ·  :pin MODE|24h  ·  :delete",
        opts.join(",")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(s: &str) -> SetOp {
        match parse(s).unwrap() {
            Command::Set(op) => op,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn set_forms() {
        let a = |v: &str| SetAction::Assign(v.into());
        assert_eq!(
            set(":set opacity 0.5"),
            SetOp {
                field: Field::Opacity,
                action: a("0.5")
            }
        );
        assert_eq!(set("set opacity=0.5").action, a("0.5"));
        assert_eq!(set("se opacity:0.5").action, a("0.5"));
        assert_eq!(set("set opacity+=0.1").action, SetAction::Add(0.1));
        assert_eq!(set("set fs-=2").action, SetAction::Add(-2.0));
        assert_eq!(set("set opacity?").action, SetAction::Show);
        assert_eq!(
            set("set opacity").action,
            SetAction::Show,
            "bare non-switch shows"
        );
        assert_eq!(set("set opacity&").action, SetAction::Reset);
        assert_eq!(set("set accent=#ff6600").action, a("#ff6600"));
        assert_eq!(set("set mono=JetBrains Mono").action, a("JetBrains Mono"));
        assert_eq!(set("set mono JetBrains Mono").action, a("JetBrains Mono"));
        assert_eq!(
            set("set palette /a=b"),
            SetOp {
                field: Field::PalettePath,
                action: a("/a=b")
            }
        );
    }

    #[test]
    fn switches() {
        assert_eq!(set("set wallust").action, SetAction::Switch(Some(true)));
        assert_eq!(set("set nowallust").action, SetAction::Switch(Some(false)));
        assert_eq!(set("set wallust!").action, SetAction::Switch(None));
        assert_eq!(set("set invwarm_base").action, SetAction::Switch(None));
        assert_eq!(
            set("set wallust=off").action,
            SetAction::Assign("off".into())
        );
        assert!(parse("set opacity!").unwrap_err().contains("not a switch"));
        assert!(parse("set accent+=1").unwrap_err().contains("not a number"));
    }

    #[test]
    fn errors() {
        assert_eq!(
            parse("set nope=1").unwrap_err(),
            "E518: Unknown option: nope"
        );
        assert_eq!(
            parse("frob").unwrap_err(),
            "E492: Not an editor command: frob"
        );
        assert!(parse("set").unwrap_err().starts_with("E471"));
        assert!(parse("set opacity+=x").unwrap_err().starts_with("E521"));
        assert_eq!(parse("").unwrap_err(), "");
    }

    #[test]
    fn other_commands() {
        assert_eq!(parse("w"), Ok(Command::Write));
        assert_eq!(parse("x"), Ok(Command::WriteQuit));
        assert_eq!(parse("q!"), Ok(Command::ForceQuit));
        assert_eq!(parse("tab urls"), Ok(Command::Tab("urls".into())));
        assert_eq!(parse("pin 24h"), Ok(Command::Pin(Pin::UntilSecs(86400))));
        assert_eq!(parse("pin forever"), Ok(Command::Pin(Pin::Mode("forever"))));
        assert!(parse("pin soon").is_err());
        assert_eq!(parse("d"), Ok(Command::Delete));
        assert_eq!(parse("settings"), Ok(Command::Settings));
        assert_eq!(parse("!jq . %"), Ok(Command::Shell("jq . %".into())));
        assert_eq!(parse(":! wc -l"), Ok(Command::Shell("wc -l".into())));
        assert!(parse("!").unwrap_err().starts_with("E471"));
        assert_eq!(parse("y"), Ok(Command::Yank));
        assert_eq!(parse("save"), Ok(Command::SaveOutput));
        assert_eq!(parse("term nvim %"), Ok(Command::Term("nvim %".into())));
        assert!(parse("term").is_err());
        assert_eq!(parse("e"), Ok(Command::Edit(None)));
        assert_eq!(
            parse("e builtin"),
            Ok(Command::Edit(Some("builtin".into())))
        );
        assert_eq!(parse("gedit"), Ok(Command::GEdit(None)));
        assert_eq!(
            parse("llm"),
            Ok(Command::Llm {
                prompt: None,
                backend: None
            })
        );
        assert_eq!(
            parse("llm summarize ?"),
            Ok(Command::Llm {
                prompt: Some("summarize".into()),
                backend: Some("?".into())
            })
        );
        assert!(parse("llm a b c").unwrap_err().starts_with("E488"));
        assert_eq!(
            parse("ge zed --wait"),
            Ok(Command::GEdit(Some("zed --wait".into())))
        );
    }

    #[test]
    fn completion() {
        assert_eq!(complete("sett").as_deref(), Some("settings "));
        assert_eq!(complete("tr").as_deref(), Some("tree "));
        assert_eq!(complete("set opa").as_deref(), Some("set opacity"));
        assert_eq!(complete("set nowall").as_deref(), Some("set nowallust"));
        assert_eq!(complete("set warm").as_deref(), Some("set warm_base"));
        assert_eq!(complete("set zz"), None);
    }

    #[test]
    fn every_field_has_a_set_name() {
        for f in FIELDS {
            assert_ne!(option_name(f), "?", "{f:?}");
            assert_eq!(field_by_name(option_name(f)), Some(f));
        }
    }

    #[test]
    fn fetch() {
        assert_eq!(parse(":fetch"), Ok(Command::Fetch));
        assert_eq!(parse("fe"), Ok(Command::Fetch));
        assert_eq!(complete("fet").as_deref(), Some("fetch "));
    }

    #[test]
    fn meta_commands() {
        let edit = |s: &str| match parse(s).unwrap() {
            Command::Meta(e) => e,
            other => panic!("{other:?}"),
        };
        let e = edit(":title Release notes");
        assert_eq!(
            e.set.get("title").map(String::as_str),
            Some("Release notes")
        );
        assert_eq!(edit(":title").unset, vec!["title".to_string()]);
        assert_eq!(edit("note read  later").set["note"], "read  later");
        assert_eq!(edit(":cat Code").set["category"], "code");
        assert!(parse(":category video").is_err());
        assert_eq!(edit(":tag #Work to-read").tag_add, vec!["work", "to-read"]);
        assert_eq!(edit(":untag work").tag_remove, vec!["work"]);
        assert!(parse(":tag").is_err());
        assert!(parse(":tag a,b").is_err());
        assert_eq!(complete("unt").as_deref(), Some("untag "));
    }
}
