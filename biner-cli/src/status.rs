use crate::{
    archive::Identity,
    aso,
    build::{self, BuildHost},
    config::{self, AutomationProject, Service},
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    plan,
    providers::{self, Deferred, Discovery},
    release_asc::{Asc, BuildState, Cli, Transport, VersionState},
    setup::{self, discovery},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, clap::ValueEnum)]
enum Check {
    /// Verify the declared RevenueCat catalog, not ASC, SDK credentials or purchases.
    RevenuecatCatalog,
    /// Check one App ID's container link with project ASC auth and ASC_WEB_APPLE_ID.
    CloudkitAssociation,
}

impl Check {
    fn label(self) -> &'static str {
        match self {
            Self::RevenuecatCatalog => "revenuecat-catalog",
            Self::CloudkitAssociation => "cloudkit-association",
        }
    }

    fn service(self) -> Service {
        match self {
            Self::RevenuecatCatalog => Service::RevenueCat,
            Self::CloudkitAssociation => Service::CloudKit,
        }
    }
}

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    /// Include scoped fresh provider reads, without reconciliation or writes.
    /// A pinned PostHog project needs project:read, not organization inventory access.
    /// Check CloudKit evidence even when management access is blocked.
    #[arg(long)]
    auth: bool,
    /// Use existing RevenueCat, Sentry, PostHog and Cloudflare sessions, or a specific --check.
    #[arg(long, requires = "auth")]
    cli_session: bool,
    /// Inspect only this integration.
    #[arg(long, value_enum)]
    service: Option<Service>,
    /// Run only this scoped read via --auth --cli-session. A pass is not full setup readiness.
    #[arg(long, value_enum, requires = "cli_session", conflicts_with = "service")]
    check: Option<Check>,
    /// Maximum concurrent independent authenticated read lanes. Use 1 for serial reads.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=3))]
    jobs: u8,
}
#[derive(Default, Serialize)]
struct Fields {
    #[serde(skip_serializing_if = "Option::is_none")]
    check: Option<&'static str>,
    observations: Vec<Observation>,
    last_delivery: Option<Value>,
}
#[derive(Serialize)]
struct Observation {
    service: &'static str,
    origin: &'static str,
    status: &'static str,
    observed_at: Option<u64>,
    freshness: &'static str,
    evidence: Value,
    reason: Option<String>,
    next_action: Option<String>,
    failure_category: Option<&'static str>,
    /// Checks a later workflow step consumes; they keep the row PENDING, never PASS.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deferred: Vec<Deferred>,
}
#[derive(Deserialize)]
struct Binding {
    target: String,
    schema_version: u8,
    root: PathBuf,
    fingerprint: String,
    observed_at: u64,
    status: String,
    binding_scope: Option<String>,
    adapter_revision: Option<u8>,
}
fn historical(base: &Path, p: &AutomationProject, s: Service, fp: &str) -> Option<Observation> {
    let file = base
        .join("bindings")
        .join(format!("{}.json", setup::name(s)));
    operation::owned_path(base, &file, false).ok()?;
    let binding: Binding = operation::read_receipt(&file).ok()?;
    if binding.root != p.root
        || s == Service::OpenAso
        || binding.target != setup::target(p, s)
        || !matches!(binding.status.as_str(), "PASS" | "PENDING" | "BLOCKED")
    {
        return None;
    }
    let age = operation::now().checked_sub(binding.observed_at)?;
    match binding.schema_version {
        1 if binding.fingerprint == fp => {}
        2 if binding.binding_scope.as_deref()
            == Some(setup::binding_scope(p, s).ok()?.as_str()) => {}
        _ => return None,
    }
    let stale = age > setup::EVIDENCE_FRESH_FOR
        || binding.fingerprint != fp
        || binding.schema_version == 2 && binding.adapter_revision != Some(setup::ADAPTER_REVISION);
    Some(Observation {
        service: setup::name(s),
        origin: "local_receipt",
        status: "NOT_TESTED",
        observed_at: Some(binding.observed_at),
        freshness: if stale { "stale" } else { "historical" },
        evidence: json!({"previous_status":binding.status}),
        reason: Some("Historical readiness is not a current provider observation.".into()),
        next_action: Some("Use status --auth to refresh.".into()),
        failure_category: None,
        deferred: vec![],
    })
}
fn build_status(state: BuildState) -> &'static str {
    match state {
        BuildState::Processing => "PROCESSING",
        BuildState::Invalid => "INVALID",
        BuildState::Ready => "VALID",
    }
}
// ASC CLI 7.16.0 internal/itunes/lookup.go App, not the iTunes Search API wire payload.
fn public_match(row: &Value, id: &str, identity: &Identity, country: &str) -> bool {
    row["appId"].as_u64().is_some_and(|n| n.to_string() == id)
        && row["country"]
            .as_str()
            .is_some_and(|cc| cc.eq_ignore_ascii_case(country))
        && row["bundleId"] == identity.bundle_id
        && row["version"] == identity.version
}
fn apple<T: Transport>(asc: &mut Asc<T>, p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let identity = p.identity()?;
    let team = p
        .team()
        .ok_or_else(|| Failed::blocked("team_missing", "Declare the Apple team."))?;
    let country = p
        .studio
        .primary_research_storefront
        .as_deref()
        .unwrap_or("us");
    apple_release(asc, &identity, p.asc_id().as_deref(), team, country, d)
}

