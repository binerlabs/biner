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
    #[serde(default)]
    started: bool,
    #[serde(default)]
    write_closed: bool,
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
            started: false,
            write_closed: false,
        }
    }
    fn set(&mut self, status: &str, disposition: &str, reason: Option<&str>) {
        if status == "PASS" {
            self.verified_at = Some(operation::now());
            self.write_closed = true;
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
        if matches!(
            e.code,
            "mutation_unresolved" | "pending_domain" | "metadata_processing"
        ) {
            self.write_closed = true;
        }
        self.set(status, "executed", Some(e.code));
        self.next_action = Some(e.message.clone());
    }
}
fn stages() -> Vec<Stage> {
    STEPS.into_iter().map(Stage::new).collect()
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
struct Selection {
    root: PathBuf,
    #[serde(default)]
    bundle: PathBuf,
    identity: Identity,
    team: String,
    app: String,
    scheme: String,
    target: String,
    mode: String,
    date: Option<String>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
struct Inputs {
    #[serde(flatten)]
    selected: Selection,
    #[serde(default)]
    version_id: String,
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
    #[serde(skip)]
    observe_review: bool,
    next_action: Option<String>,
}
#[derive(Default, Serialize, Deserialize)]
struct Receipts {
    deployment_id: Option<String>,
    version_id: Option<String>,
    upload_id: Option<String>,
    build_id: Option<String>,
    review_id: Option<String>,
    release_receipt: Option<PathBuf>,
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
    remote: Receipts,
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
            remote: Receipts::default(),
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
        if self.digest != digest || self.scope != *scope || self.run_id != attempt_id(digest) {
            return Err(plan::stale());
        }
        Ok(())
    }

    fn reconcile(&mut self, current: &Scope) -> Outcome {
        if current.inputs != self.scope.inputs {
            return Err(plan::stale());
        }
        for (step, fresh, approved) in [
            (Setup, &current.actions.setup, &self.scope.actions.setup),
            (Deploy, &current.actions.deploy, &self.scope.actions.deploy),
            (
                Metadata,
                &current.actions.metadata,
                &self.scope.actions.metadata,
            ),
        ] {
            let stage = &mut self.stages[step as usize];
            if fresh.is_some() {
                if fresh != approved || stage.write_closed || stage.verified_at.is_some() {
                    return Err(plan::stale());
                }
            } else {
                // A vanished diff can only be the postcondition of an attempted
                // stage. Never offer its old digest to a later child invocation.
                if approved.is_some() && !stage.started {
                    return Err(plan::stale());
                }
                stage.write_closed = true;
            }
        }
        Ok(())
    }
}

// A scoped approval identifies one durable attempt. A second --execute
// cannot create a fresh checkpoint to bypass a prior write or failed gate.
fn attempt_id(digest: &str) -> String {
    format!("run-{}", &plan::hash(digest.as_bytes())[..20])
}

fn preflight(host: &BuildHost, p: &AutomationProject) -> Outcome<Selection> {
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
    Ok(Selection {
        root: p.root.clone(),
        bundle: selected.bundle,
        identity: p.identity()?,
        team: selected.team,
        app: selected.asc_app_id.ok_or_else(plan::stale)?,
        scheme: selected.scheme,
        target: selected.app_target,
        mode: p.spec.release.mode.clone().ok_or_else(plan::stale)?,
        date: p.spec.release.earliest_release_date.clone(),
    })
}

// The adapters are the same operations used by the standalone commands.
// Keep checkpointing, ordering and authorization outside the adapters.
trait Operations {
    fn preflight(&self) -> Outcome<Selection>;
    fn site_requested(&self) -> bool;
    fn setup(&mut self, remote: &Remote, report: &mut Report<setup::ResultFields>) -> Outcome;
    fn qa(
        &mut self,
        report: &mut Report<qa::ResultFields>,
        planning: bool,
        candidate: Option<&Path>,
        visual: Option<&Path>,
    ) -> Outcome;
    fn deploy(&mut self, remote: &Remote, report: &mut Report<deploy::ResultFields>) -> Outcome;
    fn metadata(&mut self, remote: &Remote, report: &mut Report<metadata::ResultFields>)
    -> Outcome;
    fn archive(
        &mut self,
        existing: Option<&Path>,
        selected: &Selection,
    ) -> Outcome<(PathBuf, String)>;
    fn bind(&mut self, candidate: &Path, archive: &Path, fingerprint: &str) -> Outcome;
    fn release(
        &mut self,
        archive: &Path,
        mode: release::Mode,
        evidence: &Path,
        approval: release::ShipApproval<'_>,
        report: &mut Report<release::ResultFields>,
    ) -> Outcome;
}

struct Native<'a> {
    host: &'a BuildHost,
    project: &'a AutomationProject,
    deadline: Deadline,
    bound: Option<qa::Bound>,
}

