#[path = "flow_design/fixture.rs"]
mod fixture;

use fixture::*;
use std::fs;

#[test]
fn optional_images_never_bypass_design_review_or_inherit_unrelated_pins() {
    for source in ["scratch", "existing"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        ok(root, &["init", "--platform", "web", "--execute"]);
        ok(
            root,
            &[
                "sprint",
                "new",
                "visual",
                "--task",
                "Edit",
                "--goal",
                "New direction",
                "--surface",
                "app-icon",
            ],
        );
        ok(root, &["sprint", "start", "visual"]);
        blocked(root, &["sprint", "advance"], "Collect references");
        blocked(
            root,
            &["sprint", "advance", "--design-source", "existing"],
            "Figma",
        );
        blocked(
            root,
            &[
                "sprint",
                "advance",
                "--design-source",
                "existing",
                "--figma",
                "https://example.org/design/test",
            ],
            "Figma",
        );
        ok(
            root,
            &[
                "sprint",
                "surfaces",
                "--surface",
                "app-ui",
                "--surface",
                "app-icon",
            ],
        );
        image(root, "old.png", [12, 12], 40);
        let imported = ok(root, &["refs", "add", "old.png", "--category", "app-ui"]);
        ok(
            root,
            &[
                "refs",
                "select",
                "app-ui",
                imported["imported"][0]["id"].as_str().unwrap(),
            ],
        );
        let pins = ok(root, &["refs", "pin", "app-ui"]);
        let path = pins["pins"][0]["path"].as_str().unwrap();
        fs::remove_file(root.join(path)).unwrap();
        let mut args = vec!["sprint", "advance", "--design-source", source];
        if source == "existing" {
            args.extend(["--figma", "https://www.figma.com/design/A11Fixture/Editor"]);
        }
        ok(root, &args);
        ok(root, &["sprint", "pause"]);
        ok(root, &["sprint", "resume", "visual"]);
        let state = ok(root, &["next"]);
        assert_eq!(state["phase"], "design");
        assert_eq!(state["design_source"], source);
        assert!(
            !state["required_files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p == path)
        );
        let brief = ok(root, &["design", "brief"]);
        assert!(
            brief["text"]
                .as_str()
                .unwrap()
                .contains(if source == "scratch" {
                    "from scratch"
                } else {
                    "A11Fixture"
                })
        );
        blocked(root, &["sprint", "surfaces", "--none"], "before design");
        blocked(
            root,
            &["sprint", "advance", "--outcome", "Not reviewed"],
            "representative",
        );
        open_evidence(root);
        let mut handoff = sample(path, "Initial");
        handoff["direction"]["observations"] = serde_json::json!({});
        if source == "existing" {
            let mut wrong = handoff.clone();
            wrong["file"] = serde_json::json!("https://www.figma.com/design/Another/Editor");
            put_json(root, "evidence/wrong.json", &wrong);
            blocked(
                root,
                &["design", "import", "evidence/wrong.json"],
                "existing Figma file",
            );
        }
        submit(root, &handoff);
        design_review(root, "approve", "Checked the sample and its error state");
        ok(root, &["sprint", "advance", "--outcome", "Sample approved"]);
        assert_eq!(ok(root, &["next"])["phase"], "prototype");
    }
}

#[test]
fn mistaken_visual_scope_can_be_corrected_before_starting_work() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    ok(root, &["init", "--platform", "web", "--execute"]);
    ok(
        root,
        &[
            "sprint",
            "new",
            "logic",
            "--task",
            "Parse",
            "--goal",
            "Nonvisual",
            "--surface",
            "app-icon",
        ],
    );
    ok(root, &["sprint", "start"]);
    ok(root, &["sprint", "surfaces", "--none"]);
    assert_eq!(ok(root, &["next"])["phase"], "development");
    ok(root, &["task", "start"]);
    blocked(
        root,
        &["sprint", "surfaces", "--surface", "app-ui"],
        "before design",
    );
}

#[test]
fn a11_scoped_handoff_revision_recovery_and_explicit_advance() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let pin = start(root, &["app-ui"]);
    open_evidence(root);

    let brief = ok(root, &["design", "brief"]);
    let text = brief["text"].as_str().unwrap();
    assert!(text.contains("docs/sprints/visual/SPEC.md") && text.contains(&pin));
    assert!(!root.join("docs/design/HANDOFF.json").exists());
    submit(root, &sample(&pin, "Sample 1"));
    design_review(
        root,
        "revise",
        "Show retained draft and a visible recovery action",
    );
    let text = ok(root, &["design", "brief"])["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        text.contains("Show retained draft and a visible recovery action")
            && text.contains("node-id=1-2")
    );

    submit(root, &sample(&pin, "Sample 2"));
    design_review(
        root,
        "approve",
        "Checked the demanding state at target size",
    );
    ok(
        root,
        &["sprint", "advance", "--outcome", "Representative approved"],
    );
    ok(
        root,
        &["sprint", "advance", "--outcome", "Prototype connected"],
    );
    blocked(
        root,
        &["sprint", "advance", "--outcome", "Not ready"],
        "not approved",
    );

    let mut incomplete = final_design(&pin);
    incomplete["delivery"]["states"]
        .as_object_mut()
        .unwrap()
        .remove("retry");
    put_json(root, "evidence/handoff.json", &incomplete);
    blocked(
        root,
        &["design", "import", "evidence/handoff.json"],
        "retry state",
    );
    assert_eq!(ok(root, &["design", "show"])["status"], "sample-approved");

    submit(root, &final_design(&pin));
    let state_path = root.join("docs/sprints/visual/STATE.json");
    let state = fs::read(&state_path).unwrap();
    design_review(
        root,
        "approve",
        "Compared approved frames and verified recovery links",
    );
    assert_eq!(state, fs::read(&state_path).unwrap());
    assert_eq!(ok(root, &["next"])["implementation_authorized"], false);
    let handoff = ok(root, &["design", "brief"]);
    let handoff = handoff["text"].as_str().unwrap();
    for path in [
        "docs/design/DESIGN_DIRECTION.md",
        "docs/design/DESIGN_SYSTEM.md",
        &pin,
    ] {
        assert!(handoff.contains(path));
    }
    let system = fs::read_to_string(root.join("docs/design/DESIGN_SYSTEM.md")).unwrap();
    assert!(system.contains("Mint retry action") && system.contains("node-id=1-3"));
    let show = ok(root, &["design", "show"]);
    assert_eq!(show["history"].as_array().unwrap().len(), 3);
    assert_eq!(show["status"], "approved");
    ok(root, &["sprint", "advance", "--outcome", "Audit approved"]);
    assert_eq!(ok(root, &["next"])["phase"], "development");

    put(
        root,
        "evidence/figma.md",
        "A different design evidence artifact.\n",
    );
    assert_eq!(ok(root, &["design", "show"])["status"], "stale");
    assert_eq!(blocked_next(root)["implementation_authorized"], false);
}
