use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};
#[test]
fn stored_sessions_are_never_implicit_or_available_to_write_commands() {
    for cmd in [
        "status", "setup", "ship", "deploy", "release", "metadata", "submit", "doctor",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_biner"))
            .args([cmd, "--cli-session", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{cmd}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn setup_local_plan_is_read_only_and_auth_is_explicit() {
    let t = studio();
    let root = t.path().join("app");
    init(&root, "--execute", 0);
    let plan = run(&root, "setup", &["--service", "asc"], 0);
    assert_eq!(plan["stage"], "PLANNED");
    assert!(plan["result"]["approval_digest"].is_null());
    assert_eq!(plan["result"]["services"][0]["status"], "BLOCKED");
    assert!(!root.join(".asc").exists());
}
#[test]
fn qa_metadata_deploy_plans_never_boot_or_create_inputs() {
    let t = studio();
    let root = t.path().join("app");
    init(&root, "--execute", 0);
    for cmd in ["qa", "metadata", "deploy"] {
        let report = run(&root, cmd, if cmd == "qa" { &["--plan"] } else { &[] }, 0);
        assert_eq!(report["status"], "PLANNED");
        assert!(!report["result"]["blockers"].as_array().unwrap().is_empty());
        assert!(report["artifacts"].as_array().unwrap().is_empty());
    }
    assert!(!root.join("website").exists());
    assert!(!root.join("biner.automation.toml").exists());
}
#[test]
fn incomplete_qa_plan_still_exposes_paid_and_cloudkit_gates() {
    let t = studio();
    let root = t.path().join("app");
    init(&root, "--execute", 0);
    let file = root.join("biner.toml");
    let mut config = fs::read_to_string(&file).unwrap();
    config.push_str("revenuecat = true\ncloudkit = true\n");
    fs::write(file, config).unwrap();
    let plan = run(&root, "qa", &["--plan"], 0);
    let fields = &plan["result"];
    assert_eq!(fields["purchase_required"], true);
    assert_eq!(fields["cloudkit_required"], true);
    let blockers = fields["blockers"].as_array().unwrap();
    for gate in ["journey", "purchase_mode", "CloudKit"] {
        assert!(blockers.iter().any(|b| b.as_str().unwrap().contains(gate)));
    }
    assert_eq!(fields["built"], false);
    assert!(fields["candidate"].is_null());
}
#[test]
fn ship_local_plan_lists_dependencies_without_approval_or_artifacts() {
    let t = studio();
    let root = t.path().join("app");
    init(&root, "--execute", 0);
    let plan = run(&root, "ship", &[], 0);
    assert_eq!(plan["status"], "PLANNED");
    let fields = &plan["result"];
    assert!(fields["approval_digest"].is_null() && fields["submit_approval_digest"].is_null());
    assert!(plan["artifacts"].as_array().unwrap().is_empty());
    let steps = fields["stages"].as_array().unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|s| s["stage"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "resolve",
            "preflight",
            "setup",
            "build",
            "qa",
            "deploy",
            "metadata",
            "archive",
            "bind_qa",
            "release",
            "submit",
            "delivery_state"
        ]
    );
    assert_eq!(steps[1]["status"], "BLOCKED");
    assert_eq!(steps[5]["status"], "SKIPPED");
    let denied = run(&root, "ship", &["--execute", "--submit"], 3);
    assert_eq!(denied["failure"]["code"], "approval_required");
    assert!(denied["artifacts"].as_array().unwrap().is_empty());
}
#[test]
fn status_reports_local_not_fresh_and_aso_requires_scope() {
    let t = studio();
    let root = t.path().join("app");
    init(&root, "--execute", 0);
    let doc = run(&root, "status", &["--service", "asc"], 0);
    assert!(doc["result"]["last_delivery"].is_null());
    let row = &doc["result"]["observations"][0];
    assert_eq!(row["origin"], "local");
    assert_eq!(row["status"], "NOT_TESTED");
    let aso = run(
        &root,
        "aso",
        &[
            "--track",
            "--plan",
            "--keywords",
            "books",
            "--storefront",
            "gb",
        ],
        0,
    );
    assert!(aso["result"]["approval_digest"].is_null());
    assert!(!root.join(".asc").exists());
}
#[test]
fn automation_parser_rejects_invalid_scopes_before_effects() {
    for args in [
        &["setup", "--service", "openaso"][..],
        &["ship", "--submit"],
        &["ship", "--execute", "--resume", "../run"],
        &["ship", "--approve", "123"],
        &["deploy", "--build-only", "--auth"],
        &["clean", "--studio-cache", "--project", "."],
        &["clean", "--older-than-days", "0"],
        &["clean", "--older-than-days", "3651"],
        &["aso", "--execute"],
        &["status", "--execute"],
        &["status", "--service", "unknown"],
        &["qa", "--plan", "--candidate", "candidate.json"],
        &["init", "--timeout", "0"],
        &["metadata", "--timeout", "3601"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_biner"))
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}
const STUDIO: &str = r#"schema_version=1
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
"#;
fn studio() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("biner.toml"), STUDIO).unwrap();
    let local = temp.path().join("biner.local.toml");
    fs::write(&local, "schema_version=1\nscope='local'\n[machine]\n").unwrap();
    fs::set_permissions(local, fs::Permissions::from_mode(0o600)).unwrap();
    temp
}
fn run(root: &Path, cmd: &str, args: &[&str], code: i32) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_biner"))
        .arg(cmd)
        .arg("--project")
        .arg(root.canonicalize().unwrap_or_else(|_| {
            root.parent()
                .unwrap()
                .canonicalize()
                .unwrap()
                .join(root.file_name().unwrap())
        }))
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    assert_eq!(out.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
    assert!(out.stderr.is_empty(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["command"], cmd);
    assert_eq!(doc["schema_version"], 1);
    doc
}
fn init(root: &Path, mode: &str, code: i32) -> Value {
    run(
        root,
        "init",
        &[
            "--name",
            "Paper Trail",
            "--slug",
            "paper-trail",
            "--integration",
            "asc",
            mode,
        ],
        code,
    )
}
#[test]
fn init_plans_without_writes_then_is_idempotent() {
    let t = studio();
    let root = t.path().join("Paper Trail");
    let plan = init(&root, "--plan", 0);
    assert_eq!(plan["stage"], "PLANNED");
    assert!(!root.exists());
    let first = init(&root, "--execute", 0);
    assert_eq!(
        first["result"]["planned_identity"]["bundle_id"],
        "org.example.paper-trail"
    );
    assert!(root.join("docs/qa").is_dir());
    assert!(!root.join("website").exists());
    let file = root.join("biner.toml");
    let original = fs::read_to_string(&file).unwrap();
    assert!(original.contains("app_store_connect = true"));
    assert_eq!(
        init(&root, "--execute", 0)["result"]["created"],
        serde_json::json!([])
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
    fs::write(
        root.join("biner.automation.toml"),
        "schema_version=1\nscope='app'\n[setup]\nsecret='unprintable'\n",
    )
    .unwrap();
    assert!(!init(&root, "--plan", 1).to_string().contains("unprintable"));
}
#[test]
fn init_preflights_all_collisions_and_never_migrates() {
    let t = studio();
    let root = t.path().join("app");
    fs::create_dir(&root).unwrap();
    symlink(t.path(), root.join("docs")).unwrap();
    init(&root, "--execute", 1);
    assert!(!root.join("biner.toml").exists());
    fs::remove_file(root.join("docs")).unwrap();
    fs::write(root.join("app-store"), "unrelated").unwrap();
    init(&root, "--execute", 1);
    assert!(!root.join("docs").exists());
    fs::remove_file(root.join("app-store")).unwrap();
    fs::write(root.join("biner.toml"), "[integrations]\n").unwrap();
    init(&root, "--execute", 3);
    assert_eq!(
        fs::read_to_string(root.join("biner.toml")).unwrap(),
        "[integrations]\n"
    );
}
