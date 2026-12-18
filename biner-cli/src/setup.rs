use crate::{
    archive_fs,
    build::BuildHost,
    config::{self, AutomationProject, Service},
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    plan,
    providers::{self, Change, Deferred, Discovery},
    release,
};
mod attempt;
pub(crate) mod discovery;
mod readiness;

use attempt::{Attempt, Saved};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    os::unix::fs::MetadataExt,
    path::{Component, Path},
    time::Duration,
};

const SERVICES: [Service; 6] = [
    Service::Asc,
    Service::CloudKit,
    Service::RevenueCat,
    Service::Sentry,
    Service::PostHog,
    Service::Cloudflare,
];
pub(crate) const ADAPTER_REVISION: u8 = 1;
pub(crate) const EVIDENCE_FRESH_FOR: u64 = 24 * 60 * 60;
const DEFAULT_JOBS: u8 = 2;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    #[command(flatten)]
    remote: plan::Remote,
    /// Reconcile just one integration; dependencies are read-only.
    /// With app.posthog_project_id, --plan --auth uses project:read and checks the Release SDK.
    /// CloudKit reports ASC capability separately from container access and sync QA.
    /// RevenueCat can check a declared current offering and Test Store mappings without writing them.
    #[arg(long,value_parser=["asc","revenuecat","sentry","posthog","cloudkit","cloudflare"])]
    service: Option<String>,
    /// Prioritize setup prerequisites, changes and later checks in the JSON plan.
    /// Uses the same observations. Without --auth, remote state is not verified.
    #[arg(long, requires = "json", conflicts_with = "execute")]
    readiness: bool,
    /// Maximum concurrent independent read lanes. Use 1 for serial discovery.
    #[arg(long, default_value_t = DEFAULT_JOBS, value_parser = clap::value_parser!(u8).range(1..=3))]
    jobs: u8,
    /// Inspect a private setup run for this exact project. Never replays writes.
    #[arg(long, value_name = "RUN-ID", value_parser = attempt::run_id, conflicts_with = "execute")]
    resume: Option<String>,
    /// Recheck and show only unresolved, pending or stale providers from --resume.
    #[arg(long, requires_all = ["resume", "auth"])]
    only_blocked: bool,
    /// Ignore historical provider results and recheck the complete resumed scope.
    #[arg(long, requires_all = ["resume", "auth"], conflicts_with = "only_blocked")]
    refresh: bool,
}
pub(crate) fn name(s: Service) -> &'static str {
    if s == Service::Asc { "asc" } else { s.slug() }
}
#[derive(Serialize)]
pub(crate) struct Observation {
    pub stage: &'static str,
    pub status: &'static str,
    pub disposition: &'static str,
    pub reason: Option<String>,
    pub next_action: Option<String>,
    pub artifacts: Vec<String>,
    pub evidence: Value,
    pub actions: Vec<Change>,
    pub observed_at: u64,
    pub freshness: &'static str,
    pub failure_category: Option<&'static str>,
    pub later_checks: &'static [&'static str],
    /// Checks a later workflow step consumes. Present only on PENDING or
    /// BLOCKED rows; never an action and never PASS evidence.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deferred: Vec<Deferred>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reconciled_actions: Vec<String>,
}
impl Observation {
    fn new(s: Service, execute: bool) -> Self {
        Self {
            stage: name(s),
            status: "NOT_TESTED",
            disposition: if execute { "executed" } else { "planned" },
            reason: None,
            next_action: None,
            artifacts: vec![],
            actions: vec![],
            evidence: Value::Null,
            observed_at: operation::now(),
            freshness: "current_configuration",
            failure_category: None,
            later_checks: providers::later_checks(s),
            deferred: vec![],
            reconciled_actions: vec![],
        }
    }
    fn historical(&mut self, saved: &Saved, stale: bool) {
        self.observed_at = saved.observed_at;
        self.freshness = if stale { "stale" } else { "historical" };
        self.evidence = json!({"previous_status": saved.status, "previous_failure_category": saved.category,
            "scope": "prior_setup_attempt"});
        self.reason = Some(
            "Prior setup evidence does not verify current access, readiness or runtime behavior."
                .into(),
        );
        self.next_action =
            Some("Use setup --resume RUN-ID --auth --refresh for fresh observations.".into());
    }
    fn fail(&mut self, e: &mut Failed) {
        if let Some(evidence) = e.partial_evidence.take() {
            self.evidence = *evidence;
            self.observed_at = operation::now();
            self.freshness = "fresh_partial";
        } else if self.evidence.is_null() {
            self.freshness = "unavailable";
        }
        self.failure_category = Some(providers::category(e.code));
        self.status = if e.blocked { "BLOCKED" } else { "FAIL" };
        self.reason = Some(e.code.into());
        self.next_action = Some(e.message.clone());
    }
    fn discover(&mut self, found: Discovery) {
        self.status = found.status();
        let deferred = found.deferred_summary();
        self.reason = if !found.blockers.is_empty() {
            Some(found.blockers.join("; "))
        } else if found.changes.is_empty() {
            deferred.clone()
        } else {
            None
        };
        self.next_action = if !found.changes.is_empty() {
            Some("Review the exact setup changes and approve the plan digest.".into())
        } else if !found.blockers.is_empty() {
            self.reason.clone()
        } else {
            deferred.map(|summary| {
                format!(
                    "Not blocking now; the named step consumes these deferred checks: {summary}."
                )
            })
        };
        self.failure_category = if !found.changes.is_empty() {
            Some("approval_required")
        } else if !found.blockers.is_empty() {
            Some("missing_prerequisite")
        } else if !found.deferred.is_empty() {
            Some("later_gate")
        } else {
            None
        };
        self.deferred = found.deferred;
        self.actions = found.changes;
        self.evidence = found.evidence;
        self.observed_at = operation::now();
        self.freshness = "fresh";
    }
}
#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    pub services: Vec<Observation>,
    pub approval_digest: Option<String>,
    pub fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    readiness: Option<readiness::Summary>,
}

