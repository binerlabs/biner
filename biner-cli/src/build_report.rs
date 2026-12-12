use crate::report::visible;
use serde::Serialize;
use std::{
    borrow::Cow,
    ffi::OsStr,
    fmt,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

const LINE_LIMIT: usize = 16 * 1024;
const FIELD_LIMIT: usize = 2 * 1024;
const PER_SEVERITY_LIMIT: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureCode {
    InvalidProject,
    XcodeUnavailable,
    DestinationUnavailable,
    CacheBusy,
    SpawnError,
    IoError,
    Timeout,
    Cancelled,
    XcodebuildFailed,
}

impl FailureCode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::InvalidProject => "invalid_project",
            Self::XcodeUnavailable => "xcode_unavailable",
            Self::DestinationUnavailable => "destination_unavailable",
            Self::CacheBusy => "cache_busy",
            Self::SpawnError => "spawn_error",
            Self::IoError => "io_error",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::XcodebuildFailed => "xcodebuild_failed",
        }
    }
}

#[derive(Serialize)]
struct Failure {
    code: FailureCode,
    message: String,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum Status {
    Pass,
    Fail,
}

#[derive(Serialize)]
pub(crate) struct BuildReport {
    schema_version: u8,
    cli_version: &'static str,
    command: &'static str,
    status: Status,
    pub project_path: Option<String>,
    pub scheme: Option<String>,
    configuration: &'static str,
    pub destination_udid: Option<String>,
    pub duration_ms: u128,
    pub xcodebuild_exit_code: Option<i32>,
    pub derived_data_path: Option<String>,
    pub app_path: Option<String>,
    pub log_path: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
    pub(crate) error_count: usize,
    pub(crate) warning_count: usize,
    pub(crate) diagnostics_truncated: bool,
    pub(crate) log_truncated: bool,
    failure: Option<Failure>,
}

impl BuildReport {
    pub(crate) fn new() -> Self {
        Self {
            schema_version: 1,
            cli_version: env!("CARGO_PKG_VERSION"),
            command: "build",
            status: Status::Fail,
            project_path: None,
            scheme: None,
            configuration: "Debug",
            destination_udid: None,
            duration_ms: 0,
            xcodebuild_exit_code: None,
            derived_data_path: None,
            app_path: None,
            log_path: None,
            diagnostics: Vec::new(),
            error_count: 0,
            warning_count: 0,
            diagnostics_truncated: false,
            log_truncated: false,
            failure: None,
        }
    }

    pub(crate) fn pass(&mut self) {
        self.status = Status::Pass;
    }

    pub(crate) fn fail(&mut self, code: FailureCode, message: String) {
        self.status = Status::Fail;
        self.failure = Some(Failure { code, message });
    }

    pub(crate) fn record(&mut self, evidence: Evidence<'_>) {
        self.error_count = evidence.errors.len();
        self.warning_count = evidence.warnings.len();
        self.diagnostics_truncated = evidence.diagnostics_truncated;
        self.log_truncated = evidence.log_truncated;
        self.diagnostics = evidence.errors;
        self.diagnostics.extend(evidence.warnings);
    }

    pub(crate) fn redact_destination(&mut self, pin: &str) {
        for diagnostic in &mut self.diagnostics {
            if let Some(file) = &mut diagnostic.file {
                redact_pin(file, pin);
            }
            redact_pin(&mut diagnostic.message, pin);
        }
    }

    pub(crate) fn exit_code(&self) -> u8 {
        u8::from(matches!(self.status, Status::Fail))
    }

