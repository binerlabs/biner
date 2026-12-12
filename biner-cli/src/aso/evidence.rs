use crate::build;
use std::{
    ffi::{CStr, CString},
    fs::{File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

pub(super) fn sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub(super) fn open_dir(path: &Path, mask: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    check_dir(&file, mask)?;
    Ok(file)
}

pub(super) fn child_dir(dir: &File, name: &str, mask: u32) -> io::Result<File> {
    let file = open_at(dir, name, libc::O_DIRECTORY)?;
    if check_dir(&file, mask)?.dev() != dir.metadata()?.dev() {
        return Err(io::Error::other("unexpected cache device"));
    }
    Ok(file)
}

fn check_dir(dir: &File, mask: u32) -> io::Result<Metadata> {
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & mask != 0 {
        return Err(io::Error::other("unsafe ASO cache directory"));
    }
    Ok(meta)
}

fn open_at(dir: &File, name: &str, flags: i32) -> io::Result<File> {
    if name.is_empty() || name.contains('/') || matches!(name, "." | "..") {
        return Err(io::Error::other("invalid cache filename"));
    }
    let name = CString::new(name)?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | flags,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful openat returned a new descriptor owned by this File.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn unchanged(before: &Metadata, after: &Metadata) -> bool {
    before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.size() == after.size()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
}

pub(super) fn read_private(dir: &File, name: &str, limit: usize) -> io::Result<Vec<u8>> {
    let file = open_at(dir, name, 0)?;
    let before = file.metadata()?;
    if !before.is_file()
        || before.uid() != unsafe { libc::geteuid() }
        || before.mode() & 0o077 != 0
        || before.nlink() != 1
        || before.dev() != dir.metadata()?.dev()
        || before.len() > limit as u64
    {
        return Err(io::Error::other("unsafe or oversized ASO evidence"));
    }
    let mut bytes = Vec::with_capacity(before.len() as usize + 1);
    (&file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit
        || bytes.len() as u64 != before.len()
        || !unchanged(&before, &file.metadata()?)
    {
        return Err(io::Error::other("ASO evidence changed while reading"));
    }
    Ok(bytes)
}

/// Stage outside the enumerated history directory so an interrupted write cannot
/// leave something appearing to be an immutable reference.
pub(super) fn persist(staging: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(staging)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing cache parent"))?;
    let dir = open_dir(parent, 0o077)?;
    match tmp.persist_noclobber(path) {
        Ok(file) => build::private_file(&file)?,
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| io::Error::other("invalid cache filename"))?;
            if read_private(&dir, name, bytes.len())? != bytes {
                return Err(io::Error::other("conflicting immutable ASO evidence"));
            }
        }
        Err(e) => return Err(e.error),
    }
    dir.sync_all()
}

struct Entries(*mut libc::DIR);

impl Drop for Entries {
    fn drop(&mut self) {
        // SAFETY: only this guard owns the successfully opened stream.
        unsafe { libc::closedir(self.0) };
    }
}

pub(super) fn visit_names<E: From<io::Error>>(
    dir: &File,
    mut visit: impl FnMut(&str) -> Result<(), E>,
) -> Result<(), E> {
    let dup = dir.try_clone()?;
    // SAFETY: fdopendir takes ownership only on success.
    let stream = unsafe { libc::fdopendir(dup.as_raw_fd()) };
    if stream.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    let _ = dup.into_raw_fd();
    let entries = Entries(stream);
    loop {
        let mut entry = std::mem::MaybeUninit::<libc::dirent>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: this stream is used serially with a full native dirent buffer.
        let error = unsafe { libc::readdir_r(entries.0, entry.as_mut_ptr(), &mut result) };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error).into());
        }
        if result.is_null() {
            return Ok(());
        }
        // SAFETY: a non-null result points into the initialized dirent and d_name
        // is a NUL-terminated filename valid until the next call.
        let name = unsafe { CStr::from_ptr((*result).d_name.as_ptr()) };
        if !matches!(name.to_bytes(), b"." | b"..") {
            let name = name.to_str().map_err(io::Error::other)?;
            visit(name)?;
        }
    }
}
