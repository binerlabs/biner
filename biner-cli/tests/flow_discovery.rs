use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_biner"))
        .current_dir(root)
        .env("BINER_CLIPBOARD", "/usr/bin/false")
        .args(args)
        .arg("--json")
        .output()
        .unwrap()
}

fn json(output: &Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn call(root: &Path, args: &[&str]) -> Value {
    json(&run(root, args), 0)
}

#[test]
fn next_suggests_previews_without_adopting_files_or_overriding_a_decision() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    for (file, expected) in [
        ("PRODUCT_BLUEPRINT.md", "biner import --existing"),
        ("SPEC.md", "biner workspace inspect"),
        ("HANDOFF.md", "biner import HANDOFF.md"),
    ] {
        fs::write(root.join(file), "# Research\n").unwrap();
        let next = call(root, &["next"]);
        assert_eq!(next["invocation"], expected);
        assert_eq!(next["implementation_authorized"], false);
        assert!(next["decision"].is_null());
        assert!(!root.join("docs").exists());
    }
    call(root, &["import", "--decision", "stop", "--execute"]);
    assert!(call(root, &["next"])["invocation"].is_null());
}

#[test]
fn empty_discovery_and_owner_decisions_in_fresh_processes() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let initial = call(root, &["discover", "--copy"]);
    assert_eq!(initial["mode"], "no-idea");
    assert_eq!(initial["preferences"]["platform"], "open");
    assert_eq!(initial["clipboard"]["copied"], false);
    let prompt = initial["prompt"].as_str().unwrap();
    for phrase in [
        "can actually contact",
        "observed spending",
        "contrary evidence",
        "dated links",
        "never approval",
    ] {
        assert!(prompt.contains(phrase), "{phrase}");
    }
    assert!(fs::read_dir(root).unwrap().next().is_none());

    let edited = call(
        root,
        &[
            "discover",
            "--mode",
            "known-problem",
            "--market",
            "Canada",
            "--reach",
            "Three local studios by email",
            "--save-preferences",
            "--output",
            "prompt.md",
        ],
    );
    assert_eq!(
        fs::read_to_string(root.join("prompt.md")).unwrap(),
        edited["prompt"].as_str().unwrap()
    );
    let retry = call(root, &["discover"]);
    assert_eq!(retry["preferences"]["market"], "Canada");
    assert_eq!(
        retry["preferences"]["reach"],
        "Three local studios by email"
    );

    for (decision, expected) in [("stop", "STOP"), ("test", "TEST"), ("build", "BUILD")] {
        let value = call(root, &["import", "--decision", decision, "--execute"]);
        assert_eq!(value["decision"], expected);
        assert!(
            value["open_fields"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "audience")
        );
        assert!(!root.join("biner.toml").exists());
        assert!(!root.join("docs/sprints").exists());
    }
}

