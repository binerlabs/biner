use crate::{
    operation::{Deadline, Failed, Outcome},
    run::single_component,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 100_000;
const MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;

fn unsafe_artifact() -> Failed {
    Failed::new(
        "unsafe_artifact",
        "The archive or IPA contains invalid, ambiguous, linked or oversized entries.",
    )
}

fn readable(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = file.metadata()?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o022 != 0
        || m.nlink() != 1
    {
        return Err(io::Error::other("unsafe artifact file"));
    }
    Ok(file)
}

pub(crate) fn digest_file(path: &Path, deadline: Deadline) -> Outcome<String> {
    let file = readable(path)?;
    let bytes = file.metadata()?.len();
    let mut sha = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut remaining = MAX_BYTES;
    stream(file, bytes, &mut remaining, deadline, &mut buffer, |b| {
        sha.update(b);
        Ok(())
    })?;
    Ok(hex(&sha.finalize()))
}

pub(crate) fn digest_tree(path: &Path, deadline: Deadline) -> Outcome<String> {
    let mut walker = TreeHash {
        root: path,
        deadline,
        sha: Sha256::new(),
        entries_left: MAX_ENTRIES,
        bytes_left: MAX_BYTES,
        buffer: [0; 64 * 1024],
    };
    walker.sha.update(b"biner-archive-tree-v1\x00");
    walker.visit(path, 0)?;
    Ok(hex(&walker.sha.finalize()))
}

pub(crate) fn hex(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(digest.len() * 2);
    for &byte in digest {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 15)]));
    }
    text
}

struct TreeHash<'a> {
    root: &'a Path,
    deadline: Deadline,
    sha: Sha256,
    entries_left: usize,
    bytes_left: u64,
    buffer: [u8; 64 * 1024],
}

impl TreeHash<'_> {
    fn visit(&mut self, path: &Path, depth: usize) -> Outcome {
        self.deadline.left()?;
        self.entries_left = self
            .entries_left
            .checked_sub(1)
            .ok_or_else(unsafe_artifact)?;
        let meta = path.symlink_metadata()?;
        if depth > 48 || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
            return Err(unsafe_artifact());
        }
        let relative = path.strip_prefix(self.root).unwrap().as_os_str().as_bytes();
        if relative.len() > 4096 || (!meta.is_file() && !meta.is_dir()) {
            return Err(unsafe_artifact());
        }
        self.sha.update(if meta.is_dir() { b"D" } else { b"F" });
        self.sha.update((relative.len() as u64).to_be_bytes());
        self.sha.update(relative);
        self.sha.update((meta.mode() & 0o777).to_be_bytes());
        if meta.is_dir() {
            let mut entries = fs::read_dir(path)?
                .take(self.entries_left + 1)
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            if entries.len() > self.entries_left {
                return Err(unsafe_artifact());
            }
            entries.sort_unstable();
            for entry in entries {
                self.visit(&path.join(entry), depth + 1)?;
            }
        } else {
            self.sha.update(meta.len().to_be_bytes());
            stream(
                readable(path)?,
                meta.len(),
                &mut self.bytes_left,
                self.deadline,
                &mut self.buffer,
                |b| {
                    self.sha.update(b);
                    Ok(())
                },
            )?;
        }
        Ok(())
    }
}

fn stream(
    mut input: impl Read,
    length: u64,
    remaining: &mut u64,
    deadline: Deadline,
    buffer: &mut [u8],
    mut consume: impl FnMut(&[u8]) -> io::Result<()>,
) -> Outcome {
    *remaining = remaining.checked_sub(length).ok_or_else(unsafe_artifact)?;
    let mut seen = 0u64;
    loop {
        deadline.left()?;
        let n = input.read(buffer)?;
        if n == 0 {
            break;
        }
        seen += n as u64;
        if seen > length {
            return Err(unsafe_artifact());
        }
        consume(&buffer[..n])?;
    }
    if seen != length {
        return Err(unsafe_artifact());
    }
    Ok(())
}

