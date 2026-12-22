use super::*;
use crate::workflow::tui::journey::group;
use crate::workflow::tui::{
    Action, Form, FormTarget, Item, Overlay, Route, choice_label, display_label,
};
use std::path::Path;

fn width(row: &Row) -> usize {
    row.iter().map(|s| display_width(&s.text)).sum()
}

fn pad(row: &mut Row, cells: usize, tone: Tone) {
    let n = cells.saturating_sub(width(row));
    if n > 0 {
        row.push(span(" ".repeat(n), tone));
    }
}

fn indent(row: &mut Row, cells: usize) {
    if cells > 0 {
        row.insert(0, span(" ".repeat(cells), Tone::Normal));
    }
}

fn middle(text: &str, cells: usize) -> String {
    if display_width(text) <= cells || cells < 4 {
        return clip(text, cells);
    }
    let left = cells / 3;
    let mut prefix = clip(text, left + 1);
    prefix.push_str(&tail(text, cells - left - 1));
    prefix
}

fn path_label(path: &Path, cells: usize) -> String {
    let value = if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty())
        && let Ok(relative) = path.strip_prefix(home)
    {
        Path::new("~").join(relative).display().to_string()
    } else {
        path.display().to_string()
    };
    middle(&value, cells)
}

fn project(app: &App, cells: usize) -> String {
    let state = &app.state;
    let Some(name) = state["project_name"].as_str() else {
        return display_label(state["project_state"].as_str().unwrap_or("empty")).into();
    };
    if let Some(platform) = state["platform"].as_str() {
        let platform = clip(display_label(platform), cells / 2);
        let name = middle(name, cells.saturating_sub(display_width(&platform) + 3));
        format!("{name} · {platform}")
    } else {
        middle(name, cells)
    }
}

fn sprint_status(app: &App) -> String {
    let state = &app.state;
    let status = state["project_state"]
        .as_str()
        .map(display_label)
        .unwrap_or("");
    match state["phase"].as_str().map(display_label) {
        Some(phase) if !status.is_empty() => format!("{phase} · {status}"),
        Some(phase) => phase.into(),
        None if state["project_name"].is_string() => status.into(),
        None => String::new(),
    }
}

fn accepted(app: &App) -> Option<String> {
    let progress = &app.state["progress"];
    let total = progress["total"].as_u64()?;
    let done = progress["verified"].as_u64()?;
    (total > 0).then(|| format!("{done}/{total} tugas diterima"))
}

fn action_row(item: &Item, index: usize, selected: usize, cells: usize, enter: bool) -> Row {
    let active = index == selected;
    let tone = if active && enter {
        Tone::HomeSelected
    } else if active {
        Tone::Selected
    } else if item.action.is_none() {
        Tone::Quiet
    } else {
        Tone::Normal
    };
    let shortcut;
    let hint = if let Some(badge) = item.badge {
        badge
    } else if item.action.is_none() {
        "Tidak tersedia"
    } else if enter && active && cells >= 27 {
        "Enter"
    } else {
        shortcut = item.shortcut();
        &shortcut
    };
    let edge = if active && !enter { Tone::Edge } else { tone };
    let mut r = vec![span(if active { "› " } else { "  " }.into(), edge)];
    r[0].action = Some((index, cells));
    if let Some(badge) = item.badge {
        let (symbol, color) = match badge {
            "Kini" | "Mulai" | "Berikutnya" => ("●", Tone::Focus),
            "Dijeda" | "Terhambat" | "Perbaiki" | "Pilih" | "Rencana" => ("◆", Tone::Warning),
            "Dilalui" => ("✓", Tone::Accent),
            "Dilewati" => ("─", Tone::Border),
            _ => ("○", Tone::Quiet),
        };
        r.push(span(
            format!("{symbol}  "),
            if active { edge } else { color },
        ));
    }
    let label_width = display_width(&item.label);
    let hint_width = display_width(hint);
    let space = cells.saturating_sub(width(&r) + 1);
    // A narrow row keeps the badge symbol or focus marker instead of losing its label.
    let show_hint = !hint.is_empty() && hint_width + 1 + label_width.min(16) <= space;
    let label = clip(
        &item.label,
        space - if show_hint { hint_width + 1 } else { 0 },
    );
    r.push(span(label, tone));
    if show_hint {
        pad(&mut r, cells - hint_width - 1, tone);
        r.push(span(
            hint.into(),
            if active {
                edge
            } else if enter && item.action.is_some() {
                Tone::HomeShortcut
            } else {
                Tone::Quiet
            },
        ));
    }
    pad(&mut r, cells, tone);
    r
}

fn outline(lines: &mut Vec<Row>, cells: usize) {
    for r in lines.iter_mut() {
        pad(r, cells, Tone::Normal);
        r.insert(0, span("│  ".into(), Tone::Border));
        r.push(span("  │".into(), Tone::Border));
    }
    let rule = "─".repeat(cells + 4);
    lines.insert(0, vec![span(format!("╭{rule}╮"), Tone::Border)]);
    lines.push(vec![span(format!("╰{rule}╯"), Tone::Border)]);
}

