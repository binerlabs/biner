#![cfg(target_os = "macos")]
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
};

fn call(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_biner"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}
fn report(root: &Path, args: &[&str], exit: i32) -> Value {
    let out = call(root, args);
    assert_eq!(
        out.status.code(),
        Some(exit),
        "{args:?} {} {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
#[test]
fn compact_preserves_blockers_and_private_report_is_create_only() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let file = root.join("report.json");
    let args = [
        "config",
        "validate",
        "--json",
        "--compact",
        "--full-report",
        file.to_str().unwrap(),
    ];
    let compact = report(&root, &args, 3);
    let bytes = fs::read(&file).unwrap();
    let full: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(compact["exit_code"], 3);
    assert_eq!(compact["format"], "compact");
    assert_eq!(compact["failure"]["code"], "config_missing");
    for key in ["failure", "stage", "status"] {
        assert_eq!(full[key], compact[key]);
    }
    assert_eq!(full["result"]["blockers"], compact["result"]["blockers"]);
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
    assert_eq!(call(&root, &args).status.code(), Some(2));
    assert_eq!(fs::read(&file).unwrap(), bytes);
    assert!(!root.join("biner.toml").exists());
}
#[test]
fn usage_errors_precede_any_operation() {
    let temp = tempfile::tempdir().unwrap();
    for args in [
        &["run", "--compact"][..],
        &["run", "--if-changed", "--no-build"],
        &["test", "--affected", "--only", "Unit"],
        &["test", "--only", "Unit/A", "--only", "Unit/B", "--affected"],
        &["logs", "--follow", "--json"],
        &["logs", "--follow", "--since", "1m"],
        &["profile", "--compare", "one"],
        &["guide", "--step", "16"],
        &["guide"],
        &["guide", "--text"],
        &["guide", "--step", "06", "--with-contracts"],
        &["guide", "--step", "07", "--text", "--json"],
        &["guide", "--step", "07", "--text", "--compact"],
        &["init", "--execute", "--compact", "--json"],
    ] {
        let out = call(temp.path(), args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
    }
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
}
#[test]
fn guide_selects_only_app_local_step_and_refuses_missing_rules_or_drift() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let titles = [
        "How to use this file",
        "Pinned Environment & Target Discovery",
        "Language policy",
        "Working agreement",
        "Automation-First Execution",
        "Completion-First, Automation-First Execution",
        "Continuous execution",
        "Unhappy paths",
        "Risk-Based QA",
        "Command-line tools",
        "Release and post-launch",
    ];
    let policy = format!(
        "_Studio policy v23.7 local\n## {}\n",
        titles.join("\nLocal rule\n## ")
    );
    let mut text = "_Workflow v23.7 local\n## Start Here\n## Workflow Map\n".to_owned();
    for n in 0..16 {
        text += &format!("| {n:02} | approved input |\n");
    }
    text += "## Manual File Handoffs\n";
    for n in 0..16 {
        text += &format!("## {n:02} — Phase {n}\n");
        for _ in 0..if n == 1 { 2 } else { 1 } {
            text += &format!(
                "**Manual inputs**\n**Prompt — copy**\n```\nlocal-content-{n:02}\n```\n**Expected output:** gate\n"
            );
        }
    }
    fs::write(root.join("AGENTS.md"), &policy).unwrap();
    let path = root.join("indiehacker.md");
    fs::write(&path, &text).unwrap();
    fs::write(root.join("PROJECT_CONTEXT.yaml"), "PRIVATE").unwrap();
    let args = ["guide", "--step", "07", "--json"];
    let v = report(root, &args, 0);
    assert_eq!(v["workflow_version"], "23.7");
    assert!(!v.to_string().contains("PRIVATE"));
    assert!(!v.to_string().contains("local-content-08"));
    assert!(
        v["workflow"]["steps"][0]["text"]
            .as_str()
            .unwrap()
            .contains("local-content-07")
    );
    let scoped = report(
        root,
        &["guide", "--command", "setup", "--compact", "--json"],
        0,
    );
    assert_eq!(scoped["workflow"]["steps"].as_array().unwrap().len(), 1);
    assert_eq!(scoped["compiled_contracts"][0]["name"], "setup");
    let release_args = ["guide", "--command", "release", "--compact", "--json"];
    let legacy = report(root, &release_args, 0);
    let legacy_steps = legacy["workflow"]["steps"].as_array().unwrap();
    assert_eq!(legacy_steps.len(), 2);
    assert_eq!(legacy_steps[0]["section"], "09 — Phase 9");
    assert_eq!(legacy_steps[1]["section"], "14 — Phase 14");
    fs::write(root.join("AGENTS.md"), policy.replace("23.7", "23.11")).unwrap();
    fs::write(&path, text.replace("23.7", "23.11")).unwrap();
    let current = report(root, &release_args, 0);
    assert_eq!(current["workflow_version"], "23.11");
    let current_steps = current["workflow"]["steps"].as_array().unwrap();
    assert_eq!(current_steps.len(), 2);
    assert_eq!(current_steps[0]["section"], "12 — Phase 12");
    assert_eq!(current_steps[1]["section"], "14 — Phase 14");
    // The step as Markdown: one call, real newlines, provenance in the first line.
    let out = call(root, &["guide", "--step", "07", "--text"]);
    assert_eq!(out.status.code(), Some(0));
    let markdown = String::from_utf8(out.stdout).unwrap();
    let (header, body) = markdown.split_once('\n').unwrap();
    assert!(header.starts_with("<!-- indiehacker.md v23.11 · 07 — Phase 7 · lines "));
    assert!(header.contains(current["workflow"]["sha256"].as_str().unwrap()));
    assert!(body.starts_with("## 07 — Phase 7\n**Manual inputs**\n"));
    assert!(body.contains("```\nlocal-content-07\n```"));
    assert!(!body.contains("local-content-08") && !body.contains("PRIVATE"));
    let qa = report(root, &["guide", "--step", "09", "--json"], 0);
    let commands = qa["workflow"]["steps"][0]["commands"].as_array().unwrap();
    assert!(commands.iter().any(|c| c.as_str() == Some("archive")));
    assert!(
        !commands
            .iter()
            .any(|c| matches!(c.as_str(), Some("release" | "ship")))
    );
    for (minor, missing, selected) in [(34, "03", "00"), (35, "00", "03"), (37, "00", "01")] {
        let version = format!("23.{minor}");
        fs::write(root.join("AGENTS.md"), policy.replace("23.7", &version)).unwrap();
        let mut book = format!("_Workflow v{version} local\n## Start Here\n## Workflow Map\n");
        let numbers = (0..16).filter(|n| format!("{n:02}") != missing);
        for n in numbers.clone() {
            book += &format!("| {n:02} | input |\n");
        }
        book += "## Manual File Handoffs\n";
        for n in numbers {
            book += &format!(
                "## {n:02} — Phase {n}\n**Manual inputs**\n**Prompt — copy**\nlocal-content-{n:02}\n**Expected output:** gate\n"
            );
        }
        fs::write(&path, &book).unwrap();
        let step = report(root, &["guide", "--step", selected, "--json"], 0);
        assert!(
            step["workflow"]["steps"][0]["text"]
                .as_str()
                .unwrap()
                .contains(&format!("local-content-{selected}"))
        );
        report(root, &["guide", "--step", missing, "--json"], 3);
        assert_eq!(
            report(root, &release_args, 0)["workflow"]["steps"][0]["section"],
            "12 — Phase 12"
        );
        fs::write(&path, book.replace("## 04 —", "## 03 —")).unwrap();
        report(root, &args, 3);
    }
    fs::write(root.join("AGENTS.md"), &policy).unwrap();
    fs::write(&path, text.replace("content-07", "changed-07")).unwrap();
    assert_ne!(
        report(root, &args, 0)["workflow"]["sha256"],
        v["workflow"]["sha256"]
    );
    for broken in [
        text.replace("23.7", "23.8"),
        text.replace("## 08", "## 07"),
        text.replace("**Expected output:", "missing"),
    ] {
        fs::write(&path, broken).unwrap();
        assert_eq!(
            report(root, &args, 3)["failure"]["code"],
            "guide_incomplete"
        );
    }
    fs::write(path, text).unwrap();
    let rules = root.join("AGENTS.md");
    fs::remove_file(&rules).unwrap();
    // A pre-Step-07 folder without copies must not send the agent to another app.
    let missing = report(root, &args, 3);
    assert_eq!(missing["failure"]["code"], "guide_incomplete");
    let message = missing["failure"]["message"].as_str().unwrap();
    assert!(message.starts_with("The selected folder has no AGENTS.md."));
    assert!(message.contains("Never substitute another app's copy"));
    symlink("PROJECT_CONTEXT.yaml", rules).unwrap();
    assert_eq!(report(root, &args, 3)["status"], "BLOCKED");
}
