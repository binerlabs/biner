use crate::{
    build, build_process,
    build_report::{BuildReport, Evidence},
    config::{self, TestKind, TestSelection},
    operation::{self, Common, Failed, Outcome, Report, Role},
    runtime::{self, Runtime},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path};

const EVIDENCE: &str = "Xcode did not produce complete test evidence for the selected tests and simulator. Inspect the private result bundle and log.";
const MAX_CASES: usize = 200;
const MAX_FAILURES: usize = 40;

#[derive(Default, Serialize)]
struct ResultFields {
    simulator_role: Role,
    kind: TestKind,
    test_plan: Option<String>,
    native_exit_code: Option<i32>,
    counts: Option<Counts>,
    cases: Vec<Case>,
    failures: Vec<TestFailure>,
    app_specific_qa: Option<&'static str>,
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
struct RunDevice {
    device: Device,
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
    devices: Vec<Device>,
    test_nodes: Vec<Node>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    node_type: String,
    name: String,
    node_identifier: Option<String>,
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
}

pub(crate) fn run(common: Common, role: Role, kind: TestKind, only: Option<&str>) -> u8 {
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
        let targets = selected_targets(&plan, kind, only)?;
        report.result.test_plan = plan.plan.clone();
        let cache = rt.cache()?;
        rt.preflight()?;
        report.stage = "simulator_ready";
        rt.ready()?;
        cache.invalidate_run_receipt()?;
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
        if let Some(id) = only {
            cmd.arg(format!("-only-testing:{id}"));
        } else if kind != TestKind::All {
            cmd.args(targets.iter().map(|name| format!("-only-testing:{name}")));
        }
        cmd.arg("test");
        report.stage = "testing";
        let mut evidence = Evidence::new(
            &rt.selected.app_target,
            &rt.selected.app_project,
            &cache.derived,
        );
        let native = build_process::execute(cmd, deadline.left()?, log, &mut evidence);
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
        }
        if let Some(code) = native.failure {
            return Err((code, "Native testing did not complete safely.".into()).into());
        }
        rt.require_active()?;
        report.stage = "result_verification";
        if has_results {
            let summary: Summary = read_result(&rt, &result_path, "summary")?;
            let tree: Tree = read_result(&rt, &result_path, "tests")?;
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
            report.diagnostics_truncated |= truncated
                || fields.cases.len() == MAX_CASES
                || fields.failures.len() == MAX_FAILURES;
            verified?;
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
        report.stage = "tests_verified";
        Ok(())
    })
}

fn evidence_error() -> Failed {
    Failed::new("test_evidence_unverified", EVIDENCE)
}

fn selected_targets<'a>(
    plan: &'a TestSelection,
    kind: TestKind,
    only: Option<&str>,
) -> Outcome<BTreeSet<&'a str>> {
    let target = if let Some(only) = only {
        if only.len() > 512
            || only.starts_with('-')
            || only.contains(['@', ':', '\\'])
            || only.chars().any(char::is_control)
            || only
                .split('/')
                .any(|s| s.is_empty() || s.trim() != s || matches!(s, "." | ".."))
        {
            return Err(Failed::new(
                "invalid_test_identifier",
                "Use an exact configured Xcode test identifier: Target[/Suite[/Test]].",
            ));
        }
        Some(only.split('/').next().unwrap())
    } else {
        None
    };
    let result: BTreeSet<_> = plan
        .targets
        .iter()
        .filter_map(|(name, actual)| {
            ((kind == TestKind::All || *actual == kind)
                && target.is_none_or(|target| name == target))
            .then_some(name.as_str())
        })
        .collect();
    if result.is_empty() {
        return Err(Failed::blocked(
            "no_matching_tests",
            "No enabled target matches the selected test kind and identifier.",
        ));
    }
    Ok(result)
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
    only: Option<&str>,
    pin: &str,
    fields: &mut ResultFields,
    clean: &mut impl FnMut(&str) -> String,
) -> Outcome {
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
    let mut walk = TestWalk {
        fields,
        targets,
        only,
        observed: BTreeSet::new(),
        clean,
        case_counts: Counts::empty(),
    };
    for node in &tree.test_nodes {
        walk.visit(node, None)?;
    }
    let witnessed = walk.case_counts;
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
            });
        }
    }
    walk.fields.counts = Some(summary.counts);
    Ok(())
}

struct TestWalk<'a, 'b, F> {
    fields: &'a mut ResultFields,
    targets: &'a BTreeSet<&'b str>,
    only: Option<&'a str>,
    observed: BTreeSet<&'b str>,
    clean: &'a mut F,
    case_counts: Counts,
}

impl<F: FnMut(&str) -> String> TestWalk<'_, '_, F> {
    fn identifier(&mut self, target: &str, raw: &str) -> Outcome<String> {
        // XCResult's identifier is relative to the bundle, even when the suite has the same name.
        let id = format!("{target}/{raw}");
        if let Some(only) = self.only
            && id.trim_end_matches("()") != only.trim_end_matches("()")
            && id
                .strip_prefix(only)
                .is_none_or(|tail| !tail.starts_with('/'))
        {
            return Err(evidence_error());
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
            selected_targets(&plan, TestKind::All, None).unwrap().len(),
            2
        );
        assert_eq!(
            selected_targets(&plan, TestKind::Ui, Some("Screen/Smoke/example")).unwrap(),
            ["Screen"].into()
        );
        for id in ["Screen/Test", "Missing/Test", "Fast/@file", "Fast//Test"] {
            assert!(selected_targets(&plan, TestKind::Unit, Some(id)).is_err());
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
                None,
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
        let check = |selector, device| {
            verify_results(
                serde_json::from_value(summary.clone()).unwrap(),
                serde_json::from_value(tree.clone()).unwrap(),
                &["Fast"].into(),
                Some(selector),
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
            Some("Fast/Fast/testExample"),
            pin,
            &mut fields,
            &mut str::to_owned,
        )
        .unwrap();
        assert_eq!(fields.cases[0].identifier, "Fast/Fast/testExample()");
        assert!(serde_json::from_value::<Summary>(json!({"result":"Passed"})).is_err());
    }
}