    pub(crate) fn write(&self, writer: impl Write, json: bool) -> io::Result<()> {
        crate::profile::outcome(
            if self.exit_code() == 0 {
                "PASS"
            } else {
                "FAIL"
            },
            self.failure.as_ref().map(|f| f.code.label()),
        );
        let mut writer = io::BufWriter::new(writer);
        if json {
            if crate::profile::compact() {
                crate::compact::write(&mut writer, self, self.exit_code())?;
            } else {
                serde_json::to_writer(&mut writer, self)?;
            }
            writeln!(writer)?;
        } else {
            let status = match self.status {
                Status::Pass => "PASS",
                Status::Fail => "FAIL",
            };
            write!(writer, "BUILD {status} ({} ms)", self.duration_ms)?;
            if let Some(scheme) = &self.scheme {
                write!(writer, " · {}", visible(scheme))?;
            }
            write!(writer, " · {}", self.configuration)?;
            if let Some(udid) = &self.destination_udid {
                write!(writer, " · {}", visible(udid))?;
            }
            writeln!(writer)?;
            writeln!(
                writer,
                "{} error(s), {} warning(s)",
                self.error_count, self.warning_count
            )?;
            if let Some(failure) = &self.failure {
                writeln!(writer, "{}", visible(&failure.message))?;
            }
            for (label, path) in [
                ("DerivedData", &self.derived_data_path),
                ("App", &self.app_path),
                ("Log", &self.log_path),
            ] {
                if let Some(path) = path {
                    writeln!(writer, "{label}: {}", visible(path))?;
                }
            }
            if self.diagnostics_truncated || self.log_truncated || self.diagnostics.len() > 8 {
                writeln!(
                    writer,
                    "Output limited: diagnostics {}, log {}.",
                    if self.diagnostics_truncated {
                        "partial"
                    } else if self.diagnostics.len() > 8 {
                        "limited to eight in text"
                    } else {
                        "unchanged"
                    },
                    if self.log_truncated {
                        "capped at 32 MiB"
                    } else {
                        "not capped"
                    }
                )?;
            }
            for diagnostic in self.diagnostics.iter().take(8) {
                writeln!(writer, "{diagnostic}")?;
            }
        }
        writer.flush()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Severity {
    Error,
    Warning,
}

#[derive(PartialEq, Eq, Serialize)]
pub(crate) struct Diagnostic {
    severity: Severity,
    file: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            f.write_str(file)?;
            if let Some(line) = self.line {
                write!(f, ":{line}")?;
                if let Some(column) = self.column {
                    write!(f, ":{column}")?;
                }
            }
            f.write_str(": ")?;
        }
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(f, "{severity}: {}", self.message)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Stream {
    Stdout,
    Stderr,
}

#[derive(Default)]
struct Line {
    bytes: Vec<u8>,
    tail: Vec<u8>,
    oversized: bool,
    private_key: bool,
}

pub(crate) struct Evidence<'a> {
    lines: [Line; 2],
    errors: Vec<Diagnostic>,
    warnings: Vec<Diagnostic>,
    product: Product<'a>,
    pub diagnostics_truncated: bool,
    pub log_truncated: bool,
}

impl<'a> Evidence<'a> {
    pub(crate) fn new(target: &str, project: &Path, derived: &'a Path) -> Self {
        Self {
            lines: Default::default(),
            errors: Vec::new(),
            warnings: Vec::new(),
            product: Product::new(target, project, derived),
            diagnostics_truncated: false,
            log_truncated: false,
        }
    }

    pub(crate) fn ingest(&mut self, stream: Stream, chunk: &[u8]) {
        let mut line = std::mem::take(&mut self.lines[stream as usize]);
        for piece in chunk.split_inclusive(|&b| b == b'\n') {
            let text = piece.strip_suffix(b"\n").unwrap_or(piece);
            let keep = text.len().min(LINE_LIMIT - line.bytes.len());
            line.bytes.extend_from_slice(&text[..keep]);
            if keep < text.len() {
                self.diagnostics_truncated = true;
                let tail_max = self
                    .product
                    .suffix
                    .as_ref()
                    .map_or(128, |s| (s.len() + 1).clamp(128, LINE_LIMIT));
                if !line.oversized {
                    line.oversized = true;
                    pem(&line.bytes, &mut line.private_key);
                    line.tail
                        .extend_from_slice(&line.bytes[LINE_LIMIT - tail_max..]);
                }
                let remaining = &text[keep..];
                // Detect PEM markers spanning a chunk boundary, even on discarded lines.
                let overlap = remaining.len().min(128);
                line.tail.extend_from_slice(&remaining[..overlap]);
                pem(&line.tail, &mut line.private_key);
                pem(remaining, &mut line.private_key);
                line.tail.extend_from_slice(&remaining[overlap..]);
                let drop = line.tail.len().saturating_sub(tail_max);
                line.tail.drain(..drop);
            }
            if piece.len() != text.len() {
                self.finish_line(stream, &mut line);
            }
        }
        self.lines[stream as usize] = line;
    }

    pub(crate) fn eof(&mut self, stream: Stream) {
        let mut line = std::mem::take(&mut self.lines[stream as usize]);
        if !line.bytes.is_empty() {
            self.finish_line(stream, &mut line);
        }
    }

