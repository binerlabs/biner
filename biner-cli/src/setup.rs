use crate::{
    archive_fs,
    build::BuildHost,
    config::{self, AutomationProject, Service},
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    plan,
    providers::{self, Change, Discovery},
    release,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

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
        }
    }
    fn fail(&mut self, e: &mut Failed) {
        if let Some(evidence) = e.partial_evidence.take() {
            self.evidence = *evidence;
            self.observed_at = operation::now();
        }
        self.status = if e.blocked { "BLOCKED" } else { "FAIL" };
        self.reason = Some(e.code.into());
        self.next_action = Some(e.message.clone());
    }
    fn discover(&mut self, found: Discovery) {
        self.status = if found.changes.is_empty() && found.blockers.is_empty() {
            "PASS"
        } else {
            "BLOCKED"
        };
        self.reason = (!found.blockers.is_empty()).then(|| found.blockers.join("; "));
        self.next_action = if !found.changes.is_empty() {
            Some("Review the exact setup changes and approve the plan digest.".into())
        } else {
            self.reason.clone()
        };
        self.actions = found.changes;
        self.evidence = found.evidence;
        self.observed_at = operation::now();
    }
}
#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    pub services: Vec<Observation>,
    pub approval_digest: Option<String>,
    pub fingerprint: String,
}