fn center(mut lines: Vec<Row>, panel: usize, w: usize, h: usize) -> Vec<Row> {
    let x = (w - panel) / 2;
    let y = h.saturating_sub(lines.len()) / 3;
    for line in &mut lines {
        indent(line, x);
    }
    let mut rows = Vec::with_capacity(h);
    rows.resize_with(y, Vec::new);
    rows.extend(lines);
    rows
}

fn content_width(size: (u16, u16)) -> usize {
    usize::from(size.0).saturating_sub(4).min(108)
}

fn guided(page: &Page) -> bool {
    matches!(
        page.route,
        Some(Route::Home | Route::Discovery | Route::Research | Route::Setup)
    ) || page.research_prompt()
}

// Descriptions share their row's hit target. When space is tight, keep the
// selected explanation and scroll the list rather than hiding the selection.
fn choices(page: &Page, cells: usize, room: usize) -> Vec<Row> {
    let count = page.items.len();
    let group_projects = page.welcome() && room >= count * 2 + 2;
    let room = room - 2 * usize::from(group_projects);
    let all = room >= count * 2;
    let stride = if room + 1 >= count * 3 {
        3
    } else if all {
        2
    } else {
        1
    };
    let extra = if all {
        0
    } else {
        room.saturating_sub(1).min(2)
    };
    let visible = (room - extra).div_ceil(stride);
    let start = viewport(page.selected, count, visible);
    let mut lines = Vec::new();
    for (i, item) in page.items.iter().enumerate().skip(start).take(visible) {
        if group_projects && matches!(item.action, Some(Action::Open(Route::Setup))) {
            lines.push(Vec::new());
            lines.push(row("Sudah siap mengerjakan proyek?", cells, Tone::Accent));
        }
        lines.push(action_row(item, i, page.selected, cells, true));
        let n = if all {
            1
        } else if i == page.selected {
            extra
        } else {
            0
        };
        if n > 0 {
            let mut description = |text: &str| {
                let mut line = row(
                    &format!("  {text}"),
                    cells,
                    if i == page.selected {
                        Tone::Title
                    } else {
                        Tone::Quiet
                    },
                );
                line[0].action = Some((i, cells));
                lines.push(line);
            };
            if n == 1 {
                description(item.detail.lines().next().unwrap_or_default());
            } else {
                for text in wrap(&item.detail, cells - 2).iter().take(n) {
                    description(text);
                }
            }
        }
        if stride == 3 && i + 1 < count {
            lines.push(Vec::new());
        }
    }
    lines
}

fn guide(app: &App, cells: usize, h: usize) -> Vec<Row> {
    let page = app.current();
    let mut lines = Vec::new();
    if page.welcome() {
        lines.push(row("Mau mulai dari mana?", cells, Tone::Title));
        if h >= 10 {
            lines.push(row(
                "Klik pilihan atau gunakan ↑↓ lalu Enter.",
                cells,
                Tone::Quiet,
            ));
        }
    } else if page.route == Some(Route::Home) {
        let state = &app.state;
        for (key, title) in [("blockers", "Hambatan"), ("evidence_gaps", "Bukti kurang")] {
            if let Some(reason) = state[key]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
            {
                lines.push(row(&format!("{title}: {reason}"), cells, Tone::Warning));
            }
        }
        if let Some(decision) = state["decision"].as_str() {
            lines.push(row(
                &format!("Keputusan: {}", choice_label("--decision", decision)),
                cells,
                Tone::Accent,
            ));
        }
        if let (Some(id), Some(title)) = (state["task_id"].as_str(), state["task_title"].as_str()) {
            lines.push(row(&format!("Tugas {id} · {title}"), cells, Tone::Title));
        }
        lines.push(row("Langkah berikutnya", cells, Tone::Title));
    } else if page.research_prompt() {
        lines.push(row(
            "1. Salin prompt, lalu tempel di OMP.",
            cells,
            Tone::Title,
        ));
        lines.push(row(
            "2. Jalankan riset di OMP. Biner tidak menjalankannya.",
            cells,
            Tone::Normal,
        ));
        lines.push(row(
            "3. Kembali ke sini dan pilih Tinjau hasil riset.",
            cells,
            Tone::Normal,
        ));
        if page
            .json
            .as_ref()
            .is_some_and(|v| v["preferences_saved"] == true)
        {
            lines.push(row("Preferensi riset disimpan.", cells, Tone::Accent));
        }
    } else {
        for line in wrap(&page.body, cells).iter().take(3) {
            lines.push(row(line, cells, Tone::Title));
        }
    }
    lines.truncate(h.saturating_sub(1));
    if h > lines.len() + page.items.len() + 1 {
        lines.push(Vec::new());
    }
    lines.extend(choices(page, cells, h - lines.len()));
    lines
}