    fn finish_line(&mut self, stream: Stream, line: &mut Line) {
        let text = line
            .bytes
            .strip_suffix(b"\r")
            .unwrap_or(&line.bytes)
            .trim_ascii_start();
        let potential_product = matches!(stream, Stream::Stdout) && text.starts_with(b"Validate ");
        if line.oversized {
            if potential_product
                && self.product.suffix.as_ref().is_some_and(|s| {
                    line.tail
                        .strip_suffix(b"\r")
                        .unwrap_or(&line.tail)
                        .ends_with(s)
                })
            {
                self.product.unavailable = true;
            }
        } else if !pem(text, &mut line.private_key) {
            if potential_product {
                self.product.observe(text);
            }
            let text = String::from_utf8_lossy(text);
            if let Some(diagnostic) = parse_diagnostic(&text, &mut self.diagnostics_truncated) {
                let list = match diagnostic.severity {
                    Severity::Error => &mut self.errors,
                    Severity::Warning => &mut self.warnings,
                };
                if !list.contains(&diagnostic) {
                    if list.len() == PER_SEVERITY_LIMIT {
                        self.diagnostics_truncated = true;
                    } else {
                        list.push(diagnostic);
                    }
                }
            }
        }
        line.bytes.clear();
        line.tail.clear();
        line.oversized = false;
    }

    pub(crate) fn app_path(&self) -> Option<PathBuf> {
        self.product.resolve()
    }
}

fn pem(bytes: &[u8], private: &mut bool) -> bool {
    let mut omit = *private;
    let mut rest = bytes;
    while let Some(index) = rest.windows(5).position(|w| w == b"-----") {
        rest = &rest[index + 5..];
        let Some((label, begin)) = rest
            .strip_prefix(b"BEGIN ")
            .map(|s| (s, true))
            .or_else(|| rest.strip_prefix(b"END ").map(|s| (s, false)))
        else {
            continue;
        };
        let Some(end) = label.iter().take(100).position(|b| *b == b'-') else {
            continue;
        };
        if label[end..].starts_with(b"-----") && label[..end].ends_with(b"PRIVATE KEY") {
            *private = begin;
            omit = true;
        }
    }
    omit
}

fn parse_diagnostic(text: &str, truncated: &mut bool) -> Option<Diagnostic> {
    let markers = [
        ("fatal error:", Severity::Error),
        ("error:", Severity::Error),
        ("warning:", Severity::Warning),
    ];
    let (severity, location, message) = if let Some((offset, marker, severity)) = markers
        .into_iter()
        .filter_map(|(marker, severity)| {
            let (offset, _) = text
                .match_indices(marker)
                .find(|(offset, _)| *offset == 0 || text[..*offset].ends_with(": "))?;
            Some((offset, marker, severity))
        })
        .min_by_key(|(offset, _, _)| *offset)
    {
        let prefix = text[..offset].strip_suffix(": ").unwrap_or_default();
        (severity, prefix, text[offset + marker.len()..].trim())
    } else if let Some(message) = text
        .strip_prefix("ld:")
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        (Severity::Error, "", message)
    } else if text.starts_with("Undefined symbols for architecture ")
        || text.starts_with("Could not resolve package dependencies")
    {
        (Severity::Error, "", text.trim_end())
    } else {
        return None;
    };
    if message.is_empty() {
        return None;
    }
    let (file, line, column) = location_parts(location);
    Some(Diagnostic {
        severity,
        file: file.map(|s| field(s, truncated)),
        line,
        column,
        message: field(message, truncated),
    })
}

fn location_parts(prefix: &str) -> (Option<&str>, Option<u32>, Option<u32>) {
    fn coordinate(value: &str) -> Option<(&str, Option<u32>)> {
        let (rest, number) = value.rsplit_once(':')?;
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some((rest, number.parse().ok().filter(|n| *n > 0)))
    }
    let (file, line, column) = if let Some((rest, last)) = coordinate(prefix) {
        if let Some((file, first)) = coordinate(rest) {
            (file, first, last.filter(|_| first.is_some()))
        } else {
            (rest, last, None)
        }
    } else {
        (prefix, None, None)
    };
    let looks_like_file = file.contains('/')
        || Path::new(file)
            .extension()
            .is_some_and(|ext| !ext.is_empty());
    if looks_like_file {
        (Some(file), line, column)
    } else {
        (None, None, None)
    }
}

impl Diagnostic {
    pub(crate) fn map_text(&mut self, transform: impl Fn(&str) -> String) {
        self.message = transform(&self.message);
        if let Some(file) = &mut self.file {
            *file = transform(file);
        }
    }
}

pub(crate) fn redact_pin(text: &mut String, pin: &str) {
    let mut start = 0;
    while let Some(index) = text.as_bytes()[start..]
        .windows(pin.len())
        .position(|bytes| bytes.eq_ignore_ascii_case(pin.as_bytes()))
    {
        let index = index + start;
        let replacement = "[private simulator]";
        text.replace_range(index..index + pin.len(), replacement);
        start = index + replacement.len();
    }
}

pub(crate) fn field(text: &str, truncated: &mut bool) -> String {
    if pem(text.as_bytes(), &mut false) {
        return REDACTED.into();
    }
    let redacted = redact(text);
    let escaped = visible(&redacted);
    if escaped.len() > FIELD_LIMIT {
        *truncated = true;
        return escaped[..escaped.floor_char_boundary(FIELD_LIMIT)].into();
    }
    match escaped {
        Cow::Owned(value) => value,
        Cow::Borrowed(_) => redacted.into_owned(),
    }
}

const REDACTED: &str = "[REDACTED]";

fn redact(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut output = String::new();
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        if i > 0 && word(bytes[i - 1]) {
            i += 1;
            continue;
        }
        let suffix = &bytes[i..];
        let found = uri_userinfo(suffix)
            .or_else(|| assignment(suffix))
            .or_else(|| auth_value(suffix))
            .or_else(|| {
                let prefix = [b"ghp_".as_slice(), b"github_pat_", b"xoxb-", b"xoxp-"]
                    .into_iter()
                    .find(|p| suffix.starts_with(p))?;
                let size = token_size(&suffix[prefix.len()..]);
                (size > 0).then_some((0, prefix.len() + size))
            });
        if let Some((start, end)) = found {
            output.push_str(&text[last..i + start]);
            output.push_str(REDACTED);
            i += end;
            last = i;
        } else {
            i += 1;
        }
    }
    if last == 0 {
        Cow::Borrowed(text)
    } else {
        output.push_str(&text[last..]);
        Cow::Owned(output)
    }
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn token_size(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|&&b| word(b) || matches!(b, b'.' | b'+' | b'/' | b'=' | b'~'))
        .count()
}

