use super::*;
use crate::build_report::BuildReport;
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs::{self, OpenOptions},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt, symlink},
        process::ExitStatusExt,
    },
    path::PathBuf,
    thread,
};

const TARGET: &str = "Fixture App";
const PROJECT: &str = "Fixture Project.xcodeproj";
const SHORT_BUILD: Duration = Duration::from_secs(4);

fn shell(home: &Path, script: &str) -> Command {
    let mut cmd = command(Path::new("/bin/sh"), home, home);
    cmd.args(["-c", script, "fixture-xcodebuild"]);
    cmd
}

fn evidence(derived: &Path) -> Evidence<'_> {
    Evidence::new(TARGET, Path::new(PROJECT), derived)
}

fn print_streams(home: &Path, stdout: &str, stderr: &str) -> Command {
    let mut cmd = shell(home, r#"printf '%s' "$1"; printf '%s' "$2" >&2"#);
    cmd.args([stdout, stderr]);
    cmd
}

fn assert_success(run: &Execution) {
    assert_eq!(run.failure, None);
    assert_eq!(run.status.and_then(|status| status.code()), Some(0));
}

fn report_json(report: &BuildReport) -> Value {
    let mut bytes = Vec::new();
    report.write(&mut bytes, true).unwrap();
    let record = bytes.strip_suffix(b"\n").expect("JSON report ends with LF");
    assert!(!record.contains(&b'\n'), "expected one compact JSON record");
    serde_json::from_slice(record).unwrap()
}

fn success_report(ev: Evidence<'_>) -> BuildReport {
    let mut report = BuildReport::new();
    report.pass();
    report.xcodebuild_exit_code = Some(0);
    report.app_path = ev
        .app_path()
        .map(|path| path.to_string_lossy().into_owned());
    report.record(ev);
    assert_eq!(report.exit_code(), 0);
    report
}

fn failure_report(
    run: Execution,
    ev: Evidence<'_>,
    code: FailureCode,
    message: &str,
) -> BuildReport {
    assert_eq!(run.failure, Some(code));
    let mut report = BuildReport::new();
    report.xcodebuild_exit_code = run.status.and_then(|status| status.code());
    report.fail(code, message.into());
    report.record(ev);
    assert_eq!(report.exit_code(), 1);
    report
}

#[test]
fn drains_both_streams_and_collects_even_after_the_private_log_cap() {
    const CAP: u64 = 32 * 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("xcodebuild.log");
    let log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    let mut cmd = shell(
        dir.path(),
        r#"
/usr/bin/head -c 131072 /dev/zero >&2 &
writer=$!
/usr/bin/head -c "$1" /dev/zero || exit 90
wait "$writer" || exit 91
printf '\nSources/Late.swift:97:3: warning: stdout after the log cap'
printf '\nerror: stderr final line without LF' >&2
"#,
    );
    // Stdout alone crosses the cap before its warning. The concurrent stderr
    // writer fills a pipe while the leader keeps both write ends open.
    cmd.arg((CAP + 1).to_string());
    let mut ev = evidence(dir.path());
    let run = execute(cmd, Duration::from_secs(15), log, &mut ev);
    assert_success(&run);
    let metadata = fs::metadata(&path).unwrap();
    assert_eq!(metadata.len(), CAP);
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

    let report = report_json(&success_report(ev));
    assert_eq!(report["log_truncated"], true);
    assert_eq!(report["diagnostics_truncated"], true); // Oversized filler lines.
    assert_eq!(report["error_count"], 1);
    assert_eq!(report["warning_count"], 1);
    assert_eq!(
        report["diagnostics"],
        json!([
            {"severity": "error", "message": "stderr final line without LF", "file": null, "line": null, "column": null},
            {"severity": "warning", "message": "stdout after the log cap", "file": "Sources/Late.swift", "line": 97, "column": 3}
        ])
    );
}

#[test]
fn report_redacts_and_escapes_diagnostics_without_altering_the_raw_log() {
    let dir = tempfile::tempdir().unwrap();
    let stdout = concat!(
        "Sources/Input\u{1b}\u{202e}.swift:7:12: fatal error: kept\u{1b}\u{202e}; ",
        "https://fixture-user:fixture-uri@example.invalid/repo; ",
        "Bearer fixture-bearer; Basic fixture-basic; Authorization: Bearer fixture-header; ",
        "access_token=fixture-token; api-key=\"fixture key\"; client_secret='fixture secret'; ",
        "password: fixture-password; ghp_fixture github_pat_fixture xoxb-fixture xoxp-fixture",
        ": warning: inner message\n",
        "ld: library not found\n",
        "Undefined symbols for architecture arm64:\n",
        "Could not resolve package dependencies\n",
        "error: -----BEGIN PRIVATE KEY-----\n",
        "error: fixture-pem-content\n",
        "error: -----END PRIVATE KEY-----\n",
        "arbitrary fixture progress\n",
        "xcodebuild: error: fixture configuration problem",
    );
    let stderr = concat!(
        "warning: retry token=fixture-duplicate-a\n",
        "warning: retry token=fixture-duplicate-b\n",
        "warning: retry token=fixture-duplicate-a\n",
    );
    let mut raw = Vec::new();
    let mut ev = evidence(dir.path());
    let run = execute(
        print_streams(dir.path(), stdout, stderr),
        SHORT_BUILD,
        &mut raw,
        &mut ev,
    );
    assert_success(&run);
    let raw = String::from_utf8_lossy(&raw);
    assert!(raw.contains("fixture-uri"));
    assert!(raw.contains("fixture-pem-content"));
    assert!(raw.contains('\u{1b}'));

    let mut report = success_report(ev);
    report.scheme = Some("Fixture\u{1b}\u{202e}".into());
    let json = report_json(&report);
    assert_eq!(json["status"], "PASS");
    assert_eq!(json["failure"], Value::Null);
    assert_eq!(json["xcodebuild_exit_code"], 0);
    assert_eq!(json["error_count"], 5);
    assert_eq!(json["warning_count"], 1);
    assert_eq!(json["diagnostics_truncated"], false);
    assert_eq!(json["log_truncated"], false);
    let diagnostics = json["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics[0]["severity"], "error");
    assert_eq!(diagnostics[0]["file"], r"Sources/Input\u{1b}\u{202e}.swift");
    assert_eq!(diagnostics[0]["line"], 7);
    assert_eq!(diagnostics[0]["column"], 12);
    let message = diagnostics[0]["message"].as_str().unwrap();
    for expected in [
        r"kept\u{1b}\u{202e}",
        "https://[REDACTED]@example.invalid/repo",
        "Bearer [REDACTED]; Basic [REDACTED]; Authorization: [REDACTED]",
        "access_token=[REDACTED]; api-key=\"[REDACTED]\"; client_secret='[REDACTED]'",
        "password: [REDACTED]; [REDACTED] [REDACTED] [REDACTED] [REDACTED]",
        ": warning: inner message",
    ] {
        assert!(
            message.contains(expected),
            "missing {expected:?} in {message:?}"
        );
    }
    for (diagnostic, message) in diagnostics[1..5].iter().zip([
        "library not found",
        "Undefined symbols for architecture arm64:",
        "Could not resolve package dependencies",
        "fixture configuration problem",
    ]) {
        assert_eq!(
            *diagnostic,
            json!({
                "severity": "error", "message": message, "file": null, "line": null, "column": null
            })
        );
    }
    assert_eq!(diagnostics[5]["severity"], "warning");
    assert_eq!(diagnostics[5]["message"], "retry token=[REDACTED]");

    let mut bytes = Vec::new();
    report.write(&mut bytes, false).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with("BUILD PASS"));
    assert!(text.contains(r"Fixture\u{1b}\u{202e}"));
    assert!(text.contains(r"Sources/Input\u{1b}\u{202e}.swift:7:12: error:"));
    assert!(text.contains("5 error(s), 1 warning(s)"));
    assert!(!text.contains(['\u{1b}', '\u{202e}']));
    for summary in [json["diagnostics"].to_string(), text] {
        for private in [
            "fixture-user",
            "fixture-uri",
            "fixture-bearer",
            "fixture-basic",
            "fixture-header",
            "fixture-token",
            "fixture key",
            "fixture secret",
            "fixture-password",
            "ghp_fixture",
            "github_pat_fixture",
            "xoxb-fixture",
            "xoxp-fixture",
            "fixture-duplicate",
            "PRIVATE KEY",
            "fixture-pem-content",
            "arbitrary fixture progress",
        ] {
            assert!(
                !summary.contains(private),
                "diagnostics exposed {private:?}"
            );
        }
    }
}

#[test]
fn diagnostic_limits_keep_fifty_unique_of_each_severity_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut stdout = String::new();
    for severity in ["warning", "error"] {
        for i in 0..53 {
            writeln!(stdout, "{severity}: issue {i}\n{severity}: issue {i}").unwrap();
        }
    }
    let mut ev = evidence(dir.path());
    let run = execute(
        print_streams(dir.path(), &stdout, ""),
        SHORT_BUILD,
        io::sink(),
        &mut ev,
    );
    assert_success(&run);
    let report = success_report(ev);
    let json = report_json(&report);
    assert_eq!(json["error_count"], 50);
    assert_eq!(json["warning_count"], 50);
    assert_eq!(json["diagnostics_truncated"], true);
    assert_eq!(json["log_truncated"], false);
    let diagnostics = json["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 100);
    for (group, severity) in diagnostics
        .as_chunks::<50>()
        .0
        .iter()
        .zip(["error", "warning"])
    {
        for (i, diagnostic) in group.iter().enumerate() {
            assert_eq!(diagnostic["severity"], severity);
            assert_eq!(diagnostic["message"], format!("issue {i}"));
        }
    }
    let mut bytes = Vec::new();
    report.write(&mut bytes, false).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("error: issue "))
            .count(),
        8
    );
    assert!(!text.contains("warning: issue"));
}

