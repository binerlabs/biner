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
fn session_distinguishes_untrusted_tools_from_missing_tools_without_running_them() {
    let t = studio();
    let root = t.path().join("app");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("biner.toml"), "schema_version=1\nscope='app'\n[app]\nname='Reader'\nslug='reader'\nposthog_host_override='https://eu.posthog.com'\nposthog_org_id='00000000-0000-4000-8000-000000000001'\nposthog_project_id='42'\n[integrations]\nposthog=true\n").unwrap();
    let bin = t.path().join("private-sentinel");
    fs::create_dir(&bin).unwrap();
    let marker = t.path().join("ran");
    for (installed, expected) in [
        (false, "No eligible posthog-cli"),
        (true, "Found posthog-cli"),
    ] {
        if installed {
            let tool = bin.join("posthog-cli");
            fs::write(&tool, format!("#!/bin/sh\n: > '{}'\n", marker.display())).unwrap();
            fs::set_permissions(&tool, fs::Permissions::from_mode(0o775)).unwrap();
        }
        let out = Command::new(env!("CARGO_BIN_EXE_biner"))
            .env_clear()
            .env("PATH", &bin)
            .env("HOME", t.path())
            .args([
                "status",
                "--service",
                "posthog",
                "--auth",
                "--cli-session",
                "--json",
                "--project",
            ])
            .arg(root.canonicalize().unwrap())
            .output()
            .unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(3), "{}", doc["failure"]);
        assert_eq!(doc["failure"]["code"], "cli_session_unsupported");
        assert!(
            doc["failure"]["message"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
        assert!(!doc.to_string().contains("private-sentinel"));
        assert!(!marker.exists());
    }
}

