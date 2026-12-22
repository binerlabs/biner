//! Terminal workflow navigator. Project changes go through the same CLI as scripts.

mod copy;
mod journey;
mod navigation;
mod pages;
mod render;

use std::{
    fs,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crossterm::{
    cursor::{Hide, Show},
    event::{
        self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use serde_json::Value;

use copy::{choice_label, display_label, next_label};
use navigation::Overlay;
use render::Terminal;

type Result<T, E = String> = std::result::Result<T, E>;

pub(crate) fn run(project: Option<PathBuf>) -> u8 {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        eprintln!(
            "biner tui requires a terminal on stdin and stdout. Use biner next --json for automation."
        );
        return 2;
    }
    match session(project.as_deref()) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("biner tui: {error}");
            3
        }
    }
}

fn session(project: Option<&Path>) -> Result<()> {
    let physical = std::env::current_dir()
        .and_then(fs::canonicalize)
        .map_err(|error| format!("Periksa akses ke folder kerja. Detail teknis: {error}"))?;
    let root = super::resolve(project)
        .map_err(|error| format!("Periksa folder proyek. Detail teknis: {error}"))?;
    let cwd = if project.is_some() {
        root.clone()
    } else {
        physical
    };
    let mut app = App::new(cwd, root, project.is_some())?;
    #[cfg(unix)]
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        signal_hook::flag::register(signal, app.cancelled.clone()).map_err(|e| e.to_string())?;
    }
    let mut terminal = Terminal::new();
    app.gallery.native = terminal.supports_graphics();
    terminal.enter().map_err(|error| error.to_string())?;
    let mut last_branch_check = Instant::now();
    loop {
        app.poll_gallery();
        terminal
            .draw(&app, None)
            .map_err(|error| error.to_string())?;
        loop {
            if app.cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            if event::poll(Duration::from_millis(250)).map_err(|error| error.to_string())? {
                let input = event::read().map_err(|error| error.to_string())?;
                let response = match input {
                    Event::Mouse(mouse) => app.mouse(mouse, &terminal),
                    _ => app.input(input),
                };
                match response {
                    Input::Stay => continue,
                    Input::Redraw => break,
                    Input::Quit => return Ok(()),
                    Input::Act(action) => {
                        app.perform(action, &mut terminal);
                        if app.cancelled.load(Ordering::Relaxed) {
                            return Ok(());
                        }
                        break;
                    }
                }
            }
            if app.cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            if app.poll_gallery() {
                break;
            }
            // Some PTY controllers update TIOCGWINSZ without delivering SIGWINCH
            // to the foreground process. Reconcile on idle, never rebuild the page.
            if let Ok(size) = terminal::size()
                && size != app.size
            {
                app.size = size;
                break;
            }
            if last_branch_check.elapsed() >= Duration::from_millis(750) {
                last_branch_check = Instant::now();
                let marker = branch_head(&app.cwd);
                if marker != app.branch {
                    // Keep a form's typed values; its original revision is checked on submit.
                    app.message.clear();
                    app.refresh();
                    if app.message.is_empty() {
                        app.message = "Git HEAD berubah. Proyek dimuat ulang.".into();
                    }
                    break;
                }
            }
        }
    }
}

fn branch_head(cwd: &Path) -> Option<(PathBuf, String)> {
    for dir in cwd.ancestors() {
        let dot_git = dir.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else if dot_git.is_file() {
            let pointer = fs::read_to_string(dot_git).ok()?;
            dir.join(pointer.trim().strip_prefix("gitdir:")?.trim())
        } else {
            continue;
        };
        let head = git_dir.join("HEAD");
        return fs::read_to_string(&head).ok().map(|value| (head, value));
    }
    None
}

#[derive(Clone)]
enum Action {
    Palette,
    Switch { cwd: PathBuf, root: PathBuf },
    Open(Route),
    Form(Box<Form>),
    Run(Invocation),
    ChangeDirectory(String),
    Pick((String, String)),
    ToggleSurface(&'static str),
    File(PathBuf),
    Edit(PathBuf),
    Viewer(Vec<PathBuf>),
    Copy,
    Json,
    Refresh,
}

#[derive(Clone, PartialEq)]
enum Route {
    Home,
    Learn,
    Map,
    Files,
    Discovery,
    Research,
    Prompts,
    Setup,
    Sprints,
    Sprint(String),
    SprintTasks(String),
    SprintTask(String, String),
    Task,
    Rules(Vec<String>),
    Rule(String, bool),
    Presets,
    Omp,
    Gallery(Vec<String>),
    GalleryUse(String),
    GalleryReview,
    Scope(String, Vec<String>),
    References(Vec<String>),
    Reference(Value),
    Standards,
    Standard(String),
    Design,
}

#[derive(Clone)]
struct Invocation {
    args: Vec<String>,
    mutation: bool,
    revision: bool,
    external: External,
    result: ResultView,
    expected: Option<Guard>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum External {
    None,
    Viewer,
    Editor,
}

#[derive(Clone)]
enum ResultView {
    Plain,
    Prompt,
    Confirm {
        flag: &'static str,
        digest: Option<(&'static str, &'static str)>,
    },
    Imported,
    Study,
    PromptLibrary,
}

impl Invocation {
    fn read(args: &[&str]) -> Self {
        Self {
            args: args.iter().map(|arg| (*arg).into()).collect(),
            mutation: false,
            revision: false,
            external: External::None,
            result: ResultView::Plain,
            expected: None,
        }
    }