fn discovery_fields(form: &Form, cells: usize, h: usize) -> Vec<Row> {
    let field = &form.fields[form.selected];
    let advanced = form.selected > 1;
    let step = if advanced {
        "Preferensi tambahan"
    } else if form.selected == 0 {
        "1/2  Titik awal"
    } else {
        "2/2  Calon pengguna"
    };
    let mut lines = vec![row(step, cells, Tone::Accent)];
    if advanced {
        if h >= 6 {
            lines.push(row(
                "Kosongkan untuk memakai preferensi tersimpan atau bawaan.",
                cells,
                Tone::Quiet,
            ));
        }
        lines.extend(fields(form, cells, h - lines.len()));
        return lines;
    }
    if h >= 7 {
        lines.push(Vec::new());
    }
    lines.push(row(&field.label, cells, Tone::Title));
    let help = if form.selected == 1 {
        "Contoh: lima pemilik toko yang bisa saya hubungi lewat WhatsApp. Boleh dikosongkan."
    } else {
        &form.help
    };
    for line in wrap(help, cells)
        .iter()
        .take(h.saturating_sub(lines.len() + 2).min(3))
    {
        lines.push(row(line, cells, Tone::Quiet));
    }
    if h >= lines.len() + 3 {
        lines.push(Vec::new());
    }
    if let Some(topics) = &field.topics {
        use crate::workflow::tui::TOPICS;
        let room = h.saturating_sub(lines.len()).max(1);
        let start = viewport(topics.cursor, TOPICS.len(), room);
        for (index, name) in TOPICS.iter().enumerate().skip(start).take(room) {
            let active = index == topics.cursor;
            let mark = if topics.checked[index] { "[x]" } else { "[ ]" };
            let prefix = if active { "›" } else { " " };
            let tone = if active {
                Tone::HomeSelected
            } else if topics.checked[index] {
                Tone::Accent
            } else {
                Tone::Normal
            };
            let mut line = row(&format!("{prefix} {mark} {name}"), cells, tone);
            line[0].action = Some((index, cells));
            pad(&mut line, cells, tone);
            lines.push(line);
        }
    } else {
        let mut input = row(
            &format!("  {}", editor(&field.value, form.cursor, cells - 2)),
            cells,
            Tone::Selected,
        );
        pad(&mut input, cells, Tone::Selected);
        lines.push(input);
        if form.selected == 0 && h >= lines.len() + 2 {
            lines.push(Vec::new());
            lines.push(row(
                "Enter untuk lanjut. Kalau belum tahu, boleh dikosongkan.",
                cells,
                Tone::Accent,
            ));
        }
        if form.selected == 1 && h >= lines.len() + 3 {
            lines.push(Vec::new());
            lines.push(row(
                "Enter buat prompt  ·  Tab atur pasar, anggaran, dan platform",
                cells,
                Tone::Accent,
            ));
        }
    }
    lines
}

fn editor(value: &str, cursor: usize, cells: usize) -> String {
    let left = tail(&value[..cursor], cells.saturating_sub(1));
    let remaining = cells.saturating_sub(display_width(&left) + 1);
    format!("{left}▏{}", clip(&value[cursor..], remaining))
}

fn fields(form: &Form, cells: usize, h: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    if !form.discovery() && !form.help.is_empty() {
        let help = wrap(&form.help, cells);
        for line in help.iter().take(h.saturating_sub(2).min(3)) {
            rows.push(row(line, cells, Tone::Quiet));
        }
    }
    if !rows.is_empty() && h > rows.len() + 3 {
        rows.push(Vec::new());
    }
    let room = h.saturating_sub(rows.len());
    let offset = if form.discovery() { 2 } else { 0 };
    let fields = &form.fields[offset..];
    let stacked = room >= 2
        && (cells < 64 || fields.len() * 3 <= room || matches!(form.target, FormTarget::Directory));
    let count = if stacked { (room + 1) / 3 } else { room };
    let start = viewport(form.selected - offset, fields.len(), count);
    let label_width = fields
        .iter()
        .map(|f| display_width(&f.label) + if f.required { 4 } else { 15 })
        .max()
        .unwrap_or(0)
        .min(cells * 3 / 5);
    for (i, field) in fields.iter().enumerate().skip(start).take(count) {
        let active = form.selected == i + offset;
        let label_cells = if stacked {
            cells
        } else {
            label_width.saturating_sub(1)
        };
        let suffix = if field.required { "" } else { " (opsional)" };
        let label = format!(
            "{} {}{suffix}",
            if active { '›' } else { ' ' },
            clip(
                &field.label,
                label_cells.saturating_sub(2 + display_width(suffix))
            ),
        );
        let mut r = row(
            &label,
            if field.task_control.is_some() {
                cells
            } else {
                label_cells
            },
            if active { Tone::Focus } else { Tone::Quiet },
        );
        if field.task_control.is_some() {
            rows.push(r);
            if stacked && rows.len() < h {
                rows.push(Vec::new());
            }
            if stacked && rows.len() < h {
                rows.push(Vec::new());
            }
            continue;
        }
        if stacked {
            rows.push(r);
            r = Vec::new();
        }
        pad(&mut r, if stacked { 2 } else { label_width }, Tone::Normal);
        let space = cells - width(&r);
        let value = if active && field.choices.is_empty() {
            editor(&field.value, form.cursor, space)
        } else if !field.choices.is_empty() {
            let v = match (field.value.as_str(), field.flag) {
                ("", "--surface") => "Tanpa layar",
                ("", _) if field.required => "Pilih dengan Spasi",
                ("", _) => "Bawaan",
                (value, flag) => choice_label(flag, value),
            };
            clip(&format!("‹ {v} ›"), space)
        } else {
            middle(&field.value, space)
        };
        r.push(span(
            value,
            if active { Tone::Selected } else { Tone::Normal },
        ));
        if active {
            pad(&mut r, cells, Tone::Selected);
        }
        rows.push(r);
        if stacked && rows.len() < h {
            rows.push(Vec::new());
        }
    }
    rows
}