fn apple_release<T: Transport>(
    asc: &mut Asc<T>,
    identity: &Identity,
    app_id: Option<&str>,
    team: &str,
    country: &str,
    d: Deadline,
) -> Outcome<Discovery> {
    let app = asc.bind_app(identity, app_id, team, d)?;
    let (version, raw) = asc.version_observation(&app, identity, d)?;
    let build = asc.builds(&app, identity, d)?;
    let (upload, attempts) = asc.observed_upload(&app, identity, build.as_ref(), d)?;
    let attached = version.attached.as_deref().is_some_and(|id| {
        build
            .as_ref()
            .is_some_and(|b| b.id == id && b.state == BuildState::Ready)
    });
    let mut blockers = Vec::new();
    if !attached
        && (version.attached.is_some()
            || matches!(
                version.state,
                VersionState::Submitted
                    | VersionState::InReview
                    | VersionState::Approved
                    | VersionState::Distributing
                    | VersionState::Released
            ))
    {
        blockers.push("The version attachment is not the verified requested build.".into())
    }
    if let Some(id) = upload.as_ref().and_then(|u| u.build_id.as_ref())
        && build.as_ref().is_none_or(|b| &b.id != id)
    {
        blockers.push("Reconcile the upload and exact build relationship.".into())
    }
    let mut public = None;
    let delivery = match version.state {
        VersionState::Released if !blockers.is_empty() => {
            blockers.push("Confirm the exact released version's build relationship before checking public availability.".into());
            "UNKNOWN"
        }
        VersionState::Released => {
            let viewed = asc.parse::<Value>(
                false,
                &[
                    "apps",
                    "public",
                    "view",
                    "--app",
                    &app,
                    "--country",
                    country,
                ],
                d,
            );
            public = Some(
                json!({"origin":"public","country":country,"observed_at":operation::now(),"matches":viewed.as_ref().ok().map(|row|public_match(row,&app,identity,country))}),
            );
            if viewed.is_ok_and(|row| public_match(&row, &app, identity, country)) {
                "PUBLICLY_AVAILABLE"
            } else {
                blockers.push("The selected public storefront did not confirm this exact app, bundle and version.".into());
                "UNKNOWN"
            }
        }
        _ if !blockers.is_empty() => "UNKNOWN",
        VersionState::InReview => "IN_REVIEW",
        VersionState::Approved => "APPROVED",
        VersionState::Submitted => "SUBMITTED",
        VersionState::Distributing => "DISTRIBUTING",
        _ if matches!(
            raw.as_str(),
            "REJECTED" | "METADATA_REJECTED" | "DEVELOPER_REJECTED"
        ) =>
        {
            "REJECTED"
        }
        _ if attached => "ATTACHED",
        _ if build
            .as_ref()
            .is_some_and(|b| b.state == BuildState::Processing)
            || upload
                .as_ref()
                .is_some_and(|u| u.state == BuildState::Processing) =>
        {
            "PROCESSING"
        }
        _ if upload
            .as_ref()
            .is_some_and(|u| u.state == BuildState::Ready)
            || build.as_ref().is_some_and(|b| b.state == BuildState::Ready) =>
        {
            "UPLOADED"
        }
        _ => "UNKNOWN",
    };
    let raw = raw
        .chars()
        .all(|c| c.is_ascii_uppercase() || c == '_')
        .then_some(raw)
        .filter(|v| v.len() <= 64);
    Ok(Discovery {
        blockers,
        evidence: json!({
            "app_id":app, "identity":identity, "version_id":version.id, "version_state":raw,
            "release_mode":version.release, "earliest_release_date":version.earliest_release_date,
            "attached_build":version.attached, "requested_build_attached":attached,
            "build":build.map(|b|json!({"id":b.id,"state":build_status(b.state)})),
            "upload_attempt_count":attempts,
            "upload":upload.map(|u|json!({"id":u.id,"state":build_status(u.state)})),
            "delivery_state":delivery, "storefront":public
        }),
        ..Default::default()
    })
}
pub(crate) fn observe(
    host: &BuildHost,
    p: &AutomationProject,
    s: Service,
    d: Deadline,
    cli_session: bool,
) -> Outcome<Discovery> {
    observe_in(host, p, s, d, cli_session, &std::sync::Mutex::default())
}

