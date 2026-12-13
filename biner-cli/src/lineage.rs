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
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lineage {
    pub revision: String,
    pub sha256: String,
}
const LINEAGE: &str = "Use a committed Git checkout with local, owned native inputs, locked dependencies, no submodules, dynamic build phases or linked external sources.";

fn unknown() -> Failed {
    Failed::blocked("source_lineage_unverified", LINEAGE)
}

// Names the first input that breaks the lineage proof so the next action is exact.
fn rejected(relative: &Path, reason: &str) -> Failed {
    Failed::blocked(
        "source_lineage_unverified",
        format!("{LINEAGE} First problem: {} {reason}", input_path(relative)),
    )
}

pub(crate) const TOO_LARGE: &str = "exceeds the bounded input scan (entry count or total size); remove generated or unrelated files from the app checkout.";
pub(crate) const NESTED_GIT: &str = "is a nested Git repository or submodule entry.";
const WRITABLE: &str = "is group- or world-writable; remove those permission bits (for example chmod -R go-w on it; Xcode can recreate shared workspace folders this way), then retry.";
const NOT_OWNED: &str = "is not owned by the current user.";

/// Project-relative path for a diagnostic: printable, bounded and quoted.
pub(crate) fn input_path(relative: &Path) -> String {
    let text = relative.to_string_lossy();
    let text = if text.is_empty() { "." } else { &text };
    let mut clean: String = text
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .take(160)
        .collect();
    if text.chars().count() > 160 {
        clean.push('…');
    }
    format!("\"{clean}\"")
}

/// Why an input cannot be trusted as owner-controlled, if it cannot.
pub(crate) fn ownership_problem(meta: &fs::Metadata) -> Option<&'static str> {
    if meta.uid() != unsafe { libc::geteuid() } {
        Some(NOT_OWNED)
    } else if meta.mode() & 0o022 != 0 {
        Some(WRITABLE)
    } else {
        None
    }
}

/// Why an entry that is neither a directory nor a single-link regular file is refused.
pub(crate) fn entry_problem(meta: &fs::Metadata) -> &'static str {
    if meta.file_type().is_symlink() {
        "is a symbolic link; replace it with a regular file or directory inside the project."
    } else if meta.is_file() {
        "is a regular file with more than one hard link."
    } else {
        "is not a regular file or directory."
    }
}

const SKIPPED_DIRS: [&str; 5] = [".git", "build", "DerivedData", ".build", "node_modules"];

/// Removes group/other write bits that Xcode leaves on owner-owned `xcshareddata` folders.
///
/// Only real directories and regular files owned by the effective user change; symbolic
/// links, foreign-owned entries and everything outside Xcode shared data stay untouched,
/// so the proof and lineage checks still reject them. Returns the number of entries changed.
pub(crate) fn repair_xcode_shared(root: &Path) -> io::Result<usize> {
    let mut bundles = Vec::new();
    xcode_bundles(root, true, &mut bundles)?;
    let mut budget = 5_000;
    let mut changed = 0;
    for bundle in bundles {
        repair_tree(&bundle.join("xcshareddata"), 0, &mut budget, &mut changed)?;
        let workspace = bundle.join("project.xcworkspace");
        if real_dir(&workspace)? {
            repair_tree(
                &workspace.join("xcshareddata"),
                0,
                &mut budget,
                &mut changed,
            )?;
        }
    }
    Ok(changed)
}

/// Collects real Xcode project and workspace directories in `dir`, and one level below it.
fn xcode_bundles(dir: &Path, descend: bool, bundles: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in read_dir_or_empty(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !real_dir(&path)? {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".xcodeproj") || name.ends_with(".xcworkspace") {
            bundles.push(path);
        } else if descend && !SKIPPED_DIRS.contains(&name.as_ref()) {
            // An unreadable sibling folder must not prevent repairing the others.
            let _ = xcode_bundles(&path, false, bundles);
        }
    }
    Ok(())
}

