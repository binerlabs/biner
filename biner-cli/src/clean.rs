//! Cleanup is a positive allowlist, not a recursive cache prune. Only build-v1
//! attempts with one old, unreferenced log can ever become unlink targets.
use crate::{
    archive, build, config,
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    plan,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString, OsStr},
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    /// From the studio root, include only projects belonging to that studio.
    #[arg(long, conflicts_with = "project")]
    studio_cache: bool,
    /// Keep at least this many full days of standalone build logs (1–3650).
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=3650))]
    older_than_days: u64,
    #[command(flatten)]
    apply: plan::Apply,
}

#[derive(Default, Serialize)]
struct ResultFields {
    scope: &'static str,
    older_than_days: u64,
    approval_digest: Option<String>,
    candidates: Vec<Candidate>,
    exclusions: Vec<Exclusion>,
    candidate_bytes: u64,
    removed_bytes: u64,
    skipped_bytes: u64,
}

#[derive(Serialize)]
struct Exclusion {
    path: String,
    reason: &'static str,
    bytes: Option<u64>,
    age_seconds: Option<u64>,
}

#[derive(Serialize)]
struct Candidate {
    path: String,
    bytes: u64,
    age_seconds: u64,
    removed: bool,
    #[serde(skip)]
    proof: Proof,
}

#[derive(Serialize)]
struct Proof {
    slot: Stamp,
    identity: Stamp,
    lock: Stamp,
    attempt: Stamp,
    log: Stamp,
}

