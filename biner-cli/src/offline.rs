//! Local research and design evidence. Never echo a path or input value in errors.
use serde::de::DeserializeOwned;
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

const LIMIT: u64 = 4 * 1024 * 1024;
const UNREADABLE: &str = "Use a readable regular JSON file or - for stdin.";
const TOO_LARGE: &str = "Evidence input exceeds 4 MiB.";

pub(crate) fn input<T: DeserializeOwned>(path: &Path) -> Result<T, &'static str> {
    if path == Path::new("-") {
        return parse(io::stdin().lock());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| UNREADABLE)?;
    let metadata = file.metadata().map_err(|_| UNREADABLE)?;
    if !metadata.is_file() {
        return Err(UNREADABLE);
    }
    if metadata.len() > LIMIT {
        return Err(TOO_LARGE);
    }
    parse(file)
}

fn parse<T: DeserializeOwned>(reader: impl Read) -> Result<T, &'static str> {
    let mut bytes = Vec::new();
    reader
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    if bytes.len() as u64 > LIMIT {
        return Err(TOO_LARGE);
    }
    serde_json::from_slice(&bytes).map_err(|_| "Invalid JSON or unexpected evidence schema.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn rejects_redirected_oversize_and_ambiguous_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        let link = dir.path().join("link");
        std::fs::write(&path, "42").unwrap();
        symlink(&path, &link).unwrap();
        assert_eq!(input::<u8>(&path), Ok(42));
        assert_eq!(input::<u8>(&link), Err(UNREADABLE));
        assert_eq!(input::<u8>(dir.path()), Err(UNREADABLE));
        std::fs::File::create(&path)
            .unwrap()
            .set_len(LIMIT + 1)
            .unwrap();
        assert_eq!(input::<u8>(&path), Err(TOO_LARGE));
        assert!(parse::<u8>(&b"42 43"[..]).is_err());
    }
}
