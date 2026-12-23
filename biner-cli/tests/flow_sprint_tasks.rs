use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

fn invoke(root: &Path, args: &[&str], code: i32) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_biner"))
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
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn ok(root: &Path, args: &[&str]) -> Value {
    invoke(root, args, 0)
}

fn init(root: &Path) {
    ok(
        root,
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

fn show(root: &Path, id: &str) -> Value {
    ok(root, &["sprint", "show", id])["sprint"].take()
}

fn record(root: &Path, command: &[&str], file: &str) {
    fs::write(root.join(file), "Fixture check passed").unwrap();
    let mut args = command.to_vec();
    args.extend([
        "--command",
        "fixture-check",
        "--evidence",
        file,
        "--outcome",
        "Fixture verified",
        "--exit-code",
        "0",
    ]);
    ok(root, &args);
}

#[test]
fn three_digit_tasks_keep_their_briefs_dependencies_and_identity_after_moving() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root);
    let titles: Vec<_> = (1..=100).map(|n| format!("Fixture task {n}")).collect();
    let mut args = vec!["sprint", "new", "wide", "--goal", "Verify the full plan"];
    for (i, title) in titles.iter().enumerate() {
        args.extend([
            "--task",
            title.as_str(),
            if i == 0 {
                "--task-kind=export"
            } else {
                "--task-kind="
            },
        ]);
    }
    let manual = "# High-number brief\n\nKeep `offset=100` intact.\n";
    let override_arg = format!("100={manual}");
    args.extend([
        "--depends",
        "100:01",
        "--task-brief",
        &override_arg,
        "--task-acceptance",
        "100=Keep all rows",
    ]);
    let creation = ok(root, &args);
    assert_eq!(creation["sprint"]["tasks"][99]["n"], "100");
    let initial = show(root, "wide");
    assert_eq!(initial["tasks"][0]["kind"], "export");
    assert_eq!(initial["tasks"][99]["kind"], "logic");
    assert_eq!(initial["tasks"][99]["n"], "100");
    assert_eq!(initial["tasks"][99]["brief"], manual);
    assert_eq!(initial["tasks"][99]["acceptance"], json!(["Keep all rows"]));
    invoke(
        root,
        &["sprint", "move-task", "wide", "--task", "100", "--to", "1"],
        3,
    );
    assert_eq!(show(root, "wide"), initial);
    ok(
        root,
        &["sprint", "move-task", "wide", "--task", "100", "--to", "2"],
    );
    let reordered = show(root, "wide");
    assert_eq!(reordered["tasks"][1], initial["tasks"][99]);
    assert_eq!(
        ok(root, &["sprint", "list"])["sprints"][0]["tasks"][1]["n"],
        "100"
    );
    assert_eq!(reordered["tasks"][2]["n"], "02");
    ok(root, &["sprint", "start", "wide"]);
    ok(root, &["task", "start"]);
    record(root, &["task", "verify", "--id", "01"], "first.log");
    ok(root, &["task", "accept"]);
    let next = ok(root, &["next"]);
    assert_eq!(next["task_id"], "100");
    assert_eq!(next["task_depends_on"], json!(["01"]));
    assert_eq!(next["task_acceptance"], json!(["Keep all rows"]));
    assert_eq!(ok(root, &["task", "show"])["brief"], manual);
    ok(root, &["task", "start"]);
    record(root, &["task", "verify", "--id", "100"], "hundred.log");
    ok(root, &["task", "accept"]);
    assert_eq!(ok(root, &["next"])["task_id"], "02");
}

