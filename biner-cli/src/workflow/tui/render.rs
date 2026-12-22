use super::{
    App, EnterAlternateScreen, Hide, LeaveAlternateScreen, Page, Show, execute, io, terminal,
};
use crossterm::{
    cursor::MoveTo,
    event::{DisableFocusChange, EnableFocusChange},
    queue,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{Clear, ClearType, DisableLineWrap, EnableLineWrap},
};
use std::io::Write;
use unicode_width::UnicodeWidthChar;

pub(super) const SPLIT_WIDTH: u16 = 96;
const CONTEXT_ROWS: usize = 4;
const FOOTER_ROWS: usize = 3;

pub(super) struct Terminal {
    active: bool,
    color: bool,
    output: io::Stdout,
}

impl Terminal {
    pub(super) fn new() -> Self {
        Self {
            active: false,
            color: std::env::var_os("NO_COLOR").is_none()
                && std::env::var_os("TERM").is_none_or(|term| term != "dumb"),
            output: io::stdout(),
        }
    }

    pub(super) fn enter(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        self.active = true;
        execute!(
            self.output,
            EnterAlternateScreen,
            DisableLineWrap,
            EnableFocusChange,
            Hide
        )
    }

    fn leave(&mut self) -> io::Result<()> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        let result = execute!(
            self.output,
            Show,
            DisableFocusChange,
            EnableLineWrap,
            LeaveAlternateScreen
        );
        let raw = terminal::disable_raw_mode();
        result.and(raw)
    }

    pub(super) fn suspend<T>(&mut self, action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        self.leave()?;
        let result = action();
        self.enter()?;
        result
    }

    pub(super) fn draw(&mut self, app: &App, overlay: Option<&str>) -> io::Result<()> {
        let frame = frame(app, overlay);
        queue!(self.output, MoveTo(0, 0), Clear(ClearType::All))?;
        let mut current = Tone::Normal;
        for (line, row) in frame.iter().enumerate() {
            queue!(self.output, MoveTo(0, line as u16))?;
            for span in row {
                if self.color && span.tone != current {
                    let color = match span.tone {
                        Tone::Normal => Color::Reset,
                        Tone::Focus => Color::Rgb {
                            r: 158,
                            g: 240,
                            b: 196,
                        },
                        Tone::Quiet => Color::DarkGrey,
                    };
                    queue!(self.output, SetForegroundColor(color))?;
                    current = span.tone;
                }
                queue!(self.output, Print(&span.text))?;
            }
        }
        if self.color && current != Tone::Normal {
            queue!(self.output, ResetColor)?;
        }
        self.output.flush()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.leave();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Normal,
    Focus,
    Quiet,
}

struct Span {
    text: String,
    tone: Tone,
}

type Row = Vec<Span>;

fn span(text: String, tone: Tone) -> Span {
    Span { text, tone }
}

fn row(text: &str, width: usize, tone: Tone) -> Row {
    vec![span(clip(text, width), tone)]
}

fn layout((width, height): (u16, u16)) -> (usize, usize, usize) {
    let width = usize::from(width);
    let height = usize::from(height);
    let head = CONTEXT_ROWS.min(height.saturating_sub(FOOTER_ROWS + 2));
    let footer = FOOTER_ROWS.min(height.saturating_sub(1));
    (width, head, height.saturating_sub(head + footer))
}

fn pane_width(width: usize) -> usize {
    (width * 2 / 5).clamp(32, 55)
}

pub(super) fn detail_limit(page: &Page, size: (u16, u16)) -> usize {
    let (width, _, height) = layout(size);
    let wide = size.0 >= SPLIT_WIDTH && !page.items.is_empty();
    let width = if wide {
        width - pane_width(width) - 3
    } else {
        width
    };
    wrap(&page.details(), width)
        .len()
        .saturating_sub(height.saturating_sub(usize::from(wide || !page.items.is_empty())))
}