#[derive(Clone, Copy, Serialize)]
struct Stamp {
    dev: u64,
    ino: u64,
    uid: u32,
    mode: u32,
    nlink: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn of(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            uid: m.uid(),
            mode: m.mode(),
            nlink: m.nlink(),
            size: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

struct Scope<'a> {
    home: &'a Path,
    root: &'a Path,
    studio: bool,
    days: u64,
}

pub(crate) fn run(args: Args) -> u8 {
    Report::<ResultFields>::perform("clean", &args.common, |report, deadline| {
        let host = plan::host()?;
        let root = if args.studio_cache {
            config::automation_studio(&host.cwd, &host.home)?
        } else {
            config::automation(args.common.project.as_deref(), &host)?.root
        };
        report.project_path = Some(build::path_text(&root));
        let scope = Scope {
            home: &host.home,
            root: &root,
            studio: args.studio_cache,
            days: args.older_than_days,
        };
        report.stage = "inventory";
        report.result = scope.inventory(deadline)?;
        let result = &mut report.result;
        if !args.common.json {
            for item in &result.candidates {
                report.text.push(format!(
                    "Candidate: {} ({} bytes, {} days old)",
                    item.path,
                    item.bytes,
                    item.age_seconds / DAY
                ));
            }
            for item in &result.exclusions {
                report
                    .text
                    .push(format!("Keep: {} ({})", item.path, item.reason));
            }
        }
        if !args.apply.execute {
            report.status = "PLANNED";
            report.text.push(match &result.approval_digest {
                Some(digest) => format!("{} bytes eligible. Review, then repeat the same selection with --execute --approve {digest}.", result.candidate_bytes),
                None => "No eligible logs. No cleanup needed.".into(),
            });
            return Ok(());
        }
        report.stage = "cleanup";
        let outcome = scope.apply(result, args.apply.approve.as_deref(), deadline);
        report.text.push(format!(
            "Removed {} bytes; skipped {} known log bytes.",
            result.removed_bytes, result.skipped_bytes
        ));
        outcome
    })
}

const DAY: u64 = 86_400;
const LOG: &str = "xcodebuild.log";
const LIMIT: usize = 10_000;

fn stale() -> Failed {
    Failed::blocked(
        "stale_plan",
        "Cache, references, or selection changed. Review a new clean plan before executing.",
    )
}

fn unsafe_cache() -> io::Error {
    io::Error::other("unverified cache entry")
}

fn directory(path: &Path, device: u64) -> io::Result<Stamp> {
    let m = build::checked_directory(path, 0o077)?;
    if m.dev() != device || m.mode() & 0o7777 != 0o700 {
        return Err(unsafe_cache());
    }
    Ok(Stamp::of(&m))
}

fn private(path: &Path, device: u64) -> io::Result<Stamp> {
    let m = path.symlink_metadata()?;
    if !m.is_file()
        || m.dev() != device
        || m.uid() != unsafe { libc::geteuid() }
        || m.nlink() != 1
        || m.mode() & 0o7777 != 0o600
    {
        return Err(unsafe_cache());
    }
    Ok(Stamp::of(&m))
}

fn optional_dir(path: &Path, device: u64) -> io::Result<bool> {
    match directory(path, device) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn attempt(name: &str) -> bool {
    name.strip_prefix("attempt-").is_some_and(|suffix| {
        suffix.len() == 6 && suffix.bytes().all(|c| c.is_ascii_alphanumeric())
    })
}

struct Slot {
    root: PathBuf,
    dir: Stamp,
    identity: Stamp,
    lock: Stamp,
}

impl Scope<'_> {
    fn slot(&self, path: &Path, device: u64) -> io::Result<Option<Slot>> {
        let dir = directory(path, device)?;
        let label = path.join("identity");
        let identity = private(&label, device)?;
        let bytes = build::read_label(&label, 64 * 1024)?;
        if path.file_name() != Some(OsStr::new(&build::slot_name(&bytes))) {
            return Err(unsafe_cache());
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| unsafe_cache())?;
        let mut fields = text.split('\0');
        let (Some(root), Some(bundle), Some(scheme), Some(""), None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(unsafe_cache());
        };
        let (root, bundle) = (Path::new(root), Path::new(bundle));
        if !root.is_absolute()
            || !bundle.starts_with(root)
            || scheme.trim().is_empty()
            || bundle
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            || scheme.chars().any(char::is_control)
            || !matches!(
                bundle.extension().and_then(OsStr::to_str),
                Some("xcodeproj" | "xcworkspace")
            )
        {
            return Err(unsafe_cache());
        }
        let selected = if self.studio {
            root != self.root && root.starts_with(self.root)
        } else {
            root == self.root
        };
        if !selected {
            return Ok(None);
        }
        if root.canonicalize()?.as_os_str() != root.as_os_str()
            || !root.is_dir()
            || bundle.canonicalize()?.as_os_str() != bundle.as_os_str()
            || !bundle.is_dir()
        {
            return Err(unsafe_cache());
        }
        if self.studio && config::studio_for(root, self.home).as_deref() != Some(self.root) {
            return Ok(None);
        }
        let lock = private(&path.join("lock"), device)?;
        Ok(Some(Slot {
            root: root.to_owned(),
            dir,
            identity,
            lock,
        }))
    }

    fn inventory(&self, deadline: Deadline) -> Outcome<ResultFields> {
        let mut result = ResultFields {
            scope: if self.studio { "studio" } else { "project" },
            older_than_days: self.days,
            ..Default::default()
        };
        let Some(cache) = build::existing_cache(self.home, self.root)? else {
            return Ok(result);
        };
        if self.root.starts_with(&cache) {
            return Err(unsafe_cache().into());
        }
        let device = cache.symlink_metadata()?.dev();
        let base = cache.join("build-v1");
        if !optional_dir(&base, device)? {
            return Ok(result);
        }
        result.exclude("release-v1", "release evidence and pending deliveries");
        result.exclude("automation-v1", "runs, intents and QA evidence");
        result.exclude("screen-*", "screenshots");
        let release = References::release(&cache, device, deadline);
        let mut projects = BTreeMap::new();
        let now = operation::now();
        for entry in fs::read_dir(&base)? {
            deadline.left()?;
            result.check_limit()?;
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|s| {
                s.len() == 16
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }) else {
                result.exclude("build-v1/<unknown>", "not a recognized slot");
                continue;
            };
            let path = entry.path();
            let slot = match self.slot(&path, device) {
                Ok(Some(slot)) => slot,
                Ok(None) => continue,
                Err(_) => {
                    result.exclude(
                        format!("build-v1/{name}"),
                        "unsafe or unverified slot identity, owner or lock",
                    );
                    continue;
                }
            };
            let refs = projects
                .entry(slot.root.clone())
                .or_insert_with(|| References::project(&cache, &slot.root, device, deadline));
            let product = path.join("run-product.json");
            let verified = match private(&product, device) {
                Ok(_) => operation::read_receipt::<Value>(&product).is_ok_and(|v| {
                    v["schema_version"] == 1
                        && v["root"].as_str().map(Path::new) == Some(slot.root.as_path())
                        && v["app"].as_str().map(Path::new).is_some_and(|p| {
                            p.parent()
                                == Some(
                                    &path.join("DerivedData/Build/Products/Debug-iphonesimulator"),
                                )
                                && p.extension() == Some(OsStr::new("app"))
                        })
                }),
                Err(e) => e.kind() == io::ErrorKind::NotFound,
            };
            let prefix = format!("build-v1/{name}");
            let (Ok(release), Ok(refs), true) = (&release, refs, verified) else {
                result.exclude(prefix, "unverified receipt, reference or unresolved intent");
                continue;
            };
            result.exclude(
                format!("{prefix}/{{DerivedData,identity,lock,run-product.json}}"),
                "protected build state",
            );
            for child in fs::read_dir(&path)? {
                deadline.left()?;
                result.check_limit()?;
                let child = child?;
                let child_name = child.file_name();
                let Some(id) = child_name.to_str().filter(|s| attempt(s)) else {
                    if !matches!(
                        child_name.to_str(),
                        Some("DerivedData" | "identity" | "lock" | "run-product.json")
                    ) {
                        result.exclude(format!("{prefix}/<unknown>"), "not a recognized attempt");
                    }
                    continue;
                };
                let relative = format!("{prefix}/{id}");
                let attempt_dir = child.path();
                let Ok(attempt) = directory(&attempt_dir, device) else {
                    result.exclude(relative, "unsafe attempt directory");
                    continue;
                };
                let mut contents = fs::read_dir(&attempt_dir)?;
                if contents
                    .next()
                    .transpose()?
                    .is_none_or(|e| e.file_name() != LOG)
                    || contents.next().is_some()
                {
                    result.exclude(
                        relative,
                        "not a standalone log; retain test and other artifacts",
                    );
                    continue;
                }
                let Ok(log) = private(&attempt_dir.join(LOG), device) else {
                    result.exclude(
                        relative,
                        "unsafe log type, owner, permissions or link count",
                    );
                    continue;
                };
                let age = now.saturating_sub(log.modified.0.max(0) as u64);
                let path = format!("{relative}/{LOG}");
                let reason = if release.contains(id) || refs.contains(id) {
                    Some("retained evidence reference")
                } else if age <= self.days * DAY {
                    Some("within retention window")
                } else {
                    None
                };
                if let Some(reason) = reason {
                    result.skipped_bytes = add(result.skipped_bytes, log.size)?;
                    result.exclusions.push(Exclusion {
                        path,
                        reason,
                        bytes: Some(log.size),
                        age_seconds: Some(age),
                    });
                } else {
                    result.candidate_bytes = add(result.candidate_bytes, log.size)?;
                    result.candidates.push(Candidate {
                        path,
                        bytes: log.size,
                        age_seconds: age,
                        removed: false,
                        proof: Proof {
                            slot: slot.dir,
                            identity: slot.identity,
                            lock: slot.lock,
                            attempt,
                            log,
                        },
                    });
                }
            }
        }
        deadline.left()?;
        result
            .exclusions
            .sort_unstable_by(|a, b| a.path.cmp(&b.path));
        if !result.candidates.is_empty() {
            result
                .candidates
                .sort_unstable_by(|a, b| a.path.cmp(&b.path));
            let actions: Vec<_> = result
                .candidates
                .iter()
                .map(|c| (&c.path, &c.proof))
                .collect();
            result.approval_digest = Some(plan::digest(&(
                1,
                "clean",
                self.home,
                self.root,
                self.studio,
                self.days,
                actions,
            ))?);
        }
        Ok(result)
    }
}

