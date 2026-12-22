use super::*;
use crate::workflow::tui::{
    Action, Field, Form, FormTarget, Input, Invocation, Item, Overlay, Route,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};
use std::path::PathBuf;

fn fixture(state: Value) -> App {
    let mut app = App {
        cwd: PathBuf::from("/workspace/東京/folder"),
        root: PathBuf::from("/workspace/東京"),
        explicit: false,
        binary: PathBuf::new(),
        state,
        sprint_title: None,
        cancelled: Default::default(),
        branch: None,
        pages: Vec::new(),
        message: String::new(),
        overlay: None,
        size: (120, 36),
    };
    app.pages.push(app.page(Route::Home));
    app
}

fn empty() -> App {
    fixture(json!({"project_state":"empty", "action":"discover or initialize"}))
}

fn screen(app: &App, ascii: bool) -> String {
    let rows = frame(app, None, ascii).rows;
    assert!(rows.len() <= usize::from(app.size.1));
    let mut text = String::new();
    for row in rows {
        let line: String = row.into_iter().map(|s| s.text).collect();
        assert!(
            display_width(&line) <= usize::from(app.size.0),
            "{:?} {line:?}",
            app.size
        );
        assert!(!line.chars().any(char::is_control));
        text.push_str(&line);
        text.push('\n');
    }
    text
}

fn press(app: &mut App, key: KeyCode) -> Input {
    app.input(Event::Key(KeyEvent::new(key, KeyModifiers::NONE)))
}

fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        assert!(matches!(press(app, KeyCode::Char(ch)), Input::Redraw));
    }
}

#[test]
fn welcome_has_one_focus_and_adapts_to_terminal_cells() {
    let mut app = empty();
    let text = screen(&app, false);
    assert!(text.contains("◆ 01 Idea") && text.contains("08 Iterate"));
    assert!(text.contains("Workflow map") && text.contains("Sprints & iterations"));
    assert_eq!(text.matches(env!("CARGO_PKG_VERSION")).count(), 1);
    assert!(text.contains('█'));
    assert!(!text.contains("Resume sprint") && !text.contains("No platform"));
    for (w, h) in [
        (180, 50),
        (144, 24),
        (120, 36),
        (100, 30),
        (80, 24),
        (79, 24),
        (80, 23),
        (60, 18),
        (24, 8),
        (120, 36),
    ] {
        app.input(Event::Resize(w, h));
        let view = screen(&app, false);
        assert!(view.contains("› Start disc"));
        assert_eq!(view.matches('›').count(), 1);
        assert!(view.contains("L Learn"));
        if w >= 60 {
            assert!(view.contains("Explore an idea") && view.contains("? Help"));
        }
        if w >= 80 && h >= 24 {
            assert!(view.contains("Workflow map") && view.contains("Sprints & iterations"));
            assert!(view.contains("Learn · New to Biner?") && view.contains("WORKSPACE"));
            assert_eq!(view.matches('◆').count(), 1);
            assert_eq!(view.matches(env!("CARGO_PKG_VERSION")).count(), 1);
            assert!(view.contains(match w {
                144.. => "███████▄  ██████",
                120 => "███▄ ███ █▄  █",
                _ => "BINER CLI",
            }));
            let dock = view.lines().last().unwrap();
            assert!(dock.contains("L Learn") && dock.contains("Esc Exit"));
            assert_eq!(display_width(dock), usize::from(w));
            assert_eq!(dock.contains("biner v"), w >= 100);
        } else if w >= 79 {
            assert!(view.contains("[Idea]") && !view.contains("WORKFLOW"));
        }
    }
    press(&mut app, KeyCode::Down);
    let text = screen(&app, false);
    assert!(text.contains("› Start or adopt") && text.contains("Preview setup"));
    assert!(text.find("Start discovery") < text.find("› Start or adopt"));
    press(&mut app, KeyCode::Tab);
    let details = screen(&app, false);
    assert!(details.contains("Resolved root: /workspace/東京"));
    assert!(matches!(press(&mut app, KeyCode::Enter), Input::Redraw));
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Input::Act(Action::Open(Route::Setup))
    ));
    for (w, h) in [(0, 0), (0, 24), (80, 0), (10, 2), (23, 7), (100, 3)] {
        app.input(Event::Resize(w, h));
        let text = screen(&app, false);
        if w == 0 || h == 0 {
            assert!(text.is_empty());
        } else {
            assert!(text.contains("Esc"));
        }
        assert!(matches!(press(&mut app, KeyCode::Enter), Input::Stay));
    }
    app.input(Event::Resize(80, 24));
    assert!(screen(&app, false).contains("› Start or adopt"));
}

