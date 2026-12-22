//! Directory locks leave no marker. A published journal is rolled forward only on explicit recovery.
use super::{Path, PathBuf, Value, fs, json};
use crate::plan::hash;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

pub(super) const JOURNAL: &str = ".biner-pending";
pub(super) type Changes = Vec<(String, Vec<u8>, bool)>;

pub(crate) fn safe(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.len() > 4096
        || rel.chars().any(char::is_control)
        || rel.contains('\\')
        || rel
            .split('/')
            .any(|s| matches!(s, "" | "." | "..") || s.eq_ignore_ascii_case(".git"))
    {
        return Err("Expected a safe root-relative path without traversal".into());
    }
    let mut path = root.to_owned();
    for part in rel.split('/') {
        path.push(part);
        match path.symlink_metadata() {
            Ok(m) if !m.is_dir() && !m.is_file() => {
                return Err(format!("Remove the link or special file at {rel}"));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("Cannot inspect {rel}: {e}"));
            }
            _ => {}
        }
    }
    Ok(path)
}
pub(crate) fn read(root: &Path, rel: &str) -> Result<String, String> {
    crate::config::read(&safe(root, rel)?).map_err(|e| format!("Read {rel}: {e}"))
}
pub(super) fn io(e: std::io::Error) -> String {
    e.to_string()
}
fn sync(dir: &Path) -> Result<(), String> {
    File::open(dir).and_then(|f| f.sync_all()).map_err(io)
}
fn owned(path: &Path) -> Result<(), String> {
    crate::init::safe_dir(path).map_err(|e| format!("{}: {}", path.display(), e.message))
}
pub(crate) fn save(root: &Path, rel: &str, data: &[u8], replace: bool) -> Result<(), String> {
    let path = safe(root, rel)?;
    let parent = path.parent().ok_or("Missing output directory")?;
    owned(root)?;
    let mut dir = root.to_owned();
    for part in parent
        .strip_prefix(root)
        .map_err(|_| "Invalid output path")?
    {
        dir.push(part);
        if !dir.exists() {
            fs::create_dir(&dir).map_err(io)?;
            sync(dir.parent().unwrap())?;
        }
        owned(&dir)?;
    }
    if let Ok(m) = path.symlink_metadata()
        && (!replace || !m.is_file() || m.nlink() != 1 || m.uid() != unsafe { libc::geteuid() })
    {
        return Err(format!("Refusing to overwrite {rel}"));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
    tmp.write_all(data).map_err(io)?;
    tmp.as_file().sync_all().map_err(io)?;
    if replace {
        tmp.persist(&path)
    } else {
        tmp.persist_noclobber(&path)
    }
    .map_err(|e| format!("Publish {rel}: {}", e.error))?;
    sync(parent)
}
pub(super) fn bytes(path: &Path) -> Result<Vec<u8>, String> {
    const MAX: u64 = 128 * 1024 * 1024;
    let f = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(io)?;
    let m = f.metadata().map_err(io)?;
    if !m.is_file() || m.len() > MAX {
        return Err("Expected regular file up to 128 MiB".into());
    }
    let mut data = Vec::with_capacity(m.len() as usize);
    f.take(MAX + 1).read_to_end(&mut data).map_err(io)?;
    if data.len() as u64 > MAX {
        return Err("File grew beyond size limit".into());
    }
    Ok(data)
}
pub(super) fn fingerprint(root: &Path, rel: &str) -> Result<Option<String>, String> {
    let p = safe(root, rel)?;
    if !p.try_exists().map_err(io)? {
        return Ok(None);
    }
    bytes(&p)
        .map(|v| Some(hash(&v)))
        .map_err(|e| format!("Read {rel}: {e}"))
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    before: Option<String>,
    after: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: u8,
    entries: Vec<Entry>,
}
fn check(root: &Path, j: &Journal) -> Result<(), String> {
    let mut names = BTreeSet::new();
    if j.schema != 1 || j.entries.is_empty() {
        return Err("Invalid recovery manifest".into());
    }
    for (i, e) in j.entries.iter().enumerate() {
        if !names.insert(e.path.to_lowercase())
            || e.path.starts_with(".biner-")
            || e.before == e.after
        {
            return Err(format!("Invalid or duplicate change for {}", e.path));
        }
        let current = fingerprint(root, &e.path)?;
        if current != e.before && current != e.after {
            return Err(format!(
                "Conflict at {}; preserve the external edit and reconcile the pending change before recovery",
                e.path
            ));
        }
        if e.after.is_some() && fingerprint(root, &format!("{JOURNAL}/{i}"))? != e.after {
            return Err(format!("Missing or changed staged content for {}", e.path));
        }
    }
    Ok(())
}
fn apply(root: &Path, j: &Journal) -> Result<(), String> {
    check(root, j)?;
    for (i, e) in j.entries.iter().enumerate() {
        let current = fingerprint(root, &e.path)?;
        if current == e.after {
            continue;
        }
        if current != e.before {
            return Err(format!("Concurrent change at {}", e.path));
        }
        if e.after.is_some() {
            let b = bytes(&safe(root, &format!("{JOURNAL}/{i}"))?)?;
            if Some(hash(&b)) != e.after {
                return Err("Changed staging file".into());
            }
            save(root, &e.path, &b, e.before.is_some())?;
        } else {
            let path = safe(root, &e.path)?;
            let dir = path.parent().unwrap();
            owned(dir)?;
            fs::remove_file(&path).map_err(io)?;
            sync(dir)?;
        }
    }
    let done = tempfile::tempdir_in(root).map_err(io)?;
    fs::rename(root.join(JOURNAL), done.path().join("applied")).map_err(io)?;
    sync(root)
}
pub(super) fn recover(root: &Path, approval: Option<&str>) -> Result<Value, String> {
    let data = read(root, &format!("{JOURNAL}/manifest.json"))?;
    let j: Journal = serde_json::from_str(&data)
        .map_err(|_| "Invalid pending manifest; restore it from a trusted backup")?;
    check(root, &j)?;
    let digest = crate::plan::digest(&(root, &j)).map_err(|e| e.message)?;
    if let Some(d) = approval {
        if digest != d {
            return Err("Recovery plan changed; preview again".into());
        }
        apply(root, &j)?;
    }
    Ok(json!({"entries":j.entries,"approval_digest":digest,"applied":approval.is_some()}))
}
pub(crate) fn transaction(root: &Path, changes: Changes) -> Result<(), String> {
    transaction_with_removals(root, changes, vec![])
}
pub(crate) fn transaction_with_removals(
    root: &Path,
    changes: Changes,
    removals: Vec<String>,
) -> Result<(), String> {
    owned(root)?;
    if safe(root, JOURNAL)?.exists() {
        return Err("Interrupted operation: inspect workspace recover --plan".into());
    }
    let mut j = Journal {
        schema: 1,
        entries: vec![],
    };
    let mut names = BTreeSet::new();
    let mut staged = vec![];
    for (path, content, replace) in changes
        .into_iter()
        .map(|(p, b, r)| (p, Some(b), r))
        .chain(removals.into_iter().map(|p| (p, None, true)))
    {
        if !names.insert(path.to_lowercase()) || path.starts_with(".biner-") {
            return Err(format!("Duplicate or reserved destination {path}"));
        }
        let before = fingerprint(root, &path)?;
        let after = content.as_deref().map(hash);
        if before == after {
            continue;
        }
        if before.is_some() && !replace {
            return Err(format!("Conflict: {path} already exists"));
        }
        j.entries.push(Entry {
            path,
            before,
            after,
        });
        staged.push(content);
    }
    if staged.is_empty() {
        return Ok(());
    }
    let data = serde_json::to_vec(&j).map_err(|e| e.to_string())?;
    if data.len() > 1024 * 1024 {
        return Err("Too many changes; split this operation".into());
    }
    let dir = tempfile::tempdir_in(root).map_err(io)?;
    for (i, item) in staged.iter().enumerate() {
        if let Some(b) = item {
            save(dir.path(), &i.to_string(), b, false)?;
        }
    }
    save(dir.path(), "manifest.json", &data, false)?;
    fs::rename(dir.path(), root.join(JOURNAL)).map_err(io)?;
    sync(root)?;
    apply(root, &j)
}