    fn write(args: &[&str]) -> Self {
        Self {
            mutation: true,
            revision: true,
            ..Self::read(args)
        }
    }

    fn result(mut self, result: ResultView) -> Self {
        self.result = result;
        self
    }

    fn external(mut self, external: External) -> Self {
        self.external = external;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Guard {
    root: PathBuf,
    revision: Option<String>,
    branch: Option<(PathBuf, String)>,
}

#[derive(Clone)]
struct Item {
    label: String,
    detail: String,
    key: Option<char>,
    badge: Option<&'static str>,
    aliases: &'static str,
    action: Option<Action>,
}

impl Item {
    fn new(label: impl Into<String>, detail: impl Into<String>, action: Action) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            key: None,
            badge: None,
            aliases: "",
            action: Some(action),
        }
    }

    fn disabled(label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            key: None,
            badge: None,
            aliases: "",
            action: None,
        }
    }

    fn key(mut self, key: char) -> Self {
        self.key = Some(key);
        self
    }
}

const TOPICS: [&str; 6] = [
    "Kesehatan & kebugaran",
    "Produktivitas",
    "Keuangan",
    "Pendidikan",
    "Gaya hidup",
    "Bisnis & pekerjaan",
];

#[derive(Clone, Default)]
struct Topics {
    cursor: usize,
    checked: [bool; TOPICS.len()],
}

#[derive(Clone)]
struct Field {
    label: String,
    flag: &'static str,
    value: String,
    input_key: Option<String>,
    emit_empty: bool,
    required: bool,
    choices: &'static [&'static str],
    topics: Option<Topics>,
    task_control: Option<TaskControl>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TaskControl {
    AddTask,
    RemoveTask,
    AddCriterion,
}

impl Field {
    fn text(label: impl Into<String>, flag: &'static str, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            flag,
            value: value.into(),
            input_key: None,
            emit_empty: false,
            required: true,
            choices: &[],
            topics: None,
            task_control: None,
        }
    }

    fn topics() -> Self {
        Self {
            topics: Some(Topics::default()),
            ..Self::text("Bidang apa yang menarik buat kamu?", "--idea", "").optional()
        }
    }

    fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    fn choice(mut self, choices: &'static [&'static str]) -> Self {
        self.choices = choices;
        self
    }
}

#[derive(Clone)]
struct Form {
    title: String,
    help: String,
    fields: Vec<Field>,
    selected: usize,
    cursor: usize,
    edited: bool,
    target: FormTarget,
    expected: Option<Guard>,
}

#[derive(Clone)]
enum FormTarget {
    Search,
    Discovery(Invocation),
    Run(Invocation),
    Directory,
    RulesFilter,
    ReferenceFilter,
    GalleryFilter,
    ConfirmExact { id: String, invocation: Invocation },
}

impl Form {
    fn new(
        title: impl Into<String>,
        help: impl Into<String>,
        fields: Vec<Field>,
        target: FormTarget,
    ) -> Box<Self> {
        let cursor = fields.first().map_or(0, |field| field.value.len());
        Box::new(Self {
            title: title.into(),
            help: help.into(),
            fields,
            selected: 0,
            cursor,
            edited: false,
            target,
            expected: None,
        })
    }

    fn command(
        title: impl Into<String>,
        help: impl Into<String>,
        fields: Vec<Field>,
        invocation: Invocation,
    ) -> Action {
        Action::Form(Self::new(title, help, fields, FormTarget::Run(invocation)))
    }

    fn discovery(&self) -> bool {
        matches!(self.target, FormTarget::Discovery(_))
    }

    fn toggle_topic(&mut self, index: usize) {
        let field = &mut self.fields[self.selected];
        let Some(topics) = &mut field.topics else {
            return;
        };
        topics.cursor = index;
        topics.checked[index] = !topics.checked[index];
        field.value.clear();
        for (name, checked) in TOPICS.iter().zip(topics.checked) {
            if checked {
                if field.value.is_empty() {
                    field.value.push_str("Bidang yang diminati: ");
                } else {
                    field.value.push_str(", ");
                }
                field.value.push_str(name);
            }
        }
        self.edited = true;
    }

    fn select(&mut self, selected: usize) {
        self.selected = selected;
        self.cursor = self.fields[selected].value.len();
    }

