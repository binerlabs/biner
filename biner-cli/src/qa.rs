use crate::{
    archive::{self, Identity, Platform},
    archive_fs,
    build::{self, BuildHost, Cache},
    config::{self, AutomationProject, BuildSelection, TestSelection},
    lineage::{self, Lineage},
    logs,
    operation::{self, Common, Deadline, Failed, Outcome, Report, Role},
    plan, run,
    runtime::Runtime,
    testing,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

mod audit;
mod progress;
pub(crate) mod settle;
mod visual;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    /// Show live stages, verified batch counts and 30-second heartbeats on stderr.
    #[arg(long)]
    progress: bool,
    /// Resolve the QA contract without building, booting, running tests or creating evidence.
    #[arg(long, conflicts_with = "candidate")]
    plan: bool,
    /// Audit local production inputs without building or creating QA evidence.
    #[arg(long, conflicts_with_all = ["plan", "candidate", "visual_report", "bind_archive"])]
    audit: bool,
    /// Revalidate a private candidate.json from an earlier QA run, without using a simulator.
    #[arg(long, value_name = "PATH")]
    candidate: Option<PathBuf>,
    /// Validate a private comparison of the actual captures against the design exports.
    #[arg(
        long,
        requires = "candidate",
        conflicts_with = "bind_archive",
        value_name = "PATH"
    )]
    visual_report: Option<PathBuf>,
    /// Compare retained simulator captures to approved exports using a project-relative JSON spec.
    /// Writes private review aids only, never a visual report or approval.
    #[arg(long, requires = "candidate", conflicts_with_all = ["visual_report", "bind_archive", "audit"], value_name = "SPEC")]
    visual_diff: Option<PathBuf>,
    /// Limit the visual diagnostic to the named screen; repeat for other screens.
    #[arg(long, requires = "visual_diff", value_name = "ID")]
    screen: Vec<String>,
    /// Bind the reviewed candidate to a matching Biner xcarchive. Does not approve release.
    #[arg(long, requires = "candidate", value_name = "PATH")]
    bind_archive: Option<PathBuf>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    test_plan: Option<String>,
    journey: Vec<String>,
    purchase_mode: Option<Store>,
    purchase: Vec<String>,
    cloudkit_primary: Vec<String>,
    cloudkit_peer: Vec<String>,
    cloudkit_return: Vec<String>,
    optional: Vec<String>,
    screens: Vec<Screen>,
    #[serde(default, skip_serializing)]
    audit: Option<audit::Config>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Store {
    StorekitTesting,
    RevenuecatTestStore,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Screen {
    id: String,
    #[serde(default)]
    launch_args: Vec<String>,
    reference: PathBuf,
    required: bool,
}

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    #[serde(skip)]
    progress: progress::Progress,
    pub candidate: Option<PathBuf>,
    pub blockers: Vec<String>,
    pub fingerprint: String,
    pub built: bool,
    identity: Option<Identity>,
    source_lineage: Option<String>,
    test_plan: Option<String>,
    purchase_required: bool,
    cloudkit_required: bool,
    checks: Vec<Check>,
    logs: Option<logs::Coverage>,
    bound: Option<Bound>,
    #[serde(skip_serializing_if = "Option::is_none")]
    production_audit: Option<audit::ResultFields>,
    #[serde(skip_serializing_if = "Option::is_none")]
    visual_diagnostic: Option<visual::ResultFields>,
}

#[derive(Serialize)]
struct Check {
    stage: String,
    required: bool,
    status: &'static str,
    disposition: &'static str,
    reason: Option<&'static str>,
}

impl ResultFields {
    fn declare(&mut self, stage: impl Into<String>, required: bool) {
        self.checks.push(Check {
            stage: stage.into(),
            required,
            status: "NOT_TESTED",
            disposition: "planned",
            reason: None,
        });
    }
    fn mark(
        &mut self,
        stage: &str,
        status: &'static str,
        disposition: &'static str,
        reason: Option<&'static str>,
    ) {
        if let Some(check) = self.checks.iter_mut().find(|c| c.stage == stage) {
            check.status = status;
            check.disposition = disposition;
            check.reason = reason;
        }
    }
    fn pass(&mut self, stage: &str) {
        self.mark(stage, "PASS", "executed", None);
    }
    fn failed(&mut self, stage: &str, error: &Failed) {
        self.mark(
            stage,
            if error.blocked { "BLOCKED" } else { "FAIL" },
            "executed",
            Some(error.code),
        );
    }
}

pub(crate) fn run(args: Args) -> u8 {
    progress::run(args.progress, |progress| execute(args, progress))
}

fn execute(args: Args, progress: progress::Progress) -> u8 {
    Report::<ResultFields>::perform("qa", &args.common, |report, d| {
        report.result.progress = progress;
        report.result.progress.stage(format_args!("Preflight"));
        if args.audit {
            report.stage = "production_audit";
        }
        let selection = crate::profile::phase("qa_project_selection");
        let host = plan::host()?;
        if args.audit {
            config::check_project_input(args.common.project.as_deref(), &host)?;
        }
        let p = config::automation(args.common.project.as_deref(), &host)?;
        drop(selection);
        if args.audit {
            report
                .result
                .progress
                .stage(format_args!("Production audit"));
            let _phase = crate::profile::phase("qa_production_audit");
            return audit::run(&host, &p, d, report);
        }
        report.project_path = Some(build::path_text(&p.root));
        let _lock = (!args.plan)
            .then(|| plan::lock(&host, &p.root))
            .transpose()?;
        if let (Some(candidate), Some(spec)) = (&args.candidate, &args.visual_diff) {
            report.result.progress.stage(format_args!("Visual diff"));
            visual::run(&host, &p, d, report, candidate, spec, &args.screen)
        } else if let (Some(candidate), Some(archive)) = (&args.candidate, &args.bind_archive) {
            report
                .result
                .progress
                .stage(format_args!("Archive binding"));
            report.result.bound = Some(bind(&host, &p, d, report, candidate, archive)?);
            Ok(())
        } else {
            perform(
                &host,
                &p,
                d,
                report,
                args.plan,
                args.candidate.as_deref(),
                args.visual_report.as_deref(),
            )
        }
    })
}

struct Prepared {
    build: BuildSelection,
    tests: TestSelection,
    lineage: Lineage,
    references: Vec<Option<String>>,
    fingerprint: String,
}

fn stale() -> Failed {
    Failed::blocked(
        "qa_evidence_mismatch",
        "QA inputs, target or private evidence changed. Collect fresh QA for this checkout.",
    )
}
fn plan_missing() -> Failed {
    Failed::blocked(
        "qa_contract_missing",
        "Declare [qa].journey and at least one required [[qa.screens]] design reference in biner.automation.toml.",
    )
}
fn cloud_missing() -> Failed {
    Failed::blocked(
        "cloudkit_qa_unverified",
        "Verify both pinned roles, Debug Development CloudKit entitlements, the bound container, and all three CloudKit case lists.",
    )
}
fn purchase_missing() -> Failed {
    Failed::blocked(
        "purchase_qa_unverified",
        "Declare purchase_mode and separate entitlement activation and restore cases. Record active test-store evidence in XCResult.",
    )
}
fn selected(p: &AutomationProject) -> &Path {
    p.explicit_bundle.as_deref().unwrap_or(&p.root)
}

fn local_file(root: &Path, tail: &Path) -> Outcome<PathBuf> {
    if tail.as_os_str().is_empty()
        || tail
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(Failed::new(
            "unsafe_qa_path",
            "Use a regular project-relative path without traversal or symlinks.",
        ));
    }
    let file = root.join(tail);
    operation::owned_path(root, &file, false).map_err(|_| {
        Failed::blocked(
            "qa_file_missing",
            "Verify that the declared QA file exists inside the project and is owner-controlled.",
        )
    })?;
    Ok(file)
}

