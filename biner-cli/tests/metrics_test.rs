use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn metrics_limits_and_read_only_flags_are_enforced_before_provider_access() {
    for command in ["metrics", "portfolio"] {
        for flags in [
            &["--days", "0"][..],
            &["--days", "91"],
            &["--timeout", "3601"],
            &["--service", "cloudkit"],
            &["--service", "openaso"],
            &["--execute"],
            &["--plan"],
            &["--auth"],
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_biner"))
                .args([command, "--json"])
                .args(flags)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(2), "{command} {flags:?}");
            assert!(output.stdout.is_empty());
        }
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

#[test]
fn portfolio_reports_empty_studios_and_missing_bindings_without_initialization() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("biner.toml"),
        r#"schema_version=1
scope="studio"
[studio]
bundle_id_prefix="org.example"
physical_device_policy="simulator_only"
manual_owner_app_testing=false
purchase_qa_mode="account_free_simulator"
apple_sandbox_purchase_testing="opt_in_only"
sandbox_apple_account_required=false
mandatory_testflight_distribution=false
simulator_limitations_policy="standing_owner_accepted_not_tested"
local_target_mode="simulator"
routine_max_booted_simulators=1
icloud_pair_max_booted_simulators=1
allowed_local_simulators="pinned_pair_only"
simulator_runtime_policy="existing_installed_runtimes_only"
routine_mobile_text_size="default"
routine_accessibility_size_matrix=false
xcode_parallel_testing=false
"#,
    )
    .unwrap();
    let local = root.join("biner.local.toml");
    fs::write(&local, "schema_version=1\nscope='local'\n[machine]\n").unwrap();
    fs::set_permissions(local, fs::Permissions::from_mode(0o600)).unwrap();
    fs::create_dir(root.join("unrelated")).unwrap();
    let run = |args: &[&str], code: i32| -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_biner"))
            .current_dir(root)
            .args(["portfolio", "--json", "--days", "1"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        assert_eq!(out.stdout.iter().filter(|&&c| c == b'\n').count(), 1);
        assert!(
            !out.stdout
                .windows(root.as_os_str().as_encoded_bytes().len())
                .any(|s| s == root.as_os_str().as_encoded_bytes())
        );
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["command"], "portfolio");
        assert_eq!(report["schema_version"], 1);
        assert_eq!(report["result"]["requested_window"]["timezone"], "UTC");
        report
    };
    let empty = run(&[], 3);
    assert_eq!(empty["failure"]["code"], "portfolio_empty");
    assert_eq!(empty["result"]["apps"], serde_json::json!([]));

    let app = root.join("app");
    fs::create_dir(&app).unwrap();
    let manifest = "schema_version=1\nscope='app'\n[app]\nname='Fixture'\nslug='fixture'\nbundle_id='org.example.fixture'\n[integrations]\napp_store_connect=true\n";
    fs::write(app.join("biner.toml"), manifest).unwrap();
    let unbound = run(
        &[
            "--project",
            root.to_str().unwrap(),
            "--service",
            "asc",
            "--cli-session",
        ],
        3,
    );
    assert_eq!(unbound["failure"]["code"], "portfolio_unavailable");
    let row = &unbound["result"]["apps"][0];
    assert_eq!(row["slug"], "fixture");
    assert_eq!(
        row["sources"][0]["failure"]["code"],
        "portfolio_binding_missing"
    );
    assert_eq!(row["sources"][0]["origin"], "scoped_credential");
    assert!(row["release_state"].is_null());
    assert_eq!(unbound["result"]["coverage"][0]["applicable_apps"], 1);
    assert_eq!(unbound["result"]["coverage"][0]["contributing_apps"], 0);
    assert_eq!(
        fs::read_to_string(app.join("biner.toml")).unwrap(),
        manifest
    );
    assert!(!app.join("biner.automation.toml").exists());
    assert!(!app.join(".asc").exists());
    assert!(!root.join("unrelated/biner.toml").exists());

    let text = Command::new(env!("CARGO_BIN_EXE_biner"))
        .current_dir(root)
        .args(["portfolio", "--service", "asc"])
        .output()
        .unwrap();
    assert_eq!(text.status.code(), Some(3));
    let output = String::from_utf8(text.stdout).unwrap();
    assert!(output.contains("fixture (org.example.fixture) · release unavailable"));
    assert!(output.contains("unavailable observations are not zero"));

    fs::write(
        app.join("biner.toml"),
        manifest.replace("app_store_connect=true", "app_store_connect=false"),
    )
    .unwrap();
    let disabled = run(&["--service", "asc"], 3);
    assert_eq!(
        disabled["result"]["apps"][0]["sources"],
        serde_json::json!([])
    );
    assert_eq!(disabled["result"]["partial"], false);

    let metrics = Command::new(env!("CARGO_BIN_EXE_biner"))
        .current_dir(&app)
        .args(["metrics", "--service", "asc", "--json"])
        .output()
        .unwrap();
    assert_eq!(metrics.status.code(), Some(3));
    let metrics: Value = serde_json::from_slice(&metrics.stdout).unwrap();
    assert_eq!(
        metrics["result"]["sources"][0]["failure"]["code"],
        "service_not_enabled"
    );
}
