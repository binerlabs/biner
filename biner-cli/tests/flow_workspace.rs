use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_biner");
fn invoke(root: &Path, args: &[&str], code: i32) -> Value {
    let out = Command::new(BIN)
        .current_dir(root)
        .args(args)
        .arg("--json")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "{args:?}: {} {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(out.stdout.last(), Some(&b'\n'));
    assert_eq!(out.stdout.iter().filter(|b| **b == b'\n').count(), 1);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["schema"], 1);
    v
}
fn ok(r: &Path, args: &[&str]) -> Value {
    invoke(r, args, 0)
}
fn next(r: &Path) -> Value {
    ok(r, &["next"])
}
fn init(r: &Path) {
    ok(
        r,
        &[
            "init",
            "--name",
            "Fixture",
            "--platform",
            "web",
            "--execute",
        ],
    );
}
fn make(r: &Path, id: &str) {
    ok(
        r,
        &[
            "sprint",
            "new",
            id,
            "--goal",
            "Stable import",
            "--task",
            "Import",
            "--task",
            "Export",
            "--task-kind",
            "logic",
            "--task-kind",
            "export",
            "--depends",
            "02:01",
        ],
    );
}
fn start(r: &Path, id: &str) {
    ok(r, &["sprint", "start", id]);
}
fn record(r: &Path, level: &str, path: &str, pass: bool) {
    fs::write(
        r.join(path),
        if pass {
            "checked: fixture bounds"
        } else {
            "failure: mismatched bounds"
        },
    )
    .unwrap();
    invoke(
        r,
        &[
            level,
            if level == "task" { "verify" } else { "advance" },
            "--command",
            "fixture-check",
            "--outcome",
            if pass { "bounds matched" } else { "mismatch" },
            "--exit-code",
            if pass { "0" } else { "1" },
            "--evidence",
            path,
        ],
        if pass { 0 } else { 1 },
    );
}
#[test]
fn a01_a02_empty_sibling_boundaries_and_exact_target() {
    let d = tempfile::tempdir().unwrap();
    let studio = d.path().canonicalize().unwrap();
    let blank = studio.join("blank");
    fs::create_dir(&blank).unwrap();
    let app = studio.join("デモ project");
    let nested = app.join("src/feature");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        studio.join("biner.toml"),
        "schema_version=1\nscope='studio'\n",
    )
    .unwrap();
    init(&app);
    assert_eq!(next(&app)["can_resume"], false);
    make(&app, "001");
    start(&app, "001");
    let v = next(&blank);
    assert_eq!(v["project_state"], "empty");
    assert_eq!(v["can_resume"], false);
    assert_eq!(fs::read_dir(&blank).unwrap().count(), 0);
    assert_eq!(next(&studio)["sprint_id"], Value::Null);
    assert_eq!(next(&nested)["revision"], next(&app)["revision"]);
    assert_eq!(
        ok(&app, &["next", "--project", blank.to_str().unwrap()])["root"],
        json!(blank)
    );
    fs::write(nested.join(".git"), "gitdir: elsewhere").unwrap();
    assert_eq!(next(&nested)["project_state"], "empty");
    fs::write(nested.join("biner.toml"), "[integrations]\n").unwrap();
    assert_eq!(next(&nested)["project_state"], "configured");
    fs::write(nested.join("biner.toml"), "[unrecognized]\n").unwrap();
    assert_eq!(invoke(&nested, &["next"], 3)["project_state"], "invalid");
}
#[test]
fn a03_missing_malformed_duplicate_and_unsafe_never_resume() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    init(r);
    make(r, "001");
    start(r, "001");
    let dir = r.join("docs/sprints/001");
    for name in ["SPEC.md", "tasks/01-import.md"] {
        let file = dir.join(name);
        let data = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        let ctx = invoke(r, &["next"], 3);
        assert!(ctx["blockers"].to_string().contains(name));
        assert_eq!(ctx["can_resume"], false);
        assert!(!file.exists());
        fs::write(file, data).unwrap()
    }
    let file = dir.join("STATE.json");
    let bytes = fs::read(&file).unwrap();
    fs::write(&file, "{").unwrap();
    assert_eq!(invoke(r, &["next"], 3)["can_resume"], false);
    for (field, val) in [
        ("/schema", json!(7)),
        ("/id", json!("other")),
        ("/tasks/1/file", json!("tasks/01-import.md")),
        ("/tasks/1/file", json!("../outside.md")),
        ("/tasks/1/status", json!("doing")),
        ("/tasks/0/depends_on", json!(["02"])),
    ] {
        let mut state: Value = serde_json::from_slice(&bytes).unwrap();
        *state.pointer_mut(field).unwrap() = val;
        fs::write(&file, state.to_string()).unwrap();
        assert_eq!(invoke(r, &["next"], 3)["implementation_authorized"], false)
    }
    fs::write(&file, bytes).unwrap();
    let link = dir.join("tasks/01-import.md");
    fs::remove_file(&link).unwrap();
    symlink(r.join("AGENTS.md"), link).unwrap();
    assert_eq!(invoke(r, &["next"], 3)["can_resume"], false);
}
#[test]
fn a04_a13_interrupt_fix_recover_hold_close_without_delivery() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    init(r);
    make(r, "001");
    assert_eq!(next(r)["can_resume"], false);
    start(r, "001");
    assert_eq!(next(r)["implementation_authorized"], false);
    ok(r, &["task", "start"]);
    assert_eq!(next(r)["implementation_authorized"], true);
    invoke(r, &["task", "accept"], 3);
    record(r, "task", "first.log", false);
    invoke(r, &["task", "accept"], 3);
    record(r, "task", "first.log", true);
    assert_eq!(next(r)["implementation_authorized"], false);
    fs::write(r.join("first.log"), "changed").unwrap();
    invoke(r, &["task", "accept"], 3);
    record(r, "task", "first.log", true);
    ok(r, &["task", "accept"]);
    invoke(r, &["task", "accept"], 3);
    assert_eq!(next(r)["task_id"], "02");
    ok(
        r,
        &[
            "sprint",
            "replan",
            "001",
            "--task",
            "02",
            "--title",
            "Export frames",
            "--brief",
            "Verify frame edges",
        ],
    );
    ok(r, &["task", "start"]);
    ok(r, &["sprint", "pause"]);
    ok(
        r,
        &[
            "sprint",
            "new",
            "urgent",
            "--kind",
            "bug-fix",
            "--goal",
            "Restore bounds",
            "--task",
            "Guard empty image",
        ],
    );
    start(r, "urgent");
    assert_eq!(next(r)["task_kind"], "bug-fix");
    ok(r, &["task", "start"]);
    record(r, "task", "fix.log", true);
    ok(r, &["task", "accept"]);
    assert_eq!(next(r)["phase"], "qa");
    record(r, "sprint", "qa.log", false);
    assert_eq!(next(r)["phase"], "qa");
    invoke(r, &["sprint", "complete", "--outcome", "hold"], 3);
    record(r, "sprint", "qa.log", true);
    assert_eq!(next(r)["phase"], "review");
    ok(r, &["sprint", "advance", "--outcome", "Reviewed scope"]);
    assert_eq!(next(r)["phase"], "release");
    ok(r, &["sprint", "hold"]);
    assert_eq!(invoke(r, &["next"], 3)["project_state"], "conflict");
    ok(r, &["sprint", "resume", "urgent"]);
    fs::write(r.join("qa.log"), "different").unwrap();
    assert_eq!(invoke(r, &["next"], 3)["can_resume"], false);
    ok(
        r,
        &[
            "sprint",
            "reopen-qa",
            "--reason",
            "Refresh regression evidence",
        ],
    );
    record(r, "sprint", "qa.log", true);
    ok(
        r,
        &[
            "sprint",
            "complete",
            "--outcome",
            "Closed locally without publication",
        ],
    );
    assert_eq!(next(r)["project_state"], "paused");
    assert_eq!(next(r)["implementation_authorized"], false);
    ok(r, &["sprint", "resume"]);
    let v = next(r);
    assert_eq!(v["task_id"], "02");
    assert_eq!(v["task_title"], "Export frames");
    assert_eq!(v["progress"]["verified"], 1);
    assert_eq!(v["implementation_authorized"], true);
    assert_eq!(
        ok(r, &["sprint", "show"])["sprint"]["tasks"][0]["result"]["evidence"],
        "first.log"
    );
    make(r, "later");
    assert_eq!(next(r)["sprint_id"], "001");
    let previous = ok(r, &["sprint", "show", "urgent"]);
    let mut iteration = [
        "sprint",
        "new",
        "follow-up",
        "--after",
        "001",
        "--goal",
        "Improve bounds",
        "--task",
        "Check rounding",
    ];
    for invalid in ["001", "later", "missing"] {
        iteration[4] = invalid;
        invoke(r, &iteration, 3);
        assert!(!r.join("docs/sprints/follow-up").exists());
    }
    iteration[4] = "urgent";
    ok(r, &iteration);
    let plan = ok(r, &["sprint", "show", "follow-up"]);
    assert!(plan["spec"].as_str().unwrap().contains("../urgent/SPEC.md"));
    assert_eq!(plan["sprint"]["status"], "planned");
    assert_eq!(plan["sprint"]["tasks"][0]["status"], "todo");
    assert!(plan["sprint"]["qa"].is_null() && plan["sprint"]["tasks"][0]["result"].is_null());
    assert_eq!(
        ok(r, &["sprint", "show", "urgent"])["sprint"],
        previous["sprint"]
    );
    assert_eq!(next(r)["sprint_id"], "001");
}
#[test]
fn a05_a16_conflict_branch_stale_writer_and_interrupted_journal() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    init(r);
    make(r, "one");
    make(r, "two");
    start(r, "one");
    let file = r.join("docs/sprints/two/STATE.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    state["status"] = json!("active");
    fs::write(file, state.to_string()).unwrap();
    assert_eq!(invoke(r, &["next"], 3)["project_state"], "conflict");
    invoke(r, &["task", "start"], 3);
    ok(r, &["sprint", "resume", "two", "--resolve"]);
    let before = next(r);
    fs::write(
        r.join("docs/sprints/two/tasks/01-import.md"),
        "Owner changed brief",
    )
    .unwrap();
    invoke(
        r,
        &[
            "task",
            "start",
            "--revision",
            before["revision"].as_str().unwrap(),
        ],
        3,
    );
    assert_eq!(ok(r, &["task", "show"])["brief"], "Owner changed brief");
    fs::create_dir(r.join(".git")).unwrap();
    fs::write(r.join(".git/HEAD"), "ref: refs/heads/a").unwrap();
    let rev = next(r)["revision"].clone();
    fs::write(r.join(".git/HEAD"), "ref: refs/heads/b").unwrap();
    assert_ne!(next(r)["revision"], rev);
    let pending = r.join(".biner-pending");
    fs::create_dir(&pending).unwrap();
    fs::write(pending.join("0"), "staged").unwrap();
    let after = Sha256::digest(b"staged")
        .iter()
        .fold(String::new(), |mut s, b| {
            use std::fmt::Write;
            write!(s, "{b:02x}").unwrap();
            s
        });
    fs::write(
        pending.join("manifest.json"),
        json!({"schema":1,"entries":[{"path":"docs/PRODUCT.md","before":null,"after":after}]})
            .to_string(),
    )
    .unwrap();
    assert_eq!(invoke(r, &["next"], 3)["can_resume"], false);
    let plan = ok(r, &["workspace", "recover", "--plan"]);
    let apply = [
        "workspace",
        "recover",
        "--execute",
        "--approve",
        plan["approval_digest"].as_str().unwrap(),
    ];
    let product = r.join("docs/PRODUCT.md");
    fs::write(&product, "owner").unwrap();
    invoke(r, &apply, 3);
    assert_eq!(fs::read_to_string(&product).unwrap(), "owner");
    fs::remove_file(&product).unwrap();
    ok(r, &apply);
    assert_eq!(fs::read_to_string(&product).unwrap(), "staged");
    assert_eq!(next(r)["sprint_id"], "two");
}
#[test]
fn migration_preserves_originals_binds_plan_and_maps_single_fixes() {
    for features in [true, false] {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        let base = r.join("docs/mvp-1");
        fs::create_dir_all(base.join("features")).unwrap();
        fs::write(r.join("docs/MVP_FLOW.md"), "Flow").unwrap();
        let spec = base.join("SPEC.md");
        fs::write(&spec, "Goal").unwrap();
        if features {
            for name in ["02-notes.md", "01-files.md"] {
                fs::write(base.join("features").join(name), name).unwrap()
            }
        }
        assert_eq!(next(r)["project_state"], "legacy");
        let args = ["workspace", "migrate", "--plan", "--platform", "web"];
        let plan = ok(r, &args);
        assert!(!r.join("biner.toml").exists());
        let apply = [
            "workspace",
            "migrate",
            "--platform",
            "web",
            "--execute",
            "--approve",
            plan["approval_digest"].as_str().unwrap(),
        ];
        fs::write(&spec, "changed").unwrap();
        invoke(r, &apply, 3);
        fs::write(&spec, "Goal").unwrap();
        ok(r, &apply);
        assert_eq!(fs::read_to_string(&spec).unwrap(), "Goal");
        assert_eq!(next(r)["project_state"], "planned");
        assert_eq!(next(r)["progress"]["total"], if features { 2 } else { 1 });
        invoke(r, &apply, 3);
    }
}
#[test]
fn legacy_v1_fixture_is_readable_but_narrative_cannot_clear_qa() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    init(r);
    let dir = r.join("docs/sprints/001-trace");
    fs::create_dir_all(dir.join("tasks")).unwrap();
    fs::write(dir.join("SPEC.md"), "Check crop, compare and export").unwrap();
    let mut fixture = json!({
        "schema":1,"id":"001-trace","platform":"Web","status":"active","phase":"development",
        "tasks":[
            {"file":"tasks/01-import-and-crop.md","title":"Import and crop","status":"verified","evidence":"Fixture only. Crop bounds matched."},
            {"file":"tasks/02-compare-and-refine.md","title":"Compare and refine","status":"doing"},
            {"file":"tasks/03-export.md","title":"Export","status":"todo"}
        ]
    });
    for task in fixture["tasks"].as_array().unwrap() {
        fs::write(
            dir.join(task["file"].as_str().unwrap()),
            task["title"].as_str().unwrap(),
        )
        .unwrap();
    }
    let state = dir.join("STATE.json");
    fs::write(&state, fixture.to_string()).unwrap();
    let context = next(r);
    assert_eq!(context["task_id"], "02");
    assert_eq!(context["implementation_authorized"], true);
    assert!(context["evidence_gaps"][0].as_str().unwrap().contains("01"));
    for t in fixture["tasks"].as_array_mut().unwrap() {
        t["status"] = json!("verified");
        t["evidence"] = json!("Fixture only");
    }
    fs::write(&state, fixture.to_string()).unwrap();
    assert_eq!(next(r)["phase"], "qa");
    invoke(
        r,
        &["sprint", "advance", "--outcome", "Not real evidence"],
        3,
    );
    assert_eq!(fs::read_to_string(state).unwrap(), fixture.to_string());
}

