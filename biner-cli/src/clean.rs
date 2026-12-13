//! Cleanup is a positive allowlist, not a recursive cache prune. Only build-v1
//! attempts with one old, unreferenced log can ever become unlink targets.

mod access;
mod evidence;
mod inventory;
mod references;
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
    fs::{File, Metadata, OpenOptions},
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
    /// Report known logical cache sizes without creating, locking or removing files.
    #[arg(long, conflicts_with_all = ["plan", "execute", "approve", "older_than_days"])]
    inventory: bool,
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
    #[serde(skip)]
    project: PathBuf,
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
    host: &'a build::BuildHost,
    root: &'a Path,
    studio: bool,
    days: u64,
}

impl Args {
    fn root(&self, host: &build::BuildHost) -> Outcome<PathBuf> {
        if self.studio_cache {
            config::automation_studio(&host.cwd, &host.home)
        } else {
            config::check_project_input(self.common.project.as_deref(), host)?;
            Ok(config::automation(self.common.project.as_deref(), host)?.root)
        }
    }

    fn scope<'a>(&self, host: &'a build::BuildHost, root: &'a Path) -> Scope<'a> {
        Scope {
            host,
            root,
            studio: self.studio_cache,
            days: self.older_than_days,
        }
    }
}

pub(crate) fn run(args: Args) -> u8 {
    if args.inventory {
        return inventory::run(&args);
    }
    Report::<ResultFields>::perform("clean", &args.common, |report, deadline| {
        let host = plan::host()?;
        let root = args.root(&host)?;
        report.project_path = Some(build::path_text(&root));
        let scope = args.scope(&host, &root);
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

fn deletion_dir(parent: &File, name: &CStr, device: u64) -> io::Result<(File, Stamp)> {
    let dir = access::directory_at(parent, name, device, 0o7077)?;
    let stamp = Stamp::of(&dir.metadata()?);
    if stamp.mode & 0o7777 != 0o700 {
        return Err(unsafe_cache());
    }
    Ok((dir, stamp))
}

fn generated_name(name: &str, prefix: &str, length: usize) -> bool {
    name.strip_prefix(prefix).is_some_and(|suffix| {
        suffix.len() == length && suffix.bytes().all(|c| c.is_ascii_alphanumeric())
    })
}

fn attempt(name: &str) -> bool {
    generated_name(name, "attempt-", 6)
}

fn hex(name: &[u8], length: usize) -> bool {
    name.len() == length
        && name
            .iter()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

struct Slot {
    root: PathBuf,
    dir: File,
    stamp: Stamp,
    identity: Stamp,
    lock: Stamp,
}

impl Scope<'_> {
    fn slot(&self, base: &File, name: &CStr, device: u64) -> io::Result<Option<Slot>> {
        let (dir, stamp) = deletion_dir(base, name, device)?;
        let (identity, bytes) = access::private_read(&dir, c"identity", device)?;
        let Some(root) = self.slot_root(OsStr::from_bytes(name.to_bytes()), &bytes)? else {
            return Ok(None);
        };
        let lock = Stamp::of_stat(&access::private_stamp(&dir, c"lock", device)?);
        Ok(Some(Slot {
            root,
            dir,
            stamp,
            identity,
            lock,
        }))
    }

    fn project_selected(&self, root: &Path) -> io::Result<bool> {
        if !self.studio {
            return Ok(root == self.root);
        }
        if root == self.root || !root.starts_with(self.root) {
            return Ok(false);
        }
        operation::owned_path(self.root, root, true)?;
        if root.canonicalize()?.as_os_str() != root.as_os_str() {
            return Err(unsafe_cache());
        }
        Ok(config::studio_for(root, &self.host.home).as_deref() == Some(self.root))
    }

    fn slot_root(&self, name: &OsStr, bytes: &[u8]) -> io::Result<Option<PathBuf>> {
        if name != OsStr::new(&build::slot_name(bytes)) {
            return Err(unsafe_cache());
        }
        let text = std::str::from_utf8(bytes).map_err(|_| unsafe_cache())?;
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
        if !self.project_selected(root)? {
            return Ok(None);
        }
        operation::owned_path(root, bundle, true)?;
        if bundle.canonicalize()?.as_os_str() != bundle.as_os_str() {
            return Err(unsafe_cache());
        }
        Ok(Some(root.to_owned()))
    }

    fn inventory(&self, deadline: Deadline) -> Outcome<ResultFields> {
        let mut result = ResultFields {
            scope: if self.studio { "studio" } else { "project" },
            older_than_days: self.days,
            ..Default::default()
        };
        let Some(cache) = build::existing_cache(&self.host.home, self.root)? else {
            return Ok(result);
        };
        if self.root.starts_with(&cache) {
            return Err(unsafe_cache().into());
        }
        let descriptor = access::cache(&self.host.home)?;
        let device = descriptor.metadata()?.dev();
        let (base, base_stamp) = match deletion_dir(&descriptor, c"build-v1", device) {
            Ok(base) => base,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(result),
            Err(error) => return Err(error.into()),
        };
        result.exclude("release-v1", "release evidence and pending deliveries");
        result.exclude("automation-v1", "runs, intents and QA evidence");
        result.exclude("screen-*", "screenshots");
        let release = references::References::release(&descriptor, device, deadline);
        let mut projects = BTreeMap::new();
        let now = operation::now();
        let mut slots = access::Entries::open(&base)?;
        let mut remaining = LIMIT;
        while let Some(entry) = slots.next()? {
            check_entry(&mut remaining, deadline)?;
            let Some(name) = entry.to_str().ok().filter(|s| hex(s.as_bytes(), 16)) else {
                result.exclude("build-v1/<unknown>", "not a recognized slot");
                continue;
            };
            let slot = match self.slot(&base, entry, device) {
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
            let refs = projects.entry(slot.root.clone()).or_insert_with(|| {
                references::References::project(&descriptor, &slot.root, device, deadline)
            });
            let prefix = format!("build-v1/{name}");
            let products = cache
                .join(&prefix)
                .join("DerivedData/Build/Products/Debug-iphonesimulator");
            let product = references::References::product(&slot.dir, device, &slot.root, &products);
            let (Ok(release), Ok(refs), Ok(product)) = (&release, &*refs, product) else {
                let reason = if refs
                    .as_ref()
                    .is_err_and(|e| e.code == "version_recovery_required")
                {
                    "pending version recovery"
                } else {
                    "unverified receipt, reference or unresolved intent"
                };
                result.exclude(prefix, reason);
                continue;
            };
            result.exclude(
                format!(
                    "{prefix}/{{DerivedData,identity,lock,run-product.json,test-product.json}}"
                ),
                "protected build state",
            );
            let mut children = access::Entries::open(&slot.dir)?;
            while let Some(child) = children.next()? {
                check_entry(&mut remaining, deadline)?;
                let Some(id) = child.to_str().ok().filter(|s| attempt(s)) else {
                    if !matches!(
                        child.to_bytes(),
                        b"DerivedData"
                            | b"identity"
                            | b"lock"
                            | b"run-product.json"
                            | b"test-product.json"
                    ) {
                        result.exclude(format!("{prefix}/<unknown>"), "not a recognized attempt");
                    }
                    continue;
                };
                let relative = format!("{prefix}/{id}");
                let Ok((attempt_dir, attempt)) = deletion_dir(&slot.dir, child, device) else {
                    result.exclude(relative, "unsafe attempt directory");
                    continue;
                };
                let mut contents = access::Entries::open(&attempt_dir)?;
                if contents
                    .next()?
                    .is_none_or(|name| name.to_bytes() != LOG.as_bytes())
                    || contents.next()?.is_some()
                {
                    result.exclude(
                        relative,
                        "not a standalone log; retain test and other artifacts",
                    );
                    continue;
                }
                let Ok(log) = access::private_stamp(&attempt_dir, c"xcodebuild.log", device) else {
                    result.exclude(
                        relative,
                        "unsafe log type, owner, permissions or link count",
                    );
                    continue;
                };
                let log = Stamp::of_stat(&log);
                attempt.unchanged(&slot.dir, child, true)?;
                let age = now.saturating_sub(log.modified.0.max(0) as u64);
                let path = format!("{relative}/{LOG}");
                let reason = if release.contains(id) || refs.contains(id) || product.contains(id) {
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
                            project: slot.root.clone(),
                            slot: slot.stamp,
                            identity: slot.identity,
                            lock: slot.lock,
                            attempt,
                            log,
                        },
                    });
                }
            }
            slot.identity.unchanged(&slot.dir, c"identity", true)?;
            slot.lock.unchanged(&slot.dir, c"lock", true)?;
            slot.stamp.unchanged(&base, entry, true)?;
        }
        base_stamp.unchanged(&descriptor, c"build-v1", true)?;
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
                &self.host.home,
                self.root,
                self.studio,
                self.days,
                actions,
            ))?);
        }
        Ok(result)
    }
}

