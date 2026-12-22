use super::{
    Deadline, Path, Project, Script, Value, build, build_process, cache, failure, fs, io_error,
    json, operation, plan, private_read, process,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(clap::Subcommand)]
pub(super) enum Action {
    /// Run until stopped, cancelled or timed out.
    Start,
    /// Report the owned server's current session and readiness.
    Status,
    /// Ask the current Biner supervisor to terminate its own child group.
    Stop,
}

pub(super) struct Address {
    pub url: String,
    port: u16,
    path: String,
}

impl Address {
    pub(super) fn parse(url: &str) -> Result<Self, String> {
        let invalid = || {
            "Use a loopback URL of the form http://127.0.0.1:PORT/path (no credentials, query or fragment).".to_owned()
        };
        let tail = url.strip_prefix("http://127.0.0.1:").ok_or_else(invalid)?;
        let (port, path) = tail.split_once('/').unwrap_or((tail, ""));
        if url.len() > 1024
            || !port.bytes().all(|b| b.is_ascii_digit())
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b))
        {
            return Err(invalid());
        }
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|p| *p >= 1024)
            .ok_or_else(invalid)?;
        Ok(Self {
            url: format!("http://127.0.0.1:{port}/{path}"),
            port,
            path: format!("/{path}"),
        })
    }

    fn socket(&self) -> SocketAddr {
        (Ipv4Addr::LOCALHOST, self.port).into()
    }

    fn ready(&self, budget: Duration) -> bool {
        let time = budget.min(Duration::from_millis(200));
        if time.is_zero() {
            return false;
        }
        let Ok(mut stream) = TcpStream::connect_timeout(&self.socket(), time) else {
            return false;
        };
        if stream.set_read_timeout(Some(time)).is_err()
            || stream.set_write_timeout(Some(time)).is_err()
            || write!(
                stream,
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                self.path, self.port
            )
            .is_err()
        {
            return false;
        }
        // Read a bounded status line, including when the socket fragments it.
        let end = Instant::now() + time;
        let mut buf = [0; 128];
        let mut len = 0;
        while len < buf.len() {
            let Some(left) = end.checked_duration_since(Instant::now()) else {
                return false;
            };
            if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
                return false;
            }
            let Ok(n) = stream.read(&mut buf[len..]) else {
                return false;
            };
            if n == 0 {
                return false;
            }
            len += n;
            if let Some(line) = buf[..len]
                .split_inclusive(|b| *b == b'\n')
                .next()
                .filter(|line| line.ends_with(b"\n"))
            {
                let status = line.split(|b| *b == b' ').nth(1);
                return line.starts_with(b"HTTP/1.")
                    && status.is_some_and(|s| {
                        s.len() == 3
                            && (b'2'..=b'3').contains(&s[0])
                            && s[1..].iter().all(u8::is_ascii_digit)
                    });
            }
        }
        false
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Session {
    schema: u8,
    id: String,
    url: String,
    ready: bool,
}

enum Lifecycle {
    Stopped,
    Starting,
    Owned(Session),
}

fn current(dir: &Path) -> Result<Lifecycle, String> {
    let file = match private_read(&dir.join("dev.lock")) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Lifecycle::Stopped),
        Err(e) => return Err(io_error(e)),
    };
    match build::lock_file(file) {
        Ok(_free) => Ok(Lifecycle::Stopped),
        Err(build::CacheError::Busy) => match operation::read_receipt::<Session>(
            &dir.join("dev.json"),
        ) {
            Ok(session) if session.schema == 1 && session.id.len() == 64 => {
                Ok(Lifecycle::Owned(session))
            }
            Ok(_) => Err(
                "Invalid Web development session. Stop the owning Biner command before retrying."
                    .into(),
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Lifecycle::Starting),
            Err(e) => Err(io_error(e)),
        },
        Err(build::CacheError::Io) => Err("Could not inspect the Web development lock.".into()),
    }
}

pub(super) fn status(root: &Path) -> Result<Value, String> {
    let host = plan::host().map_err(failure)?;
    let current = cache(&host, root, false)?
        .map(|dir| current(&dir))
        .transpose()?
        .unwrap_or(Lifecycle::Stopped);
    let (state, url) = match current {
        Lifecycle::Owned(s) => (if s.ready { "ready" } else { "starting" }, Some(s.url)),
        Lifecycle::Starting => ("starting", None),
        Lifecycle::Stopped => ("stopped", None),
    };
    Ok(
        json!({"operation":"dev status","platform":"Web","state":state,"url":url,
        "text":format!("Web development server: {state}.")}),
    )
}

