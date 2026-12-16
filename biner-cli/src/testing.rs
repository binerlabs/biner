use crate::{
    build, build_process,
    build_report::{BuildReport, Evidence},
    config::{self, TestKind, TestSelection},
    operation::{self, Common, Failed, Outcome, Report, Role},
    record,
    run::{self, inputs},
    runtime::{self, Runtime},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const EVIDENCE: &str = "Xcode did not produce complete test evidence for the selected tests and simulator. Inspect the private result bundle and log.";
const MAX_CASES: usize = 200;
const MAX_FAILURES: usize = 40;
const MAX_SELECTORS: usize = 32;
const MAX_FAILURE_FILES: usize = 8;
const MAX_ATTACHMENTS: usize = 200;
const MANIFEST_LIMIT: usize = 1024 * 1024;

#[path = "testing/affected.rs"]
mod affected;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use affected::run as fixture_affected;

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    #[serde(skip)]
    pub result_path: Option<PathBuf>,
    #[serde(skip)]
    pub exact: Option<Exact>,
    simulator_role: Role,
    kind: TestKind,
    test_plan: Option<String>,
    native_exit_code: Option<i32>,
    counts: Option<Counts>,
    cases: Vec<Case>,
    failures: Vec<TestFailure>,
    app_specific_qa: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    affected: Option<affected::Decision>,
    /// Names (never values) of variables forwarded to the test runner.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    test_env: Vec<String>,
    /// Whether built test products were reused, or why they were rebuilt.
    #[serde(skip_serializing_if = "Option::is_none")]
    build_reuse: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    build_reuse_detail: Option<String>,
    /// `exported`, `none`, or the export error code when a run had failures or `--attachments` was set.
    #[serde(skip_serializing_if = "Option::is_none")]
    attachments_status: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<ExportedAttachment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    video: Option<record::Video>,
}

// xcresulttool 0.5.0 `export attachments --schema`. The JSON inside a QA
// attachment is a Biner contract, not an Apple assertion format.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttachmentManifest {
    pub test_identifier: String,
    #[serde(rename = "testIdentifierURL")]
    pub test_identifier_url: Option<String>,
    pub attachments: Vec<ManifestAttachment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManifestAttachment {
    pub exported_file_name: String,
    pub suggested_human_readable_name: String,
    pub is_associated_with_failure: bool,
    pub configuration_name: String,
    pub device_id: String,
}

/// Proves that the test products in the cache slot were built from the current inputs.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct TestReceipt {
    schema_version: u8,
    proof: inputs::Proof,
    test_plan: Option<String>,
    /// Test targets built by the run that wrote the receipt.
    targets: BTreeSet<String>,
}

/// One non-secret `NAME=VALUE` forwarded to the test process as `TEST_RUNNER_NAME`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TestEnv {
    pub name: String,
    pub value: String,
}

pub(crate) const MAX_TEST_ENV: usize = 8;

pub(crate) fn parse_test_env(raw: &str) -> Result<TestEnv, &'static str> {
    let (name, value) = raw.split_once('=').ok_or("use NAME=VALUE for --test-env")?;
    let mut chars = name.chars();
    if name.len() > 64
        || !chars.next().is_some_and(|c| c.is_ascii_uppercase())
        || !chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(
            "--test-env names use 1–64 characters: an uppercase letter, then A–Z, 0–9 or _",
        );
    }
    if name.starts_with("BINER_") {
        return Err("--test-env cannot set BINER_ variables; they are reserved for biner qa");
    }
    if value.len() > 256 || value.chars().any(char::is_control) {
        return Err("--test-env values must be at most 256 bytes without control characters");
    }
    Ok(TestEnv {
        name: name.to_owned(),
        value: value.to_owned(),
    })
}

fn checked_env(env: &[TestEnv]) -> Outcome<Vec<String>> {
    let mut names = BTreeSet::new();
    if env.len() > MAX_TEST_ENV || !env.iter().all(|e| names.insert(e.name.as_str())) {
        return Err(Failed::new(
            "invalid_test_env",
            "Use at most 8 distinct --test-env names per run.",
        ));
    }
    Ok(names.into_iter().map(str::to_owned).collect())
}

/// Unredacted identifiers are kept private and evaluated before the report's display cap.
#[derive(Default)]
pub(crate) struct Exact {
    required: BTreeSet<String>,
    pub passed: BTreeMap<String, Passed>,
    pub configuration: String,
}

pub(crate) struct Passed {
    pub identifier: String,
    pub url: Option<String>,
}

pub(crate) fn case_id(raw: &str) -> &str {
    raw.strip_suffix("()").unwrap_or(raw)
}

pub(crate) fn validate_case(plan: &TestSelection, id: &str) -> Outcome {
    checked_target(plan, TestKind::All, id)?;
    if case_id(id).split('/').count() != 3
        || case_id(id).ends_with('/')
        || case_id(id).contains(['(', ')', '*', '?', '[', ']'])
    {
        return Err(Failed::new(
            "invalid_test_identifier",
            "Specify a literal Target/Suite/Test method for QA.",
        ));
    }
    Ok(())
}

pub(crate) enum Selection<'a> {
    Standard {
        kind: TestKind,
        only: &'a [String],
        env: &'a [TestEnv],
        record: bool,
        attachments: bool,
    },
    Batch {
        ids: &'a [&'a str],
        run_id: &'a str,
        phase: &'a str,
    },
    Affected {
        kind: TestKind,
        targets: BTreeSet<&'a str>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Counts {
    #[serde(alias = "passedTests")]
    passed: u64,
    #[serde(alias = "failedTests")]
    failed: u64,
    #[serde(alias = "skippedTests")]
    skipped: u64,
    #[serde(alias = "expectedFailures")]
    expected_failures: u64,
}

impl Counts {
    fn empty() -> Self {
        Self {
            passed: 0,
            failed: 0,
            skipped: 0,
            expected_failures: 0,
        }
    }

