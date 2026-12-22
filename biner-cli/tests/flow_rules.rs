use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(root: &Path, config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_biner"))
        .current_dir(root)
        .env("XDG_CONFIG_HOME", config)
        .args(args)
        .output()
        .unwrap()
}

fn run(root: &Path, config: &Path, args: &[&str]) -> Value {
    let mut json_args = args.to_vec();
    json_args.push("--json");
    let out = cli(root, config, &json_args);
    assert!(
        out.status.success(),
        "{args:?}: {} / {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["schema"], 1);
    assert!(out.stdout.ends_with(b"\n"));
    assert!(
        out.stderr.is_empty(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    value
}

fn fails(root: &Path, config: &Path, args: &[&str], message: &str) {
    let out = cli(root, config, args);
    assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
    let output = [out.stdout, out.stderr].concat();
    let output = String::from_utf8_lossy(&output);
    assert!(output.contains(message), "{args:?}: {output}");
}

fn init(root: &Path, config: &Path, platform: &str) {
    fs::create_dir(root).unwrap();
    run(
        root,
        config,
        &[
            "init",
            "--name",
            "Test Fixture",
            "--platform",
            platform,
            "--execute",
        ],
    );
}

fn record<'a>(value: &'a Value, field: &str, id: &str) -> Option<&'a Value> {
    value[field]
        .as_array()
        .unwrap()
        .iter()
        .find(|rule| rule["id"] == id)
}

#[test]
fn a08_presets_restore_bodies_and_switches_without_touching_another_project() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("first");
    let other = temp.path().join("other");
    let config = temp.path().join("personal");
    init(&root, &config, "web");
    init(&other, &config, "web");
    let body = temp.path().join("rule.md");
    fs::write(
        &body,
        "# Original bug workflow\n\nKeep the reproduced failing input.\n",
    )
    .unwrap();
    let body = body.to_str().unwrap();
    run(
        &root,
        &config,
        &[
            "rules",
            "new",
            "triage",
            "--name",
            "Bug triage",
            "--category",
            "engineering",
            "--task",
            "bug-fix",
            "--platform",
            "web",
            "--file",
            body,
        ],
    );
    run(&root, &config, &["rules", "disable", "triage"]);
    let rule = root.join("docs/rules/engineering/triage.md");
    let original = fs::read_to_string(&rule).unwrap();
    run(&root, &config, &["rules", "preset", "save", "bugs"]);
    fails(
        &root,
        &config,
        &["rules", "preset", "save", "bugs"],
        "Refusing to overwrite",
    );
    let inspect = run(&other, &config, &["rules", "preset", "inspect", "bugs"]);
    assert_eq!(
        record(&inspect, "rules", "triage").unwrap()["enabled"],
        false
    );
    assert!(
        record(&inspect, "rules", "triage").unwrap()["markdown"]
            .as_str()
            .unwrap()
            .contains("Keep the reproduced failing input.")
    );
    assert!(!other.join("docs/rules/engineering/triage.md").exists());

    fs::write(
        body,
        "# Changed bug workflow\n\nKeep a minimized fixture instead.\n",
    )
    .unwrap();
    run(
        &root,
        &config,
        &[
            "rules",
            "edit",
            "triage",
            "--name",
            "Renamed triage",
            "--file",
            body,
        ],
    );
    run(&root, &config, &["rules", "enable", "triage"]);
    let before_preview = fs::read(&rule).unwrap();
    let plan = run(&root, &config, &["rules", "preset", "apply", "bugs"]);
    assert_eq!(plan["applied"], false);
    assert_eq!(fs::read(&rule).unwrap(), before_preview);
    let change = record(&plan, "diff", "triage").unwrap();
    assert_eq!(change["operation"], "update");
    assert_eq!(change["source_changed"], true);
    assert_eq!(change["after_enabled"], false);
    let stale = plan["digest"].as_str().unwrap();
    run(
        &root,
        &config,
        &[
            "rules",
            "edit",
            "triage",
            "--name",
            "Externally changed by owner",
        ],
    );
    fails(
        &root,
        &config,
        &[
            "rules",
            "preset",
            "apply",
            "bugs",
            "--execute",
            "--digest",
            stale,
        ],
        "diff has changed",
    );
    assert!(
        fs::read_to_string(&rule)
            .unwrap()
            .contains("Externally changed by owner")
    );
    let plan = run(&root, &config, &["rules", "preset", "apply", "bugs"]);
    let approved = plan["digest"].as_str().unwrap();
    assert_eq!(
        run(
            &root,
            &config,
            &[
                "rules",
                "preset",
                "apply",
                "bugs",
                "--execute",
                "--digest",
                approved
            ]
        )["applied"],
        true
    );
    assert_eq!(fs::read_to_string(&rule).unwrap(), original);
    let reload = run(
        &root,
        &config,
        &[
            "rules",
            "list",
            "--category",
            "engineering",
            "--search",
            "triage",
        ],
    );
    assert_eq!(
        record(&reload, "rules", "triage").unwrap()["enabled"],
        false
    );
    assert!(!other.join("docs/rules/engineering/triage.md").exists());
    assert_eq!(
        run(&other, &config, &["rules", "preset", "list"])["presets"][0]["name"],
        "bugs"
    );

    fails(
        &root,
        &config,
        &["rules", "disable", "one-task"],
        "mandatory",
    );
    fails(
        &root,
        &config,
        &["rules", "delete", "triage"],
        "was not confirmed",
    );
    assert!(rule.is_file());
    run(&root, &config, &["rules", "delete", "triage", "--confirm"]);
    assert!(!rule.exists());
    assert!(record(&run(&root, &config, &["rules", "list"]), "rules", "triage").is_none());
    assert_eq!(
        record(
            &run(&root, &config, &["rules", "preset", "inspect", "bugs"]),
            "rules",
            "triage"
        )
        .unwrap()["enabled"],
        false
    );
    fails(
        &root,
        &config,
        &["rules", "preset", "delete", "bugs"],
        "confirm deletion",
    );
    run(
        &root,
        &config,
        &["rules", "preset", "delete", "bugs", "--confirm"],
    );
    assert_eq!(
        run(&root, &config, &["rules", "preset", "list"])["presets"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn preset_conflict_blocks_every_change_and_prune_removes_only_optional_rules() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let config = temp.path().join("personal");
    init(&root, &config, "web");
    run(&root, &config, &["rules", "preset", "save", "base"]);
    let extra = temp.path().join("body.md");
    fs::write(&extra, "Save a screenshot for the owner.").unwrap();
    run(
        &root,
        &config,
        &[
            "rules",
            "new",
            "extra-qa",
            "--name",
            "Extra QA",
            "--category",
            "testing",
            "--task",
            "qa",
            "--file",
            extra.to_str().unwrap(),
        ],
    );
    run(
        &root,
        &config,
        &[
            "rules",
            "edit",
            "one-task",
            "--name",
            "Local mandatory policy",
        ],
    );
    let plan = run(
        &root,
        &config,
        &["rules", "preset", "apply", "base", "--prune"],
    );
    assert_eq!(plan["conflict"], true);
    assert_eq!(
        record(&plan, "diff", "one-task").unwrap()["operation"],
        "conflict"
    );
    assert_eq!(
        record(&plan, "diff", "extra-qa").unwrap()["operation"],
        "remove"
    );
    let digest = plan["approval_digest"].as_str().unwrap();
    fails(
        &root,
        &config,
        &[
            "rules",
            "preset",
            "apply",
            "base",
            "--prune",
            "--execute",
            "--approve",
            digest,
        ],
        "mandatory project rule",
    );
    assert!(root.join("docs/rules/testing/extra-qa.md").is_file());

    run(
        &root,
        &config,
        &[
            "rules",
            "edit",
            "one-task",
            "--name",
            "One authorized task per session",
        ],
    );
    let plan = run(
        &root,
        &config,
        &["rules", "preset", "apply", "base", "--prune"],
    );
    assert_eq!(plan["conflict"], false);
    let digest = plan["approval_digest"].as_str().unwrap();
    run(
        &root,
        &config,
        &[
            "rules",
            "preset",
            "apply",
            "base",
            "--prune",
            "--execute",
            "--approve",
            digest,
        ],
    );
    assert!(!root.join("docs/rules/testing/extra-qa.md").exists());
    assert!(root.join("docs/rules/general/one-task.md").is_file());
}

#[test]
fn a09_what_if_matrix_agrees_between_preview_resolution_and_prompt() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let config = temp.path().join("personal");
    init(&root, &config, "web");
    for (task, platform, included, excluded, reason) in [
        (
            "figma-design",
            "web",
            "figma-components",
            "reusable-components",
            "task kind",
        ),
        (
            "figma-audit",
            "web",
            "figma-components",
            "playwright",
            "task kind",
        ),
        (
            "ui",
            "web",
            "reusable-components",
            "figma-components",
            "task kind",
        ),
        (
            "logic",
            "web",
            "regression-testing",
            "export-fidelity",
            "task kind",
        ),
        (
            "export",
            "web",
            "export-fidelity",
            "regression-testing",
            "task kind",
        ),
        (
            "bug-fix",
            "web",
            "regression-testing",
            "export-fidelity",
            "task kind",
        ),
        ("qa", "web", "playwright", "ios-simulator", "platform"),
        ("qa", "ios", "ios-simulator", "playwright", "platform"),
        (
            "release",
            "web",
            "release-review",
            "playwright",
            "task kind",
        ),
    ] {
        let resolve = run(
            &root,
            &config,
            &["rules", "resolve", "--task", task, "--platform", platform],
        );
        let preview = run(
            &root,
            &config,
            &["rules", "preview", "--task", task, "--platform", platform],
        );
        assert_eq!(resolve["required_files"], preview["required_files"]);
        assert_eq!(resolve["skipped"], preview["skipped"]);
        assert_eq!(resolve["implementation_authorized"], false);
        let matching = record(&resolve, "read_by_omp", included).unwrap();
        assert!(
            resolve["required_files"]
                .as_array()
                .unwrap()
                .contains(&matching["path"])
        );
        let skipped = record(&resolve, "skipped", excluded).unwrap();
        assert!(skipped["reason"].as_str().unwrap().contains(reason));
        let text = resolve["text"].as_str().unwrap();
        let (active, skipped_text) = text.split_once("\nSkipped:\n").unwrap();
        assert!(active.contains(matching["path"].as_str().unwrap()));
        assert!(!active.contains(skipped["path"].as_str().unwrap()));
        assert!(skipped_text.contains(skipped["reason"].as_str().unwrap()));
        assert!(!text.contains("Exercise the observable failure"));
    }
    assert!(
        !config.exists(),
        "preview must not create a global config directory"
    );
}

#[test]
fn a16_reopened_live_context_reads_external_rule_changes_and_rejects_bad_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let config = temp.path().join("personal");
    let empty = temp.path().join("empty");
    fs::create_dir(&empty).unwrap();
    let preview = run(&empty, &config, &["rules", "resolve"]);
    assert_eq!(preview["required_files"], serde_json::json!([]));
    assert!(fs::read_dir(&empty).unwrap().next().is_none());
    init(&root, &config, "web");
    run(
        &root,
        &config,
        &[
            "sprint",
            "new",
            "repair",
            "--goal",
            "Fix checkout",
            "--task",
            "Fix totals",
            "--kind",
            "bug-fix",
            "--capability",
            "trace",
        ],
    );
    run(&root, &config, &["sprint", "start", "repair"]);
    let file = root.join("docs/rules/general/visitor.md");
    let rule = "---\nid: visitor\nname: Visitor rule\ncategory: general\ntask_kinds: [bug-fix]\nplatform: web\ncapabilities: [trace]\n---\n\nKeep the input trace for this regression.\n";
    fs::write(&file, rule).unwrap();
    let before = run(&root, &config, &["rules", "resolve"]);
    assert_eq!(before["task_kind"], "bug-fix");
    assert!(record(&before, "read_by_omp", "visitor").is_some());
    assert!(
        before["entry_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path.as_str().unwrap().contains("/tasks/01-"))
    );
    assert!(
        !before["text"]
            .as_str()
            .unwrap()
            .contains("Keep the input trace")
    );
    assert_eq!(
        run(
            &root,
            &config,
            &["rules", "resolve", "--capability", "different"]
        )["what_if"],
        true
    );
    let rev = run(&root, &config, &["next"])["revision"].clone();
    fs::write(&file, rule.replace("[bug-fix]", "[qa]")).unwrap();
    let after = run(&root, &config, &["rules", "resolve"]);
    assert!(record(&after, "read_by_omp", "visitor").is_none());
    assert!(
        record(&after, "skipped", "visitor").unwrap()["reason"]
            .as_str()
            .unwrap()
            .contains("task kind")
    );
    assert_ne!(run(&root, &config, &["next"])["revision"], rev);

    fs::write(&file, rule.replace("[bug-fix]", "[all, qa]")).unwrap();
    fails(&root, &config, &["rules", "resolve"], "or just [all]");
    fs::write(
        &file,
        rule.replace("platform: web", "platform: unsupported"),
    )
    .unwrap();
    fails(&root, &config, &["rules", "resolve"], "visitor.md");
    fs::write(&file, rule).unwrap();
    let duplicate = root.join("docs/rules/testing/visitor.md");
    fs::write(
        &duplicate,
        rule.replace("category: general", "category: testing"),
    )
    .unwrap();
    fails(
        &root,
        &config,
        &["rules", "list"],
        "duplicate rule ID visitor",
    );
    assert!(duplicate.is_file());
    assert_eq!(fs::read_to_string(&file).unwrap(), rule);
}