#[test]
fn handoff_recommendation_conflicts_stale_preview_and_adoption() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let source = "---\nschema: 1\ndecision: BUILD\nfields:\n  idea: Design a better way to triage requests\n---\n# Handoff\n\n## Product Spec\nKeep the first workflow short.\n```sh\ntouch SHOULD-NOT-EXIST\n## Roadmap\n```\n\n## Roadmap\nAn initial test before implementation.\n";
    fs::write(root.join("HANDOFF.md"), source).unwrap();
    fs::write(root.join("PRODUCT_SPEC.md"), "# Approved existing spec\n").unwrap();
    let preview = call(root, &["import", "HANDOFF.md"]);
    assert_eq!(preview["declared_decision"], "BUILD");
    assert!(preview["decision"].is_null());
    assert_eq!(preview["can_apply"], false);
    assert!(!root.join("docs").exists());
    assert!(
        !run(root, &["import", "HANDOFF.md", "--execute"])
            .status
            .success()
    );

    let planned = call(
        root,
        &[
            "import",
            "HANDOFF.md",
            "--decision",
            "build",
            "--file-conflict",
            "PRODUCT_SPEC.md=keep",
        ],
    );
    let digest = planned["digest"].as_str().unwrap();
    fs::write(
        root.join("HANDOFF.md"),
        format!("{source}\nNew observation.\n"),
    )
    .unwrap();
    let stale = run(
        root,
        &[
            "import",
            "HANDOFF.md",
            "--decision",
            "build",
            "--file-conflict",
            "PRODUCT_SPEC.md=keep",
            "--execute",
            "--digest",
            digest,
        ],
    );
    assert!(!stale.status.success());
    assert!(!root.join("docs").exists());

    let applied = call(
        root,
        &[
            "import",
            "HANDOFF.md",
            "--decision",
            "build",
            "--file-conflict",
            "PRODUCT_SPEC.md=keep",
            "--execute",
        ],
    );
    assert_eq!(applied["decision"], "BUILD");
    assert!(
        applied["open_fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "payer")
    );
    assert_eq!(
        fs::read_to_string(root.join("PRODUCT_SPEC.md")).unwrap(),
        "# Approved existing spec\n"
    );
    assert!(!root.join("docs/PRODUCT.md").exists());
    assert!(!root.join("SHOULD-NOT-EXIST").exists());
    assert!(
        fs::read_to_string(root.join("docs/ROADMAP.md"))
            .unwrap()
            .contains("An initial test")
    );
    assert!(!root.join("docs/discovery/HANDOFF.md").exists());

    fs::write(
        root.join("HANDOFF.md"),
        source.replace(
            "Design a better way to triage requests",
            "Keep the existing triage and improve reporting",
        ),
    )
    .unwrap();
    let conflict = call(
        root,
        &[
            "import",
            "HANDOFF.md",
            "--decision",
            "test",
            "--conflict",
            "keep",
        ],
    );
    assert_eq!(conflict["fields"][0]["status"], "conflict");
    assert_eq!(conflict["can_apply"], false);
    call(
        root,
        &[
            "import",
            "HANDOFF.md",
            "--decision",
            "test",
            "--conflict",
            "keep",
            "--field-conflict",
            "keep",
            "--execute",
        ],
    );
    let validation = call(root, &["prompts", "validation"]);
    let prompt = validation["prompt"].as_str().unwrap();
    assert!(prompt.contains("Design a better way to triage requests"));
    assert!(!prompt.contains("improve reporting"));

    let existing = TempDir::new().unwrap();
    let root = existing.path();
    for name in [
        "MARKET_DISCOVERY.md",
        "PRODUCT_BLUEPRINT.md",
        "APP_IDENTITY.md",
        "PRODUCT_SPEC.md",
        "MVP_FLOW.md",
    ] {
        fs::write(root.join(name), format!("# {name}\nApproved material.\n")).unwrap();
    }
    let adopted = call(root, &["import", "--existing", "--execute"]);
    assert!(adopted["decision"].is_null());
    assert_eq!(adopted["files"].as_array().unwrap().len(), 5);
    assert!(!root.join("docs/PRODUCT.md").exists());
    assert!(!root.join("biner.workflow.json").exists());
}