    fn total(self) -> Option<u64> {
        self.passed
            .checked_add(self.failed)?
            .checked_add(self.skipped)?
            .checked_add(self.expected_failures)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    result: String,
    total_test_count: u64,
    #[serde(flatten)]
    counts: Counts,
    devices_and_configurations: Vec<RunDevice>,
    test_failures: Vec<FailureSummary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunDevice {
    device: Device,
    test_plan_configuration: Option<Configuration>,
    #[serde(flatten)]
    counts: Option<Counts>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Configuration {
    configuration_id: String,
    configuration_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    device_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FailureSummary {
    target_name: String,
    test_identifier_string: String,
    failure_text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tree {
    #[serde(default)]
    test_plan_configurations: Vec<Configuration>,
    devices: Vec<Device>,
    test_nodes: Vec<Node>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    node_type: String,
    name: String,
    node_identifier: Option<String>,
    #[serde(rename = "nodeIdentifierURL")]
    node_identifier_url: Option<String>,
    result: Option<String>,
    source_location: Option<Source>,
    #[serde(default)]
    children: Vec<Node>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    file_path: String,
    line_number: u64,
}

#[derive(Serialize)]
struct Case {
    identifier: String,
    result: String,
}

#[derive(Serialize)]
struct TestFailure {
    identifier: String,
    message: String,
    source: Option<Source>,
    attachments: Vec<String>,
    #[serde(skip)]
    url: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachment_files: Vec<AttachmentFile>,
}

/// One exported failure attachment, such as a screenshot or UI hierarchy.
#[derive(Serialize)]
struct AttachmentFile {
    name: String,
    path: String,
}

/// One exported XCTest attachment; `preview` is a ≤960 px PNG to view (null: not a decodable PNG/JPEG).
#[derive(Serialize)]
struct ExportedAttachment {
    test: String,
    name: String,
    path: String,
    failure: bool,
    preview: Option<String>,
}

/// Development-only switches for standard (non-QA) selections.
#[derive(Clone, Copy)]
pub(crate) struct Options<'a> {
    pub env: &'a [TestEnv],
    pub record: bool,
    pub attachments: bool,
}

pub(crate) fn run(
    common: Common,
    role: Role,
    kind: TestKind,
    only: &[String],
    affected: bool,
    options: Options<'_>,
) -> u8 {
    Report::<ResultFields>::perform("test", &common, |report, deadline| {
        report.result.simulator_role = role;
        report.result.kind = kind;
        report.result.app_specific_qa = Some("NOT_TESTED");
        let host = runtime::system_host()?;
        let rt = Runtime::resolve(
            &host,
            common.project.as_deref(),
            role,
            true,
            report,
            deadline,
        )?;
        let plan = config::resolve_tests(&rt.root, &rt.selected, |p| host.plist(p))
            .map_err(|reason| Failed::blocked("test_action_unverified", reason))?;
        let cache = rt.cache()?;
        if affected {
            affected::run(&rt, &cache, &plan, kind, common.project.as_deref(), report)
        } else {
            execute(
                &rt,
                &cache,
                &plan,
                Selection::Standard {
                    kind,
                    only,
                    env: options.env,
                    record: options.record,
                    attachments: options.attachments,
                },
                report,
            )
        }
    })
}

pub(crate) fn execute(
    rt: &Runtime<'_>,
    cache: &build::Cache,
    plan: &TestSelection,
    selection: Selection<'_>,
    report: &mut Report<ResultFields>,
) -> Outcome {
    let mut env: &[TestEnv] = &[];
    let mut record = false;
    let mut attachments = false;
    let (targets, only, filter_targets, batch) = match selection {
        Selection::Standard {
            kind,
            only,
            env: extra,
            record: recorded,
            attachments: all,
        } => {
            report.result.test_env = checked_env(extra)?;
            env = extra;
            record = recorded;
            attachments = all;
            (
                selected_targets(plan, kind, only)?,
                only,
                kind != TestKind::All,
                None,
            )
        }
        Selection::Affected { kind, targets } => {
            if targets.is_empty() || !targets.is_subset(&selected_targets(plan, kind, &[])?) {
                return Err(evidence_error());
            }
            (targets, &[][..], true, None)
        }
        Selection::Batch { ids, run_id, phase } => {
            let mut exact = Exact::default();
            let mut targets = BTreeSet::new();
            for id in ids {
                validate_case(plan, id)?;
                if !exact.required.insert(case_id(id).into()) {
                    return Err(evidence_error());
                }
                targets.insert(id.split_once('/').unwrap().0);
            }
            if targets.is_empty() {
                return Err(evidence_error());
            }
            report.result.exact = Some(exact);
            (targets, &[][..], false, Some((ids, run_id, phase)))
        }
    };
    report.result.simulator_role = rt.role;
    report.result.test_plan = plan.plan.clone();
    rt.preflight()?;
    report.stage = "simulator_ready";
    rt.ready()?;
    // QA batches always build so their evidence semantics stay unchanged.
    let guard = match batch {
        Some(_) => None,
        None => match inputs::Guard::start(rt) {
            Ok((guard, _)) => Some(guard),
            Err(e) if run::interrupted(&e) => return Err(e),
            Err(e) => {
                report.result.build_reuse = Some(e.code);
                report.result.build_reuse_detail = Some(e.message);
                None
            }
        },
    };
    let old = guard
        .as_ref()
        .and_then(|_| operation::read_receipt::<TestReceipt>(&cache.test_receipt()).ok());
    let warm = match (&guard, &old) {
        (Some(guard), Some(old)) => {
            if old.schema_version != 1 || old.proof != guard.proof() || old.test_plan != plan.plan {
                report.result.build_reuse = Some("inputs_changed");
                false
            } else if !targets.iter().all(|t| old.targets.contains(*t)) {
                report.result.build_reuse = Some("selection_not_built");
                false
            } else {
                true
            }
        }
        (Some(_), None) => {
            report.result.build_reuse = Some("no_test_receipt");
            false
        }
        _ => false,
    };
    cache.invalidate_receipts()?;
    let attempt = |action: &str, report: &mut Report<ResultFields>| {
        native_tests(
            rt,
            cache,
            plan,
            NativeSelection {
                targets: &targets,
                only,
                filter_targets,
                env,
                batch,
            },
            action,
            report,
        )
    };
    let recorder = if record {
        Some(record::Recorder::start(rt)?)
    } else {
        None
    };
    let (mut native, mut result_path, mut has_results) = attempt(
        if warm {
            "test-without-building"
        } else {
            "test"
        },
        report,
    )?;
    if warm && !has_results && native.failure.is_none() {
        // The reused products were unusable; rebuild once with the same selection.
        report.result.build_reuse = Some("reuse_failed_rebuilt");
        (native, result_path, has_results) = attempt("test", report)?;
    } else if warm {
        report.result.build_reuse = Some("reused_current");
    }
    let mut video_error = None;
    if let Some(recorder) = recorder {
        match recorder.finish(rt) {
            Ok((path, video)) => {
                report.artifact("device_video", &path);
                report.result.video = Some(video);
            }
            Err(e) => video_error = Some(e),
        }
    }
    if let Some(code) = native.failure {
        return Err((code, "Native testing did not complete safely.".into()).into());
    }
    rt.require_active()?;
    report.stage = "result_verification";
    if has_results {
        let summary: Summary = read_result(rt, &result_path, "summary")?;
        let tree: Tree = read_result(rt, &result_path, "tests")?;
        let mut truncated = false;
        let fields = &mut report.result;
        let verified = verify_results(
            summary,
            tree,
            &targets,
            only,
            rt.pin(),
            fields,
            &mut |raw| rt.clean(raw, &mut truncated),
        );
        report.diagnostics_truncated |=
            truncated || fields.cases.len() == MAX_CASES || fields.failures.len() == MAX_FAILURES;
        if let Some(guard) = &guard
            && report
                .result
                .counts
                .and_then(Counts::total)
                .is_some_and(|t| t > 0)
            && guard.check(rt).is_ok()
        {
            let built = match (&old, report.result.build_reuse) {
                (Some(old), Some("reused_current")) => old.targets.clone(),
                _ => targets.iter().map(|t| (*t).to_owned()).collect(),
            };
            // A missing receipt only costs the next run a rebuild.
            let _ = operation::save_receipt(
                &cache.test_receipt(),
                &TestReceipt {
                    schema_version: 1,
                    proof: guard.proof(),
                    test_plan: plan.plan.clone(),
                    targets: built,
                },
            );
        }
        if guard.is_some() {
            crate::profile::cache(report.result.build_reuse == Some("reused_current"));
        }
        verified?;
        if batch.is_none() && (attachments || report.result.counts.is_some_and(|c| c.failed > 0)) {
            let (name, kind) = if attachments {
                ("attachments", "test_attachments")
            } else {
                ("failure-attachments", "failure_attachments")
            };
            let dir = result_path.with_file_name(name);
            report.result.attachments_status = Some(
                match export_attachments(rt, &result_path, &dir, &mut report.result, attachments) {
                    Ok((status, truncated)) => {
                        report.diagnostics_truncated |= truncated;
                        if status == "exported" {
                            report.artifact(kind, &dir);
                        }
                        status
                    }
                    Err(e) if run::interrupted(&e) => return Err(e),
                    Err(e) => e.code,
                },
            );
        }
    } else if native.status.is_some_and(|status| status.success()) {
        return Err(evidence_error());
    }
    if !native.status.is_some_and(|status| status.success())
        || report.result.counts.is_some_and(|counts| counts.failed > 0)
    {
        return Err(Failed::new(
            "tests_failed",
            "Xcode testing failed. Inspect the private result bundle, build diagnostics or log.",
        ));
    }
    if report.result.counts.is_none_or(|counts| counts.passed == 0) {
        return Err(Failed::blocked(
            "no_passing_tests",
            "No passing test was observed. Skipped or expected-failure-only runs do not verify the suite.",
        ));
    }
    if let Some(e) = video_error {
        return Err(e);
    }
    report.stage = "tests_verified";
    Ok(())
}

fn attachments_unavailable() -> Failed {
    Failed::new(
        "attachments_unavailable",
        "xcresulttool could not export the test attachments; inspect the private result bundle.",
    )
}

/// Exports attachments into a private sibling of the result bundle and maps failure attachments
/// to reported failures by their exact test URL. With `all`, every attachment is exported and
/// listed in `fields.attachments` with a preview; otherwise only failure attachments are exported.
/// Returns the status and whether the listing or its text was truncated.
fn export_attachments(
    rt: &Runtime<'_>,
    result: &Path,
    dir: &Path,
    fields: &mut ResultFields,
    all: bool,
) -> Outcome<(&'static str, bool)> {
    build::directory(dir, 0o077)?;
    let mut command = rt.tool("xcresulttool");
    command.args(["export", "attachments", "--schema-version", "0.5.0"]);
    if !all {
        command.arg("--only-failures");
    }
    command
        .arg("--path")
        .arg(result)
        .arg("--output-path")
        .arg(dir);
    let output = operation::capture(command, rt.deadline, 64 * 1024)?;
    if !output.status.success() || output.truncated {
        return Err(attachments_unavailable());
    }
    let manifest = dir.join("manifest.json");
    operation::owned_path(dir, &manifest, false).map_err(|_| attachments_unavailable())?;
    let mut bytes = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&manifest)?
        .take(MANIFEST_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MANIFEST_LIMIT {
        return Err(attachments_unavailable());
    }
    let rows = serde_json::from_slice::<Vec<AttachmentManifest>>(&bytes)
        .map_err(|_| attachments_unavailable())?;
    let mut truncated = false;
    let mut exported = false;
    for failure in &mut fields.failures {
        let Some(url) = failure.url.as_deref() else {
            continue;
        };
        let mut matching = rows
            .iter()
            .filter(|row| row.test_identifier_url.as_deref() == Some(url));
        let (Some(row), None) = (matching.next(), matching.next()) else {
            continue;
        };
        for attachment in row
            .attachments
            .iter()
            .filter(|a| a.is_associated_with_failure)
            .take(MAX_FAILURE_FILES)
        {
            let name = &attachment.exported_file_name;
            if !run::single_component(name) {
                continue;
            }
            let file = dir.join(name);
            if operation::owned_path(dir, &file, false).is_err() {
                continue;
            }
            failure.attachment_files.push(AttachmentFile {
                name: rt.clean(&attachment.suggested_human_readable_name, &mut truncated),
                path: build::path_text(&file),
            });
            exported = true;
        }
    }
    if all {
        'rows: for row in &rows {
            for attachment in &row.attachments {
                let name = &attachment.exported_file_name;
                if !run::single_component(name) {
                    continue;
                }
                let file = dir.join(name);
                if operation::owned_path(dir, &file, false).is_err() {
                    continue;
                }
                if fields.attachments.len() == MAX_ATTACHMENTS {
                    truncated = true;
                    break 'rows;
                }
                let preview = Path::new(name)
                    .extension()
                    .is_some_and(|ext| {
                        ["png", "jpg", "jpeg"]
                            .iter()
                            .any(|known| ext.eq_ignore_ascii_case(known))
                    })
                    .then(|| crate::preview::write(&file).ok().map(|p| p.path))
                    .flatten();
                fields.attachments.push(ExportedAttachment {
                    test: rt.clean(&row.test_identifier, &mut truncated),
                    name: rt.clean(&attachment.suggested_human_readable_name, &mut truncated),
                    path: build::path_text(&file),
                    failure: attachment.is_associated_with_failure,
                    preview,
                });
            }
        }
        exported |= !fields.attachments.is_empty();
    }
    Ok((if exported { "exported" } else { "none" }, truncated))
}

struct NativeSelection<'a> {
    targets: &'a BTreeSet<&'a str>,
    only: &'a [String],
    filter_targets: bool,
    env: &'a [TestEnv],
    batch: Option<(&'a [&'a str], &'a str, &'a str)>,
}

/// Runs one native `xcodebuild` test action and records its log, diagnostics and result bundle.
fn native_tests(
    rt: &Runtime<'_>,
    cache: &build::Cache,
    plan: &TestSelection,
    selection: NativeSelection<'_>,
    action: &str,
    report: &mut Report<ResultFields>,
) -> Outcome<(build_process::Execution, PathBuf, bool)> {
    let NativeSelection {
        targets,
        only,
        filter_targets,
        env,
        batch,
    } = selection;
    let (log, log_path) = cache.log()?;
    let result_path = log_path.with_file_name("tests.xcresult");
    report.artifact("xcode_test_log", &log_path);
    let mut cmd = rt.project_command();
    cmd.args([
        "-configuration",
        "Debug",
        "-destination",
        &build::destination(rt.pin()),
        "-derivedDataPath",
    ])
    .arg(&cache.derived)
    .args([
        "-parallel-testing-enabled",
        "NO",
        "-maximum-concurrent-test-simulator-destinations",
        "1",
        "-maximum-concurrent-test-device-destinations",
        "1",
        "-resultBundlePath",
    ])
    .arg(&result_path);
    if let Some(name) = &plan.plan {
        cmd.args(["-testPlan", name]);
    }
    for variable in env {
        cmd.env(format!("TEST_RUNNER_{}", variable.name), &variable.value);
    }
    if let Some((ids, run_id, phase)) = batch {
        cmd.env("TEST_RUNNER_BINER_QA_RUN_ID", run_id)
            .env("TEST_RUNNER_BINER_QA_PHASE", phase)
            .args(
                ids.iter()
                    .map(|id| format!("-only-testing:{}", case_id(id))),
            );
    } else if !only.is_empty() {
        for id in only {
            let id = if only.len() > 1 { case_id(id) } else { id };
            cmd.arg(format!("-only-testing:{id}"));
        }
    } else if filter_targets {
        cmd.args(targets.iter().map(|name| format!("-only-testing:{name}")));
    }
    cmd.arg(action);
    report.stage = "testing";
    let mut evidence = Evidence::new(
        &rt.selected.app_target,
        &rt.selected.app_project,
        &cache.derived,
    );
    let native = {
        let _phase = crate::profile::phase("simulator_tests");
        build_process::execute(cmd, rt.deadline.left()?, log, &mut evidence)
    };
    let mut built = BuildReport::new();
    built.record(evidence);
    built.redact_destination(&rt.selected.primary_udid);
    if let Some(peer) = &rt.selected.cloudkit_peer {
        built.redact_destination(peer);
    }
    report.diagnostics = built.diagnostics;
    report.diagnostics_truncated = built.diagnostics_truncated;
    report.logs_truncated = built.log_truncated;
    report.result.native_exit_code = native.status.and_then(|status| status.code());
    let has_results = log_path
        .parent()
        .is_some_and(|base| operation::owned_path(base, &result_path, true).is_ok());
    if has_results {
        report.artifact("xcresult", &result_path);
        report.result.result_path = Some(result_path.clone());
    }
    Ok((native, result_path, has_results))
}

fn evidence_error() -> Failed {
    Failed::new("test_evidence_unverified", EVIDENCE)
}

fn selected_tests_not_found(only: &[String]) -> Failed {
    let mut listed = only.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
    if only.len() > 4 {
        listed.push_str(", …");
    }
    Failed::blocked(
        "selected_tests_not_found",
        format!(
            "Xcode ran no test for the selection ({listed}). Check the identifiers; if the test file is new and the project is generated (for example XcodeGen), regenerate the Xcode project so the file is a member of its test target, then retry."
        ),
    )
}

fn no_matching_tests() -> Failed {
    Failed::blocked(
        "no_matching_tests",
        "No enabled target matches the selected test kind and identifier.",
    )
}

fn checked_target<'a>(plan: &'a TestSelection, kind: TestKind, id: &str) -> Outcome<&'a str> {
    if id.len() > 512
        || id.starts_with('-')
        || id.contains(['@', ':', '\\'])
        || id.chars().any(char::is_control)
        || id
            .split('/')
            .any(|s| s.is_empty() || s.trim() != s || matches!(s, "." | ".."))
    {
        return Err(Failed::new(
            "invalid_test_identifier",
            "Use an exact configured Xcode test identifier: Target[/Suite[/Test]].",
        ));
    }
    plan.targets
        .get_key_value(id.split('/').next().unwrap())
        .filter(|(_, actual)| kind == TestKind::All || **actual == kind)
        .map(|(name, _)| name.as_str())
        .ok_or_else(no_matching_tests)
}

