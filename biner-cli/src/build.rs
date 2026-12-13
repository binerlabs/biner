use crate::{
    build_process,
    build_report::{Evidence, FailureCode},
    config::{self, BundleKind},
    process::{self, Probe},
    report::State,
    simulator::{self, SimulatorInventory},
};
use std::{
    env,
    ffi::{CStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) use crate::build_report::BuildReport;

#[cfg(all(test, target_os = "macos"))]
#[path = "build_fixtures.rs"]
mod tests;

const XCODE_UNAVAILABLE: &str =
    "Select a full Xcode with iOS Simulator support using xcode-select or DEVELOPER_DIR.";
const BOOT_ADVICE: &str =
    "Use the existing simulator workflow to establish at most one booted simulator, then retry.";
const PIN_ADVICE: &str = "Check the primary simulator pin and installed iOS runtime.";
const CACHE_IO: &str = "Could not use the private build cache or log. Check its ownership, permissions, and free space.";
const CACHE_BUSY: &str =
    "Another build is using this project cache; wait for it to finish and retry.";

pub(crate) fn run(explicit: Option<&Path>, timeout: u64) -> BuildReport {
    let start = Instant::now();
    let mut report = BuildReport::new();
    let result = if !cfg!(target_os = "macos") {
        Err((
            FailureCode::XcodeUnavailable,
            "This release supports macOS only.".into(),
        ))
    } else if let Some(host) = BuildHost::system() {
        build(&host, explicit, Duration::from_secs(timeout), &mut report)
    } else {
        Err((
            FailureCode::IoError,
            "Could not verify the effective user's account home.".into(),
        ))
    };
    if let Err((code, message)) = result {
        report.fail(code, message);
    }
    report.duration_ms = start.elapsed().as_millis();
    report
}

type Failed = (FailureCode, String);
fn invalid_project(message: impl Into<String>) -> Failed {
    (FailureCode::InvalidProject, message.into())
}

fn build(
    host: &BuildHost,
    explicit: Option<&Path>,
    timeout: Duration,
    report: &mut BuildReport,
) -> Result<(), Failed> {
    let (root, explicit) =
        config::build_scope(explicit, &host.cwd, &host.home).map_err(invalid_project)?;
    report.project_path = Some(path_text(&root));
    let selection = config::resolve_build(&root, explicit.as_deref(), &host.home, |path| {
        process::plist(path, |args| {
            process::system_probe(&host.plutil, args, Probe::AppleLarge, None)
        })
    })
    .map_err(invalid_project)?;
    report.scheme = Some(selection.scheme.clone());
    let xcode = host
        .xcode(&root)
        .ok_or_else(|| (FailureCode::XcodeUnavailable, XCODE_UNAVAILABLE.into()))?;
    host.destination(
        &xcode.developer,
        &selection.primary_udid,
        &selection.minimum,
    )
    .map_err(|message| (FailureCode::DestinationUnavailable, message))?;
    if !selection.private_destination {
        report.destination_udid = Some(selection.primary_udid.clone());
    }

    let cache = Cache::acquire(&host.home, &root, &selection.bundle, &selection.scheme).map_err(
        |error| match error {
            CacheError::Busy => (FailureCode::CacheBusy, CACHE_BUSY.into()),
            CacheError::Io => (FailureCode::IoError, CACHE_IO.into()),
        },
    )?;
    let result = compile(
        &xcode,
        &host.home,
        &selection,
        &selection.primary_udid,
        &cache,
        timeout,
        report,
    );
    if selection.private_destination {
        report.redact_destination(&selection.primary_udid);
    }
    result
}

pub(crate) fn compile(
    xcode: &Xcode,
    home: &Path,
    selection: &config::BuildSelection,
    pin: &str,
    cache: &Cache,
    timeout: Duration,
    report: &mut BuildReport,
) -> Result<(), Failed> {
    let _phase = crate::profile::phase("xcodebuild");
    cache
        .invalidate_receipts()
        .map_err(|_| (FailureCode::IoError, CACHE_IO.into()))?;
    report.derived_data_path = Some(path_text(&cache.derived));
    let (log, log_path) = cache
        .log()
        .map_err(|_| (FailureCode::IoError, CACHE_IO.into()))?;
    report.log_path = Some(path_text(&log_path));

    let mut command =
        xcode.project_command(home, selection.kind, &selection.bundle, &selection.scheme);
    command
        .args([
            "-configuration",
            "Debug",
            "-destination",
            &destination(pin),
            "-derivedDataPath",
        ])
        .arg(&cache.derived)
        .arg("build");
    let mut evidence = Evidence::new(
        &selection.app_target,
        &selection.app_project,
        &cache.derived,
    );
    let execution = build_process::execute(command, timeout, log, &mut evidence);
    report.xcodebuild_exit_code = execution.status.and_then(|s| s.code());
    let success = execution.failure.is_none() && execution.status.is_some_and(|s| s.success());
    if success {
        report.app_path = evidence.app_path().as_deref().map(path_text);
        report.pass();
    }
    report.record(evidence);
    if let Some(code) = execution.failure {
        return Err((
            code,
            match code {
                FailureCode::Timeout => {
                    "Xcode build timed out before exit and output drain completed."
                }
                FailureCode::Cancelled => "Xcode build was cancelled.",
                FailureCode::SpawnError => "Could not start the selected xcodebuild.",
                _ => CACHE_IO,
            }
            .into(),
        ));
    }
    if !success {
        return Err((
            FailureCode::XcodebuildFailed,
            if report.diagnostics.is_empty() {
                "Xcode build failed without a recognized diagnostic. See the private build log."
            } else {
                "Xcode build failed. See diagnostics and the private build log."
            }
            .into(),
        ));
    }
    Ok(())
}

pub(crate) fn destination(pin: &str) -> String {
    format!("platform=iOS Simulator,id={pin}")
}

pub(crate) fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(crate) enum CacheError {
    Busy,
    Io,
}

impl From<io::Error> for CacheError {
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}

pub(crate) struct Cache {
    _lock: Lock,
    pub slot: PathBuf,
    pub derived: PathBuf,
}

impl Cache {
    pub(crate) fn acquire(
        home: &Path,
        root: &Path,
        bundle: &Path,
        scheme: &str,
    ) -> Result<Self, CacheError> {
        let base = home.join("Library/Caches/biner/build-v1");
        let identity = slot_identity(root, bundle, scheme);
        let slot = base.join(slot_name(&identity));
        if base.starts_with(root) || slot.starts_with(root) || !local(home) {
            return Err(CacheError::Io);
        }
        private_cache(home, root)?;
        directory(&base, 0o077)?;
        directory(&slot, 0o077)?;
        let lock = exclusive_lock(&slot.join("lock"))?;
        label(&slot, &identity)?;
        let derived = slot.join("DerivedData");
        directory(&derived, 0o077)?;
        Ok(Self {
            _lock: lock,
            slot,
            derived,
        })
    }

    /// Removes the run and test product receipts; both are rewritten only after verification.
    pub(crate) fn invalidate_receipts(&self) -> io::Result<()> {
        for path in [self.slot.join("run-product.json"), self.test_receipt()] {
            match fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                result => result?,
            }
        }
        Ok(())
    }

    pub(crate) fn test_receipt(&self) -> PathBuf {
        self.slot.join("test-product.json")
    }

    pub(crate) fn log(&self) -> io::Result<(File, PathBuf)> {
        let attempt = tempfile::Builder::new()
            .prefix("attempt-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.slot)?;
        directory(attempt.path(), 0o077)?;
        let log_path = attempt.path().join("xcodebuild.log");
        let log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&log_path)?;
        let _ = attempt.keep();
        private_file(&log)?;
        Ok((log, log_path))
    }
}

