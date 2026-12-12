use crate::{
    build::{self, CacheError},
    build_process,
    build_report::{Diagnostic, FailureCode, Stream},
};
use clap::{Args, ValueEnum};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Args)]
pub(crate) struct Common {
    /// Select a project directory or an Xcode bundle.
    #[arg(long, value_name = "PATH")]
    pub project: Option<PathBuf>,
    /// Write one schema-versioned JSON report.
    #[arg(long)]
    pub json: bool,
    /// Bound the operation in seconds.
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..=3600), default_value_t = 900)]
    pub timeout: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    #[default]
    Primary,
    Peer,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Failed {
    pub code: &'static str,
    pub message: String,
    #[serde(skip)]
    pub blocked: bool,
    // Only sanitized, completed checks belong in a partial service observation.
    #[serde(skip)]
    pub partial_evidence: Option<Box<serde_json::Value>>,
}

impl Failed {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            blocked: false,
            partial_evidence: None,
        }
    }

    pub fn blocked(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            blocked: true,
            ..Self::new(code, message)
        }
    }
}

impl From<(FailureCode, String)> for Failed {
    fn from((code, message): (FailureCode, String)) -> Self {
        Self::new(
            match code {
                FailureCode::InvalidProject => "invalid_project",
                FailureCode::XcodeUnavailable => "xcode_unavailable",
                FailureCode::DestinationUnavailable => "destination_unavailable",
                FailureCode::CacheBusy => "cache_busy",
                FailureCode::SpawnError => "spawn_error",
                FailureCode::IoError => "io_error",
                FailureCode::Timeout => "timeout",
                FailureCode::Cancelled => "cancelled",
                FailureCode::XcodebuildFailed => "xcodebuild_failed",
            },
            message,
        )
    }
}

impl From<io::Error> for Failed {
    fn from(_: io::Error) -> Self {
        Self::new(
            "artifact_io",
            "Check local artifact paths, ownership, permissions and free space.",
        )
    }
}

impl From<CacheError> for Failed {
    fn from(error: CacheError) -> Self {
        match error {
            CacheError::Busy => Self::new(
                "cache_busy",
                "Another Biner operation owns the required lock. Retry when it finishes.",
            ),
            CacheError::Io => Self::new(
                "cache_io",
                "Check the private Biner cache ownership, permissions and free space.",
            ),
        }
    }
}

pub(crate) type Outcome<T = ()> = Result<T, Failed>;

#[derive(Serialize)]
pub(crate) struct Artifact {
    kind: &'static str,
    path: String,
}

#[derive(Serialize)]
pub(crate) struct Report<T> {
    schema_version: u8,
    cli_version: &'static str,
    command: &'static str,
    pub status: &'static str,
    duration_ms: u128,
    pub project_path: Option<String>,
    pub stage: &'static str,
    pub result: T,
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostics_truncated: bool,
    pub logs_truncated: bool,
    #[serde(skip)]
    pub text: Vec<String>,
    artifacts: Vec<Artifact>,
    failure: Option<Failed>,
}

impl<T: Serialize + Default> Report<T> {
    pub fn artifact(&mut self, kind: &'static str, path: &Path) {
        self.artifacts.push(Artifact {
            kind,
            path: build::path_text(path),
        });
    }

    pub fn perform(
        command: &'static str,
        common: &Common,
        operation: impl FnOnce(&mut Self, Deadline) -> Outcome,
    ) -> u8 {
        let start = Instant::now();
        let mut report = Self::new(command);
        report.failure = operation(
            &mut report,
            Deadline(start + Duration::from_secs(common.timeout)),
        )
        .err();
        let code = match &report.failure {
            Some(failure) if failure.blocked => {
                report.status = "BLOCKED";
                3
            }
            Some(_) => {
                report.status = "FAIL";
                1
            }
            None => 0,
        };
        report.duration_ms = start.elapsed().as_millis();
        if report.write(io::stdout().lock(), common.json).is_err() {
            eprintln!("Could not write the operation report.");
            return 1;
        }
        code
    }

    pub fn new(command: &'static str) -> Self {
        Self {
            schema_version: 1,
            cli_version: env!("CARGO_PKG_VERSION"),
            command,
            status: "PASS",
            duration_ms: 0,
            project_path: None,
            stage: "preflight",
            result: T::default(),
            diagnostics: Vec::new(),
            diagnostics_truncated: false,
            logs_truncated: false,
            text: Vec::new(),
            artifacts: Vec::new(),
            failure: None,
        }
    }