fn observe_in(
    host: &BuildHost,
    p: &AutomationProject,
    s: Service,
    d: Deadline,
    cli_session: bool,
    apple_context: &std::sync::Mutex<providers::apple::ReadContext>,
) -> Outcome<Discovery> {
    require_enabled(p, s)?;
    match s {
        Service::Asc => apple(&mut Asc(Cli::verify_root(&p.root, d)?), p, d),
        Service::RevenueCat if cli_session => providers::revenuecat::session_status(p, d),
        Service::Sentry if cli_session => providers::sentry::session_status(p, d),
        Service::PostHog if cli_session => providers::posthog::session_status(p, d),
        Service::Cloudflare if cli_session => {
            let _session = plan::target_lock(host, &p.root, "cloudflare:oauth-cache")?;
            providers::cloudflare::session_status(p, d)
        }
        Service::Cloudflare => providers::cloudflare::status(p, d),
        Service::OpenAso => {
            aso::readiness(host, d)?;
            Ok(Discovery {
                evidence: json!({"server":"openaso","version":"0.7.0","explore_keywords":true}),
                ..Default::default()
            })
        }
        _ => setup::inspect_with(p, s, d, apple_context),
    }
}
fn require_enabled(p: &AutomationProject, s: Service) -> Outcome {
    if p.disabled(s) {
        return Err(Failed::blocked(
            "disabled",
            "The integration is disabled. Reconcile app policy before requesting scoped reads.",
        ));
    }
    Ok(())
}

