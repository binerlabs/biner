use std::{
    collections::HashMap,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub const EMPTY: &str = "/var/empty";
pub(crate) const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
const SANDBOX: &str = "/usr/bin/sandbox-exec";
const LOCAL_GUARD: &str = r#"(version 1) (allow default) (deny file-write* (require-not (literal "/dev/null"))) (deny network*)"#;
const REMOTE_GUARD: &str =
    r#"(version 1) (allow default) (deny file-write* (require-not (literal "/dev/null")))"#;

#[derive(Clone, Copy, Default)]
pub enum Probe {
    #[default]
    Local,
    Apple,
    AppleLarge,
    Service,
    Remote,
}

impl Probe {
    fn limit(self) -> usize {
        if matches!(self, Self::AppleLarge) {
            4 * 1024 * 1024
        } else {
            1024 * 1024
        }
    }
    fn timeout(self) -> Duration {
        Duration::from_secs(match self {
            Self::Local | Self::Service => 3,
            Self::Apple | Self::AppleLarge => 6,
            Self::Remote => 8,
        })
    }
    fn guard(self) -> Option<&'static str> {
        match self {
            Self::Service => Some(LOCAL_GUARD),
            Self::Remote => Some(REMOTE_GUARD),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Missing,
    Spawn,
    Io,
    Timeout,
    Overflow,
}

pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub struct Tools {
    dirs: Vec<PathBuf>,
    path: OsString,
    root: Option<PathBuf>,
    developer: Option<PathBuf>,
    tools: HashMap<&'static str, Option<PathBuf>>,
}

impl Tools {
    pub fn new(root: Option<&Path>) -> Self {
        let mut dirs = Vec::new();
        for dir in
            env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|p| p.is_absolute())
        {
            if root.is_some_and(|r| dir.starts_with(r)) {
                continue;
            }
            if let Ok(dir) = dir.canonicalize()
                && dir.is_dir()
                && !root.is_some_and(|r| dir.starts_with(r))
                && !dirs.contains(&dir)
            {
                dirs.push(dir);
            }
        }
        // Child PATH cannot skip a single unsafe symlink. Drop any directory that
        // directly exposes a project-owned target, even under an unrelated name.
        dirs.retain(|dir| {
            root.is_none_or(|root| {
                fs::read_dir(dir).is_ok_and(|entries| {
                    entries.filter_map(Result::ok).all(|entry| {
                        !entry.file_type().is_ok_and(|t| t.is_symlink())
                            || !entry
                                .path()
                                .canonicalize()
                                .is_ok_and(|p| p.starts_with(root))
                    })
                })
            })
        });
        let path = env::join_paths(&dirs).unwrap_or_default();
        Self {
            dirs,
            path,
            root: root.map(Path::to_owned),
            developer: None,
            tools: HashMap::new(),
        }
    }

    pub fn set_developer(&mut self, selected: PathBuf) {
        self.developer = Some(selected);
    }
    pub fn excluded(&self, path: &Path) -> bool {
        self.root
            .as_ref()
            .is_some_and(|root| path.starts_with(root))
    }

    pub fn resolve(&mut self, name: &'static str) -> Option<&Path> {
        if !self.tools.contains_key(name) {
            let found = self.dirs.iter().find_map(|dir| {
                let path = dir.join(name).canonicalize().ok()?;
                (!self.excluded(&path) && executable(&path)).then_some(path)
            });
            self.tools.insert(name, found);
        }
        self.tools.get(name)?.as_deref()
    }

    pub fn run(
        &mut self,
        name: &'static str,
        args: &[impl AsRef<OsStr>],
        probe: Probe,
        vars: &[(&str, &OsStr)],
    ) -> Result<Output, Error> {
        self.resolve(name);
        let exe = self
            .tools
            .get(name)
            .and_then(Option::as_deref)
            .ok_or(Error::Missing)?;
        let mut command = if let Some(profile) = probe.guard() {
            let mut command = Command::new(SANDBOX);
            command.args(["-p", profile]).arg(exe);
            command
        } else {
            Command::new(exe)
        };
        command
            .args(args)
            .current_dir(EMPTY)
            .env_clear()
            .envs([
                ("PATH", self.path.as_os_str()),
                ("LC_ALL", OsStr::new("C")),
                ("NO_COLOR", OsStr::new("1")),
                ("CI", OsStr::new("1")),
                ("DO_NOT_TRACK", OsStr::new("1")),
                ("HOME", OsStr::new(EMPTY)),
                ("XDG_CONFIG_HOME", OsStr::new(EMPTY)),
                ("XDG_CACHE_HOME", OsStr::new(EMPTY)),
                ("XDG_STATE_HOME", OsStr::new(EMPTY)),
            ])
            .envs(vars.iter().copied());
        if matches!(probe, Probe::Apple | Probe::AppleLarge)
            && let Some(path) = &self.developer
        {
            command.env("DEVELOPER_DIR", path);
        }
        capture(command, probe.timeout(), probe.limit())
    }

    pub fn get(
        &mut self,
        name: &'static str,
        args: &[&str],
        probe: Probe,
    ) -> Result<Output, Error> {
        self.run(name, args, probe, &[])
    }
}

pub(crate) fn system_probe(
    executable: &Path,
    args: &[impl AsRef<OsStr>],
    probe: Probe,
    developer: Option<&Path>,
) -> Result<Output, Error> {
    let mut command = Command::new(executable);
    command.args(args).current_dir(EMPTY).env_clear().envs([
        ("PATH", SYSTEM_PATH),
        ("HOME", EMPTY),
        ("LC_ALL", "C"),
        ("NO_COLOR", "1"),
    ]);
    if let Some(developer) = developer {
        command.env("DEVELOPER_DIR", developer);
    }
    capture(command, probe.timeout(), probe.limit())
}

pub(crate) fn plist(
    path: &Path,
    probe: impl FnOnce(&[&OsStr]) -> Result<Output, Error>,
) -> Option<serde_json::Value> {
    if !path
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= Probe::AppleLarge.limit() as u64)
    {
        return None;
    }
    let args = ["-convert", "json", "-o", "-", "--"].map(OsStr::new);
    let out = probe(&[
        args[0],
        args[1],
        args[2],
        args[3],
        args[4],
        path.as_os_str(),
    ])
    .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

pub(crate) fn normalize_developer(
    override_path: Option<OsString>,
    selection: impl FnOnce() -> Option<PathBuf>,
    excluded: impl FnOnce(&Path) -> bool,
) -> Option<PathBuf> {
    let mut path = override_path
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(selection)?;
    if !path.is_absolute() {
        return None;
    }
    if path.extension().is_some_and(|ext| ext == "app") {
        path.push("Contents/Developer");
    }
    let path = path.canonicalize().ok()?;
    (path.is_dir() && !excluded(&path)).then_some(path)
}

pub fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub(crate) fn nonblocking(fd: RawFd) -> io::Result<()> {
    // Only borrowed, live pipe fds are passed here.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn drain<R: Read>(pipe: &mut Option<R>, output: &mut Vec<u8>, limit: usize) -> Result<(), Error> {
    let Some(reader) = pipe.as_mut() else {
        return Ok(());
    };
    let mut buf = [0; 16 * 1024];
    match reader.read(&mut buf) {
        Ok(0) => {
            *pipe = None;
        }
        Ok(n) if n > limit - output.len() => return Err(Error::Overflow),
        Ok(n) => output.extend_from_slice(&buf[..n]),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) => {}
        Err(_) => return Err(Error::Io),
    }
    Ok(())
}