fn starts_ci(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes
        .get(..prefix.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
}

fn uri_userinfo(bytes: &[u8]) -> Option<(usize, usize)> {
    let start = if starts_ci(bytes, b"https://") {
        8
    } else if starts_ci(bytes, b"http://") {
        7
    } else {
        return None;
    };
    let authority = &bytes[start..];
    let end = authority
        .iter()
        .position(|b| b.is_ascii_whitespace() || b"/?#\"'<>".contains(b))
        .unwrap_or(authority.len());
    let at = authority[..end].iter().rposition(|b| *b == b'@')?;
    (at > 0).then_some((start, start + at))
}

fn auth_value(bytes: &[u8]) -> Option<(usize, usize)> {
    let n = if starts_ci(bytes, b"bearer") {
        6
    } else if starts_ci(bytes, b"basic") {
        5
    } else {
        return None;
    };
    let rest = bytes[n..].trim_ascii_start();
    let offset = bytes.len() - rest.len();
    if offset == n {
        return None;
    }
    if let Some(end) = quoted_end(rest) {
        return Some((offset + 1, offset + end));
    }
    let size = token_size(rest);
    (size > 0).then_some((offset, offset + size))
}

fn quoted_end(bytes: &[u8]) -> Option<usize> {
    let quote = *bytes.first()?;
    if !matches!(quote, b'\'' | b'"') {
        return None;
    }
    let mut escape = false;
    Some(
        bytes[1..]
            .iter()
            .position(|&b| {
                let closes = !escape && b == quote;
                escape = !escape && b == b'\\';
                closes
            })
            .map_or(bytes.len(), |n| n + 1),
    )
}

fn assignment(bytes: &[u8]) -> Option<(usize, usize)> {
    let key = &bytes[..bytes.iter().take_while(|&&b| word(b)).count()];
    if key.is_empty() || key.len() > 128 {
        return None;
    }
    let rest = bytes[key.len()..]
        .strip_prefix(b"\"")
        .or_else(|| bytes[key.len()..].strip_prefix(b"'"))
        .unwrap_or(&bytes[key.len()..])
        .trim_ascii_start();
    let value = rest
        .strip_prefix(b":")
        .or_else(|| rest.strip_prefix(b"="))?
        .trim_ascii_start();
    if value.is_empty() {
        return None;
    }
    let lower = |b: u8| b.to_ascii_lowercase();
    let secret = [
        b"authorization".as_slice(),
        b"token",
        b"apikey",
        b"password",
        b"passwd",
        b"passphrase",
        b"clientsecret",
    ]
    .into_iter()
    .any(|name| {
        key.iter()
            .rev()
            .copied()
            .filter(|b| !matches!(*b, b'-' | b'_'))
            .map(lower)
            .take(name.len())
            .eq(name.iter().rev().copied())
    });
    if !secret {
        return None;
    }
    let start = bytes.len() - value.len();
    if let Some(end) = quoted_end(value) {
        return Some((start + 1, start + end));
    }
    let size = auth_value(value).map(|(_, end)| end).unwrap_or_else(|| {
        value
            .iter()
            .position(|b| b.is_ascii_whitespace() || b",;)]}\"'".contains(b))
            .unwrap_or(value.len())
    });
    (size > 0).then_some((start, start + size))
}

struct Product<'a> {
    derived: &'a Path,
    directory: PathBuf,
    suffix: Option<Vec<u8>>,
    records: Vec<[Option<PathBuf>; 2]>,
    unavailable: bool,
}

