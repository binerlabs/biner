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
            .env("TERM", "xterm-256color")
            .env("NO_COLOR", "1")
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
fn bare_tui_keeps_resume_disabled_and_handles_resize_escape_and_ctrl_c() {
    let root = tempfile::tempdir().unwrap();
    let mut tui = Session::start(root.path(), false, None);
    tui.see("BINER  /  Home");
    tui.see("Resume sprint (unavailable)");
    tui.key(b"\x1b[A");
    tui.key(ENTER);
    tui.see("Only an eligible active or paused sprint can resume");
    tui.resize(112, 28);
    tui.see("Details");
    tui.key(b"m");
    tui.see("BINER  /  Workflow map");
    tui.key(ESC);
    tui.see("BINER  /  Home");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    tui.restores_and_exits(b"\x03");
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
    tui.see("BINER  /  Home");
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
    tui.see("BINER  /  Result · discover");
    let fallback = fs::read_to_string(root.join("fallback.md")).unwrap();
    assert!(fallback.contains("Local indie makers"));

    tui.key(b"h");
    tui.see("BINER  /  Home");
    tui.key(ENTER);
    tui.see("BINER  /  Discovery");
    tui.key(b"l");
    tui.see("BINER  /  Prompt Library");
    tui.key(b"e");
    tui.see("BINER  /  Result · prompts");
    tui.key(b"e");
    tui.see(LEAVE);
    tui.see("Returned from editor; workspace reloaded.");
    let library = fs::read_to_string(root.join("docs/prompts/LIBRARY.json")).unwrap();
    assert!(library.ends_with("\n \n"));
    assert!(serde_json::from_str::<serde_json::Value>(&library).is_ok());
    tui.key(b"h");
    tui.see("BINER  /  Home");
    tui.restores_and_exits(ESC);
}
