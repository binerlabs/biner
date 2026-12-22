use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

pub fn cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_biner"))
        .current_dir(root)
        .args(args)
        .arg("--json")
        .output()
        .unwrap()
}

pub fn ok(root: &Path, args: &[&str]) -> Value {
    let result = cli(root, args);
    assert!(
        result.status.success(),
        "{args:?}: {}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

pub fn blocked_next(root: &Path) -> Value {
    let result = cli(root, &["next"]);
    assert_eq!(result.status.code(), Some(3));
    serde_json::from_slice(&result.stdout).unwrap()
}

pub fn blocked(root: &Path, args: &[&str], reason: &str) {
    let result = cli(root, args);
    assert!(
        !result.status.success(),
        "{args:?} unexpectedly succeeded: {}",
        String::from_utf8_lossy(&result.stdout)
    );
    let output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        output.contains(reason),
        "{args:?} should report {reason:?}: {output}"
    );
}

pub fn put(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

pub fn put_json(root: &Path, path: &str, value: &Value) {
    put(root, path, &serde_json::to_string_pretty(value).unwrap());
}

pub fn image(root: &Path, path: &str, size: [u32; 2], shade: u8) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::from_pixel(size[0], size[1], image::Rgb([shade, 125, 200]))
        .save(path)
        .unwrap();
}

pub fn start(root: &Path, surfaces: &[&str]) -> String {
    ok(
        root,
        &[
            "init",
            "--platform",
            "web",
            "--name",
            "Visual Fixture",
            "--execute",
        ],
    );
    let mut args = vec![
        "sprint",
        "new",
        "visual",
        "--goal",
        "Recover from a failed edit",
        "--task",
        "Add safe retry",
        "--task-kind",
        "ui",
    ];
    for surface in surfaces {
        args.extend(["--surface", surface]);
    }
    ok(root, &args);
    ok(root, &["sprint", "start", "visual"]);
    image(root, "source.png", [8, 12], 24);
    let imported = ok(
        root,
        &[
            "refs",
            "add",
            "source.png",
            "--category",
            "mobile-ui",
            "--captured",
            "2026-01-02",
        ],
    );
    let id = imported["imported"][0]["id"].as_str().unwrap();
    ok(root, &["refs", "select", "app-ui", id]);
    ok(root, &["refs", "pin", "app-ui"]);
    ok(root, &["sprint", "advance"]);
    let pinned: Value =
        serde_json::from_slice(&fs::read(root.join("docs/design/REFERENCES.json")).unwrap())
            .unwrap();
    pinned["pins"][0]["path"].as_str().unwrap().to_owned()
}

fn node(id: u8) -> String {
    format!("https://www.figma.com/design/A11Fixture/Editor?node-id=1-{id}")
}

pub fn sample(pin: &str, version: &str) -> Value {
    json!({
        "schema":1,"stage":"sample","version":version,"file":"https://www.figma.com/design/A11Fixture/Editor",
        "representative":node(1),"demanding_state":node(2),"evidence":["evidence/figma.md"],
        "direction":{"observations":{(pin):"Action is adjacent to the affected draft"},"adaptation":"Keep retry visible next to retained input","exclusions":"No borrowed iconography","hierarchy":"Draft, status, action","artwork":"Original field sketch"}
    })
}

pub fn final_design(pin: &str) -> Value {
    let mut value = sample(pin, "Editor 3");
    value["stage"] = json!("final");
    value["delivery"] = json!({
        "typography":"Small body; large title","colors":"Mint retry action","spacing":"8px base","components":"Editable draft and action","variants":"Alert and inline recovery","layout":"Wrap long content","audit":"Recovery connects to retained draft",
        "flows":[{"entry":node(1),"destination":node(2),"back":node(1),"recovery":node(3)}],
        "states":{"loading":{"node":node(4)},"empty":{"node":node(5)},"error":{"node":node(2)},"retry":{"node":node(3)},"permission":{"excluded":"No permissions used"},"long-copy":{"node":node(6)},"purchase":{"excluded":"No purchase in this sprint"}}
    });
    value
}

pub fn design_review(root: &Path, decision: &str, note: &str) -> Value {
    ok(
        root,
        &[
            "design",
            "review",
            "--decision",
            decision,
            "--reviewer",
            "Owner",
            "--evidence",
            "evidence/design-owner.md",
            "--note",
            note,
        ],
    )
}

pub fn submit(root: &Path, value: &Value) -> Value {
    put_json(root, "evidence/handoff.json", value);
    ok(root, &["design", "import", "evidence/handoff.json"])
}

pub fn open_evidence(root: &Path) {
    put(
        root,
        "evidence/figma.md",
        "Figma artifact: original editor draft fixture.\n",
    );
    put(
        root,
        "evidence/design-owner.md",
        "Owner inspected the editor at its target size.\n",
    );
}
