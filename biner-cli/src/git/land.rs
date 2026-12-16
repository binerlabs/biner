//! `git land`: push a reviewed branch, open or reuse its PR, merge it with a merge commit pinned
//! to the local HEAD and fast-forward the local base, in any GitHub repository the gh login can
//! push to. Plans unless `--execute`; never force-pushes, runs hooks, deletes branches or tags.
use super::{
    GitReport,
    github::{self, GitHub},
    repo, unavailable, workflows,
};
use crate::{
    build::{self, BuildHost},
    operation::{self, Captured, Common, Deadline, Failed, Outcome, Report},
    plan,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

const LIMIT: usize = 4 * 1024 * 1024;
const MAX_SUBJECTS: usize = 50;
/// Pause before re-reading GitHub state that may lag a write, or retrying a refused merge.
#[cfg(not(test))]
const RETRY_PAUSE: Duration = Duration::from_secs(3);
#[cfg(test)]
const RETRY_PAUSE: Duration = Duration::ZERO;

pub(super) struct Options<'a> {
    pub base: &'a str,
    pub title: Option<&'a str>,
    pub body_file: Option<&'a Path>,
    pub execute: bool,
}

/// A verified local checkout whose origin is a github.com repository.
pub(super) struct Target {
    pub root: PathBuf,
    pub owner: String,
    pub name: String,
    /// Canonical HTTPS URL used for every push and fetch.
    pub url: String,
}

pub(super) fn parse_branch(value: &str) -> Result<String, &'static str> {
    if repo::branch(value) {
        Ok(value.to_owned())
    } else {
        Err("use a plain branch name such as main")
    }
}

fn invalid() -> Failed {
    unavailable(
        "git_repository_unverified",
        "Use an owned canonical Git checkout whose origin is a github.com repository, without a linked Git directory.",
    )
}

fn remote_unsupported() -> Failed {
    unavailable(
        "git_land_remote_unsupported",
        "origin must point to a github.com repository.",
    )
}

fn head_moved() -> Failed {
    unavailable(
        "git_land_head_moved",
        "The PR head on GitHub is not the local HEAD; fetch and review the branch, then rerun.",
    )
}

fn git(root: &Path, args: &[&str], d: Deadline) -> Outcome<Captured> {
    let mut cmd = repo::command(root);
    cmd.args(args);
    operation::capture(cmd, d, LIMIT)
}

fn ok(out: &Captured) -> bool {
    out.status.success() && !out.truncated
}

fn line(out: Captured) -> Outcome<String> {
    if !ok(&out) {
        return Err(invalid());
    }
    let text = String::from_utf8(out.stdout).map_err(|_| invalid())?;
    let line = text.strip_suffix('\n').unwrap_or(&text);
    if line.is_empty() || line.chars().any(|c| c.is_control() && c != '\t') {
        return Err(invalid());
    }
    Ok(line.to_owned())
}

fn commit(root: &Path, rev: &str, d: Deadline) -> Outcome<String> {
    let rev = format!("{rev}^{{commit}}");
    repo::parse_sha(&line(git(
        root,
        &["rev-parse", "--verify", "--end-of-options", &rev],
        d,
    )?)?)
    .map_err(|_| invalid())
}

fn sha(value: &Value) -> Outcome<String> {
    value
        .as_str()
        .and_then(|s| repo::parse_sha(s).ok())
        .ok_or_else(github::unverified)
}

fn pause(d: Deadline) -> Outcome {
    thread::sleep(RETRY_PAUSE.min(d.left()?));
    Ok(())
}

