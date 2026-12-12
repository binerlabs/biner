use crate::{
    archive_fs,
    operation::{self, Deadline, Failed, Outcome},
    process,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    process::Command,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lineage {
    pub revision: String,
    pub sha256: String,
}
fn unknown() -> Failed {
    Failed::blocked(
        "source_lineage_unverified",
        "Use a committed Git checkout with local, owned native inputs, locked dependencies, no submodules, dynamic build phases or linked external sources.",
    )
}
fn git(root: &Path) -> Command {
    let mut command = Command::new("/usr/bin/git");
    command
        .env_clear()
        .current_dir(root)
        .envs([
            ("HOME", process::EMPTY),
            ("PATH", process::SYSTEM_PATH),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_ALLOW_PROTOCOL", ""),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_TERMINAL_PROMPT", "0"),
        ])
        .args([
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.filemode=true",
            "-c",
            "core.checkStat=default",
            "-c",
            "core.trustctime=true",
        ]);
    command
}

fn revision(root: &Path, d: Deadline) -> Outcome<String> {
    let mut command = git(root);
    command.args(["rev-parse", "--show-toplevel", "--verify", "HEAD^{commit}"]);
    let out = operation::capture(command, d, 8192)?;
    if !out.status.success() || out.truncated {
        return Err(unknown());
    }
    let text = std::str::from_utf8(&out.stdout).map_err(|_| unknown())?;
    let mut lines = text.lines();
    if lines.next() != root.to_str() {
        return Err(unknown());
    }
    let rev = lines
        .next()
        .filter(|v| matches!(v.len(), 40 | 64) && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(unknown)?;
    if lines.next().is_some() {
        return Err(unknown());
    }
    Ok(rev.to_owned())
}
pub(crate) fn clean(root: &Path, targets: &[&Path], d: Deadline) -> Outcome<Lineage> {
    let dirty = || {
        Failed::blocked(
            "version_git_dirty",
            "Use a clean committed app checkout with both edit targets tracked and no assume-unchanged or skip-worktree entries.",
        )
    };
    // Status may consult Git clean filters. Refuse configured filters rather than
    // invoking arbitrary tools (including tools configured outside this project).
    let mut command = git(root);
    command.args(["config", "--null", "--name-only", "--list"]);
    let config = operation::capture(command, d, 64 * 1024)?;
    if !config.status.success()
        || config.truncated
        || config
            .stdout
            .split(|b| *b == 0)
            .any(|key| key.starts_with(b"filter.") || key.starts_with(b"submodule."))
    {
        return Err(unknown());
    }
    let lineage = fingerprint(root, d)?;
    let mut command = git(root);
    command.args(["ls-files", "--stage", "-v", "-z"]);
    let tracked = operation::capture(command, d, 8 * 1024 * 1024)?;
    if !tracked.status.success() || tracked.truncated {
        return Err(unknown());
    }
    let mut found = 0;
    for entry in tracked.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            return Err(unknown());
        };
        let (mode, path) = (&entry[..tab], &entry[tab + 1..]);
        if !(mode.starts_with(b"H 100644 ") || mode.starts_with(b"H 100755 "))
            || !mode.ends_with(b" 0")
        {
            return Err(dirty());
        }
        found += targets
            .iter()
            .filter(|target| target.as_os_str().as_bytes() == path)
            .count();
    }
    let mut command = git(root);
    command.args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=all",
    ]);
    let changes = operation::capture(command, d, 64 * 1024)?;
    if !changes.status.success() || !changes.stderr.is_empty() {
        return Err(unknown());
    }
    if changes.truncated || !changes.stdout.is_empty() || found != targets.len() {
        return Err(dirty());
    }
    if revision(root, d)? != lineage.revision {
        return Err(unknown());
    }
    Ok(lineage)
}

pub(crate) fn require_untagged(root: &Path, reference: &str, d: Deadline) -> Outcome {
    let mut command = git(root);
    command.args(["check-ref-format", reference]);
    let refname = operation::capture(command, d, 8192)?;
    if !refname.status.success() || refname.truncated {
        return Err(Failed::new(
            "version_tag_invalid",
            "Use a valid preferred app release tag prefix in the studio policy.",
        ));
    }
    let mut command = git(root);
    command.args(["show-ref", "--verify", "--quiet", "--", reference]);
    let presence = operation::capture(command, d, 8192)?;
    match presence.status.code() {
        Some(1) if !presence.truncated && presence.stderr.is_empty() => Ok(()),
        Some(0) if !presence.truncated => Err(Failed::blocked(
            "version_tag_exists",
            "The requested version already has an exact local tag under studio policy. Do not move or replace it.",
        )),
        _ => Err(unknown()),
    }
}

