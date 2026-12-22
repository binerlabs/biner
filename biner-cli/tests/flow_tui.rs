#![cfg(any(target_os = "macos", target_os = "linux"))]

#[path = "tui/gallery.rs"]
mod gallery;
#[path = "tui/sprint_tasks.rs"]
mod sprint_tasks;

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

use serde_json::Value;
use unicode_width::UnicodeWidthStr;

const BINER: &str = env!("CARGO_BIN_EXE_biner");
const ESC: &[u8] = b"\x1b";
const ENTER: &[u8] = b"\r";
const CONFIRM: &[u8] = b"\x1b[C\r";
const CTRL_C: &[u8] = b"\x03";
const TAB: &[u8] = b"\t";
const START_FRAME: &str = "\x1b[?2026h";
const END_FRAME: &str = "\x1b[?2026l";
const LEAVE: &str = "\x1b[?1049l";

struct Screen {
    raw: String,
    rows: Vec<String>,
}

impl Screen {
    fn new(raw: String) -> Self {
        let mut rows = Vec::<String>::new();
        let mut y = 0;
        // Biner paints with absolute cursor positions and SGR; only drawn text
        // participates in assertions, while its raw bytes remain available for color.
        for sequence in raw.split("\x1b[").skip(1) {
            let Some(end) = sequence.find(|ch: char| ('@'..='~').contains(&ch)) else {
                continue;
            };
            let (params, rest) = sequence.split_at(end);
            if rest.starts_with("H\x1b_G") {
                continue;
            }
            if rest.starts_with('H') {
                y = params
                    .split(';')
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1)
                    .saturating_sub(1);
                rows.resize_with((y + 1).max(rows.len()), String::new);
                rows[y].clear();
            }
            if let Some(row) = rows.get_mut(y) {
                row.push_str(&rest[1..]);
            }
        }
        Self { raw, rows }
    }

    fn contains(&self, text: &str) -> bool {
        self.rows.iter().any(|row| row.contains(text))
    }

    fn position(&self, text: &str) -> (usize, usize) {
        self.rows
            .iter()
            .enumerate()
            .find_map(|(y, row)| {
                row.find(text)
                    .map(|offset| (row[..offset].width() + 1, y + 1))
            })
            .unwrap_or_else(|| panic!("{text:?} not drawn in {:?}", self.rows))
    }
}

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
            &[
                ("TERM", "xterm-256color"),
                ("NO_COLOR", "1"),
                ("LC_ALL", "en_US.UTF-8"),
            ],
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
            .env_remove("TERM_PROGRAM")
            .env_remove("TMUX")
            .env_remove("STY")
            .env_remove("ZELLIJ")
            .env("BINER_CLIPBOARD", "/usr/bin/false")
            .envs(env.iter().copied())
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

    fn through(&mut self, text: &str, deadline: Instant, waiting_for: &str) -> Vec<u8> {
        loop {
            if let Some(index) = self
                .received
                .windows(text.len())
                .position(|window| window == text.as_bytes())
            {
                return self.received.drain(..index + text.len()).collect();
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
            assert!(status > 0 && millis > 0, "{waiting_for}");
            let mut buf = [0; 8192];
            let count = self.master.read(&mut buf).unwrap();
            assert!(count > 0, "PTY closed: {waiting_for}");
            self.received.extend_from_slice(&buf[..count]);
        }
    }

    fn see_raw(&mut self, text: &str) {
        self.through(
            text,
            Instant::now() + Duration::from_secs(4),
            &format!("PTY did not emit {text:?}"),
        );
    }

    fn frame(&mut self, expected: &str, matches: impl Fn(&Screen) -> bool) -> Screen {
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut waiting_for = format!("PTY did not draw {expected}");
        loop {
            let bytes = self.through(END_FRAME, deadline, &waiting_for);
            let raw = String::from_utf8(bytes).unwrap();
            let start = raw.rfind(START_FRAME).unwrap();
            let screen = Screen::new(raw[start..].to_owned());
            if matches(&screen) {
                return screen;
            }
            waiting_for = format!("PTY did not draw {expected}; last frame: {:?}", screen.rows);
        }
    }

    fn show(&mut self, texts: &[&str]) -> Screen {
        self.frame(&format!("{texts:?}"), |screen| {
            texts.iter().all(|text| screen.contains(text))
        })
    }

    fn page(&mut self, title: &str, visible: &str) -> Screen {
        self.show(&[&format!("BINER  /  {title}"), visible])
    }

    fn confirm(&mut self, title: &str) -> Screen {
        self.show(&[&format!("Konfirmasi  /  {title}"), "› Batal"])
    }

    fn click(&mut self, screen: &Screen, label: &str) {
        let (x, y) = screen.position(label);
        self.key(format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes());
    }

    fn restores_and_exits(&mut self, key: &[u8]) {
        self.key(key);
        self.see_raw(LEAVE);
        self.see_raw("controller-ready");
        assert_eq!(local_modes(&self.slave), self.modes);
        self.key(b"ok\n");
        // Drain the canonical echo; macOS waits for pending output on tty teardown.
        self.see_raw("ok\r\n");
        let status = self.child.wait().unwrap();
        assert!(status.success(), "{status}");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            // setsid isolates this test's controller and TUI. Killing only the
            // shell on assertion failure leaves Biner polling a revoked PTY.
            unsafe {
                libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL);
            }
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

fn run_json(root: &Path, args: &[&str]) -> Value {
    let output = Command::new(BINER)
        .current_dir(root)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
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
    let action = "› Tinjau proyek yang ada";
    let frame = tui.show(&["Beranda", "Langkah berikutnya", action]);
    assert!(frame.raw.contains("\x1b[48;2;24;28;37m"));
    assert!(frame.raw.contains("\x1b[48;2;213;249;106m› "));
    assert!(frame.raw.contains("\x1b[24;1H"));
    tui.click(&frame, action);
    tui.page("Siapkan proyek", "› Tinjau kebutuhan proyek");
    tui.key(ESC);
    tui.show(&[action]);
    tui.key(b"/");
    tui.show(&["Semua alat  /", "Beranda"]);
    tui.key(ESC);
    tui.show(&[action]);
    tui.resize(60, 18);
    let compact = tui.frame("compact Home", |frame| {
        frame.raw.contains("\x1b[18;1H") && frame.contains("Beranda") && frame.contains(action)
    });
    assert!(!compact.contains("ALUR"));
    assert!(compact.contains("Enter Buka"));
    tui.resize(24, 8);
    tui.frame("usable minimum Home", |frame| {
        frame.raw.contains("\x1b[8;1H")
            && frame.contains("› Tinjau proyek")
            && frame.contains("Enter Buka")
    });
    tui.resize(23, 7);
    tui.show(&["Perbesar terminal", "Minimal 24 x 8"]);
    tui.resize(120, 36);
    tui.frame("wide Home", |frame| {
        frame.raw.contains("\x1b[36;1H") && frame.contains("Beranda") && frame.contains(action)
    });
    tui.key(b"l");
    tui.page("Panduan", "Apa langkah saya sekarang?");
    tui.key(ESC);
    let frame = tui.show(&[action, "Langkah berikutnya"]);
    assert!(frame.raw.contains("\x1b[48;2;213;249;106m› "));
    tui.restores_and_exits(CTRL_C);
    assert_eq!(fs::read_to_string(package).unwrap(), "{}");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn bare_tui_keeps_resume_disabled_and_handles_resize_escape_and_ctrl_c() {
    let root = tempfile::tempdir().unwrap();
    let mut tui = Session::start(root.path(), false, None);
    let discovery = "› Saya belum punya ide";
    tui.show(&[discovery]);
    tui.key(b"/resume");
    tui.show(&[
        "/ resume",
        "Tidak tersedia",
        "Hanya sprint aktif atau dijeda",
    ]);
    tui.key(ENTER);
    tui.resize(112, 28);
    tui.frame("disabled resume after resize", |frame| {
        frame.raw.contains("\x1b[28;1H")
            && frame.contains("/ resume")
            && frame.contains("Tidak tersedia")
    });
    tui.key(ESC);
    tui.show(&[discovery]);
    tui.key(b"\x0blanjut");
    tui.show(&["/ lanjut", "Hanya sprint aktif atau dijeda"]);
    tui.key(ESC);
    tui.show(&[discovery]);
    tui.key(b"m");
    tui.page("Peta alur", "Rencanakan lanjutan");
    tui.key(ESC);
    tui.show(&[discovery]);
    tui.key(b"i");
    tui.page("Semua sprint", "› Siapkan proyek");
    tui.key(ESC);
    tui.show(&[discovery]);
    tui.key(b"o");
    tui.page("Konteks OMP", "Urutan baca yang disarankan");
    tui.key(TAB);
    tui.show(&[
        "BINER  /  Konteks OMP",
        "› Periksa berkas proyek",
        "Periksa instruksi untuk OMP",
    ]);
    tui.key(ESC);
    tui.show(&[discovery]);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    tui.restores_and_exits(CTRL_C);
}

#[test]
fn learn_opens_real_tools_and_returns_to_the_question_without_writing() {
    let root = tempfile::tempdir().unwrap();
    let mut tui = Session::start(root.path(), false, None);
    tui.show(&["L Panduan"]);
    tui.key(b"l");
    tui.show(&[
        "BINER  /  Panduan",
        "› Apa langkah saya sekarang?",
        "Enter: Saya belum punya ide",
    ]);
    tui.key(ENTER);
    tui.page("Saya belum punya ide", "Spasi Tandai");
    tui.key(ESC);
    tui.page("Panduan", "› Apa langkah saya sekarang?");
    tui.key(b"\x1b[B");
    tui.page("Panduan", "› Bagaimana cara menguji ide?");
    tui.key(ENTER);
    tui.page("Cari atau uji ide", "› Saya belum punya ide");
    tui.key(b"\x1b[B\r");
    tui.page("Saya sudah tahu masalahnya", "Enter Lanjut");
    tui.key(b"Duplicate orders\rLocal shops\r");
    tui.page("Instruksi siap", "› Salin prompt");
    tui.key(TAB);
    tui.show(&["Starting point: Duplicate orders", "Reach: Local shops"]);
    tui.key(ESC);
    tui.page("Saya sudah tahu masalahnya", "Local shops");
    tui.key(ESC);
    tui.page("Saya sudah tahu masalahnya", "Duplicate orders");
    tui.key(ESC);
    tui.page("Cari atau uji ide", "› Saya sudah tahu masalahnya");
    tui.key(ESC);
    tui.page("Panduan", "› Bagaimana cara menguji ide?");
    tui.key(b"\x1b[B\r");
    tui.page("Siapkan proyek", "› Siapkan folder ini");
    tui.key(ESC);
    tui.page("Panduan", "› Bagaimana cara menyiapkan folder ini?");
    tui.key(ESC);
    tui.show(&["› Saya belum punya ide"]);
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
    let home = tui.show(&["› Saya belum punya ide"]);
    tui.click(&home, "Buat prompt untuk mencari masalah");
    let topics = tui.page("Saya belum punya ide", "Spasi Tandai");
    tui.click(&topics, "Produktivitas");
    tui.show(&["[x] Produktivitas"]);
    tui.key(b"\x1b[B \r");
    tui.show(&["2/2", "Siapa yang bisa kamu hubungi"]);
    // Letters used as shortcuts outside a form must instead be typed as input.
    tui.key(b"Local indie makers\r");
    tui.page("Instruksi siap", "› Salin prompt");
    tui.key(b"c");
    tui.show(&["Papan klip tidak tersedia"]);
    tui.key(b"s");
    tui.page("Simpan prompt", "Enter");
    tui.key(b"fallback.md\r");
    tui.confirm("Simpan prompt");
    assert!(!root.join("fallback.md").exists());
    tui.key(CONFIRM);
    tui.page("Instruksi disimpan", "fallback.md");
    let fallback = fs::read_to_string(root.join("fallback.md")).unwrap();
    assert!(fallback.contains("Local indie makers"));
    assert!(fallback.contains("Produktivitas, Keuangan"));

    tui.key(b"h");
    tui.show(&["› Saya belum punya ide"]);
    tui.key(b"/cari atau uji ide\r");
    tui.page("Cari atau uji ide", "› Saya belum punya ide");
    tui.key(b"l");
    tui.page("Pustaka prompt", "Enter");
    tui.key(b"e");
    tui.show(&["Konfirmasi  /", "› Batal", "--export-library"]);
    tui.key(CONFIRM);
    tui.page("Pustaka instruksi diekspor", "docs/prompts/LIBRARY.json");
    tui.key(b"e");
    tui.see_raw(LEAVE);
    tui.show(&["Kembali dari editor. Proyek dimuat ulang."]);
    let library = fs::read_to_string(root.join("docs/prompts/LIBRARY.json")).unwrap();
    assert!(library.ends_with("\n \n"));
    assert!(serde_json::from_str::<Value>(&library).is_ok());
    tui.key(b"h");
    tui.show(&["› Saya belum punya ide"]);
    tui.restores_and_exits(ESC);
}

#[test]
fn guided_research_keeps_preferences_optional_and_copy_is_not_approval() {
    let root = tempfile::tempdir().unwrap();
    let mut tui = Session::start_with_env(
        root.path(),
        true,
        None,
        &[
            ("TERM", "xterm-256color"),
            ("LC_ALL", "en_US.UTF-8"),
            ("BINER_CLIPBOARD", "/bin/cat"),
        ],
    );
    tui.show(&["Mau mulai dari mana?"]);
    tui.key(ENTER);
    tui.show(&["1/2", "riset bebas"]);
    tui.key(ENTER);
    tui.show(&["2/2", "Tab Preferensi"]);
    tui.key(b"\tIndonesia\r");
    tui.show(&["Salin prompt", "Tinjau hasil riset"]);
    tui.key(TAB);
    tui.show(&["Market: Indonesia", "Starting point: Not supplied"]);
    tui.key(b"c");
    tui.show(&["Prompt disalin", "› Tinjau hasil riset"]);
    tui.key(ENTER);
    tui.page("Tinjau hasil riset", "Tinjau keputusan pemilik");
    tui.key(b"\x1b[B\r");
    tui.page("Tinjau keputusan pemilik", "STOP");
    tui.key(b" \r");
    tui.show(&["Enter Tindakan", "STOP"]);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    tui.restores_and_exits(CTRL_C);
}

#[test]
fn existing_files_change_the_suggestion_without_adopting_anything() {
    let root = tempfile::tempdir().unwrap();
    let mut tui = Session::start(root.path(), true, None);
    tui.show(&["Mau mulai dari mana?"]);
    fs::write(root.path().join("PRODUCT_BLUEPRINT.md"), "# Sample").unwrap();
    tui.key(b"\x12");
    tui.show(&["› Tinjau proyek yang ada"]);
    tui.key(ENTER);
    tui.page("Siapkan proyek", "› Tinjau dokumen yang ditemukan");
    tui.key(ESC);
    tui.show(&["› Tinjau proyek yang ada"]);
    fs::write(root.path().join("SPEC.md"), "# Legacy scope").unwrap();
    tui.key(b"\x12\r");
    tui.page("Siapkan proyek", "› Tinjau migrasi proyek lama");
    fs::write(root.path().join("HANDOFF.md"), "# Research").unwrap();
    tui.key(ESC);
    tui.show(&["› Tinjau hasil riset"]);
    tui.restores_and_exits(CTRL_C);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);
}

#[test]
fn iteration_from_history_is_reviewable_and_never_starts_itself() {
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| run_json(root.path(), args);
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
    tui.show(&["› Rencanakan sprint lanjutan"]);
    tui.key(b"i");
    tui.page("Semua sprint", "Selesai · first");
    tui.key(ENTER);
    tui.page("Sprint first", "› Rencanakan sprint lanjutan");
    tui.key(b"n");
    tui.page("Rencanakan sprint lanjutan", "Imported locally");
    tui.key(b"Faster imports\t\t\t\t\tBatch reads\r");
    tui.show(&[
        "Konfirmasi  /  Rencanakan sprint lanjutan",
        "Lanjutan dari: first",
    ]);
    tui.key(ENTER);
    tui.page("Rencanakan sprint lanjutan", "Faster imports");
    assert!(!root.path().join("docs/sprints/first-next").exists());
    tui.key(ENTER);
    tui.confirm("Rencanakan sprint lanjutan");
    tui.key(CONFIRM);
    tui.page("Sprint direncanakan · first-next", "› Buka sprint");
    tui.key(ENTER);
    tui.page("Sprint first-next", "› Mulai sprint ini");
    tui.restores_and_exits(CTRL_C);
    let next = run(&["next"]);
    assert_eq!(next["project_state"], "planned");
    assert_eq!(next["progress"]["verified"], 0);
    let plan = run(&["sprint", "show", "first-next"]);
    assert_eq!(plan["sprint"]["kind"], "improvement");
    assert!(plan["spec"].as_str().unwrap().contains("../first/SPEC.md"));
}

#[test]
fn header_reads_the_resolved_goal_not_a_task_or_another_plan() {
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
    let frame = tui.show(&["SPRINT sprint-007", "Import orders", "◆ Pengerjaan"]);
    assert!(!frame.contains("Ship orders"));
    tui.key(b"m");
    let frame = tui.page("Peta alur", "Kerjakan tugas");
    assert!(frame.contains("SPRINT sprint-007"));
    assert!(frame.contains("Import orders"));
    assert!(frame.contains("◆ Pengerjaan"));
    tui.key(b"\x1b[A");
    let frame = tui.frame("design row selected, work stage still current", |frame| {
        frame
            .rows
            .iter()
            .any(|row| row.contains('›') && row.contains("Periksa desain"))
            && frame.contains("◆ Pengerjaan")
            && frame.contains("Import orders")
    });
    assert!(!frame.contains("Ship orders"));
    let spec = root.path().join("docs/sprints/sprint-007/SPEC.md");
    fs::write(&spec, "# Order history\n\nImported plan.\n").unwrap();
    tui.key(b"\x12");
    tui.show(&["SPRINT sprint-007", "Order history", "◆ Pengerjaan"]);
    fs::write(spec, "# Final import goal\n").unwrap();
    tui.key(b"\x1b[I");
    tui.show(&["SPRINT sprint-007", "Final import goal", "◆ Pengerjaan"]);
    tui.restores_and_exits(CTRL_C);
}

#[test]
fn folder_preview_can_be_cancelled_and_a_switch_reloads_the_project() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("東京");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("package.json"), "{}").unwrap();
    let mut tui = Session::start(root.path(), true, None);
    tui.show(&["› Saya belum punya ide"]);
    tui.key(b"w");
    tui.page("Ganti folder", "Enter Pratinjau");
    tui.key(b"/missing\r");
    tui.show(&["Periksa jalur dan izin folder."]);
    tui.key(ESC);
    tui.show(&["› Saya belum punya ide"]);
    tui.key(b"w");
    tui.page("Ganti folder", "Enter Pratinjau");
    tui.key("/東京\r".as_bytes());
    tui.show(&["Konfirmasi  /  Ganti folder", "Pilihan:", "› Batal", "東京"]);
    tui.key(b"q");
    tui.key(ENTER);
    tui.page("Ganti folder", "東京");
    tui.key(ENTER);
    tui.show(&["Konfirmasi  /  Ganti folder", "Akar proyek:", "› Batal"]);
    tui.key(CONFIRM);
    tui.show(&["Beranda", "› Tinjau proyek yang ada"]);
    assert_eq!(fs::read_dir(project).unwrap().count(), 1);
    tui.restores_and_exits(ESC);
}