#[test]
fn clips_at_utf8_boundaries_and_does_not_parse_discarded_line_suffixes() {
    let dir = tempfile::tempdir().unwrap();
    let clipped = format!("error: {}\n", "界".repeat(900));
    let discarded = format!(
        "{}: error: discarded suffix\nPlain.swift: warning: next line survives",
        "x".repeat(16 * 1024 + 1),
    );
    for (stdout, expected) in [
        (
            clipped,
            json!({
                "severity": "error", "message": "界".repeat(2048 / '界'.len_utf8()), "file": null, "line": null, "column": null
            }),
        ),
        (
            discarded,
            json!({
                "severity": "warning", "message": "next line survives", "file": "Plain.swift", "line": null, "column": null
            }),
        ),
    ] {
        let mut ev = evidence(dir.path());
        let run = execute(
            print_streams(dir.path(), &stdout, ""),
            SHORT_BUILD,
            io::sink(),
            &mut ev,
        );
        assert_success(&run);
        let report = report_json(&success_report(ev));
        assert_eq!(report["diagnostics_truncated"], true);
        assert_eq!(report["log_truncated"], false);
        assert_eq!(report["diagnostics"], json!([expected]));
    }
}

fn products(derived: &Path) -> PathBuf {
    derived.join("Build/Products/Debug-iphonesimulator")
}

