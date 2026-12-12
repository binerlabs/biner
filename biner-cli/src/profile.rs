//! Opt-in process-local counters. Only static instrumentation labels enter a receipt.
use crate::{build, operation};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Instant,
};

const KEEP: usize = 128;
const MAX_PHASES: usize = 192;
static SESSION: OnceLock<Session> = OnceLock::new();
struct Session {
    start: Instant,
    id: String,
    persist: bool,
    compact: bool,
    record: Mutex<Record>,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema_version: u8,
    execution_id: String,
    started_at: u64,
    command: String,
    duration_ms: u64,
    status: String,
    failure_code: Option<String>,
    exit_code: u8,
    subprocesses: u64,
    observed_requests: u64,
    // External CLIs and network stacks do not expose a complete request count.
    total_requests: Option<u64>,
    retries: u64,
    cache_hits: u64,
    cache_misses: u64,
    phases: Vec<Span>,
    partial: bool,
    evidence_kinds: Vec<String>,
}
#[derive(Serialize, Deserialize)]
struct Span {
    label: String,
    start_ms: u64,
    duration_ms: u64,
}

pub(crate) fn start(command: &str, persist: bool, compact: bool) {
    if !persist && !compact && command != "setup" {
        return;
    }
    let mut entropy = [0u8; 16];
    use io::Read;
    if fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut entropy))
        .is_err()
    {
        eprintln!("Partial profiling: execution identity unavailable.");
        return;
    }
    let id = crate::archive_fs::hex(&entropy);
    let record = Record {
        schema_version: 1,
        execution_id: id.clone(),
        command: command.into(),
        started_at: operation::now(),
        ..Record::default()
    };
    let _ = SESSION.set(Session {
        start: Instant::now(),
        id,
        persist,
        compact,
        record: Mutex::new(record),
    });
}
pub(crate) fn id() -> Option<&'static str> {
    SESSION.get().map(|s| s.id.as_str())
}
pub(crate) fn compact() -> bool {
    SESSION.get().is_some_and(|s| s.compact)
}
fn active() -> Option<&'static Session> {
    SESSION.get().filter(|s| s.persist)
}
pub(crate) fn enabled() -> bool {
    active().is_some()
}
fn record(f: impl FnOnce(&mut Record)) {
    if let Some(s) = active() {
        f(&mut s
            .record
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner));
    }
}
pub(crate) fn subprocess() {
    record(|r| r.subprocesses += 1);
}
pub(crate) fn http() {
    record(|r| r.observed_requests += 1);
}
pub(crate) fn retry() {
    record(|r| r.retries += 1);
}
pub(crate) fn cache(hit: bool) {
    record(|r| {
        if hit {
            r.cache_hits += 1
        } else {
            r.cache_misses += 1
        }
    });
}
pub(crate) fn outcome(status: &str, failure: Option<&'static str>) {
    record(|r| {
        r.status = status.into();
        r.failure_code = failure.map(str::to_owned);
    });
}
pub(crate) fn evidence(kind: &'static str) {
    record(|r| {
        if r.evidence_kinds.len() < 16 && !r.evidence_kinds.iter().any(|k| k == kind) {
            r.evidence_kinds.push(kind.into())
        }
    });
}