fn check_entry(remaining: &mut usize, deadline: Deadline) -> Outcome {
    deadline.left()?;
    *remaining = remaining.checked_sub(1).ok_or_else(|| {
        Failed::blocked(
            "inventory_limit",
            "Cache is too large for one safe inventory.",
        )
    })?;
    Ok(())
}

impl ResultFields {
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
    fn of_stat(st: &libc::stat) -> Self {
        Self {
            dev: st.st_dev as u64,
            ino: st.st_ino,
            uid: st.st_uid,
            mode: u32::from(st.st_mode),
            nlink: st.st_nlink.into(),
            size: st.st_size as u64,
            modified: (st.st_mtime, st.st_mtime_nsec),
            changed: (st.st_ctime, st.st_ctime_nsec),
        }
    }

    fn unchanged(self, parent: &File, name: &CStr, full: bool) -> Outcome {
        let stat = stat_at(parent, name).map_err(|_| stale())?;
        self.matches(&stat, full).then_some(()).ok_or_else(stale)
    }

    fn matches(self, st: &libc::stat, full: bool) -> bool {
        self.dev as libc::dev_t == st.st_dev
            && self.ino == st.st_ino
            && self.uid == st.st_uid
            && self.mode as libc::mode_t == st.st_mode
            && (!full
                || (self.nlink as libc::nlink_t == st.st_nlink
                    && self.size as libc::off_t == st.st_size
                    && self.modified == (st.st_mtime, st.st_mtime_nsec)
                    && self.changed == (st.st_ctime, st.st_ctime_nsec)))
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
        let cache = access::cache(&self.host.home)?;
        let base = access::directory_at(&cache, c"build-v1", cache.metadata()?.dev(), 0o077)
            .map_err(|_| stale())?;
        // Version recovery and automation writers hold the project lock. Take
        // it before slot locks, in the same order as QA and ship.
        let projects: BTreeSet<_> = result.candidates.iter().map(|c| &c.proof.project).collect();
        let mut project_locks = Vec::with_capacity(projects.len());
        for project in projects {
            deadline.left()?;
            project_locks.push(plan::lock(self.host, project)?);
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
        fs,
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
        host: build::BuildHost,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            let root = home.join("Studio/App");
            fs::create_dir_all(root.join("Demo.xcodeproj")).unwrap();
            let mut host = plan::host().unwrap();
            host.home = home.clone();
            host.cwd = root.clone();
            Self {
                _temp: temp,
                home,
                root,
                host,
            }
        }

        fn scope(&self) -> Scope<'_> {
            Scope {
                host: &self.host,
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
            self.automation_for(&self.root, kind)
        }

        fn automation_for(&self, root: &Path, kind: &str) -> PathBuf {
            let mut dir = build::private_cache(&self.home, &self.root).unwrap();
            let hash = plan::hash(root.as_os_str().as_bytes());
            for component in ["automation-v1", &hash, kind] {
                dir.push(component);
                build::directory(&dir, 0o077).unwrap();
            }
            dir
        }
    }

