use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use rusqlite::Connection;
use std::io::Stdout;
use std::time::Duration;

use crate::actions::Action;
use crate::config::Config;
use crate::db::{self, DeleteFilter, Entry, ListFilter};
use crate::{copyback, editing};

enum Mode {
    Normal,
    Search(String),
    Filter(String),
    ConfirmDelete {
        ids: Vec<i64>,
        label: String,
    },
    ActionPicker {
        actions: Vec<Action>,
        selected: usize,
    },
}

struct App {
    entries: Vec<Entry>,
    state: ListState,
    mode: Mode,
    filter: ListFilter,
    status: String,
    all_actions: Vec<Action>,
}

impl App {
    fn selected_entry(&self) -> Option<&Entry> {
        self.state.selected().and_then(|i| self.entries.get(i))
    }

    fn reload(&mut self, conn: &Connection) -> Result<()> {
        self.entries = db::list(conn, &self.filter)?;
        let len = self.entries.len();
        match self.state.selected() {
            Some(i) if i >= len && len > 0 => self.state.select(Some(len - 1)),
            Some(_) if len == 0 => self.state.select(None),
            None if len > 0 => self.state.select(Some(0)),
            _ => {}
        }
        Ok(())
    }

    fn move_selection(&mut self, delta: i32) {
        let len = self.entries.len();
        if len == 0 {
            return;
        }
        let cur = self.state.selected().unwrap_or(0) as i32;
        let next = (cur + delta).clamp(0, len as i32 - 1);
        self.state.select(Some(next as usize));
    }
}

