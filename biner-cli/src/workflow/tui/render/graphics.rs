//! One Kitty graphics placement owned by the gallery, never the whole terminal.
use super::{App, MoveTo, Row, Tone, display_width, queue, terminal};
use crate::workflow::refs::GalleryPreview;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    env,
    io::{self, Write},
};

pub(super) fn supported() -> bool {
    if ["TMUX", "STY", "ZELLIJ"]
        .iter()
        .any(|key| env::var_os(key).is_some())
    {
        return false;
    }
    let term = env::var("TERM").unwrap_or_default();
    match term.as_str() {
        "xterm-ghostty" | "xterm-kitty" => true,
        "xterm-256color" | "xterm" => {
            matches!(env::var("TERM_PROGRAM").as_deref(), Ok("ghostty" | "kitty"))
        }
        _ => false,
    }
}

pub(super) fn fit(width: u32, height: u32, columns: usize, rows: usize) -> (u16, u16) {
    // Some PTYs expose only text dimensions. Typical cells are twice as tall as wide.
    let aspect = terminal::window_size()
        .ok()
        .filter(|s| s.width > 0 && s.height > 0 && s.columns > 0 && s.rows > 0)
        .map_or(2., |s| {
            f64::from(s.height) * f64::from(s.columns) / (f64::from(s.width) * f64::from(s.rows))
        });
    let ratio = f64::from(width) / f64::from(height) * aspect;
    let cols = (rows as f64 * ratio).round().clamp(1., columns as f64);
    let lines = (columns as f64 / ratio).round().clamp(1., rows as f64);
    (cols as u16, lines as u16)
}

#[derive(Default)]
pub(super) struct Graphics {
    loaded: Option<String>,
}

impl Graphics {
    pub(super) fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.loaded.take().is_some() {
            write!(out, "\x1b_Ga=d,d=I,i={},q=2\x1b\\", std::process::id())?;
        }
        Ok(())
    }

    pub(super) fn paint(
        &mut self,
        out: &mut impl Write,
        app: &App,
        rows: &[Row],
    ) -> io::Result<()> {
        if app.gallery.native
            && let Some(id) = app.current().preview_id()
            && let Some(Ok(GalleryPreview::Native { png, .. })) = app.gallery.preview(id)
        {
            // Locate the anchor after the layout has centered and clipped its rows.
            for (y, row) in rows.iter().enumerate() {
                let mut x = 0;
                for span in row {
                    if let Tone::Image(cols, lines) = span.tone {
                        let image = std::process::id();
                        queue!(out, MoveTo(x as u16, y as u16))?;
                        if self.loaded.as_deref() == Some(id) {
                            // Replace this placement without retransmitting pixels on resize or zoom.
                            return write!(
                                out,
                                "\x1b_Ga=p,i={image},p=1,q=2,C=1,z=1,c={cols},r={lines}\x1b\\"
                            );
                        }
                        self.clear(out)?;
                        write!(
                            out,
                            "\x1b_Ga=T,f=100,i={image},p=1,q=2,C=1,z=1,c={cols},r={lines},"
                        )?;
                        transmit(out, png)?;
                        self.loaded = Some(id.to_owned());
                        return Ok(());
                    }
                    x += display_width(&span.text);
                }
            }
        }
        self.clear(out)
    }
}

fn transmit(out: &mut impl Write, png: &[u8]) -> io::Result<()> {
    // Each APC carries at most 4096 base64 bytes. Only the final chunk may be padded.
    let mut buf = [0; 4096];
    let mut parts = png.chunks(3072);
    while let Some(part) = parts.next() {
        let n = STANDARD
            .encode_slice(part, &mut buf)
            .expect("one base64 chunk");
        let more = parts.len() > 0;
        out.write_all(if more { b"m=1;" } else { b"m=0;" })?;
        out.write_all(&buf[..n])?;
        out.write_all(b"\x1b\\")?;
        if more {
            out.write_all(b"\x1b_Gq=2,")?;
        }
    }
    Ok(())
}
