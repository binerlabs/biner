use super::{
    App, EnterAlternateScreen, Hide, LeaveAlternateScreen, Page, Show, execute, io, terminal,
};
use crossterm::{
    cursor::MoveTo,
    event::{DisableFocusChange, EnableFocusChange},
    queue,
    style::{Color, Print, ResetColor, SetBackgroundColor, SetForegroundColor},
    terminal::{Clear, ClearType, DisableLineWrap, EnableLineWrap},
};
use std::io::Write;
use unicode_width::UnicodeWidthChar;

mod layout;
use layout::frame;
pub(super) use layout::{detail_limit, dialog_limit, split};

#[derive(Clone, Copy)]
enum Depth {
    Mono,
    Ansi,
    Indexed,
    Rgb,
}

#[derive(Clone, Copy)]
struct Theme {
    depth: Depth,
    ascii: bool,
    light: bool,
}

impl Theme {
    fn detect() -> Self {
        let term = std::env::var("TERM").unwrap_or_default();
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()));
        let depth = if std::env::var_os("NO_COLOR").is_some() || term == "dumb" {
            Depth::Mono
        } else if matches!(
            std::env::var("COLORTERM").as_deref(),
            Ok("truecolor" | "24bit")
        ) {
            Depth::Rgb
        } else if term.contains("256color") {
            Depth::Indexed
        } else {
            Depth::Ansi
        };
        let light = std::env::var("COLORFGBG")
            .ok()
            .and_then(|v| v.rsplit(';').next()?.parse::<u8>().ok())
            .is_some_and(|n| matches!(n, 7 | 9..=15 | 231 | 250..=255));
        Self {
            depth,
            ascii: term == "dumb" || matches!(locale.as_deref(), Some("C" | "POSIX")),
            light,
        }
    }

    fn color(self, rgb: u32, indexed: u8, basic: Color) -> Color {
        match self.depth {
            Depth::Mono => Color::Reset,
            Depth::Ansi => basic,
            Depth::Indexed => Color::AnsiValue(indexed),
            Depth::Rgb => Color::Rgb {
                r: (rgb >> 16) as u8,
                g: (rgb >> 8) as u8,
                b: rgb as u8,
            },
        }
    }

    fn colors(self, tone: Tone) -> (Color, Color) {
        let tint = |dark, light, dark_index, light_index, basic, light_basic| {
            if self.light {
                self.color(light, light_index, light_basic)
            } else {
                self.color(dark, dark_index, basic)
            }
        };
        let canvas = match self.depth {
            Depth::Rgb | Depth::Indexed => {
                tint(0x272a33, 0xf7f9fa, 235, 255, Color::Black, Color::White)
            }
            _ => Color::Reset,
        };
        let panel = tint(0x1e2028, 0xe6edf1, 234, 254, Color::Black, Color::Grey);
        let highlight = tint(0x30443f, 0xd6efe4, 237, 194, Color::Black, Color::Grey);
        let lime = tint(0xd3fb52, 0x406100, 191, 58, Color::Yellow, Color::DarkGreen);
        let mint = tint(0x3bd49c, 0x007453, 78, 29, Color::Green, Color::DarkGreen);
        let cyan = tint(0x64d8ff, 0x00638a, 81, 24, Color::Cyan, Color::DarkCyan);
        let text = tint(0xf3f5fa, 0x192431, 255, 234, Color::White, Color::Black);
        let quiet = tint(0xaeb7c9, 0x485567, 146, 239, Color::Grey, Color::DarkGrey);
        match tone {
            Tone::Normal if matches!(self.depth, Depth::Ansi) => (Color::Reset, canvas),
            Tone::Normal => (text, canvas),
            Tone::Focus => (lime, canvas),
            Tone::Accent => (mint, canvas),
            Tone::Quiet => (quiet, canvas),
            Tone::Border => (
                tint(
                    0x687487,
                    0x81909e,
                    242,
                    245,
                    Color::DarkGrey,
                    Color::DarkGrey,
                ),
                canvas,
            ),
            Tone::Warning => (
                tint(0xffbf63, 0x884000, 215, 94, Color::Yellow, Color::DarkRed),
                canvas,
            ),
            Tone::Error => (
                tint(0xff8f8f, 0x9a2424, 210, 124, Color::Red, Color::DarkRed),
                canvas,
            ),
            Tone::Selected => (text, highlight),
            Tone::Edge => (lime, highlight),
            Tone::Rail => (cyan, panel),
            Tone::Strip => (text, panel),
            Tone::Hint => (quiet, panel),
        }
    }
}

pub(super) struct Terminal {
    active: bool,
    theme: Theme,
    output: io::Stdout,
}

impl Terminal {
    pub(super) fn new() -> Self {
        Self {
            active: false,
            theme: Theme::detect(),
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
        let result = execute!(
            self.output,
            Show,
            DisableFocusChange,
            EnableLineWrap,
            LeaveAlternateScreen
        );
        let raw = terminal::disable_raw_mode();
        self.active = result.is_err() || raw.is_err();
        result.and(raw)
    }

    pub(super) fn suspend<T>(&mut self, action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        self.leave()?;
        let result = action();
        self.enter()?;
        result
    }

    pub(super) fn draw(&mut self, app: &App, overlay: Option<&str>) -> io::Result<()> {
        let rows = frame(app, overlay, self.theme.ascii);
        let mut out = self.output.lock();
        let mut current = (Color::Reset, self.theme.colors(Tone::Normal).1);
        if current.1 != Color::Reset {
            queue!(out, SetBackgroundColor(current.1))?;
        }
        queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
        for (line, row) in rows.iter().enumerate().filter(|(_, row)| !row.is_empty()) {
            queue!(out, MoveTo(0, line as u16))?;
            for span in row {
                if !matches!(self.theme.depth, Depth::Mono) {
                    let colors = self.theme.colors(span.tone);
                    if colors.0 != current.0 {
                        queue!(out, SetForegroundColor(colors.0))?;
                    }
                    if colors.1 != current.1 {
                        queue!(out, SetBackgroundColor(colors.1))?;
                    }
                    current = colors;
                }
                queue!(out, Print(&span.text))?;
            }
        }
        if current != (Color::Reset, Color::Reset) {
            queue!(out, ResetColor)?;
        }
        out.flush()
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
    Accent,
    Quiet,
    Border,
    Selected,
    Edge,
    Rail,
    Strip,
    Hint,
    Warning,
    Error,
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
                if ch != ' '
                    && let Some(i) = row.rfind(' ')
                    && i > 0
                    && display_width(&row[..i]) >= width / 3
                {
                    let rest = row.split_off(i + 1);
                    row.pop();
                    rows.push(std::mem::replace(&mut row, rest));
                    used = display_width(&row);
                } else {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                }
                if ch == ' ' {
                    continue;
                }
            }
            row.push(ch);
            used += cells;
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests;