#[test]
fn ongoing_mutations_preserve_manual_briefs_and_never_reuse_deleted_numbers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root);
    ok(
        root,
        &[
            "sprint",
            "new",
            "ongoing",
            "--goal",
            "Edit ongoing work",
            "--task",
            "Import",
            "--task",
            "Export",
            "--task",
            "Validate",
            "--depends",
            "02:01",
        ],
    );
    let dir = root.join("docs/sprints/ongoing");
    invoke(
        root,
        &["sprint", "delete-task", "ongoing", "--task", "01"],
        3,
    );
    ok(root, &["sprint", "start", "ongoing"]);
    ok(root, &["task", "start"]);
    record(root, &["task", "verify"], "pending.log");
    ok(
        root,
        &[
            "sprint",
            "edit-task",
            "ongoing",
            "--task",
            "01",
            "--acceptance",
            "Preserve dates",
            "--acceptance",
            "Preserve offsets",
        ],
    );
    let edited = show(root, "ongoing");
    assert!(edited["tasks"][0]["result"].is_null());
    assert_eq!(edited["tasks"][0]["status"], "doing");
    assert_eq!(
        edited["tasks"][0]["acceptance"],
        json!(["Preserve dates", "Preserve offsets"])
    );
    invoke(root, &["task", "accept"], 3);
    record(root, &["task", "verify"], "pending.log");
    ok(
        root,
        &[
            "sprint",
            "move-task",
            "ongoing",
            "--task",
            "03",
            "--to",
            "1",
        ],
    );
    let moved = show(root, "ongoing");
    assert_eq!(moved["tasks"][1]["n"], "01");
    assert_eq!(moved["tasks"][1]["status"], "todo");
    assert!(moved["tasks"][1]["result"].is_null());
    ok(root, &["sprint", "pause", "ongoing"]);
    let manual = "# Contributor's notes\n\nCheck manually.\n";
    ok(
        root,
        &[
            "sprint",
            "add-task",
            "ongoing",
            "--title",
            "Notes",
            "--brief",
            manual,
            "--task-kind",
            "bug-fix",
            "--acceptance",
            "Keep these notes",
        ],
    );
    let rev = ok(root, &["next"])["revision"].as_str().unwrap().to_owned();
    let manual = format!("{manual}\nAn external editor added this.\n");
    fs::write(dir.join("tasks/04-notes.md"), &manual).unwrap();
    invoke(
        root,
        &[
            "sprint",
            "edit-task",
            "ongoing",
            "--task",
            "04",
            "--brief",
            "Overwrite",
            "--revision",
            &rev,
        ],
        3,
    );
    ok(
        root,
        &[
            "sprint",
            "edit-task",
            "ongoing",
            "--task",
            "04",
            "--title",
            "New title",
            "--acceptance=",
        ],
    );
    let paused = show(root, "ongoing");
    assert_eq!(paused["status"], "paused");
    assert_eq!(paused["tasks"][3]["file"], "tasks/04-notes.md");
    assert_eq!(paused["tasks"][3]["brief"], manual);
    assert_eq!(paused["tasks"][3]["acceptance"], json!([]));
    ok(root, &["sprint", "resume", "ongoing"]);
    ok(
        root,
        &["sprint", "block", "ongoing", "--reason", "Await input"],
    );
    ok(root, &["sprint", "delete-task", "ongoing", "--task", "04"]);
    assert!(!dir.join("tasks/04-notes.md").exists());
    assert_eq!(
        fs::read_to_string(dir.join("archive/tasks/04-notes.md")).unwrap(),
        manual
    );
    fs::write(dir.join("tasks/05-orphan.md"), "An untracked brief").unwrap();
    invoke(
        root,
        &["sprint", "add-task", "ongoing", "--title", "Notes"],
        3,
    );
    assert!(!dir.join("tasks/05-notes.md").exists());
    fs::remove_file(dir.join("tasks/05-orphan.md")).unwrap();
    ok(root, &["sprint", "add-task", "ongoing", "--title", "Notes"]);
    let blocked = show(root, "ongoing");
    assert_eq!(blocked["status"], "blocked");
    assert_eq!(blocked["tasks"][3]["n"], "05");
    assert_eq!(
        invoke(root, &["next"], 3)["blockers"],
        json!(["Await input"])
    );
    invoke(
        root,
        &[
            "sprint",
            "edit-task",
            "ongoing",
            "--task",
            "04",
            "--title",
            "Stale selection",
        ],
        3,
    );
    ok(
        root,
        &["sprint", "resume", "ongoing", "--resolved", "Input arrived"],
    );
    ok(
        root,
        &[
            "sprint",
            "replan",
            "ongoing",
            "--task",
            "05",
            "--title",
            "Replanned",
            "--brief",
            "Retain plan history",
        ],
    );
    assert_eq!(
        show(root, "ongoing")["tasks"][3]["brief"],
        "Retain plan history"
    );
}

