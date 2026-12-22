#[path = "flow_design/fixture.rs"]
mod fixture;

use fixture::*;
use std::fs;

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