/// `owner/name` of a github.com remote URL in HTTPS, SCP-like SSH or SSH URL form.
fn github_slug(url: &str) -> Option<(String, String)> {
    let path = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    let valid = |s: &str| {
        (1..=100).contains(&s.len())
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    (valid(owner) && valid(name)).then(|| (owner.to_owned(), name.to_owned()))
}

/// GitHub's error message with its first detail, safe to show.
fn github_message(value: &Value) -> String {
    let mut text = value["message"]
        .as_str()
        .unwrap_or("no reason given")
        .trim_end_matches('.')
        .to_owned();
    if let Some(detail) = value["errors"][0]["message"].as_str() {
        text.push_str(": ");
        text.push_str(detail.trim_end_matches('.'));
    }
    text.chars().filter(|c| !c.is_control()).take(300).collect()
}

fn pr_summary(value: &Value, state: &str) -> Outcome<Value> {
    let number = value["number"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(github::unverified)?;
    let url = value["html_url"].as_str().ok_or_else(github::unverified)?;
    Ok(json!({"number": number, "url": url, "state": state}))
}

impl Target {
    pub(super) fn resolve(explicit: Option<&Path>, cwd: &Path, d: Deadline) -> Outcome<Self> {
        let start = explicit
            .map_or_else(|| cwd.to_owned(), |p| cwd.join(p))
            .canonicalize()
            .map_err(|_| invalid())?;
        if !start.is_dir() {
            return Err(invalid());
        }
        let root = PathBuf::from(line(git(&start, &["rev-parse", "--show-toplevel"], d)?)?);
        let git_dir = root.join(".git");
        if root.canonicalize().map_err(|_| invalid())? != root
            || !crate::release_asc::trusted(&root)
            || root.symlink_metadata().map_err(|_| invalid())?.uid() != unsafe { libc::geteuid() }
            || !git_dir.symlink_metadata().is_ok_and(|m| m.is_dir())
            || operation::owned_path(&root, &git_dir.join("config"), false).is_err()
            || line(git(&root, &["rev-parse", "--absolute-git-dir"], d)?)?.as_str()
                != git_dir.to_str().ok_or_else(invalid)?
        {
            return Err(invalid());
        }
        let config = git(
            &root,
            &["config", "--local", "--no-includes", "--null", "--list"],
            d,
        )?;
        if !ok(&config) {
            return Err(invalid());
        }
        for entry in config.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let key = entry
                .split(|b| *b == b'\n')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if ["include", "url.", "filter.", "submodule.", "extensions."]
                .iter()
                .any(|prefix| key.starts_with(prefix.as_bytes()))
                || matches!(
                    key.as_slice(),
                    b"core.worktree" | b"core.sparsecheckout" | b"index.sparse"
                )
            {
                return Err(unavailable(
                    "git_land_config_unsupported",
                    "Remove local Git includes, URL rewrites, filters, submodules, extensions or sparse settings, or land manually.",
                ));
            }
        }
        let origin = git(&root, &["remote", "get-url", "origin"], d)?;
        let (owner, name) = line(origin)
            .ok()
            .and_then(|url| github_slug(&url))
            .ok_or_else(remote_unsupported)?;
        let attributes = git(
            &root,
            &[
                "grep",
                "-I",
                "-l",
                "-e",
                "filter=",
                "HEAD",
                "--",
                ":(glob)**/.gitattributes",
            ],
            d,
        )?;
        let mut filtered = match attributes.status.code() {
            Some(0) => true,
            Some(1) if !attributes.truncated => false,
            _ => return Err(invalid()),
        };
        match fs::read(git_dir.join("info/attributes")) {
            Ok(bytes) => filtered |= bytes.windows(7).any(|w| w == b"filter="),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(_) => return Err(invalid()),
        }
        if filtered {
            return Err(unavailable(
                "git_land_filters_unsupported",
                "Git LFS or attribute filters need the user's Git configuration; land manually.",
            ));
        }
        let url = format!("https://github.com/{owner}/{name}.git");
        Ok(Self {
            root,
            owner,
            name,
            url,
        })
    }
}

pub(super) fn run(common: &Common, options: Options<'_>) -> u8 {
    Report::<Value>::perform("git land", common, |r, d| {
        let _phase = crate::profile::phase("git.land");
        let host = plan::host()?;
        r.stage = "local_scope";
        let target = Target::resolve(common.project.as_deref(), &host.cwd, d)?;
        r.project_path = Some(build::path_text(&target.root));
        let gh = GitHub::connect_at(&host, &target.root, d)?;
        land(&host, &target, &gh, &options, r, d)
    })
}

/// The verified repository, branch and commits one landing acts on.
struct Scope<'a> {
    gh: &'a GitHub,
    target: &'a Target,
    full: String,
    branch: String,
    base: &'a str,
    head: String,
    d: Deadline,
}

