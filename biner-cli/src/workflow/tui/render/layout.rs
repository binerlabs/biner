use super::*;
use crate::workflow::tui::journey::{GROUPS, Stage, group};
use crate::workflow::tui::{
    Action, Form, FormTarget, Item, Overlay, Route, choice_label, display_label,
};
use std::path::Path;

const MARK: [&str; 6] = [
    "███████▄  ██████  ██▄   ██  ███████  ███████▄",
    "██    ██    ██    ███▄  ██  ██       ██    ██",
    "██████▀     ██    ██▀█▄ ██  ██████   ███████▀",
    "██    ██    ██    ██ ▀█▄██  ██       ██  ▀█▄ ",
    "███████▀  ██████  ██  ▀███  ███████  ██   ▀██",
    " ▀▀▀▀▀▀    ▀▀▀▀▀▀  ▀▀   ▀▀▀  ▀▀▀▀▀▀▀  ▀▀    ▀▀",
];

const COMPACT_MARK: [&str; 5] = [
    "███▄ ███ █▄  █ ████ ███▄",
    "█▄▄█  █  █▀▄ █ █▄▄  █▄▄█",
    "█  █  █  █ ▀▄█ █    █▀▄",
    "███▀ ███ █  ▀█ ████ █ ▀█",
    " ▀▀▀  ▀▀▀ ▀   ▀ ▀▀▀▀ ▀  ▀",
];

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
    let y = (h.saturating_sub(lines.len()) / 2).saturating_sub(1);
    for line in &mut lines {
        indent(line, x);
    }
    let mut rows = Vec::with_capacity(h);
    rows.resize_with(y, Vec::new);
    rows.extend(lines);
    rows
}

fn home_stages(app: &App) -> impl Iterator<Item = (&'static str, bool)> {
    let current = group(app.stage());
    let skip_design = app.state["sprint_id"].is_string()
        && app.state["surfaces"].as_array().is_some_and(Vec::is_empty);
    GROUPS.iter().filter_map(move |&(name, end)| {
        (end != Stage::Audit || !skip_design).then_some((name, name == current))
    })
}

fn home(app: &App, w: usize, h: usize) -> Vec<Row> {
    let cells = (w - 4).min(68);
    center(home_panel(app, cells, h, true), cells, w, h)
}

pub(super) fn home_geometry(size: (u16, u16)) -> Option<(usize, usize, usize)> {
    let w = usize::from(size.0);
    if w < 80 || size.1 < 24 {
        return None;
    }
    let rail = (w * 3 / 10).clamp(if w >= 144 { 52 } else { 24 }, 64);
    let right = w - rail - 1;
    let cells = (right - 8).min(76);
    Some((rail, rail + 1 + (right - cells) / 2, cells))
}

fn sprint_rows(app: &App, rail: usize) -> Vec<Row> {
    let state = &app.state;
    let id = state["sprint_id"].as_str();
    let heading = id.map_or_else(|| "SPRINT".into(), |id| format!("SPRINT {id}"));
    let title = match id {
        Some(_) => app.sprint_title.as_deref(),
        None if state["action"] == "select sprint" || state["project_state"] == "conflict" => {
            Some("Pilih sprint")
        }
        None if state["project_state"] == "invalid" => Some("Periksa berkas proyek"),
        None if state["project_state"] == "completed" => Some("Tidak ada sprint terbuka"),
        None => Some("Belum ada sprint"),
    };
    let cells = rail - 7;
    let mut rows = vec![row(
        &format!("    {}", middle(&heading, cells)),
        rail,
        Tone::SidebarShadow,
    )];
    if let Some(title) = title {
        let lines = wrap(title, cells);
        for (i, line) in lines.iter().take(2).enumerate() {
            let label = if i == 1 && lines.len() > 2 {
                format!("{}…", clip(line, cells - 1).trim_end_matches('…'))
            } else {
                line.to_owned()
            };
            rows.push(row(&format!("    {label}"), rail, Tone::Sidebar));
        }
    }
    rows
}