pub(crate) fn inspect(p: &AutomationProject, s: Service, d: Deadline) -> Outcome<Discovery> {
    d.left()?;
    match s {
        Service::Asc => providers::apple::inspect(p, d),
        Service::CloudKit => providers::apple::inspect_cloudkit(p, d),
        Service::RevenueCat => providers::revenuecat::inspect(p, d),
        Service::Sentry => providers::sentry::inspect(p, d),
        Service::PostHog => providers::posthog::inspect(p, d),
        Service::Cloudflare => providers::cloudflare::inspect(p, d),
        Service::OpenAso => Err(Failed::blocked(
            "aso_separate",
            "Use aso for OpenASO research or tracking.",
        )),
    }
}
fn write(p: &AutomationProject, s: Service, c: &Change, d: Deadline) -> Outcome<Option<String>> {
    d.left()?;
    match s {
        Service::Asc => providers::apple::apply(p, c, d).map(Some),
        Service::CloudKit => providers::apple::apply_cloudkit(p, c, d).map(Some),
        Service::RevenueCat => providers::revenuecat::apply(p, c, d),
        Service::Sentry => providers::sentry::apply(p, c, d).map(Some),
        Service::PostHog => providers::posthog::apply(p, c, d).map(Some),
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
fn local(p: &AutomationProject, s: Service, d: Deadline) -> Outcome {
    if p.disabled(s) {
        return Err(Failed::blocked(
            "integration_disabled",
            "Reconcile the disabled integration in the app manifest.",
        ));
    }
    match s {
        Service::Asc | Service::CloudKit => providers::apple::local(p, s, d)?,
        Service::RevenueCat => providers::revenuecat::local(p)?,
        Service::Sentry => providers::sentry::local(p)?,
        Service::PostHog => providers::posthog::local(p)?,
        Service::Cloudflare => {
            providers::cloudflare::Target::resolve(p)?;
        }
        Service::OpenAso => unreachable!(),
    }
    Ok(())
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
        let file = p.root.join(path);
        operation::owned_path(&p.root, &file, false)?;
        files.push((path, archive_fs::digest_file(&file, d)?));
    }
    plan::digest(&(
        &p.spec.setup,
        &p.spec.release,
        &p.explicit_bundle,
        files,
        p.team(),
        &p.studio.sentry_org,
        &p.studio.posthog_host,
        &p.studio.cloudflare_zone,
    ))
}
fn remember(slot: &mut Option<Failed>, error: Failed) {
    if slot.as_ref().is_none_or(|e| e.blocked && !error.blocked) {
        *slot = Some(error)
    }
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
        Err(e)
            if matches!(
                e.code,
                "timeout"
                    | "provider_transport"
                    | "provider_http"
                    | "asc_operation_unverified"
                    | "revenuecat_operation_failed"
                    | "sentry_command_failed"
            ) =>
        {
            None
        }
        Err(e) => return Err(e),
    };
    let fresh = readback.map_err(|_| plan::unresolved())?;
    let id = receipt.as_deref();
    let verified = match action.kind.as_str() {
        "sentry.project.create" => providers::sentry::observed(action, &fresh, id),
        "posthog.project.create" => providers::posthog::observed(action, &fresh, id),
        kind if kind.starts_with("revenuecat.") => {
            providers::revenuecat::observed(action, &fresh, id)
        }
        _ => providers::apple::observed(action, &fresh, id),
    };
    if !verified
        || fresh
            .changes
            .iter()
            .any(|c| c.target == action.target && c.kind == action.kind)
    {
        return Err(plan::unresolved());
    }
    Ok(fresh)
}
fn execute(
    host: &BuildHost,
    p: &AutomationProject,
    s: Service,
    d: Deadline,
    observation: &mut Observation,
    fp: &str,
) -> Outcome {
    let approved = std::mem::take(&mut observation.actions);
    let selected = p.explicit_bundle.as_deref().unwrap_or(&p.root);
    for change in approved {
        let latest = config::automation(Some(selected), host)?;
        if fingerprint(&latest, d, s)? != fp || !inspect(&latest, s, d)?.changes.contains(&change) {
            return Err(plan::stale());
        }
        let key = plan::digest(&(target(p, s), &change.kind, &change.target))?;
        let pending = plan::intent(host, &p.root, &key, &change)?;
        let result = write(&latest, s, &change, d);
        let fresh = reconcile(&change, result, inspect(&latest, s, d))?;
        if fingerprint(&config::automation(Some(selected), host)?, d, s)? != fp {
            return Err(plan::stale());
        }
        pending.finish(&fresh.evidence)?;
        observation.discover(fresh);
    }
    let file = plan::dir(host, &p.root, "bindings")?.join(format!("{}.json", name(s)));
    operation::save_receipt(
        &file,
        &json!({"schema_version":1,"root":p.root,"target":target(p,s),"fingerprint":fp,"observed_at":observation.observed_at,"status":observation.status,"evidence":observation.evidence}),
    )?;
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
    let execute_now = remote.apply.execute;
    if !execute_now {
        r.status = "PLANNED";
    }
    let auth = remote.auth || execute_now;
    let services = [
        Service::Asc,
        Service::CloudKit,
        Service::RevenueCat,
        Service::Sentry,
        Service::PostHog,
        Service::Cloudflare,
    ]
    .into_iter()
    .filter(|s| filter.map_or_else(|| p.enabled(*s), |f| f == name(*s)))
    .collect::<Vec<_>>();
    r.stage = if execute_now {
        "reconciling"
    } else {
        "PLANNED"
    };
    let mut locks = Vec::new();
    if execute_now {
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
    let mut fingerprints = Vec::with_capacity(services.len());
    for &s in &services {
        let mut row = Observation::new(s, execute_now);
        let mut fp = None;
        let result = local(p, s, d).and_then(|()| {
            fp = Some(fingerprint(p, d, s)?);
            if auth {
                inspect(p, s, d).map(|v| row.discover(v))
            } else {
                row.reason = Some("Remote state not requested.".into());
                row.next_action = Some(format!("Run setup --service {} --plan --auth.", name(s)));
                Ok(())
            }
        });
        if let Err(mut e) = result {
            row.fail(&mut e);
            remember(&mut failure, e)
        }
        fingerprints.push((name(s), fp));
        r.result.services.push(row);
    }
    let fp = plan::digest(&fingerprints)?;
    r.result.fingerprint = fp.clone();
    let actions = r
        .result
        .services
        .iter()
        .filter(|row| !row.actions.is_empty())
        .map(|row| (row.stage, &row.actions))
        .collect::<Vec<_>>();
    if !actions.is_empty() {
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
    }
    for ((&s, row), (_, fp)) in services
        .iter()
        .zip(&mut r.result.services)
        .zip(&fingerprints)
    {
        if execute_now
            && (row.status == "PASS" || !row.actions.is_empty())
            && let Err(mut e) = execute(host, p, s, d, row, fp.as_deref().ok_or_else(plan::stale)?)
        {
            row.fail(&mut e);
            remember(&mut failure, e)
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
        r.text.push(format!(
            "{}: {}. {}",
            row.stage,
            row.status,
            row.next_action.as_deref().unwrap_or_default()
        ));
    }
    if let Some(error) = failure
        && (!error.blocked || execute_now)
    {
        return Err(error);
    }
    if execute_now {
        r.stage = "verified"
    }
    Ok(())
}
pub(crate) fn run(args: Args) -> u8 {
    Report::<ResultFields>::perform("setup", &args.common, |r, d| {
        let host = plan::host()?;
        let p = config::automation(args.common.project.as_deref(), &host)?;
        r.project_path = Some(crate::build::path_text(&p.root));
        let _project = args
            .remote
            .apply
            .execute
            .then(|| plan::lock(&host, &p.root))
            .transpose()?;
        perform(&host, &p, d, &args.remote, args.service.as_deref(), r)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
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