impl Scope<'_> {
    fn root(&self) -> &Path {
        &self.target.root
    }

    fn remote_head(&self, branch: &str) -> Outcome<Option<String>> {
        let reference = format!("refs/heads/{branch}");
        let Some(value) = self.gh.get(
            &format!("repos/{}/git/ref/heads/{branch}", self.full),
            &[],
            true,
        )?
        else {
            return Ok(None);
        };
        if value["ref"] != reference.as_str() || value["object"]["type"] != "commit" {
            return Err(github::unverified());
        }
        sha(&value["object"]["sha"]).map(Some)
    }

    fn pulls(&self) -> Outcome<Vec<Value>> {
        let owner = self.full.split_once('/').map_or("", |(owner, _)| owner);
        let head = format!("{owner}:{}", self.branch);
        match self.gh.get(
            &format!("repos/{}/pulls", self.full),
            &[
                ("state", "all"),
                ("head", &head),
                ("base", self.base),
                ("per_page", "100"),
            ],
            false,
        )? {
            Some(Value::Array(items)) if items.len() < 100 => Ok(items),
            _ => Err(github::unverified()),
        }
    }

    fn pull(&self, number: u64) -> Outcome<Value> {
        self.gh
            .get(&format!("repos/{}/pulls/{number}", self.full), &[], false)?
            .ok_or_else(github::unverified)
    }

    /// `(behind, ahead)` of HEAD against `base_head`, when that commit is present locally.
    fn divergence(&self, base_head: &str) -> Outcome<Option<(u64, u64)>> {
        let object = format!("{base_head}^{{commit}}");
        if !git(self.root(), &["cat-file", "-e", &object], self.d)?
            .status
            .success()
        {
            return Ok(None);
        }
        let range = format!("{base_head}...{}", self.head);
        let counts = line(git(
            self.root(),
            &["rev-list", "--left-right", "--count", &range],
            self.d,
        )?)?;
        let (behind, ahead) = counts.split_once('\t').ok_or_else(invalid)?;
        Ok(Some((
            behind.parse().map_err(|_| invalid())?,
            ahead.parse().map_err(|_| invalid())?,
        )))
    }

    fn contains(&self, ancestor: &str) -> Outcome<bool> {
        let object = format!("{ancestor}^{{commit}}");
        Ok(git(self.root(), &["cat-file", "-e", &object], self.d)?
            .status
            .success()
            && git(
                self.root(),
                &["merge-base", "--is-ancestor", ancestor, &self.head],
                self.d,
            )?
            .status
            .success())
    }

    fn credentialed(&self, args: &[&str]) -> Outcome<bool> {
        let mut cmd = self.gh.credentialed_git(self.root())?;
        cmd.args(args);
        Ok(
            operation::capture(cmd, self.d.capped(Duration::from_secs(120)), 8192)?
                .status
                .success(),
        )
    }

    fn push(&self) -> Outcome {
        let refspec = format!("{}:refs/heads/{}", self.head, self.branch);
        let pushed = self.credentialed(&[
            "push",
            "--no-verify",
            "--no-follow-tags",
            "--porcelain",
            &self.target.url,
            &refspec,
        ])?;
        // A successful push may take a moment to appear in the API.
        for attempt in 0..=usize::from(pushed) {
            if attempt > 0 {
                pause(self.d)?;
            }
            if self.remote_head(&self.branch)?.as_deref() == Some(self.head.as_str()) {
                return Ok(());
            }
        }
        Err(unavailable(
            "git_land_push_unverified",
            "GitHub does not show the pushed commit; check gh auth status and repository access. Biner never force-pushes.",
        ))
    }

    fn fetch_base(&self) -> Outcome<bool> {
        let refspec = format!("+refs/heads/{0}:refs/remotes/origin/{0}", self.base);
        self.credentialed(&[
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            &self.target.url,
            &refspec,
        ])
    }

    fn title(&self, explicit: Option<&str>) -> String {
        if let Some(title) = explicit {
            return title.to_owned();
        }
        git(self.root(), &["log", "-1", "--format=%s", "HEAD"], self.d)
            .ok()
            .and_then(|out| line(out).ok())
            .filter(|title| workflows::valid_title(title))
            .unwrap_or_else(|| self.branch.clone())
    }

    fn commit_list(&self, base_head: &str, ahead: u64) -> Outcome<String> {
        let range = format!("{base_head}..{}", self.head);
        let max = format!("--max-count={MAX_SUBJECTS}");
        let out = git(
            self.root(),
            &["log", "-z", "--reverse", "--format=%s", &max, &range],
            self.d,
        )?;
        if !ok(&out) {
            return Err(invalid());
        }
        let mut body = String::from("Commits:\n");
        let mut listed = 0;
        for subject in String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|s| !s.is_empty())
        {
            let subject: String = subject
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect();
            body.push_str(&format!("- {subject}\n"));
            listed += 1;
        }
        if ahead > listed {
            body.push_str(&format!("- … and {} more\n", ahead - listed));
        }
        Ok(body)
    }

    fn create(&self, title: &str, body: &str, stage: &Path) -> Outcome<Value> {
        let payload = json!({"title": title, "head": self.branch, "base": self.base, "body": body,
            "draft": false, "maintainer_can_modify": false});
        let input = repo::private_input(stage, "pull.json", &payload.to_string())?;
        let response = self.gh.request(
            "POST",
            &format!("repos/{}/pulls", self.full),
            &[],
            Some(&input),
        );
        if let Ok(created) = &response
            && created.status == 201
            && let Ok(summary) = pr_summary(&created.value, "open")
        {
            return Ok(summary);
        }
        // A lost reply may still have created the PR; adopt only an exact match.
        let adopted: Vec<Value> = self
            .pulls()?
            .into_iter()
            .filter(|p| p["state"] == "open" && p["head"]["sha"] == self.head)
            .collect();
        if let [pr] = adopted.as_slice() {
            return pr_summary(pr, "open");
        }
        match response {
            Ok(rejected) if rejected.status == 422 => Err(Failed::blocked(
                "git_land_pr_rejected",
                format!(
                    "GitHub rejected the PR: {}.",
                    github_message(&rejected.value)
                ),
            )),
            Err(e) => Err(e),
            Ok(_) => Err(github::unverified()),
        }
    }

    fn merge(&self, number: u64, stage: &Path) -> Outcome<String> {
        let payload = json!({"sha": self.head, "merge_method": "merge"});
        let input = repo::private_input(stage, "merge.json", &payload.to_string())?;
        let endpoint = format!("repos/{}/pulls/{number}/merge", self.full);
        let mut response = self.gh.request("PUT", &endpoint, &[], Some(&input));
        // GitHub may still be computing mergeability for a PR it just received.
        if response.as_ref().is_ok_and(|r| r.status == 405) {
            pause(self.d)?;
            response = self.gh.request("PUT", &endpoint, &[], Some(&input));
        }
        match response {
            Ok(merged) if merged.status == 200 && merged.value["merged"] == true => {
                return sha(&merged.value["sha"]);
            }
            Ok(refused) if refused.status == 405 => {
                return Err(Failed::blocked(
                    "git_land_merge_refused",
                    format!(
                        "GitHub refused the merge: {}. The PR stays open; resolve required checks, reviews or conflicts, then rerun.",
                        github_message(&refused.value)
                    ),
                ));
            }
            Ok(conflict) if conflict.status == 409 => return Err(head_moved()),
            _ => (),
        }
        let pr = self.pull(number)?;
        if pr["merged"] == true && pr["head"]["sha"] == self.head {
            sha(&pr["merge_commit_sha"])
        } else {
            Err(github::unverified())
        }
    }

    fn sync(&self, merge_commit: &str) -> Outcome<String> {
        let failed = || {
            unavailable(
                "git_land_sync_failed",
                "The PR was merged, but the local base could not be updated; fetch and switch manually.",
            )
        };
        let (root, base, d) = (self.root(), self.base, self.d);
        let tracking = format!("refs/remotes/origin/{base}");
        let mut merged = false;
        for attempt in 0..2 {
            if attempt > 0 {
                pause(d)?;
            }
            merged = self.fetch_base()?
                && git(
                    root,
                    &["merge-base", "--is-ancestor", merge_commit, &tracking],
                    d,
                )?
                .status
                .success();
            if merged {
                break;
            }
        }
        if !merged {
            return Err(failed());
        }
        let local = format!("refs/heads/{base}");
        let switched = if ok(&git(root, &["show-ref", "--verify", "--quiet", &local], d)?) {
            ok(&git(root, &["switch", "--quiet", "--no-guess", base], d)?)
        } else {
            let upstream = format!("--set-upstream-to=origin/{base}");
            ok(&git(
                root,
                &[
                    "switch",
                    "--quiet",
                    "--no-guess",
                    "--create",
                    base,
                    &tracking,
                ],
                d,
            )?) && ok(&git(root, &["branch", "--quiet", &upstream, base], d)?)
        };
        if !switched {
            return Err(failed());
        }
        if !ok(&git(
            root,
            &["merge", "--quiet", "--ff-only", &tracking],
            d,
        )?) {
            return Err(Failed::blocked(
                "git_land_local_base_diverged",
                format!(
                    "The PR was merged, but local {base} has commits that are not on origin; reconcile it manually."
                ),
            ));
        }
        let head = commit(root, "HEAD", d)?;
        if head != commit(root, &tracking, d)? {
            return Err(failed());
        }
        Ok(head)
    }
}

