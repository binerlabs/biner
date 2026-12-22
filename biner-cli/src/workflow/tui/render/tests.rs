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
    let rows = frame(app, None, ascii);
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
    assert!(text.contains("◆ Ide") && text.contains("Iterasi"));
    assert!(text.contains("BERANDA") && text.contains("LANGKAH BERIKUTNYA"));
    assert_eq!(text.matches(env!("CARGO_PKG_VERSION")).count(), 1);
    assert!(text.contains('█'));
    assert!(!text.contains("Lanjutkan sprint") && !text.contains("Semua sprint"));
    for (w, h) in [
        (180, 50),
        (144, 24),
        (120, 36),
        (100, 30),
        (80, 24),
        (79, 24),
        (80, 23),
        (60, 18),
        (42, 16),
        (24, 8),
        (120, 36),
    ] {
        app.input(Event::Resize(w, h));
        let view = screen(&app, false);
        assert!(view.contains("› Cari atau uji"), "{view}");
        assert_eq!(view.matches('›').count(), 1);
        assert!(view.contains("Enter"));
        if w >= 60 {
            assert!(
                view.contains("Pilih masalah") && view.contains("Tab Detail"),
                "{view}"
            );
        }
        if w >= 80 && h >= 24 {
            assert!(view.contains("Semua alat") && view.contains("Pilihan lain"));
            assert!(view.contains("L Panduan") && view.contains("ALUR"));
            assert_eq!(view.matches('◆').count(), 1);
            assert_eq!(view.matches(env!("CARGO_PKG_VERSION")).count(), 1);
            assert!(view.contains(match w {
                144.. => "███████▄  ██████",
                120 => "███▄ ███ █▄  █",
                _ => "BINER CLI",
            }));
            let dock = view.lines().last().unwrap();
            assert!(
                view.contains("M Peta") && view.contains("Esc Keluar"),
                "{view}"
            );
            assert_eq!(display_width(dock), usize::from(w));
        } else if w >= 42 {
            assert!(
                view.contains("Tahap: Ide") && !view.contains("ALUR"),
                "{view}"
            );
        }
    }
    press(&mut app, KeyCode::Down);
    let text = screen(&app, false);
    assert!(text.contains("› Siapkan proyek") && text.contains("Tinjau berkas"));
    assert!(text.find("Cari atau uji ide") < text.find("› Siapkan proyek"));
    press(&mut app, KeyCode::Tab);
    let details = screen(&app, false);
    assert!(details.contains("Akar proyek: /workspace/東京"));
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
            assert!(text.contains("Perbesar"), "{text}");
        }
        assert!(matches!(press(&mut app, KeyCode::Enter), Input::Stay));
    }
    app.input(Event::Resize(80, 24));
    assert!(screen(&app, false).contains("› Siapkan proyek"));
}