    fn archive_index(root: &Path, ipa: Value) -> Value {
        json!({
            "schema_version": 1,
            "created_at_unix": 100,
            "binding": {
                "project": root,
                "xcode_bundle": root.join("Demo.xcodeproj"),
                "target": "Demo",
                "scheme": "Demo",
                "configuration": "Release",
                "team": "ABCDE12345",
                "asc_app_id": "1234",
                "asc_disabled": false,
            },
            "identity": {
                "bundle_id": "org.example.demo",
                "version": "1.2.0",
                "build_number": "42",
                "platform": "IOS",
            },
            "archive_sha256": plan::hash(b"archive"),
            "archive_signing": "distribution",
            "ipa": ipa,
        })
    }

    fn release_attempt(f: &Fixture, id: &str, root: &Path, ipa: Value) -> (PathBuf, Value) {
        let cache = build::private_cache(&f.home, &f.root).unwrap();
        let release = cache.join(archive::RELEASE_CACHE);
        build::directory(&release, 0o077).unwrap();
        let attempt = release.join(id);
        build::directory(&attempt, 0o077).unwrap();
        let index = archive_index(root, ipa);
        operation::save_receipt(&attempt.join(archive::RECEIPT), &index).unwrap();
        (attempt, index)
    }

    fn record(root: &Path, file: &str, bytes: &[u8]) {
        fs::write(root.join(file), bytes).unwrap();
    }

