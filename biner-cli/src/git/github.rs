use super::{BASE, Context, REMOTE, REPOSITORY, SLUG, checks::Asset, repo, unavailable};
use crate::{
    build::BuildHost,
    operation::{self, Deadline, Failed, Outcome},
    process,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const PAGE: usize = 100;
const PAGES: usize = 10;
#[cfg(not(test))]
const GIT_PROTOCOLS: &str = "https";
#[cfg(test)]
const GIT_PROTOCOLS: &str = "https:file";

pub(super) fn unverified() -> Failed {
    unavailable(
        "github_evidence_unverified",
        "GitHub did not provide complete evidence for the pinned repository and actor. Check scoped authorization and connectivity; no unverified observation permits a write.",
    )
}

pub(super) fn parse_actor(value: &str) -> Result<String, &'static str> {
    if !value.is_empty()
        && value.len() <= 39
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        Ok(value.to_owned())
    } else {
        Err("Use the explicitly authorized GitHub login.")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Identity {
    pub repository_id: u64,
    pub actor: String,
    pub actor_id: u64,
}

pub(super) fn identity(
    user: &Value,
    repository: &Value,
    expected_actor: &str,
) -> Outcome<Identity> {
    let repository_id = repository["id"]
        .as_u64()
        .filter(|id| *id != 0)
        .ok_or_else(unverified)?;
    let actor_id = user["id"]
        .as_u64()
        .filter(|id| *id != 0)
        .ok_or_else(unverified)?;
    let actor = user["login"]
        .as_str()
        .filter(|s| *s == expected_actor)
        .ok_or_else(unverified)?;
    if repository["full_name"] != REPOSITORY
        || repository["owner"]["login"] != "binerlabs"
        || repository["default_branch"] != BASE
        || repository["private"] != true
        || repository["visibility"] != "private"
        || repository["permissions"]["push"] != true
        || repository["archived"] != false
        || repository["disabled"] != false
        || repository["fork"] != false
    {
        return Err(unverified());
    }
    Ok(Identity {
        repository_id,
        actor_id,
        actor: actor.into(),
    })
}

pub(super) struct GitHub {
    gh: PathBuf,
    home: PathBuf,
    cwd: PathBuf,
    d: Deadline,
}

#[derive(Debug)]
pub(super) struct Response {
    pub(super) status: u16,
    pub(super) value: Value,
}

fn http(stdout: &[u8]) -> Outcome<Response> {
    let text = std::str::from_utf8(stdout).map_err(|_| unverified())?;
    let (head, body) = text
        .split_once("\r\n\r\n")
        .or_else(|| text.split_once("\n\n"))
        .ok_or_else(unverified)?;
    let mut parts = head
        .lines()
        .next()
        .ok_or_else(unverified)?
        .split_ascii_whitespace();
    let protocol = parts.next().ok_or_else(unverified)?;
    let status = parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|status| (200..600).contains(status))
        .ok_or_else(unverified)?;
    if !matches!(
        protocol,
        "HTTP/1.0" | "HTTP/1.1" | "HTTP/2" | "HTTP/2.0" | "HTTP/3"
    ) {
        return Err(unverified());
    }
    crate::profile::http();
    let value: Value = if status == 204 && body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).map_err(|_| unverified())?
    };
    Ok(Response { status, value })
}

impl GitHub {
    #[cfg(test)]
    pub(super) fn fixture(gh: PathBuf, cwd: PathBuf, d: Deadline) -> Self {
        Self {
            gh,
            home: cwd.clone(),
            cwd,
            d,
        }
    }

    pub(super) fn connect(ctx: &Context<'_>) -> Outcome<Self> {
        Self::connect_at(ctx.host, &ctx.repo.root, ctx.deadline)
    }

    pub(super) fn connect_at(host: &BuildHost, root: &Path, d: Deadline) -> Outcome<Self> {
        let mut tools = process::Tools::new(Some(root));
        let gh = crate::release_asc::trusted_tool(&mut tools, "gh", "github_cli_unavailable")?
            .to_owned();
        if gh.file_name().is_none_or(|name| name != "gh") {
            return Err(unverified());
        }
        let home = host.home.clone();
        for config in [
            home.join(".config"),
            home.join(".config/gh"),
            home.join(".config/gh/hosts.yml"),
        ] {
            if config.symlink_metadata().is_ok() && !crate::release_asc::trusted(&config) {
                return Err(unverified());
            }
        }
        Ok(Self {
            gh,
            home,
            cwd: crate::plan::dir(host, root, "git-remote")?,
            d,
        })
    }