#[test]
fn rail_tracks_the_project_while_the_cursor_and_preview_move() {
    let mut app = fixture(json!({"project_state":"legacy"}));
    app.cwd = format!("/東京/{}/\x1b/終点", "e\u{301}東京".repeat(60)).into();
    for (w, h, rail, menu) in [(80, 24, 24, 47), (120, 36, 36, 75), (180, 50, 54, 76)] {
        app.input(Event::Resize(w, h));
        let view = screen(&app, false);
        assert!(
            view.contains("◆ Persiapan") && view.contains("› Tinjau proyek yang ada"),
            "{view}"
        );
        assert!(
            view.contains("Tinjau berkas") && view.contains("終点"),
            "{view}"
        );
        assert!(view.contains("Belum disiapkan"));
        let frame = frame(&app, None, false);
        let body = frame
            .iter()
            .position(|line| line.iter().any(|s| s.tone == Tone::Strip))
            .unwrap();
        for line in &frame[..body] {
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
            )));
        }
        let cells = |tone| {
            frame
                .iter()
                .flatten()
                .filter(|s| s.tone == tone)
                .map(|s| display_width(&s.text))
                .sum::<usize>()
        };
        assert_eq!(cells(Tone::HomeSelected), menu);
        assert_eq!(cells(Tone::Stage), rail - 6);
        for line in &frame[body..] {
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
        assert!(text.contains("› Cari atau uji ide") && text.contains("Pilih masalah"));
        assert!(text.contains(if w >= 80 {
            "◆ Persiapan"
        } else {
            "Tahap: Persiapan"
        }));
    }
    let text = screen(&app, true);
    assert!(text.contains("* Persiapan") && text.contains("> Cari atau uji ide"));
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
    assert!(
        text.contains("東京 · Lab · Web")
            && text.contains("SPRINT mobile")
            && text.contains("Pengujian"),
        "{text}"
    );
    assert!(
        text.contains("Bukti kurang") && text.contains("Missing QA log"),
        "{text}"
    );
    assert_eq!(text.matches("mobile").count(), 1);
    let mut bottom = text.lines().rev();
    assert!(bottom.next().unwrap().contains("L Panduan"));
    assert!(bottom.next().unwrap().ends_with("Second warning"));
    assert!(bottom.next().unwrap().ends_with("First warning"));
    for status in ["Memuat…", "Memproses…"] {
        let frame = frame(&app, Some(status), false);
        let mut spans = frame.iter().flatten();
        assert!(
            spans
                .clone()
                .any(|s| s.text.contains("Bukti kurang") && s.tone == Tone::Warning)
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
    paint_frame(&mut out, &rows, (5, 4), mono).unwrap();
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
        paint_frame(&mut out, &rows, (5, 4), theme).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with(&format!("\x1b[1;1H\x1b[{canvas}m     \x1b[2;1H")));
        assert!(text.contains(&format!("\x1b[{lime}m東e\u{301}\x1b[{canvas}m  \x1b[3;1H")));
        assert!(text.ends_with("A    \x1b[4;1H     \x1b[0m"));
        assert!(!text.contains("\x1b[49m") && !text.contains("\x1b[2J"));
    }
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
        assert!(home.contains("SPRINT sprint-007") && home.contains("Import orders"));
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
                    .find(|(_, line)| line.contains("Siapkan proyek"))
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
    assert!(view.contains("東京") && view.contains('…') && view.contains("Iterasi"));
    app.state = json!({"project_state":"conflict","action":"select sprint"});
    app.pages[0] = app.page(Route::Home);
    let view = screen(&app, false);
    assert!(view.contains("Pilih sprint") && !view.contains("SPRINT sprint-007"));
}