    fn enter(&self) -> Result<Action> {
        if let FormTarget::ConfirmExact { id, invocation } = &self.target {
            if self.fields[0].value != *id {
                return Err("ID tidak cocok. Tidak ada perubahan.".into());
            }
            let mut invocation = invocation.clone();
            invocation.expected.clone_from(&self.expected);
            return Ok(Action::Run(invocation));
        }
        let mut args = Vec::new();
        for field in &self.fields {
            if field.task_control.is_some() || field.flag == "--reset-brief" {
                continue;
            }
            let value = field.value.trim();
            if value.is_empty() {
                if field.required {
                    return Err(format!("{} wajib diisi.", field.label));
                }
                if !field.emit_empty {
                    continue;
                }
            }
            if !field.flag.is_empty() {
                // Use '=' so a literal leading hyphen is not parsed as another flag.
                args.push(if let Some(key) = &field.input_key {
                    format!("{}={key}={value}", field.flag)
                } else {
                    format!("{}={value}", field.flag)
                });
            } else {
                if value.starts_with('-') && !matches!(self.target, FormTarget::Directory) {
                    return Err(format!(
                        "{} tidak boleh diawali tanda hubung. Untuk berkas, awali dengan ./",
                        field.label
                    ));
                }
                args.push(value.into());
            }
        }
        match &self.target {
            FormTarget::Run(invocation) | FormTarget::Discovery(invocation) => {
                self.complete_task_args(invocation, &mut args)?;
                let mut invocation = invocation.clone();
                invocation.args.extend(args);
                invocation.expected.clone_from(&self.expected);
                Ok(Action::Run(invocation))
            }
            FormTarget::Directory => Ok(Action::ChangeDirectory(args.remove(0))),
            FormTarget::RulesFilter => Ok(Action::Open(Route::Rules(args))),
            FormTarget::ReferenceFilter => Ok(Action::Open(Route::References(args))),
            FormTarget::GalleryFilter => Ok(Action::Open(Route::Gallery(args))),
            FormTarget::ConfirmExact { .. } => unreachable!("handled before parsing fields"),
            FormTarget::Search => unreachable!("palette handles search selection"),
        }
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        if let Some(topics) = &mut self.fields[self.selected].topics {
            let index = topics.cursor;
            match key.code {
                KeyCode::Up => topics.cursor = index.saturating_sub(1),
                KeyCode::Down => topics.cursor = (index + 1).min(TOPICS.len() - 1),
                KeyCode::Char(' ') => self.toggle_topic(index),
                KeyCode::Tab => self.select(1),
                _ => return false,
            }
            return true;
        }
        if self.discovery() {
            match key.code {
                KeyCode::Up | KeyCode::BackTab => {
                    self.select(self.selected.saturating_sub(1));
                    return true;
                }
                KeyCode::Down | KeyCode::Tab => {
                    self.select((self.selected + 1).min(self.fields.len() - 1));
                    return true;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Up | KeyCode::BackTab => {
                self.select((self.selected + self.fields.len() - 1) % self.fields.len())
            }
            KeyCode::Down | KeyCode::Tab => self.select((self.selected + 1) % self.fields.len()),
            _ => {
                let field = &mut self.fields[self.selected];
                if field.task_control.is_some() {
                    return false;
                }
                if !field.choices.is_empty() {
                    let index = field
                        .choices
                        .iter()
                        .position(|value| *value == field.value)
                        .unwrap_or(0);
                    let next = match key.code {
                        KeyCode::Left => (index + field.choices.len() - 1) % field.choices.len(),
                        KeyCode::Right | KeyCode::Char(' ') => (index + 1) % field.choices.len(),
                        _ => return false,
                    };
                    field.value = field.choices[next].into();
                    self.edited = true;
                    self.cursor = field.value.len();
                    return true;
                }
                let value = &mut field.value;
                let before = || {
                    value[..self.cursor]
                        .char_indices()
                        .next_back()
                        .map_or(0, |(offset, _)| offset)
                };
                let after = || {
                    self.cursor
                        + value[self.cursor..]
                            .chars()
                            .next()
                            .map_or(0, char::len_utf8)
                };
                match key.code {
                    KeyCode::Left => self.cursor = before(),
                    KeyCode::Right => self.cursor = after(),
                    KeyCode::Home => self.cursor = 0,
                    KeyCode::End => self.cursor = value.len(),
                    KeyCode::Backspace => {
                        let prev = before();
                        self.edited |= prev != self.cursor;
                        value.drain(prev..self.cursor);
                        self.cursor = prev;
                    }
                    KeyCode::Delete => {
                        let next = after();
                        self.edited |= self.cursor != next;
                        value.drain(self.cursor..next);
                    }
                    KeyCode::Char(ch)
                        if !ch.is_control()
                            && !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        value.insert(self.cursor, ch);
                        self.edited = true;
                        self.cursor += ch.len_utf8();
                    }
                    _ => return false,
                }
            }
        }
        true
    }
}

struct Page {
    title: String,
    failed: bool,
    body: String,
    items: Vec<Item>,
    more: Vec<Item>,
    selected: usize,
    scroll: usize,
    compact_details: bool,
    route: Option<Route>,
    copy: Option<String>,
    json: Option<Value>,
    form: Option<Box<Form>>,
    guard: Option<Guard>,
}

impl Page {
    fn new(title: impl Into<String>, body: impl Into<String>, items: Vec<Item>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            failed: false,
            items,
            more: Vec::new(),
            selected: 0,
            scroll: 0,
            compact_details: false,
            route: None,
            copy: None,
            json: None,
            form: None,
            guard: None,
        }
    }

    fn restore(&mut self, previous: &Page) {
        let Some(old) = previous.items.get(previous.selected) else {
            self.scroll = previous.scroll;
            return;
        };
        let same = |item: &Item| match (&old.action, &item.action) {
            _ if matches!(self.route, Some(Route::Map | Route::Learn)) => old.label == item.label,
            (Some(Action::Open(Route::Rule(a, _))), Some(Action::Open(Route::Rule(b, _)))) => {
                a == b
            }
            (Some(Action::Open(a)), Some(Action::Open(b))) => a == b,
            _ => old.label == item.label && old.action.is_some() == item.action.is_some(),
        };
        if let Some(index) = self.items.iter().position(same) {
            self.selected = index;
            self.scroll = previous.scroll;
            self.compact_details = previous.compact_details;
        } else if let Some(index) = self.items.iter().position(|item| item.action.is_some()) {
            self.selected = index;
        }
    }