fn make_app(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::write(path.join("Info.plist"), b"fixture property list").unwrap();
}

fn validation(path: &Path) -> String {
    format!(
        "Validate {} (in target '{TARGET}' from project 'Fixture Project')\n",
        path.display()
    )
}

fn validated_app(derived: &Path, stdout: &str, stderr: &str) -> Value {
    let mut ev = evidence(derived);
    let run = execute(
        print_streams(derived, stdout, stderr),
        SHORT_BUILD,
        io::sink(),
        &mut ev,
    );
    assert_success(&run);
    report_json(&success_report(ev))["app_path"].clone()
}

#[test]
fn product_requires_current_stdout_evidence_and_accepts_both_space_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let derived = dir.path().join("DerivedData");
    let directory = products(&derived);
    let app = directory.join("Fixture Product.app");
    make_app(&app);
    let raw = validation(&app);
    let escaped = validation(&directory.join(r"Fixture\ Product.app"));
    assert_eq!(
        validated_app(&derived, &raw.repeat(2), ""),
        app.to_str().unwrap()
    );
    assert_eq!(validated_app(&derived, &escaped, ""), app.to_str().unwrap());
    assert_eq!(
        validated_app(&derived, "** BUILD SUCCEEDED **\n", &raw),
        Value::Null
    );
    assert_eq!(
        validated_app(&derived, &raw.replace(TARGET, "Wrong Target"), ""),
        Value::Null
    );
}