impl Native<'_> {
    fn path(&self) -> &Path {
        self.project
            .explicit_bundle
            .as_deref()
            .unwrap_or(&self.project.root)
    }
}

impl Operations for Native<'_> {
    fn preflight(&self) -> Outcome<Selection> {
        preflight(self.host, self.project)
    }

    fn site_requested(&self) -> bool {
        self.project.site_expected
            || self.project.enabled(Service::Cloudflare)
            || self.project.app.website_url.is_some()
    }

    fn setup(&mut self, remote: &Remote, report: &mut Report<setup::ResultFields>) -> Outcome {
        let _phase = crate::profile::phase("ship.setup");
        setup::perform(self.host, self.project, self.deadline, remote, None, report)
    }

    fn qa(
        &mut self,
        report: &mut Report<qa::ResultFields>,
        planning: bool,
        candidate: Option<&Path>,
        visual: Option<&Path>,
    ) -> Outcome {
        let _phase = crate::profile::phase("ship.qa");
        qa::perform(
            self.host,
            self.project,
            self.deadline,
            report,
            planning,
            candidate,
            visual,
        )
    }

    fn deploy(&mut self, remote: &Remote, report: &mut Report<deploy::ResultFields>) -> Outcome {
        let _phase = crate::profile::phase("ship.deploy");
        deploy::perform(
            self.host,
            self.project,
            self.deadline,
            remote,
            report,
            false,
        )
    }

    fn metadata(
        &mut self,
        remote: &Remote,
        report: &mut Report<metadata::ResultFields>,
    ) -> Outcome {
        let _phase = crate::profile::phase("ship.metadata");
        metadata::perform(self.host, self.project, self.deadline, remote, report, None)
    }

    fn archive(
        &mut self,
        existing: Option<&Path>,
        selected: &Selection,
    ) -> Outcome<(PathBuf, String)> {
        let _phase = crate::profile::phase("ship.archive");
        let mut child = Report::new("archive");
        let project = Some(self.path());
        let path = match existing {
            Some(path) => path.to_owned(),
            None => archive::execute(self.host, project, false, false, &mut child, self.deadline)?,
        };
        let ctx = archive::Context::resolve(self.host, project, false, &mut child, self.deadline)?;
        let (_, receipt) = archive::reopen(&ctx, &path)?;
        if receipt.identity != selected.identity
            || receipt.source_lineage.is_none()
            || ctx.selected.bundle != selected.bundle
            || ctx.selected.app_target != selected.target
            || ctx.selected.scheme != selected.scheme
            || ctx.selected.team != selected.team
            || ctx.selected.asc_app_id.as_ref() != Some(&selected.app)
        {
            return Err(plan::stale());
        }
        Ok((path, receipt.archive_sha256))
    }

    fn bind(&mut self, candidate: &Path, archive: &Path, fingerprint: &str) -> Outcome {
        let mut child = Report::new("qa");
        let _phase = crate::profile::phase("ship.bind");
        let bound = qa::bind(
            self.host,
            self.project,
            self.deadline,
            &mut child,
            candidate,
            archive,
        )?;
        if child.result.fingerprint != fingerprint {
            return Err(plan::stale());
        }
        self.bound = Some(bound);
        Ok(())
    }

    fn release(
        &mut self,
        archive: &Path,
        mode: release::Mode,
        evidence: &Path,
        approval: release::ShipApproval<'_>,
        report: &mut Report<release::ResultFields>,
    ) -> Outcome {
        let _phase = crate::profile::phase("ship.release");
        let proof = release::ShipEvidence {
            bound: self.bound.as_ref().ok_or_else(plan::stale)?,
            approval,
        };
        release::execute(
            self.host,
            Some(self.path()),
            archive,
            mode,
            Some((evidence, Some(proof))),
            report,
            self.deadline,
        )
    }
}