#[test]
fn recommendations_follow_the_resolver_instead_of_assuming_development() {
    use crate::workflow::tui::journey::group;
    let sprint = || Route::Sprint("signup".into());
    let mut cases = vec![
        (
            json!({"project_state":"empty"}),
            "Cari atau uji ide",
            Route::Discovery,
            "Ide",
        ),
        (
            json!({"project_state":"legacy"}),
            "Tinjau proyek yang ada",
            Route::Setup,
            "Persiapan",
        ),
        (
            json!({"project_state":"empty","invocation":"biner import --existing"}),
            "Tinjau proyek yang ada",
            Route::Setup,
            "Persiapan",
        ),
        (
            json!({"project_state":"legacy","decision":"STOP"}),
            "Lihat keputusan berhenti",
            Route::Files,
            "Ide",
        ),
        (
            json!({"project_state":"empty","decision":"TEST"}),
            "Uji ulang ide",
            Route::Prompts,
            "Ide",
        ),
        (
            json!({"project_state":"empty","decision":"BUILD"}),
            "Siapkan proyek",
            Route::Setup,
            "Persiapan",
        ),
        (
            json!({"project_state":"empty","task_kind":"setup"}),
            "Siapkan proyek",
            Route::Setup,
            "Persiapan",
        ),
        (
            json!({"project_state":"invalid","blocked":true,"blockers":["Repair STATE.json"],"invocation":"biner workspace recover --plan"}),
            "Periksa berkas proyek",
            Route::Files,
            "Persiapan",
        ),
        (
            json!({"project_state":"configured"}),
            "Rencanakan sprint pertama",
            Route::Sprints,
            "Rencana",
        ),
        (
            json!({"project_state":"planned","sprint_id":"signup"}),
            "Tinjau rencana sprint",
            sprint(),
            "Rencana",
        ),
        (
            json!({"project_state":"planned"}),
            "Pilih sprint",
            Route::Sprints,
            "Rencana",
        ),
        (
            json!({"project_state":"planned","action":"select sprint","blockers":["A or B"]}),
            "Pilih sprint",
            Route::Sprints,
            "Rencana",
        ),
        (
            json!({"project_state":"conflict","blocked":true,"blockers":["Multiple active sprints: A, B"]}),
            "Pilih sprint",
            Route::Sprints,
            "Rencana",
        ),
        (
            json!({"project_state":"paused","can_resume":true,"sprint_id":"signup","phase":"development"}),
            "Tinjau sprint yang dijeda",
            sprint(),
            "Pengerjaan",
        ),
        (
            json!({"project_state":"blocked","blocked":true,"sprint_id":"signup","phase":"qa"}),
            "Periksa hambatan",
            sprint(),
            "Pengujian",
        ),
        (
            json!({"project_state":"active","sprint_id":"signup","phase":"qa","can_resume":true,"blockers":["A","B"],"evidence_gaps":["C","D"]}),
            "Periksa hambatan",
            sprint(),
            "Pengujian",
        ),
        (
            json!({"project_state":"active","sprint_id":"signup","phase":"development","can_resume":true,"action":"begin brief","evidence_gaps":["Missing proof"]}),
            "Periksa bukti yang kurang",
            sprint(),
            "Pengerjaan",
        ),
        (
            json!({"project_state":"completed"}),
            "Rencanakan sprint lanjutan",
            Route::Sprints,
            "Iterasi",
        ),
        (
            json!({"project_state":"active","sprint_id":"signup","action":"begin brief","can_resume":false,"phase":"development"}),
            "Periksa sprint",
            sprint(),
            "Pengerjaan",
        ),
        (
            json!({"project_state":"unknown","sprint_id":"signup"}),
            "Periksa sprint",
            sprint(),
            "Rencana",
        ),
        (
            json!({"project_state":"unknown"}),
            "Periksa berkas proyek",
            Route::Files,
            "Rencana",
        ),
    ];
    for (phase, action, label, section) in [
        (
            "references",
            "select references",
            "Pilih referensi",
            "Desain",
        ),
        ("design", "review design handoff", "Tinjau desain", "Desain"),
        (
            "prototype",
            "review design handoff",
            "Tinjau desain",
            "Desain",
        ),
        ("audit", "review design handoff", "Tinjau desain", "Desain"),
        (
            "development",
            "begin brief",
            "Tinjau tugas berikutnya",
            "Pengerjaan",
        ),
        (
            "development",
            "implement current brief",
            "Lanjutkan tugas",
            "Pengerjaan",
        ),
        (
            "development",
            "accept evidence",
            "Tinjau hasil pengujian",
            "Pengerjaan",
        ),
        (
            "qa",
            "verify runtime and regression checks",
            "Uji seluruh sprint",
            "Pengujian",
        ),
        (
            "review",
            "review evidence or close without publishing",
            "Tinjau hasil sprint",
            "Peninjauan",
        ),
        (
            "release",
            "review release plan or hold",
            "Tinjau rencana rilis",
            "Peninjauan",
        ),
        (
            "development",
            "unrecognized action",
            "Periksa sprint",
            "Pengerjaan",
        ),
    ] {
        cases.push((json!({"project_state":"active","sprint_id":"signup","surfaces":["app-ui"],"can_resume":true,"action":action,"phase":phase,"task_title":"Preserve me"}),label,sprint(),section));
    }
    for (state, label, route, section) in cases {
        let mut app = fixture(state.clone());
        assert_eq!(app.current().items[0].label, label, "{state}");
        assert!(app.current().items.len() <= 4);
        assert!(screen(&app, false).contains(label), "{state}");
        assert_eq!(group(app.stage()), section);
        assert!(
            screen(&app, false).contains(&format!("◆ {section}")),
            "{state}"
        );
        for reason in ["blockers", "evidence_gaps"]
            .iter()
            .flat_map(|key| state[*key].as_array())
            .flatten()
        {
            assert!(app.current().body.contains(reason.as_str().unwrap()));
        }
        if state["project_state"] == "invalid" {
            let files = app.page(Route::Files);
            assert!(
                matches!(&files.items[0].action, Some(Action::Run(cmd)) if !cmd.mutation && cmd.args == ["workspace", "recover", "--plan"])
            );
        }
        assert!(
            matches!(press(&mut app, KeyCode::Enter),Input::Act(Action::Open(r)) if r == route)
        );
        app.pages.push(app.page(Route::Learn));
        assert!(
            app.current().items[0]
                .detail
                .starts_with(&format!("Enter: {label}\n"))
        );
        assert!(
            matches!(press(&mut app, KeyCode::Enter),Input::Act(Action::Open(r)) if r == route)
        );
        app.pages.push(app.page(Route::Map));
        let map = app.current();
        assert!(
            map.items[map.selected]
                .detail
                .starts_with(&format!("Tahap: {section}\n"))
        );
        assert!(
            map.items
                .iter()
                .all(|i| matches!(i.action, Some(Action::Open(_))))
        );
        assert_eq!(app.state, state);
    }
}

