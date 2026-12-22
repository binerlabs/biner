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

mod graphics;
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
        let dock = self.color(0x20252f, 236, Color::Black);
        let text = self.color(0xdae2ee, 253, Color::Grey);
        let quiet = self.color(0x9da9ba, 146, Color::Grey);
        let lime = self.color(0xd5f96a, 191, Color::Yellow);
        let mint = self.color(0x57dab1, 79, Color::Green);
        let cyan = self.color(0x81d9f6, 117, Color::Cyan);
        let highlight = self.color(0x30443f, 237, Color::Black);
        match tone {
            Tone::Normal | Tone::Image(..) => (text, canvas),
            Tone::Title => (self.color(0xf3f6fb, 255, Color::White), canvas),
            Tone::Focus => (lime, canvas),
            Tone::Accent => (mint, canvas),
            Tone::Quiet => (quiet, canvas),
            Tone::Border | Tone::Divider => (self.color(0x394150, 239, Color::DarkGrey), canvas),
            Tone::Warning => (self.color(0xffbf63, 215, Color::Yellow), canvas),
            Tone::Error => (self.color(0xff8f8f, 210, Color::Red), canvas),
            Tone::Pixel(top, bottom) => {
                let color = |[r, g, b]: [u8; 3]| match self.depth {
                    Depth::Rgb => Color::Rgb { r, g, b },
                    Depth::Indexed => Color::AnsiValue(16 + (r / 43) * 36 + (g / 43) * 6 + b / 43),
                    _ => Color::AnsiValue((r >> 7) | ((g >> 7) << 1) | ((b >> 7) << 2)),
                };
                (color(top), color(bottom))
            }
            Tone::Selected => (text, highlight),
            Tone::Edge => (lime, highlight),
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
    rows: Vec<Row>,
    graphics: graphics::Graphics,
}

impl Terminal {
    pub(super) fn new() -> Self {
        Self {
            active: false,
            theme: Theme::detect(),
            output: io::stdout(),
            rows: Vec::new(),
            graphics: graphics::Graphics::default(),
        }
    }

    pub(super) fn supports_graphics(&self) -> bool {
        !self.theme.ascii && !matches!(self.theme.depth, Depth::Mono) && graphics::supported()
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
        if !self.active {
            return Ok(());
        }
        let clear = self.graphics.clear(&mut self.output);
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
        clear.and(result).and(restore).and(raw)
    }

    pub(super) fn suspend<T>(&mut self, action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        self.leave()?;
        let result = action();
        self.enter()?;
        result
    }

    pub(super) fn draw(&mut self, app: &App, overlay: Option<&str>) -> io::Result<()> {
        self.rows = frame(app, overlay, self.theme.ascii);
        if self.theme.ascii || matches!(self.theme.depth, Depth::Mono) {
            for pixel in self.rows.iter_mut().flatten() {
                if let Tone::Pixel(a, b) = pixel.tone {
                    let luminance =
                        |[r, g, b]: [u8; 3]| u16::from(r) * 3 + u16::from(g) * 6 + u16::from(b);
                    let level = (luminance(a) + luminance(b)) / 512;
                    pixel.text = char::from(b" .:-=+*#%@"[usize::from(level)]).to_string();
                    pixel.tone = Tone::Normal;
                }
            }
        }
        self.paint(app)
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

    fn paint(&mut self, app: &App) -> io::Result<()> {
        let mut out = self.output.lock();
        queue!(out, BeginSynchronizedUpdate)?;
        let result = paint_frame(&mut out, &self.rows, app.size, self.theme)
            .and_then(|()| self.graphics.paint(&mut out, app, &self.rows));
        result.and(execute!(out, EndSynchronizedUpdate))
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
        queue!(out, MoveTo(0, y))?;
        let mut x = 0;
        if let Some(row) = rows.get(usize::from(y)) {
            for span in row {
                set_colors(out, &mut current, theme.colors(span.tone))?;
                out.write_all(span.text.as_bytes())?;
                x += display_width(&span.text);
            }
        }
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
    Image(u16, u16),
    Pixel([u8; 3], [u8; 3]),
    Normal,
    Title,
    Divider,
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
