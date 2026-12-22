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
    assert!(text.contains("[Idea]") && text.contains("Iterate"));
    assert!(text.contains("Workflow map") && text.contains("Sprints & iterations"));
    assert_eq!(text.matches(env!("CARGO_PKG_VERSION")).count(), 1);
    assert!(text.contains('█'));
    assert!(!text.contains("Resume sprint") && !text.contains("No platform"));
    for (w, h) in [(120, 36), (100, 30), (80, 24), (60, 18), (24, 8), (120, 36)] {
        app.input(Event::Resize(w, h));
        let view = screen(&app, false);
        assert!(view.contains("› Start disc"));
        assert_eq!(view.matches('›').count(), 1);
        if w >= 60 {
            assert!(view.contains("Explore an idea") && view.contains("? Help"));
        }
        if w >= 80 {
            assert!(view.contains("Workflow map") && view.contains("Sprints & iterations"));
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
    for (w, h) in [(0, 0), (10, 2), (23, 7), (100, 3)] {
        app.input(Event::Resize(w, h));
        let text = screen(&app, false);
        if w >= 10 {
            assert!(text.contains("Esc"));
        }
        assert!(matches!(press(&mut app, KeyCode::Enter), Input::Stay));
    }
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
    }
}

#[test]
fn map_distinguishes_visual_scope_pause_and_selection_from_progress() {
    let mut app = fixture(json!({
        "project_state":"paused", "sprint_id":"signup", "phase":"development",
        "can_resume":true, "surfaces":[], "progress":{"verified":1,"total":3}
    }));
    app.size = (80, 24);
    let home = screen(&app, false);
    assert!(home.contains("[Build]") && home.contains("1/3 accepted"));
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