#[test]
fn rail_tracks_the_project_while_the_cursor_and_preview_move() {
    let mut app = fixture(json!({"project_state":"legacy"}));
    app.cwd = format!("/東京/{}/\x1b/終点", "e\u{301}東京".repeat(60)).into();
    for (w, h, rail, menu) in [(80, 24, 24, 47), (120, 36, 36, 75), (180, 50, 54, 76)] {
        app.input(Event::Resize(w, h));
        let view = screen(&app, false);
        assert!(view.contains("◆ 02 Setup") && view.contains("› Review existing project"));
        assert!(view.contains("Preview setup or adoption") && view.contains("終点"));
        let title = view
            .lines()
            .find(|s| s.contains("Existing project"))
            .unwrap();
        assert!(title.trim_end().ends_with("Not configured"));
        let frame = frame(&app, None, false);
        let body = frame.rain_height.unwrap();
        for line in &frame.rows[..body] {
            let divider = line.iter().position(|s| s.text == "│").unwrap();
            let panel = &line[..divider];
            assert_eq!(
                panel.iter().map(|s| display_width(&s.text)).sum::<usize>(),
                rail
            );
            assert!(panel.iter().all(|s| matches!(
                s.tone,
                Tone::Sidebar
                    | Tone::SidebarQuiet
                    | Tone::SidebarLogo
                    | Tone::SidebarShadow
                    | Tone::Stage
                    | Tone::StageNumber
            )));
        }
        let cells = |tone| {
            frame
                .rows
                .iter()
                .flatten()
                .filter(|s| s.tone == tone)
                .map(|s| display_width(&s.text))
                .sum::<usize>()
        };
        assert_eq!(cells(Tone::HomeSelected), menu);
        assert_eq!(cells(Tone::Stage) + cells(Tone::StageNumber), rail - 6);
        for line in &frame.rows[body..] {
            assert!(
                line.iter()
                    .all(|s| matches!(s.tone, Tone::Strip | Tone::Rail | Tone::Hint))
            );
            assert_eq!(
                line.iter().map(|s| display_width(&s.text)).sum::<usize>(),
                usize::from(w)
            );
        }
    }
    press(&mut app, KeyCode::Down);
    for (w, h) in [(180, 50), (60, 18), (80, 24)] {
        app.input(Event::Resize(w, h));
        let text = screen(&app, false);
        assert!(text.contains("› Start discovery") && text.contains("Explore an idea"));
        assert!(text.contains(if w >= 80 {
            "◆ 02 Setup"
        } else {
            "M  View the full workflow"
        }));
    }
    let text = screen(&app, true);
    assert!(text.contains("* 02 Setup") && text.contains("> Start discovery"));
}