pub(crate) fn private_cache(home: &Path, root: &Path) -> io::Result<PathBuf> {
    cache_path(home, root, directory)
}

pub(crate) fn existing_cache(home: &Path, root: &Path) -> io::Result<Option<PathBuf>> {
    let device = checked_directory(home, 0o022)?.dev();
    match cache_path(home, root, |path, mask| {
        if checked_directory(path, mask)?.dev() != device {
            return Err(io::Error::other("unexpected cache device"));
        }
        Ok(())
    }) {
        Ok(path) => Ok(Some(path)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn cache_path(
    home: &Path,
    root: &Path,
    check: impl Fn(&Path, u32) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let mut path = home.join("Library/Caches/biner");
    if path.starts_with(root) || !local(home) {
        return Err(io::Error::other(
            "cache is not outside the project on a local filesystem",
        ));
    }
    path = home.to_owned();
    for (part, mask) in [("Library", 0o022), ("Caches", 0o022), ("biner", 0o077)] {
        path.push(part);
        check(&path, mask)?;
    }
    Ok(path)
}

pub(crate) struct Lock(File);

impl Lock {
    pub(crate) fn metadata(&self) -> io::Result<fs::Metadata> {
        self.0.metadata()
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // A concurrent fork can retain a duplicate until exec, even with
        // CLOEXEC. Release our flock before closing the owner's descriptor.
        let _ = self.0.unlock();
    }
}

pub(crate) fn exclusive_lock(path: &Path) -> Result<Lock, CacheError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    lock_file(file)
}

pub(crate) fn lock_file(file: File) -> Result<Lock, CacheError> {
    private_file(&file)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Ok(Lock(file))
    } else if io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK) {
        Err(CacheError::Busy)
    } else {
        Err(CacheError::Io)
    }
}