pub(in crate::workflow::tui) fn split(page: &Page, size: (u16, u16)) -> bool {
    content_width(size) >= 84
        && !page.compact_details
        && !page.items.is_empty()
        && !guided(page)
        && (!page.body.is_empty() || page.items.iter().any(|i| !i.detail.is_empty()))
}

fn pane_width(page: &Page, cells: usize) -> usize {
    if page.route == Some(Route::Map) {
        42
    } else {
        (cells * 2 / 5).clamp(42, 56)
    }
}

fn details(page: &Page, cells: usize) -> Vec<String> {
    let mut lines = Vec::new();
    if !page.reading_document()
        && let Some(item) = page.items.get(page.selected)
    {
        if page.compact_details {
            lines.extend(wrap(&item.label, cells));
            lines.push(String::new());
        }
        if !item.detail.is_empty() {
            lines.extend(wrap(&item.detail, cells));
            if !page.body.is_empty() {
                lines.push(String::new());
            }
        }
    }
    lines.extend(wrap(&page.body, cells));
    lines
}

fn body_height(height: u16) -> usize {
    usize::from(height.saturating_sub(if height >= 28 { 8 } else { 6 }))
}

pub(in crate::workflow::tui) fn detail_limit(page: &Page, size: (u16, u16)) -> usize {
    let mut cells = content_width(size);
    if split(page, size) {
        cells -= pane_width(page, cells) + 4;
    }
    details(page, cells)
        .len()
        .saturating_sub(body_height(size.1))
}