#[test]
fn new_project_requires_separate_setup_plan_start_acceptance_and_closure() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let next = || run_json(root, &["next"]);
    let sprint = || run_json(root, &["sprint", "show", "sprint-001"]);
    let mut tui = Session::start(root, true, None);
    let home = tui.show(&[
        "Mau mulai dari mana?",
        "› Saya belum punya ide",
        "Siapkan proyek",
    ]);
    tui.click(&home, "Siapkan proyek");
    tui.page("Siapkan proyek", "› Siapkan folder ini");
    tui.key(ENTER);
    tui.page("Inisialisasi proyek", "Enter");
    tui.key(b"\tReading\r");
    tui.page("Pratinjau · Persiapan proyek", "Enter Tindakan");
    assert!(!root.join("biner.toml").exists());

    tui.key(TAB);
    tui.page("Pratinjau · Persiapan proyek", "› Buat berkas proyek");
    tui.key(ENTER);
    tui.confirm("Buat berkas proyek");
    tui.key(ENTER);
    tui.page("Pratinjau · Persiapan proyek", "› Buat berkas proyek");
    assert!(!root.join("biner.toml").exists());
    tui.key(ENTER);
    tui.confirm("Buat berkas proyek");
    tui.key(CONFIRM);
    tui.page("Proyek disiapkan", "› Rencanakan sprint pertama");
    assert!(root.join("biner.toml").is_file());

    tui.key(ENTER);
    tui.page("Semua sprint", "› Rencanakan sprint baru");
    tui.key(ENTER);
    tui.page("Rencanakan sprint baru", "Judul tugas 01");
    tui.key(b"Import\t\t\t\t\tRead a list\r");
    tui.show(&[
        "Konfirmasi  /  Rencanakan sprint baru",
        "Simpan sebagai rencana. Sprint belum dimulai.",
        "› Batal",
    ]);
    assert!(!root.join("docs/sprints/sprint-001").exists());
    tui.key(CONFIRM);
    tui.show(&[
        "Sprint direncanakan · sprint-001",
        "Rencana disimpan. Sprint belum dimulai.",
        "› Buka sprint",
    ]);
    let planned = next();
    assert_eq!(planned["project_state"], "planned");
    assert_eq!(planned["progress"]["verified"], 0);
    assert_eq!(sprint()["sprint"]["tasks"][0]["status"], "todo");
    tui.key(ENTER);
    tui.page("Sprint sprint-001", "› Mulai sprint ini");

    tui.key(ENTER);
    tui.confirm("Mulai sprint ini");
    let spec = root.join("docs/sprints/sprint-001/SPEC.md");
    let edited = fs::read_to_string(&spec).unwrap() + "\nConcurrent scope note.\n";
    fs::write(&spec, &edited).unwrap();
    tui.key(CONFIRM);
    tui.show(&["Proyek berubah.", "› Mulai sprint ini"]);
    let after_reject = next();
    assert_ne!(after_reject["revision"], planned["revision"]);
    assert_eq!(after_reject["project_state"], "planned");
    assert_eq!(fs::read_to_string(spec).unwrap(), edited);

    tui.key(ENTER);
    tui.confirm("Mulai sprint ini");
    assert_eq!(next()["project_state"], "planned");
    tui.key(CONFIRM);
    tui.show(&["› Buka sprint"]);
    assert_eq!(next()["project_state"], "active");
    tui.key(ENTER);
    tui.page("Sprint sprint-001", "› Buka tugas");
    tui.key(ENTER);
    tui.page("Tugas 01 · Read a list", "› Mulai tugas");
    assert_eq!(next()["task_status"], "todo");
    tui.key(b"o");
    tui.page("Konteks OMP", "Hanya konteks");
    assert_eq!(next()["implementation_authorized"], false);
    tui.key(TAB);
    tui.show(&[
        "BINER  /  Konteks OMP",
        "› Periksa berkas proyek",
        "Periksa instruksi untuk OMP",
    ]);
    tui.key(ESC);
    tui.page("Tugas 01 · Read a list", "› Mulai tugas");

    tui.key(ENTER);
    tui.confirm("Mulai tugas");
    assert_eq!(next()["task_status"], "todo");
    tui.key(CONFIRM);
    tui.page("Tugas dimulai · Read a list", "› Buka tugas");
    tui.key(ENTER);
    tui.page("Tugas 01 · Read a list", "› Siapkan instruksi untuk OMP");
    tui.key(ENTER);
    tui.page("Konteks OMP", "Siap dikerjakan");
    assert_eq!(next()["implementation_authorized"], true);
    tui.key(TAB);
    tui.page("Konteks OMP", "› Siapkan instruksi untuk OMP");
    tui.key(ESC);
    let task_page = tui.page("Tugas 01 · Read a list", "› Siapkan instruksi untuk OMP");

    // The form records a real prior check, and never runs it or accepts the task.
    let evidence = root.join("check.log");
    let check = || {
        Command::new("/bin/sh")
            .args(["-c", "grep -q imported check.log"])
            .current_dir(root)
            .status()
            .unwrap()
            .code()
            .unwrap()
    };
    fs::write(&evidence, "No rows").unwrap();
    let failed = check();
    assert_ne!(failed, 0);
    tui.click(&task_page, "Catat hasil pengujian");
    tui.page("Catat hasil pengujian tugas", "Enter Tinjau");
    tui.key(
        format!("grep -q imported check.log\tcheck.log\tNo rows imported\t{failed}\r").as_bytes(),
    );
    tui.confirm("Catat hasil pengujian tugas");
    tui.key(CONFIRM);
    tui.page("Pengujian tugas gagal · Read a list", "› Buka tugas");
    let with_failure = sprint();
    let failed_task = &with_failure["sprint"]["tasks"][0];
    assert_eq!(failed_task["status"], "doing");
    assert_eq!(failed_task["result"]["exit_code"], failed);
    assert_eq!(next()["progress"]["verified"], 0);

    tui.key(ENTER);
    tui.page("Tugas 01 · Read a list", "› Catat hasil pengujian");
    tui.key(ENTER);
    tui.page("Catat hasil pengujian tugas", "Enter Tinjau");
    fs::write(&evidence, "One row imported").unwrap();
    let passed = check();
    assert_eq!(passed, 0);
    tui.key(
        format!("grep -q imported check.log\tcheck.log\tOne row imported\t{passed}\r").as_bytes(),
    );
    tui.confirm("Catat hasil pengujian tugas");
    tui.key(CONFIRM);
    tui.page("Hasil pengujian dicatat · Read a list", "› Buka tugas");
    assert_eq!(next()["task_status"], "doing");
    assert_eq!(next()["progress"]["verified"], 0);
    tui.key(ENTER);
    tui.page("Tugas 01 · Read a list", "› Tinjau dan terima tugas");
    tui.key(ENTER);
    tui.confirm("Tinjau dan terima tugas");
    assert_eq!(next()["progress"]["verified"], 0);
    tui.key(CONFIRM);
    tui.page("Tugas diterima · Read a list", "› Buka sprint");
    let accepted = next();
    assert_eq!(accepted["progress"]["verified"], 1);
    assert_eq!(accepted["phase"], "qa");

    tui.key(ENTER);
    tui.page("Sprint sprint-001", "› Catat hasil pengujian sprint");
    tui.key(ENTER);
    tui.page("Catat hasil pengujian sprint", "Enter Tinjau");
    let qa_exit = check();
    assert_eq!(qa_exit, 0);
    tui.key(
        format!("grep -q imported check.log\tcheck.log\tImport regression passed\t{qa_exit}\r")
            .as_bytes(),
    );
    tui.confirm("Catat hasil pengujian sprint");
    assert_eq!(next()["phase"], "qa");
    tui.key(CONFIRM);
    tui.page("Pengujian sprint lulus · sprint-001", "› Buka sprint");
    assert_eq!(next()["phase"], "review");

    tui.key(ENTER);
    tui.page("Sprint sprint-001", "› Tinjau bukti pengujian sprint");
    tui.key(ENTER);
    tui.page("check.log", "One row imported");
    tui.key(ESC);
    let review = tui.page("Sprint sprint-001", "Tutup sprint secara lokal");
    tui.click(&review, "Tutup sprint secara lokal");
    tui.page("Tutup sprint secara lokal", "Enter Tinjau");
    tui.key(b"Imported locally\r");
    tui.confirm("Tutup sprint secara lokal");
    assert_eq!(next()["project_state"], "active");
    tui.key(CONFIRM);
    tui.page("Sprint ditutup · sprint-001", "Tinjau hasil dan rencanakan");
    assert_eq!(next()["project_state"], "completed");
    assert_eq!(sprint()["sprint"]["outcome"], "Imported locally");
    assert!(!root.join("docs/sprints/sprint-001-next").exists());
    tui.restores_and_exits(CTRL_C);
}