fn frame(app: &App, overlay: Option<&str>) -> Vec<Row> {
    let page = app.current();
    let (width, head, body_rows) = layout(app.size);
    let height = usize::from(app.size.1);
    let mut rows = Vec::with_capacity(height);
    if height == 0 || width == 0 {
        return rows;
    }
    let heading = format!("BINER  /  {}", page.title);
    let context = if app.cwd != app.root {
        format!(
            "Dir: {}  ·  Root: {}",
            app.cwd.display(),
            app.root.display()
        )
    } else {
        format!("Dir: {}", app.cwd.display())
    };
    let state = format!(
        "{}  ·  {}  ·  Sprint: {}  ·  Phase: {}",
        app.state["project_name"].as_str().unwrap_or("No project"),
        app.state["platform"].as_str().unwrap_or("No platform"),
        app.state["sprint_id"].as_str().unwrap_or("—"),
        app.state["phase"].as_str().unwrap_or("—")
    );
    let action = format!(
        "Next: {}",
        app.state["action"]
            .as_str()
            .unwrap_or("Inspect the workspace")
    );
    for (index, text) in [&heading, &context, &state, &action]
        .into_iter()
        .take(head)
        .enumerate()
    {
        rows.push(row(
            text,
            width,
            if index == 0 {
                Tone::Focus
            } else {
                Tone::Normal
            },
        ));
    }
    if let Some(form) = &page.form {
        form_rows(form, width, body_rows, &mut rows);
    } else if app.size.0 >= SPLIT_WIDTH && !page.items.is_empty() {
        let left = pane_width(width);
        let right = width - left - 3;
        let details = wrap(&page.details(), right);
        let available = body_rows.saturating_sub(1);
        let offset = page.scroll.min(details.len().saturating_sub(available));
        let item_offset = viewport(page.selected, page.items.len(), available);
        for index in 0..body_rows {
            let (label, value, tone) = if index == 0 {
                ("Actions".into(), "Details", Tone::Focus)
            } else {
                let item_index = item_offset + index - 1;
                let tone = if page.selected == item_index {
                    Tone::Focus
                } else {
                    Tone::Normal
                };
                (
                    item_line(page, item_index),
                    details.get(offset + index - 1).map_or("", String::as_str),
                    tone,
                )
            };
            let label = clip(&label, left);
            let padding = left - display_width(&label);
            rows.push(vec![
                span(label, tone),
                span(format!("{} │ ", " ".repeat(padding)), Tone::Quiet),
                span(value.into(), Tone::Normal),
            ]);
        }
    } else if page.items.is_empty() || page.compact_details {
        let has_menu = !page.items.is_empty();
        if has_menu && body_rows > 0 {
            rows.push(row(
                "Details  ·  Tab to return to actions",
                width,
                Tone::Focus,
            ));
        }
        let details = wrap(&page.details(), width);
        let available = body_rows.saturating_sub(usize::from(has_menu));
        let offset = page.scroll.min(details.len().saturating_sub(available));
        for text in details.iter().skip(offset).take(available) {
            rows.push(vec![span(text.clone(), Tone::Normal)]);
        }
    } else {
        if body_rows > 0 {
            rows.push(row("Actions  ·  Tab for details", width, Tone::Focus));
        }
        let available = body_rows.saturating_sub(1);
        let offset = viewport(page.selected, page.items.len(), available);
        for index in offset..(offset + available).min(page.items.len()) {
            rows.push(row(
                &item_line(page, index),
                width,
                if index == page.selected {
                    Tone::Focus
                } else {
                    Tone::Normal
                },
            ));
        }
    }
    rows.resize_with((head + body_rows).min(height), Vec::new);
    let status = overlay.unwrap_or(&app.message);
    let shortcuts = if page.form.is_some() {
        "Tab / ↑↓ Change field   Space / ←→ Choose option"
    } else if page.copy.is_some() || page.json.is_some() {
        match (page.copy.is_some(), page.json.is_some()) {
            (true, true) => "C Copy   J JSON   Tab Details   PgUp/PgDn Scroll",
            (true, false) => "C Copy   Tab Details   PgUp/PgDn Scroll",
            _ => "J JSON   Tab Details   PgUp/PgDn Scroll",
        }
    } else {
        "W Directory   M Map   R Rules   O OMP   Q Standards"
    };
    let commands = if width < 43 {
        "↑↓  ↵  Tab  Esc  ^C"
    } else if page.form.is_some() {
        "Enter Submit   Esc Cancel   Ctrl+C Exit"
    } else {
        "↑↓ Move   Enter Select   Esc Back   H Home   Ctrl+C Exit"
    };
    for (text, tone) in [
        (status, Tone::Focus),
        (shortcuts, Tone::Normal),
        (commands, Tone::Normal),
    ]
    .into_iter()
    .skip(FOOTER_ROWS.saturating_sub(height.saturating_sub(1)))
    {
        rows.push(row(text, width, tone));
    }
    rows
}