#[test]
fn product_rejects_distinct_candidates_and_overlong_matching_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let derived = dir.path().join("DerivedData");
    let directory = products(&derived);
    let app = directory.join("Fixture Product.app");
    let literal_backslash = directory.join(r"Fixture\ Product.app");
    make_app(&app);
    make_app(&literal_backslash);
    let raw = validation(&app);
    assert_eq!(
        validated_app(&derived, &validation(&literal_backslash), ""),
        Value::Null
    );
    let second = directory.join("Other.app");
    make_app(&second);
    assert_eq!(
        validated_app(&derived, &format!("{raw}{}", validation(&second)), ""),
        Value::Null
    );
    let overlong = validation(&directory.join(format!("{}.app", "x".repeat(17 * 1024))));
    assert_eq!(
        validated_app(&derived, &format!("{raw}{overlong}"), ""),
        Value::Null
    );
}

#[test]
fn product_requires_contained_directory_and_regular_plist_without_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let derived = dir.path().join("DerivedData");
    let directory = products(&derived);
    fs::create_dir_all(&directory).unwrap();
    let outside = dir.path().join("CustomProducts/Outside.app");
    make_app(&outside);
    let linked = directory.join("Linked.app");
    symlink(&outside, &linked).unwrap();
    let linked_ancestor = directory.join("LinkedAncestor");
    symlink(outside.parent().unwrap(), &linked_ancestor).unwrap();
    let linked_plist = directory.join("LinkedPlist.app");
    fs::create_dir(&linked_plist).unwrap();
    symlink(outside.join("Info.plist"), linked_plist.join("Info.plist")).unwrap();
    let missing_plist = directory.join("MissingPlist.app");
    fs::create_dir(&missing_plist).unwrap();
    for path in [
        outside,
        linked,
        linked_ancestor.join("Outside.app"),
        linked_plist,
        missing_plist,
    ] {
        assert_eq!(
            validated_app(&derived, &validation(&path), ""),
            Value::Null,
            "{}",
            path.display()
        );
    }
}

#[test]
fn spawn_error_has_no_exit_code_or_incomplete_drain() {
    let dir = tempfile::tempdir().unwrap();
    let mut ev = evidence(dir.path());
    let cmd = command(
        &dir.path().join("missing-xcodebuild"),
        dir.path(),
        dir.path(),
    );
    let run = execute(cmd, SHORT_BUILD, io::sink(), &mut ev);
    let report = report_json(&failure_report(
        run,
        ev,
        FailureCode::SpawnError,
        "Could not start the selected xcodebuild.",
    ));
    assert_eq!(report["status"], "FAIL");
    assert_eq!(
        report["failure"],
        json!({"code": "spawn_error", "message": "Could not start the selected xcodebuild."})
    );
    assert_eq!(report["xcodebuild_exit_code"], Value::Null);
    assert_eq!(report["diagnostics_truncated"], false);
    assert_eq!(report["log_truncated"], false);
}

struct BrokenLog {
    on_flush: bool,
}

impl Write for BrokenLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.on_flush {
            Ok(bytes.len())
        } else {
            Err(io::Error::other("fixture log write failure"))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.on_flush {
            Err(io::Error::other("fixture log flush failure"))
        } else {
            Ok(())
        }
    }
}

#[test]
fn write_and_flush_failures_are_io_errors_even_with_successful_child_exit() {
    let dir = tempfile::tempdir().unwrap();
    for on_flush in [false, true] {
        let mut ev = evidence(dir.path());
        let cmd = print_streams(dir.path(), "warning: completed output\n", "");
        let run = execute(cmd, SHORT_BUILD, BrokenLog { on_flush }, &mut ev);
        let report = report_json(&failure_report(
            run,
            ev,
            FailureCode::IoError,
            "Could not use the private build cache or log.",
        ));
        assert_eq!(report["status"], "FAIL");
        assert_eq!(report["failure"]["code"], "io_error");
        assert_eq!(report["app_path"], Value::Null);
        assert_eq!(report["diagnostics_truncated"], !on_flush);
        assert_eq!(report["log_truncated"], false);
        if on_flush {
            assert_eq!(report["xcodebuild_exit_code"], 0);
            assert_eq!(report["warning_count"], 1);
        }
    }
}