    fn authenticate_env(&self, command: &mut Command) {
        command
            .env("HOME", &self.home)
            .env("GH_HOST", "github.com")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
            .env("GH_NO_TELEMETRY", "1")
            .env("NO_COLOR", "1")
            .env("CI", "true");
        for name in ["GH_TOKEN", "GITHUB_TOKEN"] {
            if let Some(value) = env::var_os(name) {
                command.env(name, value);
            }
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.gh);
        command
            .current_dir(&self.cwd)
            .env_clear()
            .env("PATH", process::SYSTEM_PATH)
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0");
        self.authenticate_env(&mut command);
        command
    }

    pub(super) fn request(
        &self,
        method: &str,
        endpoint: &str,
        fields: &[(&str, &str)],
        input: Option<&Path>,
    ) -> Outcome<Response> {
        let _phase = crate::profile::phase("git.github.request");
        let mut command = self.command();
        command.args([
            "api",
            "--hostname",
            "github.com",
            "--include",
            "--method",
            method,
            "--header",
            "X-GitHub-Api-Version: 2022-11-28",
            endpoint,
        ]);
        for (name, value) in fields {
            command.arg("--raw-field").arg(format!("{name}={value}"));
        }
        if let Some(input) = input {
            command.arg("--input").arg(input);
        }
        let output = operation::capture(
            command,
            self.d.capped(Duration::from_secs(30)),
            MAX_RESPONSE,
        )?;
        if output.truncated {
            return Err(unverified());
        }
        let response = http(&output.stdout)?;
        if (200..300).contains(&response.status) && !output.status.success() {
            return Err(unverified());
        }
        Ok(response)
    }

    pub(super) fn get(
        &self,
        endpoint: &str,
        fields: &[(&str, &str)],
        allow_missing: bool,
    ) -> Outcome<Option<Value>> {
        let response = self.request("GET", endpoint, fields, None)?;
        match response.status {
            200 => Ok(Some(response.value)),
            404 if allow_missing && response.value["message"] == "Not Found" => Ok(None),
            _ => Err(unverified()),
        }
    }

    fn repo_get(&self, suffix: &str, fields: &[(&str, &str)]) -> Outcome<Value> {
        self.get(&format!("repos/{REPOSITORY}/{suffix}"), fields, false)?
            .ok_or_else(unverified)
    }

    fn all(&self, suffix: &str, key: Option<&str>, fields: &[(&str, &str)]) -> Outcome<Vec<Value>> {
        let per_page = PAGE.to_string();
        let mut out = Vec::new();
        let mut request_fields = fields.to_vec();
        request_fields.push(("per_page", &per_page));
        for page in 1..=PAGES {
            let page = page.to_string();
            let mut fields = request_fields.clone();
            fields.push(("page", &page));
            let mut response = self.repo_get(suffix, &fields)?;
            let rows = if let Some(key) = key {
                response[key].take()
            } else {
                response
            };
            let Value::Array(mut rows) = rows else {
                return Err(unverified());
            };
            let len = rows.len();
            if len > PAGE {
                return Err(unverified());
            }
            out.append(&mut rows);
            if len < PAGE {
                return Ok(out);
            }
        }
        Err(unverified())
    }

    pub(super) fn verify(&self, expected_actor: &str) -> Outcome<Identity> {
        let _phase = crate::profile::phase("git.github.identity");
        let user = self.get("user", &[], false)?.ok_or_else(unverified)?;
        let repo = self
            .get(&format!("repos/{REPOSITORY}"), &[], false)?
            .ok_or_else(unverified)?;
        identity(&user, &repo, expected_actor)
    }