#[test]
fn mixed_roots_require_a_target_and_do_not_fall_through_to_native_tools() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    ok(r, &["init", "--platform", "mixed", "--execute"]);
    invoke(r, &["build"], 3);
    invoke(
        r,
        &[
            "sprint",
            "new",
            "both",
            "--goal",
            "Separate targets",
            "--task",
            "Check scope",
        ],
        3,
    );
    ok(
        r,
        &[
            "sprint",
            "new",
            "one",
            "--goal",
            "Separate targets",
            "--task",
            "Check scope",
            "--platform",
            "web",
        ],
    );
    start(r, "one");
    assert_eq!(next(r)["platform"], "Web");
    let out = invoke(r, &["deploy", "--target", "ios", "--execute"], 3);
    assert!(out["blockers"][0].as_str().unwrap().contains("Web sprint"));
}

#[test]
fn a15_noninteractive_help_usage_and_contract() {
    let bare = Command::new(BIN).stdin(Stdio::null()).output().unwrap();
    assert_eq!(bare.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bare.stderr).contains("Usage: biner"));
    let invalid = Command::new(BIN)
        .args(["next", "--unknown"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    let version = Command::new(BIN).arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        concat!("biner ", env!("CARGO_PKG_VERSION"))
    );
    let out = Command::new(BIN)
        .args(["capabilities", "--json"])
        .output()
        .unwrap();
    let caps: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(caps["identity"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(caps["schemas"]["next"], 1);
    assert!(
        !caps["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cmd| cmd["name"] == "tui")
    );
    let removed = Command::new(BIN).arg("tui").output().unwrap();
    assert_eq!(removed.status.code(), Some(2));
    assert!(removed.stdout.is_empty());
}