fn item_line(page: &Page, index: usize) -> String {
    let Some(item) = page.items.get(index) else {
        return String::new();
    };
    let cursor = if index == page.selected { '›' } else { ' ' };
    let key = match item.key {
        Some(' ') => "[Space] ".into(),
        Some(key) => format!("[{}] ", key.to_ascii_uppercase()),
        None => String::new(),
    };
    let status = if item.action.is_none() {
        " (unavailable)"
    } else {
        ""
    };
    format!("{cursor} {key}{}{status}", item.label)
}

fn form_rows(form: &super::Form, width: usize, height: usize, rows: &mut Vec<Row>) {
    let help = wrap(&form.help, width);
    let help_len = help.len().min(2).min(height.saturating_sub(1));
    for line in help.into_iter().take(help_len) {
        rows.push(vec![span(line, Tone::Normal)]);
    }
    let available = height.saturating_sub(help_len);
    let offset = viewport(form.selected, form.fields.len(), available);
    for (index, field) in form.fields.iter().enumerate().skip(offset).take(available) {
        let active = index == form.selected;
        let cursor = if active { '›' } else { ' ' };
        let label = format!(
            "{cursor} {}{}: ",
            field.label,
            if field.required { "" } else { " (optional)" }
        );
        let label = clip(&label, width.saturating_sub(8).max(width / 2));
        let value_width = width.saturating_sub(display_width(&label));
        let value = if active && field.choices.is_empty() {
            let before = tail(&field.value[..form.cursor], value_width.saturating_sub(2));
            let after = &field.value[form.cursor..];
            format!("{before}▏{after}")
        } else if active {
            format!("‹ {} ›", field.value)
        } else {
            field.value.clone()
        };
        let tone = if active { Tone::Focus } else { Tone::Normal };
        rows.push(vec![
            span(label, tone),
            span(clip(&value, value_width), tone),
        ]);
    }
}

fn viewport(selected: usize, len: usize, available: usize) -> usize {
    selected
        .saturating_sub(available / 2)
        .min(len.saturating_sub(available))
}

fn safe_char(ch: char) -> char {
    if ch == '\t' {
        ' '
    } else if ch.is_control() {
        '�'
    } else {
        ch
    }
}

fn display_width(text: &str) -> usize {
    text.chars()
        .map(|ch| safe_char(ch).width().unwrap_or(0))
        .sum()
}

fn clip(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let truncated = display_width(text) > width;
    let budget = width - usize::from(truncated);
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars().map(safe_char) {
        let cells = ch.width().unwrap_or(0);
        if used + cells > budget {
            break;
        }
        out.push(ch);
        used += cells;
    }
    if truncated {
        out.push('…');
    }
    out
}