    pub(super) fn branch(&self, branch: &str) -> Outcome<Option<String>> {
        let reference = format!("refs/heads/{branch}");
        let resolved = self.reference(&reference)?;
        resolved
            .map(|(kind, sha)| {
                if kind == "commit" {
                    Ok(sha)
                } else {
                    Err(unverified())
                }
            })
            .transpose()
    }

    fn reference(&self, reference: &str) -> Outcome<Option<(String, String)>> {
        let suffix = reference.strip_prefix("refs/").ok_or_else(unverified)?;
        let Some(value) = self.get(&format!("repos/{REPOSITORY}/git/ref/{suffix}"), &[], true)?
        else {
            return Ok(None);
        };
        if value["ref"] != reference {
            return Err(unverified());
        }
        object(&value["object"]).map(Some)
    }

    pub(super) fn tag(&self, tag: &str) -> Outcome<Option<String>> {
        let Some((mut kind, mut sha)) = self.reference(&format!("refs/tags/{tag}"))? else {
            return Ok(None);
        };
        for _ in 0..8 {
            match kind.as_str() {
                "commit" => return Ok(Some(sha)),
                "tag" => {
                    let value = self.repo_get(&format!("git/tags/{sha}"), &[])?;
                    if value["sha"] != sha {
                        return Err(unverified());
                    }
                    (kind, sha) = object(&value["object"])?;
                }
                _ => return Err(unverified()),
            }
        }
        Err(unverified())
    }