fn selects(selector: &str, id: &str) -> bool {
    case_id(id) == case_id(selector)
        || (selector.split('/').count() < 3
            && id
                .strip_prefix(selector)
                .is_some_and(|s| s.starts_with('/')))
}

fn selected_targets<'a>(
    plan: &'a TestSelection,
    kind: TestKind,
    only: &[String],
) -> Outcome<BTreeSet<&'a str>> {
    let mut targets = BTreeSet::new();
    if only.is_empty() {
        for (name, actual) in &plan.targets {
            if kind == TestKind::All || *actual == kind {
                targets.insert(name.as_str());
            }
        }
        if targets.is_empty() {
            return Err(no_matching_tests());
        }
    }
    if only.len() > MAX_SELECTORS {
        return Err(Failed::new(
            "invalid_test_identifier",
            "Use at most 32 --only selectors per run.",
        ));
    }
    for (i, id) in only.iter().enumerate() {
        if only.len() > 1 {
            let literal = case_id(id);
            let depth = literal.split('/').count();
            if literal.contains(['(', ')', '*', '?', '[', ']'])
                || (literal != id && depth != 3)
                || depth > 3
                || only[..i]
                    .iter()
                    .any(|other| selects(other, id) || selects(id, other))
            {
                return Err(Failed::new(
                    "invalid_test_identifier",
                    "Repeat --only with distinct, non-overlapping literal Target[/Suite[/Test]] selectors.",
                ));
            }
            targets.insert(checked_target(plan, kind, literal)?);
        } else {
            targets.insert(checked_target(plan, kind, id)?);
        }
    }
    Ok(targets)
}