pub(crate) fn inspect(p: &AutomationProject, s: Service, d: Deadline) -> Outcome<Discovery> {
    inspect_with(p, s, d, &std::sync::Mutex::default())
}

pub(crate) fn inspect_with(
    p: &AutomationProject,
    s: Service,
    d: Deadline,
    apple: &std::sync::Mutex<providers::apple::ReadContext>,
) -> Outcome<Discovery> {
    d.left()?;
    let lock = || {
        apple.lock().map_err(|_| {
            Failed::new(
                "provider_discovery_failed",
                "The scoped Apple read context is unavailable.",
            )
        })
    };
    match s {
        Service::Asc => providers::apple::inspect(p, d, &mut *lock()?),
        Service::CloudKit => providers::apple::inspect_cloudkit(p, d, &mut *lock()?),
        Service::RevenueCat => providers::revenuecat::inspect(p, d, &mut *lock()?),
        Service::Sentry => providers::sentry::inspect(p, d),
        Service::PostHog => providers::posthog::inspect(p, d),
        Service::Cloudflare if website_not_started(p) => Ok(Discovery {
            deferred: vec![Deferred {
                check: "cloudflare_website",
                reason: "website_not_started",
                consuming_step: "10",
            }],
            evidence: json!({"website":"not_started"}),
            ..Discovery::default()
        }),
        Service::Cloudflare => providers::cloudflare::inspect(p, d),
        Service::OpenAso => Err(Failed::blocked(
            "aso_separate",
            "Use aso for OpenASO research or tracking.",
        )),
    }
}
fn write(
    p: &AutomationProject,
    s: Service,
    c: &Change,
    d: Deadline,
    before_write: impl FnOnce() -> Outcome,
) -> Outcome<Option<String>> {
    d.left()?;
    match s {
        Service::Asc => providers::apple::apply(p, c, d, before_write).map(Some),
        Service::CloudKit => providers::apple::apply_cloudkit(p, c, d, before_write).map(Some),
        Service::RevenueCat => providers::revenuecat::apply(p, c, d, before_write),
        Service::Sentry => providers::sentry::apply(p, c, d, before_write).map(Some),
        Service::PostHog => providers::posthog::apply(p, c, d, before_write).map(Some),
        _ => Err(plan::stale()),
    }
}
pub(crate) fn target(p: &AutomationProject, s: Service) -> String {
    let a = &p.app;
    let (kind, id) = match s {
        Service::Asc | Service::CloudKit => ("asc", a.bundle_id.as_deref()),
        Service::Sentry => ("sentry", p.studio.sentry_org.as_deref()),
        Service::PostHog => ("posthog", a.posthog_org_id.as_deref()),
        Service::RevenueCat => ("revenuecat", a.revenuecat_project_id.as_deref()),
        Service::Cloudflare => ("cloudflare", a.cloudflare_account_id.as_deref()),
        Service::OpenAso => unreachable!(),
    };
    format!("{kind}:{}", id.unwrap_or_default())
}
pub(crate) fn binding_scope(p: &AutomationProject, s: Service) -> Outcome<String> {
    let app = &p.app;
    let binding = &p.integrations[s as usize];
    let base = (p.root.as_path(), name(s), &binding.binding, &binding.id);
    match s {
        Service::Asc => plan::digest(&(base, p.team(), &app.bundle_id, p.asc_id())),
        Service::CloudKit => plan::digest(&(
            base,
            p.team(),
            &app.bundle_id,
            p.asc_id(),
            &app.cloudkit_container_id,
            &p.spec.setup.cloudkit_environment,
        )),
        Service::RevenueCat => plan::digest(&(
            base,
            &app.revenuecat_project_id,
            &app.revenuecat_apple_app_id,
            &app.bundle_id,
            p.team(),
            p.asc_id(),
        )),
        Service::Sentry => plan::digest(&(
            base,
            &p.studio.sentry_org,
            &app.sentry_project_slug,
            &p.spec.setup.sentry_team,
            &app.bundle_id,
        )),
        Service::PostHog => plan::digest(&(
            base,
            &app.posthog_org_id,
            app.posthog_host_override
                .as_ref()
                .or(p.studio.posthog_host.as_ref()),
            &p.spec.setup.posthog_project_name,
        )),
        Service::Cloudflare => plan::digest(&(
            base,
            &app.cloudflare_account_id,
            &app.cloudflare_zone_id,
            &app.cloudflare_worker_name,
            &app.website_url,
        )),
        Service::OpenAso => plan::digest(&base),
    }
}