#[test]
fn scope_changes_reopen_review_without_resetting_accepted_work_or_mutating_history() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root);
    ok(
        root,
        &[
            "sprint",
            "new",
            "reviewed",
            "--goal",
            "Protect accepted evidence",
            "--task",
            "Shipped scope",
        ],
    );
    invoke(
        root,
        &["sprint", "delete-task", "reviewed", "--task", "01"],
        3,
    );
    ok(root, &["sprint", "start", "reviewed"]);
    ok(root, &["task", "start"]);
    record(root, &["task", "verify"], "accepted.log");
    ok(root, &["task", "accept"]);
    record(root, &["sprint", "advance", "reviewed"], "old-qa.log");
    let original = show(root, "reviewed");
    assert_eq!(original["phase"], "review");
    invoke(
        root,
        &[
            "sprint",
            "edit-task",
            "reviewed",
            "--task",
            "01",
            "--title",
            "Overwrite accepted scope",
        ],
        3,
    );
    invoke(
        root,
        &["sprint", "delete-task", "reviewed", "--task", "01"],
        3,
    );
    assert_eq!(show(root, "reviewed"), original);
    ok(
        root,
        &["sprint", "add-task", "reviewed", "--title", "Follow-up"],
    );
    let reopened = show(root, "reviewed");
    assert_eq!(reopened["phase"], "development");
    assert!(reopened["qa"].is_null());
    assert_eq!(reopened["tasks"][0], original["tasks"][0]);
    assert_eq!(ok(root, &["next"])["evidence_gaps"], json!([]));
    invoke(
        root,
        &[
            "sprint",
            "move-task",
            "reviewed",
            "--task",
            "02",
            "--to",
            "1",
        ],
        3,
    );
    ok(root, &["sprint", "delete-task", "reviewed", "--task", "02"]);
    assert_eq!(show(root, "reviewed")["phase"], "qa");
    assert_eq!(
        fs::read_to_string(root.join("old-qa.log")).unwrap(),
        "Fixture check passed"
    );
    record(root, &["sprint", "advance", "reviewed"], "fresh-qa.log");
    ok(
        root,
        &[
            "sprint",
            "complete",
            "reviewed",
            "--outcome",
            "Closed without delivery",
        ],
    );
    let complete = show(root, "reviewed");
    assert_eq!(complete["tasks"][0], original["tasks"][0]);
    assert!(
        complete["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry.as_str().unwrap().contains("old-qa.log"))
    );
    invoke(
        root,
        &[
            "sprint",
            "add-task",
            "reviewed",
            "--title",
            "Must use a new sprint",
        ],
        3,
    );
    invoke(
        root,
        &[
            "sprint",
            "edit-task",
            "reviewed",
            "--task",
            "01",
            "--title",
            "Cannot replace history",
        ],
        3,
    );
    invoke(
        root,
        &["sprint", "delete-task", "reviewed", "--task", "01"],
        3,
    );
    invoke(
        root,
        &[
            "sprint",
            "move-task",
            "reviewed",
            "--task",
            "01",
            "--to",
            "1",
        ],
        3,
    );
    assert_eq!(show(root, "reviewed"), complete);
}