fn entitlement(
    host: &BuildHost,
    p: &AutomationProject,
    file: Option<&str>,
    debug: bool,
) -> Outcome<bool> {
    let Some(file) = file else { return Ok(false) };
    let tail = file
        .strip_prefix("$(SRCROOT)/")
        .or_else(|| file.strip_prefix("$(PROJECT_DIR)/"))
        .unwrap_or(file);
    let path = local_file(&p.root, Path::new(tail)).map_err(|_| cloud_missing())?;
    let data = host.plist(&path).ok_or_else(cloud_missing)?;
    cloud_entitlement(p, &data, debug)
}

fn cloud_entitlement(
    p: &AutomationProject,
    data: &serde_json::Value,
    debug: bool,
) -> Outcome<bool> {
    let services = &data["com.apple.developer.icloud-services"];
    let ids = &data["com.apple.developer.icloud-container-identifiers"];
    if services.is_null() && ids.is_null() {
        return Ok(false);
    }
    let container = p
        .app
        .cloudkit_container_id
        .as_deref()
        .ok_or_else(cloud_missing)?;
    let environment = &data["com.apple.developer.icloud-container-environment"];
    if !services
        .as_array()
        .is_some_and(|s| s.iter().any(|s| s == "CloudKit"))
        || !ids
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == container))
        || debug && !environment.is_null() && environment != "Development"
    {
        return Err(cloud_missing());
    }
    Ok(true)
}

impl Config {
    fn missing_purchase(&self, p: &AutomationProject) -> bool {
        self.purchase_mode.is_none()
            || self.purchase.len() < 2
            || self.purchase_mode == Some(Store::RevenuecatTestStore)
                && (p.app.revenuecat_project_id.is_none()
                    || !p.enabled(config::Service::RevenueCat))
    }

    fn missing_cloud(&self) -> bool {
        self.cloudkit_primary.is_empty()
            || self.cloudkit_peer.is_empty()
            || self.cloudkit_return.is_empty()
    }