#[test]
fn rail_keeps_messages_above_shortcuts_and_preserves_identity_and_warnings() {
    let mut app = fixture(json!({
        "project_state":"active", "project_name":"東京 · Lab", "platform":"web",
        "sprint_id":"mobile", "phase":"qa", "evidence_gaps":["Missing QA log"],
    }));
    app.size = (80, 24);
    app.message = "First warning\nSecond warning".into();
    let text = screen(&app, false);
    assert!(text.contains("東京 · Lab · web") && text.contains("Sprint mobile · QA"));
    assert!(text.contains("Evidence missing") && text.contains("Missing QA log"));
    assert!(!text.contains("biner v"));
    let mut bottom = text.lines().rev();
    assert!(bottom.next().unwrap().contains("L Learn"));
    assert!(bottom.next().unwrap().ends_with("Second warning"));
    assert!(bottom.next().unwrap().ends_with("First warning"));
    for status in ["Loading…", "Working…"] {
        let frame = frame(&app, Some(status), false);
        let mut spans = frame.rows.iter().flatten();
        assert!(
            spans
                .clone()
                .any(|s| s.text.contains("Evidence missing") && s.tone == Tone::Warning)
        );
        assert!(
            spans
                .clone()
                .any(|s| s.text == status && s.tone == Tone::Focus)
        );
        assert!(!spans.any(|s| s.text.contains("First warning")));
    }
}

#[test]
fn paint_covers_missing_rows_and_restores_the_workspace_after_selection() {
    let rows = [
        Vec::new(),
        row("東e\u{301}", 5, Tone::HomeSelected),
        row("A", 5, Tone::Normal),
    ];
    let mut out = Vec::new();
    let mono = Theme {
        depth: Depth::Mono,
        ascii: false,
    };
    paint_frame(&mut out, &rows, (5, 4), mono, None).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text, "\x1b[1;1H\x1b[2J\x1b[2;1H東e\u{301}\x1b[3;1HA");
    for size in [(0, 4), (4, 0)] {
        let mut out = Vec::new();
        paint_frame(
            &mut out,
            &rows,
            size,
            Theme {
                depth: Depth::Rgb,
                ascii: false,
            },
            None,
        )
        .unwrap();
        assert!(out.is_empty());
    }

    // Crossterm caches NO_COLOR process-wide. Isolate the byte checks from that cache.
    if std::env::var_os("NO_COLOR").is_some() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env_remove("NO_COLOR")
            .arg("paint_covers_missing_rows_and_restores_the_workspace_after_selection")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    for (depth, canvas, lime) in [
        (Depth::Rgb, "48;2;24;28;37", "48;2;213;249;106"),
        (Depth::Indexed, "48;5;234", "48;5;191"),
        (Depth::Ansi, "48;5;0", "48;5;11"),
    ] {
        let theme = Theme {
            depth,
            ascii: false,
        };
        let mut out = Vec::new();
        paint_frame(&mut out, &rows, (5, 4), theme, None).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with(&format!("\x1b[1;1H\x1b[{canvas}m     \x1b[2;1H")));
        assert!(text.contains(&format!("\x1b[{lime}m東e\u{301}\x1b[{canvas}m  \x1b[3;1H")));
        assert!(text.ends_with("A    \x1b[4;1H     \x1b[0m"));
        assert!(!text.contains("\x1b[49m") && !text.contains("\x1b[2J"));
    }
    check_rain_patches();
}