fn read_dir_or_empty(path: &Path) -> io::Result<Vec<io::Result<fs::DirEntry>>> {
    match fs::read_dir(path) {
        Ok(entries) => Ok(entries.collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn real_dir(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(meta.is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn repair_tree(
    path: &Path,
    depth: usize,
    budget: &mut usize,
    changed: &mut usize,
) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if depth > 8 || *budget == 0 {
        return Ok(());
    }
    *budget -= 1;
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    if !meta.is_dir() && !meta.is_file() {
        return Ok(());
    }
    if meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 != 0 {
        // Change the opened inode, never a path that was swapped for a link meanwhile.
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e)
                if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ELOOP) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let opened = file.metadata()?;
        if opened.dev() == meta.dev() && opened.ino() == meta.ino() {
            file.set_permissions(fs::Permissions::from_mode(opened.mode() & 0o7755))?;
            *changed += 1;
        }
    }
    if meta.is_dir() {
        for entry in read_dir_or_empty(path)? {
            repair_tree(&entry?.path(), depth + 1, budget, changed)?;
        }
    }
    Ok(())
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
            let file = path.join(name);
            let relative = file.strip_prefix(self.root).unwrap();
            if matches!(name, ".git" | ".gitmodules") {
                return Err(rejected(relative, NESTED_GIT));
            }
            let meta = file.symlink_metadata()?;
            if let Some(reason) = ownership_problem(&meta) {
                return Err(rejected(relative, reason));
            }
            if !meta.is_dir() && !meta.is_file() {
                return Err(rejected(relative, entry_problem(&meta)));
            }
            self.field(relative.as_os_str().as_bytes());
            self.field(&meta.mode().to_be_bytes());
            if meta.is_dir() {
                self.visit(&file, depth + 1)?;
                continue;
            }
            self.bytes = self
                .bytes
                .checked_sub(meta.len())
                .ok_or_else(|| rejected(relative, TOO_LARGE))?;
            if name == "Package.resolved" && meta.len() > 0 {
                self.locked = true;
            }
            if name == "project.pbxproj"
                || name.ends_with(".xcconfig")
                || name.ends_with(".xcscheme")
                || name == "contents.xcworkspacedata"
            {
                if meta.len() > 8 * 1024 * 1024 {
                    return Err(rejected(relative, TOO_LARGE));
                }
                let text = fs::read_to_string(&file)?;
                if let Some(bad) = [
                    "PBXShellScriptBuildPhase",
                    "XCLocalSwiftPackageReference",
                    "<absolute>",
                    "absolute:",
                    "../",
                    "ExecutionAction",
                    "path = /",
                    "path = \"/",
                ]
                .into_iter()
                .find(|bad| text.contains(bad))
                {
                    return Err(rejected(
                        relative,
                        &format!(
                            "contains `{bad}` (a script build phase, local package, absolute or parent-relative path)."
                        ),
                    ));
                }
                if name.ends_with(".xcconfig")
                    && text
                        .lines()
                        .map(str::trim)
                        .filter(|l| l.starts_with("#include"))
                        .any(|l| l.contains('$') || l.contains("\"/"))
                {
                    return Err(rejected(
                        relative,
                        "has an #include with a variable or absolute path.",
                    ));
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
    if walk.packages && !walk.locked {
        return Err(Failed::blocked(
            "source_lineage_unverified",
            format!(
                "{LINEAGE} First problem: the Xcode project uses remote Swift packages but no nonempty Package.resolved is present; resolve packages once and keep the lock file."
            ),
        ));
    }
    if revision(root, d)? != rev {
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
    fn repairs_only_owned_xcode_shared_folders() {
        use std::{
            os::unix::fs::{PermissionsExt, symlink},
            time::{Duration, Instant},
        };
        let mode = |path: &Path| path.symlink_metadata().unwrap().mode() & 0o7777;
        let set = |path: &Path, mode: u32| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap()
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("checkout");
        fs::create_dir(&root).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "user.name=Fixture",
                "commit",
                "--allow-empty",
                "-q",
                "-m",
                "baseline",
            ],
        ] {
            assert!(
                Command::new("/usr/bin/git")
                    .env_clear()
                    .env("PATH", process::SYSTEM_PATH)
                    .env("HOME", &root)
                    .current_dir(&root)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let shared = root.join("App.xcodeproj/project.xcworkspace/xcshareddata");
        let configuration = shared.join("swiftpm/configuration");
        fs::create_dir_all(&configuration).unwrap();
        for dir in [&shared, &shared.join("swiftpm"), &configuration] {
            set(dir, 0o775);
        }
        let resolved = shared.join("swiftpm/Package.resolved");
        fs::write(&resolved, "{}").unwrap();
        set(&resolved, 0o664);
        let outside = tmp.path().join("outside");
        fs::write(&outside, "target").unwrap();
        set(&outside, 0o664);
        let link = configuration.join("link");
        symlink(&outside, &link).unwrap();
        fs::create_dir(root.join("Sources")).unwrap();
        let source = root.join("Sources/A.swift");
        fs::write(&source, "let a = 1").unwrap();
        set(&source, 0o664);

        assert_eq!(repair_xcode_shared(&root).unwrap(), 4);
        for dir in [&shared, &shared.join("swiftpm"), &configuration] {
            assert_eq!(mode(dir), 0o755, "{}", dir.display());
        }
        assert_eq!(mode(&resolved), 0o644);
        assert_eq!(mode(&source), 0o664, "only Xcode shared data is repaired");
        assert_eq!(mode(&outside), 0o664, "links are never followed");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(repair_xcode_shared(&root).unwrap(), 0);

        fs::remove_file(&link).unwrap();
        let d = Deadline(Instant::now() + Duration::from_secs(15));
        let error = fingerprint(&root, d).unwrap_err();
        assert!(
            error
                .message
                .contains("\"Sources/A.swift\" is group- or world-writable"),
            "{}",
            error.message
        );
        set(&source, 0o644);
        assert!(fingerprint(&root, d).is_ok());
    }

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
        let error = fingerprint(&root, d).unwrap_err();
        assert!(
            error
                .message
                .contains("First problem: \"other\" is a symbolic link"),
            "{}",
            error.message
        );
        fs::remove_file(root.join("other")).unwrap();
        let shared = root.join("App.xcodeproj/project.xcworkspace/xcshareddata/swiftpm");
        fs::create_dir_all(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o775)).unwrap();
        let error = fingerprint(&root, d).unwrap_err();
        assert_eq!(error.code, "source_lineage_unverified");
        assert!(
            error.message.contains("\"App.xcodeproj/project.xcworkspace/xcshareddata/swiftpm\" is group- or world-writable"),
            "{}",
            error.message
        );
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            root.join("App.xcodeproj/project.pbxproj"),
            "isa = XCRemoteSwiftPackageReference;",
        )
        .unwrap();
        let error = fingerprint(&root, d).unwrap_err();
        assert!(
            error.message.contains("no nonempty Package.resolved"),
            "{}",
            error.message
        );
        fs::write(shared.join("Package.resolved"), "{}").unwrap();
        assert!(fingerprint(&root, d).is_ok());
    }
}