fn line_tone(text: &str) -> Tone {
    if text.starts_with("Gagal:") {
        Tone::Error
    } else if ["Hambatan:", "Bukti kurang:", "Konflik:"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
    {
        Tone::Warning
    } else if text.starts_with("Saat ini:") || text.starts_with("Enter:") {
        Tone::Focus
    } else {
        Tone::Normal
    }
}

fn workflow_context(app: &App, page: &Page, cells: usize) -> String {
    if matches!(
        page.form.as_deref().map(|f| &f.target),
        Some(FormTarget::Directory)
    ) {
        return format!(
            "Folder saat ini: {}  ·  Akar proyek: {}",
            path_label(&app.cwd, cells / 3),
            path_label(&app.root, cells / 3),
        );
    }
    if app.state["project_name"].is_null() && app.state["sprint_id"].is_null() {
        if page.route == Some(Route::Home) && !page.welcome() {
            return format!(
                "{}  ·  {}",
                project(app, cells),
                path_label(&app.cwd, cells.saturating_sub(24))
            );
        }
        return path_label(&app.cwd, cells);
    }
    let mut context = project(app, cells);
    let progress = if let Some(sprint) = page
        .json
        .as_ref()
        .map(|v| &v["sprint"])
        .filter(|s| s.is_object())
    {
        let tasks = sprint["tasks"].as_array().map_or(&[][..], Vec::as_slice);
        let done = tasks.iter().filter(|t| t["status"] == "verified").count();
        context = app.state["project_name"]
            .as_str()
            .unwrap_or("Proyek")
            .into();
        let label = |key: &str| display_label(sprint[key].as_str().unwrap_or_default());
        let mut progress = format!(
            "{} · {} · {}",
            label("platform"),
            label("status"),
            label("phase"),
        );
        if !tasks.is_empty() {
            let filled = done * 10 / tasks.len();
            let meter = format!("{}{}", "━".repeat(filled), "┄".repeat(10 - filled));
            progress.push_str(&format!(
                "   {meter}  {done}/{} tugas diterima",
                tasks.len()
            ));
        }
        progress
    } else {
        let mut status = if app.state["sprint_id"].is_string() {
            display_label(app.state["project_state"].as_str().unwrap_or_default()).to_owned()
        } else {
            sprint_status(app)
        };
        if let Some(count) = accepted(app) {
            if !status.is_empty() {
                status.push_str(" · ");
            }
            status.push_str(&count);
        }
        status
    };
    if !progress.is_empty() {
        context.push_str("  ·  ");
        context.push_str(&progress);
    }
    context
}

fn gallery_rows(app: &App, id: &str, cells: usize, height: usize) -> Vec<Row> {
    use crate::workflow::refs::GalleryPreview;
    let page = app.current();
    let full = app.gallery.fullscreen;
    let wide = !full && cells >= 55;
    let list = if wide { (cells * 2 / 5).max(25) } else { cells };
    let width = if wide { cells - list - 2 } else { cells };
    let space = if wide || full {
        height
    } else {
        height.saturating_sub(2)
    };
    let mut preview = vec![row(&page.items[page.selected].label, width, Tone::Accent)];
    if space > 2 {
        match app.gallery.preview(id) {
            None => preview.push(row("Memuat gambar…", width, Tone::Quiet)),
            Some(Err(reason)) => {
                preview.extend(
                    wrap(
                        &format!("Pratinjau gagal. Ctrl+R untuk mencoba lagi. {reason}"),
                        width,
                    )
                    .iter()
                    .take(space - 1)
                    .map(|s| row(s, width, Tone::Warning)),
                );
            }
            Some(Ok(GalleryPreview::Native {
                width: w,
                height: h,
                ..
            })) => {
                let (cols, rows) = graphics::fit(*w, *h, width, space - 2);
                let mut anchor = vec![span(String::new(), Tone::Image(cols, rows))];
                indent(&mut anchor, (width - usize::from(cols)) / 2);
                let slack = space - 2 - usize::from(rows);
                preview.resize_with(1 + slack / 2, Vec::new);
                preview.push(anchor);
                preview.resize_with(space - 1, Vec::new);
                preview.push(row(&format!("{w} × {h} px  ·  {id}"), width, Tone::Quiet));
            }
            Some(Ok(GalleryPreview::Blocks(image))) => {
                let scale = (width as f32 / image.width() as f32)
                    .min((space - 2) as f32 * 2. / image.height() as f32);
                let thumb = image::imageops::resize(
                    image,
                    (image.width() as f32 * scale).round().max(1.) as u32,
                    (image.height() as f32 * scale).round().max(1.) as u32,
                    image::imageops::FilterType::Triangle,
                );
                for y in (0..thumb.height()).step_by(2) {
                    let mut pixels = Vec::with_capacity(thumb.width() as usize + 1);
                    indent(&mut pixels, (width - thumb.width() as usize) / 2);
                    for x in 0..thumb.width() {
                        let top = thumb.get_pixel(x, y).0;
                        let bottom = thumb.get_pixel(x, (y + 1).min(thumb.height() - 1)).0;
                        pixels.push(span("▀".into(), Tone::Pixel(top, bottom)));
                    }
                    preview.push(pixels);
                }
                preview.push(row(
                    page.items[page.selected]
                        .detail
                        .lines()
                        .next()
                        .unwrap_or(id),
                    width,
                    Tone::Quiet,
                ));
            }
        }
    }
    if full {
        return preview;
    }
    let room = if wide {
        height
    } else {
        height.saturating_sub(preview.len()).max(1)
    };
    let start = viewport(page.selected, page.items.len(), room);
    let mut rows = page
        .items
        .iter()
        .enumerate()
        .skip(start)
        .take(room)
        .map(|(i, item)| action_row(item, i, page.selected, list, false))
        .collect::<Vec<_>>();
    if wide {
        rows.resize_with(rows.len().max(preview.len()), Vec::new);
        for (r, pixels) in rows.iter_mut().zip(preview) {
            pad(r, list + 2, Tone::Normal);
            r.extend(pixels);
        }
    } else {
        rows.extend(preview);
    }
    rows
}

fn workflow(app: &App, cells: usize) -> Vec<Row> {
    let page = app.current();
    let h = body_height(app.size.1);
    let unsaved = page
        .form
        .as_ref()
        .is_some_and(|f| f.edited && matches!(&f.target, FormTarget::Run(cmd) if cmd.mutation));
    let suffix = if unsaved { "  ·  Belum disimpan" } else { "" };
    let mut rows = vec![row(
        &format!("BINER  /  {}{suffix}", page.title),
        cells,
        if page.failed {
            Tone::Error
        } else {
            Tone::Focus
        },
    )];
    let compact = app.size.1 <= 12;
    if !compact {
        rows.push(row(&workflow_context(app, page, cells), cells, Tone::Quiet));
        if let Some(id) = app.state["sprint_id"].as_str() {
            let prefix = format!("◆ {}  ·  SPRINT {id}", group(app.stage()));
            let label = if let Some(goal) = &app.sprint_title {
                format!("{prefix}  ·  {goal}")
            } else {
                prefix
            };
            rows.push(row(&label, cells, Tone::Accent));
        } else {
            rows.push(vec![span("─".repeat(cells), Tone::Divider)]);
        }
    }
    let room = h + if compact { 2 } else { 0 };
    if let Some(form) = &page.form {
        rows.extend(if form.discovery() {
            discovery_fields(form, cells, room)
        } else {
            fields(form, cells, room)
        });
    } else if page.items.is_empty() || page.compact_details {
        let lines = details(page, cells);
        let start = page.scroll.min(lines.len().saturating_sub(h));
        for line in lines.iter().skip(start).take(h) {
            rows.push(row(line, cells, line_tone(line)));
        }
    } else if let Some(id) = page.preview_id() {
        rows.extend(gallery_rows(app, id, cells, room));
    } else if guided(page) {
        rows.extend(guide(app, cells, room));
    } else {
        let wide = split(page, app.size);
        let left = if wide { pane_width(page, cells) } else { cells };
        let right = cells.saturating_sub(left + 4);
        let lines = if wide {
            details(page, right)
        } else {
            Vec::new()
        };
        let offset = page.scroll.min(lines.len().saturating_sub(h));
        let map = page.route == Some(Route::Map);
        let learn = page.route == Some(Route::Learn);
        let preview = if !wide && learn && h >= 5 {
            h.saturating_sub(page.items.len()).max(3)
        } else if !wide && map && h > page.items.len() + 2 {
            (h - page.items.len()).min(6)
        } else if !wide && h >= 5 {
            3
        } else {
            0
        };
        let start = viewport(page.selected, page.items.len(), h - preview);
        let spaced = h - preview >= page.items.len() * 2 - 1 && !map;
        let stride = if spaced { 2 } else { 1 };
        let list_height = (page.items.len() - start - 1) * stride + 1;
        let visible = list_height.max(lines.len() - offset).min(h - preview);
        for y in 0..visible {
            let i = start + y / stride;
            let mut r = if y % stride == 0 && i < page.items.len() {
                action_row(&page.items[i], i, page.selected, left, false)
            } else {
                Vec::new()
            };
            if let Some(line) = lines.get(offset + y) {
                pad(&mut r, left + 4, Tone::Normal);
                r.push(span(line.clone(), line_tone(line)));
            }
            rows.push(r);
        }
        if preview > 0 {
            let item = &page.items[page.selected];
            rows.push(Vec::new());
            let text = if page.failed || (page.route.is_none() && page.json.is_some()) {
                &page.body
            } else {
                &item.detail
            };
            for line in wrap(text, cells).iter().take(preview - 1) {
                rows.push(row(
                    line,
                    cells,
                    match line_tone(line) {
                        Tone::Normal if page.failed || item.action.is_none() => Tone::Warning,
                        Tone::Normal if !learn => Tone::Quiet,
                        tone => tone,
                    },
                ));
            }
        }
    }
    rows
}

fn dialog_size(size: (u16, u16)) -> (usize, usize, bool) {
    let panel = usize::from(size.0);
    let border = panel >= 70 && size.1 >= 20;
    let cells = (panel.saturating_sub(if border { 10 } else { 4 })).min(70);
    let h = usize::from(size.1)
        .saturating_sub(if border { 7 } else { 3 })
        .clamp(5, 22);
    (cells, h, border)
}

pub(in crate::workflow::tui) fn dialog_limit(body: &str, size: (u16, u16)) -> usize {
    let (cells, h, _) = dialog_size(size);
    wrap(body, cells).len().saturating_sub(h - 4)
}

fn dialog(app: &App, overlay: &Overlay, w: usize, height: usize) -> Vec<Row> {
    let (cells, h, border) = dialog_size(app.size);
    let mut rows = Vec::new();
    match overlay {
        Overlay::Palette(p) => {
            rows.push(row(
                &format!("Semua alat  /  {}", app.current().title),
                cells,
                Tone::Focus,
            ));
            rows.push(row(
                &format!(
                    "/ {}",
                    editor(&p.search.fields[0].value, p.search.cursor, cells - 2)
                ),
                cells,
                Tone::Normal,
            ));
            let count = h.saturating_sub(6).clamp(1, 12).min(p.items.len());
            if h >= 7 {
                rows.push(Vec::new());
            }
            let start = viewport(p.selected, p.matches.len(), count);
            for (i, &index) in p.matches.iter().enumerate().skip(start).take(count) {
                rows.push(action_row(&p.items[index], i, p.selected, cells, false));
            }
            if let Some(item) = p.current() {
                if h >= 7 {
                    rows.resize_with(count + 4, Vec::new);
                }
                for line in wrap(&item.detail, cells).iter().take(2) {
                    rows.push(row(
                        line,
                        cells,
                        if item.action.is_none() {
                            Tone::Warning
                        } else {
                            Tone::Quiet
                        },
                    ));
                }
            } else {
                let message = "Tidak ada hasil. Ubah pencarian atau tekan Esc.";
                for line in wrap(message, cells).into_iter().take(h - rows.len()) {
                    rows.push(row(&line, cells, Tone::Warning));
                }
            }
            if h >= 7 {
                rows.resize_with(count + 6, Vec::new);
            }
        }
        Overlay::Help { body, scroll } | Overlay::Confirm { body, scroll, .. } => {
            let title = match overlay {
                Overlay::Confirm { title, .. } => format!("Konfirmasi  /  {title}"),
                _ => format!("Bantuan  /  {}", app.current().title),
            };
            rows.push(row(&title, cells, Tone::Focus));
            rows.push(Vec::new());
            let lines = wrap(body, cells);
            let limit = lines.len().saturating_sub(h - 4);
            for line in lines.iter().skip((*scroll).min(limit)).take(h - 4) {
                rows.push(row(line, cells, line_tone(line)));
            }
            rows.push(Vec::new());
            if let Overlay::Confirm { apply, action, .. } = overlay {
                let label = if matches!(action, Action::Switch { .. }) {
                    "Ganti folder"
                } else {
                    "Terapkan"
                };
                let mut r = Vec::new();
                for (i, (active, text)) in [(!*apply, "Batal"), (*apply, label)]
                    .into_iter()
                    .enumerate()
                {
                    let gap = if i == 0 {
                        ""
                    } else if cells >= 26 {
                        "   "
                    } else {
                        " "
                    };
                    let marker = if active { "› " } else { "" };
                    r.push(span(
                        format!("{gap}{marker}{text}"),
                        if active { Tone::Edge } else { Tone::Normal },
                    ));
                }
                rows.push(r);
            } else if limit > 0 {
                rows.push(row(
                    &format!("Baris {} dari {}", (*scroll).min(limit) + 1, lines.len()),
                    cells,
                    Tone::Quiet,
                ));
            }
        }
    }
    if border {
        outline(&mut rows, cells);
    }
    center(rows, cells + if border { 6 } else { 0 }, w, height)
}

fn hints(app: &App) -> Vec<&'static str> {
    let page = app.current();
    match &app.overlay {
        Some(Overlay::Palette(p)) => {
            if p.current().is_some_and(|i| i.action.is_some()) {
                vec!["Enter Pilih", "↑↓ Pilih", "Esc Tutup"]
            } else {
                vec!["Esc Tutup", "↑↓ Pilih", "Backspace Ubah"]
            }
        }
        Some(Overlay::Help { .. }) => vec!["Esc Tutup", "↑↓ Gulir", "PgUp/Dn Halaman"],
        Some(Overlay::Confirm { .. }) => {
            vec!["←→ Pilih", "Enter Pilih", "Esc Batal", "↑↓ Gulir"]
        }
        None if page.form.is_some() => {
            let form = page.form.as_ref().unwrap();
            if form.discovery() {
                if form.fields[form.selected].topics.is_some() {
                    return if app.size.0 < 40 {
                        vec!["Spasi", "Enter", "Esc"]
                    } else {
                        vec![
                            "Spasi Tandai",
                            "Enter Lanjut",
                            "↑↓ Pilih",
                            "Esc Kembali",
                            "Ctrl+G Buat prompt",
                        ]
                    };
                }
                return match form.selected {
                    0 => vec!["Enter Lanjut", "Esc Kembali", "Ctrl+G Buat prompt"],
                    1 => vec!["Enter Buat prompt", "Tab Preferensi", "Esc Kembali"],
                    _ => vec![
                        "Enter Buat prompt",
                        "Tab Berikutnya",
                        "Esc Kembali",
                        "↑↓ Pilih",
                        "Spasi Ubah platform",
                    ],
                };
            }
            if app.size.0 < 32 {
                let mut keys = vec!["Enter"];
                if !form.fields[form.selected].choices.is_empty() {
                    keys.push("Spasi");
                }
                if form.fields.len() > 1 {
                    keys.push("Tab");
                }
                keys.push("Esc Batal");
                return keys;
            }
            let submit = match &form.target {
                _ if form.fields[form.selected].task_control.is_some() => "Enter Pilih",
                FormTarget::Directory => "Enter Pratinjau",
                FormTarget::RulesFilter
                | FormTarget::ReferenceFilter
                | FormTarget::GalleryFilter => "Enter Saring",
                FormTarget::Run(cmd) if cmd.mutation => "Enter Tinjau",
                FormTarget::ConfirmExact { .. } => "Enter Tinjau",
                _ => "Enter Pratinjau",
            };
            let mut keys = vec![submit];
            if !form.fields[form.selected].choices.is_empty() {
                keys.push("Spasi Pilih");
            }
            if form.fields.len() > 1 {
                keys.push("Tab Berikutnya");
            }
            keys.push("Esc Batal");
            keys
        }
        None if page.compact_details || page.items.is_empty() => {
            let mut keys = Vec::new();
            if !page.items.is_empty() {
                keys.push("Enter Tindakan");
            }
            keys.extend(["Esc Kembali", "↑↓ Gulir"]);
            if !page.items.is_empty() {
                keys.push("Tab Daftar");
            }
            if page.copy.is_some() {
                keys.push("C Salin");
            }
            if page.json.is_some() {
                keys.push("J JSON");
            }
            if keys.len() < 5 {
                keys.push("? Bantuan");
            }
            keys
        }
        None if matches!(page.route, Some(Route::Gallery(_))) && !page.failed => {
            if app.gallery.fullscreen {
                return vec!["Esc Kembali", "↑↓ Gambar", "P Perkecil"];
            }
            let mut keys = vec!["Enter Pilih"];
            if page.preview_id().is_some() {
                keys.push("P Perbesar");
            }
            keys.push("↑↓ Gambar");
            if !app.gallery.picks.is_empty() {
                keys.push("S Simpan");
            }
            keys.extend(["/ Saring", "Esc Kembali", "L Lokal"]);
            keys
        }
        None if matches!(page.route, Some(Route::Scope(_, _))) => {
            vec!["Spasi Tandai", "S Simpan", "↑↓ Pilih", "Esc Kembali"]
        }
        None if page.route == Some(Route::Home) => vec![
            "Enter Buka",
            "↑↓ Pilih",
            "Esc Keluar",
            "/ Semua alat",
            "L Panduan",
            "Tab Detail",
            "? Bantuan",
        ],
        None if page.copy.is_some() => {
            let mut keys = vec![
                if matches!(page.items[page.selected].action, Some(Action::Copy)) {
                    "Enter Salin"
                } else {
                    "Enter Buka"
                },
                "Tab Baca",
                "↑↓ Pilih",
                "Esc Kembali",
                "C Salin",
            ];
            if page.items.iter().any(|i| i.key == Some('s')) {
                keys.push("S Simpan");
            }
            keys
        }
        None => {
            let mut keys = Vec::new();
            if let Some(item) = page.items.get(page.selected) {
                match &item.action {
                    Some(Action::Run(c)) if c.mutation => keys.push("Enter Tinjau"),
                    Some(Action::Run(c))
                        if matches!(
                            c.result,
                            crate::workflow::tui::ResultView::Imported
                                | crate::workflow::tui::ResultView::Confirm { .. }
                        ) =>
                    {
                        keys.push("Enter Pratinjau")
                    }
                    Some(Action::Run(_)) => keys.push("Enter Jalankan"),
                    Some(_) => keys.push("Enter Buka"),
                    None => (),
                }
            }
            keys.extend(["↑↓ Pilih", "Esc Kembali", "Tab Detail"]);
            if !page.more.is_empty() {
                keys.push("/ Alat lain");
            }
            keys.extend(["H Beranda", "? Bantuan"]);
            keys
        }
    }
}