fn check_rain_patches() {
    use std::collections::BTreeMap;
    let theme = Theme {
        depth: Depth::Rgb,
        ascii: false,
    };
    for (size, columns) in [
        ((80, 24), &[1, 78][..]),
        ((140, 36), &[1, 138, 45, 133]),
        ((180, 50), &[1, 178, 57, 173, 75, 158]),
    ] {
        let mut app = empty();
        app.size = size;
        let frame = frame(&app, None, false);
        let height = frame.rain_height.unwrap();
        let paint = |rain: Option<&rain::Rain>| {
            let mut bytes = Vec::new();
            paint_frame(&mut bytes, &frame.rows, size, theme, rain).unwrap();
            let output = String::from_utf8(bytes).unwrap();
            let mut rows = BTreeMap::new();
            let mut y = 0;
            let mut bg = "";
            let mut fg = "";
            for code in output.split("\x1b[").skip(1) {
                let (params, rest) = code.split_at(code.find(['H', 'm']).unwrap());
                if rest.starts_with('H') {
                    let (row, x) = params.split_once(';').unwrap();
                    assert_eq!(x, "1", "partial row repaint");
                    y = row.parse::<usize>().unwrap() - 1;
                    assert!(rows.insert(y, Vec::new()).is_none());
                } else if params.starts_with("48;") {
                    bg = params;
                } else if params.starts_with("38;") {
                    fg = params;
                } else {
                    assert_eq!(params, "0");
                }
                for ch in rest[1..].chars() {
                    let line = rows.get_mut(&y).unwrap();
                    assert!(!bg.is_empty());
                    for _ in 0..ch.width().unwrap_or(0) {
                        line.push((ch, fg.to_owned(), bg.to_owned()));
                    }
                }
            }
            assert!(rows.values().all(|row| row.len() == usize::from(size.0)));
            rows
        };
        let base = paint(None);
        let mut visible = base.clone();
        let mut seen = std::collections::BTreeSet::new();
        for tick in 0..=2 * (height as u64 + 6) {
            let rain = rain::Rain::new(theme, size, height, tick.checked_sub(1), tick);
            let patch = paint(Some(&rain));
            if tick > 0 {
                assert!(patch.len() < height && !patch.contains_key(&height));
            }
            visible.extend(patch);
            for (&y, row) in &visible {
                for (x, (ch, fg, bg)) in row.iter().enumerate() {
                    let original = &base[&y][x];
                    assert_eq!(bg, &original.2, "lost background at {x},{y}");
                    if let Some((_, digit, _)) = rain.digits(y).find(|d| d.0 == x) {
                        assert!(columns.contains(&x) && (1..height - 1).contains(&y));
                        assert_eq!(original.0, ' ');
                        assert_eq!(*ch, digit);
                        assert_ne!(fg, &original.1);
                        seen.insert(x);
                    } else {
                        assert_eq!(*ch, original.0, "stale trail at {x},{y}");
                    }
                }
            }
        }
        assert!(columns.iter().all(|x| seen.contains(x)));
    }
}

#[test]
fn rain_is_limited_to_unobstructed_unicode_home() {
    let mut app = empty();
    let rgb = Theme {
        depth: Depth::Rgb,
        ascii: false,
    };
    let area = |app: &App, theme: Theme, status| {
        theme.rain_area(&frame(app, status, theme.ascii), app.size)
    };
    assert_eq!(area(&app, rgb, None), Some(((120, 36), 35)));
    assert_eq!(
        area(
            &app,
            Theme {
                depth: Depth::Indexed,
                ..rgb
            },
            None
        ),
        Some(((120, 36), 35))
    );
    assert_eq!(area(&app, Theme { ascii: true, ..rgb }, None), None);
    for depth in [Depth::Mono, Depth::Ansi] {
        assert_eq!(area(&app, Theme { depth, ..rgb }, None), None);
    }
    assert_eq!(area(&app, rgb, Some("Working…")), None);
    app.message = "Warning".into();
    assert_eq!(area(&app, rgb, None), None);
    app.message.clear();
    for key in [KeyCode::Char('/'), KeyCode::Char('?'), KeyCode::Tab] {
        press(&mut app, key);
        assert_eq!(area(&app, rgb, None), None);
        press(&mut app, KeyCode::Esc);
        assert!(area(&app, rgb, None).is_some());
    }
    app.input(Event::Resize(80, 23));
    assert_eq!(area(&app, rgb, None), None);
    app.input(Event::Resize(80, 24));
    assert_eq!(area(&app, rgb, None), Some(((80, 24), 22)));
    app.pages.push(app.page(Route::Map));
    assert_eq!(area(&app, rgb, None), None);
    let mut terminal = Terminal::new();
    terminal.rain_area = Some((app.size, 22));
    terminal.tick().unwrap();
    assert_eq!(terminal.tick, 0);
    terminal.leave().unwrap();
    assert!(terminal.rain_area.is_none());
}