fn current_branch(root: &Path, d: Deadline) -> Outcome<String> {
    let out = git(root, &["symbolic-ref", "--quiet", "HEAD"], d)?;
    if out.status.code() == Some(1) && !out.truncated {
        return Err(unavailable(
            "git_detached",
            "Check out the reviewed feature branch; a detached HEAD cannot be landed.",
        ));
    }
    line(out)?
        .strip_prefix("refs/heads/")
        .filter(|name| repo::branch(name))
        .map(str::to_owned)
        .ok_or_else(invalid)
}

fn repository(gh: &GitHub, target: &Target) -> Outcome<String> {
    let slug = format!("{}/{}", target.owner, target.name);
    let value = gh
        .get(&format!("repos/{slug}"), &[], true)?
        .ok_or_else(|| {
            unavailable(
                "git_land_repository_unavailable",
                "GitHub has no repository for origin that this gh login can read.",
            )
        })?;
    let full = value["full_name"]
        .as_str()
        .filter(|full| full.eq_ignore_ascii_case(&slug))
        .ok_or_else(|| {
            unavailable(
                "git_land_remote_unsupported",
                "origin must name the repository's current GitHub owner and name; update it after a rename or transfer.",
            )
        })?;
    if value["permissions"]["push"] != true {
        return Err(unavailable(
            "git_land_permission_denied",
            "This gh login cannot push to the repository; land it manually or request write access.",
        ));
    }
    Ok(full.to_owned())
}