fn cache(host: &BuildHost, p: &AutomationProject) -> Option<PathBuf> {
    let base = build::existing_cache(&host.home, &p.root).ok()??;
    let project = base
        .join("automation-v1")
        .join(plan::hash(p.root.as_os_str().as_encoded_bytes()));
    operation::owned_path(&base, &project, true).ok()?;
    Some(project)
}
pub(crate) fn run(args: Args) -> u8 {
    Report::<Fields>::perform("status", &args.common, |r, d| {
        let (host, p) = {
            let _phase = crate::profile::phase("status.context");
            let host = plan::host()?;
            let p = config::automation(args.common.project.as_deref(), &host)?;
            (host, p)
        };
        r.project_path = Some(build::path_text(&p.root));
        r.result.check = args.check.map(Check::label);
        let selected = args.check.map(Check::service).or(args.service);
        let base = if args.check.is_none() {
            cache(&host, &p)
        } else {
            None
        };
        let mut failure: Option<Failed> = None;
        if selected.is_none_or(|s| s == Service::Asc)
            && let Some(base) = &base
        {
            r.result.last_delivery = crate::ship::historical(&p, base, d)?;
        }
        let services = Service::ALL
            .into_iter()
            .filter(|s| selected.map_or_else(|| p.enabled(*s), |selected| selected == *s))
            .collect::<Vec<_>>();
        let session = |s| {
            args.cli_session
                && matches!(
                    s,
                    Service::RevenueCat | Service::Sentry | Service::PostHog | Service::Cloudflare
                )
        };
        let apple = std::sync::Mutex::default();
        let observations = if args.auth {
            discovery::read(
                &services,
                args.jobs,
                d,
                |s| {
                    if session(s) {
                        s
                    } else {
                        discovery::setup_lane(s)
                    }
                },
                |s, deadline| match args.check {
                    Some(check) => require_enabled(&p, s).and_then(|()| match check {
                        Check::RevenuecatCatalog => {
                            providers::revenuecat::session_catalog(&p, deadline)
                        }
                        Check::CloudkitAssociation => {
                            let _session =
                                plan::target_lock(&host, &p.root, "asc:private-web-file-session")?;
                            providers::apple::cloudkit_association(&p, deadline)
                        }
                    }),
                    None => observe_in(&host, &p, s, deadline, session(s), &apple),
                },
            )?
        } else {
            Vec::new()
        };
        let mut fresh = observations.into_iter();
        for s in services {
            let mut row = Observation {
                service: setup::name(s),
                origin: "local",
                observed_at: Some(operation::now()),
                freshness: "current_configuration",
                status: "NOT_TESTED",
                evidence: json!({"enabled":p.enabled(s),"binding_declared":p.integrations[s as usize].binding.is_some(),"id_declared":p.integrations[s as usize].id.is_some()}),
                reason: Some("Local declarations do not verify remote state.".into()),
                next_action: Some("Use status --auth for scoped discovery.".into()),
                failure_category: None,
                deferred: vec![],
            };
            if let Some(base) = &base
                && s != Service::OpenAso
                && let Ok(fp) = setup::fingerprint(&p, d, s)
                && let Some(old) = historical(base, &p, s, &fp)
            {
                r.result.observations.push(old)
            }
            if let Some(observation) = fresh.next() {
                row.origin = if session(s) || args.check.is_some() {
                    "cli_session"
                } else if s == Service::OpenAso {
                    "local_mcp"
                } else {
                    "authenticated"
                };
                row.freshness = "fresh";
                row.evidence = Value::Null;
                match observation {
                    Ok(mut observed) => {
                        row.evidence = std::mem::take(&mut observed.evidence);
                        if row.evidence["delivery_state"] == "PROCESSING" {
                            row.failure_category = Some("pending_processing");
                        }
                        row.status = observed.status();
                        match row.status {
                            "BLOCKED" => {
                                row.failure_category = Some(if observed.changes.is_empty() {
                                    "missing_prerequisite"
                                } else {
                                    "approval_required"
                                });
                                failure.get_or_insert_with(||Failed::blocked("provider_not_ready","Inspect the blocked service observations and their suggested actions."));
                            }
                            // Deferred checks are not a blocker and never PASS.
                            "PENDING" if row.failure_category.is_none() => {
                                row.failure_category = Some("later_gate");
                            }
                            _ => {}
                        }
                        let deferred = observed.deferred_summary();
                        row.reason = if !observed.blockers.is_empty() {
                            Some(observed.blockers.join("; "))
                        } else if observed.changes.is_empty() {
                            deferred.clone()
                        } else {
                            None
                        };
                        row.next_action = if !observed.changes.is_empty() {
                            Some("Review setup --plan --auth for the outstanding changes.".into())
                        } else if !observed.blockers.is_empty() {
                            row.reason.clone()
                        } else {
                            deferred.map(|summary| format!("Not blocking now; the named step consumes these deferred checks: {summary}."))
                        };
                        row.deferred = observed.deferred;
                    }
                    Err(mut e) => {
                        row.status = if e.blocked { "BLOCKED" } else { "FAIL" };
                        row.failure_category = Some(providers::category(e.code));
                        if let Some(evidence) = e.partial_evidence.take() {
                            row.evidence = *evidence;
                            row.freshness = "fresh_partial";
                        } else {
                            row.freshness = "unavailable";
                        }
                        row.reason = Some(e.code.into());
                        row.next_action = Some(e.message.clone());
                        setup::remember(&mut failure, e);
                    }
                }
                row.observed_at = Some(operation::now());
            }
            r.text.push(format!(
                "{}: {} ({}) {}",
                r.result.check.unwrap_or(row.service),
                row.status,
                row.origin,
                row.next_action.as_deref().unwrap_or_default()
            ));
            r.result.observations.push(row);
        }
        r.stage = "observed";
        if r.result.observations.iter().any(|o| o.status == "PENDING") {
            r.status = "PENDING";
        }
        failure.map_or(Ok(()), Err)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::release_asc::Response;
    use std::{
        collections::VecDeque,
        ffi::OsStr,
        time::{Duration, Instant},
    };

    #[test]
    fn review_and_public_delivery_require_the_requested_build_attachment() {
        struct Fixture(VecDeque<(&'static str, Value)>);

        impl Transport for Fixture {
            fn call(&mut self, mutate: bool, args: &[&OsStr], _: Deadline) -> Outcome<Response> {
                assert!(!mutate);
                let (command, reply) = self.0.pop_front().expect("unexpected ASC read");
                assert_eq!(args[0], command);
                Ok(Response {
                    code: 0,
                    stdout: serde_json::to_vec(&reply).unwrap(),
                    stderr: vec![],
                })
            }
        }

        let identity = Identity {
            bundle_id: "org.example.app".into(),
            version: "1.2".into(),
            build_number: "2".into(),
            platform: crate::archive::Platform::Ios,
        };
        for (raw, attached, public_country, expected) in [
            ("IN_REVIEW", Some("other"), None, "UNKNOWN"),
            ("PENDING_DEVELOPER_RELEASE", None, None, "UNKNOWN"),
            ("IN_REVIEW", Some("requested"), None, "IN_REVIEW"),
            ("READY_FOR_DISTRIBUTION", Some("other"), None, "UNKNOWN"),
            (
                "READY_FOR_DISTRIBUTION",
                Some("requested"),
                Some("US"),
                "UNKNOWN",
            ),
            (
                "READY_FOR_DISTRIBUTION",
                Some("requested"),
                Some("GB"),
                "PUBLICLY_AVAILABLE",
            ),
        ] {
            let mut asc = Asc(Fixture(VecDeque::from([
                (
                    "apps",
                    json!({"data":[{"type":"apps","id":"123","attributes":{"bundleId":identity.bundle_id}}]}),
                ),
                (
                    "bundle-ids",
                    json!({"data":[{"type":"bundleIds","id":"bundle","attributes":{"identifier":identity.bundle_id,"seedId":"TEAM","platform":"IOS"}}]}),
                ),
                (
                    "versions",
                    json!({"data":[{"type":"appStoreVersions","id":"version","attributes":{"versionString":"1.2","platform":"IOS","appVersionState":raw,"releaseType":"MANUAL"},"relationships":{"app":{"data":{"type":"apps","id":"123"}}}}]}),
                ),
                (
                    "api",
                    json!({"data": attached.map(|id| json!({"type":"builds","id":id}))}),
                ),
                (
                    "builds",
                    json!({"data":[{"type":"builds","id":"requested","attributes":{"version":"2","processingState":"VALID","expired":false}}]}),
                ),
                ("builds", json!({"data":[]})),
            ])));
            if let Some(country) = public_country {
                asc.0.0.push_back(("apps", json!({"appId":123,"version":"1.2","country":country,"bundleId":identity.bundle_id})));
            }
            let observation = apple_release(
                &mut asc,
                &identity,
                Some("123"),
                "TEAM",
                "gb",
                Deadline(Instant::now() + Duration::from_secs(5)),
            )
            .unwrap();
            assert_eq!(observation.evidence["version_state"], raw);
            assert_eq!(observation.evidence["delivery_state"], expected);
            assert_eq!(observation.blockers.is_empty(), expected != "UNKNOWN");
            assert!(asc.0.0.is_empty());
        }
    }

    #[test]
    fn public_availability_requires_exact_storefront_bundle_app_and_version() {
        let identity = Identity {
            bundle_id: "org.example.app".into(),
            version: "1.2".into(),
            build_number: "2".into(),
            platform: crate::archive::Platform::Ios,
        };
        let row = json!({"appId":123,"version":"1.2","country":"GB","bundleId":"org.example.app"});
        assert!(public_match(&row, "123", &identity, "gb"));
        for (k, v) in [
            ("appId", json!(124)),
            ("version", json!("1.1")),
            ("country", json!("US")),
            ("bundleId", json!("org.example.other")),
        ] {
            let mut other = row.clone();
            other[k] = v;
            assert!(!public_match(&other, "123", &identity, "gb"))
        }
    }
}