fn plain(ch: char) -> char {
    match ch {
        '›' | '→' => '>',
        '‹' | '←' => '<',
        '↑' => '^',
        '↓' => 'v',
        '│' | '▏' | '▌' => '|',
        '╭' | '╮' | '╯' | '╰' => '+',
        '─' | '—' | '━' => '-',
        '┄' => '.',
        '·' | '…' => '.',
        '●' | '◆' => '*',
        '○' => 'o',
        '✓' => '+',
        '�' => '?',
        _ => ch,
    }
}

fn add_hints(footer: &mut Row, keys: &[&str], gap: &str, w: usize) {
    let mut first = true;
    for key in keys {
        let gap = if first { "" } else { gap };
        if width(footer) + gap.len() + display_width(key) > w - 2 {
            continue;
        }
        first = false;
        let (shortcut, label) = key.split_once(' ').unwrap_or((key, ""));
        footer.push(span(format!("{gap}{shortcut}"), Tone::Rail));
        if !label.is_empty() {
            footer.push(span(format!(" {label}"), Tone::Strip));
        }
    }
}

fn dock(app: &App, w: usize) -> Row {
    let mut footer = vec![span("  ".into(), Tone::Strip)];
    let keys = hints(app);
    let gap = if keys.iter().map(|key| display_width(key) + 2).sum::<usize>() + 2 > w {
        " "
    } else {
        "  "
    };
    add_hints(&mut footer, &keys, gap, w);
    let version = concat!("biner v", env!("CARGO_PKG_VERSION"));
    if w >= width(&footer) + display_width(version) + 5 {
        pad(&mut footer, w - display_width(version) - 2, Tone::Strip);
        footer.push(span(version.into(), Tone::Hint));
    }
    pad(&mut footer, w, Tone::Strip);
    footer
}