fn read_result<T: serde::de::DeserializeOwned>(
    rt: &Runtime<'_>,
    path: &Path,
    view: &str,
) -> Outcome<T> {
    let mut cmd = rt.tool("xcresulttool");
    cmd.args([
        "get",
        "test-results",
        view,
        "--schema-version",
        "0.5.0",
        "--compact",
        "--path",
    ])
    .arg(path);
    operation::json(
        &operation::capture(cmd, rt.deadline, 8 * 1024 * 1024)?,
        "test_evidence_unverified",
        EVIDENCE,
    )
}

fn verify_results(
    summary: Summary,
    tree: Tree,
    targets: &BTreeSet<&str>,
    only: &[String],
    pin: &str,
    fields: &mut ResultFields,
    clean: &mut impl FnMut(&str) -> String,
) -> Outcome {
    // Xcode reports success when `-only-testing` matches nothing, for example a test
    // file that was never added to a generated project.
    if !only.is_empty() && summary.total_test_count == 0 {
        return Err(selected_tests_not_found(only));
    }
    let correct = |d: &Device| d.device_id.eq_ignore_ascii_case(pin);
    if tree.devices.len() != 1
        || !tree.devices.iter().all(correct)
        || summary.devices_and_configurations.is_empty()
        || !summary
            .devices_and_configurations
            .iter()
            .all(|d| correct(&d.device))
        || summary.counts.total() != Some(summary.total_test_count)
        || !matches!(
            summary.result.as_str(),
            "Passed" | "Failed" | "Skipped" | "Expected Failure"
        )
        || summary.counts.failed == 0 && summary.result == "Failed"
    {
        return Err(evidence_error());
    }
    if let Some(exact) = &mut fields.exact {
        let [device] = summary.devices_and_configurations.as_slice() else {
            return Err(evidence_error());
        };
        let [configuration] = tree.test_plan_configurations.as_slice() else {
            return Err(evidence_error());
        };
        let [root] = tree.test_nodes.as_slice() else {
            return Err(evidence_error());
        };
        if device.counts != Some(summary.counts)
            || device.test_plan_configuration.as_ref() != Some(configuration)
            || configuration.configuration_name.is_empty()
            || root.node_type != "Test Plan"
            || fields
                .test_plan
                .as_deref()
                .is_some_and(|name| name != root.name)
            || root
                .result
                .as_deref()
                .is_some_and(|result| result != summary.result)
        {
            return Err(evidence_error());
        }
        exact
            .configuration
            .clone_from(&configuration.configuration_name);
    }
    let mut walk = TestWalk {
        fields,
        targets,
        only,
        observed: BTreeSet::new(),
        matched: [false; MAX_SELECTORS],
        clean,
        case_counts: Counts::empty(),
    };
    for node in &tree.test_nodes {
        walk.visit(node, None)?;
    }
    let witnessed = walk.case_counts;
    if let Some(exact) = &walk.fields.exact {
        if summary.counts.failed > 0 || witnessed.failed > 0 {
            return Err(Failed::new(
                "tests_failed",
                "A selected QA test failed. Inspect the private XCResult.",
            ));
        }
        if witnessed != summary.counts
            || summary.result != "Passed"
            || exact.passed.len() != exact.required.len()
            || witnessed.total() != Some(exact.required.len() as u64)
        {
            return Err(Failed::blocked(
                "qa_case_unverified",
                "Every selected case must pass exactly once in the matching XCResult.",
            ));
        }
    }
    // Match raw tree identities before redaction, display limits or failure summaries.
    if only.len() > 1
        && (witnessed != summary.counts
            || !walk.matched[..only.len()].iter().all(|m| *m)
            || (witnessed.passed == summary.total_test_count && summary.result != "Passed"))
    {
        return Err(evidence_error());
    }
    if witnessed.total() == Some(0)
        || walk.observed != *targets
        || (summary.counts.passed == 0) != (witnessed.passed == 0)
        || (summary.counts.failed == 0) != (witnessed.failed == 0)
        || (summary.counts.failed == 0 && !summary.test_failures.is_empty())
    {
        return Err(evidence_error());
    }
    for issue in summary.test_failures.into_iter().take(MAX_FAILURES) {
        if !targets.contains(issue.target_name.as_str()) {
            return Err(evidence_error());
        }
        let id = walk.identifier(&issue.target_name, &issue.test_identifier_string)?;
        if !walk.fields.failures.iter().any(|f| f.identifier == id)
            && walk.fields.failures.len() < MAX_FAILURES
        {
            walk.fields.failures.push(TestFailure {
                identifier: id,
                message: (walk.clean)(&issue.failure_text),
                source: None,
                attachments: Vec::new(),
                url: None,
                attachment_files: Vec::new(),
            });
        }
    }
    walk.fields.counts = Some(summary.counts);
    if only.len() > 1 && witnessed.failed == 0 && witnessed.passed != summary.total_test_count {
        return Err(Failed::blocked(
            "test_selection_incomplete",
            "Skipped or expected-failure cases cannot verify a grouped selection. Inspect the case results.",
        ));
    }
    Ok(())
}