#[test]
fn initialization_and_planning_keep_translated_choices_out_of_commands() {
    let mut app = empty();
    let setup = app.page(Route::Setup);
    let Some(Action::Form(mut init)) = setup.items[setup.selected].action.clone() else {
        panic!()
    };
    init.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    let Action::Run(cmd) = init.enter().unwrap() else {
        panic!()
    };
    assert_eq!(cmd.args, ["init", "--plan", "--platform=mixed"]);
    assert!(!cmd.mutation);
    let mut page = Page::new("Inisialisasi proyek", "", vec![]);
    page.form = Some(init);
    app.pages.push(page);
    assert!(screen(&app, false).contains("Campuran"));
    app.pages.pop();
    let mut preferences = app.page(Route::Discovery);
    let Some(Action::Form(mut form)) = preferences
        .items
        .iter_mut()
        .find(|i| i.key == Some('e'))
        .unwrap()
        .action
        .take()
    else {
        panic!()
    };
    form.select(form.fields.len() - 1);
    form.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    let mut page = Page::new("Preferensi riset", "", vec![]);
    page.form = Some(form);
    app.pages.push(page);
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(&app.overlay, Some(Overlay::Confirm { body, apply: false, .. }) if body.contains("Platform: Campuran") && body.contains("--platform=mixed"))
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.current()
            .form
            .as_ref()
            .unwrap()
            .fields
            .last()
            .unwrap()
            .value,
        "mixed"
    );
    let existing = fixture(json!({"project_state":"legacy"})).page(Route::Setup);
    assert!(
        matches!(&existing.items[existing.selected].action, Some(Action::Run(cmd)) if cmd.args == ["import","--existing"] && !cmd.mutation)
    );
}