fn land(
    host: &BuildHost,
    target: &Target,
    gh: &GitHub,
    options: &Options<'_>,
    r: &mut GitReport,
    d: Deadline,
) -> Outcome {
    let base = options.base;
    if options.title.is_some_and(|t| !workflows::valid_title(t)) {
        return Err(unavailable(
            "git_land_title_invalid",
            "Use a trimmed, nonempty single-line title of at most 256 UTF-8 bytes.",
        ));
    }
    let body = options
        .body_file
        .map(|path| repo::text_input(path, 32 * 1024))
        .transpose()?;
    let root = target.root.as_path();
    r.result = json!({"repository": format!("{}/{}", target.owner, target.name),
        "branch": null, "base": base, "head": null, "base_head": null, "remote_branch_head": null,
        "pull_request": null, "actions": [], "hooks": "not_run"});
    r.stage = "local_status";
    let branch = current_branch(root, d)?;
    let head = commit(root, "HEAD", d)?;
    r.result["branch"] = json!(branch);
    r.result["head"] = json!(head);
    let status = git(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=no",
            "--ignore-submodules=all",
        ],
        d,
    )?;
    if !status.status.success() {
        return Err(invalid());
    }
    if status.truncated || !status.stdout.is_empty() {
        return Err(unavailable(
            "git_dirty",
            "Commit or stash tracked changes before landing; untracked files are left in place.",
        ));
    }
    if branch == base {
        return Err(unavailable(
            "git_land_on_base",
            "Check out the reviewed feature branch; it cannot be the base branch.",
        ));
    }
    let _lock = plan::target_lock(
        host,
        root,
        &format!("land:{}/{}", target.owner, target.name),
    )?;
    r.stage = "github_preflight";
    let scope = Scope {
        gh,
        target,
        full: repository(gh, target)?,
        branch,
        base,
        head,
        d,
    };
    r.result["repository"] = json!(scope.full);
    let base_head = scope.remote_head(base)?.ok_or_else(|| {
        unavailable(
            "git_land_base_missing",
            "GitHub has no such base branch; pass the intended --base.",
        )
    })?;
    r.result["base_head"] = json!(base_head);
    let remote = scope.remote_head(&scope.branch)?;
    r.result["remote_branch_head"] = json!(remote);
    let listed = scope.pulls()?;
    let mut open = listed.iter().filter(|p| p["state"] == "open");
    let open_pr = open.next();
    if open.next().is_some() {
        return Err(unavailable(
            "git_land_pr_conflict",
            "More than one open PR matches this branch and base; close the extras manually, then rerun.",
        ));
    }
    if open_pr.is_some_and(|p| p["draft"] != false) {
        return Err(unavailable(
            "git_land_pr_draft",
            "The open PR is a draft; mark it ready for review, then rerun.",
        ));
    }
    let merged = listed
        .iter()
        .find(|p| !p["merged_at"].is_null() && p["head"]["sha"] == scope.head);
    if let Some(remote) = remote.as_deref()
        && remote != scope.head
        && !scope.contains(remote)?
    {
        return Err(unavailable(
            "git_land_remote_diverged",
            "The remote branch has commits the local branch lacks; reconcile them first. Biner never force-pushes.",
        ));
    }
    let done = merged.is_some() && open_pr.is_none();
    let push = !done && remote.as_deref() != Some(scope.head.as_str());
    let mut actions = Vec::new();
    if !done {
        if push {
            actions.push("push_branch");
        }
        actions.push(if open_pr.is_some() {
            "reuse_pr"
        } else {
            "create_pr"
        });
        actions.push("merge_pr");
    }
    actions.push("sync_local_base");
    r.result["actions"] = json!(actions);
    r.result["pull_request"] = match (open_pr, merged) {
        (Some(pr), _) => pr_summary(pr, "open")?,
        (None, Some(pr)) => pr_summary(pr, "merged")?,
        (None, None) => Value::Null,
    };
    r.text.push(format!(
        "{} · {} → {base} · {}",
        scope.full,
        scope.branch,
        actions.join(", ")
    ));
    if !options.execute {
        if !done && let Some((behind, ahead)) = scope.divergence(&base_head)? {
            r.result["ahead"] = json!(ahead);
            r.result["behind"] = json!(behind);
        }
        r.status = "PLANNED";
        r.stage = "land_plan";
        r.result["next_action"] =
            json!("Rerun the same command with --execute to perform the listed actions.");
        return Ok(());
    }
    let merge_commit = match merged {
        Some(pr) if done => {
            r.result["pull_request"]["disposition"] = json!("already_merged");
            sha(&pr["merge_commit_sha"])?
        }
        _ => {
            let stage = tempfile::Builder::new()
                .prefix("land-")
                .tempdir_in(plan::dir(host, root, "git-remote")?)?;
            if push {
                r.stage = "push";
                scope.push()?;
                r.result["remote_branch_head"] = json!(scope.head);
            }
            r.stage = "base_fetch";
            if !scope.fetch_base()? {
                return Err(unavailable(
                    "git_land_fetch_failed",
                    "Could not fetch the base branch from GitHub; check gh auth status and connectivity, then rerun.",
                ));
            }
            let (behind, ahead) = scope.divergence(&base_head)?.ok_or_else(invalid)?;
            r.result["ahead"] = json!(ahead);
            r.result["behind"] = json!(behind);
            if ahead == 0 && open_pr.is_none() {
                return Err(unavailable(
                    "git_land_no_changes",
                    "The branch has no commits that are not already on the base branch.",
                ));
            }
            r.stage = "pull_request";
            let number = if let Some(pr) = open_pr {
                let mut summary = pr_summary(pr, "open")?;
                let number = summary["number"].as_u64().unwrap_or_default();
                let mut current = pr["head"]["sha"] == scope.head;
                // A pushed head reaches the PR asynchronously.
                for attempt in 0..2 {
                    if current || !push {
                        break;
                    }
                    if attempt > 0 {
                        pause(d)?;
                    }
                    current = scope.pull(number)?["head"]["sha"] == scope.head;
                }
                if !current {
                    return Err(head_moved());
                }
                if options.title.is_some() || options.body_file.is_some() {
                    r.text
                        .push("Existing PR reused; --title/--body-file ignored.".into());
                }
                summary["disposition"] = json!("reused");
                r.result["pull_request"] = summary;
                number
            } else {
                let title = scope.title(options.title);
                let body = match body {
                    Some(body) => body,
                    None => scope.commit_list(&base_head, ahead)?,
                };
                let mut summary = scope.create(&title, &body, stage.path())?;
                summary["disposition"] = json!("created");
                let number = summary["number"].as_u64().unwrap_or_default();
                r.result["pull_request"] = summary;
                number
            };
            r.stage = "merge";
            let merge_commit = scope.merge(number, stage.path())?;
            r.result["pull_request"]["state"] = json!("merged");
            merge_commit
        }
    };
    r.result["merge_commit"] = json!(merge_commit);
    r.stage = "local_sync";
    let local = scope.sync(&merge_commit)?;
    r.result["local_base_head"] = json!(local);
    r.stage = "landed";
    r.text.push(format!(
        "Merged PR #{} into {base} at {merge_commit}; local {base} at {local}.",
        r.result["pull_request"]["number"]
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_must_be_a_plain_github_repository() {
        for url in [
            "https://github.com/acme/app",
            "https://github.com/acme/app.git",
            "git@github.com:acme/app",
            "git@github.com:acme/app.git",
            "ssh://git@github.com/acme/app",
            "ssh://git@github.com/acme/app.git",
        ] {
            assert_eq!(
                github_slug(url),
                Some(("acme".into(), "app".into())),
                "{url}"
            );
        }
        for url in [
            "https://gitlab.com/a/b",
            "https://github.com/a",
            "https://github.com/a/b/c",
            "git@github.com:../x.git",
        ] {
            assert_eq!(github_slug(url), None, "{url}");
        }
    }

    #[cfg(target_os = "macos")]
    mod fixture {
        use super::*;
        use std::{os::unix::fs::PermissionsExt, time::Instant};

        fn deadline() -> Deadline {
            Deadline(Instant::now() + Duration::from_secs(60))
        }

        fn run_git(cwd: &Path, args: &[&str]) -> String {
            let out = repo::command(cwd)
                .env("GIT_ALLOW_PROTOCOL", "file")
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        }

        const MERGED: &str = r#"/bin/cp "${11}" merge-input.json
    /usr/bin/git --git-dir="$BARE" update-ref refs/heads/main "$MERGE"
    ok merged.json ;;"#;
        const REFUSED: &str = r#"header '405 Method Not Allowed'
    printf '%s' '{"message":"Required status check \"ci\" is expected."}'
    exit 1 ;;"#;

        struct Fixture {
            _sandbox: tempfile::TempDir,
            root: PathBuf,
            bare: PathBuf,
            fake: PathBuf,
            host: BuildHost,
            c1: String,
            merge: String,
        }

        impl Fixture {
            fn new(merge_reply: &str) -> Self {
                let sandbox = tempfile::tempdir().unwrap();
                let base = sandbox.path().canonicalize().unwrap();
                let root = base.join("app");
                let bare = base.join("remote.git");
                let home = base.join("home");
                let fake = home.join("github-fixture");
                for dir in [&root, &bare, &home, &fake] {
                    fs::create_dir(dir).unwrap();
                }
                let mut host = BuildHost::system().unwrap();
                host.cwd = root.clone();
                host.home = home;
                let remote = format!("file://{}", bare.display());
                run_git(
                    &bare,
                    &[
                        "init",
                        "--quiet",
                        "--bare",
                        "--initial-branch=main",
                        "--template=",
                    ],
                );
                run_git(
                    &root,
                    &["init", "--quiet", "--initial-branch=main", "--template="],
                );
                run_git(
                    &root,
                    &["remote", "add", "origin", "https://github.com/acme/app.git"],
                );
                fs::write(root.join("README.md"), "app\n").unwrap();
                run_git(&root, &["add", "--all"]);
                run_git(&root, &["commit", "--quiet", "-m", "Initial"]);
                let c0 = run_git(&root, &["rev-parse", "HEAD"]);
                run_git(&root, &["push", "--quiet", &remote, "main:refs/heads/main"]);
                run_git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
                run_git(&root, &["switch", "--quiet", "--create", "feat/1"]);
                fs::write(root.join("feature.txt"), "feature\n").unwrap();
                run_git(&root, &["add", "--all"]);
                run_git(&root, &["commit", "--quiet", "-m", "Add feature"]);
                let c1 = run_git(&root, &["rev-parse", "HEAD"]);
                let merge = run_git(
                    &root,
                    &[
                        "commit-tree",
                        &format!("{c1}^{{tree}}"),
                        "-p",
                        &c0,
                        "-p",
                        &c1,
                        "-m",
                        "Merge pull request #7",
                    ],
                );
                run_git(
                    &root,
                    &[
                        "push",
                        "--quiet",
                        &remote,
                        &format!("{merge}:refs/fixture/merge"),
                    ],
                );
                for (name, value) in [
                    (
                        "repo.json",
                        json!({"full_name":"acme/app","permissions":{"push":true}}),
                    ),
                    (
                        "pull.json",
                        json!({"number":7,"html_url":"https://github.com/acme/app/pull/7","head":{"sha":c1}}),
                    ),
                    ("merged.json", json!({"merged":true,"sha":merge})),
                ] {
                    fs::write(fake.join(name), value.to_string()).unwrap();
                }
                let program = format!(
                    r#"#!/bin/sh
set -eu
BARE='{bare}'
MERGE='{merge}'
header() {{ printf 'HTTP/2.0 %s\nContent-Type: application/json\r\n\r\n' "$1"; }}
ok() {{ header '200 OK'; /bin/cat "$1"; }}
missing() {{ header '404 Not Found'; printf '%s' '{{"message":"Not Found"}}'; exit 1; }}
[ "$1" = api ] || exit 89
case "$6 $9" in
  'GET repos/acme/app') ok repo.json ;;
  'GET repos/acme/app/git/ref/heads/'*)
    name="${{9#repos/acme/app/git/ref/heads/}}"
    sha=$(/usr/bin/git --git-dir="$BARE" rev-parse --verify --quiet "refs/heads/$name") || missing
    header '200 OK'
    printf '{{"ref":"refs/heads/%s","object":{{"type":"commit","sha":"%s"}}}}' "$name" "$sha" ;;
  'GET repos/acme/app/pulls') header '200 OK'; printf '[]' ;;
  'POST repos/acme/app/pulls')
    printf 'POST\n' >> writes
    header '201 Created'
    /bin/cat pull.json ;;
  'PUT repos/acme/app/pulls/7/merge')
    printf 'PUT\n' >> writes
    {merge_reply}
  *) exit 88 ;;