/// No attached website is declared or discovered yet. A declared but invalid
/// or ambiguous website still fails Cloudflare resolution.
fn website_not_started(p: &AutomationProject) -> bool {
    p.site.is_none() && !p.site_expected
}

fn local(p: &AutomationProject, s: Service, d: Deadline) -> Outcome {
    d.left()?;
    if p.disabled(s) {
        return Err(Failed::blocked(
            "integration_disabled",
            "Reconcile the disabled integration in the app manifest.",
        ));
    }
    match s {
        Service::Asc | Service::CloudKit => providers::apple::local(p, s)?,
        Service::RevenueCat => providers::revenuecat::local(p)?,
        Service::Sentry => providers::sentry::local(p)?,
        Service::PostHog => providers::posthog::local(p)?,
        Service::Cloudflare if website_not_started(p) => {}
        Service::Cloudflare => {
            providers::cloudflare::Target::resolve(p)?;
        }
        Service::OpenAso => unreachable!(),
    }
    Ok(())
}
type Stamp = (u64, u64, u64, i64, i64, i64, i64);

fn source_stamp(root: &Path, path: &Path) -> Outcome<Option<Stamp>> {
    match operation::owned_path(root, path, false) {
        Ok(m) => Ok(Some((
            m.dev(),
            m.ino(),
            m.size(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn source(path: &str) -> Outcome<&Path> {
    let path = Path::new(path);
    if path.as_os_str().is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(Failed::blocked(
            "setup_source_invalid",
            "Use an app-relative regular input without path traversal.",
        ));
    }
    Ok(path)
}

pub(crate) fn fingerprint(p: &AutomationProject, d: Deadline, service: Service) -> Outcome<String> {
    let mut files = Vec::new();
    let input = match service {
        Service::Asc => p.spec.setup.catalog.as_deref(),
        Service::RevenueCat => p.spec.setup.revenuecat_catalog.as_deref(),
        Service::CloudKit => p.spec.setup.cloudkit_schema.as_deref(),
        _ => None,
    };
    for path in [Some("biner.toml"), input].into_iter().flatten() {
        let file = p.root.join(source(path)?);
        operation::owned_path(&p.root, &file, false)?;
        files.push((path, archive_fs::digest_file(&file, d)?));
    }
    // Track secret-bearing or broad source inputs by file identity/revision, not
    // credential material or content-derived credential hashes.
    let mut fileset = vec![
        p.root.join("PROJECT_CONTEXT.yaml"),
        p.root.join("project.yml"),
    ];
    if matches!(
        service,
        Service::Asc | Service::CloudKit | Service::RevenueCat
    ) {
        fileset.push(config::asc_config(&p.root));
    }
    if matches!(
        service,
        Service::RevenueCat | Service::PostHog | Service::Sentry
    ) && let Some(path) = p.spec.setup.sdk_config.as_deref()
    {
        fileset.push(p.root.join(source(path)?));
        let host = BuildHost::system().ok_or_else(|| {
            Failed::blocked(
                "xcode_unavailable",
                "Resolve the selected Release target before reusing SDK evidence.",
            )
        })?;
        // Unresolved Release inputs cannot support reusable PASS; the adapter
        // still runs and reports SDK verification as its own prerequisite.
        if let Ok(selected) = config::resolve_distribution(
            &p.root,
            p.explicit_bundle.as_deref(),
            &host.home,
            false,
            |path| {
                d.left().ok()?;
                host.plist(path)
            },
        ) {
            fileset.push(selected.app_project.join("project.pbxproj"));
        }
    }
    if service == Service::CloudKit {
        let hash = providers::apple::entitlement_hash(p, d)?;
        files.push(("release_entitlements", hash));
    }
    if service == Service::Cloudflare
        && let Some(site) = &p.site
    {
        fileset.push(site.join("cloudflare.config.ts"));
    }
    let revisions: Vec<_> = fileset
        .iter()
        .map(|path| source_stamp(&p.root, path).map(|stamp| (path, stamp)))
        .collect::<Outcome<_>>()?;
    plan::digest(&(
        ADAPTER_REVISION,
        binding_scope(p, service)?,
        &p.spec.setup,
        &p.spec.release,
        &p.explicit_bundle,
        files,
        revisions,
        (
            p.team(),
            &p.studio.sentry_org,
            &p.studio.posthog_host,
            &p.studio.cloudflare_zone,
            &p.studio.domain,
        ),
    ))
}
pub(crate) fn remember(slot: &mut Option<Failed>, error: Failed) {
    if slot.as_ref().is_none_or(|e| e.blocked && !error.blocked) {
        *slot = Some(error)
    }
}
fn check_cancelled() -> Outcome {
    if crate::build_process::cancelled() {
        return Err(Failed::new("cancelled", "Setup was cancelled."));
    }
    Ok(())
}

fn uncertain(error: &Failed) -> bool {
    matches!(
        error.code,
        "timeout"
            | "cancelled"
            | "provider_transport"
            | "provider_http"
            | "asc_operation_unverified"
            | "revenuecat_operation_failed"
            | "sentry_command_failed"
    )
}

fn intent_key(p: &AutomationProject, service: Service, change: &Change) -> Outcome<String> {
    plan::digest(&(target(p, service), &change.kind, &change.target))
}

fn reconcile(
    action: &Change,
    write_result: Outcome<Option<String>>,
    readback: Outcome<Discovery>,
) -> Outcome<Discovery> {
    // A transport failure can hide a committed write. A denial, conflicting
    // receipt or stale preflight cannot be turned into success by another writer.
    let receipt = match write_result {
        Ok(id) => id,
        Err(e) if uncertain(&e) => None,
        Err(e) => return Err(e),
    };
    let fresh = readback.map_err(|_| plan::unresolved())?;
    let id = receipt.as_deref();
    if !verified(action, &fresh, id) {
        return Err(plan::unresolved());
    }
    Ok(fresh)
}

fn verified(action: &Change, fresh: &Discovery, id: Option<&str>) -> bool {
    let matches = match action.kind.as_str() {
        "sentry.project.create" => providers::sentry::observed(action, fresh, id),
        "posthog.project.create" => providers::posthog::observed(action, fresh, id),
        kind if kind.starts_with("revenuecat.") => {
            providers::revenuecat::observed(action, fresh, id)
        }
        _ => providers::apple::observed(action, fresh, id),
    };
    matches
        && !fresh
            .changes
            .iter()
            .any(|c| c.target == action.target && c.kind == action.kind)
}
fn execute(
    host: &BuildHost,
    p: &AutomationProject,
    s: Service,
    d: Deadline,
    observation: &mut Observation,
    fp: &str,
    setup_run: Option<&str>,
) -> Outcome {
    let approved = std::mem::take(&mut observation.actions);
    let selected = p.explicit_bundle.as_deref().unwrap_or(&p.root);
    let count = approved.len();
    for (i, change) in approved.into_iter().enumerate() {
        check_cancelled()?;
        let budget = d.capped(d.left()? / (count - i) as u32);
        let request = budget.capped(budget.left()? * 2 / 3);
        let latest = config::automation(Some(selected), host)?;
        if fingerprint(&latest, request, s)? != fp {
            return Err(plan::stale());
        }
        let key = intent_key(p, s, &change)?;
        let mut pending = None;
        let result = {
            let _phase = crate::profile::phase("setup.approved_write");
            write(&latest, s, &change, request, || {
                if fingerprint(&config::automation(Some(selected), host)?, request, s)? != fp {
                    return Err(plan::stale());
                }
                check_cancelled()?;
                request.left()?;
                pending = Some(plan::intent_for(host, &p.root, &key, &change, setup_run)?);
                Ok(())
            })
        };
        let Some(mut pending) = pending else {
            return result.and_then(|_| Err(plan::unresolved()));
        };
        if let Err(error) = &result
            && !uncertain(error)
        {
            pending.reject()?;
            return result.map(|_| ());
        }
        let persisted = if let Ok(Some(id)) = &result {
            pending.remember_response(id)
        } else {
            Ok(())
        };
        let fresh = {
            let _phase = crate::profile::phase("setup.mandatory_readback");
            reconcile(&change, result, inspect(&latest, s, budget))?
        };
        persisted?;
        if fingerprint(&config::automation(Some(selected), host)?, budget, s)? != fp {
            return Err(plan::stale());
        }
        pending.finish(&fresh.evidence)?;
        observation.discover(fresh);
    }
    let file = plan::dir(host, &p.root, "bindings")?.join(format!("{}.json", name(s)));
    operation::save_receipt(
        &file,
        &json!({"schema_version":2,"root":p.root,"target":target(p,s),"binding_scope":binding_scope(p,s)?,
            "adapter_revision":ADAPTER_REVISION,"fingerprint":fp,"observed_at":observation.observed_at,
            "status":observation.status,"evidence":observation.evidence}),
    )?;
    crate::profile::evidence("setup_binding");
    observation.artifacts.push(crate::build::path_text(&file));
    Ok(())
}
pub(crate) fn perform(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    remote: &plan::Remote,
    filter: Option<&str>,
    r: &mut Report<ResultFields>,
) -> Outcome {
    perform_with(
        host,
        p,
        d,
        remote,
        Selection {
            filter,
            jobs: DEFAULT_JOBS,
            previous: None,
            only_blocked: false,
            refresh: false,
            checkpoint: false,
            readiness: false,
        },
        r,
    )
}

struct Selection<'a> {
    filter: Option<&'a str>,
    jobs: u8,
    previous: Option<&'a Attempt>,
    only_blocked: bool,
    refresh: bool,
    checkpoint: bool,
    readiness: bool,
}

type Approval = (String, Option<String>, Vec<(String, Vec<Change>)>);
type Pending = Vec<(Change, plan::Intent)>;

fn perform_with(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    remote: &plan::Remote,
    selection: Selection<'_>,
    r: &mut Report<ResultFields>,
) -> Outcome {
    let _signals = crate::build_process::Signals::install()?;
    let execute_now = remote.apply.execute;
    let filter = selection.filter;
    if !execute_now {
        r.status = "PLANNED";
    }
    let auth = remote.auth || execute_now;
    let services = SERVICES
        .into_iter()
        .filter(|s| filter.map_or_else(|| p.enabled(*s), |f| f == name(*s)))
        .collect::<Vec<_>>();
    let previous = selection.previous;
    r.result.resumed_from = previous.map(|prior| prior.id.clone());
    let prior_plan = previous.and_then(|prior| prior.write_plan.as_ref());
    r.stage = if execute_now {
        "reconciling"
    } else {
        "PLANNED"
    };
    let mut locks = Vec::new();
    if execute_now || auth && prior_plan.is_some() {
        let keys = services
            .iter()
            .map(|&s| target(p, s))
            .collect::<BTreeSet<_>>();
        for key in keys {
            locks.push(plan::target_lock(host, &p.root, &key)?);
        }
        if services.contains(&Service::Asc)
            && let Some(version) = &p.spec.release.version
            && p.team().is_some()
            && p.app.bundle_id.is_some()
        {
            locks.push(release::version_lock(
                host,
                &p.root,
                &p.asc_id().unwrap_or_default(),
                version,
            )?);
        }
    }
    let mut failure = None;
    let prepare = d.capped((d.left()? / 3).min(Duration::from_secs(45)));
    let mut fingerprints = Vec::with_capacity(services.len());
    {
        let _phase = crate::profile::phase("setup.preflight");
        for (index, &s) in services.iter().enumerate() {
            let mut row = Observation::new(s, execute_now);
            let local_deadline = prepare
                .left()
                .map(|left| prepare.capped(left / (services.len() - index) as u32));
            let mut fp = None;
            let result = local_deadline.and_then(|deadline| {
                check_cancelled()?;
                fp = Some(fingerprint(p, deadline, s)?);
                local(p, s, deadline)
            });
            if let Err(mut e) = result {
                row.fail(&mut e);
                remember(&mut failure, e);
            }
            fingerprints.push((name(s), fp));
            r.result.services.push(row);
        }
    }
    let fp = plan::digest(&fingerprints)?;
    r.result.fingerprint = fp.clone();
    if let Some(prior) = previous
        && (prior.rows.len() != services.len()
            || prior.rows.iter().zip(&services).zip(&fingerprints).any(
                |((saved, &service), (_, fingerprint))| {
                    !saved.valid_scope(service, fingerprint.as_deref())
                },
            ))
    {
        return Err(plan::stale());
    }
    let mut pending: Vec<Pending> = (0..services.len()).map(|_| Vec::new()).collect();
    if auth && let Some(write) = prior_plan {
        let (approved_fingerprint, approved_filter, approved): Approval =
            plan::approved(host, &p.root, "setup", &write.digest)?;
        if approved_fingerprint != fp || approved_filter.as_deref() != filter {
            return Err(plan::stale());
        }
        for (service, changes) in approved {
            let index = services
                .iter()
                .position(|&s| name(s) == service)
                .ok_or_else(plan::stale)?;
            for change in changes {
                let intent = intent_key(p, services[index], &change).and_then(|key| {
                    plan::pending_intent(host, &p.root, &key, &change, &write.writer)
                });
                match intent {
                    Ok(Some(intent)) => pending[index].push((change, intent)),
                    Ok(None) => {}
                    Err(mut e) => {
                        r.result.services[index].fail(&mut e);
                        remember(&mut failure, e);
                    }
                }
            }
        }
    }
    let mut read = Vec::new();
    let mut hidden = BTreeSet::new();
    let now = operation::now();
    for (index, row) in r.result.services.iter_mut().enumerate() {
        if row.status != "NOT_TESTED" {
            continue;
        }
        let historical = previous
            .and_then(|prior| prior.rows.get(index))
            .filter(|saved| {
                fingerprints[index]
                    .1
                    .as_deref()
                    .is_some_and(|fp| saved.matches(services[index], fp))
            });
        let reuse = historical.filter(|saved| {
            !selection.refresh
                && pending[index].is_empty()
                && (!auth || saved.status == "PASS" && saved.eligible(now))
        });
        if let Some(saved) = reuse {
            crate::profile::cache(true);
            row.historical(saved, !saved.eligible(now));
            if selection.only_blocked {
                hidden.insert(index);
            }
        } else if auth {
            if previous.is_some() {
                crate::profile::cache(false);
            }
            read.push(services[index]);
        } else {
            row.reason = Some("Remote state not requested.".into());
            row.next_action = Some(format!("Run setup --service {} --plan --auth.", row.stage));
        }
    }
    let discovery_deadline = if execute_now {
        d.capped(d.left()? / 2)
    } else {
        d
    };
    let apple = std::sync::Mutex::new(providers::apple::ReadContext::default());
    let results = discovery::read(
        &read,
        selection.jobs,
        discovery_deadline,
        discovery::setup_lane,
        |service, deadline| inspect_with(p, service, deadline, &apple),
    )?;
    for (service, result) in read.into_iter().zip(results) {
        let index = services.iter().position(|&s| s == service).unwrap();
        let row = &mut r.result.services[index];
        match result {
            Ok(found) => {
                let mut unresolved = None;
                if !pending[index].is_empty() {
                    let selected = p.explicit_bundle.as_deref().unwrap_or(&p.root);
                    let current = config::automation(Some(selected), host)
                        .and_then(|latest| fingerprint(&latest, d, service));
                    if current.as_ref().ok() != fingerprints[index].1.as_ref() {
                        remember(&mut unresolved, plan::stale());
                    }
                }
                for (change, intent) in pending[index].drain(..) {
                    if unresolved.is_some() {
                        break;
                    }
                    if verified(&change, &found, intent.response_id()) {
                        if let Err(e) = intent.finish(&found.evidence) {
                            remember(&mut unresolved, e);
                        } else {
                            row.reconciled_actions.push(change.kind);
                        }
                    } else {
                        remember(&mut unresolved, plan::unresolved());
                    }
                }
                row.discover(found);
                if let Some(mut e) = unresolved {
                    row.actions.clear();
                    row.fail(&mut e);
                    remember(&mut failure, e);
                }
            }
            Err(mut e) => {
                if !pending[index].is_empty() && e.code != "cancelled" {
                    let mut unresolved = plan::unresolved();
                    unresolved.partial_evidence = e.partial_evidence.take();
                    e = unresolved;
                }
                row.fail(&mut e);
                remember(&mut failure, e);
            }
        }
    }
    let actions = r
        .result
        .services
        .iter()
        .filter(|row| !row.actions.is_empty())
        .map(|row| (row.stage, &row.actions))
        .collect::<Vec<_>>();
    let historical = r
        .result
        .services
        .iter()
        .any(|row| matches!(row.freshness, "historical" | "stale"));
    if !actions.is_empty() && !historical && prior_plan.is_none() {
        let id = plan::authorize(
            host,
            &p.root,
            "setup",
            &(&fp, filter, actions),
            remote.apply.approve.as_deref(),
            execute_now,
        )?;
        r.text.push(format!("Approval SHA-256: {id}"));
        r.result.approval_digest = Some(id);
    } else if execute_now && remote.apply.approve.is_some() {
        return Err(plan::stale());
    }
    let saved = |rows: &[Observation]| {
        rows.iter()
            .zip(&fingerprints)
            .map(|(row, (_, fp))| Saved::new(row, fp.as_deref()))
            .collect()
    };
    let checkpoint = if selection.checkpoint && auth {
        let written_plan = if execute_now {
            r.result.approval_digest.as_deref()
        } else {
            None
        };
        let record = Attempt::create(
            host,
            p,
            filter,
            saved(&r.result.services),
            written_plan,
            prior_plan,
        )?;
        crate::profile::evidence("setup_attempt");
        r.text.push(format!("Setup run: {}", record.id));
        r.result.run_id = Some(record.id.clone());
        Some(record)
    } else {
        None
    };
    for (index, ((&s, row), (_, fp))) in services
        .iter()
        .zip(&mut r.result.services)
        .zip(&fingerprints)
        .enumerate()
    {
        if execute_now && (row.status == "PASS" || !row.actions.is_empty()) {
            let budget = d
                .left()
                .map(|left| d.capped(left / (services.len() - index) as u32));
            let result = budget.and_then(|budget| {
                execute(
                    host,
                    p,
                    s,
                    budget,
                    row,
                    fp.as_deref().ok_or_else(plan::stale)?,
                    checkpoint.as_ref().map(|run| run.id.as_str()),
                )
            });
            if let Err(mut e) = result {
                row.fail(&mut e);
                if e.code == "mutation_unresolved"
                    && let Some(run) = &checkpoint
                {
                    row.next_action = Some(format!(
                        "For this project, use setup --resume {} --auth to reconcile the exact attempted write. Do not replay it.",
                        run.id
                    ));
                }
                remember(&mut failure, e);
            }
        }
        if !execute_now && (historical || prior_plan.is_some()) && !row.actions.is_empty() {
            row.next_action = Some(format!(
                "Generate a fresh setup --service {} --plan --auth before approving writes.",
                row.stage
            ));
        }
        if execute_now && row.status == "BLOCKED" {
            remember(
                &mut failure,
                Failed::blocked(
                    "setup_incomplete",
                    "Reconcile the remaining provider requirements and plan again.",
                ),
            )
        }
        if !hidden.contains(&index) {
            r.text.push(format!(
                "{}: {}. {}",
                row.stage,
                row.status,
                row.next_action.as_deref().unwrap_or_default()
            ));
        }
    }
    if execute_now && let Some(checkpoint) = checkpoint {
        checkpoint.replace(host, saved(&r.result.services))?;
    }
    // Include the entire selected scope, even when --only-blocked hides
    // historical rows from the detailed output.
    if selection.readiness {
        r.result.readiness = Some(readiness::Summary::new(
            &r.result,
            p.explicit_bundle.as_deref().unwrap_or(&p.root),
            auth,
            &selection,
        ));
    }
    let mut index = 0;
    r.result.services.retain(|_| {
        let keep = !hidden.contains(&index);
        index += 1;
        keep
    });
    if let Some(error) = failure
        && (!error.blocked || execute_now || prior_plan.is_some())
    {
        return Err(error);
    }
    if execute_now {
        r.stage = "verified";
        // Deferred checks never block or fail setup, but they are not PASS.
        if r.result.services.iter().any(|row| row.status == "PENDING") {
            r.status = "PENDING";
        }
    }
    Ok(())
}
pub(crate) fn run(args: Args) -> u8 {
    Report::<ResultFields>::perform("setup", &args.common, |r, d| {
        let (host, p) = {
            let _phase = crate::profile::phase("setup.context");
            let host = plan::host()?;
            let p = config::automation(args.common.project.as_deref(), &host)?;
            (host, p)
        };
        r.project_path = Some(crate::build::path_text(&p.root));
        r.result.execution_id = crate::profile::id();
        let previous = args
            .resume
            .as_deref()
            .map(|id| Attempt::load(&host, &p, id))
            .transpose()?;
        if previous.as_ref().is_some_and(|prior| {
            args.service
                .as_ref()
                .is_some_and(|filter| prior.filter.as_ref() != Some(filter))
        }) {
            return Err(plan::stale());
        }
        let filter = previous
            .as_ref()
            .map_or(args.service.as_deref(), |prior| prior.filter.as_deref());
        let _project = (args.remote.apply.execute
            || args.remote.auth
                && previous
                    .as_ref()
                    .is_some_and(|prior| prior.write_plan.is_some()))
        .then(|| plan::lock(&host, &p.root))
        .transpose()?;
        perform_with(
            &host,
            &p,
            d,
            &args.remote,
            Selection {
                filter,
                jobs: args.jobs,
                previous: previous.as_ref(),
                only_blocked: args.only_blocked,
                refresh: args.refresh,
                checkpoint: true,
                readiness: args.readiness,
            },
            r,
        )
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deferred_checks_are_pending_never_pass_and_never_hide_blockers() {
        let later = || Deferred {
            check: "cloudkit_container_access",
            reason: "cloudkit_credentials_missing",
            consuming_step: "09",
        };
        let mut row = Observation::new(Service::CloudKit, false);
        row.discover(Discovery {
            deferred: vec![later()],
            ..Discovery::default()
        });
        assert_eq!(row.status, "PENDING");
        assert_eq!(row.failure_category, Some("later_gate"));
        assert!(row.actions.is_empty());
        assert!(row.reason.as_deref().unwrap().contains("Step 09"));
        assert_eq!(Saved::new(&row, Some("fp")).status, "PENDING");
        let change = Change {
            kind: "enable_icloud".into(),
            target: "REG1".into(),
            before: Value::Null,
            after: Value::Null,
        };
        let mut row = Observation::new(Service::CloudKit, false);
        row.discover(Discovery {
            changes: vec![change],
            deferred: vec![later()],
            ..Discovery::default()
        });
        assert_eq!(row.status, "BLOCKED");
        assert_eq!(row.failure_category, Some("approval_required"));
        assert_eq!(row.deferred, [later()]);
        let mut row = Observation::new(Service::CloudKit, false);
        row.discover(Discovery {
            blockers: vec!["missing".into()],
            deferred: vec![later()],
            ..Discovery::default()
        });
        assert_eq!(
            (row.status, row.reason.as_deref()),
            ("BLOCKED", Some("missing"))
        );
    }

    #[test]
    fn timeout_requires_exact_readback_without_retry() {
        let change = Change {
            kind: "register_bundle".into(),
            target: "com.example.app".into(),
            before: Value::Null,
            after: json!({"team":"TEAM","name":"Example"}),
        };
        let timeout = || Failed::new("timeout", "timeout");
        let found = || Discovery {
            evidence: json!({"team":"TEAM","bundle":"com.example.app","registration_id":"REG1",
                "registration_name_sha256":plan::hash(b"Example")}),
            ..Default::default()
        };
        let mut after = change.clone();
        after.before = json!("wrong");
        assert!(
            reconcile(
                &change,
                Err(timeout()),
                Ok(Discovery {
                    changes: vec![after],
                    ..found()
                })
            )
            .is_err()
        );
        assert!(reconcile(&change, Err(timeout()), Err(timeout())).is_err());
        assert!(reconcile(&change, Err(timeout()), Ok(Discovery::default())).is_err());
        assert!(reconcile(&change, Ok(Some("REG2".into())), Ok(found())).is_err());
        for code in ["provider_access_denied", "stale_plan", "asc_conflict"] {
            let rejected = Failed::blocked(code, "Rejected");
            assert_eq!(
                reconcile(&change, Err(rejected), Ok(found()))
                    .err()
                    .unwrap()
                    .code,
                code
            );
        }
        let verified = reconcile(&change, Err(timeout()), Ok(found())).unwrap();
        assert_eq!(verified.evidence["registration_id"], "REG1");
        let unknown = Change {
            kind: "unknown".into(),
            ..change
        };
        assert!(reconcile(&unknown, Err(timeout()), Ok(found())).is_err());
    }
}
