use super::{
    App, EnterAlternateScreen, Hide, LeaveAlternateScreen, Page, Show, execute, io, terminal,
};
use crossterm::{
    cursor::MoveTo,
    event::{DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture},
    queue,
    style::{Color, Print, ResetColor, SetBackgroundColor, SetForegroundColor},
    terminal::{
        BeginSynchronizedUpdate, Clear, ClearType, DisableLineWrap, EnableLineWrap,
        EndSynchronizedUpdate,
    },
};
use std::io::Write;
use unicode_width::UnicodeWidthChar;

mod layout;
mod rain;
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
}

impl Theme {
    fn detect() -> Self {
        let term = std::env::var("TERM").unwrap_or_default();
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()));
        let colorterm = std::env::var("COLORTERM");
        let depth = if std::env::var_os("NO_COLOR").is_some() || term == "dumb" {
            Depth::Mono
        } else if matches!(colorterm.as_deref(), Ok("truecolor" | "24bit"))
            || (term == "xterm-ghostty" && colorterm.is_err())
        {
            Depth::Rgb
        } else if term.contains("256color") {
            Depth::Indexed
        } else {
            Depth::Ansi
        };
        Self {
            depth,
            ascii: term == "dumb" || matches!(locale.as_deref(), Some("C" | "POSIX")),
        }
    }

    fn rain_area(self, frame: &layout::Frame, size: (u16, u16)) -> Option<((u16, u16), usize)> {
        frame
            .rain_height
            .filter(|_| matches!(self.depth, Depth::Rgb | Depth::Indexed))
            .map(|height| (size, height))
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
        let canvas = self.color(0x181c25, 234, Color::Black);
        let sidebar = self.color(0x1d222d, 235, Color::Black);
        let dock = self.color(0x20252f, 236, Color::Black);
        let text = self.color(0xdae2ee, 253, Color::Grey);
        let quiet = self.color(0x9da9ba, 146, Color::Grey);
        let lime = self.color(0xd5f96a, 191, Color::Yellow);
        let mint = self.color(0x57dab1, 79, Color::Green);
        let cyan = self.color(0x81d9f6, 117, Color::Cyan);
        let highlight = self.color(0x30443f, 237, Color::Black);
        let stage = self.color(0x263b35, 22, Color::DarkGreen);
        match tone {
            Tone::Normal => (text, canvas),
            Tone::Title => (self.color(0xf3f6fb, 255, Color::White), canvas),
            Tone::Focus => (lime, canvas),
            Tone::Accent => (mint, canvas),
            Tone::Quiet => (quiet, canvas),
            Tone::Border | Tone::Divider => (self.color(0x394150, 239, Color::DarkGrey), canvas),
            Tone::Warning => (self.color(0xffbf63, 215, Color::Yellow), canvas),
            Tone::Error => (self.color(0xff8f8f, 210, Color::Red), canvas),
            Tone::Selected => (text, highlight),
            Tone::Edge => (lime, highlight),
            Tone::Sidebar => (text, sidebar),
            Tone::SidebarQuiet => (quiet, sidebar),
            Tone::SidebarLogo => (lime, sidebar),
            Tone::SidebarShadow => (mint, sidebar),
            Tone::Stage | Tone::StageNumber if matches!(self.depth, Depth::Ansi) => {
                (Color::White, stage)
            }
            Tone::Stage => (lime, stage),
            Tone::StageNumber => (mint, stage),
            Tone::HomeSelected => (self.color(0x192218, 232, Color::Black), lime),
            Tone::HomeShortcut => (cyan, canvas),
            Tone::Rail => (cyan, dock),
            Tone::Strip => (text, dock),
            Tone::Hint => (quiet, dock),
        }
    }
}

pub(super) struct Terminal {
    active: bool,
    theme: Theme,
    output: io::Stdout,
    tick: u64,
    rain_area: Option<((u16, u16), usize)>,
    rows: Vec<Row>,
}

impl Terminal {
    pub(super) fn new() -> Self {
        Self {
            active: false,
            theme: Theme::detect(),
            output: io::stdout(),
            tick: 0,
            rain_area: None,
            rows: Vec::new(),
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
            EnableMouseCapture,
            Hide
        )
    }

    fn leave(&mut self) -> io::Result<()> {
        self.rain_area = None;
        if !self.active {
            return Ok(());
        }
        let result = if matches!(self.theme.depth, Depth::Mono) {
            Ok(())
        } else {
            queue!(self.output, ResetColor)
        };
        let restore = execute!(
            self.output,
            Show,
            DisableFocusChange,
            DisableMouseCapture,
            EnableLineWrap,
            LeaveAlternateScreen
        );
        let raw = terminal::disable_raw_mode();
        self.active = result.is_err() || restore.is_err() || raw.is_err();
        result.and(restore).and(raw)
    }

    pub(super) fn suspend<T>(&mut self, action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        self.leave()?;
        let result = action();
        self.enter()?;
        result
    }