pub(crate) fn unpack_app(ipa: &Path, into: &Path, deadline: Deadline) -> Outcome<PathBuf> {
    let file = readable(ipa)?;
    if file.metadata()?.len() > MAX_BYTES {
        return Err(unsafe_artifact());
    }
    let mut zip = zip::ZipArchive::new(file).map_err(|_| unsafe_artifact())?;
    if zip.len() > MAX_ENTRIES {
        return Err(unsafe_artifact());
    }
    let mut names = BTreeSet::new();
    let mut app_name: Option<String> = None;
    let mut remaining = MAX_BYTES;
    let mut buffer = [0; 64 * 1024];
    for i in 0..zip.len() {
        deadline.left()?;
        let entry = zip.by_index(i).map_err(|_| unsafe_artifact())?;
        let raw = std::str::from_utf8(entry.name_raw()).map_err(|_| unsafe_artifact())?;
        let name = if entry.is_dir() {
            raw.strip_suffix('/').ok_or_else(unsafe_artifact)?
        } else {
            raw
        };
        if name.len() > 4096
            || name.split('/').take(49).count() > 48
            || name
                .split('/')
                .any(|n| !single_component(n) || n.contains(':'))
            || entry.enclosed_name().is_none()
            || !names.insert(name.to_lowercase())
        {
            return Err(unsafe_artifact());
        }
        let allowed_type = if entry.is_dir() {
            libc::S_IFDIR
        } else {
            libc::S_IFREG
        } as u32;
        let mode = entry.unix_mode().unwrap_or(0);
        let file_type = mode & (libc::S_IFMT as u32);
        if file_type != 0 && file_type != allowed_type {
            return Err(unsafe_artifact());
        }
        let Some(payload) = name.strip_prefix("Payload/") else {
            continue;
        };
        let app = payload
            .split('/')
            .next()
            .filter(|n| n.ends_with(".app"))
            .ok_or_else(unsafe_artifact)?;
        if !entry.is_dir() && app == payload || app_name.as_deref().is_some_and(|n| n != app) {
            return Err(unsafe_artifact());
        }
        if app_name.is_none() {
            app_name = Some(app.to_owned());
        }
        let output = into.join(payload);
        if entry.is_dir() {
            fs::create_dir_all(&output)?;
            continue;
        }
        fs::create_dir_all(output.parent().unwrap())?;
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(if mode & 0o111 == 0 { 0o600 } else { 0o700 })
            .custom_flags(libc::O_NOFOLLOW)
            .open(output)?;
        let bytes = entry.size();
        stream(entry, bytes, &mut remaining, deadline, &mut buffer, |b| {
            out.write_all(b)
        })?;
    }
    let app_path = into.join(app_name.ok_or_else(unsafe_artifact)?);
    if !app_path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(unsafe_artifact());
    }
    Ok(app_path)
}

pub(crate) fn unique_payload(dir: &Path, extension: &str, reject_other: bool) -> Outcome<PathBuf> {
    let mut selected = None;
    for (i, entry) in fs::read_dir(dir)?.enumerate() {
        if i >= 4096 {
            return Err(unsafe_artifact());
        }
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != extension) {
            if reject_other {
                return Err(unsafe_artifact());
            }
            continue;
        }
        if selected.replace(path).is_some() {
            return Err(unsafe_artifact());
        }
    }
    selected.ok_or_else(unsafe_artifact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::symlink,
        time::{Duration, Instant},
    };
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn archive_digest_binds_content_and_rejects_symbolic_links() {
        let tmp = tempfile::tempdir().unwrap();
        let deadline = Deadline(Instant::now() + Duration::from_secs(2));
        let path = tmp.path().join("Info.plist");
        fs::write(&path, b"original").unwrap();
        let original = digest_tree(tmp.path(), deadline).unwrap();
        fs::write(&path, b"modified").unwrap();
        assert_ne!(digest_tree(tmp.path(), deadline).unwrap(), original);
        assert_eq!(digest_file(&path, deadline).unwrap().len(), 64);
        symlink(&path, tmp.path().join("alias")).unwrap();
        assert!(digest_tree(tmp.path(), deadline).is_err());
    }

    #[test]
    fn ipa_rejects_traversal_symlinks_and_multiple_apps() {
        let tmp = tempfile::tempdir().unwrap();
        let ipa = tmp.path().join("Test.ipa");
        let deadline = Deadline(Instant::now() + Duration::from_secs(3));
        for (case, addition) in [
            "",
            "Payload/../escape",
            "Payload/Second.app/Info.plist",
            "link",
        ]
        .into_iter()
        .enumerate()
        {
            let mut zip = ZipWriter::new(File::create(&ipa).unwrap());
            zip.start_file("Payload/Test.app/Info.plist", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"fixture").unwrap();
            if addition == "link" {
                zip.add_symlink(
                    "Payload/Test.app/link",
                    "Info.plist",
                    SimpleFileOptions::default(),
                )
                .unwrap();
            } else if !addition.is_empty() {
                zip.start_file(addition, SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"other").unwrap();
            }
            zip.finish().unwrap();
            let out = tmp.path().join(case.to_string());
            fs::create_dir(&out).unwrap();
            let result = unpack_app(&ipa, &out, deadline);
            if case == 0 {
                assert_eq!(
                    fs::read(result.unwrap().join("Info.plist")).unwrap(),
                    b"fixture"
                );
            } else {
                assert!(result.is_err(), "accepted {addition}");
            }
            assert!(!tmp.path().join("escape").exists());
        }
    }
}
