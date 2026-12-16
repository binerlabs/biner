use super::{
    BASE, Context, GitReport, REPOSITORY, checks,
    github::{self, GitHub},
    repo, unavailable,
};
use crate::{
    operation::{self, Outcome},
    plan::{self, Remote},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

const PR: &str = "git-pr-v1";
const RELEASE: &str = "git-release-v1";

#[derive(Deserialize, Serialize, Debug, PartialEq, Eq)]
struct PrPlan {
    identity: github::Identity,
    branch: String,
    base: String,
    base_head: String,
    head: String,
    previous_head: Option<String>,
    title: String,
    body: String,
    diff_summary: String,
    ahead: u64,
    behind: u64,
    actions: Vec<String>,
}

#[derive(Deserialize, Serialize, Debug, PartialEq, Eq)]
struct ReleasePlan {
    identity: github::Identity,
    branch: String,
    head: String,
    version: String,
    tag: String,
    notes: String,
    assets: Vec<checks::Asset>,
    required_checks: Vec<github::Required>,
    actions: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    schema: u8,
    approval: String,
    push_attempted: bool,
    pr_attempted: bool,
    draft_attempted: bool,
    release_id: Option<u64>,
}

fn progress(ctx: &Context<'_>, target: &str, approval: &str) -> Outcome<(PathBuf, Progress)> {
    let path = plan::dir(ctx.host, &ctx.repo.root, "git-intents")?
        .join(format!("{}.json", plan::hash(target.as_bytes())));
    let record = match operation::read_receipt::<Progress>(&path) {
        Ok(record) if record.schema == 1 && record.approval == approval => record,
        Ok(_) => return Err(plan::unresolved()),
        Err(err) if err.kind() == ErrorKind::NotFound => Progress {
            schema: 1,
            approval: approval.into(),
            push_attempted: false,
            pr_attempted: false,
            draft_attempted: false,
            release_id: None,
        },
        Err(_) => return Err(plan::unresolved()),
    };
    Ok((path, record))
}

fn existing_approval<T: DeserializeOwned>(
    ctx: &Context<'_>,
    remote: &Remote,
    command: &str,
) -> Outcome<Option<T>> {
    remote
        .apply
        .execute
        .then(|| {
            let digest = remote.apply.approve.as_deref().ok_or_else(plan::stale)?;
            plan::approved(ctx.host, &ctx.repo.root, command, digest)
        })
        .transpose()
}

fn record_plan(
    ctx: &Context<'_>,
    r: &mut GitReport,
    command: &str,
    proposal: &impl Serialize,
) -> Outcome {
    let digest = plan::authorize(ctx.host, &ctx.repo.root, command, proposal, None, false)?;
    r.result["approval_digest"] = json!(digest);
    r.result["plan"] = json!(proposal);
    r.text.push(format!("Approval digest: {digest}"));
    r.status = "PLANNED";
    r.stage = "scoped_plan";
    Ok(())
}

fn local_only(r: &mut GitReport) {
    r.status = "PLANNED";
    r.stage = "local_plan";
    r.result["next_action"] = json!(
        "Run --plan --auth --actor with the explicitly authorized GitHub login to verify the remote and obtain an approval digest."
    );
    r.text.push("Local plan only. Remote evidence, execution eligibility and approval digest require --plan --auth --actor LOGIN.".into());
}

fn actor_login(actor: Option<&str>) -> Outcome<&str> {
    actor.ok_or_else(|| {
        unavailable(
            "github_actor_required",
            "Specify the explicitly authorized GitHub login with --actor.",
        )
    })
}

fn recheck(ctx: &Context<'_>, branch: &str, head: &str) -> Outcome {
    let latest = ctx.repo.status(ctx.deadline)?;
    if latest.clean_branch()? != branch || latest.head != head {
        return Err(plan::stale());
    }
    Ok(())
}

fn remote_base(ctx: &Context<'_>, gh: &GitHub, head: &str) -> Outcome<String> {
    let base = gh.branch(BASE)?.ok_or_else(plan::stale)?;
    let d = ctx.deadline;
    if ctx.repo.revision(&base, d).is_err() {
        return Err(unavailable(
            "git_remote_base_unavailable",
            "The exact remote main commit is not present locally. Fetch the verified origin explicitly, then replan.",
        ));
    }
    ctx.repo.manual_workflows(&base, d)?;
    if base != head {
        ctx.repo.manual_workflows(head, d)?;
    }
    gh.manual_workflows()?;
    Ok(base)
}

fn existing_branch(
    ctx: &Context<'_>,
    gh: &GitHub,
    branch: &str,
    head: &str,
) -> Outcome<Option<String>> {
    let current = gh.branch(branch)?;
    if let Some(previous) = &current
        && previous != head
        && !ctx
            .repo
            .divergence(head, previous, ctx.deadline)
            .is_ok_and(|(ahead, behind)| ahead > 0 && behind == 0)
    {
        return Err(unavailable(
            "git_pr_remote_diverged",
            "The remote branch tip is not a verified ancestor of the local commit. Review or fetch separately; no force push is available.",
        ));
    }
    Ok(current)
}

pub(super) fn valid_title(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value == value.trim()
        && !value.chars().any(char::is_control)
}

fn pr_proof(value: &Value, p: &PrPlan) -> Outcome<Value> {
    let number = value["number"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(pr_conflict)?;
    if value["state"] != "open"
        || value["draft"] != false
        || value["user"]["id"] != p.identity.actor_id
        || value["user"]["login"] != p.identity.actor
        || value["title"] != p.title
        || value["body"] != p.body
        || value["head"]["ref"] != p.branch
        || value["head"]["sha"] != p.head
        || value["head"]["repo"]["id"] != p.identity.repository_id
        || value["base"]["ref"] != p.base
        || value["base"]["sha"] != p.base_head
        || value["base"]["repo"]["id"] != p.identity.repository_id
    {
        return Err(pr_conflict());
    }
    Ok(
        json!({"number":number,"url":format!("https://github.com/{REPOSITORY}/pull/{number}"),"head":p.head,"base":p.base,"base_head":p.base_head,"status":"open"}),
    )
}

fn pr_conflict() -> crate::operation::Failed {
    unavailable(
        "git_pr_conflict",
        "The existing PR is not the exact approved open PR. Inspect it manually; Biner does not merge, reopen, edit or replace a PR.",
    )
}

pub(super) fn pr(
    ctx: &Context<'_>,
    r: &mut GitReport,
    remote: &Remote,
    actor: Option<&str>,
    title: &str,
    body_file: &Path,
) -> Outcome {
    let _phase = crate::profile::phase("git.pr");
    if !valid_title(title) {
        return Err(unavailable(
            "git_pr_title_invalid",
            "Use a trimmed, nonempty single-line title of at most 256 UTF-8 bytes.",
        ));
    }
    let prior: Option<PrPlan> = existing_approval(ctx, remote, PR)?;
    let body = repo::text_input(body_file, 32 * 1024)?;
    let state = &ctx.status;
    let branch = state.clean_branch()?;
    let head = &state.head;
    if branch == BASE {
        return Err(unavailable(
            "git_pr_head_invalid",
            "Open a PR from a reviewed feature branch distinct from main.",
        ));
    }
    if !(remote.auth || remote.apply.execute) {
        let base = ctx
            .repo
            .revision("refs/remotes/origin/main", ctx.deadline)?;
        let (ahead, behind) = ctx.repo.divergence(head, &base, ctx.deadline)?;
        let summary = ctx.repo.summary(head, &base, ctx.deadline)?;
        r.result["plan"] = json!({"repository":REPOSITORY,"branch":branch,"base":BASE,"base_head":base,"head":head,"title":title,"body":body,"diff_summary":summary,"ahead":ahead,"behind":behind,"base_evidence":"local_tracking_ref_not_fetched"});
        local_only(r);
        return Ok(());
    }
    let login = actor_login(actor)?;
    let _lock = plan::target_lock(ctx.host, &ctx.repo.root, REPOSITORY)?;
    let gh = GitHub::connect(ctx)?;
    r.stage = "github_preflight";
    let identity = gh.verify(login)?;
    let base = remote_base(ctx, &gh, head)?;
    let (ahead, behind) = ctx.repo.divergence(head, &base, ctx.deadline)?;
    let summary = ctx.repo.summary(head, &base, ctx.deadline)?;
    if ahead == 0 || summary.is_empty() {
        return Err(unavailable(
            "git_pr_no_changes",
            "The selected branch has no proposed change relative to remote main.",
        ));
    }
    let previous = existing_branch(ctx, &gh, branch, head)?;
    let present = gh.pull(branch)?;
    let mut proposed = PrPlan {
        identity,
        branch: branch.into(),
        base: BASE.into(),
        base_head: base,
        head: head.into(),
        previous_head: previous.clone(),
        title: title.into(),
        body,
        diff_summary: summary,
        ahead,
        behind,
        actions: vec![],
    };
    if let Some(approved) = &prior {
        proposed.previous_head.clone_from(&approved.previous_head);
    }
    if proposed.previous_head.as_deref() != Some(head) {
        proposed
            .actions
            .push("push_exact_commit_without_force".into());
    }
    proposed.actions.push("open_pr_without_merging".into());
    r.text.push(format!(
        "PR: {branch} -> {BASE}; ahead {ahead}, behind {behind}. {}",
        proposed.diff_summary
    ));
    if let Some(approved) = prior {
        if proposed != approved
            || (previous != approved.previous_head && previous.as_deref() != Some(head))
        {
            return Err(plan::stale());
        }
        if let Some(existing) = &present {
            if previous.as_deref() != Some(head) {
                return Err(pr_conflict());
            }
            r.result["readback"] = pr_proof(existing, &approved)?;
            r.stage = "pr_verified";
            return Ok(());
        }
        let id = remote.apply.approve.as_deref().ok_or_else(plan::stale)?;
        execute_pr(ctx, r, &gh, &approved, id, previous.as_deref())
    } else if let Some(existing) = &present {
        if previous.as_deref() != Some(head) {
            return Err(pr_conflict());
        }
        r.result["readback"] = pr_proof(existing, &proposed)?;
        r.stage = "pr_verified";
        Ok(())
    } else {
        recheck(ctx, branch, head)?;
        record_plan(ctx, r, PR, &proposed)
    }
}

fn execute_pr(
    ctx: &Context<'_>,
    r: &mut GitReport,
    gh: &GitHub,
    p: &PrPlan,
    digest: &str,
    remote_head: Option<&str>,
) -> Outcome {
    let (path, mut intent) = progress(ctx, &format!("pr:{}", p.branch), digest)?;
    let dir = plan::dir(ctx.host, &ctx.repo.root, "git-remote")?;
    let stage = tempfile::Builder::new().prefix("pr-").tempdir_in(&dir)?;
    recheck(ctx, &p.branch, &p.head)?;
    if remote_head != Some(&p.head) {
        let source = ctx
            .repo
            .snapshot(stage.path(), &p.head, false, ctx.deadline)?;
        if intent.push_attempted {
            return Err(plan::unresolved());
        }
        if gh.verify(&p.identity.actor)? != p.identity
            || gh.branch(BASE)?.as_deref() != Some(&p.base_head)
            || gh.branch(&p.branch)?.as_deref() != p.previous_head.as_deref()
            || gh.pull(&p.branch)?.is_some()
        {
            return Err(plan::stale());
        }
        intent.push_attempted = true;
        operation::save_receipt(&path, &intent)?;
        r.stage = "push";
        gh.push(&source, &p.head, &p.branch);
        if gh
            .branch(&p.branch)
            .map_err(|_| plan::unresolved())?
            .as_deref()
            != Some(&p.head)
        {
            return Err(plan::unresolved());
        }
    }
    r.result["verified_remote_head"] = json!(p.head);
    recheck(ctx, &p.branch, &p.head)?;
    if gh.branch(BASE)?.as_deref() != Some(&p.base_head)
        || gh.branch(&p.branch)?.as_deref() != Some(&p.head)
    {
        return Err(plan::stale());
    }
    if let Some(existing) = gh.pull(&p.branch)? {
        r.result["readback"] = pr_proof(&existing, p)?;
    } else {
        if intent.pr_attempted {
            return Err(plan::unresolved());
        }
        let payload = serde_json::to_string(
            &json!({"title":p.title,"body":p.body,"head":p.branch,"base":p.base,"draft":false}),
        )
        .map_err(|_| plan::stale())?;
        let input = repo::private_input(stage.path(), "pull.json", &payload)?;
        if gh.verify(&p.identity.actor)? != p.identity {
            return Err(plan::stale());
        }
        intent.pr_attempted = true;
        operation::save_receipt(&path, &intent)?;
        r.stage = "create_pr";
        gh.create_pr(&input);
        let observed = gh
            .pull(&p.branch)
            .map_err(|_| plan::unresolved())?
            .ok_or_else(plan::unresolved)?;
        r.result["readback"] = pr_proof(&observed, p)?;
    }
    r.stage = "pr_verified";
    r.text
        .push("Remote commit and open PR verified; nothing merged or deleted.".into());
    Ok(())
}

fn duplicate_release() -> crate::operation::Failed {
    unavailable(
        "git_release_exists",
        "The exact version already has a local tag, remote tag, draft or release. Inspect existing evidence or resume with the original approved digest; Biner never moves a tag or overwrites an asset.",
    )
}

fn release_id(value: &Value, p: &ReleasePlan, draft: bool) -> Outcome<u64> {
    if value["tag_name"] != p.tag
        || value["name"] != p.tag
        || value["target_commitish"] != p.head
        || value["body"] != p.notes
        || value["draft"] != draft
        || value["prerelease"] != false
        || value["author"]["id"] != p.identity.actor_id
        || value["author"]["login"] != p.identity.actor
    {
        return Err(duplicate_release());
    }
    value["id"]
        .as_u64()
        .filter(|id| *id != 0)
        .ok_or_else(duplicate_release)
}

fn same_main(state: &repo::Status, version: &str) -> Outcome {
    if state.clean_branch()? != BASE || state.package_version != version {
        return Err(unavailable(
            "git_release_target_mismatch",
            "Release only the explicit committed package version on clean local main; Biner does not edit versions, merge, or select another commit.",
        ));
    }
    Ok(())
}

pub(super) fn release(
    ctx: &Context<'_>,
    r: &mut GitReport,
    remote: &Remote,
    actor: Option<&str>,
    version: &str,
    notes_file: &Path,
) -> Outcome {
    let _phase = crate::profile::phase("git.release");
    let prior: Option<ReleasePlan> = existing_approval(ctx, remote, RELEASE)?;
    let notes = repo::text_input(notes_file, 32 * 1024)?;
    let state = &ctx.status;
    same_main(state, version)?;
    let tag = format!("v{version}");
    let local_tag = ctx.repo.has_tag(&tag, ctx.deadline)?;
    r.result["release_scope"] = json!({"repository":REPOSITORY,"branch":BASE,"head":state.head,"version":version,"tag":tag,"notes":notes,"local_tag_present":local_tag,"merges":false,"edits_version":false,"app_store_delivery":false});
    r.text.push(format!(
        "CLI release {tag} at {}. No merge, version edit or App Store delivery.",
        state.head
    ));
    r.stage = "release_inputs";
    if prior.is_none() && local_tag {
        return Err(duplicate_release());
    }
    let _local_lock = plan::lock(ctx.host, &ctx.repo.root)?;
    if !(remote.auth || remote.apply.execute) {
        match checks::release_proof(ctx, &state.head, version) {
            Ok((receipt, _)) => r.result["local_assets"] = json!(receipt.assets),
            Err(e) => r.result["local_proof"] = json!({"available":false,"reason":e.code}),
        }
        local_only(r);
        return Ok(());
    }
    let login = actor_login(actor)?;
    let _target_lock = plan::target_lock(ctx.host, &ctx.repo.root, REPOSITORY)?;
    let gh = GitHub::connect(ctx)?;
    r.stage = "github_preflight";
    let identity = gh.verify(login)?;
    if let Some(approved) = &prior
        && (approved.identity != identity
            || approved.head != state.head
            || approved.branch != BASE
            || approved.version != version
            || approved.tag != tag
            || approved.notes != notes)
    {
        return Err(plan::stale());
    }
    let observed_tag = gh.tag(&tag)?;
    let observed_release = gh.find_release(&tag)?;
    if let Some(approved) = &prior {
        if observed_tag
            .as_deref()
            .is_some_and(|sha| sha != approved.head)
        {
            return Err(duplicate_release());
        }
        if let Some(value) = observed_release.as_ref().filter(|v| v["draft"] == false) {
            // A later merge must not hide a successful prior publication. The
            // stored approval already binds all asset hashes; no write follows
            // this code path, even if the local artifacts are no longer present.
            return finish_release(r, &gh, approved, value, observed_tag.as_deref());
        }
        if local_tag || (observed_tag.is_some() && observed_release.is_none()) {
            return Err(duplicate_release());
        }
    } else if observed_tag.is_some() || observed_release.is_some() {
        return Err(duplicate_release());
    }
    let (receipt, bundle) = checks::release_proof(ctx, &state.head, version)?;
    if remote_base(ctx, &gh, &state.head)? != state.head {
        return Err(unavailable(
            "git_release_not_remote_main",
            "The exact local commit is not current remote main. Verify the intended merge separately; no tag or release was created.",
        ));
    }
    let required_checks = gh.required_checks(&state.head)?;
    let proposed = ReleasePlan {
        identity,
        branch: BASE.into(),
        head: state.head.clone(),
        version: version.into(),
        tag,
        notes,
        assets: receipt.assets.clone(),
        required_checks,
        actions: vec![
            "create_exact_target_draft_with_assets".into(),
            "verify_draft_and_publish_without_overwriting".into(),
            "verify_remote_tag_release_and_asset_digests".into(),
        ],
    };
    if let Some(approved) = prior {
        if approved != proposed {
            return Err(plan::stale());
        }
        let id = remote.apply.approve.as_deref().ok_or_else(plan::stale)?;
        let inputs = ReleaseInputs {
            receipt: &receipt,
            bundle: &bundle,
            approval: id,
            observed: observed_release,
        };
        execute_release(ctx, r, &gh, &approved, inputs)
    } else {
        recheck(ctx, BASE, &proposed.head)?;
        if let Some(asset) = proposed
            .assets
            .iter()
            .find(|asset| asset.name == "biner-manifest.json")
        {
            r.text.push(format!(
                "Owner manifest SHA-256 (share independently): {}",
                asset.sha256
            ));
        }
        for asset in &proposed.assets {
            r.artifact("approved_release_asset", &bundle.join(&asset.name));
        }
        record_plan(ctx, r, RELEASE, &proposed)
    }
}

struct ReleaseInputs<'a> {
    receipt: &'a checks::Receipt,
    bundle: &'a Path,
    approval: &'a str,
    observed: Option<Value>,
}

fn execute_release(
    ctx: &Context<'_>,
    r: &mut GitReport,
    gh: &GitHub,
    p: &ReleasePlan,
    input: ReleaseInputs<'_>,
) -> Outcome {
    let (path, mut intent) = progress(ctx, &format!("release:{}", p.tag), input.approval)?;
    let dir = plan::dir(ctx.host, &ctx.repo.root, "git-remote")?;
    let stage = tempfile::Builder::new()
        .prefix("release-")
        .tempdir_in(&dir)?;
    let assets =
        checks::stage_release_assets(input.receipt, input.bundle, stage.path(), ctx.deadline)?;
    let notes = repo::private_input(stage.path(), "notes.md", &p.notes)?;
    recheck(ctx, BASE, &p.head)?;
    let value = if let Some(value) = input.observed {
        if !intent.draft_attempted {
            return Err(duplicate_release());
        }
        value
    } else {
        if intent.draft_attempted {
            return Err(plan::unresolved());
        }
        if gh.verify(&p.identity.actor)? != p.identity
            || gh.branch(BASE)?.as_deref() != Some(&p.head)
            || gh.tag(&p.tag)?.is_some()
            || gh.find_release(&p.tag)?.is_some()
        {
            return Err(plan::stale());
        }
        intent.draft_attempted = true;
        operation::save_receipt(&path, &intent)?;
        r.stage = "create_draft";
        gh.create_draft(&p.tag, &p.head, &notes, &assets);
        gh.find_release(&p.tag)
            .map_err(|_| plan::unresolved())?
            .ok_or_else(plan::unresolved)?
    };
    let id = release_id(&value, p, true)?;
    if intent.release_id.is_some_and(|expected| expected != id) {
        return Err(duplicate_release());
    }
    intent.release_id = Some(id);
    operation::save_receipt(&path, &intent)?;
    r.result["verified_draft_id"] = json!(id);
    let missing = github::compare_assets(&p.assets, &gh.assets(id)?)?;
    if !missing.is_empty() {
        let paths = missing
            .iter()
            .map(|name| stage.path().join(name))
            .collect::<Vec<_>>();
        let fresh = gh.find_release(&p.tag)?.ok_or_else(plan::unresolved)?;
        if release_id(&fresh, p, true)? != id {
            return Err(duplicate_release());
        }
        r.stage = "reconcile_draft_assets";
        crate::profile::retry();
        gh.upload_assets(&p.tag, &paths);
        if !github::compare_assets(&p.assets, &gh.assets(id).map_err(|_| plan::unresolved())?)?
            .is_empty()
        {
            return Err(plan::unresolved());
        }
    }
    recheck(ctx, BASE, &p.head)?;
    if gh.verify(&p.identity.actor)? != p.identity
        || gh.branch(BASE)?.as_deref() != Some(&p.head)
        || gh.required_checks(&p.head)? != p.required_checks
        || release_id(
            &gh.find_release(&p.tag)?.ok_or_else(plan::unresolved)?,
            p,
            true,
        )? != id
        || !github::compare_assets(&p.assets, &gh.assets(id)?)?.is_empty()
        || gh.tag(&p.tag)?.as_deref().is_some_and(|sha| sha != p.head)
    {
        return Err(plan::stale());
    }
    r.stage = "publish_release";
    let payload = repo::private_input(stage.path(), "publish.json", "{\"draft\":false}")?;
    gh.publish(id, &payload);
    let observed = gh
        .find_release(&p.tag)
        .map_err(|_| plan::unresolved())?
        .ok_or_else(plan::unresolved)?;
    let tag = gh.tag(&p.tag).map_err(|_| plan::unresolved())?;
    if observed["draft"] == true && release_id(&observed, p, true)? == id {
        return Err(plan::unresolved());
    }
    if release_id(&observed, p, false)? != id {
        return Err(duplicate_release());
    }
    finish_release(r, gh, p, &observed, tag.as_deref())
}

fn finish_release(
    r: &mut GitReport,
    gh: &GitHub,
    p: &ReleasePlan,
    value: &Value,
    tag: Option<&str>,
) -> Outcome {
    let id = release_id(value, p, false)?;
    if tag != Some(p.head.as_str())
        || !github::compare_assets(&p.assets, &gh.assets(id)?)?.is_empty()
    {
        return Err(plan::unresolved());
    }
    r.result["readback"] = github::published_proof(id, &p.tag, &p.head, &p.assets);
    r.stage = "release_verified";
    r.text.push(
        "Published GitHub release, exact tag commit and all asset SHA-256 digests verified.".into(),
    );
    Ok(())
}