struct Walk<'a> {
    root: &'a Path,
    d: Deadline,
    sha: Sha256,
    remaining: usize,
    bytes: u64,
    packages: bool,
    locked: bool,
}
impl Walk<'_> {
    fn field(&mut self, data: &[u8]) {
        self.sha.update((data.len() as u64).to_be_bytes());
        self.sha.update(data)
    }
    fn visit(&mut self, path: &Path, depth: usize) -> Outcome {
        self.d.left()?;
        if depth > 48 {
            return Err(unknown());
        }
        let mut names = fs::read_dir(path)?
            .take(self.remaining + 1)
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        self.remaining = self
            .remaining
            .checked_sub(names.len())
            .ok_or_else(unknown)?;
        names.sort_unstable();
        for name in names {
            let name = name.to_str().ok_or_else(unknown)?;
            if depth == 0
                && matches!(
                    name,
                    ".git"
                        | ".asc"
                        | ".env"
                        | ".revenuecat.json"
                        | ".sentryclirc"
                        | "website"
                        | "web"
                        | "app-store"
                        | "docs"
                        | "PROJECT_CONTEXT.yaml"
                        | "biner.automation.toml"
                        | "biner-release-qa.local.json"
                        | "AGENTS.md"
                        | "indiehacker.md"
                        | "build"
                        | "DerivedData"
                )
                || matches!(name, "xcuserdata" | ".DS_Store" | ".build")
                || name.ends_with(".xcuserstate")
            {
                continue;
            }
            if matches!(name, ".git" | ".gitmodules") {
                return Err(unknown());
            }
            let file = path.join(name);
            let meta = file.symlink_metadata()?;
            if meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o022 != 0
                || (!meta.is_dir() && !meta.is_file())
            {
                return Err(unknown());
            }
            self.field(file.strip_prefix(self.root).unwrap().as_os_str().as_bytes());
            self.field(&meta.mode().to_be_bytes());
            if meta.is_dir() {
                self.visit(&file, depth + 1)?;
                continue;
            }
            self.bytes = self.bytes.checked_sub(meta.len()).ok_or_else(unknown)?;
            if name == "Package.resolved" && meta.len() > 0 {
                self.locked = true;
            }
            if name == "project.pbxproj"
                || name.ends_with(".xcconfig")
                || name.ends_with(".xcscheme")
                || name == "contents.xcworkspacedata"
            {
                if meta.len() > 8 * 1024 * 1024 {
                    return Err(unknown());
                }
                let text = fs::read_to_string(&file)?;
                if [
                    "PBXShellScriptBuildPhase",
                    "XCLocalSwiftPackageReference",
                    "<absolute>",
                    "absolute:",
                    "../",
                    "ExecutionAction",
                    "path = /",
                    "path = \"/",
                ]
                .iter()
                .any(|bad| text.contains(bad))
                {
                    return Err(unknown());
                }
                if name.ends_with(".xcconfig")
                    && text
                        .lines()
                        .map(str::trim)
                        .filter(|l| l.starts_with("#include"))
                        .any(|l| l.contains('$') || l.contains("\"/"))
                {
                    return Err(unknown());
                }
                self.packages |= text.contains("XCRemoteSwiftPackageReference");
            }
            self.field(archive_fs::digest_file(&file, self.d)?.as_bytes());
        }
        Ok(())
    }
}
pub(crate) fn fingerprint(root: &Path, d: Deadline) -> Outcome<Lineage> {
    let rev = revision(root, d)?;
    let mut walk = Walk {
        root,
        d,
        sha: Sha256::new(),
        remaining: 100_000,
        bytes: 4 * 1024 * 1024 * 1024,
        packages: false,
        locked: false,
    };
    walk.field(b"biner-native-v1");
    walk.field(rev.as_bytes());
    walk.visit(root, 0)?;
    if walk.packages && !walk.locked || revision(root, d)? != rev {
        return Err(unknown());
    }
    Ok(Lineage {
        revision: rev,
        sha256: archive_fs::hex(&walk.sha.finalize()),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_content_and_mode_matter_even_at_same_revision() {
        use std::{
            os::unix::fs::{PermissionsExt, symlink},
            time::{Duration, Instant},
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            assert!(
                Command::new("/usr/bin/git")
                    .env_clear()
                    .env("PATH", process::SYSTEM_PATH)
                    .env("HOME", &root)
                    .current_dir(&root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            )
        };
        git(&["init", "-q"]);
        git(&[
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=Fixture",
            "commit",
            "--allow-empty",
            "-m",
            "baseline",
        ]);
        let d = Deadline(Instant::now() + Duration::from_secs(15));
        let read = || fingerprint(&root, d).unwrap();
        let before = read();
        let path = root.join("Private.xcconfig");
        fs::write(&path, "A = 1").unwrap();
        let first = read();
        assert_ne!(first, before);
        fs::write(&path, "A = 2").unwrap();
        let second = read();
        assert_ne!(first.sha256, second.sha256);
        assert_eq!(first.revision, second.revision);
        fs::create_dir(root.join("app-store")).unwrap();
        fs::write(root.join("app-store/title"), "updated").unwrap();
        assert_eq!(read(), second);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert_ne!(read(), second);
        symlink(&path, root.join("other")).unwrap();
        assert!(fingerprint(&root, d).is_err());
    }
}
