use crate::operation::Deadline;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::{
    ffi::{CStr, CString, OsString},
    fmt,
    fs::{File, Metadata, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path},
};

#[derive(Clone, Copy)]
pub(crate) enum LocalError {
    Missing,
    Unsafe,
    Unavailable,
    Changed,
    Limit,
    Timeout,
}

impl From<io::Error> for LocalError {
    fn from(error: io::Error) -> Self {
        match error.raw_os_error() {
            Some(libc::ENOENT) => Self::Missing,
            Some(libc::ELOOP | libc::ENOTDIR) => Self::Unsafe,
            _ => Self::Unavailable,
        }
    }
}

type Local<T> = Result<T, LocalError>;
const FLAGS: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

fn checked(meta: &Metadata, directory: bool) -> Local<()> {
    if meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o022 != 0
        || if directory {
            !meta.is_dir()
        } else {
            !meta.is_file() || meta.nlink() != 1
        }
    {
        return Err(LocalError::Unsafe);
    }
    Ok(())
}

pub(super) fn open(root: &Path, relative: &Path, directory: bool) -> Local<(File, Metadata)> {
    let mut parts = relative.components().peekable();
    if parts.peek().is_none()
        || parts
            .clone()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(LocalError::Unsafe);
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(FLAGS | libc::O_DIRECTORY)
        .open(root)?;
    let mut meta = file.metadata()?;
    checked(&meta, true)?;
    while let Some(Component::Normal(name)) = parts.next() {
        let name = CString::new(name.as_bytes()).map_err(|_| LocalError::Unsafe)?;
        let is_dir = directory || parts.peek().is_some();
        let flags = FLAGS | if is_dir { libc::O_DIRECTORY } else { 0 };
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // openat returned a new descriptor; the verified parent remains open throughout.
        file = unsafe { File::from_raw_fd(fd) };
        meta = file.metadata()?;
        checked(&meta, is_dir)?;
    }
    Ok((file, meta))
}

pub(super) fn stamp(meta: &Metadata) -> (u64, u64, i64, i64, i64, i64) {
    (
        meta.ino(),
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

pub(crate) fn read_local(root: &Path, relative: &Path, limit: u64) -> Local<Vec<u8>> {
    read_identified(root, relative, limit).map(|(bytes, _)| bytes)
}

pub(crate) fn read_identified(
    root: &Path,
    relative: &Path,
    limit: u64,
) -> Local<(Vec<u8>, (u64, u64))> {
    let (file, meta) = open(root, relative, false)?;
    if meta.len() > limit {
        return Err(LocalError::Limit);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    (&file).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() || stamp(&file.metadata()?) != stamp(&meta) {
        return Err(LocalError::Changed);
    }
    Ok((bytes, (meta.dev(), meta.ino())))
}

pub(super) struct Entry {
    pub name: OsString,
    pub directory: bool,
    pub link: bool,
}

struct Directory(*mut libc::DIR);
impl Drop for Directory {
    fn drop(&mut self) {
        unsafe {
            libc::closedir(self.0);
        }
    }
}

pub(super) fn entries(root: &Path, relative: &Path, deadline: Deadline) -> Local<Vec<Entry>> {
    let (file, original) = open(root, relative, true)?;
    let fd = file.into_raw_fd();
    let ptr = unsafe { libc::fdopendir(fd) };
    if ptr.is_null() {
        let error = io::Error::last_os_error();
        drop(unsafe { File::from_raw_fd(fd) });
        return Err(error.into());
    }
    let directory = Directory(ptr);
    let mut entries = Vec::new();
    loop {
        deadline.left().map_err(|_| LocalError::Timeout)?;
        #[cfg(target_os = "macos")]
        let errno = unsafe { libc::__error() };
        #[cfg(not(target_os = "macos"))]
        let errno = unsafe { libc::__errno_location() };
        unsafe {
            *errno = 0;
        }
        let entry = unsafe { libc::readdir(directory.0) };
        if entry.is_null() {
            if unsafe { *errno } != 0 {
                return Err(io::Error::last_os_error().into());
            }
            break;
        }
        let entry = unsafe { &*entry };
        let name = unsafe { CStr::from_ptr(entry.d_name.as_ptr()) }.to_bytes();
        if matches!(name, b"." | b"..") {
            continue;
        }
        if entries.len() == 10_000 {
            return Err(LocalError::Limit);
        }
        let (is_dir, link) = if entry.d_type == libc::DT_UNKNOWN {
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            if unsafe {
                libc::fstatat(
                    fd,
                    entry.d_name.as_ptr(),
                    stat.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                return Err(io::Error::last_os_error().into());
            }
            let kind = unsafe { stat.assume_init() }.st_mode & libc::S_IFMT;
            (kind == libc::S_IFDIR, kind == libc::S_IFLNK)
        } else {
            (entry.d_type == libc::DT_DIR, entry.d_type == libc::DT_LNK)
        };
        entries.push(Entry {
            name: OsString::from_vec(name.to_vec()),
            directory: is_dir,
            link,
        });
    }
    // The DIR retains fd. Use a borrowed descriptor to verify the listing did not change.
    use std::os::fd::BorrowedFd;
    let current =
        File::from(unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?).metadata()?;
    if stamp(&current) != stamp(&original) {
        return Err(LocalError::Changed);
    }
    Ok(entries)
}

struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UniqueVisitor;
        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = Unique;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("JSON without duplicate keys")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Unique, E> {
                Ok(Unique(Value::from(value)))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Unique, E> {
                Ok(Unique(Value::from(value)))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Unique, E> {
                Ok(Unique(Value::from(value)))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Unique, E> {
                Ok(Unique(Value::from(value)))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Unique, E> {
                Ok(Unique(Value::from(value)))
            }
            fn visit_string<E: de::Error>(self, value: String) -> Result<Unique, E> {
                Ok(Unique(Value::from(value)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
                let mut values = Vec::new();
                while let Some(Unique(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(Unique(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
                let mut values = Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if values.contains_key(&key) {
                        return Err(de::Error::custom("duplicate JSON key"));
                    }
                    let Unique(value) = map.next_value()?;
                    values.insert(key, value);
                }
                Ok(Unique(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(UniqueVisitor)
    }
}

pub(crate) fn unique_json(bytes: &[u8]) -> Result<Value, serde_json::Error> {
    serde_json::from_slice::<Unique>(bytes).map(|unique| unique.0)
}