fn sidebar(app: &App, rail: usize, h: usize, ascii: bool) -> Vec<Row> {
    let art: &[&str] = if !ascii && rail >= 52 {
        &MARK
    } else if !ascii && rail >= 30 && COMPACT_MARK.iter().all(|s| display_width(s) + 6 <= rail) {
        &COMPACT_MARK
    } else {
        &["BINER CLI"]
    };
    let left = ((rail - art.iter().map(|s| display_width(s)).max().unwrap()) / 2).max(4);
    let mut lines = Vec::new();
    for (i, text) in art.iter().enumerate() {
        let tone = if i > 0 && i + 1 == art.len() {
            Tone::SidebarShadow
        } else {
            Tone::SidebarLogo
        };
        lines.push(vec![span(format!("{:left$}{text}", ""), tone)]);
    }
    lines.push(Vec::new());
    lines.extend(sprint_rows(app, rail));
    lines.push(Vec::new());
    lines.push(row("    ALUR", rail, Tone::SidebarQuiet));
    let stages: Vec<_> = home_stages(app).collect();
    if lines.len() + stages.len() < h {
        lines.push(Vec::new());
    }
    let spaced = lines.len() + stages.len() * 2 - 1 <= h;
    for (i, (name, here)) in stages.into_iter().enumerate() {
        if spaced && i > 0 {
            lines.push(Vec::new());
        }
        let (marker, label) = if here {
            (" ◆ ", Tone::Stage)
        } else {
            ("   ", Tone::SidebarQuiet)
        };
        let mut line = vec![
            span("   ".into(), Tone::Sidebar),
            span(marker.into(), label),
            span(name.into(), label),
        ];
        pad(&mut line, rail - 3, label);
        lines.push(line);
    }
    lines
}

fn workspace(app: &App, cells: usize, h: usize) -> Vec<Row> {
    home_panel(app, cells, h, false)
}

fn home_panel(app: &App, cells: usize, h: usize, compact: bool) -> Vec<Row> {
    let page = app.current();
    let state = &app.state;
    let blocked = state["blocked"] == true
        || state["project_state"] == "blocked"
        || state["blockers"]
            .as_array()
            .is_some_and(|values| !values.is_empty());
    let missing = state["evidence_gaps"]
        .as_array()
        .is_some_and(|values| !values.is_empty());
    let warning = match (blocked, missing) {
        (true, true) if cells >= 32 => "Hambatan dan bukti kurang · Tab",
        (true, true) => "Hambatan/bukti · Tab",
        (true, false) => "Hambatan: lihat Tab",
        (false, true) => "Bukti kurang · Tab",
        _ => "",
    };
    let mut lines = Vec::new();
    let headings = h >= 12;
    if headings {
        lines.push(row("BERANDA", cells, Tone::Accent));
    }
    lines.push(row(&project(app, cells), cells, Tone::Title));
    if !warning.is_empty() {
        lines.push(row(warning, cells, Tone::Warning));
        if !compact
            && let Some(reason) = ["blockers", "evidence_gaps"]
                .into_iter()
                .filter_map(|key| state[key].as_array())
                .flatten()
                .find_map(|value| value.as_str().filter(|text| !text.is_empty()))
        {
            lines.push(row(&format!("Detail teknis: {reason}"), cells, Tone::Quiet));
        }
    }
    if compact {
        let current = group(app.stage());
        let mut stage = format!("Tahap: {current}");
        if let Some(id) = state["sprint_id"].as_str() {
            if display_width(&stage) + display_width(id) + 3 > cells {
                stage = current.into();
            }
            let space = cells.saturating_sub(display_width(&stage) + 3);
            stage.push_str(" · ");
            stage.push_str(&middle(id, space));
        }
        lines.push(row(&stage, cells, Tone::Focus));
    }
    let status = sprint_status(app);
    if let Some(accepted) = accepted(app) {
        if status.is_empty() {
            lines.push(row(&accepted, cells, Tone::Accent));
        } else if display_width(&status) + display_width(&accepted) + 3 <= cells {
            lines.push(row(&format!("{status} · {accepted}"), cells, Tone::Accent));
        } else if h > lines.len() + 2 {
            lines.push(row(&status, cells, Tone::Quiet));
            lines.push(row(&accepted, cells, Tone::Accent));
        } else {
            lines.push(row(&accepted, cells, Tone::Accent));
        }
    } else if !status.is_empty() {
        lines.push(row(&status, cells, Tone::Accent));
    }
    if h > lines.len() + 1
        && state["phase"] == "development"
        && let (Some(id), Some(title)) = (state["task_id"].as_str(), state["task_title"].as_str())
    {
        lines.push(row(&format!("Tugas {id} · {title}"), cells, Tone::Quiet));
    }
    if page.items.is_empty() {
        lines.truncate(h);
        return lines;
    }

    lines.truncate(h.saturating_sub(1));
    let room = h - lines.len();
    let show_help = room >= page.items.len() + 3;
    let show_headings = headings && room >= page.items.len() + 5;
    let available = room - usize::from(show_headings) * 2 - usize::from(show_help) * 3;
    let start = viewport(page.selected, page.items.len(), available);
    for (i, item) in page.items.iter().enumerate().skip(start).take(available) {
        if show_headings && i == 0 {
            lines.push(row("LANGKAH BERIKUTNYA", cells, Tone::Accent));
        } else if show_headings && i == 1 {
            lines.push(row("Pilihan lain", cells, Tone::Quiet));
        }
        lines.push(action_row(item, i, page.selected, cells, true));
    }
    if show_help && let Some(selected) = page.items.get(page.selected) {
        lines.push(vec![span("─".repeat(cells), Tone::Divider)]);
        let help = wrap(&selected.detail, cells);
        for i in 0..2 {
            lines.push(row(
                help.get(i).map_or("", String::as_str),
                cells,
                if selected.action.is_none() {
                    Tone::Warning
                } else {
                    Tone::Quiet
                },
            ));
        }
    }
    lines
}

