#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::{
    fs::{self, File},
    io::{Read, Write},
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const BINER: &str = env!("CARGO_BIN_EXE_biner");
const ESC: &[u8] = b"\x1b";
const ENTER: &[u8] = b"\r";
const LEAVE: &str = "\x1b[?1049l";

struct Session {
    master: File,
    slave: File,
    child: Child,
    modes: libc::tcflag_t,
    received: Vec<u8>,
}

impl Session {
    fn start(root: &Path, explicit: bool, editor: Option<&Path>) -> Self {
        Self::start_with_env(
            root,
            explicit,
            editor,
            &[("TERM", "xterm-256color"), ("NO_COLOR", "1")],
        )
    }

    fn start_with_env(
        root: &Path,
        explicit: bool,
        editor: Option<&Path>,
        env: &[(&str, &str)],
    ) -> Self {
        let mut master = 0;
        let mut slave = 0;
        let mut size = Self::bounds(80, 24);
        // openpty initializes both owned descriptors on success.
        unsafe {
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut size
                ),
                0
            );
        }
        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        let modes = local_modes(&slave);
        // macOS revokes the slave on session-leader exit. Keep the controller alive
        // until the parent inspects the terminal *after* Biner has returned.
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            r#""$@"; result=$?; printf 'controller-ready\n'; read -r ack; exit "$result""#,
            "controller",
            BINER,
        ]);
        cmd.current_dir(root)
            .env_remove("NO_COLOR")
            .envs(env.iter().copied())
            .env("BINER_CLIPBOARD", "/usr/bin/false")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave.try_clone().unwrap()));
        if explicit {
            cmd.args(["tui", "--project"]).arg(root);
        }
        if let Some(editor) = editor {
            cmd.env("VISUAL", editor);
        }
        // Give the executable a controlling terminal so TIOCSWINSZ sends SIGWINCH.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as libc::c_ulong, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        Self {
            master,
            slave,
            child,
            modes,
            received: Vec::new(),
        }
    }

    fn bounds(width: u16, height: u16) -> libc::winsize {
        libc::winsize {
            ws_row: height,
            ws_col: width,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }

    fn key(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).unwrap();
    }

    fn resize(&self, width: u16, height: u16) {
        let size = Self::bounds(width, height);
        unsafe {
            assert_eq!(
                libc::ioctl(self.slave.as_raw_fd(), libc::TIOCSWINSZ, &size),
                0
            );
        }
    }

    fn see(&mut self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if let Some(index) = self
                .received
                .windows(text.len())
                .position(|window| window == text.as_bytes())
            {
                self.received.drain(..index + text.len());
                return;
            }
            let millis = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as i32;
            let mut fd = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let status = unsafe { libc::poll(&mut fd, 1, millis) };
            if status < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            assert!(
                status > 0 && millis > 0,
                "pty did not show {text:?}: {:?}",
                String::from_utf8_lossy(&self.received)
            );
            let mut buf = [0; 8192];
            let count = self.master.read(&mut buf).unwrap();
            assert!(count > 0, "TUI closed before showing {text:?}");
            self.received.extend_from_slice(&buf[..count]);
        }
    }

    fn restores_and_exits(&mut self, key: &[u8]) {
        self.key(key);
        self.see(LEAVE);
        self.see("controller-ready");
        assert_eq!(local_modes(&self.slave), self.modes);
        self.key(b"ok\n");
        // Drain the canonical echo; macOS waits for pending output on tty teardown.
        self.see("ok\r\n");
        let deadline = Instant::now() + Duration::from_secs(4);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "TUI did not exit after restoring its screen"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(status.success(), "{status}");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn local_modes(slave: &File) -> libc::tcflag_t {
    let mut term = MaybeUninit::<libc::termios>::uninit();
    unsafe {
        assert_eq!(libc::tcgetattr(slave.as_raw_fd(), term.as_mut_ptr()), 0);
        term.assume_init().c_lflag
    }
}

#[test]
fn color_home_paints_over_light_defaults_and_resumes_after_navigation() {
    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("package.json");
    fs::write(&package, "{}").unwrap();
    let mut tui = Session::start_with_env(
        root.path(),
        true,
        None,
        &[
            ("TERM", "xterm-ghostty"),
            ("COLORTERM", "truecolor"),
            ("COLORFGBG", "0;15"),
            ("LC_ALL", "en_US.UTF-8"),
        ],
    );
    tui.see("\x1b[48;2;24;28;37m");
    tui.see("\x1b[48;2;213;249;106m› Review existing project");
    tui.see("\x1b[24;1H");
    tui.see("\x1b[?2026l");
    // The next idle tick repaints the entire row with the digit in its left margin.
    tui.see("\x1b[?2026h");
    tui.see("\x1b[3;1H");
    tui.see("\x1b[38;2;71;125;115m0");
    tui.see("\x1b[?2026l");
    tui.key(b"\x1b[<0;33;5M\x1b[<0;33;5m");
    tui.see("BINER  /  Project setup");
    tui.see("WORKFLOW");
    tui.see("Preview adoption of existing documents");
    tui.key(ESC);
    tui.see("› Review existing project");
    tui.key(b"/");
    tui.see("All actions  /  ");
    tui.key(ESC);
    tui.see("› Review existing project");
    tui.resize(60, 18);
    tui.see("BINER CLI");
    tui.see("\x1b[18;1H");
    tui.resize(120, 36);
    tui.see("WORKSPACE");
    tui.see("\x1b[36;1H");
    tui.key(b"l");
    tui.see("What should I do now?");
    tui.key(ESC);
    tui.see("› Review existing project");
    tui.see("\x1b[38;2;71;125;115m");
    tui.restores_and_exits(b"\x03");
    assert_eq!(fs::read_to_string(package).unwrap(), "{}");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn bare_tui_keeps_resume_disabled_and_handles_resize_escape_and_ctrl_c() {
    let root = tempfile::tempdir().unwrap();
    let mut tui = Session::start(root.path(), false, None);
    tui.see("Start discovery");
    tui.key(b"/resume");
    tui.see("/ resume");
    tui.see("Only an eligible active or paused sprint can");
    tui.see("resume.");
    tui.key(ENTER);
    tui.resize(112, 28);
    tui.see("/ resume");
    tui.see("\x1b[28;1H");
    tui.key(ESC);
    tui.see("Start discovery");
    tui.key(b"m");
    tui.see("BINER  /  Workflow map");
    tui.see("Plan the next iteration");
    tui.key(ESC);
    tui.see("Start discovery");
    tui.key(b"i");
    tui.see("BINER  /  Sprints & iterations");
    tui.see("Set up a project");
    tui.key(ESC);
    tui.see("Start discovery");
    tui.key(b"o");
    tui.see("BINER  /  OMP context");
    tui.see("Proposed reading order");
    tui.key(ESC);
    tui.see("Start discovery");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    tui.restores_and_exits(b"\x03");
}

#[test]
fn learn_opens_real_tools_and_returns_to_the_question_without_writing() {
    let root = tempfile::tempdir().unwrap();
    let mut tui = Session::start(root.path(), false, None);
    tui.see("L Learn");
    tui.key(b"l");
    tui.see("What should I do now?");
    tui.see("Enter: Start discovery");
    tui.key(b"\x1b[B");
    tui.see("Choose Known problem");
    tui.key(ENTER);
    tui.see("BINER  /  Discovery");
    tui.key(b"\x1b[B\r");
    tui.see("BINER  /  Known problem");
    tui.key(b"Local shops\tDuplicate orders\r");
    tui.see("BINER  /  Result · discover");
    tui.key(ESC);
    tui.see("BINER  /  Known problem");
    tui.key(ESC);
    tui.see("BINER  /  Discovery");
    tui.key(ESC);
    tui.see("› How do I test an idea?");
    tui.key(b"\x1b[B\r");
    tui.see("BINER  /  Project setup");
    tui.key(ESC);
    tui.see("› How do I set up this folder?");
    tui.key(ESC);
    tui.see("Start discovery");
    tui.restores_and_exits(ESC);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn explicit_tui_recovers_from_clipboard_failure_and_preserves_editor_changes() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("workspace");
    fs::create_dir(&root).unwrap();
    let editor = fixture.path().join("editor");
    fs::write(&editor, "#!/bin/sh\n[ -t 0 ] || exit 19\nstty -a | grep -Eq '(^|[[:space:]])icanon([[:space:]]|$)' || exit 20\nprintf '\\n \\n' >> \"$1\"\n").unwrap();
    fs::set_permissions(&editor, fs::Permissions::from_mode(0o700)).unwrap();

    let mut tui = Session::start(&root, true, Some(&editor));
    tui.see("Start discovery");
    tui.key(ENTER);
    tui.see("BINER  /  Discovery");
    tui.key(ENTER);
    tui.see("BINER  /  No idea yet");
    // Letters used as shortcuts outside a form must instead be typed as input.
    tui.key(b"Local indie makers");
    tui.key(ENTER);
    tui.see("BINER  /  Result · discover");
    tui.key(b"c");
    tui.see("Clipboard unavailable:");
    tui.key(b"s");
    tui.see("BINER  /  Save prompt");
    tui.key(b"fallback.md");
    tui.key(ENTER);
    tui.see("Confirm  /  Save prompt");
    assert!(!root.join("fallback.md").exists());
    tui.key(b"\x1b[C\r");
    tui.see("BINER  /  Result · discover");
    let fallback = fs::read_to_string(root.join("fallback.md")).unwrap();
    assert!(fallback.contains("Local indie makers"));

    tui.key(b"h");
    tui.see("Start discovery");
    tui.key(ENTER);
    tui.see("BINER  /  Discovery");
    tui.key(b"l");
    tui.see("BINER  /  Prompt Library");
    tui.key(b"e");
    tui.see("Confirm  /  Export");
    tui.key(b"\x1b[C\r");
    tui.see("BINER  /  Result · prompts");
    tui.key(b"e");
    tui.see(LEAVE);
    tui.see("Returned from editor; workspace reloaded.");
    let library = fs::read_to_string(root.join("docs/prompts/LIBRARY.json")).unwrap();
    assert!(library.ends_with("\n \n"));
    assert!(serde_json::from_str::<serde_json::Value>(&library).is_ok());
    tui.key(b"h");
    tui.see("Start discovery");
    tui.restores_and_exits(ESC);
}

#[test]
fn iteration_from_history_is_reviewable_and_never_starts_itself() {
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(BINER)
            .current_dir(root.path())
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    run(&[
        "init",
        "--platform",
        "web",
        "--name",
        "Reading",
        "--execute",
    ]);
    run(&[
        "sprint",
        "new",
        "first",
        "--goal",
        "Import",
        "--task",
        "Read a list",
    ]);
    run(&["sprint", "start", "first"]);
    run(&["task", "start"]);
    fs::write(root.path().join("check.log"), "fixture result").unwrap();
    for (command, action) in [("task", "verify"), ("sprint", "advance")] {
        run(&[
            command,
            action,
            "--command",
            "fixture",
            "--exit-code",
            "0",
            "--evidence",
            "check.log",
            "--outcome",
            "passed",
        ]);
        if command == "task" {
            run(&["task", "accept"]);
        }
    }
    run(&["sprint", "complete", "--outcome", "Imported locally"]);
    let mut tui = Session::start(root.path(), true, None);
    tui.see("Plan the next iteration");
    tui.key(b"i");
    tui.see("1/1  completed");
    tui.key(ENTER);
    tui.see("Plan next iteration");
    tui.key(b"n");
    tui.see("After first: Imported locally");
    tui.key(b"Faster imports\tBatch reads\r");
    tui.see("Iteration of: first");
    tui.key(ENTER);
    tui.see("Faster imports");
    assert!(!root.path().join("docs/sprints/first-next").exists());
    tui.key(ENTER);
    tui.see("Confirm  /  Plan next iteration");
    tui.key(b"\x1b[C\r");
    tui.see("Sprint planned · first-next");
    tui.key(ENTER);
    tui.see("Start this sprint");
    tui.restores_and_exits(b"\x03");
    let next = run(&["next"]);
    assert_eq!(next["project_state"], "planned");
    assert_eq!(next["progress"]["verified"], 0);
    let plan = run(&["sprint", "show", "first-next"]);
    assert_eq!(plan["sprint"]["kind"], "improvement");
    assert!(plan["spec"].as_str().unwrap().contains("../first/SPEC.md"));
}

#[test]
fn sidebar_reads_the_resolved_goal_not_a_task_or_another_plan() {
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(BINER)
            .current_dir(root.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    run(&["init", "--platform", "web", "--name", "Shop", "--execute"]);
    run(&[
        "sprint",
        "new",
        "sprint-007",
        "--goal",
        "Import orders",
        "--task",
        "Read rows",
    ]);
    run(&["sprint", "start", "sprint-007"]);
    run(&[
        "sprint",
        "new",
        "sprint-008",
        "--goal",
        "Ship orders",
        "--task",
        "Print labels",
    ]);
    let mut tui = Session::start(root.path(), true, None);
    tui.see("SPRINT 007");
    tui.see("Import orders");
    tui.key(b"m");
    tui.see("SPRINT 007");
    tui.see("Import orders");
    tui.see("Build & verify");
    let spec = root.path().join("docs/sprints/sprint-007/SPEC.md");
    fs::write(&spec, "# Order history\n\nImported plan.\n").unwrap();
    tui.key(b"\x12");
    tui.see("SPRINT 007");
    tui.see("Order history");
    tui.restores_and_exits(b"\x03");
}

#[test]
fn folder_preview_can_be_cancelled_and_a_switch_reloads_the_project() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("東京");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("package.json"), "{}").unwrap();
    let mut tui = Session::start(root.path(), true, None);
    tui.see("Start discovery");
    tui.key(b"w");
    tui.see("Switch working directory");
    tui.key(b"/missing\r");
    tui.see("Cannot open");
    tui.key(ESC);
    tui.see("Start discovery");
    tui.key(b"w");
    tui.see("Switch working directory");
    tui.key("/東京".as_bytes());
    tui.see("東京");
    tui.key(ENTER);
    tui.see("Candidate:");
    tui.key(b"q");
    tui.key(ENTER);
    tui.see("Switch working directory");
    tui.key(ENTER);
    tui.see("Resolved root:");
    tui.key(b"\x1b[C\r");
    tui.see("Review existing project");
    assert_eq!(fs::read_dir(project).unwrap().count(), 1);
    tui.restores_and_exits(ESC);
}