#[test]
fn receipts_preserve_raw_payloads_and_only_reopen_the_same_task() {
    use crate::workflow::tui::{Response, ResultView};
    let mut app = fixture(
        json!({"project_state":"active","sprint_id":"demo","phase":"development","task_id":"001","task_status":"doing"}),
    );
    let receipt = |value: Value| Response {
        success: true,
        status: String::new(),
        diagnostic: String::new(),
        value,
    };
    let prompt = json!({"prompt":"# Start discovery\nKeep mixed and verified.\n", "text":"raw"});
    let page = app.result_page(
        Invocation::read(&["discover"]).result(ResultView::Prompt),
        receipt(prompt.clone()),
        None,
    );
    assert_eq!(page.copy.as_deref(), prompt["prompt"].as_str());
    app.pages.push(page);
    let mut terminal = Terminal::new();
    app.apply(Action::Json, &mut terminal).unwrap();
    assert_eq!(
        app.current().body,
        serde_json::to_string_pretty(&prompt).unwrap()
    );
    let task = json!({"task":{"status":"doing","title":"Read a list","file":"001.md"},"phase":"development","failed":false});
    for (id, task_id, same) in [
        ("demo", "001", true),
        ("old", "001", false),
        ("demo", "002", false),
    ] {
        let page = app.result_page(
            Invocation::write(&["task", "start"]),
            receipt(task.clone()),
            Some((id.into(), task_id.into())),
        );
        assert_eq!(
            matches!(page.items[0].action, Some(Action::Open(Route::Task))),
            same
        );
        if !same {
            assert!(
                matches!(&page.items[0].action, Some(Action::Open(Route::Sprint(s))) if s == id)
            );
        }
    }
    let failed = json!({"failed":true,"sprint":{"id":"demo","status":"active","phase":"qa","qa":{"command":"check","exit_code":1,"evidence":"check.log","outcome":"regression"}}});
    let mut page = app.result_page(
        Invocation::write(&["sprint", "advance"]),
        receipt(failed.clone()),
        None,
    );
    assert!(page.failed);
    assert_eq!(page.json.as_ref(), Some(&failed));
    page.title = "Hasil".into();
    app.pages.push(page);
    assert!(
        frame(&app, None, false)
            .iter()
            .flatten()
            .any(|s| s.tone == Tone::Error && s.text.contains("Hasil"))
    );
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
        assert!(text.contains("› Bagaimana cara"));
        if size.0 >= 80 {
            assert!(text.contains("Sudah tahu masalahnya") && text.contains("lalu C"));
        }
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::End);
        assert!(screen(&app, true).contains("mereka."));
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
    assert!(home.contains("◆ Pengerjaan") && home.contains("1/3 tugas diterima"));
    assert!(home.contains("Iterasi") && home.contains("Dijeda"));
    assert!(!home.contains("Desain"));
    app.pages.push(app.page(Route::Map));
    let map = screen(&app, false);
    assert!(
        map.lines()
            .any(|line| line.contains("Kerjakan tugas") && line.contains("Dijeda"))
    );
    assert!(
        map.lines()
            .any(|line| line.contains("Periksa desain") && line.contains("Dilewati"))
    );
    assert!(map.contains("Rencanakan lanjutan") && map.contains("Tutup sprint"));
    press(&mut app, KeyCode::End);
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Input::Act(Action::Open(Route::Sprints))
    ));
    assert_eq!(app.state["project_state"], "paused");
    for (phase, label) in [
        ("references", "Pilih referensi"),
        ("design", "Tentukan desain"),
        ("prototype", "Coba prototipe"),
        ("audit", "Periksa desain"),
        ("qa", "Uji sprint"),
        ("review", "Tinjau hasil"),
        ("release", "Rencanakan rilis"),
    ] {
        let mut app = fixture(
            json!({"project_state":"active","can_resume":true,"sprint_id":"visual","surfaces":["app-ui"],"phase":phase,"action":"review"}),
        );
        app.pages.push(app.page(Route::Map));
        for size in [(120, 36), (80, 24), (42, 16), (24, 8)] {
            app.size = size;
            let view = screen(&app, false);
            assert!(view.contains("› ●"), "{view}");
            if size.0 >= 42 {
                assert!(view.contains("Kini"), "{view}");
            }
            if size.0 >= 80 {
                assert!(
                    view.lines()
                        .any(|line| line.contains(label) && line.contains("Kini"))
                );
                assert!(!view.contains("Dilewati"));
            }
        }
    }
}