    fn welcome(&self) -> bool {
        self.route == Some(Route::Home)
            && matches!(
                self.items.first().and_then(|i| i.action.as_ref()),
                Some(Action::Form(_))
            )
    }

    fn research_prompt(&self) -> bool {
        self.copy.is_some() && self.json.as_ref().is_some_and(|v| v["mode"].is_string())
    }

    // A document is the destination itself, not a preview opened with Tab.
    fn reading_document(&self) -> bool {
        self.compact_details
            && matches!(
                self.route,
                None | Some(Route::Omp | Route::Standard(_) | Route::Rule(_, _))
            )
    }
}

fn sprint_title(root: &Path, state: &Value) -> Option<String> {
    if state["project_state"] == "invalid" {
        return None;
    }
    let id = state["sprint_id"].as_str()?;
    let spec = super::read(root, &format!("docs/sprints/{id}/SPEC.md")).ok()?;
    let mut lines = spec.lines().map(str::trim).filter(|line| !line.is_empty());
    let mut heading = None;
    while let Some(line) = lines.next() {
        if line.eq_ignore_ascii_case("## Goal") {
            if let Some(goal) = lines.next().filter(|line| !line.starts_with("## ")) {
                return Some(goal.to_owned());
            }
            break;
        }
        if heading.is_none() {
            heading = line.strip_prefix("# ").map(str::trim);
        }
    }
    // Migrated specs can carry a title instead of Biner's generated goal section.
    heading
        .filter(|title| *title != id && !title.starts_with(&format!("{id} · ")))
        .map(str::to_owned)
}

struct App {
    cwd: PathBuf,
    root: PathBuf,
    explicit: bool,
    binary: PathBuf,
    state: Value,
    sprint_title: Option<String>,
    gallery: pages::Gallery,
    branch: Option<(PathBuf, String)>,
    pages: Vec<Page>,
    overlay: Option<Overlay>,
    message: String,
    size: (u16, u16),
    cancelled: Arc<AtomicBool>,
}

#[derive(PartialEq, Eq, Debug)]
enum Direction {
    Back,
    Home,
}

enum Input {
    Stay,
    Redraw,
    Quit,
    Act(Action),
}

impl App {
    fn new(cwd: PathBuf, root: PathBuf, explicit: bool) -> Result<Self> {
        let binary = std::env::current_exe()
            .map_err(|error| format!("Periksa lokasi program Biner. Detail teknis: {error}"))?;
        let state = super::next(&root);
        let sprint_title = sprint_title(&root, &state);
        let branch = branch_head(&cwd);
        let mut app = Self {
            cwd,
            root,
            explicit,
            binary,
            state,
            sprint_title,
            gallery: Default::default(),
            branch,
            pages: Vec::new(),
            overlay: None,
            message: String::new(),
            size: terminal::size().unwrap_or((80, 24)),
            cancelled: Arc::default(),
        };
        app.pages.push(app.page(Route::Home));
        Ok(app)
    }

    fn current(&self) -> &Page {
        self.pages
            .last()
            .expect("Home is always on the navigation stack")
    }
    fn current_mut(&mut self) -> &mut Page {
        self.pages
            .last_mut()
            .expect("Home is always on the navigation stack")
    }

    fn guard(&self) -> Guard {
        Guard {
            root: self.root.clone(),
            revision: self.state["revision"].as_str().map(str::to_owned),
            branch: self.branch.clone(),
        }
    }

    fn reload(&mut self) -> Result<()> {
        let root = if self.explicit {
            super::resolve(Some(&self.cwd))?
        } else {
            super::locate(&self.cwd)?
        };
        let state = super::next(&root);
        let branch = branch_head(&self.cwd);
        let changed = self.root != root || self.branch != branch || self.state != state;
        if changed {
            self.overlay = None;
            if self.root != root
                || self.branch != branch
                || self.state["sprint_id"] != state["sprint_id"]
                || self.state["surfaces"] != state["surfaces"]
                || self.state["phase"] != state["phase"]
            {
                self.gallery.picks.clear();
            }
            self.sprint_title = sprint_title(&root, &state);
        }
        self.state = state;
        self.root = root;
        self.branch = branch;
        let mut home = self.page(Route::Home);
        if !changed && home.welcome() == self.pages[0].welcome() {
            home.restore(&self.pages[0]);
        }
        self.pages[0] = home;
        Ok(())
    }

    fn navigate(&mut self, direction: Direction) -> Input {
        if self.pages.len() == 1 && direction == Direction::Back {
            return Input::Quit;
        }
        self.message.clear();
        let from_guide = matches!(self.current().route, Some(Route::Map | Route::Learn));
        match direction {
            Direction::Back => {
                self.pages.pop();
            }
            Direction::Home => self.pages.truncate(1),
        }
        if !from_guide {
            self.refresh();
        }
        Input::Redraw
    }

    fn refresh(&mut self) {
        if let Err(error) = self.reload() {
            self.message = format!("Gagal memuat ulang proyek. Detail teknis: {error}");
            return;
        }
        if self.pages.len() > 1
            && let Some(route) = self.current().route.clone()
        {
            let mut page = self.page(route);
            page.restore(self.current());
            *self.current_mut() = page;
        }
    }