fn rail_row(mut left: Row, right: Row, rail: usize, menu_left: usize) -> Row {
    pad(&mut left, rail, Tone::Sidebar);
    left.push(span("│".into(), Tone::Divider));
    if !right.is_empty() {
        pad(&mut left, menu_left, Tone::Normal);
        left.extend(right);
    }
    left
}

fn panel_width(size: (u16, u16)) -> usize {
    let w = usize::from(size.0);
    home_geometry(size).map_or(w, |(rail, _, _)| w - rail - 1)
}

fn content_width(size: (u16, u16)) -> usize {
    let panel = panel_width(size);
    if panel < usize::from(size.0) {
        (panel - 8).min(108)
    } else {
        panel.saturating_sub(4)
    }
}

fn editor(value: &str, cursor: usize, cells: usize) -> String {
    let left = tail(&value[..cursor], cells.saturating_sub(1));
    let remaining = cells.saturating_sub(display_width(&left) + 1);
    format!("{left}▏{}", clip(&value[cursor..], remaining))
}

fn fields(form: &Form, cells: usize, h: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    if !form.help.is_empty() {
        let help = wrap(&form.help, cells);
        for line in help.iter().take(h.saturating_sub(2).min(3)) {
            rows.push(row(line, cells, Tone::Quiet));
        }
    }
    if !rows.is_empty() && h > rows.len() + 3 {
        rows.push(Vec::new());
    }
    let room = h.saturating_sub(rows.len());
    let stacked = room >= 2
        && (cells < 64
            || form.fields.len() * 3 <= room
            || matches!(form.target, FormTarget::Directory));
    let count = if stacked { (room + 1) / 3 } else { room };
    let start = viewport(form.selected, form.fields.len(), count);
    let label_width = form
        .fields
        .iter()
        .map(|f| display_width(&f.label) + if f.required { 4 } else { 15 })
        .max()
        .unwrap_or(0)
        .min(cells * 3 / 5);
    for (i, field) in form.fields.iter().enumerate().skip(start).take(count) {
        let active = form.selected == i;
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
            label_cells,
            if active { Tone::Focus } else { Tone::Quiet },
        );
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
        && page.route != Some(Route::Home)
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
    if app.state["project_name"].is_null() {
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
        let mut status = sprint_status(app);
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
    let compact_form = page.form.is_some() && app.size.1 <= 12;
    if !compact_form {
        rows.push(row(&workflow_context(app, page, cells), cells, Tone::Quiet));
        rows.push(vec![span("─".repeat(cells), Tone::Divider)]);
    }
    if let Some(form) = &page.form {
        rows.extend(fields(form, cells, h + if compact_form { 2 } else { 0 }));
    } else if page.items.is_empty() || page.compact_details {
        let lines = details(page, cells);
        let start = page.scroll.min(lines.len().saturating_sub(h));
        for line in lines.iter().skip(start).take(h) {
            rows.push(row(line, cells, line_tone(line)));
        }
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
    let panel = panel_width(size);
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
                FormTarget::Directory => "Enter Pratinjau",
                FormTarget::RulesFilter | FormTarget::ReferenceFilter => "Enter Saring",
                FormTarget::Run(cmd) if cmd.mutation => "Enter Tinjau",
                FormTarget::ConfirmExact { .. } => "Enter Tinjau",
                _ => "Enter Kirim",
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
                keys.push("Tab Tindakan");
            }
            keys.extend(["Esc Kembali", "↑↓ Gulir"]);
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
        None if page.route == Some(Route::Home) => vec![
            "Enter Buka",
            "↑↓ Pilih",
            "Tab Detail",
            "/ Cari",
            "L Panduan",
            "M Peta",
            "? Bantuan",
            "Esc Keluar",
        ],
        None => {
            let mut keys = Vec::new();
            if let Some(item) = page.items.get(page.selected) {
                match &item.action {
                    Some(Action::Run(c)) if c.mutation => keys.push("Enter Tinjau"),
                    Some(Action::Run(_)) => keys.push("Enter Jalankan"),
                    Some(_) => keys.push("Enter Buka"),
                    None => (),
                }
            }
            keys.extend(["Tab Detail", "↑↓ Pilih", "Esc Kembali", "? Bantuan"]);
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

fn home_dock(app: &App, w: usize, show_info: bool) -> Vec<Row> {
    let mut dock = Vec::new();
    let mut footer = vec![span("  ".into(), Tone::Strip)];
    let keys = hints(app);
    let gap = if keys.iter().map(|key| display_width(key) + 2).sum::<usize>() + 2 > w {
        " "
    } else {
        "  "
    };
    add_hints(&mut footer, &keys, gap, w);
    if show_info {
        let version = concat!("biner v", env!("CARGO_PKG_VERSION"), " · ");
        let space = w.saturating_sub(width(&footer) + 4 + display_width(version));
        let mut info = Vec::new();
        let (line, budget) = if space >= 8 {
            (&mut footer, space)
        } else {
            (&mut info, w - 4 - display_width(version))
        };
        let path = path_label(&app.cwd, budget);
        pad(
            line,
            w - 2 - display_width(version) - display_width(&path),
            Tone::Strip,
        );
        line.push(span(version.into(), Tone::Hint));
        line.push(span(path, Tone::Rail));
        if !info.is_empty() {
            pad(&mut info, w, Tone::Strip);
            dock.push(info);
        }
    }
    pad(&mut footer, w, Tone::Strip);
    dock.push(footer);
    dock
}

pub(super) fn frame(app: &App, status: Option<&str>, ascii: bool) -> Vec<Row> {
    let (w, h) = (usize::from(app.size.0), usize::from(app.size.1));
    let page = app.current();
    let mut rows = if let Some((rail, home_left, home_cells)) = home_geometry(app.size) {
        let home =
            app.overlay.is_none() && page.route == Some(Route::Home) && !page.compact_details;
        let message = if app.overlay.is_some() {
            ""
        } else {
            status.unwrap_or(&app.message)
        };
        let dock = home_dock(app, w, message.is_empty());
        let body = h - dock.len();
        let panel = w - rail - 1;
        let cells = if home {
            home_cells
        } else {
            content_width(app.size)
        };
        let left = if home {
            home_left
        } else {
            rail + 1 + (panel - cells) / 2
        };
        let mut messages = Vec::new();
        if !message.is_empty() {
            let tone = if status.is_some() {
                Tone::Focus
            } else {
                Tone::Warning
            };
            for line in wrap(message, cells).iter().take(2) {
                messages.push(rail_row(Vec::new(), row(line, cells, tone), rail, left));
            }
        }
        let available = body - messages.len();
        let (right, x, top) = if let Some(overlay) = &app.overlay {
            (dialog(app, overlay, panel, available), rail + 1, 0)
        } else {
            let lines = if home {
                workspace(app, cells, available)
            } else {
                workflow(app, cells)
            };
            let top = available.saturating_sub(lines.len()) / 2;
            (lines, left, top)
        };
        let mut right = right.into_iter();
        let mut sidebar = sidebar(app, rail, available, ascii).into_iter();
        let start = available.saturating_sub(sidebar.len()) / 2;
        let mut rows = Vec::with_capacity(h);
        for y in 0..available {
            let side = if y >= start { sidebar.next() } else { None };
            let content = if y >= top { right.next() } else { None };
            rows.push(rail_row(
                side.unwrap_or_default(),
                content.unwrap_or_default(),
                rail,
                x,
            ));
        }
        rows.extend(messages);
        rows.extend(dock);
        rows
    } else {
        standard_frame(app, status)
    };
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
    let dock = home_dock(app, w, message.is_empty() && w >= 40 && h >= 12);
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
    let available = h - dock.len() - messages.len();
    let mut rows = if let Some(overlay) = &app.overlay {
        dialog(app, overlay, w, available)
    } else if page.route == Some(Route::Home) && !page.compact_details {
        home(app, w, available)
    } else {
        let cells = content_width(app.size);
        center(workflow(app, cells), cells, w, available)
    };
    rows.resize_with(available, Vec::new);
    rows.extend(messages);
    rows.extend(dock);
    rows
}
