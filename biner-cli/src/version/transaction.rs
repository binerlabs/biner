use crate::{
    build,
    operation::{Deadline, Failed, Outcome},
    plan,
};
use serde::Serialize;
use std::{
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

const LIMIT: u64 = 8 * 1024 * 1024;
const PENDING: &str = "pending.json";
const REPLACEMENT: &str = "replacement";

enum Rename {
    Swap,
    NoClobber,
}

pub(super) fn recovery() -> Failed {
    Failed::blocked(
        "version_recovery_required",
        "Keep the private version/pending.json marker and sibling originals. Compare the recorded old and proposed hashes, inspect any displaced files, and recover the pair manually without replacing intervening edits before retrying.",
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Stamp {
    device: u64,
    inode: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<&fs::Metadata> for Stamp {
    fn from(m: &fs::Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

impl Stamp {
    // The exchange can update inode change time even when bytes, permissions,
    // and the inode itself are unchanged.
    fn unchanged_by_exchange(&self, other: &Self) -> bool {
        self.device == other.device
            && self.inode == other.inode
            && self.mode == other.mode
            && self.uid == other.uid
            && self.gid == other.gid
            && self.modified == other.modified
    }
}

#[derive(Serialize)]
pub(super) struct DirectoryId {
    device: u64,
    inode: u64,
}
impl DirectoryId {
    fn of(dir: &File) -> io::Result<Self> {
        let m = dir.metadata()?;
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
        })
    }
    fn matches(&self, dir: &File) -> io::Result<bool> {
        let m = dir.metadata()?;
        Ok(self.device == m.dev() && self.inode == m.ino())
    }
}

pub(super) struct Original {
    pub path: PathBuf,
    pub text: String,
    pub sha256: String,
    pub stamp: Stamp,
    pub root_id: DirectoryId,
    pub parent_id: DirectoryId,
    parent: File,
}

impl Original {
    pub(super) fn read(root: &Path, absolute: &Path) -> Outcome<Self> {
        let relative = absolute
            .strip_prefix(root)
            .map_err(|_| super::declarations())?;
        if relative.to_str().is_none()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(super::declarations());
        }
        let (base, parent) = parent_at(root, relative)?;
        let name = relative.file_name().ok_or_else(super::declarations)?;
        let (bytes, stamp) = read_at(&parent, name, &DirectoryId::of(&base)?)?;
        let sha256 = plan::hash(&bytes);
        let text = String::from_utf8(bytes).map_err(|_| super::declarations())?;
        Ok(Self {
            path: relative.to_owned(),
            text,
            sha256,
            stamp,
            root_id: DirectoryId::of(&base)?,
            parent_id: DirectoryId::of(&parent)?,
            parent,
        })
    }

    pub(super) fn recheck(&self, root: &Path) -> Outcome {
        self.check_parent(root)?;
        let (bytes, stamp) = self.read_current()?;
        if stamp != self.stamp || bytes != self.text.as_bytes() {
            return Err(plan::stale());
        }
        Ok(())
    }

    fn check_parent(&self, root: &Path) -> Outcome {
        let (base, parent) = parent_at(root, &self.path).map_err(|_| plan::stale())?;
        if !self.root_id.matches(&base)? || !self.parent_id.matches(&parent)? {
            return Err(plan::stale());
        }
        Ok(())
    }

    fn read_current(&self) -> io::Result<(Vec<u8>, Stamp)> {
        read_at(&self.parent, self.name(), &self.root_id)
    }

    fn name(&self) -> &OsStr {
        self.path.file_name().expect("validated relative file")
    }
}

fn unsafe_path() -> io::Error {
    io::Error::other("unsafe version input")
}

fn parent_at(root: &Path, relative: &Path) -> io::Result<(File, File)> {
    let base = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    let device = base.metadata()?.dev();
    check_directory(&base, device, 0o022)?;
    let mut parent = base.try_clone()?;
    for part in relative.parent().ok_or_else(unsafe_path)?.components() {
        let Component::Normal(name) = part else {
            return Err(unsafe_path());
        };
        parent = open_at(&parent, name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        check_directory(&parent, device, 0o022)?;
    }
    Ok((base, parent))
}

fn check_directory(file: &File, device: u64, mask: u32) -> io::Result<()> {
    let m = file.metadata()?;
    if !m.is_dir()
        || m.dev() != device
        || m.mode() & mask != 0
        || m.uid() != unsafe { libc::geteuid() }
    {
        return Err(unsafe_path());
    }
    Ok(())
}

fn read_at(parent: &File, name: &OsStr, base: &DirectoryId) -> io::Result<(Vec<u8>, Stamp)> {
    let file = open_at(parent, name, libc::O_RDONLY, 0)?;
    let m = file.metadata()?;
    if !m.is_file()
        || m.dev() != base.device
        || m.nlink() != 1
        || m.mode() & 0o7022 != 0
        || m.uid() != unsafe { libc::geteuid() }
        || m.len() > LIMIT
    {
        return Err(unsafe_path());
    }
    let stamp = Stamp::from(&m);
    let mut bytes = Vec::with_capacity(m.len() as usize);
    (&file).take(LIMIT + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if bytes.len() as u64 != m.len() || stamp != Stamp::from(&after) || after.nlink() != 1 {
        return Err(unsafe_path());
    }
    Ok((bytes, stamp))
}

fn open_at(
    parent: &File,
    name: &OsStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> io::Result<File> {
    let name = cstr(name)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            libc::c_int::from(mode),
        )
    };
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn cstr(name: &OsStr) -> io::Result<CString> {
    if name.as_bytes().contains(&b'/') || name == "." || name == ".." {
        return Err(unsafe_path());
    }
    CString::new(name.as_bytes()).map_err(io::Error::other)
}

fn unlink_at(parent: &File, name: &OsStr, flags: libc::c_int) -> io::Result<()> {
    let name = cstr(name)?;
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn rename_at(a: &File, a_name: &OsStr, b: &File, b_name: &OsStr, mode: Rename) -> io::Result<()> {
    let a_name = cstr(a_name)?;
    let b_name = cstr(b_name)?;
    let flags = match mode {
        Rename::Swap => libc::RENAME_SWAP,
        Rename::NoClobber => libc::RENAME_EXCL,
    };
    if unsafe {
        libc::renameatx_np(
            a.as_raw_fd(),
            a_name.as_ptr(),
            b.as_raw_fd(),
            b_name.as_ptr(),
            flags,
        )
    } == -1
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn rename_at(_: &File, _: &OsStr, _: &File, _: &OsStr, _: Rename) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic file exchange unavailable",
    ))
}

#[cfg(target_os = "macos")]
fn copy_metadata(source: &File, target: &File) -> io::Result<()> {
    unsafe extern "C" {
        fn fcopyfile(
            from: libc::c_int,
            to: libc::c_int,
            state: *mut libc::c_void,
            flags: u32,
        ) -> libc::c_int;
    }
    const COPYFILE_ACL: u32 = 1;
    const COPYFILE_XATTR: u32 = 1 << 2;
    if unsafe {
        fcopyfile(
            source.as_raw_fd(),
            target.as_raw_fd(),
            std::ptr::null_mut(),
            COPYFILE_ACL | COPYFILE_XATTR,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn copy_metadata(_: &File, _: &File) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

struct Area {
    parent: File,
    dir: File,
    name: String,
    entries: Vec<&'static str>,
    keep: bool,
}

impl Area {
    fn create(parent: &File, prefix: &str) -> io::Result<Self> {
        let mut nonce = [0; 12];
        File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let name = format!("{prefix}{}", crate::archive_fs::hex(&nonce));
        let basename = cstr(OsStr::new(&name))?;
        let owned_parent = parent.try_clone()?;
        if unsafe { libc::mkdirat(parent.as_raw_fd(), basename.as_ptr(), 0o700) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let dir = open_at(
            parent,
            OsStr::new(&name),
            libc::O_RDONLY | libc::O_DIRECTORY,
            0,
        )?;
        check_directory(&dir, parent.metadata()?.dev(), 0o077)?;
        Ok(Self {
            parent: owned_parent,
            dir,
            name,
            entries: vec![],
            keep: false,
        })
    }

    fn write(&mut self, name: &'static str, bytes: &[u8]) -> io::Result<File> {
        let mut file = open_at(
            &self.dir,
            OsStr::new(name),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        self.entries.push(name);
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(file)
    }

    fn publish_last(&mut self, name: &'static str) -> io::Result<()> {
        debug_assert_eq!(self.entries.last(), Some(&name));
        rename_at(
            &self.dir,
            OsStr::new(name),
            &self.parent,
            OsStr::new(name),
            Rename::NoClobber,
        )?;
        self.entries.pop();
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        self.dir.sync_all()?;
        self.parent.sync_all()
    }

    fn clear(&mut self) -> io::Result<()> {
        let name = OsStr::new(&self.name);
        let at = open_at(&self.parent, name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        if !DirectoryId::of(&self.dir)?.matches(&at)? {
            return Err(unsafe_path());
        }
        while let Some(entry) = self.entries.last() {
            unlink_at(&self.dir, OsStr::new(entry), 0)?;
            self.entries.pop();
        }
        self.dir.sync_all()?;
        unlink_at(&self.parent, name, libc::AT_REMOVEDIR)?;
        self.parent.sync_all()
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        if !self.keep {
            let _ = self.clear();
        }
    }
}

pub(super) fn check_pending(host: &build::BuildHost, root: &Path) -> Outcome {
    let Some(mut dir) = build::existing_cache(&host.home, root).map_err(|_| recovery())? else {
        return Ok(());
    };
    let device = dir.symlink_metadata().map_err(|_| recovery())?.dev();
    let key = plan::hash(root.as_os_str().as_bytes());
    for component in ["automation-v1", &key, "version"] {
        dir.push(component);
        match build::checked_directory(&dir, 0o077) {
            Ok(m) if m.dev() == device => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            _ => return Err(recovery()),
        }
    }
    match dir.join(PENDING).symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(recovery()),
    }
}

struct Staged<'a> {
    original: &'a Original,
    proposal: &'a str,
    stamp: Stamp,
    area: Area,
    displaced: Option<(String, Stamp)>,
    applied: Option<Stamp>,
    swapped: bool,
}

impl<'a> Staged<'a> {
    fn new(original: &'a Original, proposal: &'a str) -> Outcome<Self> {
        let mut area = Area::create(&original.parent, ".biner-version-")?;
        let file = area.write(REPLACEMENT, proposal.as_bytes())?;
        if file.metadata()?.gid() != original.stamp.gid
            && unsafe { libc::fchown(file.as_raw_fd(), !0, original.stamp.gid) } == -1
        {
            return Err(io::Error::last_os_error().into());
        }
        file.set_permissions(Permissions::from_mode(original.stamp.mode & 0o777))?;
        let source = open_at(&original.parent, original.name(), libc::O_RDONLY, 0)?;
        if Stamp::from(&source.metadata()?) != original.stamp {
            return Err(plan::stale());
        }
        copy_metadata(&source, &file)?;
        if Stamp::from(&source.metadata()?) != original.stamp {
            return Err(plan::stale());
        }
        let stamp = Stamp::from(&file.metadata()?);
        if stamp.mode != original.stamp.mode
            || stamp.uid != original.stamp.uid
            || stamp.gid != original.stamp.gid
        {
            return Err(super::declarations());
        }
        file.sync_all()?;
        area.sync()?;
        Ok(Self {
            original,
            proposal,
            stamp,
            area,
            displaced: None,
            applied: None,
            swapped: false,
        })
    }

    fn staged(&self) -> io::Result<(Vec<u8>, Stamp)> {
        read_at(
            &self.area.dir,
            OsStr::new(REPLACEMENT),
            &self.original.root_id,
        )
    }

    fn exchange(&self) -> Outcome {
        rename_at(
            &self.original.parent,
            self.original.name(),
            &self.area.dir,
            OsStr::new(REPLACEMENT),
            Rename::Swap,
        )?;
        Ok(())
    }

    fn replace(&mut self, root: &Path) -> Outcome {
        self.original.recheck(root)?;
        let (staged, stamp) = self.staged()?;
        if staged != self.proposal.as_bytes() || stamp != self.stamp {
            return Err(plan::stale());
        }
        self.exchange()?;
        self.swapped = true;
        let (displaced, stamp) = self.staged()?;
        let matches = displaced == self.original.text.as_bytes()
            && self.original.stamp.unchanged_by_exchange(&stamp);
        self.displaced = Some((plan::hash(&displaced), stamp));
        let applied = self.verify_current(root)?;
        self.applied = Some(applied);
        if !matches {
            return Err(plan::stale());
        }
        self.area.sync()?;
        Ok(())
    }

    fn verify(&self, root: &Path) -> Outcome {
        self.verify_current(root)?;
        self.verify_saved()
    }

    fn verify_current(&self, root: &Path) -> Outcome<Stamp> {
        self.original.check_parent(root)?;
        let (current, stamp) = self.original.read_current()?;
        if !self.applied.as_ref().map_or_else(
            || self.stamp.unchanged_by_exchange(&stamp),
            |applied| applied == &stamp,
        ) || current != self.proposal.as_bytes()
        {
            return Err(recovery());
        }
        Ok(stamp)
    }

    fn verify_saved(&self) -> Outcome {
        let (saved, stamp) = self.staged()?;
        let matches = if self.swapped {
            self.displaced
                .as_ref()
                .is_some_and(|(hash, old_stamp)| stamp == *old_stamp && *hash == plan::hash(&saved))
        } else {
            saved == self.proposal.as_bytes() && stamp == self.stamp
        };
        if !matches {
            return Err(recovery());
        }
        Ok(())
    }

    fn rollback(&mut self, root: &Path) -> Outcome {
        if !self.swapped {
            return self.verify_saved();
        }
        self.verify(root)?;
        self.exchange()?;
        let (current, stamp) = self.original.read_current()?;
        let (saved, applied_stamp) = self.staged()?;
        let (old_hash, old_stamp) = self.displaced.as_ref().ok_or_else(recovery)?;
        if *old_hash != plan::hash(&current)
            || !old_stamp.unchanged_by_exchange(&stamp)
            || saved != self.proposal.as_bytes()
            || !self.stamp.unchanged_by_exchange(&applied_stamp)
        {
            // If a concurrent write arrived during the exchange, put its
            // inode back only while both observed directory entries are still
            // ours to exchange. Otherwise retain both for manual recovery.
            if let Ok((latest, latest_stamp)) = self.original.read_current()
                && latest == current
                && latest_stamp == stamp
                && let Ok((latest_saved, latest_saved_stamp)) = self.staged()
                && latest_saved == saved
                && latest_saved_stamp == applied_stamp
                && self.original.check_parent(root).is_ok()
                && self.exchange().is_ok()
            {
                let _ = self.area.sync();
            }
            return Err(recovery());
        }
        self.area.sync()?;
        self.swapped = false;
        self.stamp = applied_stamp;
        self.applied = None;
        self.displaced = None;
        Ok(())
    }
}

#[derive(Serialize)]
struct Pending {
    schema_version: u8,
    files: Vec<PendingFile>,
}

#[derive(Serialize)]
struct PendingFile {
    path: PathBuf,
    original: PathBuf,
    displaced: PathBuf,
    before_sha256: String,
    after_sha256: String,
}

pub(super) fn apply(
    root: &Path,
    dir: &Path,
    files: [(&Original, &str); 2],
    d: Deadline,
    verify: impl FnOnce() -> Outcome,
) -> Outcome {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)?;
    check_directory(&directory, directory.metadata()?.dev(), 0o077)?;
    let [a, b] = files;
    let mut staged = [Staged::new(a.0, a.1)?, Staged::new(b.0, b.1)?];
    let mut originals = Area::create(&directory, "originals-")?;
    let mut record = Pending {
        schema_version: 1,
        files: Vec::with_capacity(files.len()),
    };
    for (stage, name) in staged.iter().zip(["first", "second"]) {
        stage.original.recheck(root)?;
        originals.write(name, stage.original.text.as_bytes())?;
        record.files.push(PendingFile {
            path: stage.original.path.clone(),
            original: Path::new(&originals.name).join(name),
            displaced: stage
                .original
                .path
                .parent()
                .expect("validated file parent")
                .join(&stage.area.name)
                .join(REPLACEMENT),
            before_sha256: stage.original.sha256.clone(),
            after_sha256: plan::hash(stage.proposal.as_bytes()),
        });
    }
    originals.sync()?;
    d.left()?;
    let marker = originals.write(
        PENDING,
        &serde_json::to_vec(&record).map_err(io::Error::other)?,
    )?;
    originals.publish_last(PENDING).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            recovery()
        } else {
            error.into()
        }
    })?;
    // After the marker is visible, keep recoverable data across every exit,
    // including a failed fsync and process interruption.
    originals.keep = true;
    for stage in &mut staged {
        stage.area.keep = true;
    }
    originals.sync().map_err(|_| recovery())?;
    let marker_stamp = Stamp::from(&marker.metadata().map_err(|_| recovery())?);
    let directory_id = DirectoryId::of(&directory).map_err(|_| recovery())?;
    let check_marker = || -> Outcome {
        let at = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)
            .map_err(|_| recovery())?;
        if !directory_id.matches(&at).map_err(|_| recovery())? {
            return Err(recovery());
        }
        check_directory(&at, directory_id.device, 0o077).map_err(|_| recovery())?;
        let current = open_at(&directory, OsStr::new(PENDING), libc::O_RDONLY, 0)
            .map_err(|_| recovery())?
            .metadata()
            .map_err(|_| recovery())?;
        if Stamp::from(&current) != marker_stamp || current.nlink() != 1 {
            return Err(recovery());
        }
        Ok(())
    };
    let result = (|| {
        check_marker()?;
        for stage in &mut staged {
            d.left()?;
            check_marker()?;
            stage.replace(root)?;
        }
        verify()?;
        for stage in &staged {
            d.left()?;
            stage.verify(root)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let mut recovered = true;
        for stage in staged.iter_mut().rev() {
            recovered &= stage.rollback(root).is_ok();
        }
        if !recovered {
            return Err(recovery());
        }
    }
    check_marker()?;
    for stage in &mut staged {
        stage.verify_saved().map_err(|_| recovery())?;
        stage.area.clear().map_err(|_| recovery())?;
    }
    check_marker()?;
    unlink_at(&directory, OsStr::new(PENDING), 0).map_err(|_| recovery())?;
    directory.sync_all().map_err(|_| recovery())?;
    // Both project files are verified (or rolled back) and there is no pending
    // write. Leftover originals can only be private cache files.
    let _ = originals.clear();
    result
}