    fn mouse(&mut self, event: MouseEvent, terminal: &Terminal) -> Input {
        let key = match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(index) = terminal.hit(event.column, event.row) else {
                    return Input::Stay;
                };
                if let Some(Overlay::Palette(p)) = &mut self.overlay {
                    p.selected = index;
                } else if let Some(form) = &mut self.current_mut().form {
                    form.toggle_topic(index);
                    return Input::Redraw;
                } else {
                    let page = self.current_mut();
                    page.selected = index;
                    page.scroll = 0;
                }
                KeyCode::Enter
            }
            MouseEventKind::ScrollUp => KeyCode::Up,
            MouseEventKind::ScrollDown => KeyCode::Down,
            _ => return Input::Stay,
        };
        self.key(KeyEvent::new(key, KeyModifiers::NONE))
    }

    fn input(&mut self, event: Event) -> Input {
        match event {
            Event::Resize(width, height) => {
                self.size = (width, height);
                Input::Redraw
            }
            Event::FocusGained => {
                self.refresh();
                Input::Redraw
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            _ => Input::Stay,
        }
    }

    fn key(&mut self, key: KeyEvent) -> Input {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return Input::Quit;
        }
        if (self.size.0 < 24 || self.size.1 < 8) && key.code != KeyCode::Esc {
            return Input::Stay;
        }
        if self.overlay.is_some() {
            return self.overlay_key(key);
        }
        if self.gallery.fullscreen {
            match key.code {
                KeyCode::Esc | KeyCode::Char('p' | 'P') => self.gallery.fullscreen = false,
                KeyCode::Up | KeyCode::Down => {
                    let page = self.current_mut();
                    let next = if key.code == KeyCode::Up {
                        page.selected.saturating_sub(1)
                    } else {
                        page.selected + 1
                    };
                    if matches!(
                        page.items.get(next).and_then(|item| item.action.as_ref()),
                        Some(Action::Open(Route::GalleryUse(_)))
                    ) {
                        page.selected = next;
                    }
                }
                KeyCode::Char('r') if ctrl => self.gallery.refresh(),
                _ => return Input::Stay,
            }
            return Input::Redraw;
        }
        if matches!(key.code, KeyCode::Char('p' | 'P'))
            && !ctrl
            && !key.modifiers.contains(KeyModifiers::ALT)
            && !self.current().compact_details
            && self.current().preview_id().is_some()
        {
            self.gallery.fullscreen = true;
            self.message.clear();
            return Input::Redraw;
        }
        if key.code == KeyCode::Esc {
            if let Some(form) = &mut self.current_mut().form
                && form.discovery()
                && form.selected > 0
            {
                form.select(if form.selected > 1 { 1 } else { 0 });
                self.message.clear();
                return Input::Redraw;
            }
            if self.current().compact_details
                && !self.current().reading_document()
                && !self.current().items.is_empty()
            {
                self.current_mut().compact_details = false;
                return Input::Redraw;
            }
            return self.navigate(Direction::Back);
        }
        self.message.clear();
        if let Some(form) = self.current_mut().form.as_mut() {
            if matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))
                && let Some(result) = form.activate_task_control()
            {
                if let Err(error) = result {
                    self.message = error;
                }
                return Input::Redraw;
            }
            let discovery = form.discovery();
            if discovery && key.code == KeyCode::Enter && form.selected == 0 {
                form.select(1);
                return Input::Redraw;
            }
            return if key.code == KeyCode::Enter
                || (discovery && ctrl && key.code == KeyCode::Char('g'))
            {
                match form.enter() {
                    Ok(action) => self.invoke(action, self.current().title.clone()),
                    Err(error) => {
                        if let Some(index) = form.fields.iter().position(|f| {
                            f.task_control.is_none() && f.required && f.value.trim().is_empty()
                        }) {
                            form.select(index);
                        }
                        self.message = error;
                        Input::Redraw
                    }
                }
            } else if form.key(key) {
                Input::Redraw
            } else {
                Input::Stay
            };
        }
        if let KeyCode::Char(ch) = key.code
            && ch != ' '
            && !key.modifiers.contains(KeyModifiers::ALT)
        {
            return self.shortcut(ch, ctrl);
        }
        let size = self.size;
        let scroll_by = usize::from(size.1.saturating_sub(8)).max(1);
        let page = self.current_mut();
        let is_detail = page.items.is_empty() || page.compact_details;
        match key.code {
            KeyCode::Up | KeyCode::Down if !is_detail => {
                page.selected = if key.code == KeyCode::Up {
                    page.selected.saturating_sub(1)
                } else {
                    (page.selected + 1).min(page.items.len() - 1)
                };
                page.scroll = 0;
            }
            KeyCode::Up if is_detail => page.scroll = page.scroll.saturating_sub(1),
            KeyCode::Down if is_detail => {
                page.scroll = (page.scroll + 1).min(render::detail_limit(page, size))
            }
            KeyCode::PageUp | KeyCode::PageDown if !is_detail && !render::split(page, size) => {
                page.selected = if key.code == KeyCode::PageUp {
                    page.selected.saturating_sub(scroll_by)
                } else {
                    (page.selected + scroll_by).min(page.items.len() - 1)
                };
            }
            KeyCode::PageUp => page.scroll = page.scroll.saturating_sub(scroll_by),
            KeyCode::PageDown => {
                page.scroll = (page.scroll + scroll_by).min(render::detail_limit(page, size))
            }
            KeyCode::Home => {
                if !is_detail {
                    page.selected = 0;
                }
                page.scroll = 0;
            }
            KeyCode::End => {
                if is_detail {
                    page.scroll = render::detail_limit(page, size);
                } else {
                    page.selected = page.items.len() - 1;
                    page.scroll = 0;
                }
            }
            KeyCode::Tab if !page.items.is_empty() => {
                page.compact_details = !page.compact_details;
                page.scroll = 0;
            }
            KeyCode::Enter if page.compact_details && !page.items.is_empty() => {
                page.compact_details = false;
                page.scroll = 0;
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(item) = page.items.get(page.selected) {
                    if key.code == KeyCode::Char(' ') && item.key != Some(' ') {
                        return Input::Stay;
                    }
                    let item = item.clone();
                    return self.select_item(item);
                }
            }
            _ => return Input::Stay,
        }
        Input::Redraw
    }

    fn directory_form(&self) -> Action {
        Action::Form(Form::new(
            "Ganti folder",
            "Enter menampilkan folder dan akar proyek. Jalur relatif dimulai dari folder saat ini.",
            vec![Field::text("Folder", "", self.cwd.to_string_lossy())],
            FormTarget::Directory,
        ))
    }

    fn perform(&mut self, action: Action, terminal: &mut Terminal) {
        if let Err(error) = self.apply(action, terminal) {
            self.message = error;
        }
        if let Ok(size) = terminal::size() {
            self.size = size;
        }
    }

    fn apply(&mut self, action: Action, terminal: &mut Terminal) -> Result<()> {
        match action {
            Action::Palette => self.open_palette(),
            Action::Open(Route::Home) => {
                self.navigate(Direction::Home);
            }
            Action::Open(route @ (Route::Map | Route::Learn))
                if self.current().route.as_ref() == Some(&route) =>
            {
                self.navigate(Direction::Back);
            }
            Action::ToggleSurface(surface) => {
                let Some(Route::Scope(id, mut choices)) = self.current().route.clone() else {
                    return Err("Buka pilihan bagian visual terlebih dahulu.".into());
                };
                if let Some(index) = choices.iter().position(|s| s == surface) {
                    choices.remove(index);
                } else {
                    choices.push(surface.into());
                }
                let mut page = self.page(Route::Scope(id, choices));
                page.selected = self.current().selected;
                page.guard.clone_from(&self.current().guard);
                *self.current_mut() = page;
            }
            Action::Pick(pair) => {
                let guard = self.current().guard.clone().ok_or("Buka ulang galeri.")?;
                self.check_current(&guard)?;
                if let Some(index) = self.gallery.picks.iter().position(|p| p == &pair) {
                    self.gallery.picks.remove(index);
                } else {
                    self.gallery.picks.push(pair);
                }
                self.navigate(Direction::Back);
            }
            Action::Refresh => {
                if matches!(self.current().route, Some(Route::Gallery(_))) {
                    self.gallery.refresh();
                }
                self.refresh();
                if self.message.is_empty() {
                    self.message = "Proyek dimuat ulang.".into();
                }
            }
            Action::Open(route) => {
                if !matches!(
                    &route,
                    Route::Home
                        | Route::Learn
                        | Route::Map
                        | Route::Discovery
                        | Route::Research
                        | Route::Setup
                        | Route::Files
                ) {
                    self.reload()?;
                    terminal
                        .draw(self, Some("Memuat…"))
                        .map_err(|error| error.to_string())?;
                }
                if matches!(route, Route::Gallery(_))
                    && matches!(
                        self.current().form.as_deref().map(|f| &f.target),
                        Some(FormTarget::GalleryFilter)
                    )
                {
                    self.pages.pop();
                }
                if matches!(route, Route::Gallery(_))
                    && matches!(self.current().route, Some(Route::Gallery(_)))
                {
                    self.pages.pop();
                }
                self.pages.push(self.page(route));
            }
            Action::Form(mut form) => {
                let guard = self.current().guard.clone().unwrap_or_else(|| self.guard());
                form.expected = Some(guard);
                let mut page = Page::new(&form.title, &form.help, Vec::new());
                page.form = Some(form);
                self.pages.push(page);
            }
            Action::ChangeDirectory(path) => {
                let candidate = self.cwd.join(path);
                let cwd = candidate.canonicalize().map_err(|error| {
                    format!(
                        "Periksa jalur dan izin folder. Detail teknis: {error}: {}",
                        candidate.display()
                    )
                })?;
                if !cwd.is_dir() {
                    return Err(format!("Pilih folder, bukan berkas: {}", cwd.display()));
                }
                let root = super::locate(&cwd)?;
                self.overlay = Some(Overlay::confirm(
                    "Ganti folder",
                    format!(
                        "Saat ini: {}\nPilihan: {}\nAkar proyek: {}\n\nPerubahan hanya berlaku untuk sesi ini.",
                        self.cwd.display(),
                        cwd.display(),
                        root.display()
                    ),
                    Action::Switch { cwd, root },
                ));
            }
            Action::Switch { cwd, root } => {
                if super::locate(&cwd)? != root || cwd.canonicalize().as_ref().ok() != Some(&cwd) {
                    return Err("Folder berubah. Periksa kembali jalurnya.".into());
                }
                let mut next = Self::new(cwd, root, false)?;
                next.size = self.size;
                next.cancelled = self.cancelled.clone();
                *self = next;
            }
            Action::File(relative) => {
                let file = relative.to_str().ok_or("Gunakan jalur berkas UTF-8.")?;
                let text = super::read(&self.root, file)?;
                self.pages.push(Page::new(file, text, Vec::new()));
            }
            Action::Edit(relative) => {
                let expected = self.current().guard.clone().unwrap_or_else(|| self.guard());
                self.check_current(&expected)?;
                let file = relative.to_str().ok_or("Gunakan jalur berkas UTF-8.")?;
                super::read(&self.root, file)?;
                let path = super::safe(&self.root, file)?;
                let editor = std::env::var_os("VISUAL")
                    .filter(|s| !s.is_empty())
                    .or_else(|| std::env::var_os("EDITOR").filter(|s| !s.is_empty()))
                    .unwrap_or_else(|| "vi".into());
                let result = terminal.suspend(|| {
                    Command::new(editor)
                        .arg(path)
                        .current_dir(&self.cwd)
                        .status()
                });
                self.refresh();
                if !result
                    .map_err(|error| format!("Periksa pengaturan editor. Detail teknis: {error}"))?
                    .success()
                {
                    return Err("Editor gagal. Periksa berkas sebelum mencoba lagi.".into());
                }
                self.message = "Kembali dari editor. Proyek dimuat ulang.".into();
            }
            Action::Viewer(paths) => {
                let paths = paths
                    .iter()
                    .map(|path| {
                        let file = path.to_str().ok_or("Gunakan jalur pratinjau UTF-8.")?;
                        let path = super::safe(&self.root, file)?;
                        if !path.is_file() {
                            return Err(format!(
                                "Pratinjau tidak tersedia. Periksa berkas: {file}"
                            ));
                        }
                        Ok(path)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let viewer = if cfg!(target_os = "macos") {
                    "open"
                } else {
                    "xdg-open"
                };
                let result = terminal.suspend(|| {
                    paths.iter().try_for_each(|path| {
                        let output = Command::new(viewer).arg(path).output()?;
                        if !output.status.success() {
                            return Err(io::Error::other(
                                String::from_utf8_lossy(&output.stderr).into_owned(),
                            ));
                        }
                        Ok(())
                    })
                });
                self.refresh();
                result.map_err(|error| {
                    format!("Buka berkas lewat jalur lokal yang tertera. Detail teknis: {error}")
                })?;
                self.message = "Pratinjau berkas lokal dibuka.".into();
            }
            Action::Copy => {
                let text = self
                    .current()
                    .copy
                    .as_deref()
                    .ok_or("Tidak ada teks yang bisa disalin di halaman ini.")?;
                match super::discovery::copy_to_clipboard(text) {
                    Ok(()) => {
                        let page = self.current_mut();
                        if page.research_prompt() {
                            if let Some(index) = page.items.iter().position(|i| {
                                matches!(i.action, Some(Action::Open(Route::Research)))
                            }) {
                                page.selected = index;
                                page.compact_details = false;
                                page.scroll = 0;
                            }
                            self.message = "Prompt disalin. Tempel di OMP, lalu kembali setelah riset selesai.".into();
                        } else {
                            self.message =
                                "Teks disalin ke papan klip. Proyek tidak berubah.".into();
                        }
                    }
                    Err(error) => {
                        self.message = format!(
                            "Papan klip tidak tersedia. Salin teks dari layar atau gunakan CLI. Detail teknis: {error}"
                        )
                    }
                }
            }
            Action::Json => {
                if let Some(value) = &self.current().json {
                    let text =
                        serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
                    self.pages.push(Page::new("JSON", text, Vec::new()));
                }
            }
            Action::Run(mut invocation) => {
                let expected = invocation
                    .expected
                    .take()
                    .or_else(|| self.current().guard.clone())
                    .unwrap_or_else(|| self.guard());
                if invocation.mutation {
                    self.check_current(&expected)?;
                }
                terminal
                    .draw(self, Some("Memproses…"))
                    .map_err(|error| error.to_string())?;
                let mut command =
                    self.command(&invocation.args, invocation.external != External::Editor);
                if invocation.revision
                    && let Some(revision) = expected.revision.as_deref()
                {
                    command.args(["--revision", revision]);
                }
                let result = match invocation.external {
                    External::None => {
                        let Some(response) =
                            capture_interactive(&mut command, &mut self.size, &self.cancelled)?
                        else {
                            self.cancelled.store(true, Ordering::Relaxed);
                            return Ok(());
                        };
                        Ok(response)
                    }
                    External::Viewer => terminal
                        .suspend(|| Ok(capture(&mut command)))
                        .map_err(|error| error.to_string())?,
                    External::Editor => {
                        let output = terminal.suspend(|| command.status());
                        self.refresh();
                        let status = output.map_err(|error| {
                            format!("Periksa pengaturan editor. Detail teknis: {error}")
                        })?;
                        if !status.success() {
                            return Err(format!(
                                "Editor gagal. Periksa keluaran terminal sebelum mencoba lagi. Detail teknis: {status}"
                            ));
                        }
                        self.message = "Kembali dari editor. Proyek dimuat ulang.".into();
                        return Ok(());
                    }
                };
                let task_context = match invocation.args.first().map(String::as_str) {
                    Some("task") => self.state["sprint_id"]
                        .as_str()
                        .zip(self.state["task_id"].as_str())
                        .map(|(sprint, task)| (sprint.to_owned(), task.to_owned())),
                    _ => None,
                };
                if invocation.mutation || invocation.external != External::None {
                    self.reload()?;
                }
                let response = result?;
                if response.success
                    && matches!(invocation.args.as_slice(), [command, sub, ..] if command == "refs" && sub == "collect")
                {
                    self.gallery.picks.clear();
                    while matches!(
                        self.current().route,
                        Some(Route::GalleryReview | Route::Gallery(_))
                    ) {
                        self.pages.pop();
                    }
                }
                let dismiss_form =
                    response.success && invocation.mutation && self.current().form.is_some();
                let deleted_task = response.success
                    && matches!(invocation.args.as_slice(), [command, action, id, flag, task]
                        if command == "sprint" && action == "delete-task" && flag == "--task"
                            && matches!(self.pages.iter().rev().nth(1).and_then(|page| page.route.as_ref()),
                                Some(Route::SprintTask(sprint, number)) if sprint == id && number == task));
                let page = self.result_page(invocation, response, task_context);
                if dismiss_form {
                    self.pages.pop();
                }
                if deleted_task {
                    self.pages.pop();
                }
                self.pages.push(page);
            }
        }
        Ok(())
    }

    fn check_current(&mut self, expected: &Guard) -> Result<()> {
        self.reload()?;
        if &self.guard() != expected {
            if self.current().route.is_some() {
                self.refresh();
            }
            return Err(
                "Proyek berubah. Buka ulang tindakan setelah memeriksa kondisi terbaru.".into(),
            );
        }
        Ok(())
    }

    fn command(&self, args: &[String], json: bool) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .args(args)
            .arg("--project")
            .arg(&self.root)
            .current_dir(&self.cwd);
        if json {
            command.arg("--json");
        }
        command
    }

    fn query(&self, args: &[&str]) -> Result<Value> {
        let invocation = Invocation::read(args);
        let response = capture(&mut self.command(&invocation.args, true))?;
        if response.success {
            Ok(response.value)
        } else {
            Err(response.message())
        }
    }
}