#[test]
fn sprint_and_workflow_stay_put_across_menus_and_dialogs() {
    let mut app = fixture(json!({
        "project_state":"active", "sprint_id":"sprint-007", "phase":"development",
        "surfaces":[], "can_resume":true, "action":"begin brief"
    }));
    app.sprint_title = Some("Import orders".into());
    for size in [(80, 24), (120, 36), (168, 57)] {
        app.size = size;
        let sidebar = |view: &str| {
            view.lines()
                .take(usize::from(size.1) - 3)
                .map(|line| line.split_once('│').unwrap().0.to_owned())
                .collect::<Vec<_>>()
        };
        let home = screen(&app, false);
        assert!(home.contains("SPRINT 007") && home.contains("Import orders"));
        assert!(!home.contains("Sprint sprint-"));
        let rail = sidebar(&home);
        for route in [Route::Setup, Route::Learn, Route::Map] {
            app.pages.push(app.page(route.clone()));
            let menu = screen(&app, false);
            assert_eq!(sidebar(&menu), rail);
            if route == Route::Setup && size.0 >= 120 {
                let (y, line) = menu
                    .lines()
                    .enumerate()
                    .find(|(_, line)| line.contains("Project setup"))
                    .unwrap();
                assert!(y >= 3);
                assert!(line.split_once('│').unwrap().1.starts_with("    "));
            }
            for key in [KeyCode::Tab, KeyCode::Char('?'), KeyCode::Char('/')] {
                press(&mut app, key);
                assert_eq!(sidebar(&screen(&app, false)), rail);
                press(&mut app, KeyCode::Esc);
            }
            app.pages.pop();
        }
    }
    app.size = (80, 24);
    app.sprint_title = Some("東京の注文をまとめて処理するための画面を追加する".into());
    let view = screen(&app, false);
    assert!(view.contains("東京") && view.contains('…') && view.contains("07 Iterate"));
    app.state = json!({"project_state":"conflict","action":"select sprint"});
    let view = screen(&app, false);
    assert!(view.contains("Choose a sprint") && !view.contains("SPRINT 007"));
}

#[test]
fn recommendations_follow_the_resolver_instead_of_assuming_development() {
    for (state, label, route) in [
        (
            json!({"project_state":"legacy"}),
            "Review existing project",
            Route::Setup,
        ),
        (
            json!({"project_state":"empty","decision":"TEST"}),
            "validation prompts",
            Route::Prompts,
        ),
        (
            json!({"project_state":"empty","decision":"STOP"}),
            "STOP recorded",
            Route::Files,
        ),
        (
            json!({"project_state":"configured"}),
            "Plan a sprint",
            Route::Sprints,
        ),
        (
            json!({"project_state":"planned","sprint_id":"002"}),
            "Review planned",
            Route::Sprint("002".into()),
        ),
        (
            json!({"project_state":"active","can_resume":true,"sprint_id":"003","phase":"design","task_title":"Later work","action":"review design handoff"}),
            "Continue · review design handoff",
            Route::Sprint("003".into()),
        ),
        (
            json!({"project_state":"paused","can_resume":true,"sprint_id":"004"}),
            "Review paused",
            Route::Sprint("004".into()),
        ),
        (
            json!({"project_state":"conflict","blocked":true,"blockers":["Multiple paused sprints: A, B"]}),
            "A, B",
            Route::Sprints,
        ),
        (
            json!({"project_state":"blocked","blocked":true,"blockers":["Missing QA record"],"sprint_id":"005"}),
            "Missing QA record",
            Route::Sprint("005".into()),
        ),
        (
            json!({"project_state":"invalid","blocked":true,"blockers":["Repair docs/sprints/X/STATE.json"]}),
            "STATE.json",
            Route::Files,
        ),
        (
            json!({"project_state":"completed"}),
            "Plan the next iteration",
            Route::Sprints,
        ),
    ] {
        let mut app = fixture(state);
        assert!(screen(&app, false).contains(label), "{label}");
        assert!(
            matches!(press(&mut app, KeyCode::Enter),Input::Act(Action::Open(r)) if r == route)
        );
        app.pages.push(app.page(Route::Learn));
        assert!(screen(&app, false).contains(label), "{label}");
        assert!(
            matches!(press(&mut app, KeyCode::Enter),Input::Act(Action::Open(r)) if r == route)
        );
    }
}