impl ResultFields {
    fn check_limit(&self) -> Outcome {
        if self.exclusions.len() + self.candidates.len() >= LIMIT {
            return Err(Failed::blocked(
                "inventory_limit",
                "Cache is too large for one safe inventory. Narrow the project scope.",
            ));
        }
        Ok(())
    }

    fn exclude(&mut self, path: impl Into<String>, reason: &'static str) {
        self.exclusions.push(Exclusion {
            path: path.into(),
            reason,
            bytes: None,
            age_seconds: None,
        });
    }
}

fn add(left: u64, right: u64) -> io::Result<u64> {
    left.checked_add(right).ok_or_else(unsafe_cache)
}

// Walk only receipt indexes. Never enumerate DerivedData, an archive, an
// XCResult bundle, or a project. Index paths are data, never filesystem inputs.
#[derive(Default)]
struct References {
    attempts: BTreeSet<[u8; 14]>,
    indexed: usize,
}

impl References {
    fn contains(&self, id: &str) -> bool {
        let mut name: [u8; 14] = id.as_bytes().try_into().expect("validated attempt name");
        name.make_ascii_lowercase();
        self.attempts.contains(&name)
    }

    fn collect(&mut self, value: &Value) {
        match value {
            Value::String(s) => self.collect_names(s),
            Value::Array(items) => items.iter().for_each(|v| self.collect(v)),
            Value::Object(fields) => {
                for (name, item) in fields {
                    self.collect_names(name);
                    self.collect(item);
                }
            }
            _ => (),
        }
    }