struct Response {
    success: bool,
    status: String,
    value: Value,
    diagnostic: String,
}

impl Response {
    fn message(&self) -> String {
        if let Some(text) = self.value["text"].as_str().filter(|text| !text.is_empty()) {
            text.into()
        } else if let Some(text) = self.value["error"]
            .as_str()
            .or_else(|| self.value["failure"]["message"].as_str())
        {
            text.into()
        } else if !self.diagnostic.is_empty() {
            self.diagnostic.clone()
        } else {
            serde_json::to_string_pretty(&self.value).unwrap_or_else(|_| self.status.clone())
        }
    }
}

fn capture(command: &mut Command) -> Result<Response> {
    decode(
        command
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("Gagal menjalankan Biner. Detail teknis: {error}"))?,
    )
}

fn capture_interactive(
    command: &mut Command,
    size: &mut (u16, u16),
    cancelled: &AtomicBool,
) -> Result<Option<Response>> {
    use std::io::{Read, Seek};
    use std::process::Output;

    fn redirected() -> io::Result<(fs::File, fs::File)> {
        let file = tempfile::tempfile()?;
        let writer = file.try_clone()?;
        Ok((file, writer))
    }

    fn stop(child: &mut std::process::Child) {
        #[cfg(unix)]
        // The child owns a new process group, including its helper commands.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
        #[cfg(not(unix))]
        let _ = child.kill();
        let _ = child.wait();
    }

    let (mut stdout, output) = redirected()
        .map_err(|error| format!("Gagal merekam keluaran Biner. Detail teknis: {error}"))?;
    let (mut stderr, diagnostic) = redirected()
        .map_err(|error| format!("Gagal merekam diagnostik Biner. Detail teknis: {error}"))?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(output))
        .stderr(Stdio::from(diagnostic));
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let mut child = command
        .spawn()
        .map_err(|error| format!("Gagal menjalankan Biner. Detail teknis: {error}"))?;
    let waiting = (|| -> io::Result<_> {
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            if event::poll(Duration::from_millis(35))? {
                match event::read()? {
                    Event::Key(key)
                        if key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        return Ok(None);
                    }
                    Event::Resize(width, height) => *size = (width, height),
                    _ => {}
                }
            }
        }
    })();
    let status = match waiting {
        Ok(Some(status)) => status,
        Ok(None) => {
            stop(&mut child);
            return Ok(None);
        }
        Err(error) => {
            stop(&mut child);
            return Err(format!("Gagal menunggu Biner. Detail teknis: {error}"));
        }
    };
    let mut output = Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    stdout
        .rewind()
        .and_then(|()| stdout.read_to_end(&mut output.stdout))
        .and_then(|_| stderr.rewind())
        .and_then(|()| stderr.read_to_end(&mut output.stderr))
        .map_err(|error| format!("Gagal membaca keluaran Biner. Detail teknis: {error}"))?;
    decode(output).map(Some)
}

fn decode(output: std::process::Output) -> Result<Response> {
    let diagnostic = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let value = match serde_json::from_slice(&output.stdout) {
        Ok(value) => value,
        Err(_) if !output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let status = output.status;
            return Err(if !diagnostic.is_empty() {
                format!("Periksa kegagalan perintah. Detail teknis: {diagnostic}")
            } else if !stdout.trim().is_empty() {
                format!(
                    "Periksa kegagalan perintah. Detail teknis: {}",
                    stdout.trim()
                )
            } else {
                format!("Perintah Biner gagal. Detail teknis: {status}")
            });
        }
        Err(error) => {
            return Err(format!(
                "JSON dari Biner tidak valid. Detail teknis: {error}"
            ));
        }
    };
    Ok(Response {
        success: output.status.success(),
        status: output.status.to_string(),
        value,
        diagnostic,
    })
}