#[test]
fn learn_keeps_the_selected_question_when_two_topics_open_discovery() {
    let mut app = empty();
    type_text(&mut app, "/tutorial");
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Input::Act(Action::Open(Route::Learn))
    ));
    app.pages.push(app.page(Route::Learn));
    press(&mut app, KeyCode::Down);
    let mut refreshed = app.page(Route::Learn);
    refreshed.restore(app.current());
    *app.current_mut() = refreshed;
    for size in [(120, 36), (80, 24), (42, 16), (24, 8)] {
        app.size = size;
        let text = screen(&app, false);
        assert!(text.contains("› How do I test"));
        if size.0 >= 80 {
            assert!(text.contains("Known problem") && text.contains("Press C"));
        }
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::End);
        assert!(screen(&app, true).contains("people."));
        press(&mut app, KeyCode::Esc);
    }
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Input::Act(Action::Open(Route::Discovery))
    ));
}

#[test]
fn map_distinguishes_visual_scope_pause_and_selection_from_progress() {
    let mut app = fixture(json!({
        "project_state":"paused", "sprint_id":"signup", "phase":"development",
        "can_resume":true, "surfaces":[], "progress":{"verified":1,"total":3}
    }));
    app.size = (80, 24);
    let home = screen(&app, false);
    assert!(home.contains("◆ 04 Build") && home.contains("1/3 accepted"));
    assert!(home.contains("07 Iterate") && home.contains("Paused"));
    assert!(!home.contains("Design"));
    app.pages.push(app.page(Route::Map));
    let map = screen(&app, false);
    assert!(
        map.lines()
            .any(|line| line.contains("Build & verify") && line.contains("Paused"))
    );
    assert!(
        map.lines()
            .any(|line| line.contains("Audit") && line.contains("Skipped"))
    );
    assert!(map.contains("Plan the next iteration") && map.contains("Close the sprint"));
    press(&mut app, KeyCode::End);
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Input::Act(Action::Open(Route::Sprints))
    ));
    assert_eq!(app.state["project_state"], "paused");
    for (phase, label) in [
        ("references", "Pin references"),
        ("design", "Design the direction"),
        ("prototype", "Try the prototype"),
        ("audit", "Audit the design"),
        ("qa", "Test the full sprint"),
        ("review", "Review the evidence"),
        ("release", "Plan a release"),
    ] {
        let mut app = fixture(
            json!({"project_state":"active","can_resume":true,"sprint_id":"visual","surfaces":["app-ui"],"phase":phase,"action":"review"}),
        );
        app.pages.push(app.page(Route::Map));
        for size in [(120, 36), (80, 24), (42, 16), (24, 8)] {
            app.size = size;
            let view = screen(&app, false);
            assert!(view.contains("Current"));
            if size.0 >= 80 {
                assert!(
                    view.lines()
                        .any(|line| line.contains(label) && line.contains("Current"))
                );
                assert!(!view.contains("Skipped"));
            }
        }
    }
}

