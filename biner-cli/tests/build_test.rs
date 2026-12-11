#![cfg(target_os = "macos")]

use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn call(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_biner"))
        .current_dir(cwd)
        .env_clear()
        .arg("build")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn usage_and_timeout_bounds() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    let help = call(dir.path(), &["--help"]);
    assert!(help.status.success());
    assert!(help.stderr.is_empty());
    let help = String::from_utf8(help.stdout).unwrap();
    for value in [
        "--project <PATH>",
        "--json",
        "--timeout <SECONDS>",
        "[default: 900]",
    ] {
        assert!(help.contains(value), "{help}");
    }
    for args in [
        &["--timeout", "0"][..],
        &["--timeout", "3601"],
        &["--timeout", "1.5"],
        &["--timeout"],
        &["--unknown"],
        &["--project"],
    ] {
        let out = call(dir.path(), args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
    }
    for timeout in ["1", "3600"] {
        invalid_scope(call(dir.path(), &["--timeout", timeout, "--json"]));
    }
}

#[test]
fn scope_failure_reports_once_without_project_writes() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    invalid_scope(call(dir.path(), &["--json"]));
    invalid_scope(call(
        dir.path(),
        &["--json", "--project", "missing.xcodeproj"],
    ));
    let text = call(dir.path(), &[]);
    assert_eq!(text.status.code(), Some(1));
    assert!(text.stderr.is_empty());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.starts_with("BUILD FAIL"));
    assert!(text.contains("Run biner build from an iOS project or pass --project <PATH>."));
    assert!(!dir.path().join("biner.toml").exists());
}

fn invalid_scope(out: Output) {
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let record = out.stdout.strip_suffix(b"\n").unwrap();
    assert!(!record.contains(&b'\n'));
    let report: Value = serde_json::from_slice(record).unwrap();
    assert_eq!(report["status"], "FAIL");
    assert_eq!(report["failure"]["code"], "invalid_project");
    for field in [
        "project_path",
        "scheme",
        "destination_udid",
        "xcodebuild_exit_code",
        "derived_data_path",
        "log_path",
        "app_path",
    ] {
        assert_eq!(report.get(field), Some(&Value::Null), "{field}");
    }
}