esac
"#,
                    bare = bare.display(),
                );
                let executable = fake.join("gh");
                fs::write(&executable, program).unwrap();
                fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
                Self {
                    _sandbox: sandbox,
                    root,
                    bare,
                    fake,
                    host,
                    c1,
                    merge,
                }
            }

            fn land(&self, execute: bool) -> (Outcome, GitReport) {
                let d = deadline();
                let mut target = Target::resolve(Some(&self.root), &self.root, d).unwrap();
                assert_eq!(
                    (target.owner.as_str(), target.name.as_str()),
                    ("acme", "app")
                );
                target.url = format!("file://{}", self.bare.display());
                let gh = GitHub::fixture(self.fake.join("gh"), self.fake.clone(), d);
                let options = Options {
                    base: "main",
                    title: None,
                    body_file: None,
                    execute,
                };
                let mut r = GitReport::new("git land");
                let outcome = land(&self.host, &target, &gh, &options, &mut r, d);
                (outcome, r)
            }

            fn remote_branch(&self, name: &str) -> Option<String> {
                let out = repo::command(&self.root)
                    .args(["--git-dir"])
                    .arg(&self.bare)
                    .args(["rev-parse", "--verify", "--quiet", name])
                    .output()
                    .unwrap();
                out.status
                    .success()
                    .then(|| String::from_utf8(out.stdout).unwrap().trim().to_owned())
            }

            fn writes(&self) -> Option<String> {
                fs::read_to_string(self.fake.join("writes")).ok()
            }
        }

        #[test]
        fn plan_lists_actions_without_writing() {
            let f = Fixture::new(MERGED);
            let (outcome, r) = f.land(false);
            outcome.unwrap();
            assert_eq!(r.status, "PLANNED");
            assert_eq!(
                r.result["actions"],
                json!(["push_branch", "create_pr", "merge_pr", "sync_local_base"])
            );
            assert_eq!(r.result["ahead"], 1, "{}", r.result);
            assert_eq!(f.writes(), None);
            assert_eq!(f.remote_branch("refs/heads/feat/1"), None);
        }

        #[test]
        fn execute_pushes_creates_merges_and_fast_forwards_the_base() {
            let f = Fixture::new(MERGED);
            let (outcome, r) = f.land(true);
            outcome.unwrap();
            assert_eq!(r.status, "PASS");
            assert_eq!(r.stage, "landed");
            let pr = &r.result["pull_request"];
            assert_eq!(pr["number"], 7, "{}", r.result);
            assert_eq!(pr["disposition"], "created");
            assert_eq!(pr["state"], "merged");
            assert_eq!(r.result["merge_commit"], f.merge);
            assert_eq!(r.result["local_base_head"], f.merge);
            assert_eq!(
                run_git(&f.root, &["symbolic-ref", "--short", "HEAD"]),
                "main"
            );
            assert_eq!(run_git(&f.root, &["rev-parse", "main"]), f.merge);
            assert_eq!(f.remote_branch("refs/heads/feat/1"), Some(f.c1.clone()));
            assert_eq!(f.writes().unwrap(), "POST\nPUT\n");
            let merge_input = fs::read_to_string(f.fake.join("merge-input.json")).unwrap();
            assert!(merge_input.contains(&f.c1), "{merge_input}");
            assert!(
                merge_input.contains(r#""merge_method":"merge""#),
                "{merge_input}"
            );
        }

        #[test]
        fn refused_merge_leaves_the_pr_open_and_the_branch_checked_out() {
            let f = Fixture::new(REFUSED);
            let (outcome, r) = f.land(true);
            let error = outcome.unwrap_err();
            assert_eq!(error.code, "git_land_merge_refused");
            assert!(error.blocked);
            assert!(
                error
                    .message
                    .contains(r#"Required status check "ci" is expected"#),
                "{}",
                error.message
            );
            assert_eq!(f.writes().unwrap(), "POST\nPUT\nPUT\n");
            assert_eq!(
                run_git(&f.root, &["symbolic-ref", "--short", "HEAD"]),
                "feat/1"
            );
            assert_eq!(r.result["pull_request"]["number"], 7);
        }

        #[test]
        fn dirty_tree_and_base_branch_are_refused_before_github() {
            let f = Fixture::new(MERGED);
            fs::write(f.root.join("README.md"), "edited\n").unwrap();
            assert_eq!(f.land(true).0.unwrap_err().code, "git_dirty");
            run_git(&f.root, &["checkout", "--quiet", "--", "README.md"]);
            run_git(&f.root, &["switch", "--quiet", "main"]);
            assert_eq!(f.land(true).0.unwrap_err().code, "git_land_on_base");
            assert_eq!(f.writes(), None);
        }
    }
}
