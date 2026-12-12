use crate::{
    archive::{self, Identity},
    build::{self, BuildHost},
    config::{self, AutomationProject, Service},
    deploy, metadata,
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    plan::{self, Apply, Remote},
    qa, release,
    report::State,
    setup,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    #[command(flatten)]
    remote: Remote,
    /// Also submit for App Review. Requires the separate submit approval digest.
    #[arg(long, requires = "execute")]
    submit: bool,
    /// Continue the same private delivery attempt with unchanged approval and target.
    #[arg(long,value_name="RUN-ID",value_parser=run_id)]
    resume: Option<String>,
    /// Private comparison for this run's actual captures.
    #[arg(long, value_name = "PATH")]
    visual_report: Option<PathBuf>,
    /// Independent owner-approved release attestation for the bound archive.
    #[arg(long, value_name = "PATH")]
    qa_evidence: Option<PathBuf>,
}
fn run_id(value: &str) -> Result<String, &'static str> {
    if value.len() == 24
        && value.starts_with("run-")
        && value[4..].bytes().all(|b| b.is_ascii_alphanumeric())
    {
        Ok(value.to_owned())
    } else {
        Err("Use the exact generated run ID, not a path.")
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Resolve,
    Preflight,
    Setup,
    Build,
    Qa,
    Deploy,
    Metadata,
    Archive,
    BindQa,
    Release,
    Submit,
    DeliveryState,
}
use Step::*;
const STEPS: [Step; 12] = [
    Resolve,
    Preflight,
    Setup,
    Build,
    Qa,
    Deploy,
    Metadata,
    Archive,
    BindQa,
    Release,
    Submit,
    DeliveryState,
];
#[derive(Clone, Serialize, Deserialize)]
struct Stage {
    stage: Step,
    status: String,
    disposition: String,
    reason: Option<String>,
    next_action: Option<String>,
    artifacts: Vec<PathBuf>,
    updated_at: u64,
    verified_at: Option<u64>,
}
impl Stage {
    fn new(stage: Step) -> Self {
        Self {
            stage,
            status: "NOT_TESTED".into(),
            disposition: "planned".into(),
            reason: None,
            next_action: None,
            artifacts: vec![],
            updated_at: operation::now(),
            verified_at: None,
        }
    }
    fn set(&mut self, status: &str, disposition: &str, reason: Option<&str>) {
        if status == "PASS" {
            self.verified_at = Some(operation::now());
        }
        self.status = status.into();
        self.disposition = disposition.into();
        self.reason = reason.map(str::to_owned);
        self.next_action = None;
        self.updated_at = operation::now()
    }
    fn fail(&mut self, e: &Failed) {
        let status = if matches!(
            e.code,
            "asc_processing"
                | "asc_distribution_pending"
                | "pending_domain"
                | "metadata_processing"
        ) {
            "PENDING"
        } else if e.blocked {
            "BLOCKED"
        } else {
            "FAIL"
        };
        self.set(status, "executed", Some(e.code));
        self.next_action = Some(e.message.clone());
    }
}
fn stages() -> Vec<Stage> {
    STEPS.into_iter().map(Stage::new).collect()
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
struct Inputs {
    root: PathBuf,
    identity: Identity,
    team: String,
    app: String,
    scheme: String,
    target: String,
    mode: String,
    date: Option<String>,
    setup: String,
    qa: String,
    site: Option<String>,
    metadata: String,
}
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
struct Actions {
    setup: Option<String>,
    deploy: Option<String>,
    metadata: Option<String>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
struct Scope {
    inputs: Inputs,
    actions: Actions,
    submit: bool,
}
impl Scope {
    fn command(submit: bool) -> &'static str {
        if submit { "ship.submit" } else { "ship.attach" }
    }
}
#[derive(Default, Serialize)]
struct ResultFields {
    stages: Vec<Stage>,
    approval_digest: Option<String>,
    submit_approval_digest: Option<String>,
    run_id: Option<String>,
    release_mode: Option<String>,
    earliest_release_date: Option<String>,
    apple_may_publish_after_approval: Option<bool>,
    actions: Vec<&'static str>,
    setup: Option<setup::ResultFields>,
    metadata: Option<metadata::ResultFields>,
    deploy: Option<deploy::ResultFields>,
    qa: Option<qa::ResultFields>,
    release: Option<release::ResultFields>,
    delivery_state: Option<String>,
    next_action: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Run {
    schema_version: u8,
    run_id: String,
    scope: Scope,
    digest: String,
    created_at: u64,
    updated_at: u64,
    stages: Vec<Stage>,
    candidate: Option<PathBuf>,
    archive: Option<PathBuf>,
    archive_sha256: Option<String>,
    ipa_sha256: Option<String>,
    remote: Value,
    delivery: Option<String>,
}
impl Run {
    fn new(id: String, scope: Scope, digest: String) -> Self {
        Self {
            schema_version: 1,
            run_id: id,
            scope,
            digest,
            created_at: operation::now(),
            updated_at: operation::now(),
            stages: stages(),
            candidate: None,
            archive: None,
            archive_sha256: None,
            ipa_sha256: None,
            remote: json!({}),
            delivery: None,
        }
    }
    fn load(base: &Path, id: &str) -> Outcome<Self> {
        run_id(id).map_err(|_| plan::stale())?;
        let path = base.join(id);
        let meta = operation::owned_path(base, &path, true).map_err(|_| plan::stale())?;
        if meta.mode() & 0o077 != 0 {
            return Err(plan::stale());
        }
        let run: Self =
            operation::read_receipt(&path.join("run.json")).map_err(|_| plan::stale())?;
        if run.schema_version != 1
            || run.run_id != id
            || !run.stages.iter().map(|s| s.stage).eq(STEPS)
        {
            return Err(plan::stale());
        }
        Ok(run)
    }
    fn save(&mut self, file: &Path) -> Outcome {
        self.updated_at = operation::now();
        Ok(operation::save_receipt(file, self)?)
    }
    fn check(&self, scope: &Scope, digest: &str) -> Outcome {
        if self.digest != digest || self.scope != *scope {
            return Err(plan::stale());
        }
        Ok(())
    }
}

fn preflight(host: &BuildHost, p: &AutomationProject) -> Outcome<config::DistributionSelection> {
    for (key, state, required, reason) in &p.findings {
        if *required
            && matches!(state, State::Fail | State::Unknown)
            && !matches!(*key, "website" | "website_config")
        {
            return Err(Failed::blocked("preflight", format!("{key}: {reason}")));
        }
    }
    if !p.enabled(Service::Asc) || p.asc_id().is_none() || p.spec.release.mode.is_none() {
        return Err(Failed::blocked(
            "delivery_target_missing",
            "Bind the ASC app, enable App Store Connect and declare the existing approved release mode.",
        ));
    }
    let selected = config::resolve_distribution(
        &p.root,
        p.explicit_bundle.as_deref(),
        &host.home,
        false,
        |file| host.plist(file),
    )
    .map_err(|e| Failed::blocked("release_project_unverified", e))?;
    if selected.asc_disabled
        || selected.bundle_id != p.identity()?.bundle_id
        || selected.asc_app_id != p.asc_id()
        || Some(selected.team.as_str()) != p.team()
    {
        return Err(plan::stale());
    }
    Ok(selected)
}
fn planned(row: &mut Stage, errors: &[String]) {
    if !errors.is_empty() {
        row.set("BLOCKED", "planned", Some("requirements_missing"));
        row.next_action = Some(errors.join("; "));
    }
}
fn issue(result: Outcome, errors: &mut Vec<String>) -> Outcome {
    match result {
        Err(e) if e.blocked => {
            errors.push(e.message);
            Ok(())
        }
        other => other,
    }
}
fn proposal(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    auth: bool,
    out: &mut ResultFields,
) -> Outcome<Option<Scope>> {
    out.stages = stages();
    out.stages[Resolve as usize].set("PASS", "executed", None);
    let remote = Remote {
        auth,
        ..Default::default()
    };
    let pre = preflight(host, p);
    if let Err(e) = &pre {
        planned(
            &mut out.stages[Preflight as usize],
            std::slice::from_ref(&e.message),
        )
    }
    let mut setup_report = Report::new("setup");
    let mut missing = vec![];
    issue(
        setup::perform(host, p, d, &remote, None, &mut setup_report),
        &mut missing,
    )?;
    for s in &setup_report.result.services {
        if s.status != "PASS" && s.actions.is_empty() {
            missing.push(format!(
                "{}: {}",
                s.stage,
                s.next_action.as_deref().unwrap_or("Verify this service.")
            ))
        }
    }
    planned(&mut out.stages[Setup as usize], &missing);
    let mut q = Report::new("qa");
    qa::perform(host, p, d, &mut q, true, None, None)?;
    planned(&mut out.stages[Qa as usize], &q.result.blockers);
    let site = p.site_expected || p.enabled(Service::Cloudflare) || p.app.website_url.is_some();
    let mut web = Report::<deploy::ResultFields>::new("deploy");
    if site {
        let result = deploy::perform(host, p, d, &remote, &mut web, false);
        issue(result, &mut web.result.blockers)?;
        planned(&mut out.stages[Deploy as usize], &web.result.blockers);
    } else {
        out.stages[Deploy as usize].set("SKIPPED", "skipped", Some("No attached website."))
    }
    let mut store = Report::new("metadata");
    let result = metadata::perform(host, p, d, &remote, &mut store, None);
    issue(result, &mut store.result.blockers)?;
    planned(&mut out.stages[Metadata as usize], &store.result.blockers);
    out.stages[BindQa as usize].next_action = Some(
        "Review captures, bind the verified archive, then supply independent --qa-evidence.".into(),
    );
    out.stages[Submit as usize].reason =
        Some("Optional: requires --submit and its separate digest.".into());
    let scope = if let Ok(selected) = pre
        && !out.stages.iter().any(|s| s.status == "BLOCKED")
    {
        let inputs = Inputs {
            root: p.root.clone(),
            identity: p.identity()?,
            team: selected.team,
            app: p.asc_id().ok_or_else(plan::stale)?,
            scheme: selected.scheme,
            target: selected.app_target,
            mode: p.spec.release.mode.clone().ok_or_else(plan::stale)?,
            date: p.spec.release.earliest_release_date.clone(),
            setup: setup_report.result.fingerprint.clone(),
            qa: q.result.fingerprint.clone(),
            site: site.then(|| web.result.fingerprint.clone()),
            metadata: store.result.fingerprint.clone(),
        };
        let actions = Actions {
            setup: setup_report.result.approval_digest.clone(),
            deploy: web.result.approval_digest.clone(),
            metadata: store.result.approval_digest.clone(),
        };
        Some(Scope {
            inputs,
            actions,
            submit: false,
        })
    } else {
        None
    };
    out.setup = Some(setup_report.result);
    out.metadata = Some(store.result);
    out.qa = Some(q.result);
    out.deploy = site.then_some(web.result);
    Ok(scope)
}

// A completed write may be verified again, but its authorization is consumed.
fn options(digest: &Option<String>, stage: &Stage) -> Remote {
    Remote {
        auth: false,
        apply: Apply {
            execute: true,
            approve: if stage.verified_at.is_none() {
                digest.clone()
            } else {
                None
            },
            plan: false,
        },
    }
}
fn drive(
    file: &Path,
    run: &mut Run,
    mut execute: impl FnMut(Step, &mut Run) -> Outcome,
) -> Outcome {
    for step in STEPS {
        let index = step as usize;
        if step == Deploy && run.scope.inputs.site.is_none() || step == Submit && !run.scope.submit
        {
            run.stages[index].set(
                "SKIPPED",
                "skipped",
                Some(if step == Deploy {
                    "No attached website."
                } else {
                    "Review submission not authorized."
                }),
            );
            continue;
        }
        let reuse = match step {
            Build | Qa => run.candidate.is_some(),
            Archive => run.archive.is_some(),
            _ => run.stages[index].status == "PASS",
        };
        run.stages[index].set(
            "PENDING",
            "executed",
            Some("Checking the exact stage postcondition."),
        );
        run.save(file)?;
        if let Err(e) = execute(step, run) {
            run.stages[index].fail(&e);
            for later in &mut run.stages[index + 1..] {
                later.set(
                    "NOT_TESTED",
                    "skipped",
                    Some("Waiting for an earlier required stage."),
                )
            }
            run.save(file)?;
            return Err(e);
        }
        run.stages[index].set("PASS", if reuse { "reused" } else { "executed" }, None);
        run.save(file)?;
    }
    Ok(())
}
fn delivery(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    args: &Args,
    r: &mut Report<ResultFields>,
    file: &Path,
    run: &mut Run,
) -> Outcome {
    let project = p.explicit_bundle.as_deref().unwrap_or(&p.root);
    let mut bound = None;
    let mut visual = None;
    let mut submission = None;
    drive(file, run, |step, run| {
        d.left()?;
        let inputs = &run.scope.inputs;
        let actions = &run.scope.actions;
        let stage = &mut run.stages[step as usize];
        match step {
            Resolve => {
                if inputs.root != p.root || inputs.identity != p.identity()? {
                    return Err(plan::stale());
                }
            }
            Preflight => {
                preflight(host, p)?;
            }
            Setup => {
                let mut child = Report::new("setup");
                let result = setup::perform(
                    host,
                    p,
                    d,
                    &options(&actions.setup, stage),
                    None,
                    &mut child,
                );
                if result.is_ok() && child.result.fingerprint != inputs.setup {
                    return Err(plan::stale());
                }
                stage.artifacts = child
                    .result
                    .services
                    .iter()
                    .flat_map(|service| service.artifacts.iter().map(PathBuf::from))
                    .collect();
                r.result.setup = Some(child.result);
                result?;
            }
            Build => {
                let mut child = Report::new("qa");
                let result = qa::perform(
                    host,
                    p,
                    d,
                    &mut child,
                    false,
                    run.candidate.as_deref(),
                    args.visual_report.as_deref(),
                );
                let built = child.result.built || run.candidate.is_some();
                if let Some(path) = &child.result.candidate {
                    run.candidate = Some(path.clone());
                    r.artifact("qa_candidate", path);
                    run.stages[Qa as usize].artifacts = vec![path.clone()];
                }
                if child.result.fingerprint != inputs.qa && result.is_ok() {
                    return Err(plan::stale());
                }
                r.result.qa = Some(child.result);
                if !built {
                    return result.and(Err(plan::stale()));
                }
                visual = Some(result);
            }
            Qa => visual.take().ok_or_else(plan::stale)??,
            Deploy => {
                let mut child = Report::new("deploy");
                let result = deploy::perform(
                    host,
                    p,
                    d,
                    &options(&actions.deploy, stage),
                    &mut child,
                    false,
                );
                if result.is_ok() && Some(&child.result.fingerprint) != inputs.site.as_ref() {
                    return Err(plan::stale());
                }
                run.remote["deployment_id"] = json!(child.result.deployment_id);
                run.remote["version_id"] = json!(child.result.version_id);
                let live = child.result.state == "LIVE_VERIFIED";
                let pending = child.result.state == "PENDING_DOMAIN";
                r.result.deploy = Some(child.result);
                if pending {
                    return Err(Failed::blocked(
                        "pending_domain",
                        "Resume to verify the uploaded version and domain without redeploying.",
                    ));
                }
                result?;
                if !live {
                    return Err(plan::unresolved());
                }
            }
            Metadata => {
                let mut child = Report::new("metadata");
                let result = metadata::perform(
                    host,
                    p,
                    d,
                    &options(&actions.metadata, stage),
                    &mut child,
                    None,
                );
                if result.is_ok() && child.result.fingerprint != inputs.metadata {
                    return Err(plan::stale());
                }
                r.result.metadata = Some(child.result);
                result?;
            }
            Archive => {
                let mut child = Report::new("archive");
                let path = match &run.archive {
                    Some(path) => path.clone(),
                    None => archive::execute(host, Some(project), false, false, &mut child, d)?,
                };
                let ctx = archive::Context::resolve(host, Some(project), false, &mut child, d)?;
                let (_, receipt) = archive::reopen(&ctx, &path)?;
                if receipt.identity != inputs.identity
                    || run
                        .archive_sha256
                        .as_ref()
                        .is_some_and(|hash| hash != &receipt.archive_sha256)
                    || receipt.source_lineage.is_none()
                {
                    return Err(plan::stale());
                }
                run.archive_sha256 = Some(receipt.archive_sha256);
                stage.artifacts = vec![path.clone()];
                r.artifact("xcarchive", &path);
                run.archive = Some(path);
            }
            BindQa => {
                let candidate = run.candidate.as_deref().ok_or_else(plan::stale)?;
                bound = Some(qa::bind(
                    host,
                    p,
                    d,
                    &mut Report::new("qa"),
                    candidate,
                    run.archive.as_deref().ok_or_else(plan::stale)?,
                )?);
                let path = candidate.with_file_name("bound-candidate.json");
                stage.artifacts = vec![path.clone()];
                r.artifact("bound_qa_candidate", &path);
            }
            Release => {
                let evidence=args.qa_evidence.as_deref().ok_or_else(||Failed::blocked("qa_evidence_missing","Resume with independent --qa-evidence matching the bound candidate and exact release mode."))?;
                let mut child = Report::new("release");
                let mode = release::Mode::from_flags(true, run.scope.submit, false);
                let result = release::execute(
                    host,
                    Some(project),
                    run.archive.as_deref().ok_or_else(plan::stale)?,
                    mode,
                    Some((evidence, Some(bound.as_ref().ok_or_else(plan::stale)?))),
                    &mut child,
                    d,
                );
                run.ipa_sha256.clone_from(&child.result.ipa_sha256);
                run.remote["upload_id"] = json!(child.result.upload_id);
                run.remote["build_id"] = json!(child.result.build_id);
                run.remote["review_id"] = json!(child.result.submission_id);
                run.delivery = Some(
                    if child.stage == "RELEASED" {
                        "ASC_RELEASED_PUBLIC_UNVERIFIED"
                    } else {
                        child.stage
                    }
                    .into(),
                );
                r.result.release = Some(child.result);
                if run.scope.submit
                    && matches!(
                        child.stage,
                        "BUILD_ATTACHED"
                            | "submission_requested"
                            | "SUBMITTED"
                            | "IN_REVIEW"
                            | "APPROVED"
                            | "DISTRIBUTING"
                            | "RELEASED"
                    )
                {
                    submission = Some(result)
                } else {
                    result?
                }
            }
            Submit => submission.take().ok_or_else(plan::unresolved)??,
            DeliveryState => {
                if run.delivery.is_none() {
                    return Err(plan::unresolved());
                }
            }
        }
        Ok(())
    })
}
fn perform(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    args: &Args,
    r: &mut Report<ResultFields>,
) -> Outcome {
    let executing = args.remote.apply.execute;
    let _project = executing.then(|| plan::lock(host, &p.root)).transpose()?;
    let out = &mut r.result;
    out.release_mode.clone_from(&p.spec.release.mode);
    out.earliest_release_date
        .clone_from(&p.spec.release.earliest_release_date);
    out.apple_may_publish_after_approval = out.release_mode.as_deref().map(|m| m != "manual");
    out.actions = vec![
        "Reconcile scoped setup changes",
        "Build and verify QA",
        "Deliver applicable site and storefront",
        "Sign and verify archive",
        "Upload and attach exact IPA",
    ];
    if !executing || args.submit {
        out.actions
            .push("Submit for review only with separate submit approval")
    }
    r.text.push(format!(
        "Release mode: {}. Automatic or scheduled release may publish after Apple approval.",
        out.release_mode.as_deref().unwrap_or("unverified")
    ));
    let provided = args.remote.apply.approve.as_deref();
    if executing && provided.is_none() {
        return Err(Failed::blocked(
            "approval_required",
            "Review ship --plan --auth and provide the exact approval digest.",
        ));
    }
    let resume = if let Some(id) = &args.resume {
        let base = host
            .home
            .join("Library/Caches/biner/automation-v1")
            .join(plan::hash(p.root.as_os_str().as_encoded_bytes()))
            .join("runs");
        operation::owned_path(&host.home, &base, true).map_err(|_| plan::stale())?;
        let run = Run::load(&base, id)?;
        if run.scope.inputs.root != p.root {
            return Err(plan::stale());
        }
        out.run_id = Some(id.clone());
        Some(run)
    } else {
        None
    };
    let approved = if executing {
        Some(plan::approved::<Scope>(
            host,
            &p.root,
            Scope::command(args.submit),
            provided.unwrap(),
        )?)
    } else {
        None
    };
    if let (Some(saved), Some(scope)) = (&resume, &approved) {
        saved.check(scope, provided.unwrap())?;
    }
    let proposal = proposal(host, p, d, executing || args.remote.auth, out)?;
    if !executing {
        r.status = "PLANNED";
        r.stage = "PLANNED";
        if let Some(run) = resume {
            out.delivery_state = run.delivery;
            out.next_action = Some(format!(
                "This run requires its original {} approval. Check the current stage requirements, then resume with the same authorization.",
                Scope::command(run.scope.submit)
            ));
        } else if args.remote.auth
            && let Some(mut scope) = proposal
        {
            out.approval_digest = Some(plan::authorize(
                host,
                &p.root,
                Scope::command(false),
                &scope,
                None,
                false,
            )?);
            scope.submit = true;
            out.submit_approval_digest = Some(plan::authorize(
                host,
                &p.root,
                Scope::command(true),
                &scope,
                None,
                false,
            )?);
            out.next_action = Some(
                "Review the exact changes. Select the attach or submit digest explicitly.".into(),
            );
        } else {
            out.next_action=Some("Resolve the stage blockers, then run ship --plan --auth for scoped approval digests.".into())
        }
        return Ok(());
    }
    let scope = approved.ok_or_else(plan::stale)?;
    let digest = provided.ok_or_else(plan::stale)?;
    if args.submit {
        out.submit_approval_digest = Some(digest.into())
    } else {
        out.approval_digest = Some(digest.into())
    }
    let current = proposal.ok_or_else(|| {
        Failed::blocked(
            "ship_preflight",
            "Resolve the listed requirements before delivery.",
        )
    })?;
    if current.inputs != scope.inputs || scope.submit != args.submit {
        return Err(plan::stale());
    }
    for (step, fresh, approved) in [
        (Setup, &current.actions.setup, &scope.actions.setup),
        (Deploy, &current.actions.deploy, &scope.actions.deploy),
        (Metadata, &current.actions.metadata, &scope.actions.metadata),
    ] {
        if fresh.is_some()
            && (fresh != approved
                || resume
                    .as_ref()
                    .is_some_and(|run| run.stages[step as usize].verified_at.is_some()))
        {
            return Err(plan::stale());
        }
    }
    let base = plan::dir(host, &p.root, "runs")?;
    let mut run = match resume {
        Some(existing) => existing,
        None => {
            let path = tempfile::Builder::new()
                .prefix("run-")
                .rand_bytes(20)
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(&base)?
                .keep();
            let id = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(plan::stale)?;
            Run::new(id.into(), scope, digest.into())
        }
    };
    let file = base.join(&run.run_id).join("run.json");
    run.save(&file)?;
    out.run_id = Some(run.run_id.clone());
    r.artifact("ship_checkpoint", &file);
    let outcome = delivery(host, p, d, args, r, &file, &mut run);
    r.result.delivery_state = run.delivery;
    r.result.stages = run.stages;
    r.stage = if outcome.is_ok() {
        "delivery_state"
    } else {
        "stopped"
    };
    r.result.next_action = Some(if outcome.is_ok() {
        "Use status --auth to check the exact version; no public availability was inferred.".into()
    } else {
        format!(
            "Resolve the failed gate, then repeat the same authorization with --resume {}.",
            run.run_id
        )
    });
    outcome
}
pub(crate) fn run(args: Args) -> u8 {
    Report::<ResultFields>::perform("ship", &args.common, |r, d| {
        let host = plan::host()?;
        let p = config::automation(args.common.project.as_deref(), &host)?;
        r.project_path = Some(build::path_text(&p.root));
        let result = perform(&host, &p, d, &args, r);
        for step in &r.result.stages {
            r.text.push(format!(
                "{:?}: {} ({}) {}",
                step.stage,
                step.status,
                step.disposition,
                step.next_action.as_deref().unwrap_or_default()
            ));
        }
        if let Some(id) = &r.result.approval_digest {
            r.text.push(format!("Attach approval: {id}"))
        }
        if let Some(id) = &r.result.submit_approval_digest {
            r.text.push(format!("Submit approval: {id}"))
        }
        r.text.extend(r.result.next_action.clone());
        result
    })
}

pub(crate) fn historical(
    p: &AutomationProject,
    base: &Path,
    d: Deadline,
) -> Outcome<Option<Value>> {
    let Ok(identity) = p.identity() else {
        return Ok(None);
    };
    let runs = base.join("runs");
    if operation::owned_path(base, &runs, true).is_err() {
        return Ok(None);
    }
    let mut latest: Option<Run> = None;
    for (i, entry) in fs::read_dir(&runs)?.enumerate() {
        d.left()?;
        if i >= 1024 {
            return Err(Failed::blocked(
                "history_limit",
                "Review the large private run index before requesting history.",
            ));
        }
        let name = entry?.file_name();
        let Some(id) = name.to_str() else { continue };
        let Ok(run) = Run::load(&runs, id) else {
            continue;
        };
        let input = &run.scope.inputs;
        if input.root == p.root
            && input.identity == identity
            && Some(input.team.as_str()) == p.team()
            && Some(&input.app) == p.asc_id().as_ref()
            && run.updated_at <= operation::now()
            && latest
                .as_ref()
                .is_none_or(|old| old.updated_at < run.updated_at)
        {
            latest = Some(run)
        }
    }
    Ok(latest.map(|run|json!({"origin":"local","freshness":"historical","observed_at":run.updated_at,"run_id":run.run_id,"state":run.delivery,"mode":run.scope.inputs.mode,"blocked_at":run.stages.iter().find(|s|matches!(s.status.as_str(),"BLOCKED"|"PENDING"|"FAIL")).map(|s|s.stage)})))
}

#[cfg(test)]
mod tests;