    pub(super) fn manual_workflows(&self) -> Outcome {
        let _phase = crate::profile::phase("git.github.workflow_policy");
        for workflow in self.all("actions/workflows", Some("workflows"), &[])? {
            let state = workflow["state"].as_str().ok_or_else(unverified)?;
            if !matches!(
                state,
                "disabled_manually" | "disabled_inactivity" | "deleted"
            ) && !(state == "active"
                && workflow["path"] == ".github/workflows/biner-local-checks.yml")
            {
                return Err(unavailable(
                    "git_workflow_unreviewed",
                    "GitHub has a workflow outside the reviewed manual checks. Inspect its exact triggers and cost before using a separately authorized path.",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn pull(&self, branch: &str) -> Outcome<Option<Value>> {
        let head = format!("binerlabs:{branch}");
        let mut found = self.all(
            "pulls",
            None,
            &[("state", "all"), ("head", &head), ("base", BASE)],
        )?;
        if found.len() > 1 {
            return Err(unavailable(
                "git_pr_conflict",
                "More than one PR matches this head and base. Inspect the exact PR manually; Biner will not select or overwrite it.",
            ));
        }
        Ok(found.pop())
    }

    /// Hermetic Git in `cwd` whose only credential source is `gh auth git-credential`.
    pub(super) fn credentialed_git(&self, cwd: &Path) -> Outcome<Command> {
        let mut cmd = repo::command(cwd);
        self.authenticate_env(&mut cmd);
        let path = env::join_paths(
            self.gh
                .parent()
                .into_iter()
                .map(Path::to_owned)
                .chain(env::split_paths(process::SYSTEM_PATH)),
        )
        .map_err(|_| unverified())?;
        cmd.env("PATH", path)
            .env("GIT_ALLOW_PROTOCOL", GIT_PROTOCOLS)
            .args([
                "-c",
                "credential.helper=",
                "-c",
                "credential.helper=!gh auth git-credential",
                "-c",
                "http.followRedirects=false",
            ]);
        Ok(cmd)
    }

    pub(super) fn push(&self, snapshot: &Path, head: &str, branch: &str) {
        let _phase = crate::profile::phase("git.github.push");
        if let Ok(mut cmd) = self.credentialed_git(snapshot) {
            cmd.args([
                "push",
                "--no-verify",
                "--no-follow-tags",
                "--porcelain",
                REMOTE,
            ])
            .arg(format!("{head}:refs/heads/{branch}"));
            let _ = operation::capture(cmd, self.d.capped(Duration::from_secs(120)), 8192);
        }
    }

    pub(super) fn create_pr(&self, payload: &Path) {
        let _phase = crate::profile::phase("git.github.create_pr");
        let _ = self.request(
            "POST",
            &format!("repos/{REPOSITORY}/pulls"),
            &[],
            Some(payload),
        );
    }

    pub(super) fn find_release(&self, tag: &str) -> Outcome<Option<Value>> {
        let _phase = crate::profile::phase("git.github.release_readback");
        // The tag endpoint does not establish draft absence. The authenticated
        // release inventory includes drafts for an actor with push permissions.
        let mut found = None;
        for release in self.all("releases", None, &[])? {
            let Some(name) = release["tag_name"].as_str() else {
                // Untagged drafts do not reserve a tag. Absence of the field
                // (as opposed to an explicit null) is not evidence of this.
                if release.get("tag_name").is_some_and(Value::is_null) && release["draft"] == true {
                    continue;
                }
                return Err(unverified());
            };
            if name == tag && found.replace(release).is_some() {
                return Err(unavailable(
                    "git_release_conflict",
                    "Multiple GitHub releases or drafts match the tag. No release or asset will be replaced.",
                ));
            }
        }
        Ok(found)
    }

    pub(super) fn assets(&self, release_id: u64) -> Outcome<Vec<Value>> {
        self.all(&format!("releases/{release_id}/assets"), None, &[])
    }

    pub(super) fn create_draft(&self, tag: &str, sha: &str, notes: &Path, assets: &[PathBuf]) {
        let _phase = crate::profile::phase("git.github.create_draft");
        let mut cmd = self.command();
        cmd.args([
            "release",
            "create",
            tag,
            "--repo",
            SLUG,
            "--target",
            sha,
            "--title",
            tag,
            "--draft",
            "--notes-file",
        ])
        .arg(notes)
        .args(assets);
        let _ = operation::capture(cmd, self.d.capped(Duration::from_secs(180)), 8192);
    }

    pub(super) fn upload_assets(&self, tag: &str, assets: &[PathBuf]) {
        let _phase = crate::profile::phase("git.github.upload_assets");
        let mut cmd = self.command();
        cmd.args(["release", "upload", tag, "--repo", SLUG])
            .args(assets);
        // No --clobber: even a newly raced asset cannot be overwritten.
        let _ = operation::capture(cmd, self.d.capped(Duration::from_secs(180)), 8192);
    }

    pub(super) fn publish(&self, release_id: u64, payload: &Path) {
        let _phase = crate::profile::phase("git.github.publish");
        // Address the already verified draft by immutable ID, not by a tag
        // selector that could resolve to a different release after a race.
        let _ = self.request(
            "PATCH",
            &format!("repos/{REPOSITORY}/releases/{release_id}"),
            &[],
            Some(payload),
        );
    }

    pub(super) fn required_checks(&self, sha: &str) -> Outcome<Vec<Required>> {
        let _phase = crate::profile::phase("git.github.required_checks");
        let branch = self.repo_get("branches/main", &[])?;
        if branch["name"] != BASE || branch["commit"]["sha"] != sha {
            return Err(unverified());
        }
        let rules = self.all("rules/branches/main", None, &[])?;
        let required = requirements(&branch, &rules)?;
        if !required.is_empty() {
            let runs = self.all(
                &format!("commits/{sha}/check-runs"),
                Some("check_runs"),
                &[("filter", "latest")],
            )?;
            let statuses = self.all(&format!("commits/{sha}/statuses"), None, &[])?;
            verify_checks(sha, &required, &runs, &statuses)?;
        }
        Ok(required)
    }
}

fn object(value: &Value) -> Outcome<(String, String)> {
    let kind = value["type"].as_str().ok_or_else(unverified)?;
    let sha = value["sha"].as_str().ok_or_else(unverified)?;
    Ok((kind.into(), repo::parse_sha(sha).map_err(|_| unverified())?))
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub(super) struct Required {
    context: String,
    app_id: Option<u64>,
}

fn required_unverified() -> Failed {
    unavailable(
        "github_required_checks_unverified",
        "Required GitHub checks are missing, failing, ambiguous or inaccessible for this exact main commit. A local check receipt does not replace them.",
    )
}

pub(super) fn requirements(branch: &Value, rules: &[Value]) -> Outcome<Vec<Required>> {
    let mut required = BTreeSet::new();
    let mut insert = |ctx: &Value, pin: &Value| -> Outcome {
        let context = ctx
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .ok_or_else(required_unverified)?;
        let app_id = match pin.as_i64() {
            None if pin.is_null() => None,
            Some(-1 | 0) => None,
            Some(n) if n > 0 => Some(n as u64),
            _ => return Err(required_unverified()),
        };
        required.insert(Required {
            context: context.into(),
            app_id,
        });
        Ok(())
    };
    if branch["protected"]
        .as_bool()
        .ok_or_else(required_unverified)?
    {
        let classic = &branch["protection"]["required_status_checks"];
        match classic["enforcement_level"].as_str() {
            Some("off") => (),
            Some("everyone" | "non_admins") => {
                let contexts = classic["contexts"]
                    .as_array()
                    .ok_or_else(required_unverified)?;
                let checks = classic["checks"].as_array();
                for context in contexts {
                    if checks.is_none_or(|items| !items.iter().any(|v| &v["context"] == context)) {
                        insert(context, &Value::Null)?;
                    }
                }
                if let Some(checks) = checks {
                    for check in checks {
                        insert(&check["context"], &check["app_id"])?;
                    }
                }
            }
            None if !rules.is_empty() && branch["protection"].is_object() => (),
            _ => return Err(required_unverified()),
        }
    }
    for rule in rules {
        match rule["type"].as_str() {
            Some("required_status_checks") => {
                for item in rule["parameters"]["required_status_checks"]
                    .as_array()
                    .ok_or_else(required_unverified)?
                {
                    insert(&item["context"], &item["integration_id"])?;
                }
            }
            Some(
                "creation"
                | "update"
                | "deletion"
                | "required_linear_history"
                | "merge_queue"
                | "required_signatures"
                | "non_fast_forward"
                | "pull_request"
                | "commit_message_pattern"
                | "commit_author_email_pattern"
                | "committer_email_pattern"
                | "branch_name_pattern",
            ) => (),
            _ => return Err(required_unverified()),
        }
    }
    Ok(required.into_iter().collect())
}

pub(super) fn verify_checks(
    sha: &str,
    required: &[Required],
    runs: &[Value],
    statuses: &[Value],
) -> Outcome {
    for item in required {
        let mut runs = runs.iter().filter(|r| {
            r["name"] == item.context && item.app_id.is_none_or(|id| r["app"]["id"] == id)
        });
        let run = runs.next();
        let status = if item.app_id.is_none() {
            // The statuses endpoint is ordered newest first. Check runs and
            // legacy statuses with the same context must both pass.
            statuses.iter().find(|r| r["context"] == item.context)
        } else {
            None
        };
        if runs.next().is_some()
            || (run.is_none() && status.is_none())
            || run.is_some_and(|r| {
                r["head_sha"] != sha || r["status"] != "completed" || r["conclusion"] != "success"
            })
            || status.is_some_and(|s| s["state"] != "success")
        {
            return Err(required_unverified());
        }
    }
    Ok(())
}

pub(super) fn compare_assets(expected: &[Asset], observed: &[Value]) -> Outcome<Vec<String>> {
    let bad = || {
        unavailable(
            "git_release_asset_conflict",
            "GitHub contains an unexpected, incomplete or mismatched asset. Do not overwrite it; inspect the draft or published release manually.",
        )
    };
    let mut seen = BTreeSet::new();
    for actual in observed {
        let name = actual["name"].as_str().ok_or_else(bad)?;
        let item = expected.iter().find(|e| e.name == name).ok_or_else(bad)?;
        if !seen.insert(name)
            || actual["state"] != "uploaded"
            || actual["size"] != item.size
            || actual["digest"] != format!("sha256:{}", item.sha256)
        {
            return Err(bad());
        }
    }
    Ok(expected
        .iter()
        .filter(|e| !seen.contains(e.name.as_str()))
        .map(|e| e.name.clone())
        .collect())
}

pub(super) fn published_proof(id: u64, tag: &str, sha: &str, assets: &[Asset]) -> Value {
    json!({"release_id":id,"url":format!("https://github.com/{REPOSITORY}/releases/tag/{tag}"),"tag":tag,"tag_commit":sha,"assets":assets,"published":true})
}
