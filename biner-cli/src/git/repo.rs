use super::{REMOTE, REPOSITORY, unavailable};
use crate::{
    operation::{self, Captured, Deadline, Failed, Outcome},
    process,
};
use serde::Serialize;
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
};

const GIT: &str = "/usr/bin/git";
const LIMIT: usize = 4 * 1024 * 1024;
const CI_FILE: &str = ".github/workflows/biner-local-checks.yml";
const CI_SHA256: &str = "8e780865ff3423e04e0b09389103e4d0c8eb6b217cd40adb493c804ee2fc802f";

pub(super) fn parse_sha(value: &str) -> Result<String, &'static str> {
    if value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(value.into())
    } else {
        Err("Use a full lowercase 40-hex Git commit SHA.")
    }
}

pub(super) fn parse_version(value: &str) -> Result<String, &'static str> {
    let numbers = value.split('.');
    if numbers.clone().count() == 3
        && numbers.into_iter().all(|n| {
            n.parse::<u64>().is_ok()
                && n.bytes().all(|b| b.is_ascii_digit())
                && (n == "0" || !n.starts_with('0'))
        })
    {
        Ok(value.into())
    } else {
        Err("Use an explicit stable semantic version (major.minor.patch).")
    }
}

pub(super) fn branch(value: &str) -> bool {
    // Git validates the ref structure; the restricted alphabet also makes it
    // safe in GitHub API paths and unambiguous as a command argument.
    !value.is_empty()
        && value.len() <= 200
        && !value.starts_with(['-', '/'])
        && !value.ends_with('/')
        && !value.starts_with("refs/")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
}

fn invalid() -> Failed {
    unavailable(
        "git_identity_unverified",
        "Use an owned canonical checkout of binerlabs/biner with its exact GitHub origin, no includes, filters, sparse checkout or linked Git directory.",
    )
}

pub(super) fn clean_required() -> Failed {
    unavailable(
        "git_dirty",
        "Review and commit the workspace changes before checking, opening a PR or publishing a CLI release.",
    )
}

pub(super) fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(GIT);
    cmd.current_dir(cwd)
        .env_clear()
        .envs([
            ("HOME", process::EMPTY),
            ("XDG_CONFIG_HOME", process::EMPTY),
            ("PATH", process::SYSTEM_PATH),
            ("LC_ALL", "C"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_ALLOW_PROTOCOL", ""),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_TERMINAL_PROMPT", "0"),
        ])
        .args([
            "--no-replace-objects",
            "-c",
            "core.hooksPath=/dev/null",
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
            "-c",
            "core.attributesFile=/dev/null",
        ]);
    cmd
}

fn capture(root: &Path, args: &[&str], d: Deadline) -> Outcome<Captured> {
    let mut cmd = command(root);
    cmd.args(args);
    operation::capture(cmd, d, LIMIT)
}

fn successful(out: Captured) -> Outcome<Vec<u8>> {
    if !out.status.success() || out.truncated {
        return Err(invalid());
    }
    Ok(out.stdout)
}