    pub(super) fn draw(&mut self, app: &App, overlay: Option<&str>) -> io::Result<()> {
        let frame = frame(app, overlay, self.theme.ascii);
        self.rain_area = self.theme.rain_area(&frame, app.size);
        self.rows = frame.rows;
        self.paint(app.size, None)
    }

    pub(super) fn hit(&self, column: u16, row: u16) -> Option<usize> {
        let mut x = 0;
        for span in self.rows.get(usize::from(row))? {
            if let Some((index, cells)) = span.action
                && (x..x + cells).contains(&usize::from(column))
            {
                return Some(index);
            }
            x += display_width(&span.text);
        }
        None
    }

    fn paint(&self, size: (u16, u16), previous: Option<u64>) -> io::Result<()> {
        let rain = self
            .rain_area
            .map(|(_, height)| rain::Rain::new(self.theme, size, height, previous, self.tick));
        let mut out = self.output.lock();
        queue!(out, BeginSynchronizedUpdate)?;
        let result = paint_frame(&mut out, &self.rows, size, self.theme, rain.as_ref());
        result.and(execute!(out, EndSynchronizedUpdate))
    }

    pub(super) fn tick(&mut self) -> io::Result<()> {
        let Some((size, _)) = self.rain_area else {
            return Ok(());
        };
        if !self.active {
            return Ok(());
        }
        let previous = self.tick;
        self.tick = previous.wrapping_add(1);
        self.paint(size, Some(previous))
    }
}

fn set_colors(
    out: &mut impl Write,
    current: &mut (Color, Color),
    next: (Color, Color),
) -> io::Result<()> {
    if next.0 != current.0 {
        queue!(out, SetForegroundColor(next.0))?;
    }
    if next.1 != current.1 {
        queue!(out, SetBackgroundColor(next.1))?;
    }
    *current = next;
    Ok(())
}

fn paint_frame(
    out: &mut impl Write,
    rows: &[Row],
    (w, h): (u16, u16),
    theme: Theme,
    rain: Option<&rain::Rain>,
) -> io::Result<()> {
    if w == 0 || h == 0 {
        return Ok(());
    }
    if matches!(theme.depth, Depth::Mono) {
        queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
        for (y, row) in rows.iter().take(h.into()).enumerate() {
            if !row.is_empty() {
                queue!(out, MoveTo(0, y as u16))?;
                for span in row {
                    queue!(out, Print(&span.text))?;
                }
            }
        }
        return Ok(());
    }

    const SPACES: &[u8] = &[b' '; 128];
    let canvas = theme.colors(Tone::Normal).1;
    let mut current = (Color::Reset, Color::Reset);
    for y in 0..h {
        if rain.is_some_and(|r| !r.changed(usize::from(y))) {
            continue;
        }
        // Paint each dirty line in one pass, including the spaces behind expired trails.
        // Never jump into an otherwise blank run to patch an isolated digit.
        queue!(out, MoveTo(0, y))?;
        let mut digits = rain
            .iter()
            .flat_map(|r| r.digits(usize::from(y)))
            .peekable();
        let mut x = 0;
        if let Some(row) = rows.get(usize::from(y)) {
            for span in row {
                let colors = theme.colors(span.tone);
                set_colors(out, &mut current, colors)?;
                let end = x + display_width(&span.text);
                let mut text = span.text.as_str();
                while let Some(&(column, digit, fg)) = digits.peek()
                    && column < end
                {
                    // Lanes are confined to ASCII padding, before any label in this span.
                    let offset = column - x;
                    debug_assert!(text.as_bytes()[..=offset].iter().all(|&b| b == b' '));
                    out.write_all(&text.as_bytes()[..offset])?;
                    set_colors(out, &mut current, (fg, colors.1))?;
                    queue!(out, Print(digit))?;
                    set_colors(out, &mut current, colors)?;
                    text = &text[offset + 1..];
                    x = column + 1;
                    digits.next();
                }
                out.write_all(text.as_bytes())?;
                x = end;
            }
        }
        debug_assert!(digits.next().is_none());
        let mut remaining = usize::from(w).saturating_sub(x);
        if remaining > 0 && current.1 != canvas {
            queue!(out, SetBackgroundColor(canvas))?;
            current.1 = canvas;
        }
        while remaining > 0 {
            let n = remaining.min(SPACES.len());
            out.write_all(&SPACES[..n])?;
            remaining -= n;
        }
    }
    queue!(out, ResetColor)
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.leave();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Normal,
    Title,
    Divider,
    Sidebar,
    SidebarQuiet,
    SidebarLogo,
    SidebarShadow,
    Stage,
    StageNumber,
    HomeSelected,
    HomeShortcut,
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
    action: Option<(usize, usize)>,
}

type Row = Vec<Span>;

fn span(text: String, tone: Tone) -> Span {
    Span {
        text,
        tone,
        action: None,
    }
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