struct TestWalk<'a, 'b, F> {
    fields: &'a mut ResultFields,
    targets: &'a BTreeSet<&'b str>,
    only: &'a [String],
    observed: BTreeSet<&'b str>,
    matched: [bool; MAX_SELECTORS],
    clean: &'a mut F,
    case_counts: Counts,
}

impl<F: FnMut(&str) -> String> TestWalk<'_, '_, F> {
    fn identifier(&mut self, target: &str, raw: &str) -> Outcome<String> {
        // XCResult's identifier is relative to the bundle, even when the suite has the same name.
        let id = format!("{target}/{raw}");
        if let [selector] = self.only {
            if id.trim_end_matches("()") != selector.trim_end_matches("()")
                && id
                    .strip_prefix(selector)
                    .is_none_or(|s| !s.starts_with('/'))
            {
                return Err(evidence_error());
            }
        } else if !self.only.is_empty() {
            let index = self
                .only
                .iter()
                .position(|selector| selects(selector, &id))
                .ok_or_else(evidence_error)?;
            self.matched[index] = true;
        }
        Ok((self.clean)(&id))
    }

    fn visit(&mut self, node: &Node, target: Option<&str>) -> Outcome {
        let target = if matches!(
            node.node_type.as_str(),
            "Unit test bundle" | "UI test bundle"
        ) {
            let name = node.node_identifier.as_deref().unwrap_or(&node.name);
            let name = name.strip_suffix(".xctest").unwrap_or(name);
            if !self.targets.contains(name) {
                return Err(evidence_error());
            }
            Some(name)
        } else {
            target
        };
        if node.node_type == "Test Case" {
            let target = target
                .and_then(|name| self.targets.get(name))
                .ok_or_else(evidence_error)?;
            let id = self.identifier(
                target,
                node.node_identifier.as_deref().ok_or_else(evidence_error)?,
            )?;
            let result = node
                .result
                .as_deref()
                .filter(|s| matches!(*s, "Passed" | "Failed" | "Skipped" | "Expected Failure"))
                .ok_or_else(evidence_error)?;
            if let Some(exact) = &mut self.fields.exact {
                let raw = node.node_identifier.as_deref().ok_or_else(evidence_error)?;
                let full = format!("{target}/{}", case_id(raw));
                if !exact.required.contains(&full) || exact.passed.contains_key(&full) {
                    return Err(evidence_error());
                }
                if result == "Passed" {
                    if node.children.iter().any(ambiguous_run) {
                        return Err(evidence_error());
                    }
                    exact.passed.insert(
                        full,
                        Passed {
                            identifier: raw.into(),
                            url: node.node_identifier_url.clone(),
                        },
                    );
                }
            }
            self.observed.insert(target);
            match result {
                "Passed" => self.case_counts.passed += 1,
                "Failed" => self.case_counts.failed += 1,
                "Skipped" => self.case_counts.skipped += 1,
                "Expected Failure" => self.case_counts.expected_failures += 1,
                _ => unreachable!(),
            }
            if self.fields.cases.len() < MAX_CASES {
                self.fields.cases.push(Case {
                    identifier: id.clone(),
                    result: result.into(),
                });
            }
            if result == "Failed" && self.fields.failures.len() < MAX_FAILURES {
                let mut nodes = node.children.iter().collect::<Vec<_>>();
                let mut message = None;
                let mut source = None;
                let mut attachments = Vec::new();
                while let Some(child) = nodes.pop() {
                    nodes.extend(&child.children);
                    if child.node_type == "Failure Message" && message.is_none() {
                        message = Some((self.clean)(&child.name));
                    }
                    if source.is_none()
                        && let Some(location) = &child.source_location
                    {
                        source = Some(Source {
                            file_path: (self.clean)(&location.file_path),
                            line_number: location.line_number,
                        });
                    }
                    if child.node_type == "Attachment"
                        && attachments.len() < 8
                        && let Some(id) = &child.node_identifier
                    {
                        attachments.push((self.clean)(id));
                    }
                }
                if let Some(message) = message {
                    self.fields.failures.push(TestFailure {
                        identifier: id,
                        message,
                        source,
                        attachments,
                        url: node.node_identifier_url.clone(),
                        attachment_files: Vec::new(),
                    });
                }
            }
            return Ok(());
        }
        for child in &node.children {
            self.visit(child, target)?;
        }
        Ok(())
    }
}

