#[path = "flow_design/fixture.rs"]
mod fixture;

use fixture::*;
use serde_json::{Value, json};
use std::path::Path;

const SURFACES: &[&str] = &[
    "app-ui",
    "app-icon",
    "app-store-screenshots",
    "landing-page",
    "illustrations",
    "onboarding",
    "paywall",
];

fn review(root: &Path, surface: &str, practice: bool) {
    let mut args = vec![
        "quality",
        "review",
        surface,
        "--decision",
        "pass",
        "--reviewer",
        "Owner",
        "--evidence",
        "evidence/visual-review.md",
        "--note",
        "Checked the checklist at the target size and followed the recovery paths.",
    ];
    if practice {
        args.push("--practice");
    }
    let response = ok(root, &args);
    assert_eq!(response["mode"], if practice { "practice" } else { "real" });
}

fn status<'a>(results: &'a Value, id: &str) -> &'a Value {
    &results["surfaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap()["status"]
}

#[test]
fn a12_practice_isolated_qa_and_release_checks_reopen_only_for_changed_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "evidence/visual-review.md",
        "Owner review: approved visual differences and same-build evidence.\n",
    );
    let standards = ok(root, &["quality", "standards"]);
    assert_eq!(
        standards["surfaces"].as_array().unwrap().len(),
        SURFACES.len()
    );
    assert!(!root.join("docs/standards").exists());
    ok(root, &["quality", "standards", "--write"]);
    for surface in SURFACES {
        let view = ok(root, &["quality", "study", surface, "--export"]);
        let paths = view["paths"].as_array().unwrap();
        let before = std::fs::read_to_string(root.join(paths[0].as_str().unwrap())).unwrap();
        let after = std::fs::read_to_string(root.join(paths[1].as_str().unwrap())).unwrap();
        assert_ne!(before, after);
        assert!(after.contains(&format!(
            "width=\"{}\" height=\"{}\"",
            view["study"]["width"], view["study"]["height"]
        )));
        review(root, surface, true);
        let standard = ok(root, &["quality", "standards", surface]);
        assert_eq!(standard["history"][0]["practice"], true);
    }

    let pin = start(root, &SURFACES[..3]);
    open_evidence(root);
    submit(root, &sample(&pin, "Sample 2"));
    design_review(root, "approve", "Sample and demanding state reviewed");
    ok(
        root,
        &["sprint", "advance", "--outcome", "Representative approved"],
    );
    ok(
        root,
        &["sprint", "advance", "--outcome", "Prototype connected"],
    );
    submit(root, &final_design(&pin));
    design_review(root, "approve", "Final design audit and recovery reviewed");
    ok(root, &["sprint", "advance", "--outcome", "Audit approved"]);

    ok(root, &["task", "start"]);
    put(
        root,
        "evidence/task-result.log",
        "PASS retry restores unsaved draft\n",
    );
    ok(
        root,
        &[
            "task",
            "verify",
            "--command",
            "pnpm test:retry",
            "--outcome",
            "Draft recovered",
            "--evidence",
            "evidence/task-result.log",
            "--exit-code",
            "0",
        ],
    );
    ok(root, &["task", "accept"]);
    assert_eq!(ok(root, &["next"])["phase"], "qa");
    put(
        root,
        "evidence/qa.log",
        "PASS retry, clipping, and focus regression fixture\n",
    );
    ok(
        root,
        &[
            "sprint",
            "advance",
            "--command",
            "pnpm test:qa",
            "--outcome",
            "QA passed",
            "--evidence",
            "evidence/qa.log",
            "--exit-code",
            "0",
        ],
    );
    assert_eq!(ok(root, &["next"])["phase"], "review");

    put(root, "evidence/ui-build.txt", "web editor build 1\n");
    put(
        root,
        "evidence/store-build.txt",
        "iOS listing source build 1\n",
    );
    image(root, "evidence/editor.png", [320, 240], 24);
    image(root, "evidence/icon.png", [64, 64], 24);
    image(root, "evidence/source-capture.png", [320, 240], 24);
    image(root, "evidence/store-en.png", [1320, 2868], 24);
    put_json(
        root,
        "docs/standards/INPUTS.json",
        &json!({"schema":1,"surfaces":{
            "app-ui":{"variants":{"mobile-en":{"size":[320,240],"source":"Editor retry","locale":"en-US","figma_revision":"Editor 3","build":{"id":"web-1","receipt":"evidence/ui-build.txt"},"files":[{"path":"evidence/editor.png","kind":"capture"}]}}},
            "app-icon":{"variants":{"small":{"size":[64,64],"source":"Original field icon","files":[{"path":"evidence/icon.png","kind":"export"}]}}},
            "app-store-screenshots":{"variants":{"iphone-en":{"size":[1320,2868],"source":"Editor storefront story","locale":"en-US","build":{"id":"ios-1","receipt":"evidence/store-build.txt"},"apple":{"device":"iPhone 6.9-inch","checked_on":"2026-12-22"},"files":[{"path":"evidence/store-en.png","kind":"export"},{"path":"evidence/source-capture.png","kind":"capture"}]}}}
        }}),
    );
    ok(root, &["quality", "preflight"]);
    blocked(
        root,
        &["sprint", "advance", "--outcome", "Try after practice only"],
        "No real review recorded",
    );
    for surface in &SURFACES[..3] {
        review(root, surface, false);
    }
    ok(
        root,
        &[
            "sprint",
            "advance",
            "--outcome",
            "Real release review approved",
        ],
    );
    assert_eq!(ok(root, &["next"])["phase"], "release");

    put(root, "evidence/ui-build.txt", "web editor build 2\n");
    let reviews = ok(root, &["quality", "show"]);
    assert_eq!(status(&reviews, "app-ui"), "pending");
    assert_eq!(status(&reviews, "app-icon"), "pass");
    assert_eq!(status(&reviews, "app-store-screenshots"), "pass");
    image(root, "evidence/store-en.png", [1320, 2868], 25);
    let reviews = ok(root, &["quality", "show"]);
    assert_eq!(status(&reviews, "app-store-screenshots"), "pending");
    assert_eq!(status(&reviews, "app-icon"), "pass");
    let next = blocked_next(root);
    assert_eq!(next["blocked"], true);
    assert!(
        next["blockers"][0]
            .as_str()
            .unwrap()
            .contains("app-store-screenshots")
    );
}