fn tail(text: &str, width: usize) -> String {
    let mut used = 0;
    let mut start = text.len();
    for (index, ch) in text.char_indices().rev() {
        let cells = safe_char(ch).width().unwrap_or(0);
        if used + cells > width {
            break;
        }
        start = index;
        used += cells;
    }
    text[start..].into()
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for ch in line.chars().map(safe_char) {
            let cells = ch.width().unwrap_or(0);
            if cells > width {
                continue;
            }
            if used + cells > width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(ch);
            used += cells;
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::tui::{Action, Field, Form, FormTarget, Input, Item, Route};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use serde_json::json;
    use std::path::PathBuf;

    fn app() -> App {
        App {
            cwd: PathBuf::from("/workspace/東京/feature"),
            root: PathBuf::from("/workspace/東京"),
            explicit: false,
            binary: PathBuf::new(),
            state: json!({"project_name":"Fixture","phase":"design","sprint_id":"abc","action":"Review the design"}),
            cancelled: false,
            branch: None,
            pages: vec![Page::new(
                "Home",
                "Workspace details",
                vec![
                    Item::new(
                        "Discovery",
                        "Explore the opportunity",
                        Action::Open(Route::Discovery),
                    ),
                    Item::disabled("Resume sprint", "Evidence is incomplete"),
                ],
            )],
            message: String::new(),
            size: (112, 27),
        }
    }

    fn screen(app: &App) -> Vec<String> {
        frame(app, None)
            .into_iter()
            .map(|row| row.into_iter().map(|span| span.text).collect())
            .collect()
    }

    #[test]
    fn selected_details_and_disabled_state_remain_readable_after_resize() {
        let mut app = app();
        let wide = screen(&app).join("\n");
        assert!(wide.contains("Root: /workspace/東京"));
        assert!(wide.contains("Explore the opportunity"));
        assert!(wide.contains("Resume sprint (unavailable)"));
        app.current_mut().selected = 1;
        assert!(screen(&app).join("\n").contains("Evidence is incomplete"));
        app.size = (80, 24);
        assert!(!screen(&app).join("\n").contains("Evidence is incomplete"));
        app.current_mut().compact_details = true;
        assert!(screen(&app).join("\n").contains("Evidence is incomplete"));
        app.size = (23, 10);
        let narrow = screen(&app);
        assert_eq!(narrow.len(), 10);
        assert!(narrow.iter().all(|line| display_width(line) <= 23));
        assert!(narrow.last().unwrap().contains("Esc"));
    }

    #[test]
    fn keyboard_requires_a_visible_confirmation_and_keeps_shortcut_letters_in_forms() {
        let mut app = app();
        app.size = (80, 24);
        let press =
            |app: &mut App, key| app.input(Event::Key(KeyEvent::new(key, KeyModifiers::NONE)));
        app.current_mut().compact_details = true;
        assert!(matches!(press(&mut app, KeyCode::Enter), Input::Redraw));
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Input::Act(Action::Open(Route::Discovery))
        ));
        assert!(matches!(press(&mut app, KeyCode::Down), Input::Redraw));
        assert!(matches!(press(&mut app, KeyCode::Enter), Input::Redraw));
        assert_eq!(app.message, "Evidence is incomplete");

        app.current_mut().form = Some(Form::new(
            "Directory",
            "",
            vec![Field::text("Directory", "", "/東京/")],
            FormTarget::Directory,
        ));
        for ch in ['h', 'q', 'w', 'é'] {
            assert!(matches!(press(&mut app, KeyCode::Char(ch)), Input::Redraw));
        }
        assert!(
            matches!(press(&mut app, KeyCode::Enter), Input::Act(Action::ChangeDirectory(path)) if path == "/東京/hqwé")
        );
        assert!(matches!(app.input(Event::Resize(34, 11)), Input::Redraw));
        assert_eq!(app.size, (34, 11));
    }

    #[test]
    fn screen_never_emits_untrusted_terminal_controls_and_keeps_edit_cursor_visible() {
        let mut app = app();
        app.size = (31, 13);
        app.current_mut().form = Some(Form::new(
            "Directory",
            "Switch folder",
            vec![Field::text(
                "Directory",
                "",
                "/東京/\x1b]52;escaped/very-long-folder/終",
            )],
            FormTarget::Directory,
        ));
        let lines = screen(&app);
        assert!(
            lines
                .iter()
                .all(|line| display_width(line) <= 31 && !line.contains('\x1b'))
        );
        assert!(lines.iter().any(|line| line.contains("終▏")));
    }
}