#[test]
fn targeted_session_checks_never_expand_scope_or_use_disabled_integrations() {
    let t = studio();
    let root = t.path().join("app");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("biner.toml"), "schema_version=1\nscope='app'\n[app]\nname='Reader'\nslug='reader'\n[integrations]\nrevenuecat=false\ncloudkit=false\nposthog=true\n").unwrap();
    for (check, service) in [
        ("revenuecat-catalog", "revenuecat"),
        ("cloudkit-association", "cloudkit"),
    ] {
        let doc = run(
            &root,
            "status",
            &["--check", check, "--auth", "--cli-session"],
            3,
        );
        let rows = doc["result"]["observations"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["service"], service);
        assert_eq!(rows[0]["reason"], "disabled");
        assert_eq!(rows[0]["freshness"], "unavailable");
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
        &["status", "--check", "cloudkit-association", "--auth"],
        &["status", "--check", "revenuecat-catalog", "--cli-session"],
        &[
            "status",
            "--check",
            "revenuecat-catalog",
            "--service",
            "asc",
            "--cli-session",
            "--auth",
        ],
        &["qa", "--plan", "--candidate", "candidate.json"],
        &["init", "--timeout", "0"],
        &["config", "migrate"],
        &["config", "migrate", "--plan", "--execute"],
        &["config", "validate", "--execute"],
        &["version", "--show"],
        &["version", "--project", ".", "--show", "--execute"],
        &["version", "--project", ".", "--set", "1.2.0"],
        &["version", "--project", ".", "--build", "42"],
        &[
            "version",
            "--project",
            ".",
            "--set",
            "1",
            "--build",
            "1",
            "--show",
        ],
        &["localization", "audit", "--execute"],
        &["qa", "--audit", "--plan"],
        &["qa", "--audit", "--candidate", "candidate.json"],
        &["aso", "--history", "--rankings"],
        &["aso", "--history", "--track"],
        &["aso", "--history", "--export", "example.json"],
        &["aso", "--history", "--auth"],
        &["clean", "--inventory", "--plan"],
        &["clean", "--inventory", "--execute"],
        &["clean", "--inventory", "--approve", "digest"],
        &["clean", "--inventory", "--older-than-days", "30"],
        &["portfolio", "--days", "91"],
        &["portfolio", "--service", "cloudkit"],
        &[
            "scaffold",
            "--template-version",
            "1",
            "--deployment-target",
            "17",
            "--marketing-version",
            "1",
            "--build",
            "1",
            "--no-integrations",
        ],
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
    let (subcommand, flags) = args.split_at(usize::from(matches!(cmd, "config" | "localization")));
    let out = Command::new(env!("CARGO_BIN_EXE_biner"))
        .arg(cmd)
        .args(subcommand)
        .arg("--project")
        .arg(root.canonicalize().unwrap_or_else(|_| {
            root.parent()
                .unwrap()
                .canonicalize()
                .unwrap()
                .join(root.file_name().unwrap())
        }))
        .args(flags)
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
fn scaffold_resumes_exact_bytes_and_refuses_template_changes() {
    let t = studio();
    let root = t.path().join("App");
    let invoke = |mode, code| {
        run(
            &root,
            "scaffold",
            &[
                "--name",
                "Paper Trail",
                "--slug",
                "paper-trail",
                "--bundle-id",
                "org.example.paper-trail",
                "--template-version",
                "1",
                "--deployment-target",
                "17.0",
                "--marketing-version",
                "1.1.0",
                "--build",
                "41",
                "--integration",
                "posthog",
                "--astro",
                mode,
            ],
            code,
        )
    };
    assert_eq!(
        invoke("--execute", 3)["failure"]["code"],
        "workflow_source_missing"
    );
    assert!(!root.exists());
    fs::write(
        t.path().join("AGENTS.md"),
        "```yaml\napp:\n  name: Wrong\n```\n",
    )
    .unwrap();
    fs::write(t.path().join("indiehacker.md"), "Approved workflow\n").unwrap();
    invoke("--execute", 1);
    assert!(!root.exists());
    fs::write(t.path().join("AGENTS.md"), "Approved rules\n").unwrap();
    let planned = invoke("--plan", 0);
    assert!(!root.exists());
    let first = invoke("--execute", 0);
    assert_eq!(first["result"]["sha256"], planned["result"]["sha256"]);
    assert_eq!(first["result"]["created"][1], "biner.scaffold.json");
    let protocol = root.join("Sources/Integrations/PostHogEventRecording.swift");
    assert!(protocol.is_file());
    assert!(
        !root
            .join("Sources/Integrations/SentryErrorRecording.swift")
            .exists()
    );
    assert!(
        !fs::read_to_string(root.join("biner.toml"))
            .unwrap()
            .contains("posthog_project_id")
    );
    assert!(!root.join("website/package-lock.json").exists());
    assert_eq!(
        serde_json::from_str::<Value>(
            &fs::read_to_string(root.join("website/package.json")).unwrap()
        )
        .unwrap()["dependencies"]["astro"],
        "7.5.0"
    );
    assert_eq!(
        invoke("--execute", 0)["result"]["created"],
        serde_json::json!([])
    );
    fs::remove_file(&protocol).unwrap();
    let extra = root.join("Sources/App/Owner.swift");
    fs::write(&extra, "struct Owner {}").unwrap();
    invoke("--execute", 1);
    assert!(!protocol.exists());
    fs::remove_file(extra).unwrap();
    assert_eq!(
        invoke("--execute", 0)["result"]["created"],
        serde_json::json!(["Sources/Integrations/PostHogEventRecording.swift"])
    );
    fs::remove_file(&protocol).unwrap();
    fs::write(root.join("website/src/pages/index.astro"), "owner edit").unwrap();
    invoke("--execute", 1);
    assert!(!protocol.exists());
    assert_eq!(
        fs::read_to_string(root.join("website/src/pages/index.astro")).unwrap(),
        "owner edit"
    );
}

#[test]
fn scaffold_rejects_ambiguous_destinations_and_workflow_before_writing() {
    let t = studio();
    fs::write(t.path().join("AGENTS.md"), "Rules\n").unwrap();
    fs::write(t.path().join("indiehacker.md"), "Workflow\n").unwrap();
    let reject = |dir: &str| {
        let root = t.path().join(dir);
        run(
            &root,
            "scaffold",
            &[
                "--name",
                "Paper Trail",
                "--slug",
                "paper-trail",
                "--bundle-id",
                "org.example.paper-trail",
                "--template-version",
                "1",
                "--deployment-target",
                "17.0",
                "--marketing-version",
                "1",
                "--build",
                "1",
                "--no-integrations",
                "--execute",
            ],
            1,
        );
        assert!(!root.exists());
    };
    for path in ["App.xcodeproj", "App.xcworkspace"] {
        reject(path);
        fs::create_dir(t.path().join(path)).unwrap();
        reject(&format!("{path}/Nested"));
    }
    fs::create_dir(t.path().join("Sources")).unwrap();
    fs::write(t.path().join("Sources/Rules.md"), "Private policy").unwrap();
    fs::write(
        t.path().join("biner.toml"),
        format!("{STUDIO}rules_file='Sources/Rules.md'\n"),
    )
    .unwrap();
    reject("App");
    fs::write(
        t.path().join("biner.toml"),
        format!("{STUDIO}rules_file='Rules.md'\nworkflow_file='AGENTS.md'\n"),
    )
    .unwrap();
    fs::write(t.path().join("Rules.md"), "Rules\n").unwrap();
    fs::write(
        t.path().join("AGENTS.md"),
        "```yaml\napp:\n  name: Wrong\n```\n",
    )
    .unwrap();
    reject("App");
}

#[test]
fn scaffold_preflights_init_and_native_collisions() {
    let t = studio();
    fs::write(t.path().join("AGENTS.md"), "Rules\n").unwrap();
    fs::write(t.path().join("indiehacker.md"), "Workflow\n").unwrap();
    let root = t.path().join("App");
    let invoke = |name, template, code| {
        run(
            &root,
            "scaffold",
            &[
                "--name",
                name,
                "--slug",
                "paper-trail",
                "--bundle-id",
                "org.example.paper-trail",
                "--template-version",
                template,
                "--deployment-target",
                "17.0",
                "--marketing-version",
                "1.1.0",
                "--build",
                "41",
                "--integration",
                "asc",
                "--execute",
            ],
            code,
        )
    };
    for name in ["$(INJECT)", "../App", ".App"] {
        invoke(name, "1", 1);
    }
    invoke("Paper Trail", "3", 1);
    assert!(!root.exists());
    init(&root, "--execute", 0);
    invoke("Other", "1", 3);
    for path in ["Other.xcodeproj", "Sources", "Tests", "Config"] {
        fs::create_dir(root.join(path)).unwrap();
        invoke("Paper Trail", "1", 1);
        fs::remove_dir(root.join(path)).unwrap();
    }
    symlink(t.path(), root.join("UITests")).unwrap();
    invoke("Paper Trail", "1", 1);
    fs::remove_file(root.join("UITests")).unwrap();
    fs::hard_link(t.path().join("AGENTS.md"), root.join("AGENTS.md")).unwrap();
    invoke("Paper Trail", "1", 3);
    fs::remove_file(root.join("AGENTS.md")).unwrap();
    assert!(!root.join("biner.scaffold.json").exists());
    assert!(!root.join("project.yml").exists());
    invoke("Paper Trail", "1", 0);
    assert!(!root.join("website").exists());
    assert!(!root.join("Sources/Integrations").exists());
    fs::write(root.join("biner.scaffold.json"), "{}").unwrap();
    invoke("Paper Trail", "1", 1);
}

#[test]
fn scaffold_checks_inferred_integrations_before_creating_provenance() {
    let t = studio();
    fs::write(t.path().join("AGENTS.md"), "Approved rules\n").unwrap();
    fs::write(t.path().join("indiehacker.md"), "Approved workflow\n").unwrap();
    let root = t.path().join("app");
    init(&root, "--execute", 0);
    let path = root.join("biner.toml");
    let original = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        original.replace("[app]", "[app]\nposthog_project_id='22'"),
    )
    .unwrap();
    run(
        &root,
        "scaffold",
        &[
            "--name",
            "Paper Trail",
            "--slug",
            "paper-trail",
            "--bundle-id",
            "org.example.paper-trail",
            "--template-version",
            "1",
            "--deployment-target",
            "17.0",
            "--marketing-version",
            "1",
            "--build",
            "1",
            "--integration",
            "asc",
            "--execute",
        ],
        1,
    );
    assert!(!root.join("biner.scaffold.json").exists());
    assert!(!root.join("Sources").exists());
}