pub(crate) struct Phase(Option<(&'static str, Instant)>);
pub(crate) fn phase(label: &'static str) -> Phase {
    Phase(active().map(|_| (label, Instant::now())))
}
impl Drop for Phase {
    fn drop(&mut self) {
        if let Some((label, start)) = self.0
            && let Some(s) = active()
        {
            record(|r| {
                r.span(
                    label,
                    start.duration_since(s.start).as_millis() as u64,
                    start.elapsed().as_millis() as u64,
                )
            });
        }
    }
}
impl Record {
    fn span(&mut self, label: &str, start_ms: u64, duration_ms: u64) {
        if self.phases.len() >= MAX_PHASES {
            self.partial = true;
            return;
        }
        self.phases.push(Span {
            label: label.into(),
            start_ms,
            duration_ms,
        });
    }
}
fn directory(write: bool) -> io::Result<PathBuf> {
    let host =
        build::BuildHost::system().ok_or_else(|| io::Error::other("account home unavailable"))?;
    let cache = if write {
        build::private_cache(&host.home, &host.cwd)?
    } else {
        build::existing_cache(&host.home, &host.cwd)?.ok_or(io::ErrorKind::NotFound)?
    };
    let dir = cache.join("profiles-v1");
    if write {
        build::directory(&dir, 0o077)?;
    } else {
        build::checked_directory(&dir, 0o077)?;
    }
    Ok(dir)
}
fn valid_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn inventory(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_file()
            && e.file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".json"))
                .is_some_and(valid_id)
        {
            if files.len() > KEEP + 8 {
                return Err(io::Error::other("unexpected profile inventory"));
            }
            files.push((e.metadata()?.modified()?, e.path()));
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files.into_iter().map(|(_, p)| p).collect())
}
fn store(dir: &Path, r: &Record) -> io::Result<()> {
    let _lock =
        build::exclusive_lock(&dir.join("lock")).map_err(|_| io::Error::other("profile lock"))?;
    let files = inventory(dir)?;
    operation::save_receipt(&dir.join(format!("{}.json", r.execution_id)), r)?;
    for old in files.into_iter().skip(KEEP - 1) {
        fs::remove_file(old)?;
    }
    Ok(())
}
pub(crate) fn finish(code: u8) {
    let Some(s) = active() else {
        return;
    };
    let mut r = s
        .record
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    r.duration_ms = s.start.elapsed().as_millis() as u64;
    r.exit_code = code;
    if r.status.is_empty() || (code == 1 && r.status != "FAIL") {
        r.status = match code {
            0 => "COMPLETED",
            3 => "BLOCKED",
            _ => "FAIL",
        }
        .into();
    }
    r.phases.sort_by_key(|p| p.start_ms);
    if directory(true).and_then(|dir| store(&dir, &r)).is_err() {
        eprintln!(
            "Partial profiling: private profile could not be saved; operation exit unchanged."
        );
    } else if r.partial {
        eprintln!("Partial profiling: phase retention limit reached.");
    }
}
#[derive(clap::Args)]
pub(crate) struct Args {
    /// Return the newest retained profile (default unless filtering or comparing).
    #[arg(long, conflicts_with = "compare")]
    last: bool,
    #[arg(long, conflicts_with = "compare")]
    command: Option<String>,
    #[arg(long,value_parser=clap::value_parser!(u32).range(1..=365),conflicts_with="compare")]
    days: Option<u32>,
    /// Compare two exact retained IDs in the supplied order (B minus A).
    #[arg(long,num_args=2,value_names=["A","B"])]
    compare: Vec<String>,
    #[arg(long)]
    json: bool,
}
fn load(dir: &Path, args: &Args) -> io::Result<serde_json::Value> {
    let read = |path: &Path| -> io::Result<Record> {
        let r: Record = operation::read_receipt(path)?;
        if r.schema_version != 1
            || !valid_id(&r.execution_id)
            || path.file_stem().and_then(|n| n.to_str()) != Some(&r.execution_id)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(r)
    };
    if let [a, b] = args.compare.as_slice() {
        if !valid_id(a) || !valid_id(b) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let a = read(&dir.join(format!("{a}.json")))?;
        let b = read(&dir.join(format!("{b}.json")))?;
        if a.command != b.command {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        return Ok(
            json!({"schema_version":1,"duration_delta_ms":i128::from(b.duration_ms)-i128::from(a.duration_ms),"subprocess_delta":i128::from(b.subprocesses)-i128::from(a.subprocesses),"profiles":[a,b]}),
        );
    }
    let since = args
        .days
        .map_or(0, |d| operation::now().saturating_sub(u64::from(d) * 86400));
    let mut profiles = Vec::new();
    for path in inventory(dir)? {
        let r = read(&path)?;
        if r.started_at >= since && args.command.as_ref().is_none_or(|name| name == &r.command) {
            profiles.push(r);
            if args.last || args.command.is_none() && args.days.is_none() {
                break;
            }
        }
    }
    if profiles.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(json!({"schema_version":1,"profiles":profiles}))
}
pub(crate) fn run(args: Args) -> u8 {
    match directory(false).and_then(|d| load(&d, &args)) {
        Ok(v) => crate::identity::emit(&v, args.json),
        Err(_) => {
            crate::identity::emit(
                &json!({"schema_version":1,"status":"BLOCKED","failure":{"code":"profile_unavailable","message":"Check private profile storage, IDs, matching commands and retention."}}),
                args.json,
            );
            3
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn retention_overlap_and_scope() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        for i in 0..KEEP {
            fs::write(dir.join(format!("{i:032x}.json")), "old").unwrap();
        }
        fs::write(dir.join("unrelated"), "keep").unwrap();
        let mut r = Record {
            schema_version: 1,
            execution_id: "a".repeat(32),
            duration_ms: 52,
            status: "FAIL".into(),
            failure_code: Some("timeout".into()),
            ..Record::default()
        };
        r.span("asc", 0, 51);
        r.span("sentry", 1, 50);
        store(dir, &r).unwrap();
        assert_eq!(inventory(dir).unwrap().len(), KEEP);
        assert!(dir.join("unrelated").exists());
        let file = dir.join(format!("{}.json", r.execution_id));
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
        let saved: Record = operation::read_receipt(&file).unwrap();
        assert_eq!(saved.duration_ms, 52);
        assert_eq!(saved.failure_code.as_deref(), Some("timeout"));
        assert_eq!(saved.phases.iter().map(|p| p.duration_ms).sum::<u64>(), 101);
        for _ in 0..MAX_PHASES {
            r.span("check", 1, 2);
        }
        assert!(r.partial);
        assert_eq!(r.phases.len(), MAX_PHASES);
        assert!(!valid_id("../../other"));
    }
}