pub(super) fn stop(root: &Path, deadline: Deadline) -> Result<Value, String> {
    let host = plan::host().map_err(failure)?;
    if let Some(dir) = cache(&host, root, false)? {
        let deadline = deadline.capped(Duration::from_secs(5));
        let sleep = |message| -> Result<(), String> {
            let left = deadline.left().map_err(|_| message)?;
            thread::sleep(left.min(Duration::from_millis(25)));
            Ok(())
        };
        let session = loop {
            match current(&dir)? {
                Lifecycle::Starting => {
                    sleep("The Biner supervisor has not published its session yet. Retry stop.")?
                }
                Lifecycle::Owned(session) => break Some(session),
                Lifecycle::Stopped => break None,
            }
        };
        if let Some(session) = session {
            operation::save_receipt(&dir.join("dev-stop.json"), &session.id).map_err(io_error)?;
            while matches!(current(&dir)?, Lifecycle::Owned(s) if s.id == session.id) {
                sleep("Stop requested; the owning Biner session has not yet exited.")?;
            }
        }
    }
    Ok(
        json!({"operation":"dev stop","platform":"Web","state":"stopped","text":"No matching Biner Web development session remains."}),
    )
}

// The unreaped child reserves its process group identifier until cleanup.
struct OwnedChild(Child);

impl OwnedChild {
    fn exited(&self) -> io::Result<bool> {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let code = unsafe {
            libc::waitid(
                libc::P_PID,
                self.0.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if code < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(err)
            };
        }
        Ok(unsafe { info.si_pid() } != 0)
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        unsafe { libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

const LOG_LIMIT: usize = 8 * 1024 * 1024;

struct SessionFile(std::path::PathBuf);

impl Drop for SessionFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn start(project: &Project<'_>, json_mode: bool) -> Result<Value, String> {
    let mut command = project.required(Script::Dev, None)?;
    let _signals = build_process::Signals::install().map_err(io_error)?;
    let dir = project.cache()?;
    let _lock = build::exclusive_lock(&dir.join("dev.lock")).map_err(|e| failure(e.into()))?;
    let state_path = dir.join("dev.json");
    let _state_guard = SessionFile(state_path.clone());
    let listener = TcpListener::bind(project.ready.socket()).map_err(|_| "The Web readiness port is unavailable. Stop the existing server or select a free loopback port.")?;
    let home = project.child_environment(&mut command)?;
    let mut session = Session {
        schema: 1,
        id: plan::hash(home.path().as_os_str().as_encoded_bytes()),
        url: project.ready.url.clone(),
        ready: false,
    };
    let log_path = dir.join("dev.log");
    let mut log = tempfile::NamedTempFile::new_in(&dir)
        .map_err(io_error)?
        .persist(&log_path)
        .map_err(|e| io_error(e.error))?;
    operation::save_receipt(&state_path, &session).map_err(io_error)?;
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    drop(listener);
    let mut child = OwnedChild(command.spawn().map_err(io_error)?);
    let mut stdout = child
        .0
        .stdout
        .take()
        .ok_or("Cannot capture Web dev stdout.")?;
    let mut stderr = child
        .0
        .stderr
        .take()
        .ok_or("Cannot capture Web dev stderr.")?;
    process::nonblocking(stdout.as_raw_fd()).map_err(io_error)?;
    process::nonblocking(stderr.as_raw_fd()).map_err(io_error)?;
    let mut written = 0;
    let mut truncated = false;
    let mut buf = [0; 16 * 1024];
    let stop_path = dir.join("dev-stop.json");
    let mut next_probe = Instant::now();
    let ready_deadline = project.deadline.capped(Duration::from_secs(45));
    let (state, failed) = loop {
        for pipe in [&mut stdout as &mut dyn Read, &mut stderr] {
            for _ in 0..4 {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let count = n.min(LOG_LIMIT - written);
                        log.write_all(&buf[..count]).map_err(io_error)?;
                        written += count;
                        truncated |= count != n;
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        break;
                    }
                    Err(e) => return Err(io_error(e)),
                }
            }
        }
        if build_process::cancelled() {
            break ("cancelled", true);
        }
        match operation::read_receipt::<String>(&stop_path) {
            Ok(id) if id == session.id => break ("stopped", false),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(io_error(e)),
        }
        if child.exited().map_err(io_error)? {
            break ("exited", true);
        }
        let Ok(left) = project.deadline.left() else {
            break ("timed_out", true);
        };
        if !session.ready {
            let Ok(remaining) = ready_deadline.left() else {
                break ("readiness_failed", true);
            };
            if Instant::now() >= next_probe {
                if project.ready.ready(remaining) {
                    session.ready = true;
                    operation::save_receipt(&state_path, &session).map_err(io_error)?;
                    if !json_mode {
                        eprintln!("Web development server ready: {}", session.url);
                    }
                }
                next_probe = Instant::now() + Duration::from_millis(100);
            }
        }
        thread::sleep(left.min(Duration::from_millis(25)));
    };
    drop(child);
    Ok(
        json!({"operation":"dev start","platform":"Web","state":state,"url":session.url,"ready":session.ready,"failed":failed,
        "log":log_path,"log_truncated":truncated,"text":format!("Web development server {state}. Log: {}", log_path.display())}),
    )
}