pub fn run(conn: &Connection, config: &Config) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = run_app(&mut terminal, conn, config);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    result
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    conn: &Connection,
    config: &Config,
) -> Result<()> {
    let mut app = App {
        entries: Vec::new(),
        state: ListState::default(),
        mode: Mode::Normal,
        filter: ListFilter {
            group_by: Some("app".into()),
            limit: Some(500),
            ..Default::default()
        },
        status:
            "j/k move  /search  f filter  Enter copy  a actions  p pin  e edit  d delete  D delete-all  q quit"
                .into(),
        all_actions: config.all_actions(),
    };
    app.reload(conn)?;

    loop {
        terminal.draw(|f| draw(f, &app))?;

        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }

        match &mut app.mode {
            Mode::Normal => match key.code {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Esc => {
                    app.filter = ListFilter {
                        group_by: Some("app".into()),
                        limit: Some(500),
                        ..Default::default()
                    };
                    app.reload(conn)?;
                    app.status = "filters cleared".into();
                }
                KeyCode::Char('j') | KeyCode::Down => app.move_selection(1),
                KeyCode::Char('k') | KeyCode::Up => app.move_selection(-1),
                KeyCode::Char('g') => app.state.select(if app.entries.is_empty() {
                    None
                } else {
                    Some(0)
                }),
                KeyCode::Char('G') => {
                    if !app.entries.is_empty() {
                        app.state.select(Some(app.entries.len() - 1));
                    }
                }
                KeyCode::Enter => {
                    if let Some(e) = app.selected_entry() {
                        let id = e.id;
                        copyback::copy(e)?;
                        db::touch(conn, id)?;
                        return Ok(());
                    }
                }
                KeyCode::Char('p') => {
                    if let Some(e) = app.selected_entry() {
                        let id = e.id;
                        let new_pinned = !e.pinned;
                        db::set_pinned(conn, id, new_pinned)?;
                        app.status = if new_pinned {
                            format!("pinned #{id}")
                        } else {
                            format!("unpinned #{id}")
                        };
                        app.reload(conn)?;
                    }
                }
                KeyCode::Char('a') => {
                    if let Some(e) = app.selected_entry() {
                        let acts: Vec<Action> = crate::actions::applicable(&app.all_actions, e)
                            .into_iter()
                            .cloned()
                            .collect();
                        if acts.is_empty() {
                            app.status = format!("no actions for category {:?}", e.category);
                        } else {
                            app.mode = Mode::ActionPicker {
                                actions: acts,
                                selected: 0,
                            };
                        }
                    }
                }
                KeyCode::Char('e') => {
                    if let Some(e) = app.selected_entry() {
                        if e.kind != "text" && e.kind != "files" {
                            app.status = format!("cannot edit {} entries", e.kind);
                        } else {
                            let id = e.id;
                            let current = e.content.clone().unwrap_or_default();
                            disable_raw_mode()?;
                            execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
                            let edit_result = editing::edit_in_editor(&current);
                            enable_raw_mode()?;
                            execute!(terminal.backend_mut(), EnterAlternateScreen)?;
                            terminal.clear()?;
                            match edit_result {
                                Ok(new_content) => {
                                    db::edit_content(conn, id, &new_content)?;
                                    app.status = format!("edited #{id}");
                                    app.reload(conn)?;
                                }
                                Err(e) => app.status = format!("edit failed: {e:#}"),
                            }
                        }
                    }
                }
                KeyCode::Char('d') => {
                    if let Some(e) = app.selected_entry() {
                        app.mode = Mode::ConfirmDelete {
                            ids: vec![e.id],
                            label: format!("delete #{}?", e.id),
                        };
                    }
                }
                KeyCode::Char('D') => {
                    let df = DeleteFilter {
                        list: app.filter.clone(),
                        all: true,
                        ..Default::default()
                    };
                    let victims = db::delete_candidates(conn, &df)?;
                    if victims.is_empty() {
                        app.status = "nothing matches current filter".into();
                    } else {
                        let ids: Vec<i64> = victims.iter().map(|e| e.id).collect();
                        app.mode = Mode::ConfirmDelete {
                            ids,
                            label: format!(
                                "delete {} entries matching current filter?",
                                victims.len()
                            ),
                        };
                    }
                }
                KeyCode::Char('/') => {
                    app.mode = Mode::Search(app.filter.query.clone().unwrap_or_default());
                }
                KeyCode::Char('f') => {
                    app.mode = Mode::Filter(String::new());
                }
                KeyCode::Char('r') => {
                    app.reload(conn)?;
                    app.status = "reloaded".into();
                }
                _ => {}
            },
            Mode::Search(buf) => match key.code {
                KeyCode::Enter => {
                    app.filter.query = if buf.trim().is_empty() {
                        None
                    } else {
                        Some(buf.clone())
                    };
                    app.mode = Mode::Normal;
                    app.reload(conn)?;
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            },
            Mode::Filter(buf) => match key.code {
                KeyCode::Enter => {
                    apply_filter_tokens(&mut app.filter, buf);
                    app.mode = Mode::Normal;
                    app.reload(conn)?;
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if c == 'u' {
                        buf.clear();
                    }
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            },
            Mode::ConfirmDelete { ids, .. } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    let victims: Vec<Entry> = ids
                        .iter()
                        .filter_map(|id| db::get(conn, *id).ok())
                        .collect();
                    let n = victims.len();
                    let images = db::delete_ids(conn, &victims)?;
                    for p in images {
                        let _ = std::fs::remove_file(p);
                    }
                    app.status = format!("deleted {n} entries");
                    app.mode = Mode::Normal;
                    app.reload(conn)?;
                }
                _ => app.mode = Mode::Normal,
            },
            Mode::ActionPicker { actions, selected } => match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    *selected = (*selected + 1).min(actions.len().saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                }
                KeyCode::Enter => {
                    let action = actions[*selected].clone();
                    app.mode = Mode::Normal;
                    if let Some(e) = app.selected_entry() {
                        let id = e.id;
                        match crate::actions::run(&action, e) {
                            Ok(()) => {
                                db::touch(conn, id)?;
                                app.status = format!("ran {}", action.label);
                            }
                            Err(err) => app.status = format!("action failed: {err:#}"),
                        }
                    }
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                _ => {}
            },
        }
    }
}

/// Parse space-separated tokens: `app:X`, `cat:X`, `kind:X`, `pinned`.
fn apply_filter_tokens(filter: &mut ListFilter, buf: &str) {
    filter.app = None;
    filter.category = None;
    filter.kind = None;
    filter.pinned_only = false;
    for tok in buf.split_whitespace() {
        if tok == "pinned" {
            filter.pinned_only = true;
        } else if let Some(v) = tok.strip_prefix("app:") {
            filter.app = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("cat:") {
            filter.category = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("kind:") {
            filter.kind = Some(v.to_string());
        }
    }
}

fn draw(f: &mut ratatui::Frame, app: &App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);

    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(chunks[0]);

    draw_list(f, body[0], app);
    draw_detail(f, body[1], app);
    draw_input_or_status(f, chunks[1], app);
    draw_help(f, chunks[2]);

    if let Mode::ActionPicker { actions, selected } = &app.mode {
        draw_action_picker(f, area, actions, *selected);
    }
}

fn draw_action_picker(f: &mut ratatui::Frame, area: Rect, actions: &[Action], selected: usize) {
    let width = 50.min(area.width.saturating_sub(4));
    let height = (actions.len() as u16 + 2).min(area.height.saturating_sub(4));
    let popup = Rect {
        x: (area.width.saturating_sub(width)) / 2,
        y: (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(ratatui::widgets::Clear, popup);
    let items: Vec<ListItem> = actions
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let style = if i == selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(Span::styled(a.label.clone(), style)))
        })
        .collect();
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" actions (j/k, Enter, Esc) "),
    );
    f.render_widget(list, popup);
}