    fn write(&self, writer: impl Write, json: bool) -> io::Result<()> {
        let mut writer = io::BufWriter::new(writer);
        if json {
            serde_json::to_writer(&mut writer, self)?;
            writeln!(writer)?;
        } else {
            writeln!(
                writer,
                "{} {} · {} ({} ms)",
                self.command.to_ascii_uppercase(),
                self.status,
                self.stage,
                self.duration_ms
            )?;
            if let Some(failure) = &self.failure {
                writeln!(
                    writer,
                    "{}: {}",
                    failure.code,
                    crate::report::visible(&failure.message)
                )?;
            }
            for line in &self.text {
                writeln!(writer, "{}", crate::report::visible(line))?;
            }
            for artifact in &self.artifacts {
                writeln!(
                    writer,
                    "{}: {}",
                    artifact.kind,
                    crate::report::visible(&artifact.path)
                )?;
            }
        }
        writer.flush()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Deadline(pub Instant);

impl Deadline {
    pub fn left(self) -> Outcome<Duration> {
        self.0
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| Failed::new("timeout", "The operation deadline expired."))
    }

    pub fn capped(self, duration: Duration) -> Self {
        Self(self.0.min(Instant::now() + duration))
    }
}

pub(crate) struct Captured {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
}

pub(crate) fn capture(command: Command, deadline: Deadline, limit: usize) -> Outcome<Captured> {
    capture_with_stderr(command, deadline, limit, 0)
}

pub(crate) fn capture_with_stderr(
    command: Command,
    deadline: Deadline,
    limit: usize,
    stderr_limit: usize,
) -> Outcome<Captured> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut truncated = false;
    let mut ignored = false;
    let run = build_process::observe(
        command,
        deadline.left()?,
        io::sink(),
        &mut ignored,
        |stream, bytes| {
            if let Some(bytes) = bytes {
                let (output, capacity) = match stream {
                    Stream::Stdout => (&mut stdout, limit),
                    Stream::Stderr if stderr_limit != 0 => (&mut stderr, stderr_limit),
                    Stream::Stderr => return,
                };
                let count = bytes.len().min(capacity - output.len());
                output.extend_from_slice(&bytes[..count]);
                truncated |= count < bytes.len();
            }
        },
    );
    if let Some(code) = run.failure {
        return Err((code, "Native tool did not complete safely.".into()).into());
    }
    Ok(Captured {
        status: run.status.ok_or_else(|| {
            Failed::new(
                "native_status_missing",
                "Native tool exit status is unavailable.",
            )
        })?,
        stdout,
        stderr,
        truncated,
    })
}

pub(crate) fn json<T: DeserializeOwned>(
    output: &Captured,
    code: &'static str,
    advice: &'static str,
) -> Outcome<T> {
    if output.status.success()
        && !output.truncated
        && let Ok(value) = serde_json::from_slice(&output.stdout)
    {
        return Ok(value);
    }
    Err(Failed::new(code, advice))
}

pub(crate) fn owned_path(
    base: &Path,
    path: &Path,
    directory: bool,
) -> io::Result<std::fs::Metadata> {
    let tail = path.strip_prefix(base).map_err(io::Error::other)?;
    let mut at = base.to_path_buf();
    let mut parts = tail.components().peekable();
    if parts.peek().is_none() {
        return Err(io::Error::other("expected nested path"));
    }
    while let Some(std::path::Component::Normal(part)) = parts.next() {
        at.push(part);
        let m = at.symlink_metadata()?;
        let last = parts.peek().is_none();
        if m.uid() != unsafe { libc::geteuid() }
            || m.mode() & 0o022 != 0
            || if !last || directory {
                !m.is_dir()
            } else {
                !m.is_file() || m.nlink() != 1
            }
        {
            return Err(io::Error::other("unsafe artifact path"));
        }
        if last {
            return Ok(m);
        }
    }
    Err(io::Error::other("invalid artifact path"))
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn read_receipt<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    build::private_file(&file)?;
    let mut bytes = Vec::new();
    file.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 {
        return Err(io::Error::other("oversized receipt"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

pub(crate) fn save_receipt(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| io::Error::other("missing parent"))?,
    )?;
    serde_json::to_writer(tmp.as_file_mut(), value)?;
    if tmp.as_file().metadata()?.len() > 64 * 1024 {
        return Err(io::Error::other("oversized receipt"));
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    File::open(path.parent().unwrap())?.sync_all()
}