pub(crate) fn slot_identity(root: &Path, bundle: &Path, scheme: &str) -> Vec<u8> {
    let fields = [
        root.as_os_str().as_bytes(),
        bundle.as_os_str().as_bytes(),
        scheme.as_bytes(),
    ];
    let mut identity = Vec::with_capacity(fields.iter().map(|f| f.len() + 1).sum());
    for field in fields {
        identity.extend_from_slice(field);
        identity.push(0);
    }
    identity
}

pub(crate) fn slot_name(identity: &[u8]) -> String {
    let hash = identity.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    format!("{hash:016x}")
}

pub(crate) fn directory(path: &Path, mask: u32) -> io::Result<()> {
    match checked_directory(path, mask) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            match fs::DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e),
            }
            checked_directory(path, mask)?;
        }
        result => {
            result?;
        }
    }
    Ok(())
}

pub(crate) fn checked_directory(path: &Path, mask: u32) -> io::Result<fs::Metadata> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & mask != 0
        || !local(path)
    {
        return Err(io::Error::other("unsafe cache directory"));
    }
    Ok(metadata)
}

#[cfg(target_os = "macos")]
fn local(path: &Path) -> bool {
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return false;
    }
    unsafe { stats.assume_init() }.f_flags & libc::MNT_LOCAL as u32 != 0
}

#[cfg(not(target_os = "macos"))]
fn local(_: &Path) -> bool {
    false
}

pub(crate) fn private_file(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.nlink() != 1
    {
        return Err(io::Error::other("unsafe cache file"));
    }
    Ok(())
}

pub(crate) fn read_label(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    private_file(&file)?;
    let mut contents = Vec::with_capacity(limit.min(1024) + 1);
    file.take(limit as u64 + 1).read_to_end(&mut contents)?;
    if contents.len() > limit {
        return Err(io::Error::other("oversized cache identity"));
    }
    Ok(contents)
}

