use serde_json::Value;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_biner"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn rejects_unapproved_release_flags_and_invalid_limits() {
    for args in [
        &["release", "--archive", "exact.xcarchive", "--submit"][..],
        &[
            "release",
            "--archive",
            "exact.xcarchive",
            "--publish-approved",
        ],
        &[
            "release",
            "--archive",
            "exact.xcarchive",
            "--execute",
            "--submit",
            "--publish-approved",
        ],
        &["release", "--execute"],
        &["release", "--archive", "a", "--auth"],
        &["release", "--archive", "a", "--event-id", "42"],
        &["release", "--archive", "a", "--bound-candidate", "b"],
        &["release", "--archive", "a", "--preflight", "--auth"],
        &[
            "release",
            "--archive",
            "a",
            "--preflight",
            "--bound-candidate",
            "b",
            "--qa-evidence",
            "q",
        ],
        &[
            "release",
            "--archive",
            "a",
            "--preflight",
            "--auth",
            "--bound-candidate",
            "b",
            "--qa-evidence",
            "q",
            "--execute",
            "--submit",
        ],
        &["logs", "--since", "25h"],
        &["logs", "--limit", "501"],
        &["run", "--timeout", "0"],
        &["run", "--launch-arg", "--project"],
        &["run", "--launch-arg="],
        &["run", "--launch-arg=control\ncharacter"],
        &["screenshot", "--simulator", "booted"],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(!out.stderr.is_empty(), "{args:?}");
    }
}

#[test]
fn app_launch_argv_is_bounded_before_project_or_simulator_access() {
    let mut args = vec!["run", "--project", "missing-fixture", "--json"];
    args.extend(std::iter::repeat_n("--launch-arg=-fixture", 33));
    let out = run(&args);
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failure"]["code"], "too_many_launch_arguments");
    assert!(report["project_path"].is_null());
}

#[test]
fn each_operation_reports_an_invalid_exact_project_once() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("Missing");
    for command in ["run", "test", "logs", "screenshot", "archive", "release"] {
        let mut args = vec![command, "--project", missing.to_str().unwrap(), "--json"];
        if command == "release" {
            args.extend(["--archive", "App.xcarchive"]);
        }
        let out = run(&args);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stdout.split(|b| *b == b'\n').count(), 2);
        assert!(out.stderr.is_empty());
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["command"], command);
        assert_eq!(report["failure"]["code"], "invalid_project");
        assert_eq!(report["schema_version"], 1);
        assert_eq!(report["artifacts"], serde_json::json!([]));
        assert!(!missing.exists());
    }
}