#[test]
fn config_inspection_is_scoped_redacted_and_never_bootstraps() {
    let t = studio();
    let root = t.path().join("App");
    let local = t.path().join("biner.local.toml");
    fs::write(&local,"schema_version=1\nscope='local'\n[machine]\nprimary_simulator_udid='12345678-ABCD-4321-ABCD-123456781234'\nshared_env_file='PRIVATE_SENTINEL'\n").unwrap();
    let policy = run(t.path(), "config", &["show"], 0);
    assert!(
        policy["result"]["scopes"]["machine"]["primary_simulator_present"]
            .as_bool()
            .unwrap()
    );
    fs::create_dir(&root).unwrap();
    fs::write(root.join("PROJECT_CONTEXT.yaml"), "project: Paper Trail\n").unwrap();
    run(&root, "config", &["validate"], 3);
    assert!(!root.join("biner.toml").exists());
    init(&root, "--execute", 0);
    let file = root.join("biner.toml");
    let mut original = fs::read_to_string(&file).unwrap();
    original = original.replace(
        "[app]",
        "[app]\npublic_contact_email='PRIVATE_SENTINEL@example.org'",
    );
    fs::write(&file, &original).unwrap();
    let shown = run(&root, "config", &["show"], 0);
    assert_eq!(shown["result"]["scopes"]["app"]["name"], "Paper Trail");
    let plan = run(&root, "config", &["migrate", "--plan"], 0);
    assert_eq!(plan["result"]["changes"], serde_json::json!([]));
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
    let text = Command::new(env!("CARGO_BIN_EXE_biner"))
        .args(["config", "show", "--project"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(text.status.success());
    for output in [
        policy.to_string(),
        shown.to_string(),
        plan.to_string(),
        String::from_utf8(text.stdout).unwrap(),
    ] {
        for private in ["PRIVATE_SENTINEL", "12345678-ABCD", root.to_str().unwrap()] {
            assert!(!output.contains(private));
        }
    }
    for invalid in [
        "schema_version=2\nscope='app'",
        "schema_version=1\nscope='app'\nscope='app'",
        "scope='app'\nschema_version=1\n[app]\nunknown='PRIVATE_SENTINEL'",
        "schema_version=1\nscope='app'\n[app]\nname='Wrong'",
    ] {
        fs::write(&file, invalid).unwrap();
        assert!(
            !run(&root, "config", &["validate"], 1)
                .to_string()
                .contains("PRIVATE_SENTINEL")
        );
    }
    // Causes name the location or field path, keeping the stable code and prefix.
    for (invalid, cause) in [
        (
            "schema_version=1\nscope='app'\n[app]\nname='Wrong'",
            r#"Cause: Reconcile app TOML identity and service bindings with PROJECT_CONTEXT.yaml and canonical project evidence. Conflict: biner.toml app.name is "Wrong" but PROJECT_CONTEXT.yaml project is "Paper Trail"."#,
        ),
        (
            "schema_version=1\nscope='app'\n[app]\nunknown='PRIVATE_SENTINEL'",
            "Cause: biner.toml line 4, column 9 (unsupported key).",
        ),
        (
            "schema_version=1\nscope='app'\n[app\n",
            "Cause: biner.toml line 3, column",
        ),
    ] {
        fs::write(&file, invalid).unwrap();
        let failed = run(&root, "config", &["validate"], 1);
        let message = failed["failure"]["message"].as_str().unwrap();
        assert_eq!(failed["failure"]["code"], "config_invalid");
        assert!(
            message.starts_with("Check schema_version, scope"),
            "{message}"
        );
        assert!(message.contains(cause), "{message}");
        assert!(!message.contains("PRIVATE_SENTINEL"), "{message}");
    }
    fs::write(&file, "schema_version=1\nscope='app'").unwrap();
    let blocked = run(&root, "config", &["validate"], 3);
    assert!(
        blocked["result"]["missing"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("app.bundle_id"))
    );
    fs::write(&file, &original).unwrap();
    fs::remove_file(local).unwrap();
    run(&root, "config", &["show"], 3);
}

#[test]
fn config_checks_only_the_selected_studio_and_validates_context_identity() {
    let t = studio();
    let other = t.path().join(".biner-policy-check");
    fs::create_dir(&other).unwrap();
    fs::write(
        other.join("AGENTS.md"),
        "```yaml\napp:\n  name: Unrelated\n```\n",
    )
    .unwrap();
    run(t.path(), "config", &["validate"], 0);
    let app = t.path().join("App");
    fs::create_dir(&app).unwrap();
    fs::write(app.join("biner.toml"), "schema_version=1\nscope='app'\n").unwrap();
    fs::write(
        app.join("PROJECT_CONTEXT.yaml"),
        "project: Paper\nslug: /PRIVATE_SENTINEL\nbundle_id: org.example.paper\n",
    )
    .unwrap();
    let output = run(&app, "config", &["show"], 1);
    assert!(!output.to_string().contains("PRIVATE_SENTINEL"));
}

#[test]
fn read_only_commands_reject_explicit_project_aliases() {
    let t = studio();
    let app = t.path().join("App");
    init(&app, "--execute", 0);
    let alias = t.path().join("Alias");
    symlink(&app, &alias).unwrap();
    for args in [
        &["config", "validate"][..],
        &["localization", "audit"],
        &["qa", "--audit"],
        &["version", "--show"],
        &["clean", "--inventory"],
        &["clean", "--plan"],
        &["portfolio"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_biner"))
            .args(args)
            .arg("--project")
            .arg(&alias)
            .arg("--json")
            .output()
            .unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(1), "{doc}");
        assert_eq!(doc["failure"]["code"], "invalid_project", "{doc}");
    }
}

#[test]
fn studio_operations_refuse_shared_policy_inodes() {
    let t = studio();
    for file in ["biner.toml", "biner.local.toml"] {
        let alias = t.path().join("other.toml");
        fs::hard_link(t.path().join(file), &alias).unwrap();
        let report = run(t.path(), "portfolio", &[], 1);
        assert_eq!(report["failure"]["code"], "invalid_project");
        fs::remove_file(alias).unwrap();
    }
}

#[test]
fn migration_blocks_native_conflicts_introduced_by_studio_policy() {
    let t = studio();
    fs::write(
        t.path().join("biner.toml"),
        format!("{STUDIO}apple_development_team='ABCDEFGHIJ'\n"),
    )
    .unwrap();
    let root = t.path().join("App");
    fs::create_dir(&root).unwrap();
    let file = root.join("biner.toml");
    let original = "[integrations]\nsentry=false\n";
    fs::write(&file, original).unwrap();
    fs::write(root.join("project.yml"), "name: App\ntargets:\n  App:\n    type: application\n    platform: iOS\n    settings:\n      base:\n        DEVELOPMENT_TEAM: ZYXWVUTSRQ\n").unwrap();
    let doc = run(&root, "config", &["migrate", "--plan"], 3);
    assert_eq!(doc["failure"]["code"], "migration_conflict");
    assert_eq!(doc["result"]["changes"], serde_json::json!([]));
    assert_eq!(fs::read_to_string(file).unwrap(), original);
}

#[test]
fn config_migration_preserves_legacy_content_and_blocks_lost_pins() {
    let t = studio();
    let root = t.path().join("app");
    fs::create_dir(&root).unwrap();
    let file = root.join("biner.toml");
    fs::write(&file, "# no scope evidence\n").unwrap();
    assert_eq!(
        run(&root, "config", &["migrate", "--plan"], 3)["failure"]["code"],
        "migration_scope_ambiguous"
    );
    let original = "# retain\n[integrations]\nsentry=false\n";
    fs::write(&file, original).unwrap();
    let plan = run(&root, "config", &["migrate", "--plan"], 0);
    assert_eq!(plan["result"]["changes"][0]["after"], 1);
    assert_eq!(plan["result"]["changes"][1]["after"], "app");
    fs::write(
        root.join("AGENTS.md"),
        "```yaml\napp:\n  bundle_id: org.example.legacy\n```\n",
    )
    .unwrap();
    run(&root, "config", &["migrate", "--plan"], 3);
    assert_eq!(fs::read_to_string(file).unwrap(), original);
}

#[test]
fn independent_local_checks_do_not_materialize_missing_app_inputs() {
    let t = studio();
    let root = t.path().join("app");
    init(&root, "--execute", 0);
    let before = fs::read(root.join("biner.toml")).unwrap();
    let audit = run(&root, "localization", &["audit"], 3);
    assert_eq!(audit["failure"]["code"], "localization_missing");
    let qa = run(&root, "qa", &["--audit"], 3);
    assert_eq!(qa["failure"]["code"], "qa_audit_missing");
    assert_eq!(qa["result"]["built"], false);
    assert_eq!(fs::read(root.join("biner.toml")).unwrap(), before);
    assert!(!root.join("biner.automation.toml").exists());
    assert!(!root.join("project.yml").exists());
    assert!(!root.join(".git").exists());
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
