use super::{Identity, Intent, MAX_BINARY, Origin, RECOVERY, hex};
use crate::{
    operation::{self, Deadline, Failed, Outcome},
    plan, process, release_asc,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString, OsStr},
    fs::{File, OpenOptions, Permissions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tempfile::TempDir;

const BIN: &CStr = c"biner";
const LOCK: &CStr = c".biner-session.lock";
const PREVIOUS: &CStr = c"previous";
const RECEIPT: &CStr = c"receipt.json";
const NOFOLLOW: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct DirectoryId {
    device: u64,
    inode: u64,
}

impl DirectoryId {
    fn of(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Stamp {
    device: u64,
    inode: u64,
    uid: u32,
    gid: u32,
    mode: u32,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn of(file: &File) -> io::Result<Self> {
        let m = file.metadata()?;
        if !m.is_file()
            || m.uid() != uid()
            || m.nlink() != 1
            || m.mode() & 0o7022 != 0
            || m.mode() & 0o100 == 0
            || !(32..=MAX_BINARY).contains(&m.len())
        {
            return Err(unsafe_file());
        }
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
            uid: m.uid(),
            gid: m.gid(),
            mode: m.mode(),
            size: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        })
    }

    fn same_after_exchange(&self, other: &Self) -> bool {
        self.device == other.device
            && self.inode == other.inode
            && self.uid == other.uid
            && self.gid == other.gid
            && self.mode == other.mode
            && self.size == other.size
            && self.modified == other.modified
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Binary {
    stamp: Stamp,
    pub(super) sha256: String,
}

impl Binary {
    fn same_after_exchange(&self, other: &Self) -> bool {
        self.sha256 == other.sha256 && self.stamp.same_after_exchange(&other.stamp)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub(super) approval: String,
    pub(super) intent: Intent,
}

struct Directory {
    path: PathBuf,
    file: File,
}

impl Directory {
    fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(NOFOLLOW | libc::O_DIRECTORY)
            .open(path)?;
        Self::validate(&file, false)?;
        Ok(Self {
            path: path.to_owned(),
            file,
        })
    }

    fn child(&self, name: &CStr, private: bool) -> io::Result<Self> {
        let file = self.openat(name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        Self::validate(&file, private)?;
        Ok(Self {
            path: self.path.join(OsStr::from_bytes(name.to_bytes())),
            file,
        })
    }

    fn validate(file: &File, private: bool) -> io::Result<()> {
        let m = file.metadata()?;
        let mask = if private { 0o7077 } else { 0o7022 };
        if !m.is_dir() || m.uid() != uid() || m.mode() & mask != 0 {
            return Err(unsafe_file());
        }
        Ok(())
    }

    fn visible(&self, private: bool) -> io::Result<()> {
        Self::validate(&self.file, private)?;
        let current = Self::open(&self.path)?;
        if DirectoryId::of(&current.file)? != DirectoryId::of(&self.file)? {
            return Err(unsafe_file());
        }
        Ok(())
    }

    fn openat(&self, name: &CStr, flags: i32, mode: libc::mode_t) -> io::Result<File> {
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                flags | NOFOLLOW,
                mode as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn absent(&self, name: &CStr) -> io::Result<bool> {
        let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
        let rc = unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                info.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc == 0 {
            return Ok(false);
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            Ok(true)
        } else {
            Err(error)
        }
    }

    fn stamp(&self, name: &CStr) -> io::Result<Stamp> {
        Stamp::of(&self.openat(name, libc::O_RDONLY, 0)?)
    }

    fn binary(&self, name: &CStr, target: &str, deadline: Deadline) -> Outcome<(File, Binary)> {
        let mut file = self.openat(name, libc::O_RDONLY, 0)?;
        let before = Stamp::of(&file)?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 64 * 1024];
        file.read_exact(&mut buffer[..32])?;
        if !macho_header(&buffer[..32], target) {
            return Err(Failed::blocked(
                "update_incompatible_binary",
                "The executable is not a thin native macOS Mach-O for the exact target.",
            ));
        }
        hash.update(&buffer[..32]);
        let mut seen = 32;
        loop {
            deadline.left()?;
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            seen += n as u64;
            if seen > before.size {
                return Err(plan::stale());
            }
            hash.update(&buffer[..n]);
        }
        if seen != before.size || Stamp::of(&file)? != before || self.stamp(name)? != before {
            return Err(plan::stale());
        }
        file.seek(SeekFrom::Start(0))?;
        Ok((
            file,
            Binary {
                stamp: before,
                sha256: crate::archive_fs::hex(&hash.finalize()),
            },
        ))
    }

    fn receipt(&self) -> Outcome<Record> {
        let file = self.openat(RECEIPT, libc::O_RDONLY, 0)?;
        crate::build::private_file(&file)?;
        let mut bytes = Vec::new();
        file.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 64 * 1024 {
            return Err(unsafe_file().into());
        }
        serde_json::from_slice(&bytes).map_err(|_| unsafe_file().into())
    }
}

pub(super) struct Installation {
    home: PathBuf,
    dir: Directory,
}

pub(super) fn session_guard() -> Outcome<Option<File>> {
    if !cfg!(target_os = "macos") || uid() == 0 {
        return Ok(None);
    }
    // A legacy or unsupported installation cannot take the exclusive lock.
    // Do not impede unrelated CLI use where there is no supported location.
    match account_home().and_then(Installation::locate) {
        Ok(Some(installation))
            if std::env::current_exe().ok().as_ref() == Some(&installation.destination()) =>
        {
            installation.lock(false).map(Some)
        }
        // Development builds and disposable fixtures are not the managed executable.
        _ => Ok(None),
    }
}

impl Installation {
    pub(super) fn open() -> Outcome<Self> {
        let installation = Self::locate(account_home()?)?.ok_or_else(unsafe_install)?;
        let prefix = Directory::open(installation.dir.path.parent().ok_or_else(unsafe_install)?)?;
        if !prefix.absent(c".crates.toml")?
            || !prefix.absent(c".crates2.json")?
            || !prefix.absent(c"Cellar")?
        {
            return Err(Failed::blocked(
                "update_managed_installation",
                "This prefix contains package-manager installation metadata. Manage the binary using its package manager instead.",
            ));
        }
        Ok(installation)
    }

    pub(super) fn locate(home: PathBuf) -> Outcome<Option<Self>> {
        if !release_asc::trusted(&home) || uid() == 0 {
            return Err(unsafe_install());
        }
        let home_dir = Directory::open(&home).map_err(|_| unsafe_install())?;
        let bin = home_dir
            .child(c".local", false)
            .and_then(|local| local.child(c"bin", false));
        match bin {
            Ok(dir) => Ok(Some(Self { home, dir })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(unsafe_install()),
        }
    }

    #[cfg(test)]
    pub(super) fn fixture(path: &Path) -> Self {
        Self {
            home: path.to_owned(),
            dir: Directory::open(path).unwrap(),
        }
    }

    pub(super) fn home(&self) -> &Path {
        &self.home
    }

    pub(super) fn destination(&self) -> PathBuf {
        self.dir.path.join("biner")
    }

    pub(super) fn id(&self) -> Outcome<DirectoryId> {
        Ok(DirectoryId::of(&self.dir.file)?)
    }

    pub(super) fn lock(&self, exclusive: bool) -> Outcome<File> {
        self.dir.visible(false).map_err(|_| unsafe_install())?;
        if exclusive && !local_filesystem(&self.dir.file) {
            return Err(unsafe_install());
        }
        let file = self
            .dir
            .openat(LOCK, libc::O_RDWR | libc::O_CREAT, 0o600)
            .map_err(|_| unsafe_install())?;
        let visible = self
            .dir
            .openat(LOCK, libc::O_RDONLY, 0)
            .map_err(|_| unsafe_install())?;
        crate::build::private_file(&file).map_err(|_| unsafe_install())?;
        if DirectoryId::of(&file)? != DirectoryId::of(&visible)? {
            return Err(unsafe_install());
        }
        let flag = if exclusive {
            libc::LOCK_EX
        } else {
            libc::LOCK_SH
        } | libc::LOCK_NB;
        if unsafe { libc::flock(file.as_raw_fd(), flag) } != 0 {
            let err = io::Error::last_os_error();
            return Err(if err.kind() == io::ErrorKind::WouldBlock {
                Failed::blocked(
                    "update_sessions_busy",
                    "A Biner session or updater holds the lock. Close competing sessions and retry; never remove the lock file.",
                )
            } else {
                unsafe_install()
            });
        }
        Ok(file)
    }

    pub(super) fn running(
        &self,
        identity: &Identity,
        target: &str,
        deadline: Deadline,
    ) -> Outcome<Binary> {
        if !identity.valid(target)
            || std::env::current_exe()
                .and_then(|bin| bin.canonicalize())
                .ok()
                .as_deref()
                != Some(self.destination().as_path())
        {
            return Err(unexpected_current());
        }
        self.dir.visible(false).map_err(|_| unsafe_install())?;
        let (_, snapshot) = self
            .dir
            .binary(BIN, target, deadline)
            .map_err(|_| unexpected_current())?;
        probe_identity(&self.destination(), &self.home, identity, deadline)?;
        self.check_entry(BIN, &snapshot)
            .map_err(|_| unexpected_current())?;
        Ok(snapshot)
    }

    pub(super) fn check_transaction(&self, intent: &Intent, approval: &str) -> Outcome {
        self.dir.visible(false).map_err(|_| unsafe_install())?;
        if !self.dir.absent(c"biner.previous")?
            || !self.dir.absent(&transaction_name(intent, approval))?
        {
            return Err(Failed::blocked(
                "update_backup_conflict",
                "A previous executable or transaction already occupies the recovery location. Inspect and retain or relocate the existing verified backup before retrying; Biner never overwrites it.",
            ));
        }
        Ok(())
    }

    pub(super) fn backup(
        &self,
        current: &Binary,
        identity: &Identity,
        deadline: Deadline,
    ) -> Outcome<(Record, File)> {
        let name = update_name(&current.sha256);
        let saved = self
            .dir
            .child(&name, true)
            .map_err(|_| unavailable_backup())?;
        let record = saved.receipt().map_err(|_| unavailable_backup())?;
        let intent = &record.intent;
        if !hex(&record.approval, 64)
            || record.approval != plan::digest(intent)?
            || !matches!(intent.origin, Origin::Release(_))
            || intent.schema_version != 1
            || intent.directory != self.id()?
            || intent.installation != self.destination()
            || intent.replacement_sha256 != current.sha256
            || intent.replacement_identity != *identity
            || !intent.current_identity.valid(&identity.target)
        {
            return Err(unavailable_backup());
        }
        let (file, old) = saved
            .binary(PREVIOUS, &identity.target, deadline)
            .map_err(|_| unavailable_backup())?;
        if !intent.current.same_after_exchange(&old) {
            return Err(unavailable_backup());
        }
        Ok((record, file))
    }

    pub(super) fn stage(&self) -> Outcome<Staged> {
        self.dir.visible(false).map_err(|_| unsafe_install())?;
        let tmp = tempfile::Builder::new()
            .prefix(".biner-stage-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(&self.dir.path)?;
        let name =
            CString::new(tmp.path().file_name().unwrap().as_bytes()).map_err(|_| unsafe_file())?;
        let dir = self.dir.child(&name, true)?;
        let binary = dir.openat(PREVIOUS, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o600)?;
        Ok(Staged {
            tmp: Some(tmp),
            name,
            dir,
            writer: Some(binary),
            verified: None,
        })
    }

    pub(super) fn publish(
        &self,
        staged: &mut Staged,
        record: &Record,
        deadline: Deadline,
    ) -> Outcome<Published> {
        let intent = &record.intent;
        let name = transaction_name(intent, &record.approval);
        deadline.left()?;
        let binary = staged.verified.take().ok_or_else(plan::stale)?;
        if binary.sha256 != intent.replacement_sha256 || staged.dir.stamp(PREVIOUS)? != binary.stamp
        {
            return Err(plan::stale());
        }
        let mut receipt = staged.dir.openat(
            RECEIPT,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        serde_json::to_writer(&mut receipt, record).map_err(io::Error::other)?;
        receipt.sync_all()?;
        staged.dir.file.sync_all()?;
        self.check_transaction(intent, &record.approval)?;
        self.check_installation(intent)?;
        self.check_entry(BIN, &intent.current)?;
        staged.dir.visible(true)?;
        rename(&self.dir, &staged.name, &self.dir, &name, Rename::NoClobber)?;
        // From here on, even interruption or fsync failure must leave the durable intent and both files available.
        let path = self.dir.path.join(OsStr::from_bytes(name.to_bytes()));
        let _ = staged.tmp.take().unwrap().keep();
        let recover = || {
            Failed::blocked(
                "update_recovery_required",
                format!("{}: {RECOVERY}", path.display()),
            )
        };
        self.dir.file.sync_all().map_err(|_| recover())?;
        let dir = self.dir.child(&name, true).map_err(|_| recover())?;
        if DirectoryId::of(&dir.file)? != DirectoryId::of(&staged.dir.file)? {
            return Err(recover());
        }
        Ok(Published { dir, binary })
    }

    pub(super) fn replace(
        &self,
        published: Published,
        record: &Record,
        deadline: Deadline,
        probe: impl Fn(&Path, &Path, &Identity, Deadline) -> Outcome,
    ) -> Result<(), ReplacementError> {
        let intent = &record.intent;
        let target = &intent.replacement_identity.target;
        let exchange = || rename(&self.dir, BIN, &published.dir, PREVIOUS, Rename::Exchange);
        let visible = || -> Outcome {
            self.check_installation(intent)?;
            published.dir.visible(true)?;
            Ok(())
        };
        if deadline.left().is_err()
            || visible().is_err()
            || self.check_entry(BIN, &intent.current).is_err()
            || !published
                .dir
                .stamp(PREVIOUS)
                .is_ok_and(|stamp| stamp == published.binary.stamp)
            || exchange().is_err()
        {
            return Err(ReplacementError::Unchanged);
        }
        let pair = |deadline| -> Outcome<(Binary, Binary)> {
            visible()?;
            let (_, installed) = self.dir.binary(BIN, target, deadline)?;
            let (_, displaced) = published.dir.binary(PREVIOUS, target, deadline)?;
            Ok((installed, displaced))
        };
        let unchanged = |installed: &Binary, displaced: &Binary| -> Outcome {
            visible()?;
            self.check_entry(BIN, installed)?;
            if published.dir.stamp(PREVIOUS)? != displaced.stamp {
                return Err(plan::stale());
            }
            Ok(())
        };
        let sync = || -> Outcome {
            self.dir.file.sync_all()?;
            published.dir.file.sync_all()?;
            Ok(())
        };
        if let Ok((installed, displaced)) = pair(deadline)
            && published.binary.same_after_exchange(&installed)
            && intent.current.same_after_exchange(&displaced)
            && probe(
                &self.destination(),
                &self.home,
                &intent.replacement_identity,
                deadline,
            )
            .is_ok()
            && unchanged(&installed, &displaced).is_ok()
            && sync().is_ok()
        {
            return Ok(());
        }
        // Recovery has its own short grace period, even if the capability check used the requested deadline.
        let recovery = Deadline(std::time::Instant::now() + Duration::from_secs(10));
        if let Ok((installed, displaced)) = pair(recovery)
            && published.binary.same_after_exchange(&installed)
            && unchanged(&installed, &displaced).is_ok()
            && exchange().is_ok()
            && pair(recovery).is_ok_and(|(restored, saved)| {
                displaced.same_after_exchange(&restored) && installed.same_after_exchange(&saved)
            })
            && sync().is_ok()
        {
            return Err(if intent.current.same_after_exchange(&displaced) {
                ReplacementError::Restored
            } else {
                ReplacementError::Unchanged
            });
        }
        Err(ReplacementError::Uncertain)
    }

    fn check_installation(&self, intent: &Intent) -> Outcome {
        self.dir.visible(false).map_err(|_| unsafe_install())?;
        if intent.directory != self.id()? || intent.installation != self.destination() {
            return Err(plan::stale());
        }
        Ok(())
    }

    fn check_entry(&self, name: &CStr, expected: &Binary) -> Outcome {
        if self.dir.stamp(name)? != expected.stamp {
            return Err(plan::stale());
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn snapshot(&self, target: &str, deadline: Deadline) -> Outcome<Binary> {
        self.dir
            .binary(BIN, target, deadline)
            .map(|(_, binary)| binary)
    }
}

pub(super) struct Staged {
    tmp: Option<TempDir>,
    name: CString,
    dir: Directory,
    writer: Option<File>,
    verified: Option<Binary>,
}

impl Staged {
    pub(super) fn file(&mut self) -> &mut File {
        self.writer.as_mut().unwrap()
    }

    pub(super) fn verify(&mut self, intent: &Intent, home: &Path, deadline: Deadline) -> Outcome {
        self.finish(intent, home, deadline, probe_identity)
    }

    pub(super) fn finish(
        &mut self,
        intent: &Intent,
        home: &Path,
        deadline: Deadline,
        probe: impl Fn(&Path, &Path, &Identity, Deadline) -> Outcome,
    ) -> Outcome {
        let writer = self.writer.take().ok_or_else(plan::stale)?;
        writer.set_permissions(Permissions::from_mode(0o755))?;
        writer.sync_all()?;
        // Close the writable handle before attempting exec.
        drop(writer);
        self.dir.visible(true)?;
        let target = &intent.replacement_identity.target;
        let (_, binary) = self.dir.binary(PREVIOUS, target, deadline)?;
        if binary.sha256 != intent.replacement_sha256 {
            return Err(plan::stale());
        }
        probe(
            &self.dir.path.join("previous"),
            home,
            &intent.replacement_identity,
            deadline,
        )?;
        if self.dir.stamp(PREVIOUS)? != binary.stamp {
            return Err(plan::stale());
        }
        self.verified = Some(binary);
        Ok(())
    }
}

pub(super) struct Published {
    dir: Directory,
    binary: Binary,
}

impl Published {
    pub(super) fn path(&self) -> &Path {
        &self.dir.path
    }
    pub(super) fn previous(&self) -> PathBuf {
        self.dir.path.join("previous")
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum ReplacementError {
    Unchanged,
    Restored,
    Uncertain,
}

enum Rename {
    NoClobber,
    Exchange,
}

#[cfg(target_os = "macos")]
fn rename(
    a: &Directory,
    a_name: &CStr,
    b: &Directory,
    b_name: &CStr,
    mode: Rename,
) -> io::Result<()> {
    let flags = match mode {
        Rename::NoClobber => libc::RENAME_EXCL,
        Rename::Exchange => libc::RENAME_SWAP,
    };
    let rc = unsafe {
        libc::renameatx_np(
            a.file.as_raw_fd(),
            a_name.as_ptr(),
            b.file.as_raw_fd(),
            b_name.as_ptr(),
            flags,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn rename(_: &Directory, _: &CStr, _: &Directory, _: &CStr, _: Rename) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic exchange requires macOS",
    ))
}

pub(super) fn copy_backup(input: &mut File, output: &mut File, deadline: Deadline) -> Outcome {
    let size = Stamp::of(input)?.size;
    let mut copied = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        deadline.left()?;
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        copied += n as u64;
        if copied > size {
            return Err(plan::stale());
        }
        output.write_all(&buffer[..n])?;
    }
    if copied != size {
        return Err(plan::stale());
    }
    Ok(())
}

fn transaction_name(intent: &Intent, approval: &str) -> CString {
    match &intent.origin {
        Origin::Release(_) => update_name(&intent.replacement_sha256),
        Origin::Rollback { .. } => CString::new(format!(".biner-rollback-{approval}")).unwrap(),
    }
}

fn update_name(sha256: &str) -> CString {
    CString::new(format!(".biner-update-{sha256}")).unwrap()
}

fn uid() -> u32 {
    unsafe { libc::geteuid() }
}

#[cfg(target_os = "macos")]
fn local_filesystem(dir: &File) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    unsafe {
        libc::fstatfs(dir.as_raw_fd(), info.as_mut_ptr()) == 0
            && info.assume_init().f_flags & libc::MNT_LOCAL as u32 != 0
    }
}

#[cfg(not(target_os = "macos"))]
fn local_filesystem(_: &File) -> bool {
    false
}

fn account_home() -> Outcome<PathBuf> {
    let mut buf = [0u8; 16 * 1024];
    let mut passwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid(),
            passwd.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut found,
        )
    };
    if rc != 0 || found.is_null() {
        return Err(unsafe_install());
    }
    let entry = unsafe { passwd.assume_init() };
    if entry.pw_dir.is_null() {
        return Err(unsafe_install());
    }
    let home = unsafe { CStr::from_ptr(entry.pw_dir) };
    let path = PathBuf::from(OsStr::from_bytes(home.to_bytes()));
    if !path.is_absolute() {
        return Err(unsafe_install());
    }
    Ok(path)
}

pub(super) fn native_target() -> Outcome<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Ok("aarch64-apple-darwin");
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        let mut translated = 0i32;
        let mut len = std::mem::size_of_val(&translated);
        let rc = unsafe {
            libc::sysctlbyname(
                c"sysctl.proc_translated".as_ptr(),
                (&mut translated as *mut i32).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if (rc == 0 && len == std::mem::size_of_val(&translated) && translated == 0)
            || (rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT))
        {
            return Ok("x86_64-apple-darwin");
        }
    }
    Err(Failed::blocked(
        "update_incompatible_platform",
        "Self-update requires a native arm64 or x86_64 macOS build, not a translated or unknown target.",
    ))
}

fn macho_header(header: &[u8], target: &str) -> bool {
    let cputype: u32 = match target {
        "aarch64-apple-darwin" => 0x0100_000c,
        "x86_64-apple-darwin" => 0x0100_0007,
        _ => return false,
    };
    header[..4] == [0xcf, 0xfa, 0xed, 0xfe]
        && header[4..8] == cputype.to_le_bytes()
        && header[12..16] == 2u32.to_le_bytes() // MH_EXECUTE
}

#[derive(Deserialize)]
struct Capability {
    identity: Identity,
    commands: Vec<CapabilityCommand>,
}

#[derive(Deserialize)]
struct CapabilityCommand {
    name: String,
    flags: Vec<String>,
}

pub(super) fn probe_identity(
    path: &Path,
    home: &Path,
    expected: &Identity,
    deadline: Deadline,
) -> Outcome {
    let mut command = Command::new(path);
    command
        .env_clear()
        .current_dir(process::EMPTY)
        .env("HOME", home)
        .env("PATH", process::SYSTEM_PATH)
        .env("LC_ALL", "C")
        .args(["capabilities", "--json"]);
    let output = operation::capture(
        command,
        deadline.capped(Duration::from_secs(10)),
        512 * 1024,
    )?;
    let capability: Capability = operation::json(
        &output,
        "update_identity_unverified",
        "Could not read the executable's required capabilities --json identity.",
    )?;
    let compatible = capability.commands.iter().any(|command| {
        command.name == "update"
            && [
                "--plan",
                "--execute",
                "--approve",
                "--rollback",
                "--confirm-idle",
                "--json",
            ]
            .iter()
            .all(|flag| command.flags.iter().any(|advertised| advertised == *flag))
    });
    if capability.identity != *expected || !compatible {
        return Err(Failed::blocked(
            "update_identity_unverified",
            "The executable did not report the exact approved release, platform and capability identity.",
        ));
    }
    Ok(())
}

fn unsafe_file() -> io::Error {
    io::Error::other("unsafe update path or file")
}

fn unsafe_install() -> Failed {
    Failed::blocked(
        "update_unsafe_installation",
        "Only the existing manually installed ~/.local/bin/biner is supported. Its canonical owner-controlled path and lock must not be symlinks, shared, or writable by others. Never change package-manager paths for this command.",
    )
}

pub(super) fn unexpected_current() -> Failed {
    Failed::blocked(
        "update_unexpected_current",
        "Invoke the existing clean release at ~/.local/bin/biner directly; it must report its exact build and capability identity. For an older release without this proof, use the documented separately approved manual replacement.",
    )
}

fn unavailable_backup() -> Failed {
    Failed::blocked(
        "update_backup_unverified",
        "No intact rollback receipt and original executable match this installation. Retain any files present and inspect their recorded digests before manual recovery.",
    )
}
