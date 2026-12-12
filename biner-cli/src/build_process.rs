use crate::{
    build_report::{Evidence, FailureCode, Stream},
    process::{self, EMPTY, SYSTEM_PATH},
};
use std::{
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(all(test, target_os = "macos"))]
#[path = "build_runner_tests.rs"]
mod tests;

const LOG_LIMIT: usize = 32 * 1024 * 1024;
const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
// Signal dispositions are process-wide. Concurrent readers share one installation
// and one cancellation epoch; never hold this mutex while waiting for a child.
static SIGNAL_SCOPE: Mutex<(usize, Vec<libc::sigaction>)> = Mutex::new((0, Vec::new()));
static CANCELLED: AtomicBool = AtomicBool::new(false);

extern "C" fn cancel(_: libc::c_int) {
    CANCELLED.store(true, Ordering::Relaxed);
}

pub(crate) struct Signals;

pub(crate) fn cancelled() -> bool {
    CANCELLED.load(Ordering::Relaxed)
}

fn restore(old: &mut Vec<libc::sigaction>) {
    for (sig, action) in SIGNALS.into_iter().zip(old.drain(..)).rev() {
        unsafe { libc::sigaction(sig, &action, std::ptr::null_mut()) };
    }
}

impl Signals {
    pub(crate) fn install() -> io::Result<Self> {
        let mut scope = SIGNAL_SCOPE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if scope.0 == 0 {
            CANCELLED.store(false, Ordering::Relaxed);
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = cancel as *const () as libc::sighandler_t;
            unsafe { libc::sigemptyset(&mut action.sa_mask) };
            for sig in SIGNALS {
                let mut old = action;
                if unsafe { libc::sigaction(sig, &action, &mut old) } < 0 {
                    let error = io::Error::last_os_error();
                    restore(&mut scope.1);
                    return Err(error);
                }
                scope.1.push(old);
            }
        }
        scope.0 += 1;
        Ok(Self)
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        let mut scope = SIGNAL_SCOPE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        scope.0 -= 1;
        if scope.0 == 0 {
            restore(&mut scope.1);
        }
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn cleanup(&mut self) -> (Option<ExitStatus>, bool) {
        let Some(mut child) = self.0.take() else {
            return (None, false);
        };
        // Do not reap before this signal: the unreaped leader reserves the PGID.
        let pid = child.id();
        let rc = unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        let kill_failed = rc < 0
            && match io::Error::last_os_error().raw_os_error() {
                Some(libc::ESRCH) => false,
                #[cfg(target_os = "macos")]
                Some(libc::EPERM) => !only_exited_leader(pid),
                _ => true,
            };
        let status = child.wait().ok();
        (status, kill_failed || status.is_none())
    }
}

#[cfg(target_os = "macos")]
fn only_exited_leader(pid: u32) -> bool {
    // Darwin returns EPERM for a group containing just its unreaped leader.
    // An undersized result proves no other member was present; any extra member
    // or inspection error leaves EPERM a cleanup failure.
    const PROC_PGRP_ONLY: u32 = 2; // sys/proc_info.h
    let mut members = [0 as libc::pid_t; 2];
    let bytes = unsafe {
        libc::proc_listpids(
            PROC_PGRP_ONLY,
            pid,
            members.as_mut_ptr().cast(),
            std::mem::size_of_val(&members) as libc::c_int,
        )
    };
    bytes == std::mem::size_of::<libc::pid_t>() as libc::c_int
        && members[0] == pid as libc::pid_t
        && terminated(pid).unwrap_or(false)
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

pub(crate) struct Execution {
    pub status: Option<ExitStatus>,
    pub failure: Option<FailureCode>,
}

pub(crate) fn command(executable: &Path, developer: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(executable);
    cmd.env_clear()
        .current_dir(EMPTY)
        .envs([("PATH", SYSTEM_PATH), ("LC_ALL", "C"), ("NO_COLOR", "1")])
        .env("DEVELOPER_DIR", developer)
        .env("HOME", home);
    cmd
}

pub(crate) fn execute(
    cmd: Command,
    timeout: Duration,
    log: impl Write,
    evidence: &mut Evidence,
) -> Execution {
    let mut log_truncated = false;
    let mut streams_closed = 0;
    let run = observe(cmd, timeout, log, &mut log_truncated, |stream, bytes| {
        if let Some(bytes) = bytes {
            evidence.ingest(stream, bytes);
        } else {
            streams_closed += 1;
            evidence.eof(stream);
        }
    });
    evidence.log_truncated |= log_truncated;
    evidence.diagnostics_truncated |= run.status.is_some() && streams_closed != 2;
    run
}

pub(crate) fn observe(
    cmd: Command,
    timeout: Duration,
    log: impl Write,
    log_truncated: &mut bool,
    mut observe: impl FnMut(Stream, Option<&[u8]>),
) -> Execution {
    observe_until(cmd, timeout, log, log_truncated, |stream, bytes| {
        observe(stream, bytes);
        false
    })
}

pub(crate) fn observe_until(
    mut cmd: Command,
    timeout: Duration,
    mut log: impl Write,
    log_truncated: &mut bool,
    mut observe: impl FnMut(Stream, Option<&[u8]>) -> bool,
) -> Execution {
    let not_started = |code| Execution {
        status: None,
        failure: Some(code),
    };
    let Ok(_signals) = Signals::install() else {
        return not_started(FailureCode::IoError);
    };
    if CANCELLED.load(Ordering::Relaxed) {
        return not_started(FailureCode::Cancelled);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let deadline = Instant::now() + timeout;
    let Ok(child) = cmd.spawn() else {
        return not_started(FailureCode::SpawnError);
    };
    crate::profile::subprocess();
    let mut guard = ChildGuard(Some(child));
    let child = guard.0.as_mut().unwrap();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut pipes = [
        stdout.as_mut().map(|p| p as &mut dyn Pipe),
        stderr.as_mut().map(|p| p as &mut dyn Pipe),
    ];
    let mut failure = receive(
        &mut pipes,
        child.id(),
        deadline,
        &mut log,
        log_truncated,
        &mut observe,
    )
    .err();
    drop((stdout, stderr));
    let (status, cleanup_failed) = guard.cleanup();
    let flush_failed = log.flush().is_err();
    if failure.is_none() {
        if cleanup_failed || flush_failed {
            failure = Some(FailureCode::IoError);
        } else if CANCELLED.load(Ordering::Relaxed) {
            failure = Some(FailureCode::Cancelled);
        }
    }
    Execution { status, failure }
}

trait Pipe: Read + AsRawFd {}
impl<T: Read + AsRawFd> Pipe for T {}

fn receive(
    pipes: &mut [Option<&mut dyn Pipe>; 2],
    pid: u32,
    deadline: Instant,
    log: &mut impl Write,
    log_truncated: &mut bool,
    observe: &mut impl FnMut(Stream, Option<&[u8]>) -> bool,
) -> Result<(), FailureCode> {
    let mut log_left = LOG_LIMIT;
    let mut buf = [0; 16 * 1024];
    for pipe in pipes.iter() {
        process::nonblocking(pipe.as_ref().ok_or(FailureCode::IoError)?.as_raw_fd())
            .map_err(|_| FailureCode::IoError)?;
    }
    loop {
        if CANCELLED.load(Ordering::Relaxed) {
            return Err(FailureCode::Cancelled);
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(FailureCode::Timeout)?;
        if pipes.iter().all(Option::is_none) && terminated(pid).map_err(|_| FailureCode::IoError)? {
            return Ok(());
        }
        let mut fds = pipes.each_ref().map(|pipe| libc::pollfd {
            fd: pipe.as_ref().map_or(-1, |p| p.as_raw_fd()),
            events: libc::POLLIN,
            revents: 0,
        });
        let ms = remaining.as_millis().clamp(1, 20) as libc::c_int;
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(FailureCode::IoError);
        }
        if CANCELLED.load(Ordering::Relaxed) || Instant::now() >= deadline {
            continue;
        }
        for ((pipe, fd), stream) in pipes
            .iter_mut()
            .zip(fds)
            .zip([Stream::Stdout, Stream::Stderr])
        {
            if fd.revents == 0 {
                continue;
            }
            if fd.revents & libc::POLLNVAL != 0 {
                return Err(FailureCode::IoError);
            }
            let Some(reader) = pipe else { continue };
            match reader.read(&mut buf) {
                Ok(0) => {
                    *pipe = None;
                    if observe(stream, None) {
                        return Ok(());
                    }
                }
                Ok(n) => {
                    let saved = n.min(log_left);
                    *log_truncated |= saved < n;
                    if saved != 0 {
                        log.write_all(&buf[..saved])
                            .map_err(|_| FailureCode::IoError)?;
                        log_left -= saved;
                    }
                    if observe(stream, Some(&buf[..n])) {
                        return Ok(());
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) => {}
                Err(_) => return Err(FailureCode::IoError),
            }
        }
    }
}

fn terminated(pid: u32) -> io::Result<bool> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if rc < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(error);
    }
    Ok(unsafe { info.si_pid() } != 0)
}