fn line(out: Captured) -> Outcome<String> {
    let bytes = successful(out)?;
    let s = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    let line = s.strip_suffix('\n').ok_or_else(invalid)?;
    if line.is_empty() || line.chars().any(|c| c.is_control() && c != '\t') {
        return Err(invalid());
    }
    Ok(line.to_owned())
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(super) struct Upstream {
    reference: String,
    commit: String,
    ahead: u64,
    behind: u64,
    evidence: &'static str,
}

#[derive(Debug, Serialize)]
pub(super) struct Status {
    pub repository: &'static str,
    pub remote: &'static str,
    pub head: String,
    pub branch: Option<String>,
    pub dirty: bool,
    pub upstream: Option<Upstream>,
    pub package_version: String,
}

impl Status {
    pub(super) fn clean_branch(&self) -> Outcome<&str> {
        if self.dirty {
            return Err(clean_required());
        }
        let branch = self.branch.as_deref().ok_or_else(|| {
            unavailable(
                "git_detached",
                "Switch to an explicitly reviewed local branch; detached HEAD is inspect-only.",
            )
        })?;
        if self.upstream.as_ref().is_some_and(|upstream| {
            upstream.reference.strip_prefix("refs/remotes/origin/") != Some(branch)
        }) {
            return Err(unavailable(
                "git_upstream_mismatch",
                "Use a branch that tracks its exact origin ref, or has no upstream yet.",
            ));
        }
        Ok(branch)
    }
}

pub(super) struct Repo {
    pub root: PathBuf,
}

impl Repo {
    pub(super) fn resolve(explicit: Option<&Path>, cwd: &Path, d: Deadline) -> Outcome<Self> {
        let _phase = crate::profile::phase("git.scope");
        let start = explicit.map_or_else(|| cwd.to_owned(), |p| cwd.join(p));
        let start = start.canonicalize().map_err(|_| invalid())?;
        let root = PathBuf::from(line(capture(
            &start,
            &["rev-parse", "--show-toplevel"],
            d,
        )?)?);
        if (explicit.is_some() && root != start)
            || root.canonicalize().map_err(|_| invalid())? != root
            || !crate::release_asc::trusted(&root)
            || root.symlink_metadata()?.uid() != unsafe { libc::geteuid() }
            || !root
                .join(".git")
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir())
        {
            return Err(invalid());
        }
        let repo = Self { root };
        repo.validate(d)?;
        Ok(repo)
    }

    fn git(&self, args: &[&str], d: Deadline) -> Outcome<Captured> {
        capture(&self.root, args, d)
    }

    fn validate(&self, d: Deadline) -> Outcome {
        operation::owned_path(&self.root, &self.root.join(".git/config"), false)
            .map_err(|_| invalid())?;
        let config = successful(self.git(
            &["config", "--local", "--no-includes", "--null", "--list"],
            d,
        )?)?;
        for entry in config.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
            let key = entry
                .split(|b| *b == b'\n')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if key.starts_with(b"include")
                || key.starts_with(b"filter.")
                || key.starts_with(b"submodule.")
                || key.starts_with(b"extensions.")
                || matches!(
                    key.as_slice(),
                    b"core.worktree" | b"core.sparsecheckout" | b"index.sparse"
                )
            {
                return Err(invalid());
            }
        }
        if line(self.git(&["rev-parse", "--absolute-git-dir"], d)?)?
            != self.root.join(".git").to_str().ok_or_else(invalid)?
        {
            return Err(invalid());
        }
        for args in [
            &["remote", "get-url", "--all", "origin"][..],
            &["remote", "get-url", "--push", "--all", "origin"][..],
        ] {
            let url = line(self.git(args, d)?)?;
            if !matches!(
                url.as_str(),
                REMOTE
                    | "https://github.com/binerlabs/biner"
                    | "git@github.com:binerlabs/biner.git"
                    | "ssh://git@github.com/binerlabs/biner.git"
            ) {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub(super) fn status(&self, d: Deadline) -> Outcome<Status> {
        let _phase = crate::profile::phase("git.inspect");
        let head = self.revision("HEAD", d)?;
        let branch_out = self.git(&["symbolic-ref", "--quiet", "HEAD"], d)?;
        let current = if branch_out.status.code() == Some(1) && !branch_out.truncated {
            None
        } else {
            let name = line(branch_out)?;
            let name = name
                .strip_prefix("refs/heads/")
                .filter(|name| branch(name))
                .ok_or_else(invalid)?;
            Some(name.to_owned())
        };
        let status = self.git(
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=all",
            ],
            d,
        )?;
        if !status.status.success() {
            return Err(invalid());
        }
        let dirty = status.truncated || !status.stdout.is_empty() || !self.index_safe(d)?;
        let upstream = self.upstream(&head, d)?;
        let package_version = self.version_at(&head, d)?;
        if self.revision("HEAD", d)? != head {
            return Err(crate::plan::stale());
        }
        Ok(Status {
            repository: REPOSITORY,
            remote: REMOTE,
            head,
            branch: current,
            dirty,
            upstream,
            package_version,
        })
    }

    fn index_safe(&self, d: Deadline) -> Outcome<bool> {
        let entries = successful(self.git(&["ls-files", "--stage", "-v", "-z"], d)?)?;
        Ok(entries
            .split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .all(|e| {
                e.split(|b| *b == b'\t').next().is_some_and(|mode| {
                    (mode.starts_with(b"H 100644 ") || mode.starts_with(b"H 100755 "))
                        && mode.ends_with(b" 0")
                })
            }))
    }

    fn upstream(&self, head: &str, d: Deadline) -> Outcome<Option<Upstream>> {
        let out = self.git(&["rev-parse", "--symbolic-full-name", "@{upstream}"], d)?;
        if out.status.code() == Some(128) && !out.truncated {
            return Ok(None);
        }
        let reference = line(out)?;
        if !reference
            .strip_prefix("refs/remotes/origin/")
            .is_some_and(branch)
        {
            return Err(invalid());
        }
        let commit = self.revision(&reference, d)?;
        let (ahead, behind) = self.divergence(head, &commit, d)?;
        Ok(Some(Upstream {
            reference,
            commit,
            ahead,
            behind,
            evidence: "local_tracking_ref_not_fetched",
        }))
    }

    pub(super) fn divergence(&self, head: &str, base: &str, d: Deadline) -> Outcome<(u64, u64)> {
        let range = format!("{head}...{base}");
        let counts = line(self.git(&["rev-list", "--left-right", "--count", &range], d)?)?;
        let (left, right) = counts.split_once('\t').ok_or_else(invalid)?;
        Ok((
            left.parse().map_err(|_| invalid())?,
            right.parse().map_err(|_| invalid())?,
        ))
    }

    pub(super) fn revision(&self, reference: &str, d: Deadline) -> Outcome<String> {
        let rev = format!("{reference}^{{commit}}");
        parse_sha(&line(
            self.git(&["rev-parse", "--verify", "--end-of-options", &rev], d)?,
        )?)
        .map_err(|_| invalid())
    }

    pub(super) fn has_tag(&self, tag: &str, d: Deadline) -> Outcome<bool> {
        // for-each-ref is successful for absence; the terminating comparison
        // rejects prefix matches without relying on version-specific exit codes.
        let wanted = format!("refs/tags/{tag}");
        let output = successful(self.git(&["for-each-ref", "--format=%(refname)", &wanted], d)?)?;
        Ok(output
            .split(|b| *b == b'\n')
            .any(|line| line == wanted.as_bytes()))
    }

    pub(super) fn summary(&self, head: &str, base: &str, d: Deadline) -> Outcome<String> {
        let ancestor = line(self.git(&["merge-base", head, base], d)?)?;
        let output = successful(self.git(
            &[
                "diff",
                "--shortstat",
                "--no-ext-diff",
                "--no-textconv",
                &ancestor,
                head,
                "--",
            ],
            d,
        )?)?;
        let s = std::str::from_utf8(&output).map_err(|_| invalid())?.trim();
        if s.len() > 256 || s.chars().any(char::is_control) {
            return Err(invalid());
        }
        Ok(s.into())
    }

    pub(super) fn version_at(&self, head: &str, d: Deadline) -> Outcome<String> {
        let raw = self.blob(head, "biner-cli/Cargo.toml", d)?;
        let text = std::str::from_utf8(&raw).map_err(|_| invalid())?;
        let package: toml::Value = toml::from_str(text).map_err(|_| invalid())?;
        let version = package
            .get("package")
            .filter(|p| p.get("name").and_then(toml::Value::as_str) == Some("biner"))
            .and_then(|p| p.get("version"))
            .and_then(toml::Value::as_str)
            .ok_or_else(invalid)?;
        parse_version(version).map_err(|_| invalid())
    }

    pub(super) fn blob(&self, head: &str, path: &str, d: Deadline) -> Outcome<Vec<u8>> {
        successful(self.git(&["cat-file", "blob", &format!("{head}:{path}")], d)?)
    }

    pub(super) fn manual_workflows(&self, head: &str, d: Deadline) -> Outcome {
        let output = successful(self.git(
            &[
                "ls-tree",
                "--full-tree",
                "-r",
                "-z",
                "--name-only",
                head,
                "--",
                ".github/workflows",
            ],
            d,
        )?)?;
        if !output.is_empty()
            && (output.strip_suffix(&[0]) != Some(CI_FILE.as_bytes())
                || crate::plan::hash(&self.blob(head, CI_FILE, d)?) != CI_SHA256)
        {
            return Err(unavailable(
                "git_workflow_unreviewed",
                "The exact commit contains workflows other than the built-in manual checks. Review their triggers and costs separately; no remote write was attempted.",
            ));
        }
        Ok(())
    }

    pub(super) fn snapshot(
        &self,
        parent: &Path,
        head: &str,
        shallow: bool,
        d: Deadline,
    ) -> Outcome<PathBuf> {
        let _phase = crate::profile::phase("git.snapshot");
        let dir = parent.join("source");
        crate::build::directory(&dir, 0o077)?;
        successful(capture(&dir, &["init", "--quiet", "--template="], d)?)?;
        let mut fetch = command(&dir);
        fetch.env("GIT_ALLOW_PROTOCOL", "file").args([
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
        ]);
        if shallow {
            fetch.arg("--depth=1");
        }
        fetch.arg("--").arg(&self.root).arg(head);
        successful(operation::capture(fetch, d, LIMIT)?)?;
        successful(capture(
            &dir,
            &["checkout", "--quiet", "--detach", head],
            d,
        )?)?;
        let snapshot = Self { root: dir };
        if snapshot.revision("HEAD", d)? != head || !snapshot.index_safe(d)? {
            return Err(invalid());
        }
        Ok(snapshot.root)
    }
}

pub(super) fn text_input(path: &Path, max_bytes: usize) -> Outcome<String> {
    let reject = || {
        unavailable(
            "git_input_unverified",
            "Use a nonempty owned UTF-8 file with no symlinks, hard links or group/other write permission.",
        )
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path.file_name().ok_or_else(reject)?;
    let parent = parent.canonicalize().map_err(|_| reject())?;
    if !crate::release_asc::trusted(&parent) {
        return Err(reject());
    }
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(parent.join(name))
        .map_err(|_| reject())?;
    let m = f.metadata().map_err(|_| reject())?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o022 != 0
        || m.nlink() != 1
        || m.len() > max_bytes as u64
    {
        return Err(reject());
    }
    let mut s = String::new();
    f.take(max_bytes as u64 + 1)
        .read_to_string(&mut s)
        .map_err(|_| reject())?;
    if s.len() > max_bytes
        || s.trim().is_empty()
        || s.chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
    {
        return Err(reject());
    }
    Ok(s)
}

pub(super) fn private_input(parent: &Path, name: &str, contents: &str) -> Outcome<PathBuf> {
    use std::io::Write;
    let path = parent.join(name);
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    f.write_all(contents.as_bytes())?;
    Ok(path)
}
