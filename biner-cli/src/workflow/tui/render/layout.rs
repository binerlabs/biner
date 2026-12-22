use super::*;
use crate::workflow::tui::{Action, Form, FormTarget, Item, Overlay, Route};
use std::path::Path;

const MARK: [&str; 7] = [
    "███████▄  ██████  ██▄   ██  ███████  ███████▄",
    "██    ██    ██    ███▄  ██  ██       ██    ██",
    "██████▀     ██    ██▀█▄ ██  ██████   ███████▀",
    "██    ██    ██    ██ ▀█▄██  ██       ██  ▀█▄ ",
    "███████▀  ██████  ██  ▀███  ███████  ██   ▀██",
    " ▀▀▀▀▀▀    ▀▀▀▀▀▀  ▀▀   ▀▀▀  ▀▀▀▀▀▀▀  ▀▀    ▀▀",
    "",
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

fn project(app: &App) -> String {
    let state = &app.state;
    match state["project_name"].as_str() {
        Some(name) => state["platform"]
            .as_str()
            .map_or_else(|| name.into(), |p| format!("{name} · {p}")),
        None if state["project_state"] == "legacy" => "Existing project · Not configured".into(),
        None if state["project_state"] == "invalid" => "Workspace needs repair".into(),
        None => "No project in this folder".into(),
    }
}

fn progress(app: &App) -> String {
    let state = &app.state;
    let mut parts = Vec::new();
    if let Some(id) = state["sprint_id"].as_str() {
        parts.push(format!("Sprint {id}"));
    }
    if let Some(phase) = state["phase"].as_str() {
        let mut phase = phase.to_owned();
        if phase == "qa" {
            phase = "QA".into();
        } else if let Some(first) = phase.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        parts.push(phase);
    }
    let status = match state["project_state"].as_str() {
        Some("completed") => "Sprint history available",
        Some("conflict") => "Multiple sprints · Choose one",
        Some("invalid") if state["project_name"].is_null() => "",
        _ if state["blocked"] == true => "Blocked",
        _ if state["evidence_gaps"]
            .as_array()
            .is_some_and(|a| !a.is_empty()) =>
        {
            "Evidence missing"
        }
        Some("paused") => "Paused",
        Some("planned") => "Planned",
        Some("configured") => "Ready to plan",
        _ => "",
    };
    if !status.is_empty() {
        parts.push(status.into());
    }
    if let (Some(done), Some(total)) = (
        state["progress"]["verified"].as_u64(),
        state["progress"]["total"].as_u64(),
    ) && total > 0
    {
        parts.push(format!("{done}/{total} accepted"));
    }
    parts.join(" · ")
}

fn action_row(item: &Item, active: bool, cells: usize, enter: bool) -> Row {
    let tone = if active {
        Tone::Selected
    } else if item.action.is_none() {
        Tone::Quiet
    } else {
        Tone::Normal
    };
    let hint = if let Some(badge) = item.badge {
        badge.into()
    } else if item.action.is_none() {
        "Unavailable".into()
    } else if enter && active && cells >= 27 {
        "Enter".into()
    } else {
        item.shortcut()
    };
    let mut r = vec![span(
        if active { "› " } else { "  " }.into(),
        if active { Tone::Edge } else { tone },
    )];
    if let Some(badge) = item.badge {
        let (symbol, color) = match badge {
            "Current" | "Start here" | "Next" => ("●", Tone::Focus),
            "Paused" | "Blocked" | "Repair" | "Choose" | "Planned" => ("◆", Tone::Warning),
            "Passed" => ("✓", Tone::Accent),
            "Skipped" => ("─", Tone::Border),
            _ => ("○", Tone::Quiet),
        };
        r.push(span(
            format!("{symbol}  "),
            if active { Tone::Edge } else { color },
        ));
    }
    let label = clip(
        &item.label,
        cells.saturating_sub(width(&r) + display_width(&hint) + 2),
    );
    r.push(span(label, tone));
    pad(&mut r, cells.saturating_sub(display_width(&hint) + 1), tone);
    r.push(span(
        format!("{hint} "),
        if active { Tone::Edge } else { Tone::Quiet },
    ));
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

fn trail(app: &App, cells: usize) -> Row {
    use crate::workflow::tui::journey::Stage::*;
    let stage = app.stage();
    let stops = [
        ("Idea", Decide),
        ("Setup", Setup),
        ("Plan", Plan),
        ("Design", Audit),
        ("Build", Build),
        ("QA", Qa),
        ("Review", Close),
        ("Iterate", Iterate),
    ];
    let mut line = Vec::new();
    let mut found = false;
    for (name, end) in stops {
        if end == Audit
            && app.state["sprint_id"].is_string()
            && app.state["surfaces"].as_array().is_some_and(Vec::is_empty)
        {
            continue;
        }
        if !line.is_empty() {
            line.push(span(" → ".into(), Tone::Border));
        }
        let here = !found && stage <= end;
        found |= here;
        line.push(if here {
            span(format!("[{name}]"), Tone::Focus)
        } else {
            span(name.into(), Tone::Quiet)
        });
    }
    if width(&line) > cells {
        return row("M  View the full workflow", cells, Tone::Accent);
    }
    line
}

fn home(app: &App, w: usize, h: usize, ascii: bool) -> Vec<Row> {
    let page = app.current();
    let cells = (w - 4).min(68);
    let mut lines = Vec::new();
    let roomy = h >= 18 && cells >= 48;
    let art = roomy && !ascii && h >= 21;
    if art {
        for (i, text) in MARK.iter().enumerate() {
            let mut line = row(text, cells, if i < 5 { Tone::Focus } else { Tone::Accent });
            indent(&mut line, (cells - display_width(MARK[5])) / 2);
            lines.push(line);
        }
    } else if h >= 8 {
        lines.push(row("BINER CLI", cells, Tone::Focus));
    }
    if h >= 12 {
        let mut line = trail(app, cells);
        let offset = (cells - width(&line)) / 2;
        indent(&mut line, offset);
        lines.push(line);
        if roomy {
            lines.push(Vec::new());
        }
    }
    let progress = progress(app);
    let warning = app.state["blocked"] == true
        || app.state["evidence_gaps"]
            .as_array()
            .is_some_and(|a| !a.is_empty());
    if h >= 8 {
        let mut context = row(&project(app), cells, Tone::Accent);
        if !progress.is_empty() {
            if width(&context) + display_width(&progress) + 3 <= cells {
                context.push(span(
                    format!("   {progress}"),
                    if warning { Tone::Warning } else { Tone::Quiet },
                ));
            } else {
                lines.push(context);
                context = row(
                    &progress,
                    cells,
                    if warning { Tone::Warning } else { Tone::Quiet },
                );
            }
        }
        lines.push(context);
        if h >= 14 {
            lines.push(Vec::new());
        }
    }
    let reserve = if h >= 12 { 3 } else { 0 };
    let available = h
        .saturating_sub(lines.len() + reserve)
        .max(1)
        .min(page.items.len());
    let start = viewport(page.selected, page.items.len(), available);
    for (i, item) in page.items.iter().enumerate().skip(start).take(available) {
        lines.push(action_row(item, i == page.selected, cells, true));
    }
    if reserve > 0 {
        lines.push(Vec::new());
        let item = &page.items[page.selected];
        let help = wrap(&item.detail, cells);
        for i in 0..2 {
            lines.push(row(
                help.get(i).map_or("", String::as_str),
                cells,
                if warning && page.selected == 0 {
                    Tone::Warning
                } else {
                    Tone::Quiet
                },
            ));
        }
    }
    center(lines, cells, w, h)
}

fn editor(value: &str, cursor: usize, cells: usize) -> String {
    let left = tail(&value[..cursor], cells.saturating_sub(1));
    let remaining = cells.saturating_sub(display_width(&left) + 1);
    format!("{left}▏{}", clip(&value[cursor..], remaining))
}

fn fields(form: &Form, cells: usize, h: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    let help = wrap(&form.help, cells);
    for line in help.iter().take(h.saturating_sub(2).min(3)) {
        rows.push(row(line, cells, Tone::Quiet));
    }
    if h > rows.len() + 2 {
        rows.push(Vec::new());
    }
    let room = h.saturating_sub(rows.len());
    let stacked = room >= 3
        && (cells < 64
            || form.fields.len() * 3 <= room
            || matches!(form.target, FormTarget::Directory));
    let stride = if stacked { 3 } else { 1 };
    let count = (room / stride).max(1);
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
        let label = format!(
            "{} {}{}",
            if active { '›' } else { ' ' },
            field.label,
            if field.required { "" } else { " (optional)" }
        );
        let mut r = row(
            &label,
            if stacked { cells } else { label_width - 1 },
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
                ("", "--surface") => "None",
                ("", _) if field.required => "Choose with Space",
                ("", _) => "Default",
                (value, _) => value,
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
        if stacked {
            rows.push(Vec::new());
        }
    }
    rows
}

pub(in crate::workflow::tui) fn split(page: &Page, size: (u16, u16)) -> bool {
    size.0 >= 96
        && !page.compact_details
        && !page.items.is_empty()
        && page.route != Some(Route::Home)
        && (!page.body.is_empty() || page.items.iter().any(|i| !i.detail.is_empty()))
}

fn pane_width(page: &Page, cells: usize) -> usize {
    if page.route == Some(Route::Map) {
        42
    } else {
        (cells * 2 / 5).min(56)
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
    usize::from(height.saturating_sub(6))
}

pub(in crate::workflow::tui) fn detail_limit(page: &Page, size: (u16, u16)) -> usize {
    let mut cells = usize::from(size.0.saturating_sub(4));
    if split(page, size) {
        cells -= pane_width(page, cells) + 4;
    }
    details(page, cells)
        .len()
        .saturating_sub(body_height(size.1))
}

fn line_tone(text: &str) -> Tone {
    if [
        "Blocked",
        "Blocker",
        "Evidence gap",
        "Missing",
        "Conflict",
        "Failed",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
    {
        Tone::Warning
    } else if text.starts_with("Current ") {
        Tone::Focus
    } else {
        Tone::Normal
    }
}

fn workflow(app: &App, w: usize) -> Vec<Row> {
    let page = app.current();
    let cells = w - 4;
    let h = body_height(app.size.1);
    let mut context = project(app);
    let progress = if let Some(sprint) = page
        .json
        .as_ref()
        .map(|v| &v["sprint"])
        .filter(|s| s.is_object())
    {
        let tasks = sprint["tasks"].as_array().map_or(&[][..], Vec::as_slice);
        let done = tasks.iter().filter(|t| t["status"] == "verified").count();
        let filled = (done * 10).checked_div(tasks.len()).unwrap_or_default();
        let meter = format!("{}{}", "━".repeat(filled), "┄".repeat(10 - filled));
        context = app.state["project_name"]
            .as_str()
            .unwrap_or("Project")
            .into();
        format!(
            "{} · {} · {}   {meter}  {done}/{} accepted",
            sprint["platform"].as_str().unwrap_or_default(),
            sprint["status"].as_str().unwrap_or_default(),
            sprint["phase"].as_str().unwrap_or_default(),
            tasks.len()
        )
    } else {
        progress(app)
    };
    if !progress.is_empty() {
        context.push_str("  ·  ");
        context.push_str(&progress);
    }
    if matches!(
        page.form.as_deref().map(|f| &f.target),
        Some(FormTarget::Directory)
    ) {
        context = format!(
            "Current: {}  ·  Root: {}",
            path_label(&app.cwd, cells / 3),
            path_label(&app.root, cells / 3)
        );
    } else if app.state["project_name"].is_null() {
        context = path_label(&app.cwd, cells);
    }
    let error = page.title.starts_with("Action failed") || page.title == "Unavailable";
    let unsaved = page
        .form
        .as_ref()
        .is_some_and(|f| f.edited && matches!(&f.target, FormTarget::Run(cmd) if cmd.mutation));
    let suffix = if unsaved { "  ·  Unsaved" } else { "" };
    let mut rows = vec![
        row(
            &format!("BINER  /  {}{suffix}", page.title),
            cells,
            if error { Tone::Error } else { Tone::Focus },
        ),
        row(&context, cells, Tone::Quiet),
        Vec::new(),
    ];
    if let Some(form) = &page.form {
        rows.extend(fields(form, cells, h));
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
        let preview = if !wide && map && h > page.items.len() + 2 {
            (h - page.items.len()).min(6)
        } else if !wide && h >= 5 {
            3
        } else {
            0
        };
        let start = viewport(page.selected, page.items.len(), h - preview);
        for y in 0..h - preview {
            let i = start + y;
            let mut r = page.items.get(i).map_or_else(Vec::new, |item| {
                action_row(item, i == page.selected, left, false)
            });
            if let Some(line) = lines.get(offset + y) {
                pad(&mut r, left + 4, Tone::Normal);
                r.push(span(line.clone(), line_tone(line)));
            }
            rows.push(r);
        }
        if preview > 0 {
            let item = &page.items[page.selected];
            rows.push(Vec::new());
            let text = if error || (page.route.is_none() && page.json.is_some()) {
                &page.body
            } else {
                &item.detail
            };
            for line in wrap(text, cells).iter().take(preview - 1) {
                rows.push(row(
                    line,
                    cells,
                    if item.action.is_none() || error {
                        Tone::Warning
                    } else {
                        Tone::Quiet
                    },
                ));
            }
        }
    }
    for r in &mut rows {
        indent(r, 2);
    }
    rows
}

fn dialog_size(size: (u16, u16)) -> (usize, usize, bool) {
    let border = size.0 >= 70 && size.1 >= 20;
    let cells = (usize::from(size.0).saturating_sub(if border { 10 } else { 4 })).min(70);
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
                &format!("All actions  /  {}", app.current().title),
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
                rows.push(action_row(&p.items[index], i == p.selected, cells, false));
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
                rows.push(row(
                    "No matches. Edit your search or press Esc.",
                    cells,
                    Tone::Warning,
                ));
            }
            if h >= 7 {
                rows.resize_with(count + 6, Vec::new);
            }
        }
        Overlay::Help { body, scroll } | Overlay::Confirm { body, scroll, .. } => {
            let title = match overlay {
                Overlay::Confirm { title, .. } => format!("Confirm  /  {title}"),
                _ => format!("Help  /  {}", app.current().title),
            };
            rows.push(row(&title, cells, Tone::Focus));
            rows.push(Vec::new());
            let lines = wrap(body, cells);
            let limit = lines.len().saturating_sub(h - 4);
            for line in lines.iter().skip((*scroll).min(limit)).take(h - 4) {
                rows.push(row(line, cells, Tone::Normal));
            }
            rows.push(Vec::new());
            if let Overlay::Confirm { apply, action, .. } = overlay {
                let label = if matches!(action, Action::Switch { .. }) {
                    "Switch"
                } else {
                    "Apply"
                };
                let mut r = Vec::new();
                for (active, text) in [(!*apply, "Cancel"), (*apply, label)] {
                    r.push(span(
                        format!("{} {text} ", if active { '›' } else { ' ' }),
                        if active { Tone::Edge } else { Tone::Normal },
                    ));
                }
                rows.push(r);
            } else if limit > 0 {
                rows.push(row(
                    &format!("Line {} of {}", (*scroll).min(limit) + 1, lines.len()),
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
                vec!["↑↓ Move", "Enter Select", "Esc Close"]
            } else {
                vec!["Esc Close", "↑↓ Move", "Backspace Edit"]
            }
        }
        Some(Overlay::Help { .. }) => vec!["Esc Close", "↑↓ Scroll", "PgUp/Dn Page"],
        Some(Overlay::Confirm { .. }) => {
            vec!["←→ Choose", "Enter Select", "Esc Cancel", "↑↓ Scroll"]
        }
        None if page.form.is_some() => {
            let f = page.form.as_ref().unwrap();
            let submit = match &f.target {
                FormTarget::Directory => "Enter Preview",
                FormTarget::RulesFilter | FormTarget::ReferenceFilter => "Enter Filter",
                FormTarget::Run(cmd) if cmd.mutation => "Enter Review",
                _ => "Enter Submit",
            };
            let mut keys = vec![submit, "Esc Cancel"];
            if !f.fields[f.selected].choices.is_empty() {
                keys.push("Space Choose");
            }
            if f.fields.len() > 1 {
                keys.push("Tab Field");
            }
            keys
        }
        None if page.compact_details || page.items.is_empty() => {
            let mut keys = vec!["Esc Back", "↑↓ Scroll"];
            if !page.items.is_empty() {
                keys.push("Tab Actions");
            }
            if page.copy.is_some() {
                keys.push("C Copy");
            }
            if page.json.is_some() {
                keys.push("J JSON");
            }
            if keys.len() < 5 {
                keys.push("? Help");
            }
            keys
        }
        None if page.route == Some(Route::Home) => {
            vec!["↑↓ Move", "Enter Open", "/ Search", "? Help", "Esc Exit"]
        }
        None => {
            let mut keys = vec!["Esc Back", "↑↓ Move"];
            if let Some(item) = page.items.get(page.selected) {
                match &item.action {
                    Some(Action::Run(c)) if c.mutation => keys.push("Enter Review"),
                    Some(Action::Run(_)) => keys.push("Enter Run"),
                    Some(_) => keys.push("Enter Open"),
                    None => (),
                }
            }
            keys.push("Tab Details");
            keys.push("? Help");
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

pub(super) fn frame(app: &App, status: Option<&str>, ascii: bool) -> Vec<Row> {
    let (w, h) = (usize::from(app.size.0), usize::from(app.size.1));
    if w == 0 || h == 0 {
        return Vec::new();
    }
    if w < 24 || h < 8 {
        let mut rows = vec![row("Esc Back  Resize terminal", w, Tone::Warning)];
        if h > 1 {
            rows.push(row("Use at least 24 x 8", w, Tone::Quiet));
        }
        return rows;
    }
    let available = h - 3;
    let mut rows = if let Some(overlay) = &app.overlay {
        dialog(app, overlay, w, available)
    } else if app.current().route == Some(Route::Home) && !app.current().compact_details {
        home(app, w, available, ascii)
    } else {
        workflow(app, w)
    };
    rows.resize_with(available, Vec::new);
    let message = status.unwrap_or(&app.message);
    if !message.is_empty() && app.overlay.is_none() {
        for line in wrap(message, w - 4).iter().take(2) {
            let mut r = row(
                line,
                w - 4,
                if status.is_some() {
                    Tone::Focus
                } else {
                    Tone::Warning
                },
            );
            indent(&mut r, 2);
            rows.push(r);
        }
    }
    rows.resize_with(h - 1, Vec::new);
    let dock = || {
        vec![
            span("  ".into(), Tone::Normal),
            span("▌ ".into(), Tone::Rail),
        ]
    };
    if message.is_empty() && app.overlay.is_none() && w >= 40 && h >= 12 {
        let mut info = dock();
        let version = format!("biner v{}  ·  ", env!("CARGO_PKG_VERSION"));
        let space = w.saturating_sub(7 + display_width(&version));
        info.push(span(version, Tone::Rail));
        info.push(span(path_label(&app.cwd, space), Tone::Hint));
        pad(&mut info, w - 2, Tone::Strip);
        rows[h - 2] = info;
    }
    let mut footer = dock();
    let keys = if w < 38 {
        if app.overlay.is_some() || app.current().form.is_some() {
            vec!["Esc Cancel", "Enter"]
        } else if app.current().route == Some(Route::Home) && !app.current().compact_details {
            vec!["Esc Exit", "Enter", "/ Find"]
        } else {
            vec!["Esc Back", "? Help"]
        }
    } else {
        hints(app)
    };
    for (i, key) in keys.iter().enumerate() {
        let gap = if i == 0 { "" } else { "   " };
        if width(&footer) + gap.len() + display_width(key) > w - 2 {
            continue;
        }
        let (shortcut, label) = key.split_once(' ').unwrap_or((key, ""));
        footer.push(span(format!("{gap}{shortcut}"), Tone::Strip));
        if !label.is_empty() {
            footer.push(span(format!(" {label}"), Tone::Hint));
        }
    }
    pad(&mut footer, w - 2, Tone::Strip);
    rows.push(footer);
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