    fn collect_names(&mut self, text: &str) {
        for raw in text.as_bytes().array_windows::<14>() {
            if raw[..8].eq_ignore_ascii_case(b"attempt-")
                && raw[8..].iter().all(u8::is_ascii_alphanumeric)
            {
                let mut id = *raw;
                id.make_ascii_lowercase();
                self.attempts.insert(id);
            }
        }
    }

    fn receipt(&mut self, path: &Path, device: u64) -> io::Result<Value> {
        self.indexed += 1;
        if self.indexed > LIMIT {
            return Err(unsafe_cache());
        }
        private(path, device)?;
        let value: Value = operation::read_receipt(path)?;
        if value["schema_version"] != 1 {
            return Err(unsafe_cache());
        }
        self.collect(&value);
        Ok(value)
    }

    fn release(cache: &Path, device: u64, deadline: Deadline) -> Outcome<Self> {
        let mut refs = Self::default();
        let release = cache.join(archive::RELEASE_CACHE);
        if optional_dir(&release, device)? {
            for entry in fs::read_dir(release)? {
                deadline.left()?;
                let entry = entry?;
                let path = entry.path();
                if entry.file_name() == "reconcile" {
                    directory(&path, device)?;
                    for item in fs::read_dir(path)? {
                        deadline.left()?;
                        let index = item?.path();
                        if index.extension() == Some(OsStr::new("json")) {
                            let state = refs.receipt(&index, device)?;
                            if !state["identity"].is_object() || !state["digest"].is_string() {
                                return Err(unsafe_cache().into());
                            }
                        }
                    }
                } else if entry.file_name().as_bytes().starts_with(b"attempt-") {
                    directory(&path, device)?;
                    let index = path.join(archive::RECEIPT);
                    if !matches!(index.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
                    {
                        let receipt = refs.receipt(&index, device)?;
                        if !receipt["binding"].is_object() || !receipt["archive_sha256"].is_string()
                        {
                            return Err(unsafe_cache().into());
                        }
                    }
                }
            }
        }
        Ok(refs)
    }

    fn project(cache: &Path, root: &Path, device: u64, deadline: Deadline) -> Outcome<Self> {
        let mut refs = Self::default();
        let base = cache.join("automation-v1");
        let project = base.join(plan::hash(root.as_os_str().as_bytes()));
        if !optional_dir(&base, device)? || !optional_dir(&project, device)? {
            return Ok(refs);
        }
        for kind in ["runs", "qa", "intents", "aso"] {
            let indexes = project.join(kind);
            if !optional_dir(&indexes, device)? {
                continue;
            }
            for child in fs::read_dir(indexes)? {
                deadline.left()?;
                let child = child?;
                let path = child.path();
                if kind == "aso" && !child.file_name().as_bytes().starts_with(b"tracking-") {
                    // ASO research exports are not delivery or evidence indexes.
                    continue;
                }
                if child.file_type()?.is_dir() && matches!(kind, "runs" | "qa") {
                    directory(&path, device)?;
                    let mut found = false;
                    for item in fs::read_dir(&path)? {
                        deadline.left()?;
                        let item = item?.path();
                        if item.extension() == Some(OsStr::new("json")) {
                            refs.receipt(&item, device)?;
                            found = true;
                        }
                    }
                    if !found {
                        return Err(unsafe_cache().into());
                    }
                } else if path.extension() == Some(OsStr::new("json")) {
                    let record = refs.receipt(&path, device)?;
                    if matches!(kind, "intents" | "aso") {
                        let resolved = if kind == "aso" {
                            record["verified_at"].is_u64() && record["approval_digest"].is_string()
                        } else if child.file_name().as_bytes().starts_with(b"deploy-") {
                            record["verified"].is_object()
                        } else {
                            record["verified_at"].is_u64()
                                && record["started_at"].is_u64()
                                && record["action_sha256"].as_str().is_some_and(|s| {
                                    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
                                })
                        };
                        if !resolved {
                            return Err(unsafe_cache().into());
                        }
                    }
                } else {
                    return Err(unsafe_cache().into());
                }
            }
        }
        Ok(refs)
    }
}

// The descriptor chain, not a pathname re-resolution, determines the unlink
// target. Only fixed or validated single-component names reach the *at calls.
fn open_at(parent: &File, name: &CStr, flags: i32) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | flags,
        )
    };
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new descriptor which this File owns.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn stat_at(parent: &File, name: &CStr) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::uninit();
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful fstatat initialized stat.
    Ok(unsafe { stat.assume_init() })
}