#[test]
fn palette_and_help_keep_search_and_shortcuts_scoped() {
    let mut app = empty();
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "resume");
    assert!(screen(&app, false).contains("Only an eligible"));
    assert!(matches!(press(&mut app, KeyCode::Enter), Input::Stay));
    type_text(&mut app, " /? QW");
    assert!(screen(&app, false).contains("No matches"));
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app, false).contains("› All actions"));
    type_text(&mut app, "?");
    assert!(screen(&app, false).contains("Visual Standards"));
    assert!(matches!(press(&mut app, KeyCode::Char('Q')), Input::Stay));
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app, false).contains("› All actions"));
    type_text(&mut app, "/biner quality");
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Input::Act(Action::Open(Route::Standards))
    ));
    assert!(matches!(
        press(&mut app, KeyCode::Char('Q')),
        Input::Act(Action::Open(Route::Standards))
    ));
    let mut list = Page::new(
        "Rules Library",
        "",
        vec![
            Item::new(
                "Filter",
                "Filter rules",
                Action::Form(Form::new(
                    "Filter",
                    "",
                    vec![Field::text("Text", "", "test")],
                    FormTarget::RulesFilter,
                )),
            )
            .key('/'),
        ],
    );
    list.route = Some(Route::Rules(Vec::new()));
    app.pages.push(list);
    assert!(
        matches!(press(&mut app,KeyCode::Char('/')),Input::Act(Action::Form(f)) if matches!(f.target,FormTarget::RulesFilter))
    );
    app.input(Event::Key(KeyEvent::new(
        KeyCode::Char('k'),
        KeyModifiers::CONTROL,
    )));
    assert!(matches!(app.overlay, Some(Overlay::Palette(_))));
}

#[test]
fn guarded_actions_default_to_cancel_even_when_invoked_from_search() {
    let mut app = empty();
    let mut page = Page::new(
        "Sprint",
        "Details",
        vec![Item::new(
            "Pause this sprint",
            "Stop work",
            Action::Run(Invocation::write(&["sprint", "pause", "demo"])),
        )],
    );
    page.compact_details = true;
    app.pages.push(page);
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay.is_none());
    type_text(&mut app, "/sprint pause");
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, false).contains("› Cancel"));
    assert!(matches!(press(&mut app, KeyCode::Char('w')), Input::Stay));
    assert!(matches!(press(&mut app, KeyCode::Enter), Input::Redraw));
    assert!(app.overlay.is_none());
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Right);
    assert!(
        matches!(press(&mut app,KeyCode::Enter),Input::Act(Action::Run(cmd)) if cmd.args == ["sprint","pause","demo"])
    );
}

#[test]
fn resizing_keeps_unicode_input_and_selection_without_emitting_terminal_controls() {
    let mut app = empty();
    let items = (0..70)
        .map(|i| Item::new(format!("Folder {i}"), "Open", Action::Open(Route::Files)))
        .collect();
    app.pages.push(Page::new("Library", "Body", items));
    press(&mut app, KeyCode::End);
    let sizes = [(120, 36), (80, 24), (60, 18), (120, 36)];
    for (w, h) in sizes {
        app.input(Event::Resize(w, h));
        assert!(screen(&app, false).contains("› Folder 69"));
    }
    let mut page = Page::new("Directory", "", Vec::new());
    let initial = format!("/東京/\x1b]52;escaped/{}", "e\u{301}東京".repeat(50));
    page.form = Some(Form::new(
        "Directory",
        "Switch folder",
        vec![Field::text("Directory", "", &initial)],
        FormTarget::Directory,
    ));
    app.pages.push(page);
    type_text(&mut app, "/? hqw終");
    for (w, h) in sizes {
        app.input(Event::Resize(w, h));
        assert!(screen(&app, false).contains("終▏"));
    }
    assert!(
        matches!(press(&mut app,KeyCode::Enter),Input::Act(Action::ChangeDirectory(p)) if p==format!("{initial}/? hqw終"))
    );
    let mut app = empty();
    app.cwd = "/studio".into();
    let plain = screen(&app, true);
    assert!(plain.is_ascii() && plain.contains("> Start discovery"));
    assert!(plain.contains("BINER CLI") && !plain.contains('█'));
    let mut restored = Page::new(
        "Rules",
        "",
        vec![
            Item::new("Another", "", Action::Open(Route::Files)),
            Item::new("Enabled", "", Action::Open(Route::Rule("id".into(), true))),
        ],
    );
    let mut previous = Page::new(
        "Rules",
        "",
        vec![Item::new(
            "Disabled",
            "",
            Action::Open(Route::Rule("id".into(), false)),
        )],
    );
    previous.scroll = 7;
    restored.restore(&previous);
    assert_eq!((restored.selected, restored.scroll), (1, 7));
}
