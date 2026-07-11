use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme as SyntectTheme, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

/// In-process syntax highlighter for the detail-pane code preview. `SyntaxSet`/`ThemeSet`
/// parsing is a nontrivial cost (see syntect docs) — built once at TUI startup, not per
/// frame or per keystroke.
pub struct Highlighter {
    syntax_set: SyntaxSet,
    theme: SyntectTheme,
}

impl Highlighter {
    pub fn load() -> Self {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        let mut theme_set = ThemeSet::load_defaults();
        // Fixed bundled dark theme for now — most terminal usage here is dark (per the
        // existing ghostty/hyprland warm-dark defaults). Revisit only if it looks wrong
        // against a light wallust palette.
        let theme = theme_set
            .themes
            .remove("base16-ocean.dark")
            .unwrap_or_default();
        Self { syntax_set, theme }
    }

    /// Highlights `content` line-by-line, using `filetype` (a vim filetype string, e.g.
    /// "rust", "lua") for language lookup first, falling back to first-line content
    /// sniffing, falling back to plain text (no highlighting).
    pub fn highlight(&self, content: &str, filetype: Option<&str>) -> Vec<Line<'static>> {
        let syntax = filetype
            .and_then(|ft| self.syntax_set.find_syntax_by_token(ft))
            .or_else(|| self.syntax_set.find_syntax_by_first_line(content))
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text());

        let mut highlighter = HighlightLines::new(syntax, &self.theme);
        let mut lines = Vec::new();
        for line in LinesWithEndings::from(content) {
            let ranges = highlighter
                .highlight_line(line, &self.syntax_set)
                .unwrap_or_default();
            let spans: Vec<Span<'static>> = ranges
                .into_iter()
                .map(|(style, text)| {
                    let fg = style.foreground;
                    Span::styled(
                        text.trim_end_matches(['\n', '\r']).to_string(),
                        Style::default().fg(Color::Rgb(fg.r, fg.g, fg.b)),
                    )
                })
                .collect();
            lines.push(Line::from(spans));
        }
        lines
    }
}