fn draw_list(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let mut items = Vec::with_capacity(app.entries.len());
    let mut prev_app: Option<&str> = None;
    for e in &app.entries {
        if app.filter.group_by.is_some() && prev_app != Some(e.app_class.as_str()) {
            let header = if e.app_class.is_empty() {
                "(unknown app)".to_string()
            } else {
                e.app_class.clone()
            };
            items.push(ListItem::new(Line::from(Span::styled(
                format!("── {header} ──"),
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            ))));
            prev_app = Some(e.app_class.as_str());
        }
        let glyph = category_glyph(&e.category);
        let pin = if e.pinned { "📌" } else { "  " };
        let line = Line::from(vec![
            Span::raw(format!("{pin}{glyph} ")),
            Span::raw(truncate(&e.preview, 60)),
        ]);
        items.push(ListItem::new(line));
    }

    // map selection (data index) to rendered index, accounting for header rows
    let mut render_state = ListState::default();
    if let Some(sel) = app.state.selected() {
        let mut data_idx = 0usize;
        let mut render_idx = 0usize;
        let mut prev: Option<&str> = None;
        for (i, e) in app.entries.iter().enumerate() {
            if app.filter.group_by.is_some() && prev != Some(e.app_class.as_str()) {
                render_idx += 1;
                prev = Some(e.app_class.as_str());
            }
            if i == sel {
                data_idx = render_idx;
                break;
            }
            render_idx += 1;
        }
        render_state.select(Some(data_idx));
    }

    let title = format!(" clipvault — {} entries ", app.entries.len());
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, area, &mut render_state);
}

fn draw_detail(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let block = Block::default().borders(Borders::ALL).title(" detail ");
    let text = if let Some(e) = app.selected_entry() {
        let mut lines = vec![
            Line::from(format!(
                "id: {}  kind: {}  category: {}",
                e.id, e.kind, e.category
            )),
            Line::from(format!("app: {}", e.app_class)),
            Line::from(format!("title: {}", e.window_title)),
            Line::from(format!("source: {}  pinned: {}", e.source, e.pinned)),
            Line::from(format!(
                "created: {}  modified: {}  used: {} (x{})",
                fmt_ts(e.created_at),
                fmt_ts(e.modified_at),
                fmt_ts(e.last_used_at),
                e.use_count
            )),
        ];
        if let Some(ft) = &e.filetype {
            lines.push(Line::from(format!("filetype: {ft}")));
        }
        if let Some(fp) = &e.file_path {
            lines.push(Line::from(format!("file: {fp}")));
        }
        if let Some(lr) = &e.line_range {
            lines.push(Line::from(format!("lines: {lr}")));
        }
        lines.push(Line::from(""));
        match e.kind.as_str() {
            "image" => lines.push(Line::from(format!(
                "[{}]",
                e.image_path.clone().unwrap_or_default()
            ))),
            _ => lines.push(Line::from(e.preview.clone())),
        }
        lines
    } else {
        vec![Line::from("(no entry selected)")]
    };
    let p = Paragraph::new(text).block(block).wrap(Wrap { trim: false });
    f.render_widget(p, area);
}

fn draw_input_or_status(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let line = match &app.mode {
        Mode::Search(buf) => format!("search: {buf}"),
        Mode::Filter(buf) => format!("filter (app:X cat:X kind:X pinned): {buf}"),
        Mode::ConfirmDelete { label, .. } => format!("{label} (y/N)"),
        Mode::ActionPicker { .. } => "select an action".into(),
        Mode::Normal => app.status.clone(),
    };
    f.render_widget(Paragraph::new(line), area);
}

fn draw_help(f: &mut ratatui::Frame, area: Rect) {
    f.render_widget(
        Paragraph::new(
            "j/k move  /search  f filter  Esc clear  Enter copy  p pin  e edit  d/D delete  q quit",
        )
        .style(Style::default().fg(Color::DarkGray)),
        area,
    );
}

fn category_glyph(cat: &str) -> &'static str {
    match cat {
        "url" => "🔗",
        "color" => "🎨",
        "email" => "✉ ",
        "file-path" => "📁",
        "code" => "💻",
        "files" => "🗂 ",
        "image" => "🖼 ",
        _ => "📝",
    }
}

fn truncate(s: &str, max: usize) -> String {
    let s = s.replace('\n', "⏎");
    if s.chars().count() <= max {
        s
    } else {
        format!(
            "{}…",
            s.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}

fn fmt_ts(ts: i64) -> String {
    crate::cli::age(ts) + " ago"
}