pub(super) fn frame(app: &App, status: Option<&str>, ascii: bool) -> Vec<Row> {
    let mut rows = standard_frame(app, status);
    for s in rows.iter_mut().flatten() {
        if s.text
            .chars()
            .any(|ch| ch.is_control() || (ascii && !ch.is_ascii()))
        {
            s.text = s
                .text
                .chars()
                .map(safe_char)
                .map(|ch| if ascii { plain(ch) } else { ch })
                .collect();
        }
    }
    rows
}

fn standard_frame(app: &App, status: Option<&str>) -> Vec<Row> {
    let (w, h) = (usize::from(app.size.0), usize::from(app.size.1));
    if w == 0 || h == 0 {
        return Vec::new();
    }
    if w < 24 || h < 8 {
        let mut rows = vec![row("Perbesar terminal", w, Tone::Warning)];
        if h > 1 {
            rows.push(row("Minimal 24 x 8", w, Tone::Quiet));
        }
        return rows;
    }
    let page = app.current();
    let message = if app.overlay.is_some() {
        ""
    } else {
        status.unwrap_or(&app.message)
    };
    let footer = dock(app, w);
    let mut messages = Vec::new();
    if !message.is_empty() {
        let tone = if status.is_some() {
            Tone::Focus
        } else {
            Tone::Warning
        };
        for line in wrap(message, w - 4).iter().take(2) {
            let mut r = row(line, w - 4, tone);
            indent(&mut r, 2);
            messages.push(r);
        }
    }
    let available = h - 1 - messages.len();
    let mut rows = if let Some(overlay) = &app.overlay {
        dialog(app, overlay, w, available)
    } else if app.gallery.fullscreen
        && let Some(id) = page.preview_id()
    {
        gallery_rows(app, id, w, available)
    } else {
        let mut cells = content_width(app.size);
        if !page.compact_details && (guided(page) || page.form.is_some()) {
            cells = cells.min(84);
        }
        center(workflow(app, cells), cells, w, available)
    };
    rows.resize_with(available, Vec::new);
    rows.extend(messages);
    rows.push(footer);
    rows
}