fn ambiguous_run(node: &Node) -> bool {
    matches!(
        node.node_type.as_str(),
        "Repetition" | "Arguments" | "Expected Failure" | "Failure Message" | "Skip Message"
    ) || node
        .result
        .as_deref()
        .is_some_and(|status| status != "Passed")
        || node.children.iter().any(ambiguous_run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selectors_never_fall_back_to_an_unselected_suite() {
        let plan = TestSelection {
            plan: None,
            targets: [
                ("Fast".into(), TestKind::Unit),
                ("Screen".into(), TestKind::Ui),
            ]
            .into(),
        };
        assert_eq!(
            selected_targets(&plan, TestKind::All, &[]).unwrap().len(),
            2
        );
        assert_eq!(
            selected_targets(&plan, TestKind::Ui, &["Screen/Smoke/example".into()]).unwrap(),
            ["Screen"].into()
        );
        for id in ["Screen/Test", "Missing/Test", "Fast/@file", "Fast//Test"] {
            assert!(selected_targets(&plan, TestKind::Unit, &[id.into()]).is_err());
        }
        let first = "Fast/Suite/testA";
        for id in [
            "Fast",
            "Fast/Suite",
            "Fast/Suite/testA()",
            "Fast/Suite/*",
            "Fast/Suite/()",
            "Fast//Test",
            "Screen/Other",
            "Missing/Other",
        ] {
            for pair in [[first, id], [id, first]] {
                assert!(selected_targets(&plan, TestKind::Unit, &pair.map(String::from)).is_err());
            }
        }
        let mut ids: Vec<_> = (0..32).map(|i| format!("Fast/Suite/test{i}")).collect();
        assert_eq!(
            selected_targets(&plan, TestKind::Unit, &ids).unwrap(),
            ["Fast"].into()
        );
        ids.push("Fast/Other".into());
        assert!(selected_targets(&plan, TestKind::Unit, &ids).is_err());
    }

    #[test]
    fn grouped_results_require_every_selector_on_the_same_pin_before_redaction() {
        let check = |second: &str, status: &str, pin: &str| {
            let device = json!({"deviceId":"primary"});
            let summary = json!({
                "result":"Passed", "totalTestCount":2, "passedTests":1 + u8::from(status == "Passed"),
                "failedTests":0, "skippedTests":u8::from(status == "Skipped"),
                "expectedFailures":u8::from(status == "Expected Failure"),
                "devicesAndConfigurations":[{"device":device}], "testFailures":[]
            });
            let tree = json!({"devices":[device],"testNodes":[{
                "name":"UI","nodeType":"UI test bundle","children":[
                    {"name":"first","nodeType":"Test Case","nodeIdentifier":"Edit/testA()","result":"Passed"},
                    {"name":"second","nodeType":"Test Case","nodeIdentifier":second,"result":status}
                ]
            }]});
            verify_results(
                serde_json::from_value(summary).unwrap(),
                serde_json::from_value(tree).unwrap(),
                &["UI"].into(),
                &["UI/Edit".into(), "UI/Editor/testB()".into()],
                pin,
                &mut ResultFields::default(),
                &mut |_| "redacted".into(),
            )
        };
        check("Editor/testB", "Passed", "primary").unwrap();
        for other in [
            "Edit/testA",
            "Edit/testC",
            "Editor/testB2",
            "Editor/testB/sub",
        ] {
            assert_eq!(
                check(other, "Passed", "primary").unwrap_err().code,
                "test_evidence_unverified"
            );
        }
        assert!(check("Editor/testB", "Passed", "peer").is_err());
        for status in ["Skipped", "Expected Failure"] {
            let err = check("Editor/testB", status, "primary").unwrap_err();
            assert!(err.blocked);
            assert_eq!(err.code, "test_selection_incomplete");
        }
    }

    #[test]
    fn exact_batch_matches_unredacted_cases_beyond_display_limit() {
        let device = json!({"deviceId":"pinned"});
        let config = json!({"configurationId":"config","configurationName":"Default"});
        let ids: BTreeSet<_> = (0..=MAX_CASES)
            .map(|i| format!("Target/Suite/test{i}"))
            .collect();
        let validate = |last: &str, status: &str, plan: &str| {
            let mut children:Vec<_>=(0..MAX_CASES).map(|i|json!({"name":"case","nodeType":"Test Case","nodeIdentifier":format!("Suite/test{i}()"),"result":"Passed"})).collect();
            children.push(
                json!({"name":"case","nodeType":"Test Case","nodeIdentifier":last,"result":status}),
            );
            let tree = json!({"devices":[device],"testPlanConfigurations":[config],"testNodes":[
                {"name":plan,"nodeType":"Test Plan","children":[{"name":"Target","nodeType":"UI test bundle","children":children}]}
            ]});
            let summary = json!({"result":"Passed","totalTestCount":201,"passedTests":201,"failedTests":0,"skippedTests":0,"expectedFailures":0,
                "testFailures":[],"devicesAndConfigurations":[{"device":device,"testPlanConfiguration":config,
                    "passedTests":201,"failedTests":0,"skippedTests":0,"expectedFailures":0}]});
            let mut fields = ResultFields {
                test_plan: Some("Smoke".into()),
                exact: Some(Exact {
                    required: ids.clone(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            verify_results(
                serde_json::from_value(summary).unwrap(),
                serde_json::from_value(tree).unwrap(),
                &["Target"].into(),
                &[],
                "pinned",
                &mut fields,
                &mut |_| "redacted".into(),
            )
        };
        validate("Suite/test200()", "Passed", "Smoke").unwrap();
        for (case, status, plan) in [
            ("Other/test200", "Passed", "Smoke"),
            ("Suite/test199", "Passed", "Smoke"),
            ("Suite/test200", "Skipped", "Smoke"),
            ("Suite/test200", "Expected Failure", "Smoke"),
            ("Suite/test200", "Passed", "Other"),
        ] {
            assert!(validate(case, status, plan).is_err());
        }
    }

    #[test]
    fn skipped_and_contradictory_case_results_do_not_prove_a_pass() {
        let pin = "11111111-1111-1111-1111-111111111111";
        let device = json!({"deviceId":pin});
        let summary = json!({"result":"Skipped","totalTestCount":1,"passedTests":0,"failedTests":0,
            "skippedTests":1,"expectedFailures":0,"devicesAndConfigurations":[{"device":device}],"testFailures":[]});
        let make = |result| {
            json!({"devices":[device],"testNodes":[{"name":"Suite","nodeType":"Unit test bundle",
            "children":[{"name":"testOne()","nodeIdentifier":"Probe/testOne()","nodeType":"Test Case","result":result}]}]})
        };
        let check = |result, fields: &mut ResultFields| {
            verify_results(
                serde_json::from_value(summary.clone()).unwrap(),
                serde_json::from_value(make(result)).unwrap(),
                &["Suite"].into(),
                &[],
                pin,
                fields,
                &mut str::to_owned,
            )
        };
        let mut fields = ResultFields::default();
        assert!(check("Failed", &mut fields).is_err());
        assert!(check("Passed", &mut fields).is_err());
        let mut fields = ResultFields::default();
        check("Skipped", &mut fields).unwrap();
        assert_eq!(fields.counts.unwrap().passed, 0);
        assert_eq!(fields.counts.unwrap().skipped, 1);
    }

    #[test]
    fn result_evidence_requires_the_requested_case_and_device() {
        let pin = "11111111-1111-1111-1111-111111111111";
        let device = json!({"deviceId":pin});
        let summary = json!({"result":"Passed","totalTestCount":1,"passedTests":1,"failedTests":0,"skippedTests":0,"expectedFailures":0,"devicesAndConfigurations":[{"device":device}],"testFailures":[]});
        let tree = json!({"devices":[device],"testNodes":[{"name":"Fast","nodeType":"Unit test bundle","children":[{"name":"testExample()","nodeIdentifier":"Suite/testExample()","nodeType":"Test Case","result":"Passed"}]}]});
        let check = |selector: &str, device| {
            verify_results(
                serde_json::from_value(summary.clone()).unwrap(),
                serde_json::from_value(tree.clone()).unwrap(),
                &["Fast"].into(),
                &[selector.into()],
                device,
                &mut ResultFields::default(),
                &mut str::to_owned,
            )
        };
        assert!(check("Fast/Suite/testExample", pin).is_ok());
        assert!(check("Fast/Suite/other", pin).is_err());
        assert!(check("Fast/Suite/testExample", "foreign").is_err());
        let same_name = json!({"devices":[device],"testNodes":[{"name":"Fast","nodeType":"Unit test bundle","children":[{"name":"testExample()","nodeIdentifier":"Fast/testExample()","nodeType":"Test Case","result":"Passed"}]}]});
        let mut fields = ResultFields::default();
        verify_results(
            serde_json::from_value(summary).unwrap(),
            serde_json::from_value(same_name).unwrap(),
            &["Fast"].into(),
            &["Fast/Fast/testExample".into()],
            pin,
            &mut fields,
            &mut str::to_owned,
        )
        .unwrap();
        assert_eq!(fields.cases[0].identifier, "Fast/Fast/testExample()");
        assert!(serde_json::from_value::<Summary>(json!({"result":"Passed"})).is_err());
    }

    #[test]
    fn test_env_accepts_plain_names_and_never_reserved_or_unsafe_values() {
        let ok = parse_test_env("MENDLET_INIT_CK_SCHEMA=1").unwrap();
        assert_eq!(
            (ok.name.as_str(), ok.value.as_str()),
            ("MENDLET_INIT_CK_SCHEMA", "1")
        );
        assert_eq!(parse_test_env("EMPTY=").unwrap().value, "");
        for bad in [
            "NOVALUE",
            "lower=1",
            "1ABC=1",
            "A-B=1",
            "BINER_QA_PHASE=x",
            "A=\n",
            "=1",
        ] {
            assert!(parse_test_env(bad).is_err(), "{bad}");
        }
        assert!(parse_test_env(&format!("A={}", "x".repeat(257))).is_err());
        let twice = [
            parse_test_env("A=1").unwrap(),
            parse_test_env("A=2").unwrap(),
        ];
        assert_eq!(checked_env(&twice).unwrap_err().code, "invalid_test_env");
        let many: Vec<_> = (0..9)
            .map(|i| parse_test_env(&format!("A{i}=1")).unwrap())
            .collect();
        assert!(checked_env(&many).is_err());
        assert_eq!(checked_env(&many[..8]).unwrap().len(), 8);
    }

    #[test]
    fn a_selection_that_runs_no_test_names_the_missing_selector() {
        let pin = "11111111-1111-1111-1111-111111111111";
        let device = json!({"deviceId":pin});
        let summary = json!({"result":"Passed","totalTestCount":0,"passedTests":0,"failedTests":0,"skippedTests":0,"expectedFailures":0,"devicesAndConfigurations":[{"device":device}],"testFailures":[]});
        let tree = json!({"devices":[device],"testNodes":[{"name":"UI","nodeType":"UI test bundle","children":[]}]});
        let err = verify_results(
            serde_json::from_value(summary).unwrap(),
            serde_json::from_value(tree).unwrap(),
            &["UI"].into(),
            &["UI/NewSuite".into()],
            pin,
            &mut ResultFields::default(),
            &mut str::to_owned,
        )
        .unwrap_err();
        assert!(err.blocked);
        assert_eq!(err.code, "selected_tests_not_found");
        assert!(
            err.message.contains("UI/NewSuite") && err.message.contains("regenerate"),
            "{}",
            err.message
        );
    }
}
