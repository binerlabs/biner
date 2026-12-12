use serde_json::Value;
use std::{fs, process::Command};

#[test]
fn qa_local_plan_reports_missing_contract_without_creating_native_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let app = root.join("Example");
    fs::create_dir(&app).unwrap();
    fs::write(app.join("biner.toml"), "[integrations]\n").unwrap();
    for flags in [&["--plan"][..], &["--plan", "--project", "."]] {
        let result = Command::new(env!("CARGO_BIN_EXE_biner"))
            .current_dir(&app)
            .args(["qa", "--json"])
            .args(flags)
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(0), "{report}");
        assert_eq!(report["command"], "qa");
        assert_eq!(report["status"], "PLANNED");
        assert!(
            report["result"]["blockers"][0]
                .as_str()
                .unwrap()
                .contains("journey")
        );
        assert_eq!(report["result"]["built"], false);
        assert!(report["result"]["candidate"].is_null());
        assert_eq!(result.stdout.last(), Some(&b'\n'));
        assert_eq!(result.stdout.iter().filter(|&&c| c == b'\n').count(), 1);
    }
    assert_eq!(fs::read_dir(app).unwrap().count(), 1);
}

#[test]
fn qa_rejects_conflicting_evidence_modes_before_project_resolution() {
    for flags in [
        &["--plan", "--candidate", "file"][..],
        &["--visual-report", "file"],
        &["--bind-archive", "file"],
        &[
            "--candidate",
            "file",
            "--visual-report",
            "file",
            "--bind-archive",
            "file",
        ],
        &["--timeout", "3601"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_biner"))
            .args(["qa", "--json"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
    }
}
