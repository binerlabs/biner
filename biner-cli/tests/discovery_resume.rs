use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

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

fn setup(home: &Path, root: &Path, args: &[&str], code: i32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_biner"))
        .env_clear()
        .env("HOME", home)
        .args(["setup", "--json", "--project"])
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(code), "{report}");
    report
}

fn app(root: &Path, project: u32) {
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("biner.toml"), format!("schema_version=1\nscope='app'\n[app]\nname='Fixture'\nslug='fixture'\nposthog_host_override='https://eu.posthog.com'\nposthog_org_id='00000000-0000-4000-8000-000000000001'\nposthog_project_id='{project}'\n[integrations]\nposthog=true\n")).unwrap();
}

#[test]
fn resume_is_explicit_project_scoped_and_never_accepts_changed_bindings() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    fs::write(home.join("biner.toml"), STUDIO).unwrap();
    let machine = home.join("biner.local.toml");
    fs::write(&machine, "schema_version=1\nscope='local'\n[machine]\n").unwrap();
    fs::set_permissions(&machine, fs::Permissions::from_mode(0o600)).unwrap();
    let root = home.join("app");
    app(&root, 42);
    let plan = setup(&home, &root, &["--plan", "--auth", "--jobs", "1"], 0);
    let run_id = plan["result"]["run_id"].as_str().unwrap();
    let observation = &plan["result"]["services"][0];
    assert_eq!(observation["stage"], "posthog");
    assert_eq!(observation["reason"], "posthog_credentials_missing");
    assert_eq!(observation["failure_category"], "missing_credentials");
    assert_eq!(observation["freshness"], "unavailable");
    let historical = setup(&home, &root, &["--resume", run_id], 0);
    let old = &historical["result"]["services"][0];
    assert_eq!(old["status"], "NOT_TESTED");
    assert_eq!(old["freshness"], "historical");
    assert_eq!(old["evidence"]["previous_status"], "BLOCKED");
    assert_eq!(
        old["evidence"]["previous_failure_category"],
        "missing_credentials"
    );
    assert!(historical["result"]["run_id"].is_null());
    let resumed = setup(
        &home,
        &root,
        &["--resume", run_id, "--only-blocked", "--auth"],
        0,
    );
    assert_eq!(resumed["result"]["resumed_from"], run_id);
    assert_eq!(
        resumed["result"]["services"][0]["reason"],
        "posthog_credentials_missing"
    );
    assert!(resumed["result"]["approval_digest"].is_null());

    let other = home.join("other");
    app(&other, 42);
    let wrong = setup(&home, &other, &["--resume", run_id, "--auth"], 3);
    assert_eq!(wrong["failure"]["code"], "setup_attempt_unavailable");
    app(&root, 84);
    let stale = setup(&home, &root, &["--resume", run_id, "--auth"], 3);
    assert_eq!(stale["failure"]["code"], "stale_plan");
    assert!(stale["result"]["run_id"].is_null());
}

#[test]
fn cloudflare_without_a_website_is_pending_and_revisited_by_only_blocked() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    fs::write(home.join("biner.toml"), STUDIO).unwrap();
    let machine = home.join("biner.local.toml");
    fs::write(&machine, "schema_version=1\nscope='local'\n[machine]\n").unwrap();
    fs::set_permissions(&machine, fs::Permissions::from_mode(0o600)).unwrap();
    let root = home.join("app");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("biner.toml"),
        "schema_version=1\nscope='app'\n[app]\nname='Fixture'\nslug='fixture'\n[integrations]\ncloudflare=true\n",
    )
    .unwrap();
    let pending = |report: &Value| {
        let row = &report["result"]["services"][0];
        assert_eq!(row["stage"], "cloudflare", "{report}");
        assert_eq!(row["status"], "PENDING", "{report}");
        assert_eq!(row["failure_category"], "later_gate");
        assert_eq!(row["deferred"][0]["reason"], "website_not_started");
        assert_eq!(row["deferred"][0]["consuming_step"], "10");
        assert!(row["actions"].as_array().unwrap().is_empty());
        assert!(report["result"]["approval_digest"].is_null());
    };
    let plan = setup(&home, &root, &["--plan", "--auth", "--jobs", "1"], 0);
    pending(&plan);
    let run_id = plan["result"]["run_id"].as_str().unwrap();
    // PENDING is never reused as PASS evidence, so --only-blocked rechecks it.
    let resumed = setup(
        &home,
        &root,
        &[
            "--resume",
            run_id,
            "--only-blocked",
            "--auth",
            "--readiness",
        ],
        0,
    );
    pending(&resumed);
    let summary = &resumed["result"]["readiness"];
    assert_eq!(summary["mode"], "authenticated_resume");
    assert_eq!(summary["action_groups"][0]["action"], "deferred");
    assert_eq!(summary["integrations"][0]["status"], "PENDING");
    assert!(!summary.to_string().contains("--execute"));
    assert_eq!(resumed["result"]["services"][0]["freshness"], "fresh");

    let output = Command::new(env!("CARGO_BIN_EXE_biner"))
        .env_clear()
        .env("HOME", &home)
        .args([
            "setup",
            "--json",
            "--compact",
            "--readiness",
            "--plan",
            "--auth",
            "--project",
        ])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let compact: Value = serde_json::from_slice(&output.stdout).unwrap();
    let readiness = &compact["result"]["readiness"];
    assert_eq!(readiness["action_groups"][0]["action"], "deferred");
    assert!(!readiness.to_string().contains(root.to_str().unwrap()));
    let row = &compact["result"]["services"][0];
    assert_eq!(row["status"], "PENDING", "{compact}");
    assert_eq!(row["deferred"][0]["check"], "cloudflare_website");

    // A declared but missing website still fails instead of being deferred.
    fs::write(
        root.join("PROJECT_CONTEXT.yaml"),
        "website:\n  path: website\n",
    )
    .unwrap();
    let declared = setup(&home, &root, &["--plan", "--auth", "--jobs", "1"], 0);
    let row = &declared["result"]["services"][0];
    assert_eq!(row["status"], "BLOCKED", "{declared}");
    assert_eq!(row["reason"], "astro_missing");
}

#[test]
fn unsafe_resume_options_are_rejected_before_project_io() {
    let id = "run-abcdefghijklmnopqrst";
    for args in [
        vec!["--resume", "../elsewhere"],
        vec!["--only-blocked", "--auth"],
        vec!["--resume", id, "--only-blocked"],
        vec!["--resume", id, "--execute"],
        vec!["--resume", id, "--refresh", "--only-blocked", "--auth"],
        vec!["--jobs", "0"],
        vec!["--jobs", "4"],
        vec!["--readiness", "--execute"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_biner"))
            .args(["setup", "--json"])
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}