fn asc_version(setup: &setup::ResultFields) -> Option<&str> {
    setup.services.iter().find(|s| s.stage == "asc")?.evidence["version"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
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
    ops: &mut impl Operations,
    auth: bool,
    resume: Option<&Run>,
    out: &mut ResultFields,
) -> Outcome<Option<Scope>> {
    out.stages = stages();
    out.stages[Resolve as usize].set("PASS", "executed", None);
    let remote = Remote {
        auth,
        ..Default::default()
    };
    let pre = ops.preflight();
    if let Err(e) = &pre {
        planned(
            &mut out.stages[Preflight as usize],
            std::slice::from_ref(&e.message),
        )
    }
    let mut setup_report = Report::new("setup");
    let mut missing = vec![];
    issue(ops.setup(&remote, &mut setup_report), &mut missing)?;
    for s in &setup_report.result.services {
        if s.status != "PASS" && (s.actions.is_empty() || s.reason.is_some()) {
            missing.push(format!(
                "{}: {}",
                s.stage,
                s.next_action.as_deref().unwrap_or("Verify this service.")
            ))
        }
    }
    let version_id = asc_version(&setup_report.result);
    if auth && version_id.is_none() {
        missing.push("Provision and verify the exact ASC version before shipping.".into());
    }
    planned(&mut out.stages[Setup as usize], &missing);
    let mut q = Report::new("qa");
    ops.qa(&mut q, true, None, None)?;
    planned(&mut out.stages[Qa as usize], &q.result.blockers);
    let site = ops.site_requested();
    let mut web = Report::<deploy::ResultFields>::new("deploy");
    if site {
        let result = ops.deploy(&remote, &mut web);
        issue(result, &mut web.result.blockers)?;
        planned(&mut out.stages[Deploy as usize], &web.result.blockers);
    } else {
        out.stages[Deploy as usize].set("SKIPPED", "skipped", Some("No attached website."))
    }
    let mut store = Report::new("metadata");
    let result = ops.metadata(&remote, &mut store);
    issue(result, &mut store.result.blockers)?;
    // ASC stops accepting edits once it receives a submission. Only a
    // previously attached run that entered Submit may switch to observation.
    out.observe_review = store.result.blocked_reason == Some("metadata_not_editable")
        && resume.is_some_and(|run| {
            run.scope.submit
                && run.stages[Submit as usize].started
                && run.stages[Metadata as usize].verified_at.is_some()
                && run.stages[Release as usize].verified_at.is_some()
        });
    if !out.observe_review {
        if auth
            && store.result.blockers.is_empty()
            && store.result.version_id.as_deref() != version_id
        {
            return Err(plan::stale());
        }
        planned(&mut out.stages[Metadata as usize], &store.result.blockers);
    }
    out.stages[BindQa as usize].next_action = Some(
        "Review captures, bind the verified archive, then supply independent --qa-evidence.".into(),
    );
    out.stages[Submit as usize].reason =
        Some("Optional: requires --submit and its separate digest.".into());
    let scope = if let Ok(selected) = pre
        && let Some(version_id) = version_id
        && !out.stages.iter().any(|s| s.status == "BLOCKED")
    {
        let inputs = Inputs {
            selected,
            version_id: version_id.into(),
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
            approve: if !stage.write_closed && stage.verified_at.is_none() {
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
            Build => run.candidate.is_some(),
            Archive => run.archive.is_some(),
            _ => run.stages[index].verified_at.is_some(),
        };
        run.stages[index].started = true;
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
        let status = if step == DeliveryState
            && matches!(
                run.delivery.as_deref(),
                Some("SUBMITTED" | "IN_REVIEW" | "DISTRIBUTING")
            ) {
            "PENDING"
        } else {
            "PASS"
        };
        run.stages[index].set(status, if reuse { "reused" } else { "executed" }, None);
        run.save(file)?;
    }
    Ok(())
}
fn retain<T: Clone + PartialEq>(saved: &mut Option<T>, observed: &Option<T>) -> Outcome {
    if let Some(value) = observed {
        if let Some(prior) = saved {
            if prior != value {
                return Err(plan::stale());
            }
        } else {
            *saved = Some(value.clone());
        }
    }
    Ok(())
}

fn release_stage(
    ops: &mut impl Operations,
    step: Step,
    args: &Args,
    run: &mut Run,
    r: &mut Report<ResultFields>,
) -> Outcome {
    let evidence = args.qa_evidence.as_deref().ok_or_else(|| {
        Failed::blocked(
            "qa_evidence_missing",
            "Resume with independent --qa-evidence matching the bound candidate and exact release mode.",
        )
    })?;
    let inputs = &run.scope.inputs;
    let selected = &inputs.selected;
    let observed = r.result.observe_review || run.stages[Submit as usize].verified_at.is_some();
    let mode = match step {
        Release => release::Mode::Attach,
        Submit if run.scope.submit && args.submit => {
            // Attachment reconciliation can already have verified the review
            // (for example when the submit response was lost).
            if run.delivery.as_deref() != Some("BUILD_ATTACHED") {
                return if matches!(
                    run.delivery.as_deref(),
                    Some(
                        "SUBMITTED"
                            | "IN_REVIEW"
                            | "APPROVED"
                            | "DISTRIBUTING"
                            | "ASC_RELEASED_PUBLIC_UNVERIFIED"
                    )
                ) {
                    Ok(())
                } else {
                    Err(plan::unresolved())
                };
            }
            release::Mode::Submit
        }
        _ => return Err(plan::stale()),
    };
    let approval = release::ShipApproval {
        app: &selected.app,
        team: &selected.team,
        version_id: &inputs.version_id,
        release_mode: &selected.mode,
        date: selected.date.as_deref(),
        archive_sha256: run.archive_sha256.as_deref().ok_or_else(plan::stale)?,
        ipa_sha256: run.ipa_sha256.as_deref(),
        upload_id: run.remote.upload_id.as_deref(),
        build_id: run.remote.build_id.as_deref(),
        review_id: run.remote.review_id.as_deref(),
        receipt: run.remote.release_receipt.as_deref(),
        attached: run.stages[Release as usize].verified_at.is_some(),
        observe_only: observed,
    };
    let mut child = Report::new("release");
    let result = ops.release(
        run.archive.as_deref().ok_or_else(plan::stale)?,
        mode,
        evidence,
        approval,
        &mut child,
    );
    retain(&mut run.ipa_sha256, &child.result.ipa_sha256)?;
    retain(&mut run.remote.upload_id, &child.result.upload_id)?;
    retain(&mut run.remote.build_id, &child.result.build_id)?;
    retain(&mut run.remote.review_id, &child.result.submission_id)?;
    retain(&mut run.remote.release_receipt, &child.result.receipt)?;
    if let Some(path) = &run.remote.release_receipt {
        run.stages[step as usize].artifacts = vec![path.clone()];
        if step == Release {
            r.artifact("release_receipt", path);
        }
    }
    r.result.release = Some(child.result);
    match child.stage {
        "RELEASED" => run.delivery = Some("ASC_RELEASED_PUBLIC_UNVERIFIED".into()),
        "SUBMITTED"
        | "IN_REVIEW"
        | "APPROVED"
        | "DISTRIBUTING"
        | "BUILD_ATTACHED"
        | "PROCESSING"
        | "UPLOADED"
        | "upload_requested"
        | "attachment_requested"
        | "submission_requested" => run.delivery = Some(child.stage.into()),
        _ => (), // Local validation and transport errors are not delivery states.
    }
    result?;
    if run.remote.upload_id.is_none()
        || run.remote.build_id.is_none()
        || run.ipa_sha256.is_none()
        || run.remote.release_receipt.is_none()
        || !(matches!(
            child.stage,
            "SUBMITTED" | "IN_REVIEW" | "APPROVED" | "DISTRIBUTING" | "RELEASED"
        ) || (child.stage == "BUILD_ATTACHED" && step == Release && !observed))
    {
        return Err(plan::unresolved());
    }
    Ok(())
}

fn delivery(
    ops: &mut impl Operations,
    d: Deadline,
    args: &Args,
    r: &mut Report<ResultFields>,
    file: &Path,
    run: &mut Run,
) -> Outcome {
    let mut visual = None;
    drive(file, run, |step, run| {
        d.left()?;
        let inputs = &run.scope.inputs;
        let actions = &run.scope.actions;
        let stage = &mut run.stages[step as usize];
        match step {
            Resolve => {
                if run.scope.submit != args.submit
                    || args.remote.apply.approve.as_ref() != Some(&run.digest)
                {
                    return Err(plan::stale());
                }
            }
            Preflight => {
                if ops.preflight()? != inputs.selected {
                    return Err(plan::stale());
                }
            }
            Setup => {
                let mut child = Report::new("setup");
                let result = ops.setup(&options(&actions.setup, stage), &mut child);
                if result.is_ok()
                    && (child.result.fingerprint != inputs.setup
                        || asc_version(&child.result) != Some(inputs.version_id.as_str()))
                {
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
                let result = ops.qa(
                    &mut child,
                    false,
                    run.candidate.as_deref(),
                    args.visual_report.as_deref(),
                );
                let built = child.result.built || run.candidate.is_some();
                if let Some(path) = &child.result.candidate {
                    retain(&mut run.candidate, &child.result.candidate)?;
                    r.artifact("qa_candidate", path);
                    run.stages[Qa as usize].artifacts = vec![path.clone()];
                }
                if result.is_ok()
                    && (child.result.fingerprint != inputs.qa || run.candidate.is_none())
                {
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
                let result = ops.deploy(&options(&actions.deploy, stage), &mut child);
                if result.is_ok() && Some(&child.result.fingerprint) != inputs.site.as_ref() {
                    return Err(plan::stale());
                }
                let live = child.result.state == "LIVE_VERIFIED";
                let pending = child.result.state == "PENDING_DOMAIN";
                if live || pending || child.result.state == "UPLOADED" {
                    stage.write_closed = true;
                    retain(&mut run.remote.deployment_id, &child.result.deployment_id)?;
                    retain(&mut run.remote.version_id, &child.result.version_id)?;
                    if child.result.deployment_id.is_none() || child.result.version_id.is_none() {
                        return Err(plan::unresolved());
                    }
                }
                r.result.deploy = Some(child.result);
                if pending && result.as_ref().is_err_and(|error| error.blocked) {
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
            Metadata if r.result.observe_review => (),
            Metadata => {
                let mut child = Report::new("metadata");
                let result = ops.metadata(&options(&actions.metadata, stage), &mut child);
                if result.is_ok()
                    && (child.result.fingerprint != inputs.metadata
                        || child.result.version_id.as_ref() != Some(&inputs.version_id))
                {
                    return Err(plan::stale());
                }
                r.result.metadata = Some(child.result);
                result?;
            }
            Archive => {
                let (path, digest) = ops.archive(run.archive.as_deref(), &inputs.selected)?;
                if run.archive.as_ref().is_some_and(|prior| prior != &path)
                    || run
                        .archive_sha256
                        .as_ref()
                        .is_some_and(|prior| prior != &digest)
                {
                    return Err(plan::stale());
                }
                run.archive_sha256 = Some(digest);
                stage.artifacts = vec![path.clone()];
                r.artifact("xcarchive", &path);
                run.archive = Some(path);
            }
            BindQa => {
                let candidate = run.candidate.as_deref().ok_or_else(plan::stale)?;
                ops.bind(
                    candidate,
                    run.archive.as_deref().ok_or_else(plan::stale)?,
                    &inputs.qa,
                )?;
                let path = candidate.with_file_name("bound-candidate.json");
                stage.artifacts = vec![path.clone()];
                r.artifact("bound_qa_candidate", &path);
            }
            Release | Submit => release_stage(ops, step, args, run, r)?,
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
    root: &Path,
    d: Deadline,
    args: &Args,
    r: &mut Report<ResultFields>,
    ops: &mut impl Operations,
) -> Outcome {
    let executing = args.remote.apply.execute;
    let _project = executing.then(|| plan::lock(host, root)).transpose()?;
    let out = &mut r.result;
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
            .join(plan::hash(root.as_os_str().as_encoded_bytes()))
            .join("runs");
        operation::owned_path(&host.home, &base, true).map_err(|_| plan::stale())?;
        let run = Run::load(&base, id)?;
        if run.scope.inputs.selected.root != root {
            return Err(plan::stale());
        }
        out.run_id = Some(id.clone());
        out.delivery_state.clone_from(&run.delivery);
        Some(run)
    } else {
        None
    };
    let approved = if executing {
        Some(plan::approved::<Scope>(
            host,
            root,
            Scope::command(args.submit),
            provided.unwrap(),
        )?)
    } else {
        None
    };
    if let (Some(saved), Some(scope)) = (&resume, &approved) {
        saved.check(scope, provided.unwrap())?;
    }
    if let Some(scope) = &approved {
        if scope.submit != args.submit || scope.inputs.selected.root != root {
            return Err(plan::stale());
        }
        if resume.is_none() {
            let id = attempt_id(provided.ok_or_else(plan::stale)?);
            if plan::dir(host, root, "runs")?.join(&id).try_exists()? {
                let action = format!("Use the same authorization with --resume {id}.");
                out.run_id = Some(id);
                out.next_action = Some(action.clone());
                return Err(Failed::blocked("ship_resume_required", action));
            }
        }
    }
    let proposal = proposal(ops, executing || args.remote.auth, resume.as_ref(), out)?;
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
                root,
                Scope::command(false),
                &scope,
                None,
                false,
            )?);
            scope.submit = true;
            out.submit_approval_digest = Some(plan::authorize(
                host,
                root,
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
        if let Some(saved) = &resume {
            let pending = if out
                .deploy
                .as_ref()
                .is_some_and(|web| web.state == "PENDING_DOMAIN")
            {
                Some((Deploy, "pending_domain"))
            } else if out.metadata.as_ref().and_then(|store| store.blocked_reason)
                == Some("metadata_processing")
            {
                Some((Metadata, "metadata_processing"))
            } else {
                None
            };
            if let Some((step, code)) = pending
                && saved.stages[step as usize].started
                && !out.stages[..step as usize]
                    .iter()
                    .any(|s| s.status == "BLOCKED")
            {
                let row = &mut out.stages[step as usize];
                row.status = "PENDING".into();
                row.reason = Some(code.into());
                let action = format!(
                    "Await verification, then repeat the same authorization with --resume {}.",
                    saved.run_id
                );
                out.next_action = Some(action.clone());
                return Failed::blocked(code, action);
            }
        }
        Failed::blocked(
            "ship_preflight",
            "Resolve the listed requirements before delivery.",
        )
    })?;
    let base = plan::dir(host, root, "runs")?;
    let new = resume.is_none();
    let mut run = resume.unwrap_or_else(|| Run::new(attempt_id(digest), scope, digest.into()));
    run.reconcile(&current)?;
    let dir = base.join(&run.run_id);
    let file = dir.join("run.json");
    if new {
        // Publish the run and its first complete checkpoint together. A crash
        // before this rename cannot consume an approval without a resume file.
        let tmp = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&base)?;
        run.save(&tmp.path().join("run.json"))?;
        fs::rename(tmp.path(), &dir)?;
        fs::File::open(&base)?.sync_all()?;
    } else {
        run.save(&file)?;
    }
    out.run_id = Some(run.run_id.clone());
    r.artifact("ship_checkpoint", &file);
    let outcome = delivery(ops, d, args, r, &file, &mut run);
    r.result.delivery_state = run.delivery;
    r.result.stages = run.stages;
    r.stage = if outcome.is_ok() {
        "delivery_state"
    } else {
        "stopped"
    };
    r.result.next_action = Some(match &outcome {
        Ok(()) => {
            "Use status --auth to check the exact version; no public availability was inferred."
                .into()
        }
        Err(e) if e.code == "stale_plan" => e.message.clone(),
        Err(e) => format!(
            "{} Keep the same authorization and --resume {}.",
            e.message, run.run_id
        ),
    });
    outcome
}
pub(crate) fn run(args: Args) -> u8 {
    Report::<ResultFields>::perform("ship", &args.common, |r, d| {
        let host = plan::host()?;
        let p = config::automation(args.common.project.as_deref(), &host)?;
        r.project_path = Some(build::path_text(&p.root));
        r.result.release_mode.clone_from(&p.spec.release.mode);
        r.result
            .earliest_release_date
            .clone_from(&p.spec.release.earliest_release_date);
        let mut ops = Native {
            host: &host,
            project: &p,
            deadline: d,
            bound: None,
        };
        let result = perform(&host, &p.root, d, &args, r, &mut ops);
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
        let input = &run.scope.inputs.selected;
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
    Ok(latest.map(|run|json!({"origin":"local","freshness":"historical","observed_at":run.updated_at,"run_id":run.run_id,"state":run.delivery,"mode":run.scope.inputs.selected.mode,"blocked_at":run.stages.iter().find(|s|matches!(s.status.as_str(),"BLOCKED"|"PENDING"|"FAIL")).map(|s|s.stage)})))
}

#[cfg(test)]
mod tests;