fn capture(mut command: Command, timeout: Duration, limit: usize) -> Result<Output, Error> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|_| Error::Spawn)?;
    crate::profile::subprocess();
    let result = receive(&mut child, deadline, limit);
    if result.is_err() {
        // The group was created during spawn. The leader may have exited while a
        // descendant still owns a pipe; signal the group even in that case.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = child.wait();
    }
    result
}

fn receive(child: &mut Child, deadline: Instant, limit: usize) -> Result<Output, Error> {
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    nonblocking(out.as_ref().ok_or(Error::Io)?.as_raw_fd()).map_err(|_| Error::Io)?;
    nonblocking(err.as_ref().ok_or(Error::Io)?.as_raw_fd()).map_err(|_| Error::Io)?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(Error::Timeout)?;
        drain(&mut out, &mut stdout, limit)?;
        drain(&mut err, &mut stderr, 128 * 1024)?;
        if let Some(status) = child.try_wait().map_err(|_| Error::Io)?
            && out.is_none()
            && err.is_none()
        {
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
        let mut fds = [
            libc::pollfd {
                fd: out.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: err.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let millis = remaining.as_millis().clamp(1, 20) as libc::c_int;
        // fds contains two initialized pollfd values and remains live during poll.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) } < 0
            && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
        {
            return Err(Error::Io);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }
    #[test]
    fn capture_drains_both_pipes() {
        let result = capture(
            shell("printf 'out'; printf 'err' >&2"),
            Duration::from_secs(2),
            8,
        )
        .unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, b"out");
        assert_eq!(result.stderr, b"err");
    }
    #[test]
    fn deadline_applies_to_leader_and_descendant() {
        for script in [
            "/bin/sleep 5",
            "printf 'diagnostic' >&2; /bin/sleep 5 & exit 0",
        ] {
            let start = Instant::now();
            assert!(matches!(
                capture(shell(script), Duration::from_millis(100), 1024),
                Err(Error::Timeout)
            ));
            assert!(start.elapsed() < Duration::from_secs(2));
        }
    }
    #[test]
    fn output_is_capped() {
        assert!(matches!(
            capture(shell("printf 'overflow'"), Duration::from_secs(2), 4),
            Err(Error::Overflow)
        ));
        assert!(matches!(
            capture(
                shell("/bin/dd if=/dev/zero bs=1024 count=129 >&2"),
                Duration::from_secs(2),
                4
            ),
            Err(Error::Overflow)
        ));
    }
}