impl Stamp {
    fn unchanged(self, parent: &File, name: &CStr, full: bool) -> Outcome {
        let st = stat_at(parent, name).map_err(|_| stale())?;
        if self.dev as libc::dev_t != st.st_dev
            || self.ino != st.st_ino
            || self.uid != st.st_uid
            || self.mode as libc::mode_t != st.st_mode
            || (full
                && (self.nlink as libc::nlink_t != st.st_nlink
                    || self.size as libc::off_t != st.st_size
                    || self.modified != (st.st_mtime, st.st_mtime_nsec)
                    || self.changed != (st.st_ctime, st.st_ctime_nsec)))
        {
            return Err(stale());
        }
        Ok(())
    }
}

fn unlink(parent: &File, name: &CStr, flags: i32) -> io::Result<()> {
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    match stat_at(parent, name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(unsafe_cache()),
    }
}

struct Locked {
    directory: File,
    _lock: build::Lock,
}

impl Scope<'_> {
    fn apply(
        &self,
        result: &mut ResultFields,
        approval: Option<&str>,
        deadline: Deadline,
    ) -> Outcome {
        result.skipped_bytes = add(result.skipped_bytes, result.candidate_bytes)?;
        if approval != result.approval_digest.as_deref() {
            return Err(if approval.is_none() {
                Failed::blocked(
                    "approval_required",
                    "Review clean --plan and supply its exact --approve digest with --execute.",
                )
            } else {
                stale()
            });
        }
        if result.candidates.is_empty() {
            return Ok(());
        }
        let mut base = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(self.home)?;
        let device = base.metadata()?.dev();
        for name in [c"Library", c"Caches", c"biner", c"build-v1"] {
            base = open_at(&base, name, libc::O_DIRECTORY)?;
            let m = base.metadata()?;
            let mask = if name == c"Library" || name == c"Caches" {
                0o022
            } else {
                0o077
            };
            if m.dev() != device || m.uid() != unsafe { libc::geteuid() } || m.mode() & mask != 0 {
                return Err(stale());
            }
        }
        let mut locks = BTreeMap::new();
        // Candidates are sorted by relative path, so all slot locks are taken
        // nonblocking and in the same order before touching the first log.
        for c in &result.candidates {
            deadline.left()?;
            let (slot, _) = components(&c.path)?;
            if locks.contains_key(slot) {
                continue;
            }
            let name = CString::new(slot).map_err(|_| stale())?;
            let dir = open_at(&base, &name, libc::O_DIRECTORY)?;
            c.proof.slot.unchanged(&base, &name, true)?;
            let lock = build::lock_file(open_at(&dir, c"lock", libc::O_RDWR)?)?;
            c.proof.lock.unchanged(&dir, c"lock", true)?;
            if lock.metadata()?.ino() != c.proof.lock.ino
                || dir.metadata()?.ino() != c.proof.slot.ino
            {
                return Err(stale());
            }
            locks.insert(
                slot.to_owned(),
                Locked {
                    directory: dir,
                    _lock: lock,
                },
            );
        }
        if self.inventory(deadline)?.approval_digest.as_deref() != approval {
            return Err(stale());
        }
        for c in &mut result.candidates {
            deadline.left()?;
            let (slot, id) = components(&c.path)?;
            let dir = &locks[slot].directory;
            let slot = CString::new(slot).map_err(|_| stale())?;
            let id = CString::new(id).map_err(|_| stale())?;
            let attempt = open_at(dir, &id, libc::O_DIRECTORY)?;
            // Removing an earlier attempt changes its parent directory times.
            c.proof.slot.unchanged(&base, &slot, false)?;
            c.proof.lock.unchanged(dir, c"lock", true)?;
            c.proof.identity.unchanged(dir, c"identity", true)?;
            c.proof.attempt.unchanged(dir, &id, true)?;
            if attempt.metadata()?.ino() != c.proof.attempt.ino {
                return Err(stale());
            }
            c.proof.log.unchanged(&attempt, c"xcodebuild.log", true)?;
            unlink(&attempt, c"xcodebuild.log", 0)?;
            c.removed = true;
            result.removed_bytes += c.bytes;
            result.skipped_bytes -= c.bytes;
            c.proof.attempt.unchanged(dir, &id, false)?;
            unlink(dir, &id, libc::AT_REMOVEDIR)?;
        }
        Ok(())
    }
}