impl<'a> Product<'a> {
    fn new(target: &str, project: &Path, derived: &'a Path) -> Self {
        let suffix = project.file_stem().map(|name| {
            let mut suffix = format!(" (in target '{target}' from project '").into_bytes();
            suffix.extend_from_slice(name.as_bytes());
            suffix.extend_from_slice(b"')");
            suffix
        });
        Self {
            derived,
            directory: derived.join("Build/Products/Debug-iphonesimulator"),
            suffix,
            records: Vec::new(),
            unavailable: false,
        }
    }

    fn observe(&mut self, text: &[u8]) {
        if self.unavailable {
            return;
        }
        let Some(path) = self
            .suffix
            .as_deref()
            .and_then(|suffix| text.strip_prefix(b"Validate ")?.strip_suffix(suffix))
        else {
            return;
        };
        let unescaped = path.windows(2).any(|pair| pair == b"\\ ").then(|| {
            let mut out = Vec::with_capacity(path.len());
            let mut rest = path;
            while let Some(i) = rest.windows(2).position(|pair| pair == b"\\ ") {
                out.extend_from_slice(&rest[..i]);
                out.push(b' ');
                rest = &rest[i + 2..];
            }
            out.extend_from_slice(rest);
            out
        });
        let candidates = [Some(path), unescaped.as_deref()].map(|p| {
            p.map(|p| Path::new(OsStr::from_bytes(p))).filter(|p| {
                p.extension().is_some_and(|e| e == "app") && p.starts_with(&self.directory)
            })
        });
        if candidates.iter().all(Option::is_none) {
            self.unavailable = true;
        } else if !self
            .records
            .iter()
            .any(|r| r.each_ref().map(|p| p.as_deref()) == candidates)
        {
            if self.records.len() == 64 {
                self.unavailable = true;
            } else {
                self.records.push(candidates.map(|p| p.map(Path::to_owned)));
            }
        }
    }

    fn resolve(&self) -> Option<PathBuf> {
        if self.unavailable {
            return None;
        }
        let mut product = None;
        for candidates in &self.records {
            let mut paths = candidates
                .iter()
                .flatten()
                .filter(|p| safe_app(self.derived, p));
            let path = paths.next()?;
            if paths.next().is_some() || product.is_some_and(|first| first != path) {
                return None;
            }
            product = Some(path);
        }
        product.cloned()
    }
}

fn safe_app(derived: &Path, app: &Path) -> bool {
    let Ok(relative) = app.strip_prefix(derived) else {
        return false;
    };
    let mut path = derived.to_owned();
    if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    for part in relative.components() {
        let Component::Normal(part) = part else {
            return false;
        };
        path.push(part);
        if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return false;
        }
    }
    path.join("Info.plist")
        .symlink_metadata()
        .is_ok_and(|m| m.is_file())
}