    fn batches(&self) -> [(&'static str, Vec<&str>); 4] {
        [
            (
                "primary",
                self.journey
                    .iter()
                    .chain(&self.purchase)
                    .chain(&self.cloudkit_primary)
                    .map(String::as_str)
                    .collect(),
            ),
            (
                "cloudkit_peer",
                self.cloudkit_peer.iter().map(String::as_str).collect(),
            ),
            (
                "cloudkit_return",
                self.cloudkit_return.iter().map(String::as_str).collect(),
            ),
            (
                "optional",
                self.optional.iter().map(String::as_str).collect(),
            ),
        ]
    }
}

fn prepare(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    fields: &mut ResultFields,
) -> Outcome<Prepared> {
    let _phase = crate::profile::phase("qa_preflight");
    let q = &p.spec.qa;
    // Report known gates even when there is no native target or journey yet.
    fields.purchase_required = p.enabled(config::Service::RevenueCat)
        || p.app.revenuecat_project_id.is_some()
        || p.app.revenuecat_apple_app_id.is_some()
        || p.spec.setup.catalog.is_some()
        || p.spec.setup.revenuecat_catalog.is_some()
        || [
            &p.app.asc_store_product_ids,
            &p.app.asc_iap_resource_ids,
            &p.app.asc_subscription_group_ids,
            &p.app.revenuecat_product_ids,
            &p.app.revenuecat_entitlement_ids,
            &p.app.revenuecat_offering_ids,
            &p.app.revenuecat_package_ids,
        ]
        .into_iter()
        .any(|v| v.as_ref().is_some_and(|v| !v.is_empty()))
        || q.purchase_mode.is_some()
        || !q.purchase.is_empty();
    fields.cloudkit_required = p.enabled(config::Service::CloudKit)
        || p.app.cloudkit_container_id.is_some()
        || p.spec.setup.enable_icloud
        || p.spec.setup.cloudkit_environment.is_some()
        || p.spec.setup.cloudkit_schema.is_some()
        || !q.cloudkit_primary.is_empty()
        || !q.cloudkit_peer.is_empty()
        || !q.cloudkit_return.is_empty();
    if q.journey.is_empty() || !q.screens.iter().any(|s| s.required) {
        return Err(plan_missing());
    }
    if q.screens.len() > 32 {
        return Err(Failed::new(
            "too_many_screens",
            "Declare at most 32 screens per run.",
        ));
    }
    fn unresolved(why: impl Into<String>) -> Failed {
        Failed::blocked("qa_target_unverified", why)
    }
    let build = config::resolve_simulator(
        &p.root,
        p.explicit_bundle.as_deref(),
        &host.home,
        false,
        |path| host.plist(path),
    )
    .map_err(unresolved)?;
    let release = config::resolve_distribution(
        &p.root,
        p.explicit_bundle.as_deref(),
        &host.home,
        false,
        |path| host.plist(path),
    )
    .map_err(unresolved)?;
    if release.bundle != build.bundle
        || release.app_project != build.app_project
        || release.scheme != build.scheme
        || release.app_target != build.app_target
        || build.bundle_id.as_ref() != Some(&release.bundle_id)
    {
        return Err(unresolved(
            "Reconcile the Debug Run and Release Archive targets and bundle identifiers.",
        ));
    }
    let tests =
        config::resolve_tests(&p.root, &build, |path| host.plist(path)).map_err(unresolved)?;
    fields.test_plan.clone_from(&tests.plan);
    if q.test_plan.is_some() && q.test_plan != tests.plan {
        return Err(unresolved(
            "Select the shared scheme's default test plan in [qa].test_plan.",
        ));
    }
    let (native_purchase, native_cloud) =
        TestSelection::native_gates(&p.root, &build, |path| host.plist(path))
            .map_err(unresolved)?;
    fields.purchase_required |= release.purchase_qa || native_purchase;
    fields.cloudkit_required |= release.cloudkit_qa || native_cloud;
    let debug_cloud = entitlement(host, p, build.entitlements_file.as_deref(), true)?;
    let release_cloud = entitlement(host, p, release.entitlements_file.as_deref(), false)?;
    fields.cloudkit_required |= debug_cloud || release_cloud;
    if fields.purchase_required && q.missing_purchase(p) {
        return Err(purchase_missing());
    }
    if fields.cloudkit_required
        && (!debug_cloud || !release_cloud || build.cloudkit_peer.is_none() || q.missing_cloud())
    {
        return Err(cloud_missing());
    }
    let mut ids = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut total = 0;
    for (_, batch) in q.batches() {
        for id in batch {
            testing::validate_case(&tests, id)?;
            total += id.len();
            if !ids.insert(testing::case_id(id)) || ids.len() > 512 || total > 24 * 1024 {
                return Err(Failed::new(
                    "invalid_qa_cases",
                    "Use distinct case identifiers across phases, up to 512 cases and 24 KiB total.",
                ));
            }
            targets.insert(id.split_once('/').unwrap().0);
        }
    }
    if tests
        .targets
        .keys()
        .any(|name| !targets.contains(name.as_str()))
    {
        return Err(unresolved(
            "Select at least one explicit case for every enabled unit and UI test target.",
        ));
    }
    fields.declare("build", true);
    let mut names = BTreeSet::new();
    let mut references = Vec::with_capacity(q.screens.len());
    for screen in &q.screens {
        if !token(&screen.id)
            || !names.insert(&screen.id)
            || screen.launch_args.len() > 32
            || screen
                .launch_args
                .iter()
                .any(|arg| run::parse_launch_arg(arg).is_err())
        {
            return Err(Failed::new(
                "invalid_qa_screen",
                "Use unique short ASCII screen IDs and up to 32 valid launch arguments per screen.",
            ));
        }
        fields.declare(format!("capture:{}", screen.id), screen.required);
        let reference = match local_file(&p.root, &screen.reference) {
            Ok(file) => {
                if file.metadata()?.len() == 0 {
                    return Err(unresolved("Use nonempty approved design exports."));
                }
                Some(archive_fs::digest_file(&file, d)?)
            }
            Err(e) if !screen.required && e.blocked => None,
            Err(e) => return Err(e),
        };
        references.push(reference);
    }
    fields.declare("logs", true);
    for (phase, ids) in q.batches() {
        if !ids.is_empty() {
            fields.declare(phase, phase != "optional");
        }
    }
    fields.declare("visual", true);
    let _ = lineage::repair_xcode_shared(&p.root);
    let lineage = lineage::fingerprint(&p.root, d)?;
    let fingerprint = plan::digest(&(
        &lineage,
        q,
        &references,
        (
            &build.bundle,
            &build.app_target,
            &build.scheme,
            &build.primary_udid,
            &build.cloudkit_peer,
        ),
        (&release.bundle_id, &release.team),
        &tests.plan,
        &tests.targets,
        fields.purchase_required,
        fields.cloudkit_required,
        &p.app.cloudkit_container_id,
        &p.app.revenuecat_project_id,
        &p.app.asc_store_product_ids,
        &p.app.revenuecat_entitlement_ids,
    ))?;
    fields.fingerprint.clone_from(&fingerprint);
    fields.source_lineage = Some(format!("sha256:{}", lineage.sha256));
    Ok(Prepared {
        build,
        tests,
        lineage,
        references,
        fingerprint,
    })
}

fn token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(crate) fn perform(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    report: &mut Report<ResultFields>,
    planning: bool,
    candidate: Option<&Path>,
    visual: Option<&Path>,
) -> Outcome {
    report.project_path = Some(build::path_text(&p.root));
    report
        .result
        .progress
        .stage(format_args!("Resolving QA plan"));
    let prepared = prepare(host, p, d, &mut report.result);
    if planning {
        if let Err(e) = prepared {
            if !e.blocked {
                return Err(e);
            }
            report.result.blockers.push(e.message);
            let q = &p.spec.qa;
            if report.result.purchase_required
                && e.code != "purchase_qa_unverified"
                && q.missing_purchase(p)
            {
                report.result.blockers.push(purchase_missing().message);
            }
            if report.result.cloudkit_required
                && e.code != "cloudkit_qa_unverified"
                && q.missing_cloud()
            {
                report.result.blockers.push(cloud_missing().message);
            }
            report.text.extend_from_slice(&report.result.blockers);
        }
        report.status = "PLANNED";
        report.stage = "PLANNED";
        report
            .text
            .push("Local plan only. No build, boot, tests, or visual assessment.".into());
        return Ok(());
    }
    let prepared = prepared?;
    let outcome: Outcome = (|| {
        let (path, mut proof) = if let Some(path) = candidate {
            report.stage = "revalidating_candidate";
            report
                .result
                .progress
                .stage(format_args!("Revalidating candidate"));
            reopen(host, p, d, &prepared, path, report)?
        } else {
            let dir = plan::dir(host, &p.root, "qa")?;
            let folder = tempfile::Builder::new()
                .prefix("run-")
                .rand_bytes(20)
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(dir)?
                .keep();
            let proof = collect(host, p, d, report, &prepared, &folder)?;
            let path = folder.join("candidate.json");
            save(&path, &proof)?;
            (path, proof)
        };
        report.result.candidate = Some(path.clone());
        report.artifact("qa_candidate", &path);
        report.stage = "visual";
        report
            .result
            .progress
            .stage(format_args!("Checking visual evidence"));
        let reviewed = review(host, &path, &mut proof, visual);
        if let Err(e) = &reviewed {
            report.result.failed("visual", e);
        }
        reviewed?;
        report.result.mark(
            "visual",
            "PASS",
            if visual.is_some() {
                "executed"
            } else {
                "reused"
            },
            None,
        );
        report.stage = "qa_verified";
        Ok(())
    })();
    if let Err(e) = &outcome {
        for item in &mut report.result.checks {
            if item.disposition == "planned" {
                item.disposition = "skipped";
                item.reason = Some(e.code);
            }
        }
    }
    outcome
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    schema_version: u8,
    run_id: String,
    root: PathBuf,
    target: String,
    scheme: String,
    configuration: String,
    lineage: Lineage,
    fingerprint: String,
    identity: Identity,
    product_sha256: String,
    captures: Vec<Capture>,
    results: Vec<Batch>,
    coverage: logs::Coverage,
    visual_sha256: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Capture {
    id: String,
    required: bool,
    reference_sha256: Option<String>,
    capture: Option<PathBuf>,
    capture_sha256: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    phase: String,
    required: bool,
    status: String,
    cases: Vec<String>,
    xcresult: Option<PathBuf>,
    sha256: Option<String>,
    assertions_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    accessibility: Vec<visual::CaseObservation>,
}

fn save(path: &Path, value: &impl Serialize) -> Outcome {
    if serde_json::to_vec(value).map_err(|_| stale())?.len() > 64 * 1024 {
        return Err(Failed::new(
            "qa_index_too_large",
            "Shorten the selected QA identifiers or paths; evidence indices are limited to 64 KiB.",
        ));
    }
    Ok(operation::save_receipt(path, value)?)
}

fn observed(host: &BuildHost, product: &run::Product, bundle: &str) -> Outcome<Identity> {
    let missing = || {
        Failed::blocked(
            "qa_identity_missing",
            "Set literal bundle, version and build numbers on the Debug product.",
        )
    };
    let info = host
        .plist(&product.path.join("Info.plist"))
        .ok_or_else(missing)?;
    if info["CFBundleIdentifier"] != bundle {
        return Err(stale());
    }
    let number = |key: &str| {
        info[key]
            .as_str()
            .filter(|s| {
                s.len() <= 32
                    && s.split('.').count() <= 3
                    && s.split('.')
                        .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            })
            .map(String::from)
            .ok_or_else(missing)
    };
    Ok(Identity {
        bundle_id: bundle.into(),
        version: number("CFBundleShortVersionString")?,
        build_number: number("CFBundleVersion")?,
        platform: Platform::Ios,
    })
}

fn matches_release(p: &AutomationProject, identity: &Identity) -> bool {
    p.spec
        .release
        .version
        .as_ref()
        .is_none_or(|v| v == &identity.version)
        && p.spec
            .release
            .build_number
            .as_ref()
            .is_none_or(|n| n == &identity.build_number)
}

fn collect(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    report: &mut Report<ResultFields>,
    prepared: &Prepared,
    folder: &Path,
) -> Outcome<Candidate> {
    let _collection = crate::profile::phase("qa_collect");
    report.stage = "build";
    report
        .result
        .progress
        .stage(format_args!("Primary: simulator preflight"));
    let simulator_preflight = crate::profile::phase("qa_simulator_preflight");
    let mut rt = Runtime::resolve(host, Some(selected(p)), Role::Primary, false, report, d)?;
    let build = &prepared.build;
    if rt.root != p.root
        || rt.selected.bundle != build.bundle
        || rt.selected.scheme != build.scheme
        || rt.selected.app_target != build.app_target
        || rt.selected.primary_udid != build.primary_udid
        || rt.selected.cloudkit_peer != build.cloudkit_peer
        || rt.selected.bundle_id != build.bundle_id
    {
        return Err(stale());
    }
    rt.preflight()?;
    let cache = rt.cache()?;
    drop(simulator_preflight);
    let start = operation::now();
    let mut product = None;
    let mut captures = Vec::new();
    let screens = &p.spec.qa.screens;
    for (index, (screen, reference)) in screens.iter().zip(&prepared.references).enumerate() {
        let stage = format!("capture:{}", screen.id);
        let mut record = Capture {
            id: screen.id.clone(),
            required: screen.required,
            reference_sha256: reference.clone(),
            capture: None,
            capture_sha256: None,
        };
        if reference.is_none() {
            report.result.progress.stage(format_args!(
                "Screen {}/{}: skipped (no reference)",
                index + 1,
                screens.len()
            ));
            report
                .result
                .mark(&stage, "SKIPPED", "skipped", Some("reference_missing"));
            captures.push(record);
            continue;
        }
        let action = if product.is_none() {
            "build and launch"
        } else {
            "launch"
        };
        report.result.progress.stage(format_args!(
            "Screen {}/{}: {action}",
            index + 1,
            screens.len()
        ));
        let mut launched = Report::new("run");
        let launch_phase = crate::profile::phase("qa_screen_launch");
        let current = run::launch(
            &rt,
            &cache,
            product.is_some(),
            &screen.launch_args,
            &mut launched,
        )
        .inspect_err(|e| {
            report
                .result
                .failed(if product.is_none() { "build" } else { &stage }, e);
            report.diagnostics = launched.diagnostics;
            report.diagnostics_truncated = launched.diagnostics_truncated;
        })?;
        drop(launch_phase);
        match &product {
            Some(hash) if hash != &current.sha256 => return Err(stale()),
            None => {
                let identity = observed(host, &current, rt.bundle_id()?)?;
                if !matches_release(p, &identity) {
                    return Err(stale());
                }
                report.result.identity = Some(identity);
                report.result.built = true;
                report.result.pass("build");
                product = Some(current.sha256);
            }
            _ => (),
        }
        report.stage = "capture";
        report.result.progress.stage(format_args!(
            "Screen {}/{}: capture",
            index + 1,
            screens.len()
        ));
        let _capture = crate::profile::phase("qa_screen_capture");
        match settle::capture(&rt, d) {
            Ok(path) => {
                record.capture_sha256 = Some(archive_fs::digest_file(&path, d)?);
                report.artifact("device_screenshot", &path);
                record.capture = Some(path);
                report.result.pass(&stage);
            }
            Err(e) => {
                report.result.failed(&stage, &e);
                if screen.required || !matches!(e.code, "capture_failed" | "invalid_screenshot") {
                    return Err(e);
                }
            }
        }
        captures.push(record);
    }
    report.stage = "logs";
    report
        .result
        .progress
        .stage(format_args!("Checking logs and crashes"));
    let mut log = Report::new("logs");
    let minutes = (operation::now().saturating_sub(start) / 60 + 1).min(1440) as u32;
    let collected = {
        let _phase = crate::profile::phase("qa_log_evidence");
        logs::collect(&rt, minutes, 500, Some(start), false, &mut log)
    };
    let coverage = log.result.coverage();
    report.result.logs = Some(log.result.coverage());
    let checked = if coverage.crashes > 0 {
        Err(Failed::new(
            "qa_crash",
            "An attributed app crash was observed during QA. Inspect the private DiagnosticReports.",
        ))
    } else {
        collected
    };
    checked.inspect_err(|e| report.result.failed("logs", e))?;
    report.result.pass("logs");
    let identity = report.result.identity.clone().ok_or_else(stale)?;
    let mut assertions = Assertions {
        p,
        identity: &identity,
        folder,
        first: None,
        second: None,
    };
    let mut results = Vec::new();
    let batches = p.spec.qa.batches();
    let total: usize = batches
        .iter()
        .filter(|(phase, _)| *phase != "optional")
        .map(|(_, ids)| ids.len())
        .sum();
    let mut verified = 0;
    for (phase, ids) in batches {
        if ids.is_empty() {
            continue;
        }
        report.stage = phase;
        let _suite = crate::profile::phase("qa_verified_test_batch");
        let (label, switch) = match phase {
            "cloudkit_peer" => ("CloudKit peer", Some(Role::Peer)),
            "cloudkit_return" => ("CloudKit return", Some(Role::Primary)),
            "optional" => ("Optional", None),
            _ => ("Primary", None),
        };
        let outcome = (|| {
            if let Some(role) = switch {
                report
                    .result
                    .progress
                    .stage(format_args!("{label}: switching simulator"));
                rt.switch_cloudkit(role)?;
            }
            report.result.progress.batch(label, &ids);
            assertions.batch(&rt, &cache, &prepared.tests, phase, &ids, report)
        })();
        match outcome {
            Ok(result) => {
                report.result.pass(phase);
                if result.required {
                    verified += ids.len();
                }
                report.result.progress.stage(format_args!(
                    "{label}: {0}/{0} passed · {verified}/{total} required verified",
                    ids.len()
                ));
                results.push(result);
            }
            Err(e) => {
                report.result.failed(phase, &e);
                let status = if e.blocked { "blocked" } else { "failed" };
                report.result.progress.stage(format_args!(
                    "{label}: {status} ({}) · {verified}/{total} required verified",
                    e.code
                ));
                if phase != "optional"
                    || !matches!(
                        e.code,
                        "tests_failed" | "qa_case_unverified" | "no_passing_tests"
                    )
                {
                    return Err(e);
                }
                results.push(Batch {
                    phase: phase.into(),
                    required: false,
                    status: if e.blocked { "BLOCKED" } else { "FAIL" }.into(),
                    cases: ids.into_iter().map(String::from).collect(),
                    xcresult: None,
                    sha256: None,
                    assertions_sha256: None,
                    accessibility: Vec::new(),
                });
            }
        }
    }
    drop(cache);
    drop(rt);
    report.stage = "source_recheck";
    report
        .result
        .progress
        .stage(format_args!("Rechecking source"));
    let refreshed = config::automation(Some(selected(p)), host)?;
    let after = prepare(host, &refreshed, d, &mut ResultFields::default())?;
    if prepared.fingerprint != after.fingerprint {
        return Err(stale());
    }
    Ok(Candidate {
        schema_version: 1,
        run_id: folder
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(stale)?
            .into(),
        root: p.root.clone(),
        target: build.app_target.clone(),
        scheme: build.scheme.clone(),
        configuration: "Debug".into(),
        lineage: after.lineage,
        fingerprint: after.fingerprint,
        identity,
        product_sha256: product.ok_or_else(stale)?,
        captures,
        results,
        coverage,
        visual_sha256: None,
    })
}

// xcresulttool 0.5.0 `export attachments --schema`. The JSON inside the
// attachment is a Biner contract, not an Apple assertion format.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    test_identifier: String,
    #[serde(rename = "testIdentifierURL")]
    test_identifier_url: Option<String>,
    attachments: Vec<Attachment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attachment {
    exported_file_name: String,
    suggested_human_readable_name: String,
    is_associated_with_failure: bool,
    configuration_name: String,
    device_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assertion {
    schema_version: u8,
    run_id: String,
    phase: String,
    test_id: String,
    identity: Identity,
    observation: Observation,
    #[serde(default)]
    accessibility: Vec<visual::Observation>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Observation {
    Journey {
        property: String,
        expected: String,
        observed: String,
    },
    Purchase {
        store: ActiveStore,
        product_id: String,
        entitlement_id: String,
        action: PurchaseAction,
        before: bool,
        after: bool,
    },
    Cloudkit {
        environment: String,
        account_available: bool,
        container: String,
        record_id: String,
        imported: Option<String>,
        exported: Option<String>,
        deleted: bool,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PurchaseAction {
    Activate,
    Restore,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum ActiveStore {
    StorekitTesting {
        configuration_file: PathBuf,
        configuration_sha256: String,
        session_active: bool,
    },
    RevenuecatTestStore {
        project_id: String,
        test_store_key_active: bool,
        sandbox_transaction: bool,
        sdk_version: String,
    },
}

impl ActiveStore {
    fn verify(
        &self,
        app: &config::App,
        mode: Option<Store>,
        root: &Path,
        d: Deadline,
        product: &str,
    ) -> Outcome {
        match self {
            Self::StorekitTesting {
                configuration_file,
                configuration_sha256,
                session_active: true,
            } if mode == Some(Store::StorekitTesting)
                && configuration_file
                    .extension()
                    .is_some_and(|s| s == "storekit")
                && app
                    .asc_store_product_ids
                    .as_ref()
                    .is_none_or(|ids| ids.iter().any(|id| id == product)) =>
            {
                let path = local_file(root, configuration_file)?;
                d.left()?;
                let mut bytes = Vec::new();
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(path)?
                    .take(4 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > 4 * 1024 * 1024
                    || plan::hash(&bytes) != *configuration_sha256
                    || !storekit_product(&bytes, product)
                {
                    return Err(purchase_missing());
                }
            }
            Self::RevenuecatTestStore {
                project_id,
                test_store_key_active: true,
                sandbox_transaction: true,
                sdk_version,
            } if mode == Some(Store::RevenuecatTestStore)
                && app.revenuecat_project_id.as_ref() == Some(project_id)
                && config::version(sdk_version).is_some_and(|v| v.as_slice() >= &[5, 43][..]) => {}
            _ => return Err(purchase_missing()),
        }
        Ok(())
    }
}

fn storekit_product(bytes: &[u8], product: &str) -> bool {
    #[derive(Deserialize)]
    struct Product {
        #[serde(rename = "productID")]
        id: String,
    }
    #[derive(Deserialize)]
    struct Group {
        subscriptions: Vec<Product>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Catalog {
        products: Vec<Product>,
        non_renewing_subscriptions: Vec<Product>,
        subscription_groups: Vec<Group>,
    }
    let Ok(catalog) = serde_json::from_slice::<Catalog>(bytes) else {
        return false;
    };
    catalog
        .products
        .iter()
        .chain(&catalog.non_renewing_subscriptions)
        .chain(
            catalog
                .subscription_groups
                .iter()
                .flat_map(|g| &g.subscriptions),
        )
        .filter(|p| p.id == product)
        .count()
        == 1
}

fn assertion_missing() -> Failed {
    Failed::blocked(
        "qa_assertion_missing",
        "Attach one retained biner-qa.json observation to each required XCTest case, matching the run, phase, test ID, device and app identity.",
    )
}

fn exported_json<T: DeserializeOwned>(base: &Path, file: &str) -> Outcome<(T, String)> {
    if !run::single_component(file) {
        return Err(assertion_missing());
    }
    let path = base.join(file);
    operation::owned_path(base, &path, false).map_err(|_| assertion_missing())?;
    let mut bytes = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?
        .take(65537)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 65536 {
        return Err(assertion_missing());
    }
    Ok((
        serde_json::from_slice(&bytes).map_err(|_| assertion_missing())?,
        plan::hash(&bytes),
    ))
}

fn attachment<'a>(
    manifest: &'a [Manifest],
    case: &testing::Passed,
    configuration: &str,
    pin: &str,
) -> Outcome<&'a str> {
    let [row] = manifest else {
        return Err(assertion_missing());
    };
    if row.test_identifier != case.identifier || row.test_identifier_url != case.url {
        return Err(assertion_missing());
    }
    let mut matching = row.attachments.iter().filter(|a| {
        a.suggested_human_readable_name == "biner-qa.json"
            || a.suggested_human_readable_name.starts_with("biner-qa_")
                && a.suggested_human_readable_name.ends_with(".json")
    });
    let a = matching.next().ok_or_else(assertion_missing)?;
    if matching.next().is_some()
        || a.is_associated_with_failure
        || !a.device_id.eq_ignore_ascii_case(pin)
        || a.configuration_name != configuration
    {
        return Err(assertion_missing());
    }
    Ok(&a.exported_file_name)
}

fn export(
    rt: &Runtime<'_>,
    folder: &Path,
    result: &Path,
    exact: &testing::Exact,
    id: &str,
) -> Outcome<(Assertion, String)> {
    let case = exact
        .passed
        .get(testing::case_id(id))
        .ok_or_else(assertion_missing)?;
    let identifier = case
        .url
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(assertion_missing)?;
    let dir = tempfile::Builder::new()
        .prefix("export-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(folder)?;
    let mut command = rt.tool("xcresulttool");
    command
        .args([
            "export",
            "attachments",
            "--schema-version",
            "0.5.0",
            "--test-id",
            identifier,
            "--path",
        ])
        .arg(result)
        .arg("--output-path")
        .arg(dir.path());
    let output = operation::capture(command, rt.deadline, 64 * 1024)?;
    if !output.status.success() || output.truncated {
        return Err(assertion_missing());
    }
    let (manifest, _) = exported_json::<Vec<Manifest>>(dir.path(), "manifest.json")?;
    let file = attachment(&manifest, case, &exact.configuration, rt.pin())?;
    exported_json(dir.path(), file)
}

fn useful(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

struct Assertions<'a> {
    p: &'a AutomationProject,
    identity: &'a Identity,
    folder: &'a Path,
    first: Option<String>,
    second: Option<String>,
}

impl Assertions<'_> {
    fn batch(
        &mut self,
        rt: &Runtime<'_>,
        cache: &Cache,
        tests: &TestSelection,
        phase: &str,
        ids: &[&str],
        report: &mut Report<ResultFields>,
    ) -> Outcome<Batch> {
        let run_id = self
            .folder
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(stale)?;
        let mut child = Report::new("test");
        let outcome = testing::execute(
            rt,
            cache,
            tests,
            testing::Selection::Batch { ids, run_id, phase },
            &mut child,
        );
        if let Some(path) = &child.result.result_path {
            report.artifact("xcresult", path);
        }
        outcome?;
        let path = child.result.result_path.ok_or_else(assertion_missing)?;
        let exact = child.result.exact.ok_or_else(assertion_missing)?;
        let required = phase != "optional";
        let mut proofs = Vec::new();
        let mut accessibility = Vec::new();
        let mut activated = BTreeSet::new();
        let mut restored = BTreeSet::new();
        if required {
            for &id in ids {
                let (assertion, digest) = export(rt, self.folder, &path, &exact, id)?;
                if assertion.schema_version != 1
                    || assertion.run_id != run_id
                    || assertion.phase != phase
                    || assertion.test_id != testing::case_id(id)
                    || assertion.identity != *self.identity
                {
                    return Err(assertion_missing());
                }
                let q = &self.p.spec.qa;
                match assertion.observation {
                    Observation::Journey {
                        property,
                        expected,
                        observed,
                    } if q.journey.iter().any(|s| s == id) => {
                        if !useful(&property) || !useful(&expected) || expected != observed {
                            return Err(Failed::new(
                                "journey_mismatch",
                                "The recorded app state did not match the expected journey outcome.",
                            ));
                        }
                    }
                    Observation::Purchase {
                        store,
                        product_id,
                        entitlement_id,
                        action,
                        before,
                        after,
                    } if q.purchase.iter().any(|s| s == id) => {
                        let app = &self.p.app;
                        store.verify(
                            app,
                            q.purchase_mode,
                            &self.p.root,
                            rt.deadline,
                            &product_id,
                        )?;
                        if !useful(&product_id)
                            || !useful(&entitlement_id)
                            || app
                                .revenuecat_entitlement_ids
                                .as_ref()
                                .is_some_and(|ids| !ids.contains(&entitlement_id))
                        {
                            return Err(purchase_missing());
                        }
                        if before || !after {
                            return Err(Failed::new(
                                "entitlement_mismatch",
                                "A purchase or restore did not activate the expected entitlement.",
                            ));
                        }
                        let entry = (plan::digest(&store)?, product_id, entitlement_id);
                        match action {
                            PurchaseAction::Activate => activated.insert(entry),
                            PurchaseAction::Restore => restored.insert(entry),
                        };
                    }
                    Observation::Cloudkit {
                        environment,
                        account_available,
                        container,
                        record_id,
                        imported,
                        exported,
                        deleted,
                    } if phase != "primary" || q.cloudkit_primary.iter().any(|s| s == id) => {
                        if environment != "Development"
                            || !account_available
                            || self.p.app.cloudkit_container_id.as_ref() != Some(&container)
                            || record_id != run_id
                        {
                            return Err(cloud_missing());
                        }
                        convergence(
                            phase,
                            &mut self.first,
                            &mut self.second,
                            imported,
                            exported,
                            deleted,
                        )?;
                    }
                    _ => return Err(assertion_missing()),
                }
                if !assertion.accessibility.is_empty() {
                    let target = id.split_once('/').ok_or_else(assertion_missing)?.0;
                    if phase != "primary"
                        || tests.targets.get(target) != Some(&config::TestKind::Ui)
                        || assertion.accessibility.len() > 8
                        || accessibility.len() >= 32
                        || !visual::observations_valid(&assertion.accessibility, &q.screens)
                    {
                        return Err(assertion_missing());
                    }
                    accessibility.push(visual::CaseObservation {
                        test_id: assertion.test_id,
                        observations: assertion.accessibility,
                    });
                }
                proofs.push(digest);
            }
        }
        if phase == "primary"
            && report.result.purchase_required
            && (activated.is_empty() || activated != restored)
        {
            return Err(purchase_missing());
        }
        let sha256 = archive_fs::digest_tree(&path, rt.deadline)?;
        Ok(Batch {
            phase: phase.into(),
            required,
            status: "PASS".into(),
            cases: ids.iter().map(|s| (*s).into()).collect(),
            xcresult: Some(path),
            sha256: Some(sha256),
            assertions_sha256: required.then(|| plan::digest(&proofs)).transpose()?,
            accessibility,
        })
    }
}

fn convergence(
    phase: &str,
    first: &mut Option<String>,
    second: &mut Option<String>,
    imported: Option<String>,
    exported: Option<String>,
    deleted: bool,
) -> Outcome {
    let value = exported.as_deref().is_some_and(useful);
    match phase {
        "primary"
            if imported.is_none()
                && value
                && !deleted
                && (first.is_none() || *first == exported) =>
        {
            *first = exported
        }
        "cloudkit_peer"
            if first.is_some()
                && imported == *first
                && value
                && exported != *first
                && !deleted
                && (second.is_none() || *second == exported) =>
        {
            *second = exported
        }
        "cloudkit_return"
            if second.is_some() && imported == *second && exported.is_none() && deleted => {}
        _ => {
            return Err(Failed::new(
                "cloudkit_convergence_failed",
                "Expected the primary value on the peer, a distinct return value on primary, then confirmed test-record deletion.",
            ));
        }
    }
    Ok(())
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_candidate(
    host: &BuildHost,
    p: &AutomationProject,
    supplied: &Path,
) -> Outcome<(PathBuf, Candidate)> {
    let root = plan::dir(host, &p.root, "qa")?;
    let path = host.cwd.join(supplied);
    let folder = path.parent().ok_or_else(stale)?;
    if path.file_name().is_none_or(|name| name != "candidate.json")
        || folder.parent() != Some(root.as_path())
        || folder
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| !name.starts_with("run-") || !token(name))
        || path.canonicalize().ok().as_deref() != Some(&path)
        || !operation::owned_path(&root, folder, true).is_ok_and(|meta| meta.mode() & 0o077 == 0)
    {
        return Err(stale());
    }
    let proof: Candidate = operation::read_receipt(&path).map_err(|_| stale())?;
    if proof.schema_version != 1
        || folder.file_name().and_then(|s| s.to_str()) != Some(proof.run_id.as_str())
        || proof.root != p.root
        || proof.configuration != "Debug"
        || !matches_release(p, &proof.identity)
        || !digest(&proof.product_sha256)
        || !digest(&proof.lineage.sha256)
    {
        return Err(stale());
    }
    Ok((path, proof))
}

fn capture_path(cache: &Path, file: &Path) -> Outcome<PathBuf> {
    let parent = file.parent().ok_or_else(stale)?;
    if parent.parent() != Some(cache)
        || parent
            .file_name()
            .and_then(|s| s.to_str())
            .is_none_or(|s| !s.starts_with("screen-"))
        || file.file_name().is_none_or(|s| s != "capture.png")
    {
        return Err(stale());
    }
    match operation::owned_path(cache, file, false) {
        Ok(meta) if meta.mode() & 0o777 == 0o600 => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Failed::blocked(
                "qa_capture_missing",
                "The retained simulator capture is unavailable.",
            ));
        }
        _ => return Err(stale()),
    }
    file.strip_prefix(cache)
        .map(Path::to_path_buf)
        .map_err(|_| stale())
}

fn verified_batch(slot: &Path, batch: &Batch, d: Deadline) -> Outcome {
    let xcresult = batch.xcresult.as_deref().ok_or_else(stale)?;
    if batch.status != "PASS"
        || batch.required && !batch.assertions_sha256.as_deref().is_some_and(digest)
        || xcresult.file_name().is_none_or(|s| s != "tests.xcresult")
        || xcresult.parent().and_then(Path::parent) != Some(slot)
        || operation::owned_path(slot, xcresult, true).is_err()
        || archive_fs::digest_tree(xcresult, d)? != *batch.sha256.as_ref().ok_or_else(stale)?
    {
        return Err(stale());
    }
    Ok(())
}

fn reopen(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    prepared: &Prepared,
    supplied: &Path,
    report: &mut Report<ResultFields>,
) -> Outcome<(PathBuf, Candidate)> {
    let _phase = crate::profile::phase("qa_revalidate_candidate");
    let (path, proof) = read_candidate(host, p, supplied)?;
    let build = &prepared.build;
    if proof.target != build.app_target
        || proof.scheme != build.scheme
        || proof.lineage != prepared.lineage
        || proof.fingerprint != prepared.fingerprint
        || Some(&proof.identity.bundle_id) != build.bundle_id.as_ref()
        || proof.coverage.crashes != 0
        || !matches!(proof.coverage.unified_log.as_str(), "verified" | "partial")
        || proof.captures.len() != p.spec.qa.screens.len()
    {
        return Err(stale());
    }
    let cache = build::private_cache(&host.home, &p.root)?;
    let fields = &mut report.result;
    fields.mark("build", "PASS", "reused", None);
    fields.mark("logs", "PASS", "reused", None);
    fields.logs = Some(proof.coverage.clone());
    fields.identity = Some(proof.identity.clone());
    for ((capture, screen), reference) in proof
        .captures
        .iter()
        .zip(&p.spec.qa.screens)
        .zip(&prepared.references)
    {
        if capture.id != screen.id
            || capture.required != screen.required
            || &capture.reference_sha256 != reference
        {
            return Err(stale());
        }
        let stage = format!("capture:{}", screen.id);
        match (&capture.capture, &capture.capture_sha256) {
            (Some(file), Some(hash)) => {
                capture_path(&cache, file).map_err(|_| stale())?;
                if archive_fs::digest_file(file, d)? != *hash {
                    return Err(stale());
                }
                fields.mark(&stage, "PASS", "reused", None);
            }
            (None, None) if !screen.required => {
                fields.mark(&stage, "SKIPPED", "skipped", Some("no_capture"))
            }
            _ => return Err(stale()),
        }
    }
    let slot = cache
        .join("build-v1")
        .join(build::slot_name(&build::slot_identity(
            &p.root,
            &build.bundle,
            &build.scheme,
        )));
    operation::owned_path(&cache, &slot, true).map_err(|_| stale())?;
    let mut batches = proof.results.iter();
    for (phase, cases) in p.spec.qa.batches() {
        if cases.is_empty() {
            continue;
        }
        let batch = batches.next().ok_or_else(stale)?;
        if batch.phase != phase || batch.required != (phase != "optional") || batch.cases != cases {
            return Err(stale());
        }
        if !batch.required && matches!(batch.status.as_str(), "FAIL" | "BLOCKED") {
            fields.mark(
                phase,
                if batch.status == "FAIL" {
                    "FAIL"
                } else {
                    "BLOCKED"
                },
                "reused",
                Some("optional_case_unverified"),
            );
            continue;
        }
        verified_batch(&slot, batch, d)?;
        fields.mark(phase, "PASS", "reused", None);
    }
    if batches.next().is_some() {
        return Err(stale());
    }
    Ok((path, proof))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    schema_version: u8,
    source_lineage: String,
    screens: Vec<Comparison>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Comparison {
    id: String,
    reference_sha256: String,
    capture_sha256: String,
    status: String,
    evidence: Assessment,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Assessment {
    source: AssessmentSource,
    components: String,
    icons: String,
    typography: String,
    shadows: String,
    motion: String,
    edge_states: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AssessmentSource {
    AuthorizedOmp,
    VisualTest,
}

fn visual_missing() -> Failed {
    Failed::blocked(
        "visual_qa_missing",
        "Compare each critical capture with its approved reference. Pass --candidate and a private --visual-report with matching digests and specific observations.",
    )
}

fn validate_review(lineage: &Lineage, captures: &[Capture], review: &Review) -> Outcome {
    if review.schema_version != 1
        || review.source_lineage != format!("sha256:{}", lineage.sha256)
        || review.screens.len() > captures.len()
    {
        return Err(visual_missing());
    }
    let mut ids = BTreeSet::new();
    for row in &review.screens {
        let capture = captures
            .iter()
            .find(|c| c.id == row.id)
            .ok_or_else(visual_missing)?;
        if !ids.insert(&row.id)
            || capture.reference_sha256.as_ref() != Some(&row.reference_sha256)
            || capture.capture_sha256.as_ref() != Some(&row.capture_sha256)
        {
            return Err(visual_missing());
        }
        if row.status == "FAIL" && capture.required {
            return Err(Failed::new(
                "visual_qa_failed",
                "The visual comparison identified a mismatch on a required screen.",
            ));
        }
        if row.status != "PASS" && (capture.required || row.status != "FAIL") {
            return Err(visual_missing());
        }
        let e = &row.evidence;
        let mut observations = BTreeSet::new();
        for text in [
            &e.components,
            &e.icons,
            &e.typography,
            &e.shadows,
            &e.motion,
            &e.edge_states,
        ] {
            if !useful(text)
                || text.trim().len() < 12
                || !text.chars().any(char::is_alphabetic)
                || !observations.insert(text.trim())
            {
                return Err(visual_missing());
            }
        }
    }
    if captures.iter().any(|c| c.required && !ids.contains(&c.id)) {
        return Err(visual_missing());
    }
    Ok(())
}

fn review(
    host: &BuildHost,
    path: &Path,
    candidate: &mut Candidate,
    supplied: Option<&Path>,
) -> Outcome {
    let _phase = crate::profile::phase("qa_validate_visual_review");
    let local = path.with_file_name("visual.json");
    let input = match supplied {
        Some(external) => host.cwd.join(external),
        None if candidate.visual_sha256.is_some() => local.clone(),
        None => return Err(visual_missing()),
    };
    if input.canonicalize().ok().as_deref() != Some(&input)
        || !input
            .symlink_metadata()
            .is_ok_and(|meta| meta.mode() & 0o777 == 0o600)
    {
        return Err(visual_missing());
    }
    let review: Review = operation::read_receipt(&input).map_err(|_| visual_missing())?;
    validate_review(&candidate.lineage, &candidate.captures, &review)?;
    let hash = plan::digest(&review)?;
    if let Some(prior) = &candidate.visual_sha256 {
        if prior != &hash {
            return Err(stale());
        }
        if input != local {
            let stored: Review = operation::read_receipt(&local).map_err(|_| stale())?;
            if plan::digest(&stored)? != hash {
                return Err(stale());
            }
        }
    } else {
        save(&local, &review)?;
        candidate.visual_sha256 = Some(hash);
        save(path, candidate)?;
    }
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct Bound {
    schema_version: u8,
    identity: Identity,
    archive_sha256: String,
    tested_configuration: &'static str,
    archive_configuration: &'static str,
    pub source_lineage: String,
    pub simulator_tests: String,
    pub visual_qa: String,
    pub purchase_qa: Option<String>,
    pub cloudkit_qa: Option<String>,
}

fn binding(
    candidate: &Candidate,
    identity: &Identity,
    archive_sha256: &str,
    lineage: Option<&Lineage>,
    purchase: bool,
    cloudkit: bool,
) -> Outcome<Bound> {
    if lineage != Some(&candidate.lineage)
        || &candidate.identity != identity
        || candidate.configuration != "Debug"
        || !digest(archive_sha256)
        || !candidate.visual_sha256.as_deref().is_some_and(digest)
    {
        return Err(Failed::blocked(
            "qa_archive_mismatch",
            "Use a reviewed candidate and a fresh Release archive with identical source lineage, bundle, version and build.",
        ));
    }
    let hash = plan::digest(&(candidate, archive_sha256))?;
    Ok(Bound {
        schema_version: 1,
        identity: identity.clone(),
        archive_sha256: archive_sha256.into(),
        tested_configuration: "Debug-iphonesimulator",
        archive_configuration: "Release-iphoneos",
        source_lineage: format!("sha256:{}", candidate.lineage.sha256),
        simulator_tests: format!("qa:{hash}:simulator:Debug-iphonesimulator-to-Release-iphoneos"),
        visual_qa: format!("qa:{hash}:visual"),
        purchase_qa: purchase.then(|| format!("qa:{hash}:purchase")),
        cloudkit_qa: cloudkit.then(|| format!("qa:{hash}:cloudkit")),
    })
}

pub(crate) fn bind(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    report: &mut Report<ResultFields>,
    candidate: &Path,
    archive: &Path,
) -> Outcome<Bound> {
    let _phase = crate::profile::phase("qa_bind_archive");
    report.stage = "bind_qa";
    report.result.checks.clear();
    let prepared = prepare(host, p, d, &mut report.result)?;
    let (path, mut proof) = reopen(host, p, d, &prepared, candidate, report)?;
    review(host, &path, &mut proof, None)?;
    report.result.mark("visual", "PASS", "reused", None);
    let ctx = archive::Context::resolve(host, Some(selected(p)), false, report, d)?;
    if ctx.root != p.root
        || ctx.selected.app_target != proof.target
        || ctx.selected.scheme != proof.scheme
        || ctx.selected.bundle != prepared.build.bundle
        || ctx.selected.app_project != prepared.build.app_project
    {
        return Err(stale());
    }
    let (_, receipt) = archive::reopen(&ctx, archive)?;
    let bound = binding(
        &proof,
        &receipt.identity,
        &receipt.archive_sha256,
        receipt.source_lineage.as_ref(),
        report.result.purchase_required,
        report.result.cloudkit_required,
    )?;
    let out = path.with_file_name("bound-candidate.json");
    save(&out, &bound)?;
    report.result.candidate = Some(path);
    report.artifact("bound_qa_candidate", &out);
    report.text.push("Bound candidate only. Attest the Debug-to-Release configuration difference and exact references separately before release.".into());
    report.stage = "qa_bound";
    Ok(bound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn production_audit_policy_is_excluded_from_candidate_fingerprints() {
        let spec = |tail| {
            plan::Spec::parse(&format!(
                "schema_version = 1\nscope = 'app'\n[qa]\njourney = [\"Example/testLaunch()\"]\n{tail}"
            ))
            .unwrap()
        };
        let baseline = spec("");
        let audited = spec("[qa.audit]\nfiles = [\"Extra.swift\"]\n");
        assert!(audited.qa.audit.is_some());
        assert_eq!(
            plan::digest(&baseline.qa).unwrap(),
            plan::digest(&audited.qa).unwrap(),
        );
    }

    #[test]
    fn refuses_wrong_case_configuration_device_and_duplicate_attachments() {
        let case = testing::Passed {
            identifier: "Suite/testSave()".into(),
            url: Some("test://target/Suite/testSave".into()),
        };
        let rows = json!([{"testIdentifier":case.identifier,"testIdentifierURL":case.url,
            "attachments":[{"suggestedHumanReadableName":"biner-qa.json","exportedFileName":"record.json",
            "deviceId":"pin","isAssociatedWithFailure":false,"configurationName":"Default"}]}]);
        let validates = |rows| {
            let manifest = serde_json::from_value::<Vec<Manifest>>(rows).unwrap();
            attachment(&manifest, &case, "Default", "pin").is_ok()
        };
        assert!(validates(rows.clone()));
        for (key, wrong) in [
            ("configurationName", json!("Other")),
            ("deviceId", json!("other")),
            ("isAssociatedWithFailure", json!(true)),
        ] {
            let mut mutated = rows.clone();
            mutated[0]["attachments"][0][key] = wrong;
            assert!(!validates(mutated));
        }
        let mut duplicate = rows.clone();
        duplicate[0]["attachments"]
            .as_array_mut()
            .unwrap()
            .push(rows[0]["attachments"][0].clone());
        assert!(!validates(duplicate));
        let mut wrong = rows;
        wrong[0]["testIdentifierURL"] = json!("test://other/Suite/testSave");
        assert!(!validates(wrong));
    }

    #[test]
    fn test_store_evidence_requires_the_bound_configuration_and_an_active_session() {
        let dir = tempfile::tempdir().unwrap();
        let app: config::App = toml::from_str("revenuecat_project_id='project'").unwrap();
        let d = Deadline(std::time::Instant::now() + std::time::Duration::from_secs(2));
        let verify =
            |store: &ActiveStore, mode| store.verify(&app, Some(mode), dir.path(), d, "product");
        let path = dir.path().join("QA.storekit");
        let catalog = br#"{"products":[{"productID":"product"}]}"#;
        fs::write(&path, catalog).unwrap();
        let local = ActiveStore::StorekitTesting {
            configuration_file: "QA.storekit".into(),
            configuration_sha256: plan::hash(catalog),
            session_active: true,
        };
        verify(&local, Store::StorekitTesting).unwrap();
        assert!(
            local
                .verify(
                    &app,
                    Some(Store::StorekitTesting),
                    dir.path(),
                    d,
                    "unrelated"
                )
                .is_err()
        );
        assert!(storekit_product(
            br#"{"subscriptionGroups":[{"subscriptions":[{"productID":"annual"}]}]}"#,
            "annual"
        ));
        assert!(storekit_product(
            br#"{"nonRenewingSubscriptions":[{"productID":"season"}]}"#,
            "season"
        ));
        assert!(!storekit_product(
            br#"{"products":[{"productID":"a"},{"productID":"a"}]}"#,
            "a"
        ));
        assert!(!storekit_product(b"not a catalog", "product"));
        fs::write(&path, b"replaced").unwrap();
        assert!(verify(&local, Store::StorekitTesting).is_err());
        for (project, active, sandbox, sdk, valid) in [
            ("project", true, true, "5.43.0", true),
            ("project", false, true, "5.43.0", false),
            ("project", true, false, "5.43.0", false),
            ("other", true, true, "5.43.0", false),
            ("project", true, true, "5.42.0", false),
        ] {
            let store = ActiveStore::RevenuecatTestStore {
                project_id: project.into(),
                test_store_key_active: active,
                sandbox_transaction: sandbox,
                sdk_version: sdk.into(),
            };
            assert_eq!(verify(&store, Store::RevenuecatTestStore).is_ok(), valid);
            assert!(verify(&store, Store::StorekitTesting).is_err());
        }
    }

    #[test]
    fn cloudkit_requires_bidirectional_change_and_removal() {
        let (mut primary, mut peer) = (None, None);
        let mut check = |phase, imported: Option<&str>, exported: Option<&str>, deleted| {
            convergence(
                phase,
                &mut primary,
                &mut peer,
                imported.map(String::from),
                exported.map(String::from),
                deleted,
            )
        };
        check("primary", None, Some("value A"), false).unwrap();
        assert!(check("cloudkit_peer", Some("wrong"), Some("value B"), false).is_err());
        assert!(check("cloudkit_peer", Some("value A"), Some("value A"), false).is_err());
        check("cloudkit_peer", Some("value A"), Some("value B"), false).unwrap();
        assert!(check("cloudkit_return", Some("value A"), None, true).is_err());
        assert!(check("cloudkit_return", Some("value B"), None, false).is_err());
        check("cloudkit_return", Some("value B"), None, true).unwrap();
    }

    #[test]
    fn visual_gate_needs_every_reference_and_actual_comparison() {
        let lineage = Lineage {
            revision: "revision".into(),
            sha256: plan::hash(b"source"),
        };
        let captured = Capture {
            id: "empty".into(),
            required: true,
            reference_sha256: Some(plan::hash(b"design")),
            capture: Some("capture.png".into()),
            capture_sha256: Some(plan::hash(b"observed")),
        };
        let mut report:Review=serde_json::from_value(json!({"schema_version":1,"source_lineage":format!("sha256:{}",lineage.sha256),"screens":[
            {"id":"empty","reference_sha256":captured.reference_sha256,"capture_sha256":captured.capture_sha256,"status":"PASS","evidence":{
                "source":"authorized_omp","components":"Empty-state button matches reference geometry","icons":"Verified the exported circle icon","typography":"Caption and title weights match",
                "shadows":"No shadows specified or visible","motion":"No motion on this static state","edge_states":"Empty list and hidden footer confirmed"}}
        ]})).unwrap();
        let valid =
            |r: &Review| validate_review(&lineage, std::slice::from_ref(&captured), r).is_ok();
        assert!(valid(&report));
        let original = report.screens[0].capture_sha256.clone();
        report.screens[0].capture_sha256 = plan::hash(b"stale");
        assert!(!valid(&report));
        report.screens[0].capture_sha256 = original;
        report.screens[0].evidence.components = "100".into();
        assert!(!valid(&report));
        report.screens.clear();
        assert!(!valid(&report));
    }

    #[test]
    fn archive_proof_cannot_cross_source_or_build_or_replace_attestation() {
        let identity = Identity {
            bundle_id: "example.test".into(),
            version: "1.0".into(),
            build_number: "2".into(),
            platform: Platform::Ios,
        };
        let lineage = Lineage {
            revision: "rev".into(),
            sha256: plan::hash(b"working tree"),
        };
        let candidate = Candidate {
            schema_version: 1,
            run_id: "run-example".into(),
            root: "app".into(),
            target: "App".into(),
            scheme: "App".into(),
            configuration: "Debug".into(),
            lineage: lineage.clone(),
            fingerprint: plan::hash(b"contract"),
            identity: identity.clone(),
            product_sha256: plan::hash(b"app"),
            captures: vec![],
            results: vec![],
            coverage: logs::Coverage {
                entries: 1,
                crashes: 0,
                unified_log: "verified".into(),
                crash_reports: "checked".into(),
            },
            visual_sha256: Some(plan::hash(b"review")),
        };
        let archive = plan::hash(b"archive");
        let check = |id: &Identity, source: Option<&Lineage>| {
            binding(&candidate, id, &archive, source, true, false)
        };
        let bound = check(&identity, Some(&lineage)).unwrap();
        assert!(bound.purchase_qa.is_some() && bound.cloudkit_qa.is_none());
        assert!(
            bound
                .simulator_tests
                .contains("Debug-iphonesimulator-to-Release-iphoneos")
        );
        assert!(
            serde_json::to_value(bound)
                .unwrap()
                .get("approved_release_mode")
                .is_none()
        );
        assert!(check(&identity, None).is_err());
        let mut changed = lineage.clone();
        changed.sha256 = plan::hash(b"edited without changing HEAD");
        assert!(check(&identity, Some(&changed)).is_err());
        let mut other = identity;
        other.build_number = "3".into();
        assert!(check(&other, Some(&lineage)).is_err());
    }
}