    fn sized(scope: &Scope<'_>) -> Value {
        serde_json::to_value(inventory::sizes(scope, deadline(), 100_000).unwrap()).unwrap()
    }

    fn class<'a>(inventory: &'a Value, kind: &str) -> &'a Value {
        inventory["classes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["class"] == kind)
            .unwrap()
    }

    #[test]
    fn size_inventory_is_read_only_and_parser_rejects_write_options() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            clean: Args,
        }
        use clap::Parser;
        assert!(Cli::try_parse_from(["clean", "--inventory", "--json"]).is_ok());
        for flags in [
            &["--plan"][..],
            &["--execute"],
            &["--approve", "sha"],
            &["--older-than-days", "30"],
            &["--studio-cache", "--project", "."],
        ] {
            assert!(
                Cli::try_parse_from(
                    ["clean", "--inventory"]
                        .into_iter()
                        .chain(flags.iter().copied())
                )
                .is_err()
            );
        }
        let f = Fixture::new();
        let report = sized(&f.scope());
        let rows = report["classes"].as_array().unwrap();
        assert_eq!(rows.len(), 13);
        assert!(
            rows.windows(2)
                .all(|rows| rows[0]["class"].as_str() < rows[1]["class"].as_str())
        );
        assert!(
            rows.iter()
                .all(|row| row["files"] == 0 && row["known_bytes"] == 0 && row["complete"] == true)
        );
        assert_eq!(report["partial"], false);
        assert!(!f.home.join("Library").exists());
    }

    #[test]
    fn counts_release_automation_and_history_without_build_slots() {
        let f = Fixture::new();
        let ipa =
            json!({"relative_path":"export-Fed123/output/Demo.ipa","sha256":plan::hash(b"ipa")});
        let (attempt, receipt) = release_attempt(&f, "attempt-Abc123", &f.root, ipa);
        let archive = attempt.join("App.xcarchive");
        let derived = attempt.join("DerivedData");
        let export = attempt.join("export-Fed123");
        let output = export.join("output");
        build::directory(&export, 0o077).unwrap();
        for dir in [&archive, &derived, &output] {
            fs::create_dir_all(dir).unwrap();
        }
        record(&archive, "payload", b"archive bytes");
        record(&derived, "debug", b"xyz");
        record(&output, "Demo.ipa", b"ipa!");
        record(&export, "report", b"export");
        record(&attempt, "archive.log", b"log");
        let foreign = f.home.join("OtherProject");
        let (foreign_attempt, _) = release_attempt(&f, "attempt-Zyx987", &foreign, Value::Null);
        fs::create_dir(foreign_attempt.join("App.xcarchive")).unwrap();
        record(&foreign_attempt.join("App.xcarchive"), "notours", &[1; 99]);
        let dir = f.automation("aso").join("history");
        fs::create_dir(&dir).unwrap();
        record(&dir, "reference.json", b"history");
        record(&f.automation("qa"), "evidence.json", b"qa");
        record(&f.automation("runs"), "checkpoint.json", b"runs");
        record(&f.automation("version"), "state", b"other");
        record(&f.automation_for(&foreign, "aso"), "foreign", &[1; 100]);
        let cache = attempt.parent().unwrap().parent().unwrap();
        let screen = cache.join("screen-private");
        fs::create_dir(&screen).unwrap();
        record(&screen, "location-private", &[1; 800]);
        let report = sized(&f.scope());
        assert_eq!(report["partial"], true);
        assert_eq!(class(&report, "build_logs")["complete"], true);
        assert_eq!(class(&report, "archives")["known_bytes"], 13);
        assert_eq!(class(&report, "derived_data")["known_bytes"], 3);
        assert_eq!(class(&report, "ipas")["known_bytes"], 4);
        assert_eq!(
            class(&report, "release_state")["known_bytes"],
            serde_json::to_vec(&receipt).unwrap().len() + 9
        );
        assert_eq!(class(&report, "aso")["known_bytes"], 7);
        assert_eq!(class(&report, "qa")["known_bytes"], 2);
        assert_eq!(class(&report, "runs")["known_bytes"], 4);
        assert_eq!(class(&report, "automation_other")["known_bytes"], 5);
        assert_eq!(class(&report, "screenshots")["known_bytes"], 0);
        assert_eq!(
            class(&report, "screenshots")["excluded"],
            json!(["unscoped"])
        );
        assert!(!report.to_string().contains("private"));
        assert!(!cache.join("build-v1").exists());
        assert!(dir.join("reference.json").is_file());
    }

    #[test]
    fn measures_only_owned_slot_files_and_keeps_incomplete_lower_bounds() {
        let f = Fixture::new();
        let slot = f.slot(&f.root, "Demo");
        let log_path = log(&slot, 31);
        let result = log_path.with_file_name("tests.xcresult");
        fs::create_dir(&result).unwrap();
        record(&result, "manifest", b"result");
        record(&slot.derived, "ordinary", b"data");
        record(&slot.derived, "shared", b"do not count twice");
        fs::hard_link(slot.derived.join("shared"), slot.derived.join("alias")).unwrap();
        symlink(&result, slot.derived.join("result-alias")).unwrap();
        let mut too_deep = slot.derived.clone();
        for _ in 0..48 {
            too_deep.push("d");
        }
        fs::create_dir_all(&too_deep).unwrap();
        record(&too_deep, "deep", &[1; 99]);
        let foreign = f.home.join("Unrelated");
        fs::create_dir_all(foreign.join("Demo.xcodeproj")).unwrap();
        log(&f.slot(&foreign, "Demo"), 31);
        let report = sized(&f.scope());
        assert_eq!(class(&report, "build_logs")["known_bytes"], 17);
        assert_eq!(class(&report, "test_results")["known_bytes"], 6);
        assert_eq!(class(&report, "build_state")["files"], 2);
        assert_eq!(class(&report, "derived_data")["known_bytes"], 4);
        assert_eq!(
            class(&report, "derived_data")["excluded"],
            json!(["inventory_limit", "unsafe_or_unreadable"])
        );
        let bounded =
            serde_json::to_value(inventory::sizes(&f.scope(), deadline(), 1).unwrap()).unwrap();
        assert_eq!(bounded["partial"], true);
        assert_eq!(class(&bounded, "build_logs")["complete"], false);
        assert!(log_path.is_file());
    }

    #[test]
    fn studio_inventory_combines_direct_apps_and_verified_slot_roots() {
        let f = Fixture::new();
        let studio = f.root.parent().unwrap();
        let nested = studio.join("Nested");
        let nested_app = nested.join("NestedApp");
        let verified = studio.join("Folder/Verified");
        for root in [&nested_app, &verified] {
            fs::create_dir_all(root.join("Demo.xcodeproj")).unwrap();
        }
        for root in [studio, &nested] {
            record(
                root,
                "biner.toml",
                b"schema_version = 1\nscope = 'studio'\n",
            );
        }
        for root in [&f.root, &nested_app] {
            record(root, "biner.toml", b"schema_version = 1\nscope = 'app'\n[app]\nname = 'Demo'\nslug = 'demo'\nbundle_id = 'org.example.demo'\n");
        }
        log(&f.slot(&verified, "Demo"), 31);
        log(&f.slot(&nested_app, "Demo"), 31);
        for (root, bytes) in [
            (&f.root, &b"app"[..]),
            (&verified, &b"slot"[..]),
            (&nested_app, &[1; 99][..]),
        ] {
            record(&f.automation_for(root, "aso"), "evidence", bytes);
        }
        let report = sized(&Scope {
            root: studio,
            studio: true,
            ..f.scope()
        });
        assert_eq!(class(&report, "aso")["known_bytes"], 7);
        assert_eq!(class(&report, "build_logs")["known_bytes"], 17);
        assert!(!report.to_string().contains("Nested"));
    }

    #[test]
    fn studio_release_inventory_includes_owned_archive_only_projects() {
        let f = Fixture::new();
        let studio = f.root.parent().unwrap();
        let included = studio.join("Group/Archived");
        let nested_studio = studio.join("NestedStudio");
        let excluded = nested_studio.join("Archived");
        for root in [&included, &excluded] {
            fs::create_dir_all(root.join("Demo.xcodeproj")).unwrap();
        }
        for root in [studio, &nested_studio] {
            record(
                root,
                "biner.toml",
                b"schema_version = 1\nscope = 'studio'\n",
            );
        }
        for (id, root, bytes) in [
            ("attempt-Inc001", &included, &b"mine"[..]),
            ("attempt-Out002", &excluded, &[1; 99][..]),
        ] {
            let (attempt, _) = release_attempt(&f, id, root, Value::Null);
            let archive = attempt.join("App.xcarchive");
            fs::create_dir(&archive).unwrap();
            record(&archive, "payload", bytes);
            record(
                &f.automation_for(root, "aso"),
                "not_a_direct_app_or_slot",
                b"other",
            );
        }
        let scope = Scope {
            root: studio,
            studio: true,
            ..f.scope()
        };
        let report = sized(&scope);
        assert_eq!(class(&report, "archives")["known_bytes"], 4);
        assert_eq!(class(&report, "archives")["complete"], true);
        assert_eq!(class(&report, "aso")["known_bytes"], 0);

        fs::set_permissions(
            included.parent().unwrap(),
            fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        let report = sized(&scope);
        assert_eq!(class(&report, "archives")["known_bytes"], 0);
        assert_eq!(
            class(&report, "archives")["excluded"],
            json!(["unverified_attribution"])
        );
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
        let id = "run-0123456789abcdefghij";
        let qa = f.automation("qa").join(id);
        build::directory(&qa, 0o077).unwrap();
        operation::save_receipt(
            &qa.join("candidate.json"),
            &json!({"schema_version":1, "run_id":id, "root":f.root, "configuration":"Debug",
                "fingerprint":plan::hash(b"fixture"), "product_sha256":plan::hash(b"product"),
                "identity":{}, "lineage":{}, "coverage":{}, "captures":[], "results":[{"xcresult":second}]}),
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
    fn reviewed_qa_preserves_its_references_without_protecting_unrelated_logs() {
        let f = Fixture::new();
        let scope = f.scope();
        let slot = f.slot(&f.root, "Demo");
        let referenced = log(&slot, 31);
        let unrelated = log(&slot, 31);
        drop(slot);
        let id = "run-0123456789abcdefghij";
        let qa = f.automation("qa").join(id);
        build::directory(&qa, 0o077).unwrap();
        let lineage = plan::hash(b"fixture lineage");
        let visual = json!({
            "schema_version": 1, "source_lineage": format!("sha256:{lineage}"), "screens": []
        });
        let identity = archive_index(&f.root, Value::Null)["identity"].clone();
        operation::save_receipt(&qa.join("visual.json"), &visual).unwrap();
        operation::save_receipt(
            &qa.join("candidate.json"),
            &json!({
                "schema_version": 1, "run_id": id, "root": f.root, "configuration": "Debug",
                "fingerprint": plan::hash(b"fixture"), "product_sha256": plan::hash(b"product"),
                "identity": identity, "lineage": {"sha256": lineage}, "coverage": {}, "captures": [],
                "results": [{"xcresult": referenced.with_file_name("tests.xcresult")}],
                "visual_sha256": plan::digest(&visual).unwrap()
            }),
        ).unwrap();
        operation::save_receipt(
            &qa.join("bound-candidate.json"),
            &json!({
                "schema_version": 1, "identity": identity, "archive_sha256": plan::hash(b"archive"),
                "tested_configuration": "Debug-iphonesimulator", "archive_configuration": "Release-iphoneos"
            }),
        ).unwrap();

        let mut result = scope.inventory(deadline()).unwrap();
        assert_eq!(result.candidates.len(), 1);
        let digest = result.approval_digest.clone().unwrap();
        operation::save_receipt(
            &qa.join("visual.json"),
            &json!({"schema_version": 1, "source_lineage": "sha256:changed", "screens": []}),
        )
        .unwrap();
        assert_eq!(
            scope
                .apply(&mut result, Some(&digest), deadline())
                .unwrap_err()
                .code,
            "stale_plan"
        );
        assert!(unrelated.is_file() && referenced.is_file());
        operation::save_receipt(&qa.join("visual.json"), &visual).unwrap();

        let mut result = scope.inventory(deadline()).unwrap();
        let digest = result.approval_digest.clone().unwrap();
        scope.apply(&mut result, Some(&digest), deadline()).unwrap();
        assert!(!unrelated.exists() && referenced.is_file());
    }

    #[test]
    fn incomplete_ship_index_cannot_hide_retained_stage_artifacts() {
        let f = Fixture::new();
        let scope = f.scope();
        let old = log(&f.slot(&f.root, "Demo"), 31);
        let mut planned = scope.inventory(deadline()).unwrap();
        let approval = planned.approval_digest.clone().unwrap();
        let digest = plan::hash(b"ship approval");
        let id = format!("run-{}", &plan::hash(digest.as_bytes())[..20]);
        let run = f.automation("runs").join(&id);
        build::directory(&run, 0o077).unwrap();
        operation::save_receipt(
            &run.join("run.json"),
            &json!({
                "schema_version": 1, "run_id": id, "scope": {"inputs": {"root": f.root}},
                "digest": digest, "created_at": 1, "updated_at": 2, "stages": [], "remote": {}
            }),
        )
        .unwrap();
        assert_eq!(
            scope
                .apply(&mut planned, Some(&approval), deadline())
                .unwrap_err()
                .code,
            "stale_plan"
        );
        assert!(old.is_file());
    }

    #[test]
    fn malformed_product_receipt_cannot_authorize_removal() {
        let f = Fixture::new();
        let scope = f.scope();
        let slot = f.slot(&f.root, "Demo");
        let old = log(&slot, 31);
        let product = slot.slot.join("run-product.json");
        let app = slot
            .derived
            .join("Build/Products/Debug-iphonesimulator/Demo.app");
        drop(slot);
        let mut receipt = json!({
            "schema_version": 1, "root": f.root, "app": app, "configuration": "Debug",
            "created_at_unix": 1, "product_sha256": plan::hash(b"product"),
            "target": "Demo", "scheme": "Demo", "arch": "arm64",
            "destination": "01234567-8901-2345-6789-012345678901", "bundle_id": "org.example.demo",
            "developer": "/fixture/Xcode.app/Contents/Developer",
        });
        operation::save_receipt(&product, &receipt).unwrap();
        let mut planned = scope.inventory(deadline()).unwrap();
        let approval = planned.approval_digest.clone().unwrap();

        receipt.as_object_mut().unwrap().remove("product_sha256");
        operation::save_receipt(&product, &receipt).unwrap();
        assert_eq!(
            scope
                .apply(&mut planned, Some(&approval), deadline())
                .unwrap_err()
                .code,
            "stale_plan"
        );
        assert!(old.is_file());
    }

    #[test]
    fn uncertain_indices_preserve_the_slot() {
        let f = Fixture::new();
        let scope = f.scope();
        let path = log(&f.slot(&f.root, "Demo"), 31);
        let receipt = f
            .automation("intents")
            .join(format!("{}.json", plan::hash(b"change")));
        operation::save_receipt(&receipt, &json!({"schema_version":1, "verified_at":null}))
            .unwrap();
        assert!(
            scope
                .inventory(deadline())
                .unwrap()
                .approval_digest
                .is_none()
        );
        operation::save_receipt(&receipt, &json!({"schema_version":1,"started_at":5,"verified_at":8,"action_sha256":plan::hash(b"change"),"proof":{"verified":true}})).unwrap();
        assert_eq!(scope.inventory(deadline()).unwrap().candidate_bytes, 17);
        for body in [
            &b"{"[..],
            &b"{\"proof\":null,\"proof\":true,\"schema_version\":1,\"started_at\":5,\"verified_at\":8,\"action_sha256\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}"[..],
            &b"{\"proof\":false,\"schema_version\":1,\"started_at\":5,\"verified_at\":8,\"action_sha256\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}"[..],
        ] {
            fs::write(&receipt, body).unwrap();
            assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        }
        assert!(path.is_file());
    }

    #[test]
    fn retained_release_and_tracking_state_never_become_disposable_logs() {
        let f = Fixture::new();
        let scope = f.scope();
        let old = log(&f.slot(&f.root, "Demo"), 31);
        let (attempt, mut receipt) = release_attempt(&f, "attempt-Abc123", &f.root, Value::Null);
        let evidence = attempt.join("archive.log");
        fs::write(&evidence, b"archive evidence").unwrap();
        let index = attempt.join(archive::RECEIPT);
        receipt["log"] = json!(old);
        operation::save_receipt(&index, &receipt).unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        fs::remove_file(&index).unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        receipt.as_object_mut().unwrap().remove("log");
        operation::save_receipt(&index, &receipt).unwrap();
        let aso = f.automation("aso");
        let history = aso.join("history");
        build::directory(&history, 0o077).unwrap();
        let rank = history.join("rank-history.json");
        record(&history, "rank-history.json", b"immutable ranking evidence");
        let tracking = aso.join(format!("tracking-{}.json", plan::hash(b"tracking")));
        operation::save_receipt(&tracking, &json!({"schema_version":1, "verified_at":null}))
            .unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        operation::save_receipt(
            &tracking,
            &json!({
                "schema_version": 1, "verified_at": 10, "storefront": "US", "app_id": "fixture",
                "approval_digest": plan::hash(b"approval"), "expected": plan::hash(b"keywords"),
            }),
        )
        .unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        let bound = plan::digest(&("fixture", "US")).unwrap();
        fs::rename(&tracking, aso.join(format!("tracking-{bound}.json"))).unwrap();
        let mut inventory = scope.inventory(deadline()).unwrap();
        let digest = inventory.approval_digest.clone().unwrap();
        scope
            .apply(&mut inventory, Some(&digest), deadline())
            .unwrap();
        assert_eq!(inventory.removed_bytes, 17);
        assert!(!old.exists() && evidence.is_file() && rank.is_file());
    }

    #[test]
    fn pending_version_recovery_blocks_the_approved_batch_for_that_project() {
        let f = Fixture::new();
        let scope = f.scope();
        let old = log(&f.slot(&f.root, "Demo"), 31);
        let mut planned = scope.inventory(deadline()).unwrap();
        let approval = planned.approval_digest.clone().unwrap();
        let version = f.automation("version");
        let pending = version.join("pending.json");
        symlink(&old, &pending).unwrap();
        let blocked = scope.inventory(deadline()).unwrap();
        assert!(blocked.approval_digest.is_none());
        assert!(
            blocked
                .exclusions
                .iter()
                .any(|r| r.reason == "pending version recovery")
        );
        assert_eq!(
            scope
                .apply(&mut planned, Some(&approval), deadline())
                .unwrap_err()
                .code,
            "stale_plan"
        );
        assert!(old.is_file() && pending.is_symlink());
        fs::remove_file(&pending).unwrap();
        assert_eq!(scope.inventory(deadline()).unwrap().candidate_bytes, 17);
    }

    #[test]
    fn exact_release_journals_are_attributed_and_pending_or_tampered_entries_protect_logs() {
        let f = Fixture::new();
        let scope = f.scope();
        let old = log(&f.slot(&f.root, "Demo"), 31);
        let ipa = plan::hash(b"ipa");
        let (attempt, receipt) = release_attempt(
            &f,
            "attempt-Abc123",
            &f.root,
            json!({
                "relative_path":"export-Abc123/output/Demo.ipa", "sha256":ipa
            }),
        );
        let store = attempt.parent().unwrap().join("reconcile");
        build::directory(&store, 0o077).unwrap();
        let key = crate::release::key(&[
            "1234",
            "1.2.0",
            "42",
            receipt["archive_sha256"].as_str().unwrap(),
            &ipa,
        ]);
        let journal = store.join(format!("{key}.json"));
        let mut state = json!({
            "schema_version":1,"app":"1234","version":"version-id",
            "identity": receipt["identity"], "digest": ipa, "upload_started":1,
        });
        operation::save_receipt(&journal, &state).unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        let report = sized(&scope);
        assert_eq!(
            class(&report, "release_state")["known_bytes"],
            serde_json::to_vec(&receipt).unwrap().len() + serde_json::to_vec(&state).unwrap().len()
        );
        state["upload_id"] = json!("upload-id");
        state["build_id"] = json!("build-id");
        operation::save_receipt(&journal, &state).unwrap();
        assert_eq!(scope.inventory(deadline()).unwrap().candidate_bytes, 17);
        state["digest"] = json!(plan::hash(b"not the bound artifact"));
        operation::save_receipt(&journal, &state).unwrap();
        assert!(scope.inventory(deadline()).unwrap().candidates.is_empty());
        let report = sized(&scope);
        assert_eq!(
            class(&report, "release_state")["known_bytes"],
            serde_json::to_vec(&receipt).unwrap().len()
        );
        assert_eq!(
            class(&report, "release_state")["excluded"],
            json!(["unverified_attribution"])
        );
        assert!(old.is_file());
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
