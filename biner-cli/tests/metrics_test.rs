use serde_json::Value;
use std::process::Command;

#[test]
fn metrics_limits_and_read_only_flags_are_enforced_before_provider_access() {
    for flags in [
        &["--days", "0"][..],
        &["--days", "91"],
        &["--timeout", "3601"],
        &["--service", "cloudkit"],
        &["--service", "openaso"],
        &["--execute"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_biner"))
            .args(["metrics", "--json"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{flags:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn metrics_requires_the_exact_app_and_never_initializes_a_missing_project() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("Reader");
    for provider in ["asc", "revenuecat", "sentry", "posthog"] {
        let output = Command::new(env!("CARGO_BIN_EXE_biner"))
            .args([
                "metrics",
                "--service",
                provider,
                "--days",
                "90",
                "--json",
                "--project",
            ])
            .arg(&missing)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stderr.is_empty());
        assert_eq!(output.stdout.iter().filter(|&&c| c == b'\n').count(), 1);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["command"], "metrics");
        assert_eq!(report["status"], "FAIL");
        assert!(!missing.exists());
    }
}