fn components(path: &str) -> Outcome<(&str, &str)> {
    let mut parts = path.split('/');
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some("build-v1"), Some(slot), Some(id), Some(LOG), None)
            if slot.len() == 16 && slot.bytes().all(|b| b.is_ascii_hexdigit()) && attempt(id) =>
        {
            Ok((slot, id))
        }
        _ => Err(stale()),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{Read, Write},
        os::unix::fs::{PermissionsExt, symlink},
        process::{Command, Stdio},
        time::{Duration, Instant, SystemTime},
    };

    fn deadline() -> Deadline {
        Deadline(Instant::now() + Duration::from_secs(10))
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        home: PathBuf,
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            let root = home.join("Studio/App");
            fs::create_dir_all(root.join("Demo.xcodeproj")).unwrap();
            Self {
                _temp: temp,
                home,
                root,
            }
        }

        fn scope(&self) -> Scope<'_> {
            Scope {
                home: &self.home,
                root: &self.root,
                studio: false,
                days: 30,
            }
        }

        fn slot(&self, root: &Path, scheme: &str) -> build::Cache {
            build::Cache::acquire(&self.home, root, &root.join("Demo.xcodeproj"), scheme)
                .unwrap_or_else(|_| panic!("test cache"))
        }

        fn automation(&self, kind: &str) -> PathBuf {
            let mut dir = build::private_cache(&self.home, &self.root).unwrap();
            let hash = plan::hash(self.root.as_os_str().as_bytes());
            for component in ["automation-v1", &hash, kind] {
                dir.push(component);
                build::directory(&dir, 0o077).unwrap();
            }
            dir
        }
    }

    fn log(cache: &build::Cache, days: u64) -> PathBuf {
        let (mut file, path) = cache.log().unwrap();
        file.write_all(b"disposable bytes!").unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(days * DAY))
            .unwrap();
        path
    }

    #[test]
    fn only_removes_approved_old_standalone_log() {
        let f = Fixture::new();
        let scope = f.scope();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        assert!(!f.home.join("Library").exists());
        let slot = f.slot(&f.root, "Demo");
        let old = log(&slot, 31);
        let test = log(&slot, 31);
        fs::create_dir(test.with_file_name("tests.xcresult")).unwrap();
        let lock = slot.slot.join("lock");
        let ino = lock.metadata().unwrap().ino();
        let derived = slot.derived.clone();
        drop(slot);
        let recent = log(&f.slot(&f.root, "Other"), 1);
        let mut plan = scope.inventory(deadline()).unwrap();
        assert_eq!(plan.candidate_bytes, 17);
        assert_eq!(plan.removed_bytes, 0);
        assert!(old.is_file());
        let digest = plan.approval_digest.clone().unwrap();
        assert_eq!(
            scope
                .inventory(deadline())
                .unwrap()
                .approval_digest
                .as_deref(),
            Some(digest.as_str())
        );
        let mut denied = scope.inventory(deadline()).unwrap();
        assert_eq!(
            scope.apply(&mut denied, None, deadline()).unwrap_err().code,
            "approval_required"
        );
        assert!(old.is_file());
        scope.apply(&mut plan, Some(&digest), deadline()).unwrap();
        assert_eq!((plan.removed_bytes, plan.skipped_bytes), (17, 17));
        assert!(!old.parent().unwrap().exists());
        assert!(recent.is_file() && test.is_file() && derived.is_dir());
        assert_eq!(lock.metadata().unwrap().ino(), ino);
        let mut empty = scope.inventory(deadline()).unwrap();
        scope.apply(&mut empty, None, deadline()).unwrap();
        assert_eq!(empty.removed_bytes, 0);
    }

    #[test]
    fn studio_does_not_claim_nested_studio_or_outside_projects() {
        let f = Fixture::new();
        let studio = f.root.parent().unwrap();
        let nested = studio.join("Nested");
        fs::create_dir(&nested).unwrap();
        for path in [studio, &nested] {
            fs::write(
                path.join("biner.toml"),
                "schema_version = 1\nscope = \"studio\"\n",
            )
            .unwrap();
        }
        let included = log(&f.slot(&f.root, "Demo"), 31);
        let scope = Scope {
            root: studio,
            studio: true,
            ..f.scope()
        };
        let mut excluded = Vec::new();
        for root in [nested.join("App"), f.home.join("Outside")] {
            fs::create_dir_all(root.join("Demo.xcodeproj")).unwrap();
            excluded.push(log(&f.slot(&root, "Demo"), 31));
        }
        let mut plan = scope.inventory(deadline()).unwrap();
        let digest = plan.approval_digest.clone().unwrap();
        assert_ne!(
            f.scope().inventory(deadline()).unwrap().approval_digest,
            Some(digest.clone())
        );
        scope.apply(&mut plan, Some(&digest), deadline()).unwrap();
        assert_eq!(plan.removed_bytes, 17);
        assert!(!included.exists());
        assert!(excluded.iter().all(|p| p.is_file()));
    }

    #[test]
    fn stale_batch_is_rejected_before_the_first_unlink() {
        let f = Fixture::new();
        let scope = f.scope();
        let slot = f.slot(&f.root, "Demo");
        let first = log(&slot, 31);
        let second = log(&slot, 31);
        drop(slot);
        let mut previous = scope.inventory(deadline()).unwrap();
        let digest = previous.approval_digest.clone().unwrap();
        let original = f.home.join("original");
        fs::rename(&second, &original).unwrap();
        fs::copy(&original, &second).unwrap();
        File::open(&second)
            .unwrap()
            .set_modified(original.metadata().unwrap().modified().unwrap())
            .unwrap();
        let error = scope
            .apply(&mut previous, Some(&digest), deadline())
            .unwrap_err();
        assert_eq!(error.code, "stale_plan");
        assert_eq!((previous.removed_bytes, previous.skipped_bytes), (0, 34));
        assert!(first.is_file() && second.is_file());
        let mut next = scope.inventory(deadline()).unwrap();
        let current = next.approval_digest.clone().unwrap();
        let refs = f.automation("qa").join("candidate.json");
        operation::save_receipt(
            &refs,
            &json!({"schema_version":1,"artifacts":[{"path":second}]}),
        )
        .unwrap();
        assert_eq!(
            scope
                .apply(&mut next, Some(&current), deadline())
                .unwrap_err()
                .code,
            "stale_plan"
        );
        assert!(first.is_file() && second.is_file());
        assert_eq!(scope.inventory(deadline()).unwrap().candidate_bytes, 17);
    }

    #[test]
    fn uncertain_indices_preserve_the_slot() {
        let f = Fixture::new();
        let scope = f.scope();
        let path = log(&f.slot(&f.root, "Demo"), 31);
        let receipt = f.automation("intents").join("change.json");
        operation::save_receipt(&receipt, &json!({"schema_version":1, "verified_at":null}))
            .unwrap();
        assert!(
            scope
                .inventory(deadline())
                .unwrap()
                .approval_digest
                .is_none()
        );
        operation::save_receipt(&receipt, &json!({"schema_version":1,"started_at":5,"verified_at":8,"action_sha256":plan::hash(b"change")})).unwrap();
        assert_eq!(scope.inventory(deadline()).unwrap().candidate_bytes, 17);
        fs::write(&receipt, b"{").unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        assert!(path.is_file());
    }

    #[test]
    fn retained_release_and_tracking_state_never_become_disposable_logs() {
        let f = Fixture::new();
        let scope = f.scope();
        let old = log(&f.slot(&f.root, "Demo"), 31);
        let cache = build::private_cache(&f.home, &f.root).unwrap();
        let release = cache.join(archive::RELEASE_CACHE);
        build::directory(&release, 0o077).unwrap();
        let attempt = release.join("attempt-Abc123");
        build::directory(&attempt, 0o077).unwrap();
        let evidence = attempt.join(LOG);
        fs::write(&evidence, b"archive evidence").unwrap();
        let index = attempt.join(archive::RECEIPT);
        operation::save_receipt(&index, &json!({"schema_version":1,"binding":{"project":f.root},"archive_sha256":plan::hash(b"archive"),"log":old})).unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        fs::remove_file(&index).unwrap();
        let tracking = f.automation("aso").join("tracking-fixture.json");
        operation::save_receipt(&tracking, &json!({"schema_version":1, "verified_at":null}))
            .unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        fs::remove_file(&tracking).unwrap();
        let mut inventory = scope.inventory(deadline()).unwrap();
        let digest = inventory.approval_digest.clone().unwrap();
        scope
            .apply(&mut inventory, Some(&digest), deadline())
            .unwrap();
        assert_eq!(inventory.removed_bytes, 17);
        assert!(!old.exists() && evidence.is_file());
    }

    #[test]
    fn rejects_unsafe_roots_labels_and_links_without_reading_logs() {
        let f = Fixture::new();
        let scope = f.scope();
        let slot = f.slot(&f.root, "Demo");
        let hard = log(&slot, 31);
        fs::hard_link(&hard, f.home.join("other")).unwrap();
        let symbolic = log(&slot, 31);
        fs::remove_file(&symbolic).unwrap();
        symlink(&hard, &symbolic).unwrap();
        let public = log(&slot, 31);
        fs::set_permissions(&public, fs::Permissions::from_mode(0o644)).unwrap();
        let identity = slot.slot.join("identity");
        drop(slot);
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        let ordinary = log(&f.slot(&f.root, "Demo"), 31);
        fs::write(identity, b"../app\0../app/x.xcodeproj\0Demo\0").unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        let root = f.home.join("Library");
        let relocated = f.home.join("other-cache");
        fs::rename(&root, &relocated).unwrap();
        symlink(&relocated, root).unwrap();
        assert!(scope.inventory(deadline()).is_err());
        assert!(ordinary.is_file() && hard.is_file() && symbolic.is_symlink() && public.is_file());
    }

    #[test]
    fn active_build_in_another_process_blocks_the_entire_batch() {
        const CHILD: &str = "BINER_TEST_SLOT_LOCK";
        if let Some(path) = std::env::var_os(CHILD) {
            let _lock =
                build::lock_file(File::open(path).unwrap()).unwrap_or_else(|_| panic!("test lock"));
            io::stderr().write_all(b"R").unwrap();
            io::stdin().read_exact(&mut [0]).unwrap();
            return;
        }
        let f = Fixture::new();
        let scope = f.scope();
        let first = log(&f.slot(&f.root, "Demo"), 31);
        let slot = f.slot(&f.root, "Other");
        let second = log(&slot, 31);
        let lock = slot.slot.join("lock");
        drop(slot);
        let mut plan = scope.inventory(deadline()).unwrap();
        let digest = plan.approval_digest.clone().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "clean::tests::active_build_in_another_process_blocks_the_entire_batch",
                "--nocapture",
            ])
            .env(CHILD, lock)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = [0];
        child
            .stderr
            .as_mut()
            .unwrap()
            .read_exact(&mut ready)
            .unwrap();
        let result = scope.apply(&mut plan, Some(&digest), deadline());
        child.stdin.take().unwrap().write_all(b"X").unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(ready, [b'R']);
        assert_eq!(result.unwrap_err().code, "cache_busy");
        assert_eq!((plan.removed_bytes, plan.skipped_bytes), (0, 34));
        assert!(first.is_file() && second.is_file());
    }
}