#[test]
fn palette_and_help_keep_search_and_shortcuts_scoped() {
    let mut app = empty();
    for (search, route) in [
        ("/learn", Route::Learn),
        ("/panduan", Route::Learn),
        ("/refs", Route::References(vec![])),
        ("/sprint list", Route::Sprints),
        ("/peta", Route::Map),
        ("/omp", Route::Omp),
    ] {
        type_text(&mut app, search);
        assert!(
            matches!(press(&mut app,KeyCode::Enter),Input::Act(Action::Open(r)) if r == route),
            "{search}"
        );
    }
    type_text(&mut app, "/lanjut");
    assert!(matches!(press(&mut app, KeyCode::Enter), Input::Stay));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "resume");
    assert!(screen(&app, false).contains("Hanya sprint aktif"));
    assert!(matches!(press(&mut app, KeyCode::Enter), Input::Stay));
    type_text(&mut app, " /? QW");
    assert!(screen(&app, false).contains("Tidak ada hasil"));
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app, false).contains("› Semua alat"));
    type_text(&mut app, "?");
    assert!(screen(&app, false).contains("Standar visual"));
    assert!(matches!(press(&mut app, KeyCode::Char('Q')), Input::Stay));
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app, false).contains("› Semua alat"));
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
fn exact_sprint_confirmation_and_prompt_failures_do_not_turn_into_success() {
    use crate::workflow::tui::{Response, ResultView};
    let mut app = empty();
    let mut form = Form::new(
        "Pilih sprint",
        "",
        vec![Field::text("ID", "", "demo ")],
        FormTarget::ConfirmExact {
            id: "demo".into(),
            invocation: Invocation::write(&["sprint", "resume", "demo", "--resolve"]),
        },
    );
    assert!(form.enter().is_err());
    form.fields[0].value = "Demo".into();
    assert!(form.enter().is_err());
    form.fields[0].value = "demo".into();
    assert!(
        matches!(form.enter(),Ok(Action::Run(cmd)) if cmd.mutation && cmd.args == ["sprint", "resume", "demo", "--resolve"])
    );
    let failure = json!({"error":"Unresolved input", "missing_inputs":["scope"]});
    let response = Response {
        success: false,
        value: failure.clone(),
        status: "exit status: 1".into(),
        diagnostic: String::new(),
    };
    let page = app.result_page(
        Invocation::read(&["prompts", "implementation"]).result(ResultView::Prompt),
        response,
        None,
    );
    assert!(page.failed && page.copy.is_none());
    assert_eq!(page.json.as_ref(), Some(&failure));
    app.pages.push(page);
    assert!(
        frame(&app, None, false)
            .iter()
            .flatten()
            .any(|s| s.tone == Tone::Error)
    );
}

#[test]
fn warning_details_survive_selection_and_search_in_both_libraries() {
    let mut app = fixture(
        json!({"project_state":"active","phase":"development","sprint_id":"東京-1","task_id":"01","task_title":"注文".repeat(120),"project_name":"東京".repeat(100),"blockers":["first error","second error"],"evidence_gaps":["missing log"]}),
    );
    app.size = (80, 24);
    press(&mut app, KeyCode::End);
    let view = screen(&app, false);
    assert!(
        view.contains("Hambatan") && view.contains("› Semua alat"),
        "{view}"
    );
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::End);
    let view = screen(&app, false);
    assert!(
        view.contains("second error") && view.contains("missing log"),
        "{view}"
    );
    press(&mut app, KeyCode::Esc);
    for (route, target) in [
        (Route::Rules(vec![]), FormTarget::RulesFilter),
        (Route::References(vec![]), FormTarget::ReferenceFilter),
    ] {
        let mut page = Page::new(
            "Pustaka",
            "",
            vec![
                Item::new(
                    "Saring",
                    "",
                    Action::Form(Form::new(
                        "Saring",
                        "",
                        vec![Field::text("Kata", "", "")],
                        target,
                    )),
                )
                .key('/'),
            ],
        );
        page.route = Some(route);
        app.pages.push(page);
        let Input::Act(Action::Form(mut filter)) = press(&mut app, KeyCode::Char('/')) else {
            panic!()
        };
        for ch in "h?/oL".chars() {
            filter.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(filter.fields[0].value, "h?/oL");
        app.input(Event::Key(KeyEvent::new(
            KeyCode::Char('k'),
            KeyModifiers::CONTROL,
        )));
        assert!(matches!(app.overlay, Some(Overlay::Palette(_))));
        press(&mut app, KeyCode::Esc);
        app.pages.pop();
    }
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
    assert!(screen(&app, false).contains("› Batal"));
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
    assert!(plain.is_ascii() && plain.contains("> Cari atau uji ide"));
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
