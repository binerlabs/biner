//! Project existing decisions; never mint approval or infer success from an exit code.
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::{path::PathBuf, sync::OnceLock};
static DESTINATION: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn prepare(path: PathBuf) -> io::Result<()> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let dir = path.parent().ok_or_else(invalid)?;
    if !path.is_absolute()
        || dir.canonicalize()? != dir
        || path.try_exists()?
        || path.file_name().is_none()
    {
        return Err(invalid());
    }
    crate::build::checked_directory(dir, 0o077)?;
    DESTINATION.set(path).map_err(|_| invalid())
}
fn save(path: &std::path::Path, value: &Value) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if dir.canonicalize()? != dir {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    crate::build::checked_directory(dir, 0o077)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    {
        let mut writer = io::BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut writer, value)?;
        writeln!(writer)?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

pub(crate) const COMMANDS: &[&str] = &[
    "setup", "status", "ship", "config", "doctor", "build", "run", "test", "metadata", "deploy",
    "logs",
];
fn copy_fields(from: &Value, to: &mut Value, fields: &[&str]) {
    for key in fields {
        if let Some(value) = from.get(key)
            && !value.is_null()
            && !value.as_array().is_some_and(Vec::is_empty)
        {
            to[*key] = value.clone();
        }
    }
}
fn decision(result: &Value) -> Value {
    let mut out = json!({});
    copy_fields(
        result,
        &mut out,
        &[
            "run_id",
            "attempt_id",
            "resumed_from",
            "check",
            "next_action",
            "missing",
            "warnings",
            "blockers",
            "release_mode",
            "earliest_release_date",
            "apple_may_publish_after_approval",
            "delivery_state",
            "delivery",
            "state",
            "action",
            "build_disposition",
            "source_reuse",
            "source_reuse_detail",
            "build_reuse",
            "observation",
            "process_status",
            "installation_disposition",
            "fresh_disposition",
            "installed",
            "launched",
            "running",
            "counts",
            "app_specific_qa",
            "affected",
            "attachments_status",
            "attachments",
            "video",
            "unified_log",
            "crash_reports",
            "malformed_events",
        ],
    );
    if let Some(readiness) = result.get("readiness").filter(|r| r.is_object()) {
        let mut summary = json!({});
        copy_fields(
            readiness,
            &mut summary,
            &["action_groups", "integrations", "resume", "next", "mode"],
        );
        out["readiness"] = summary;
    }
    for key in ["approval_digest", "submit_approval_digest"] {
        if result[key].is_string() {
            out[if key == "approval_digest" {
                "review_plan"
            } else {
                "review_submit_plan"
            }] = json!(true);
        }
    }
    if let Some(b) = result.get("build").filter(|v| v.is_object()) {
        let mut v = json!({});
        copy_fields(
            b,
            &mut v,
            &[
                "passed",
                "xcodebuild_exit_code",
                "warning_count",
                "error_count",
            ],
        );
        out["build"] = v;
    }
    for key in ["changes", "entries", "crashes", "failures"] {
        if let Some(rows) = result[key].as_array() {
            out[format!("{key}_count")] = json!(rows.len());
        }
    }
    copy_fields(
        result,
        &mut out,
        &[
            "built",
            "purchase_required",
            "cloudkit_required",
            "checks",
            "logs",
            "blocker_category",
            "selected_targets",
            "excluded_targets",
            "selection_reason",
        ],
    );
    for key in ["services", "observations", "stages"] {
        if let Some(rows) = result[key].as_array() {
            out[key] = Value::Array(
                rows.iter()
                    .map(|item| {
                        let mut row = json!({});
                        copy_fields(
                            item,
                            &mut row,
                            &[
                                "stage",
                                "service",
                                "status",
                                "reason",
                                "category",
                                "failure_category",
                                "later_checks",
                                "deferred",
                                "reconciled_actions",
                                "disposition",
                                "origin",
                                "freshness",
                                "observed_at",
                                "verified_at",
                                "updated_at",
                                "next_action",
                            ],
                        );
                        if item["actions"].as_array().is_some_and(|v| !v.is_empty()) {
                            row["review_changes"] = json!(true);
                        }
                        if !item["evidence"].is_null() {
                            // Do not copy provider payloads, identifiers or SDK configuration into the projection.
                            row["has_evidence"] = json!(true);
                            if let Some(fields) = item["evidence"].as_object() {
                                for (k, v) in fields {
                                    if v.is_boolean()
                                        || matches!(
                                            v.as_str(),
                                            Some(
                                                "verified"
                                                    | "unverified"
                                                    | "unavailable"
                                                    | "pending"
                                                    | "missing"
                                                    | "conflict"
                                                    | "not_checked"
                                                    | "not_tested"
                                                    | "historical"
                                                    | "stale"
                                            )
                                        )
                                    {
                                        row["evidence"][k] = v.clone();
                                    }
                                }
                            }
                        }
                        row
                    })
                    .collect(),
            );
        }
    }
    for key in ["setup", "deploy", "metadata", "qa", "release"] {
        if result[key].is_object() {
            out[key] = decision(&result[key]);
        }
    }
    if result["last_delivery"].is_object() {
        out["last_delivery"] = decision(&result["last_delivery"]);
    }
    out
}
fn project(report: &Value, code: u8) -> Value {
    let mut out = json!({"schema_version":1,"format":"compact","execution_id":crate::profile::id(),"exit_code":code});
    copy_fields(
        report,
        &mut out,
        &[
            "command",
            "status",
            "stage",
            "failure",
            "error_count",
            "warning_count",
            "summary",
        ],
    );
    if let Some(checks) = report["checks"].as_array() {
        out["command"] = json!("doctor");
        out["status"] = report["overall_status"].clone();
        out["checks"] = Value::Array(
            checks
                .iter()
                .filter(|r| !matches!(r["status"].as_str(), Some("PASS" | "SKIPPED")))
                .map(|r| {
                    let mut row = json!({});
                    copy_fields(r, &mut row, &["id", "status", "required", "remediation"]);
                    row
                })
                .collect(),
        );
    }
    if report["result"].is_object() {
        out["result"] = decision(&report["result"]);
    }
    if let Some(items) = report["artifacts"].as_array().filter(|a| !a.is_empty()) {
        out["artifacts"] = json!(items.iter().map(|i| &i["kind"]).collect::<Vec<_>>());
    }
    if report["diagnostics_truncated"] == true
        || report["logs_truncated"] == true
        || report["log_truncated"] == true
    {
        out["truncated"] = json!(true);
    }
    out
}
pub(crate) fn write(writer: impl Write, report: &impl Serialize, code: u8) -> io::Result<()> {
    let full = serde_json::to_value(report)?;
    let mut projected = project(&full, code);
    if let Some(path) = DESTINATION.get() {
        if save(path, &full).is_ok() {
            projected["full_report"] = json!(path);
        } else {
            projected["full_report_error"] = json!("not_saved");
            eprintln!(
                "Private report not saved; inspect the operation result. Never repeat a write to recover a report."
            );
        }
    }
    serde_json::to_writer(writer, &projected)?;
    Ok(())
}

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Read one full v1 JSON report from stdin or this non-symlink file (at most 8 MiB).
    #[arg(long)]
    input: Option<std::path::PathBuf>,
    #[arg(long)]
    json: bool,
}
fn diagnosis(input: impl Read) -> io::Result<Value> {
    let mut bytes = Vec::new();
    const CAP: u64 = 8 * 1024 * 1024;
    input.take(CAP + 1).read_to_end(&mut bytes)?;
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    if bytes.len() as u64 > CAP {
        return Err(bad());
    }
    let v: Value = serde_json::from_slice(&bytes)?;
    if v["schema_version"] != 1
        || !v["format"].is_null()
        || !matches!(
            v["command"].as_str(),
            Some("build" | "run" | "test" | "logs" | "watch" | "qa")
        )
        || !matches!(
            v["status"].as_str(),
            Some("FAIL" | "PASS" | "BLOCKED" | "PARTIAL" | "PENDING" | "UNKNOWN")
        )
    {
        return Err(bad());
    }
    let code = v["failure"]["code"].as_str();
    let (category, next) = match code {
        Some("cache_busy") => (
            "contention",
            "Wait for the holder; do not take over a simulator or a cache.",
        ),
        Some("timeout" | "cancelled") => (
            "interrupted",
            "Review partial evidence and the operation deadline before retrying.",
        ),
        Some("invalid_project" | "bundle_unverified") => (
            "configuration",
            "Validate the selected app configuration and shared scheme.",
        ),
        Some("xcode_unavailable") => (
            "toolchain",
            "Check the trusted selected Xcode and installed runtime.",
        ),
        Some(
            "destination_unavailable"
            | "simulator_policy"
            | "simulator_not_active"
            | "foreign_simulator_booted"
            | "other_pin_active",
        ) => (
            "simulator",
            "Check the selected pin and single-boot policy without taking over another session.",
        ),
        Some("xcodebuild_failed") => (
            "build",
            "Inspect the first compiler error in the associated private log.",
        ),
        Some("launch_failed" | "installed_app_unverified" | "install_failed") => (
            "runtime",
            "Check build, installation and launch separately on the intended pin.",
        ),
        _ if v["result"]["counts"]["failed"].as_u64().unwrap_or_default() > 0 => (
            "test_failures",
            "Review failed cases in the private result bundle.",
        ),
        _ if v["result"]["crashes"]
            .as_array()
            .is_some_and(|a| !a.is_empty()) =>
        {
            (
                "crash_observed",
                "Review the attributed diagnostics; attribution does not establish cause.",
            )
        }
        _ => (
            "unknown",
            "Review the original report and its private artifacts; no cause inferred.",
        ),
    };
    let count = |field: &str| v["result"][field].as_array().map(Vec::len);
    let errors = v["diagnostics"]
        .as_array()
        .map(|rows| rows.iter().filter(|r| r["severity"] == "error").count());
    Ok(
        json!({"schema_version":1,"command":"diagnose","source_command":v["command"],"source_status":v["status"],"category":category,"next_action":next,"reported_errors":errors,"failed_cases":count("failures"),"crashes":count("crashes"),"artifacts":v["artifacts"].as_array().map(Vec::len),"truncated":v["diagnostics_truncated"]==true||v["logs_truncated"]==true||v["log_truncated"]==true}),
    )
}
pub(crate) fn diagnose(args: Args) -> u8 {
    use std::os::unix::fs::OpenOptionsExt;
    let value = match args.input {
        Some(p) => std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(p)
            .and_then(|file| {
                if file.metadata()?.is_file() {
                    diagnosis(file)
                } else {
                    Err(io::ErrorKind::InvalidInput.into())
                }
            }),
        None => diagnosis(io::stdin().lock()),
    };
    match value {
        Ok(v) => crate::identity::emit(&v, args.json),
        Err(_) => {
            crate::identity::emit(
                &json!({"schema_version":1,"status":"FAIL","failure":{"code":"invalid_diagnostic_report"}}),
                args.json,
            );
            1
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_results_preserve_decisions_without_credentials_or_authorization() {
        let full = json!({"command":"setup","status":"BLOCKED","stage":"discovery","failure":{"code":"missing_scope","message":"Check scope"},"result":{"approval_digest":"PRIVATE","services":[{"stage":"sentry","status":"PASS","evidence":{"token":"PRIVATE"}},{"stage":"cloudkit","status":"BLOCKED","reason":"missing_scope","next_action":"Check link","evidence":{"enabled":true,"association":"unverified","id":"PRIVATE"}}]},"diagnostics":["PRIVATE"]});
        let v = project(&full, 3);
        assert_eq!(v["status"], full["status"]);
        assert_eq!(v["failure"], full["failure"]);
        assert_eq!(v["exit_code"], 3);
        assert_eq!(v["result"]["services"][1]["next_action"], "Check link");
        assert_eq!(v["result"]["services"][0]["status"], "PASS");
        assert_eq!(
            v["result"]["services"][1]["evidence"]["association"],
            "unverified"
        );
        assert!(v["result"]["review_plan"] == true);
        assert!(!v.to_string().contains("PRIVATE"));
    }
    #[test]
    fn readiness_retains_next_steps_without_private_project_paths() {
        let value = decision(&json!({"readiness": {
            "project": "/private/target", "mode": "plan", "next": ["inspect"]
        }}));
        assert_eq!(
            value["readiness"],
            json!({"mode":"plan","next":["inspect"]})
        );
    }

    #[test]
    fn untrusted_diagnostics_are_never_echoed() {
        for (code, cat) in [
            ("timeout", "interrupted"),
            ("cancelled", "interrupted"),
            ("unfamiliar", "unknown"),
        ] {
            let v=json!({"schema_version":1,"command":"test","status":"FAIL","failure":{"code":code,"message":"PRIVATE"},"diagnostics":[{"severity":"error","message":"PRIVATE"}]}).to_string();
            let d = diagnosis(v.as_bytes()).unwrap();
            assert_eq!(d["category"], cat);
            assert_eq!(d["reported_errors"], 1);
            assert!(!d.to_string().contains("PRIVATE"));
        }
        assert!(diagnosis(b"{}".as_slice()).is_err());
    }
}