#[test]
fn edited_library_resolves_required_inputs_without_losing_output() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let missing = json(
        &run(
            root,
            &["prompts", "validation", "--output", "should-not-exist.md"],
        ),
        1,
    );
    assert_eq!(missing["missing_inputs"], serde_json::json!(["idea"]));
    assert!(!root.join("should-not-exist.md").exists());
    let output = call(
        root,
        &["prompts", "--export-library", "docs/prompts/LIBRARY.json"],
    );
    let library_path = root.join(output["output"].as_str().unwrap());
    let mut library: Value = serde_json::from_slice(&fs::read(&library_path).unwrap()).unwrap();
    let validation = library["prompts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|v| v["id"] == "validation")
        .unwrap();
    validation["body"] =
        Value::String("Ask for an observed signal before suggesting a test.".into());
    let discovery = library["prompts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|v| v["id"] == "discovery")
        .unwrap();
    discovery["body"] = Value::String("Prioritize observable weekly pain.".into());
    fs::write(&library_path, serde_json::to_vec(&library).unwrap()).unwrap();
    let discovery = call(root, &["discover"]);
    assert!(
        discovery["prompt"]
            .as_str()
            .unwrap()
            .contains("Prioritize observable weekly pain")
    );
    call(
        root,
        &[
            "import",
            "--decision",
            "test",
            "--field",
            "idea=Reduce missed appointments",
            "--execute",
        ],
    );
    let rendered = call(
        root,
        &[
            "prompts",
            "validation",
            "--copy",
            "--output",
            "validation.md",
        ],
    );
    let prompt = rendered["prompt"].as_str().unwrap();
    assert!(prompt.contains("Ask for an observed signal"));
    assert!(prompt.contains("Reduce missed appointments"));
    assert_eq!(rendered["clipboard"]["copied"], false);
    assert_eq!(
        fs::read_to_string(root.join("validation.md")).unwrap(),
        prompt
    );
}

#[test]
fn guided_target_preview_and_manual_changes_preserve_existing_tables() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("package.json"), r#"{"devDependencies":{"next":"1","@playwright/test":"1"},"scripts":{"build":"secret-value-not-for-tables"}}"#).unwrap();
    fs::write(root.join("pnpm-lock.yaml"), "lockfileVersion: 9\n").unwrap();
    let web = call(
        root,
        &[
            "discover",
            "--setup",
            "--platform",
            "web",
            "--preset",
            "existing",
        ],
    );
    let text = web["text"].as_str().unwrap();
    assert!(text.contains("next") && text.contains("pnpm") && text.contains("Playwright"));
    assert!(!text.contains("secret-value-not-for-tables") && !text.contains("Xcode"));
    assert!(!root.join("docs").exists());
    let ios = call(
        root,
        &[
            "discover",
            "--setup",
            "--platform",
            "ios",
            "--preset",
            "starter",
        ],
    );
    let text = ios["text"].as_str().unwrap();
    assert!(text.contains("Xcode") && !text.contains("Playwright"));

    let tech = root.join("docs/requirements/TECH_STACK.md");
    fs::create_dir_all(tech.parent().unwrap()).unwrap();
    fs::write(&tech, "# Existing tech choices\n").unwrap();
    let args = [
        "discover",
        "--setup",
        "--platform",
        "web",
        "--preset",
        "manual",
        "--select",
        "tech:Framework=Static HTML",
        "--execute",
    ];
    let protected = call(root, &args);
    assert_eq!(protected["tables"][0]["status"], "protected");
    assert_eq!(
        fs::read_to_string(&tech).unwrap(),
        "# Existing tech choices\n"
    );
    let mut replace = args.to_vec();
    replace.push("--replace");
    call(root, &replace);
    assert!(fs::read_to_string(&tech).unwrap().contains("Static HTML"));
    assert!(!root.join("biner.web.json").exists());
}

#[test]
fn implementation_handoff_matches_live_rules_and_authorization() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    call(
        root,
        &[
            "init",
            "--platform",
            "web",
            "--name",
            "Prompt Fixture",
            "--execute",
        ],
    );
    call(
        root,
        &[
            "sprint",
            "new",
            "repair",
            "--goal",
            "Fix an incorrect count",
            "--task",
            "Repair count",
            "--task-kind",
            "bug-fix",
        ],
    );
    call(root, &["sprint", "start", "repair"]);
    let pending = call(root, &["prompts", "implementation"]);
    assert_eq!(pending["rules"]["implementation_authorized"], false);
    assert!(
        pending["prompt"]
            .as_str()
            .unwrap()
            .contains("Implementation authorized: false")
    );
    call(root, &["task", "start"]);
    let handoff = call(root, &["prompts", "implementation"]);
    let resolved = call(root, &["rules", "resolve"]);
    assert_eq!(handoff["rules"]["read_by_omp"], resolved["read_by_omp"]);
    assert_eq!(handoff["rules"]["skipped"], resolved["skipped"]);
    let prompt = handoff["prompt"].as_str().unwrap();
    assert!(prompt.contains("Implementation authorized: true"));
    assert!(prompt.contains("Repair count"));
    for path in resolved["entry_files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
    {
        assert!(prompt.contains(path), "missing entry {path}");
    }
}