fn command_with_descendant(dir: &Path, mode: &str) -> Command {
    let mut cmd = shell(
        dir,
        r#"
(
    if [ "$2" = closed ]; then exec </dev/null >/dev/null 2>&1; fi
    : > "$1/ready"
    /bin/sleep 0.75
    : > "$1/orphan"
) &
descendant=$!
attempts=0
while [ ! -f "$1/ready" ]; do
    attempts=$((attempts + 1))
    [ "$attempts" -lt 50 ] || exit 99
    /bin/sleep 0.01
done
printf 'warning: leader output\n'
case "$2" in
    timeout) exit 19;;
    closed) exit 23;;
    cancel) wait "$descendant";;
esac
"#,
    );
    cmd.arg(dir).arg(mode);
    cmd
}

fn assert_no_delayed_orphan(dir: &Path) {
    assert!(dir.join("ready").is_file(), "the descendant never started");
    // A surviving fixture deliberately writes after the short runner deadline.
    thread::sleep(Duration::from_millis(850));
    assert!(
        !dir.join("orphan").exists(),
        "a descendant survived process-group cleanup"
    );
}

#[test]
fn timeout_covers_open_pipes_after_the_leader_exits() {
    let dir = tempfile::tempdir().unwrap();
    let mut ev = evidence(dir.path());
    let run = execute(
        command_with_descendant(dir.path(), "timeout"),
        Duration::from_millis(350),
        io::sink(),
        &mut ev,
    );
    let report = report_json(&failure_report(
        run,
        ev,
        FailureCode::Timeout,
        "Xcode build timed out before exit and output drain completed.",
    ));
    assert_eq!(report["failure"]["code"], "timeout");
    assert_eq!(report["xcodebuild_exit_code"], 19);
    assert_eq!(report["diagnostics_truncated"], true);
    assert_eq!(report["warning_count"], 1);
    assert_no_delayed_orphan(dir.path());
}

#[test]
fn ordinary_nonzero_exit_also_kills_descendants_with_closed_pipes() {
    let dir = tempfile::tempdir().unwrap();
    let mut ev = evidence(dir.path());
    let run = execute(
        command_with_descendant(dir.path(), "closed"),
        SHORT_BUILD,
        io::sink(),
        &mut ev,
    );
    assert_eq!(
        run.failure, None,
        "the runner itself should complete normally"
    );
    assert_eq!(run.status.and_then(|status| status.code()), Some(23));
    assert!(!ev.diagnostics_truncated);
    assert_no_delayed_orphan(dir.path());
}

#[test]
fn sigint_cancels_in_a_fresh_harness() {
    const FIXTURE_DIR: &str = "BINER_RUNNER_TEST_SIGINT_FIXTURE_DIR";
    let Some(path) = std::env::var_os(FIXTURE_DIR) else {
        let dir = tempfile::tempdir().unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("{module}::sigint_cancels_in_a_fresh_harness"),
            ])
            .env(FIXTURE_DIR, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(7);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("SIGINT harness exceeded its test deadline");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "SIGINT harness failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            dir.path().join("ready").is_file(),
            "the harness did not run the cancellation fixture"
        );
        return;
    };

    let dir = Path::new(&path);
    let ready = dir.join("ready");
    let interrupt = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !ready.is_file() {
            assert!(
                Instant::now() < deadline,
                "cancellation fixture never became ready"
            );
            thread::sleep(Duration::from_millis(5));
        }
        // Only this isolated harness receives SIGINT, after execute has spawned.
        assert_eq!(unsafe { libc::kill(libc::getpid(), libc::SIGINT) }, 0);
    });
    let mut ev = evidence(dir);
    let run = execute(
        command_with_descendant(dir, "cancel"),
        SHORT_BUILD,
        io::sink(),
        &mut ev,
    );
    interrupt.join().unwrap();
    assert_eq!(
        run.status.and_then(|status| status.signal()),
        Some(libc::SIGKILL)
    );
    let report = report_json(&failure_report(
        run,
        ev,
        FailureCode::Cancelled,
        "Xcode build was cancelled.",
    ));
    assert_eq!(report["failure"]["code"], "cancelled");
    assert_eq!(report["xcodebuild_exit_code"], Value::Null);
    assert_eq!(report["diagnostics_truncated"], true);
    assert_no_delayed_orphan(dir);
}