fn label(slot: &Path, identity: &[u8]) -> io::Result<()> {
    let path = slot.join("identity");
    match read_label(&path, identity.len()) {
        Ok(contents) if contents != identity => {
            return Err(io::Error::other("cache identity mismatch"));
        }
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            for entry in fs::read_dir(slot)? {
                if entry?.file_name() != "lock" {
                    return Err(io::Error::other("unlabelled cache is not empty"));
                }
            }
            let mut file = tempfile::NamedTempFile::new_in(slot)?;
            file.write_all(identity)?;
            private_file(file.as_file())?;
            file.persist_noclobber(path).map_err(|e| e.error)?;
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

pub(crate) struct BuildHost {
    pub cwd: PathBuf,
    pub home: PathBuf,
    developer_override: Option<OsString>,
    plutil: PathBuf,
    xcode_select: PathBuf,
    pub xcrun: PathBuf,
    uname: PathBuf,
}

pub(crate) struct Xcode {
    pub developer: PathBuf,
    executable: PathBuf,
}

impl Xcode {
    pub(crate) fn export_command(&self, home: &Path) -> std::process::Command {
        build_process::command(&self.executable, &self.developer, home)
    }

    pub(crate) fn project_command(
        &self,
        home: &Path,
        kind: BundleKind,
        bundle: &Path,
        scheme: &str,
    ) -> std::process::Command {
        let mut cmd = build_process::command(&self.executable, &self.developer, home);
        cmd.arg(match kind {
            BundleKind::Project => "-project",
            BundleKind::Workspace => "-workspace",
        })
        .arg(bundle)
        .args(["-scheme", scheme]);
        cmd
    }
}

impl BuildHost {
    pub(crate) fn system() -> Option<Self> {
        Some(Self {
            cwd: env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            home: account_home()?,
            developer_override: env::var_os("DEVELOPER_DIR"),
            plutil: "/usr/bin/plutil".into(),
            xcode_select: "/usr/bin/xcode-select".into(),
            xcrun: "/usr/bin/xcrun".into(),
            uname: "/usr/bin/uname".into(),
        })
    }

    pub(crate) fn plist(&self, path: &Path) -> Option<serde_json::Value> {
        process::plist(path, |args| {
            process::system_probe(&self.plutil, args, Probe::AppleLarge, None)
        })
    }

    pub(crate) fn xcode(&self, root: &Path) -> Option<Xcode> {
        self.xcode_for(root, "iPhoneSimulator")
    }

    pub(crate) fn xcode_for(&self, root: &Path, platform: &str) -> Option<Xcode> {
        let developer = process::normalize_developer(
            self.developer_override.clone(),
            || {
                let out =
                    process::system_probe(&self.xcode_select, &["-p"], Probe::Apple, None).ok()?;
                let path = std::str::from_utf8(&out.stdout).ok()?.trim();
                out.status.success().then(|| PathBuf::from(path))
            },
            |p| p.starts_with(root),
        )?;
        let contents = developer.parent()?;
        let app = contents.parent()?;
        if developer.file_name()? != "Developer"
            || contents.file_name()? != "Contents"
            || app.extension()? != "app"
            || app.starts_with(root)
        {
            return None;
        }
        let executable = developer.join("usr/bin/xcodebuild").canonicalize().ok()?;
        if !executable.starts_with(&developer) || !process::executable(&executable) {
            return None;
        }
        let uid = unsafe { libc::geteuid() };
        for p in executable.ancestors().take_while(|p| p.starts_with(app)) {
            let meta = p.symlink_metadata().ok()?;
            if (meta.uid() != 0 && meta.uid() != uid) || meta.mode() & 0o022 != 0 {
                return None;
            }
        }
        let sdks = developer.join(format!("Platforms/{platform}.platform/Developer/SDKs"));
        if !sdks
            .canonicalize()
            .is_ok_and(|p| p.starts_with(&developer) && p.is_dir())
        {
            return None;
        }
        Some(Xcode {
            developer,
            executable,
        })
    }

    fn destination(&self, developer: &Path, pin: &str, minimum: &[u32]) -> Result<(), String> {
        let list = process::system_probe(
            &self.xcrun,
            &["simctl", "list", "--json"],
            Probe::AppleLarge,
            Some(developer),
        )
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<SimulatorInventory>(&out.stdout).ok())
        .ok_or_else(|| format!("Simulator boot inventory could not be verified. {BOOT_ADVICE}"))?;
        let (boot, reason, _) = simulator::boot_policy(&list);
        if boot != State::Pass {
            return Err(format!("{reason} {BOOT_ADVICE}"));
        }
        let arch = self
            .arch()
            .ok_or_else(|| format!("Host architecture could not be verified. {BOOT_ADVICE}"))?;
        let (status, reason, _) = simulator::pinned(
            &list,
            Some(pin),
            None,
            Some(minimum),
            Some(true),
            Some(&arch),
        );
        if status != State::Pass {
            return Err(format!("{reason} {PIN_ADVICE}"));
        }
        Ok(())
    }

    pub(crate) fn arch(&self) -> Option<String> {
        let out = process::system_probe(&self.uname, &["-m"], Probe::Apple, None).ok()?;
        let arch = std::str::from_utf8(&out.stdout).ok()?.trim();
        (out.status.success() && matches!(arch, "arm64" | "x86_64")).then(|| arch.to_owned())
    }
}

fn account_home() -> Option<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let mut buf = vec![0u8; 4096];
    loop {
        let mut account = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // getpwuid_r points fields into buf, which is alive until the path is copied.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                account.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf.len() < 64 * 1024 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        let dir = unsafe { account.assume_init() }.pw_dir;
        if dir.is_null() {
            return None;
        }
        let home = Path::new(std::ffi::OsStr::from_bytes(
            unsafe { CStr::from_ptr(dir) }.to_bytes(),
        ));
        if !home.is_absolute() {
            return None;
        }
        let home = home.canonicalize().ok()?;
        return fs::metadata(&home)
            .ok()
            .filter(|m| m.is_dir() && m.uid() == uid)
            .map(|_| home);
    }
}
