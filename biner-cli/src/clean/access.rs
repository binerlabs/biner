use super::*;
use std::{io::Read, os::fd::IntoRawFd, ptr::NonNull};

pub(super) const RECEIPT_LIMIT: usize = 64 * 1024;

pub(super) fn directory_at(parent: &File, name: &CStr, device: u64, mask: u32) -> io::Result<File> {
    let dir = open_at(parent, name, libc::O_DIRECTORY)?;
    let m = dir.metadata()?;
    if m.dev() != device || m.uid() != unsafe { libc::geteuid() } || m.mode() & mask != 0 {
        return Err(unsafe_cache());
    }
    Ok(dir)
}

pub(super) fn cache(home: &Path) -> io::Result<File> {
    let mut dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(home)?;
    let m = dir.metadata()?;
    if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err(unsafe_cache());
    }
    for (name, mask) in [(c"Library", 0o022), (c"Caches", 0o022), (c"biner", 0o077)] {
        dir = directory_at(&dir, name, m.dev(), mask)?;
    }
    Ok(dir)
}

pub(super) fn private_stamp(parent: &File, name: &CStr, device: u64) -> io::Result<libc::stat> {
    let st = stat_at(parent, name)?;
    if st.st_dev as u64 != device
        || st.st_uid != unsafe { libc::geteuid() }
        || st.st_mode & (libc::S_IFMT | 0o7777) != (libc::S_IFREG | 0o600)
        || st.st_nlink != 1
    {
        return Err(unsafe_cache());
    }
    Ok(st)
}

pub(super) fn private_bytes(parent: &File, name: &CStr, device: u64) -> io::Result<Vec<u8>> {
    Ok(private_read(parent, name, device)?.1)
}

pub(super) fn private_read(
    parent: &File,
    name: &CStr,
    device: u64,
) -> io::Result<(Stamp, Vec<u8>)> {
    let before = private_stamp(parent, name, device)?;
    let file = open_at(parent, name, libc::O_RDONLY)?;
    let m = file.metadata()?;
    let stamp = Stamp::of(&m);
    if !stamp.matches(&before, true) || m.len() > RECEIPT_LIMIT as u64 {
        return Err(unsafe_cache());
    }
    let mut bytes = Vec::with_capacity(m.len() as usize);
    (&file)
        .take(RECEIPT_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != m.len() {
        return Err(unsafe_cache());
    }
    stamp
        .unchanged(parent, name, true)
        .map_err(|_| unsafe_cache())?;
    Ok((stamp, bytes))
}

pub(super) struct Entries(NonNull<libc::DIR>);

impl Entries {
    pub(super) fn open(dir: &File) -> io::Result<Self> {
        // An independently opened descriptor gives each enumeration its own offset.
        let fd = open_at(dir, c".", libc::O_DIRECTORY)?.into_raw_fd();
        let Some(dir) = NonNull::new(unsafe { libc::fdopendir(fd) }) else {
            let error = io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(error);
        };
        Ok(Self(dir))
    }

    pub(super) fn next(&mut self) -> io::Result<Option<&CStr>> {
        #[cfg(target_os = "linux")]
        use libc::__errno_location as errno;
        #[cfg(target_os = "macos")]
        use libc::__error as errno;

        loop {
            // readdir distinguishes EOF from an error via errno. The returned
            // name remains valid only until the next call on this DIR.
            let name = unsafe {
                *errno() = 0;
                let entry = libc::readdir(self.0.as_ptr());
                if entry.is_null() {
                    return match *errno() {
                        0 => Ok(None),
                        code => Err(io::Error::from_raw_os_error(code)),
                    };
                }
                CStr::from_ptr((*entry).d_name.as_ptr())
            };
            if name != c"." && name != c".." {
                return Ok(Some(name));
            }
        }
    }
}

impl Drop for Entries {
    fn drop(&mut self) {
        unsafe { libc::closedir(self.0.as_ptr()) };
    }
}
