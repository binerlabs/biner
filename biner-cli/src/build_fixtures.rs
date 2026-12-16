#![cfg(target_os = "macos")]

use super::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    os::unix::fs::symlink,
    process::{Command, Output, Stdio},
};

#[test]
fn duplicate_descriptor_cannot_delay_reacquisition_after_owner_exits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project");
    let owner = exclusive_lock(&path).unwrap_or_else(|_| panic!("first writer"));
    let _inherited = owner.0.try_clone().unwrap();
    assert!(matches!(exclusive_lock(&path), Err(CacheError::Busy)));
    drop(owner);
    assert!(exclusive_lock(&path).is_ok());
}

fn isolated_runtime_fixture(name: &str) -> bool {
    const MARKER: &str = "BINER_ISOLATED_RUNTIME_FIXTURE";
    if env::var(MARKER).as_deref() == Ok(name) {
        return true;
    }
    // These subprocess fixtures each exercise a full fake Xcode toolchain.
    // Queue before creating their operation deadlines, not inside a timed run.
    static RUNTIME_SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let slot = RUNTIME_SLOT.lock().unwrap();
    let (_, module) = module_path!().split_once("::").unwrap();
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
        .env_clear()
        .env(MARKER, name)
        .output()
        .unwrap();
    drop(slot);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    false
}

#[test]
fn run_builds_incrementally_and_reuses_only_the_verified_product() {
    use crate::{
        operation::{Deadline, Report, Role},
        run::Mode,
    };
    if !isolated_runtime_fixture("run_builds_incrementally_and_reuses_only_the_verified_product") {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let blocked = inventory(
        vec![device(PRIMARY, "Shutdown"), device(PEER, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    let active = inventory(
        vec![device(PRIMARY, "Booted"), device(PEER, "Shutdown")],
        vec![runtime("27.0", "arm64")],
    );
    let state = f.base.join("sim-inventory");
    let ledger = f.base.join("sim-actions");
    let launch_argv = f.base.join("launch-argv");
    let reuse_race = f.base.join("change-during-verification");
    let source = f.root.join("App.swift");
    write(&state, blocked.to_string());
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"if [ "$1" = vtool ]; then
  if [ -f {reuse_race} ]; then
    /bin/rm {reuse_race}
    printf 'let revision = 19' > {source}
  fi
  printf ' platform IOSSIMULATOR\n'
  exit
fi
[ "$1" = simctl ] || exit 91
case "$2" in
 list) /bin/cat {state} ;;
 bootstatus) [ "$3" = {pin} ] && printf 'ready\n' ;;
 install) [ "$3" = {pin} ] && [ -f "$4/Info.plist" ] || exit 91 ;;
 launch) [ "$3" = --terminate-running-process ] && [ "$4" = {pin} ] || exit 91
         printf '%s\n' "$@" > {launch_argv}
         printf '%s: 4321\n' "$5" ;;
 *) exit 91 ;;
esac
printf '%s\n' "$2" >> {ledger}"#,
            state = shell_path(&state),
            ledger = shell_path(&ledger),
            launch_argv = shell_path(&launch_argv),
            pin = shell_quote(PRIMARY),
            reuse_race = shell_path(&reuse_race),
            source = shell_path(&source),
        ),
    );
    f.native(&format!(
        r#"case "${{11}}" in
  build)
    dir="${{10}}/Build/Products/Debug-iphonesimulator/Fixture.app"
    /bin/mkdir -p "$dir"
    printf '%s' '<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.fixture.app</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleSupportedPlatforms</key><array><string>iPhoneSimulator</string></array><key>CFBundleExecutable</key><string>Fixture</string></dict></plist>' > "$dir/Info.plist"
    printf 'binary' > "$dir/Fixture"
    /bin/chmod 700 "$dir/Fixture"
    printf 'warning: incremental build without validation output\n' ;;
  -showBuildSettings)
    [ "${{13}}" = -skipPackageUpdates ] && [ "${{14}}" = -disableAutomaticPackageResolution ] || exit 92
    printf '[{{"target":"{TARGET}","buildSettings":{{"CONFIGURATION":"Debug","PLATFORM_NAME":"iphonesimulator","PRODUCT_BUNDLE_IDENTIFIER":"com.fixture.app","PRODUCT_TYPE":"com.apple.product-type.application","PROJECT_FILE_PATH":"%s","TARGET_BUILD_DIR":"%s/Build/Products/Debug-iphonesimulator","FULL_PRODUCT_NAME":"Fixture.app","EXECUTABLE_PATH":"Fixture.app/Fixture"}}}}]\n' {project} "${{10}}" ;;
  *) exit 91 ;;
esac"#,
        project = shell_path(&f.bundle),
    ));
    let runnable = fs::read(f.executable()).unwrap();
    let invoke_mode = |mode, args: &[String]| {
        let mut report = Report::new("run");
        let result = crate::run::execute(
            &f.host(),
            Some(&f.root),
            Role::Primary,
            mode,
            crate::run::Launch {
                args,
                observe: false,
                fresh: false,
            },
            &mut report,
            Deadline(Instant::now() + Duration::from_secs(15)),
        );
        (result, serde_json::to_value(report).unwrap())
    };
    let invoke =
        |reuse, args: &[String]| invoke_mode(if reuse { Mode::NoBuild } else { Mode::Build }, args);
    assert!(invoke(false, &[]).0.is_err());
    assert_eq!(f.spawns(), 0);
    write(&state, active.to_string());
    assert!(invoke(true, &[]).0.is_err());
    assert_eq!(f.spawns(), 0);
    let (result, report) = invoke(false, &[]);
    result.unwrap();
    assert_eq!(report["result"]["pid"], 4321);
    let build = &report["result"]["build"];
    assert_eq!(build["passed"], true);
    assert_eq!(build["warning_count"], 1);
    assert_eq!(build["xcodebuild_exit_code"], 0);
    assert_eq!(f.spawns(), 2);
    assert!(!report.to_string().contains(PRIMARY));
    let args = ["-fixture".to_owned(), "literal ; with spaces".to_owned()];
    let (reused, report_with_args) = invoke(true, &args);
    assert!(reused.is_ok());
    assert!(report_with_args["result"]["build"].is_null());
    assert!(
        fs::read_to_string(&launch_argv)
            .unwrap()
            .ends_with("com.fixture.app\n-fixture\nliteral ; with spaces\n")
    );
    assert!(
        !report_with_args
            .to_string()
            .contains("literal ; with spaces")
    );
    assert_eq!(f.spawns(), 2);
    let app = PathBuf::from(report["result"]["app_path"].as_str().unwrap());
    write(&app.join("Resource"), "substituted resource");
    assert!(invoke(true, &[]).0.is_err());
    fs::remove_file(app.join("Resource")).unwrap();
    fs::remove_file(app.join("Fixture")).unwrap();
    symlink("/bin/sh", app.join("Fixture")).unwrap();
    assert!(invoke(true, &[]).0.is_err());
    f.native("printf 'error: compilation stopped\\n'; exit 65");
    let (failed, report) = invoke(false, &[]);
    assert_eq!(failed.unwrap_err().code, "xcodebuild_failed");
    assert_eq!(report["result"]["build"]["passed"], false);
    assert_eq!(report["result"]["build"]["error_count"], 1);
    assert_eq!(report["result"]["build"]["xcodebuild_exit_code"], 65);
    assert_eq!(report["result"]["launched"], false);
    assert_eq!(
        fs::read_to_string(&ledger)
            .unwrap()
            .lines()
            .filter(|s| *s == "launch")
            .count(),
        2
    );

    // Transition to a supported closed native project. None of these inputs
    // are in Git: the source-aware branch must observe their actual bytes.
    fs::remove_file(app.join("Fixture")).unwrap();
    write(&f.executable(), &runnable);
    f.closed_development_project();
    let baseline_start = Instant::now();
    invoke_mode(Mode::Build, &[]).0.unwrap();
    let baseline_ms = baseline_start.elapsed().as_micros() as f64 / 1_000.0;
    let invoke = || {
        invoke_mode(
            Mode::IfChanged {
                project: Some(&f.root),
                already_active: false,
            },
            &[],
        )
    };
    let cold_start = Instant::now();
    let (result, cold) = invoke();
    let cold_ms = cold_start.elapsed().as_micros() as f64 / 1_000.0;
    result.unwrap();
    assert_eq!(cold["result"]["source_reuse"], "no_source_receipt");
    let spawns = f.spawns();
    let warm_start = Instant::now();
    let (result, warm) = invoke();
    let warm_ms = warm_start.elapsed().as_micros() as f64 / 1_000.0;
    result.unwrap();
    eprintln!(
        "Synthetic run milliseconds: standard={baseline_ms:.3} source_aware_cold={cold_ms:.3} source_aware_warm={warm_ms:.3}; warm xcodebuild invocations={}",
        f.spawns() - spawns
    );
    assert_eq!(warm["result"]["build_disposition"], "reused_current");
    assert_eq!(warm["result"]["installation_disposition"], "installed");
    assert_eq!(warm["result"]["process_status"], "launch_pid_observed");
    assert_eq!(f.spawns(), spawns);

    let receipt = warm["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["kind"] == "build_product_receipt")
        .unwrap();
    let receipt_path = report_path(receipt, "path");
    let mut wrong_target: Value = crate::operation::read_receipt(receipt_path).unwrap();
    wrong_target["target"] = json!("Different Target");
    crate::operation::save_receipt(receipt_path, &wrong_target).unwrap();
    let (result, unmatched) = invoke();
    result.unwrap();
    assert_eq!(unmatched["result"]["source_reuse"], "product_unverified");
    assert_eq!(f.spawns(), spawns + 2);

    write(&reuse_race, "");
    let (result, repaired) = invoke();
    result.unwrap();
    assert_eq!(
        repaired["result"]["source_reuse"],
        "inputs_changed_during_reuse"
    );
    assert_eq!(f.spawns(), spawns + 4);
    let spawns = f.spawns();

    write(&source, "let revision = 2");
    let (result, dirty) = invoke();
    result.unwrap();
    assert_eq!(dirty["result"]["source_reuse"], "inputs_changed");
    assert_eq!(f.spawns(), spawns + 2);

    let version = f.developer.parent().unwrap().join("version.plist");
    write(&version, "changed toolchain version");
    let (result, updated) = invoke();
    result.unwrap();
    assert_eq!(updated["result"]["source_reuse"], "inputs_changed");
    assert_eq!(f.spawns(), spawns + 4);

    let mut newer_runtime = active;
    newer_runtime["runtimes"][0]["buildversion"] = json!("27-fixture-b");
    write(&state, newer_runtime.to_string());
    let (result, updated) = invoke();
    result.unwrap();
    assert_eq!(updated["result"]["source_reuse"], "inputs_changed");
    assert_eq!(f.spawns(), spawns + 6);

    // Move the compile input while Xcode is running. A successful native exit
    // does not authorize launch or a stale receipt.
    let native = String::from_utf8(runnable).unwrap();
    write(
        &f.executable(),
        native.replacen(
            "  build)\n",
            &format!(
                "  build)\n    printf '%s' 'let revision = 3' > {}\n",
                shell_path(&source)
            ),
            1,
        ),
    );
    let launch_count = fs::read_to_string(&ledger)
        .unwrap()
        .lines()
        .filter(|s| *s == "launch")
        .count();
    let (result, raced) = invoke();
    assert_eq!(result.unwrap_err().code, "development_inputs_changed");
    assert_eq!(raced["result"]["launched"], false);
    assert_eq!(
        fs::read_to_string(&ledger)
            .unwrap()
            .lines()
            .filter(|s| *s == "launch")
            .count(),
        launch_count
    );

    // Linked input makes freshness unprovable instead of turning a prior
    // verified artifact into a source-aware hit.
    write(&f.executable(), native);
    symlink(f.base.join("Linked.swift"), f.root.join("Linked.swift")).unwrap();
    let (result, linked) = invoke();
    result.unwrap();
    assert_eq!(linked["result"]["build_disposition"], "incremental_build");
    assert_eq!(
        linked["result"]["source_reuse"],
        "development_inputs_unverified"
    );
    let detail = linked["result"]["source_reuse_detail"].as_str().unwrap();
    assert!(
        detail.contains("\"Linked.swift\" is a symbolic link"),
        "{detail}"
    );
}

#[test]
fn foreground_watch_refuses_other_sessions_and_cancels_native_work() {
    use crate::{
        operation::{Common, Deadline, Report, Role},
        runtime::Runtime,
        watch,
    };
    if !isolated_runtime_fixture("foreground_watch_refuses_other_sessions_and_cancels_native_work")
    {
        return;
    }
    let (_tmp, f) = Fixture::new();
    f.closed_development_project();
    // Watch is read-only during selection, unlike the initial build.
    write(&f.root.join("biner.toml"), "[integrations]\n");
    let host = f.host();
    let args = watch::Args {
        common: Common {
            project: Some(f.root.clone()),
            json: true,
            timeout: 10,
        },
        simulator: Role::Primary,
        launch_arg: Vec::new(),
        debounce_ms: 100,
        once: true,
        max_builds: 1,
    };
    let invoke = || {
        watch::execute(
            &host,
            &args,
            Deadline(Instant::now() + Duration::from_secs(10)),
            &mut Report::new("watch"),
            &mut watch::Summary::default(),
        )
    };
    // Runtime commands use the isolated build home, not the probe environment.
    let set_inventory = |state| {
        let data = inventory(vec![device(PRIMARY, state)], vec![runtime("27.0", "arm64")]);
        script(
            &f.tools.join("xcrun"),
            &format!(
                r#"case "$1:$2:$3" in
 simctl:list:--json) printf '%s' {} ;;
 simctl:bootstatus:{PRIMARY}) exit 0 ;;
 *) exit 91 ;;
esac"#,
                shell_quote(&data.to_string()),
            ),
        );
    };
    set_inventory("Shutdown");
    assert_eq!(invoke().unwrap_err().code, "simulator_not_active");
    assert_eq!(f.spawns(), 0);

    set_inventory("Booted");
    let mut other = Report::<()>::new("run");
    let mut lease = || {
        Runtime::resolve(
            &host,
            Some(&f.root),
            Role::Primary,
            false,
            &mut other,
            Deadline(Instant::now() + Duration::from_secs(10)),
        )
        .unwrap()
    };
    let locked = lease();
    assert_eq!(invoke().unwrap_err().code, "cache_busy");
    assert_eq!(f.spawns(), 0);
    drop(locked);

    f.native("kill -TERM \"$PPID\"\n/bin/sleep 30");
    assert_eq!(invoke().unwrap_err().code, "cancelled");
    assert_eq!(f.spawns(), 1);
    // The cancelled watch releases its simulator lease and build slot.
    let unlocked = lease();
    assert!(unlocked.cache().is_ok());
}

#[test]
fn focused_suites_share_one_serial_run_without_expanding_to_other_tests() {
    use crate::{
        config::{TestKind, TestSelection},
        operation::{Deadline, Report, Role},
        runtime::Runtime,
        testing::{self, Selection},
    };
    if !isolated_runtime_fixture(
        "focused_suites_share_one_serial_run_without_expanding_to_other_tests",
    ) {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let host = f.host();
    let active = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    f.native(
        r#"[ "${12}" = NO ] && [ "${14}" = 1 ] && [ "${16}" = 1 ] || exit 91
[ -z "${TEST_RUNNER_BINER_QA_PHASE+x}" ] || exit 92
[ "${TEST_RUNNER_SCHEMA_INIT-}" = 1 ] || exit 93
/bin/mkdir "${18}""#,
    );
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 simctl:list) printf '%s' {active} ;;
 simctl:bootstatus) [ "$3" = {PRIMARY} ] ;;
 xcresulttool:get) /bin/cat {base}/"$4" ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            base = shell_path(&f.base),
        ),
    );
    let plan = TestSelection {
        targets: [("Unit".into(), TestKind::Unit)].into(),
        plan: None,
    };
    let invoke = |only: &[String]| {
        let mut report = Report::new("test");
        let rt = Runtime::resolve(
            &host,
            Some(&f.root),
            Role::Primary,
            true,
            &mut report,
            Deadline(Instant::now() + Duration::from_secs(15)),
        )
        .unwrap();
        let device = json!({"deviceId": PRIMARY});
        let cases: Vec<_> = only.iter().map(|selector| {
            let suite = selector.strip_prefix("Unit/").unwrap();
            json!({"nodeType":"Test Case","name":"testSave","nodeIdentifier":format!("{suite}/testSave()"),"result":"Passed"})
        }).collect();
        let summary = json!({
            "result":"Passed","totalTestCount":cases.len(),"passedTests":cases.len(),
            "failedTests":0,"skippedTests":0,"expectedFailures":0,
            "devicesAndConfigurations":[{"device":device}],"testFailures":[]
        });
        let tree = json!({"devices":[device],"testNodes":[
            {"name":"Unit","nodeType":"Unit test bundle","children":cases}
        ]});
        write(&f.base.join("summary"), summary.to_string());
        write(&f.base.join("tests"), tree.to_string());
        let env = [testing::parse_test_env("SCHEMA_INIT=1").unwrap()];
        let selection = Selection::Standard {
            kind: TestKind::Unit,
            only,
            env: &env,
            record: false,
            attachments: false,
        };
        testing::execute(&rt, &rt.cache().unwrap(), &plan, selection, &mut report).unwrap();
        assert_eq!(
            serde_json::to_value(&report).unwrap()["result"]["test_env"],
            json!(["SCHEMA_INIT"]),
            "only the name is reported"
        );
        let argv = fs::read_to_string(f.base.join("argv")).unwrap();
        assert!(
            argv.lines().skip(18).eq(only
                .iter()
                .map(|s| format!("-only-testing:{s}"))
                .chain(["test".into()]))
        );
        serde_json::to_value(report).unwrap()["result"]["cases"]
            .as_array()
            .unwrap()
            .clone()
    };
    let suites = ["Unit/Data", "Unit/Time", "Unit/Events", "Unit/Access"].map(String::from);
    let separate: Vec<_> = suites.chunks(1).flat_map(invoke).collect();
    let before = f.spawns();
    let grouped = invoke(&suites);
    assert_eq!(grouped, separate);
    assert_eq!(before, 4);
    assert_eq!(f.spawns() - before, 1);
    eprintln!("Isolated replay: {before} individual native runs vs 1 grouped, identical cases");
}

#[test]
fn test_failure_attachments_are_exported_and_mapped_by_test_url() {
    use crate::{
        config::{TestKind, TestSelection},
        operation::{Deadline, Report, Role},
        runtime::Runtime,
        testing::{self, Selection},
    };
    if !isolated_runtime_fixture("test_failure_attachments_are_exported_and_mapped_by_test_url") {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let host = f.host();
    let active = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    f.native(
        r#"/bin/mkdir "${18}"
exit 65"#,
    );
    let url = "test://fixture/Unit/Data/testSave";
    let manifest = json!([{
        "testIdentifier": "Data/testSave()",
        "testIdentifierURL": url,
        "attachments": [
            {"exportedFileName": "shot.png", "suggestedHumanReadableName": "Screenshot",
             "isAssociatedWithFailure": true, "configurationName": "Default", "deviceId": PRIMARY},
            {"exportedFileName": "../escape.png", "suggestedHumanReadableName": "Escape",
             "isAssociatedWithFailure": true, "configurationName": "Default", "deviceId": PRIMARY},
            {"exportedFileName": "log.txt", "suggestedHumanReadableName": "Log",
             "isAssociatedWithFailure": false, "configurationName": "Default", "deviceId": PRIMARY}
        ]
    }]);
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 simctl:list) printf '%s' {active} ;;
 simctl:bootstatus) [ "$3" = {PRIMARY} ] ;;
 xcresulttool:get) /bin/cat {base}/"$4" ;;
 xcresulttool:export) [ "$3" = attachments ] && [ "$6" = --only-failures ] && [ "$7" = --path ] && [ "$9" = --output-path ] || exit 91
  printf png > "${{10}}/shot.png"
  printf log > "${{10}}/log.txt"
  printf '%s' {manifest} > "${{10}}/manifest.json" ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            base = shell_path(&f.base),
            manifest = shell_quote(&manifest.to_string()),
        ),
    );
    let device = json!({"deviceId": PRIMARY});
    let summary = json!({
        "result":"Failed","totalTestCount":1,"passedTests":0,"failedTests":1,"skippedTests":0,"expectedFailures":0,
        "devicesAndConfigurations":[{"device":device}],
        "testFailures":[{"targetName":"Unit","testIdentifierString":"Data/testSave()","failureText":"XCTAssertTrue failed"}]
    });
    let tree = json!({"devices":[device],"testNodes":[{"name":"Unit","nodeType":"Unit test bundle","children":[
        {"nodeType":"Test Case","name":"testSave","nodeIdentifier":"Data/testSave()","nodeIdentifierURL":url,"result":"Failed",
         "children":[{"nodeType":"Failure Message","name":"XCTAssertTrue failed"}]}
    ]}]});
    write(&f.base.join("summary"), summary.to_string());
    write(&f.base.join("tests"), tree.to_string());
    let plan = TestSelection {
        targets: [("Unit".into(), TestKind::Unit)].into(),
        plan: None,
    };
    let mut report = Report::new("test");
    let rt = Runtime::resolve(
        &host,
        Some(&f.root),
        Role::Primary,
        true,
        &mut report,
        Deadline(Instant::now() + Duration::from_secs(15)),
    )
    .unwrap();
    let selection = Selection::Standard {
        kind: TestKind::Unit,
        only: &[],
        env: &[],
        record: false,
        attachments: false,
    };
    let result = testing::execute(&rt, &rt.cache().unwrap(), &plan, selection, &mut report);
    assert_eq!(result.map_err(|e| e.code), Err("tests_failed"));
    let report = serde_json::to_value(report).unwrap();
    assert_eq!(
        report["result"]["attachments_status"], "exported",
        "{report}"
    );
    let failure = &report["result"]["failures"][0];
    assert_eq!(failure["identifier"], "Unit/Data/testSave()");
    let files = failure["attachment_files"].as_array().unwrap();
    assert_eq!(
        files.len(),
        1,
        "only safe failure-associated files: {files:?}"
    );
    assert_eq!(files[0]["name"], "Screenshot");
    let shot = Path::new(files[0]["path"].as_str().unwrap());
    assert_eq!(fs::read(shot).unwrap(), b"png");
    assert!(!report.to_string().contains(url), "test URLs stay private");
    let dir = shot.parent().unwrap();
    assert_eq!(
        fs::metadata(dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(
        report["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "failure_attachments" && a["path"] == dir.to_str().unwrap())
    );
}

#[test]
fn test_attachments_exports_all_with_previews() {
    use crate::{
        config::{TestKind, TestSelection},
        operation::{Deadline, Report, Role},
        runtime::Runtime,
        testing::{self, Selection},
    };
    if !isolated_runtime_fixture("test_attachments_exports_all_with_previews") {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let host = f.host();
    let active = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    f.native(r#"/bin/mkdir "${18}""#);
    let board = f.base.join("board.png");
    image::RgbImage::new(2000, 1000).save(&board).unwrap();
    let url = "test://fixture/Unit/Data/testSave";
    let manifest = json!([{
        "testIdentifier": "Data/testSave()",
        "testIdentifierURL": url,
        "attachments": [
            {"exportedFileName": "board.png", "suggestedHumanReadableName": "Board",
             "isAssociatedWithFailure": false, "configurationName": "Default", "deviceId": PRIMARY},
            {"exportedFileName": "log.txt", "suggestedHumanReadableName": "Log",
             "isAssociatedWithFailure": false, "configurationName": "Default", "deviceId": PRIMARY},
            {"exportedFileName": "../escape.png", "suggestedHumanReadableName": "Escape",
             "isAssociatedWithFailure": false, "configurationName": "Default", "deviceId": PRIMARY}
        ]
    }]);
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 simctl:list) printf '%s' {active} ;;
 simctl:bootstatus) [ "$3" = {PRIMARY} ] ;;
 xcresulttool:get) /bin/cat {base}/"$4" ;;
 xcresulttool:export) [ "$3" = attachments ] && [ "$6" = --path ] && [ "$8" = --output-path ] || exit 91
  /bin/cp {board} "$9/board.png"
  printf log > "$9/log.txt"
  printf '%s' {manifest} > "$9/manifest.json" ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            base = shell_path(&f.base),
            board = shell_path(&board),
            manifest = shell_quote(&manifest.to_string()),
        ),
    );
    let device = json!({"deviceId": PRIMARY});
    let summary = json!({
        "result":"Passed","totalTestCount":1,"passedTests":1,"failedTests":0,"skippedTests":0,"expectedFailures":0,
        "devicesAndConfigurations":[{"device":device}],"testFailures":[]
    });
    let tree = json!({"devices":[device],"testNodes":[{"name":"Unit","nodeType":"Unit test bundle","children":[
        {"nodeType":"Test Case","name":"testSave","nodeIdentifier":"Data/testSave()","nodeIdentifierURL":url,"result":"Passed"}
    ]}]});
    write(&f.base.join("summary"), summary.to_string());
    write(&f.base.join("tests"), tree.to_string());
    let plan = TestSelection {
        targets: [("Unit".into(), TestKind::Unit)].into(),
        plan: None,
    };
    let mut report = Report::new("test");
    let rt = Runtime::resolve(
        &host,
        Some(&f.root),
        Role::Primary,
        true,
        &mut report,
        Deadline(Instant::now() + Duration::from_secs(15)),
    )
    .unwrap();
    let selection = Selection::Standard {
        kind: TestKind::Unit,
        only: &[],
        env: &[],
        record: false,
        attachments: true,
    };
    testing::execute(&rt, &rt.cache().unwrap(), &plan, selection, &mut report).unwrap();
    let report = serde_json::to_value(report).unwrap();
    assert_eq!(
        report["result"]["attachments_status"], "exported",
        "{report}"
    );
    let attachments = report["result"]["attachments"].as_array().unwrap();
    assert_eq!(
        attachments.len(),
        2,
        "only safe exported files: {attachments:?}"
    );
    let board = &attachments[0];
    assert_eq!(board["name"], "Board");
    assert_eq!(board["test"], "Data/testSave()");
    assert_eq!(board["failure"], false);
    let preview = board["preview"].as_str().unwrap();
    assert!(preview.ends_with(".preview.png"), "{preview}");
    let decoded = image::open(preview).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (960, 480));
    assert_eq!(attachments[1]["name"], "Log");
    assert!(attachments[1]["preview"].is_null());
    let dir = Path::new(board["path"].as_str().unwrap()).parent().unwrap();
    assert_eq!(
        fs::metadata(dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(
        report["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "test_attachments" && a["path"] == dir.to_str().unwrap())
    );
    assert!(!report.to_string().contains(url), "test URLs stay private");
}

#[test]
fn test_reuses_built_products_only_for_unchanged_inputs() {
    use crate::{
        config::{TestKind, TestSelection},
        operation::{Deadline, Report, Role},
        runtime::Runtime,
        testing::{self, Selection},
    };
    if !isolated_runtime_fixture("test_reuses_built_products_only_for_unchanged_inputs") {
        return;
    }
    let (_tmp, f) = Fixture::new();
    f.closed_development_project();
    let host = f.host();
    let active = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    let fail_reuse = f.base.join("fail-reuse");
    f.native(&format!(
        r#"for last; do :; done
if [ "$last" = test-without-building ] && [ -f {fail_reuse} ]; then exit 65; fi
/bin/mkdir "${{18}}""#,
        fail_reuse = shell_path(&fail_reuse),
    ));
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 simctl:list) printf '%s' {active} ;;
 simctl:bootstatus) [ "$3" = {PRIMARY} ] ;;
 xcresulttool:get) /bin/cat {base}/"$4" ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            base = shell_path(&f.base),
        ),
    );
    let device = json!({"deviceId": PRIMARY});
    let summary = json!({
        "result":"Passed","totalTestCount":1,"passedTests":1,"failedTests":0,"skippedTests":0,"expectedFailures":0,
        "devicesAndConfigurations":[{"device":device}],"testFailures":[]
    });
    let tree = json!({"devices":[device],"testNodes":[{"name":"Unit","nodeType":"Unit test bundle","children":[
        {"nodeType":"Test Case","name":"testSave","nodeIdentifier":"Data/testSave()","result":"Passed"}
    ]}]});
    write(&f.base.join("summary"), summary.to_string());
    write(&f.base.join("tests"), tree.to_string());
    let plan = TestSelection {
        targets: [("Unit".into(), TestKind::Unit)].into(),
        plan: None,
    };
    let deadline = || Deadline(Instant::now() + Duration::from_secs(15));
    let invoke = || {
        let mut report = Report::new("test");
        let rt = Runtime::resolve(
            &host,
            Some(&f.root),
            Role::Primary,
            true,
            &mut report,
            deadline(),
        )
        .unwrap();
        let cache = rt.cache().unwrap();
        let selection = Selection::Standard {
            kind: TestKind::Unit,
            only: &[],
            env: &[],
            record: false,
            attachments: false,
        };
        testing::execute(&rt, &cache, &plan, selection, &mut report).unwrap();
        let action = fs::read_to_string(f.base.join("argv"))
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .to_owned();
        let report = serde_json::to_value(report).unwrap();
        let reuse = report["result"]["build_reuse"].as_str().unwrap().to_owned();
        (action, reuse, cache.test_receipt().exists())
    };
    assert_eq!(
        invoke(),
        ("test".into(), "no_test_receipt".into(), true),
        "the first run builds and records its products"
    );
    assert_eq!(
        invoke(),
        (
            "test-without-building".into(),
            "reused_current".into(),
            true
        )
    );
    write(&f.root.join("App.swift"), "let revision = 2");
    assert_eq!(invoke(), ("test".into(), "inputs_changed".into(), true));
    {
        let mut report = Report::<testing::ResultFields>::new("test");
        let rt = Runtime::resolve(
            &host,
            Some(&f.root),
            Role::Primary,
            true,
            &mut report,
            deadline(),
        )
        .unwrap();
        rt.cache().unwrap().invalidate_receipts().unwrap();
    }
    assert_eq!(invoke(), ("test".into(), "no_test_receipt".into(), true));
    write(&fail_reuse, "");
    let before = f.spawns();
    assert_eq!(
        invoke(),
        ("test".into(), "reuse_failed_rebuilt".into(), true),
        "unusable reused products rebuild once with the same selection"
    );
    assert_eq!(f.spawns() - before, 2);
}

#[test]
fn run_observe_reports_screen_logs_and_missing_ui_tool() {
    use crate::{
        operation::{Deadline, Report, Role},
        run::{Launch, Mode},
    };
    if !isolated_runtime_fixture("run_observe_reports_screen_logs_and_missing_ui_tool") {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let app = f.home.join(format!(
        "Library/Developer/CoreSimulator/Devices/{PRIMARY}/data/Containers/Bundle/Application/{PEER}/Fixture.app"
    ));
    fs::create_dir_all(f.home.join("Library/Logs/DiagnosticReports")).unwrap();
    let png = f.base.join("screen.png");
    let mut frame = image::RgbImage::new(64, 64);
    for x in 10..54 {
        frame.put_pixel(x, 32, image::Rgb([255; 3]));
    }
    frame.save(&png).unwrap();
    f.native(&format!(
        r#"case "${{11}}" in
 build)
  app="${{10}}/Build/Products/Debug-iphonesimulator/Fixture.app"
  /bin/mkdir -p "$app"
  printf '%s' '<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.fixture.app</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleSupportedPlatforms</key><array><string>iPhoneSimulator</string></array><key>CFBundleExecutable</key><string>Fixture</string></dict></plist>' > "$app/Info.plist"
  printf executable > "$app/Fixture"
  /bin/chmod 700 "$app/Fixture"
  printf "Validate %s (in target '%s' from project '%s')\n" "$app" '{TARGET}' '{PROJECT}' ;;
 *) exit 91 ;;
esac"#
    ));
    let active = inventory(
        vec![device(PRIMARY, "Booted"), device(PEER, "Shutdown")],
        vec![runtime("27.0", "arm64")],
    );
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 vtool:*) printf ' platform IOSSIMULATOR\n' ;;
 simctl:list) printf '%s' {active} ;;
 simctl:bootstatus) [ "$3" = {PRIMARY} ] ;;
 simctl:install) /bin/mkdir -p {app}; /bin/cp "$4/Info.plist" "$4/Fixture" {app} ;;
 simctl:launch) [ "$4" = {PRIMARY} ] || exit 91; printf '%s: 4321\n' "$5" ;;
 simctl:io) [ "$4" = screenshot ] && [ "$5" = --type=png ] || exit 91; /bin/cp {png} "$6" ;;
 simctl:get_app_container) printf '%s\n' {app} ;;
 simctl:spawn) printf '%s\n' '{{"finished":1,"count":0}}' ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            app = shell_path(&app),
            png = shell_path(&png),
        ),
    );
    let mut report = Report::new("run");
    crate::run::execute(
        &f.host(),
        Some(&f.root),
        Role::Primary,
        Mode::Build,
        Launch {
            args: &[],
            observe: true,
            fresh: false,
        },
        &mut report,
        Deadline(Instant::now() + Duration::from_secs(60)),
    )
    .unwrap();
    let report = serde_json::to_value(report).unwrap();
    let observation = &report["result"]["observation"];
    assert_eq!(observation["screenshot_status"], "captured", "{report}");
    assert_eq!(observation["logs_status"], "captured", "{report}");
    assert_eq!(observation["accessibility_status"], "ui_tool_unavailable");
    assert_eq!(observation["logs"]["unified_log"], "verified");
    assert_eq!(report["stage"], "observed");
    let screenshot = observation["screenshot"].as_str().unwrap();
    assert!(Path::new(screenshot).is_file());
    assert!(
        report["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "device_screenshot" && a["path"] == screenshot)
    );
    assert_eq!(
        observation["screenshot_preview"], screenshot,
        "a 64 px capture is its own preview"
    );
}

#[test]
fn run_fresh_uninstalls_before_install() {
    use crate::{
        operation::{Deadline, Report, Role},
        run::{Launch, Mode},
    };
    if !isolated_runtime_fixture("run_fresh_uninstalls_before_install") {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let app = f.home.join(format!(
        "Library/Developer/CoreSimulator/Devices/{PRIMARY}/data/Containers/Bundle/Application/{PEER}/Fixture.app"
    ));
    f.native(&format!(
        r#"case "${{11}}" in
 build)
  app="${{10}}/Build/Products/Debug-iphonesimulator/Fixture.app"
  /bin/mkdir -p "$app"
  printf '%s' '<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.fixture.app</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleSupportedPlatforms</key><array><string>iPhoneSimulator</string></array><key>CFBundleExecutable</key><string>Fixture</string></dict></plist>' > "$app/Info.plist"
  printf executable > "$app/Fixture"
  /bin/chmod 700 "$app/Fixture"
  printf "Validate %s (in target '%s' from project '%s')\n" "$app" '{TARGET}' '{PROJECT}' ;;
 *) exit 91 ;;
esac"#
    ));
    let active = inventory(
        vec![device(PRIMARY, "Booted"), device(PEER, "Shutdown")],
        vec![runtime("27.0", "arm64")],
    );
    let installed = f.base.join("installed");
    let ledger = f.base.join("sim-actions");
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1" in
 vtool) printf ' platform IOSSIMULATOR\n'; exit 0 ;;
 simctl) printf '%s\n' "$2" >> {ledger} ;;
esac
case "$1:$2" in
 simctl:list) printf '%s' {active} ;;
 simctl:bootstatus) [ "$3" = {PRIMARY} ] ;;
 simctl:install) /bin/mkdir -p {app}; /bin/cp "$4/Info.plist" "$4/Fixture" {app}; /usr/bin/touch {installed} ;;
 simctl:launch) [ "$4" = {PRIMARY} ] || exit 91; printf '%s: 4321\n' "$5" ;;
 simctl:get_app_container) [ -f {installed} ] || exit 2; printf '%s\n' {app} ;;
 simctl:uninstall) [ "$3" = {PRIMARY} ] && [ "$4" = com.fixture.app ] || exit 91; /bin/rm -f {installed} ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            app = shell_path(&app),
            installed = shell_path(&installed),
            ledger = shell_path(&ledger),
        ),
    );
    let mut seen = 0;
    let mut invoke = |fresh: bool| {
        let mut report = Report::new("run");
        crate::run::execute(
            &f.host(),
            Some(&f.root),
            Role::Primary,
            Mode::Build,
            Launch {
                args: &[],
                observe: false,
                fresh,
            },
            &mut report,
            Deadline(Instant::now() + Duration::from_secs(60)),
        )
        .unwrap();
        let actions: Vec<String> = fs::read_to_string(&ledger)
            .unwrap()
            .lines()
            .filter(|a| ["get_app_container", "uninstall", "install", "launch"].contains(a))
            .map(str::to_owned)
            .collect();
        let new = actions[seen..].to_vec();
        seen = actions.len();
        let report = serde_json::to_value(report).unwrap();
        (report["result"]["fresh_disposition"].clone(), new)
    };
    assert_eq!(
        invoke(true),
        (
            json!("not_installed"),
            vec![
                "get_app_container".into(),
                "install".into(),
                "launch".into()
            ]
        )
    );
    assert_eq!(
        invoke(true),
        (
            json!("uninstalled"),
            vec![
                "get_app_container".into(),
                "uninstall".into(),
                "get_app_container".into(),
                "install".into(),
                "launch".into()
            ]
        )
    );
    assert_eq!(
        invoke(false),
        (Value::Null, vec!["install".into(), "launch".into()])
    );
}

#[test]
fn ui_runs_ordered_actions_through_a_private_companion() {
    use crate::{
        operation::{Deadline, Report, Role},
        runtime::Runtime,
        ui::{self, Idb, UiAction},
    };
    if !isolated_runtime_fixture("ui_runs_ordered_actions_through_a_private_companion") {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let active = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 simctl:list) printf '%s' {active} ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
        ),
    );
    let pid_file = f.base.join("companion-pid");
    let argv = f.base.join("idb-argv");
    let companion = f.base.join("idb_companion");
    let client = f.base.join("idb");
    script(
        &companion,
        &format!(
            r#"[ "$1" = --udid ] && [ "$2" = {PRIMARY} ] && [ "$3" = --grpc-domain-sock ] || exit 91
printf '%s' "$$" > {pid}
exec /usr/bin/nc -lU "$4""#,
            pid = shell_path(&pid_file),
        ),
    );
    script(
        &client,
        &format!(
            r#"printf '%s ' "$@" >> {argv}
printf '\n' >> {argv}
for last; do :; done
case "$4" in
 describe-all) printf '%s' '[{{"AXLabel":"Continue","AXUniqueId":"cta.continue","type":"Button","frame":{{"x":1,"y":2,"width":3,"height":4}}}}]' ;;
 wait) if [ "$last" = missing ]; then exit 1; fi ;;
esac
exit 0"#,
            argv = shell_path(&argv),
        ),
    );
    let idb = Idb { client, companion };
    let host = f.host();
    let invoke = |actions: &[UiAction]| {
        let mut report = Report::new("ui");
        let rt = Runtime::resolve(
            &host,
            Some(&f.root),
            Role::Primary,
            true,
            &mut report,
            Deadline(Instant::now() + Duration::from_secs(30)),
        )
        .unwrap();
        let result = ui::execute(&rt, &idb, actions, false, 10, false, &mut report);
        let pid: i32 = fs::read_to_string(&pid_file).unwrap().parse().unwrap();
        assert_ne!(
            unsafe { libc::kill(pid, 0) },
            0,
            "the companion stops when the call returns"
        );
        fs::remove_file(&pid_file).unwrap();
        (
            result.map_err(|e| e.code),
            serde_json::to_value(report).unwrap(),
        )
    };
    let (result, report) = invoke(&[
        UiAction::TapId("cta.continue".into()),
        UiAction::Type("hi".into()),
        UiAction::WaitId("missing".into()),
        UiAction::Tap { x: 1, y: 1 },
    ]);
    assert_eq!(result, Err("ui_element_not_found"));
    let statuses: Vec<_> = report["result"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["status"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(statuses, ["done", "done", "failed", "not_run"]);
    assert!(
        !report.to_string().contains("\"hi\""),
        "text is never echoed"
    );
    let calls = fs::read_to_string(&argv).unwrap();
    let first = calls.lines().next().unwrap();
    assert!(first.starts_with("--companion "), "{first}");
    assert!(
        first.ends_with(" ui tap --match-key AXUniqueId --json -- cta.continue "),
        "{first}"
    );
    assert_eq!(calls.lines().count(), 3, "no action runs after a failure");
    let (result, report) = invoke(&[]);
    assert_eq!(result, Ok(()));
    let elements = report["result"]["elements"].as_array().unwrap();
    assert_eq!(elements.len(), 1);
    assert_eq!(elements[0]["id"], "cta.continue");
    assert_eq!(elements[0]["role"], "Button");
    assert_eq!(elements[0]["frame"]["height"], 4.0);
    assert_eq!(report["stage"], "ui_done");
}

#[test]
fn sim_applies_settings_in_order_and_reads_back_appearance() {
    use crate::{
        operation::{Deadline, Report, Role},
        runtime::Runtime,
        sim::{self, Appearance, Settings, StatusBar},
    };
    if !isolated_runtime_fixture("sim_applies_settings_in_order_and_reads_back_appearance") {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let active = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    let log = f.base.join("simctl");
    let state = f.base.join("appearance");
    let wrong = f.base.join("report-light");
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 simctl:list) printf '%s' {active} ;;
 simctl:ui) printf '%s\n' "$*" >> {log}
  if [ "$#" = 5 ]; then printf '%s' "$5" > {state}
  elif [ -f {wrong} ]; then printf 'light\n'
  else /bin/cat {state}; printf '\n'; fi ;;
 simctl:*) printf '%s\n' "$*" >> {log} ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            log = shell_path(&log),
            state = shell_path(&state),
            wrong = shell_path(&wrong),
        ),
    );
    let settings = Settings {
        appearance: Some(Appearance::Dark),
        privacy: vec![sim::parse_privacy("grant:photos").unwrap()],
        status_bar: Some(StatusBar::Clean),
        open_url: Some("myapp://x".into()),
        ..Settings::default()
    };
    let host = f.host();
    let invoke = || {
        let mut report = Report::new("sim");
        let rt = Runtime::resolve(
            &host,
            Some(&f.root),
            Role::Primary,
            true,
            &mut report,
            Deadline(Instant::now() + Duration::from_secs(15)),
        )
        .unwrap();
        let result = sim::execute(&rt, &settings, &mut report).map_err(|e| e.code);
        (result, serde_json::to_value(report).unwrap())
    };
    let (result, report) = invoke();
    result.unwrap();
    let calls: Vec<_> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert_eq!(calls[0], format!("simctl ui {PRIMARY} appearance dark"));
    assert_eq!(calls[1], format!("simctl ui {PRIMARY} appearance"));
    assert_eq!(
        calls[2],
        format!("simctl privacy {PRIMARY} grant photos com.fixture.app")
    );
    assert!(
        calls[3].starts_with(&format!("simctl status_bar {PRIMARY} override --time 9:41")),
        "{}",
        calls[3]
    );
    assert_eq!(calls[4], format!("simctl openurl {PRIMARY} myapp://x"));
    let applied = report["result"]["applied"].as_array().unwrap();
    assert_eq!(applied[0]["read_back"], "verified");
    assert_eq!(
        applied[3]["value"], "myapp:",
        "only the URL scheme is reported"
    );
    assert!(!report.to_string().contains("myapp://x"));
    write(&wrong, "");
    assert_eq!(invoke().0, Err("sim_read_back_mismatch"));
}

#[test]
fn sim_reduce_motion_writes_and_reads_back_the_accessibility_default() {
    use crate::{
        operation::{Deadline, Report, Role},
        runtime::Runtime,
        sim::{self, Settings, Toggle},
    };
    if !isolated_runtime_fixture(
        "sim_reduce_motion_writes_and_reads_back_the_accessibility_default",
    ) {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let active = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    let log = f.base.join("simctl");
    let state = f.base.join("reduce-motion");
    let wrong = f.base.join("report-off");
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 simctl:list) printf '%s' {active} ;;
 simctl:spawn) printf '%s\n' "$*" >> {log}
  [ "$3" = {PRIMARY} ] && [ "$4" = defaults ] && [ "$6" = com.apple.Accessibility ] && [ "$7" = ReduceMotionEnabled ] || exit 91
  if [ "$5" = write ]; then
    [ "$8" = -bool ] || exit 91
    if [ "$9" = true ]; then printf 1 > {state}; else printf 0 > {state}; fi
  elif [ -f {wrong} ]; then printf '0\n'
  else /bin/cat {state}; printf '\n'; fi ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            log = shell_path(&log),
            state = shell_path(&state),
            wrong = shell_path(&wrong),
        ),
    );
    let host = f.host();
    let invoke = |toggle| {
        let settings = Settings {
            reduce_motion: Some(toggle),
            ..Settings::default()
        };
        let mut report = Report::new("sim");
        let rt = Runtime::resolve(
            &host,
            Some(&f.root),
            Role::Primary,
            true,
            &mut report,
            Deadline(Instant::now() + Duration::from_secs(15)),
        )
        .unwrap();
        let result = sim::execute(&rt, &settings, &mut report).map_err(|e| e.code);
        (result, serde_json::to_value(report).unwrap())
    };
    let (result, report) = invoke(Toggle::Enabled);
    result.unwrap();
    let calls: Vec<_> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        calls,
        [
            format!(
                "simctl spawn {PRIMARY} defaults write com.apple.Accessibility ReduceMotionEnabled -bool true"
            ),
            format!(
                "simctl spawn {PRIMARY} defaults read com.apple.Accessibility ReduceMotionEnabled"
            ),
        ]
    );
    assert_eq!(
        report["result"]["applied"],
        json!([{"setting": "reduce-motion", "value": "enabled", "read_back": "verified"}])
    );
    let (result, report) = invoke(Toggle::Disabled);
    result.unwrap();
    assert_eq!(report["result"]["applied"][0]["value"], "disabled");
    assert!(
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .any(|line| line.ends_with("ReduceMotionEnabled -bool false"))
    );
    write(&wrong, "");
    assert_eq!(invoke(Toggle::Enabled).0, Err("sim_read_back_mismatch"));
}

#[test]
fn ui_record_wraps_actions_in_a_finalized_private_video() {
    use crate::{
        operation::{Deadline, Report, Role},
        runtime::Runtime,
        ui::{self, Idb, UiAction},
    };
    if !isolated_runtime_fixture("ui_record_wraps_actions_in_a_finalized_private_video") {
        return;
    }
    let (_tmp, f) = Fixture::new();
    let active = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    let recorder_pid = f.base.join("recorder-pid");
    let silent = f.base.join("silent");
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 simctl:list) printf '%s' {active} ;;
 simctl:io) [ "$3" = {PRIMARY} ] && [ "$4" = recordVideo ] && [ "$5" = --codec=h264 ] || exit 91
  printf '%s' "$$" > {pid}
  if [ -f {silent} ]; then /bin/sleep 0.1; exit 1; fi
  out="$6"
  trap 'printf "\000\000\000\030ftypmp42" > "$out"; printf "isom-padding" >> "$out"; exit 0' INT
  printf 'Recording started\n' >&2
  while :; do /bin/sleep 0.05; done ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            pid = shell_path(&recorder_pid),
            silent = shell_path(&silent),
        ),
    );
    let companion = f.base.join("idb_companion");
    let client = f.base.join("idb");
    script(
        &companion,
        &format!(
            r#"[ "$1" = --udid ] && [ "$2" = {PRIMARY} ] && [ "$3" = --grpc-domain-sock ] || exit 91
exec /usr/bin/nc -lU "$4""#
        ),
    );
    script(&client, "exit 91");
    let idb = Idb { client, companion };
    let host = f.host();
    let invoke = || {
        let mut report = Report::new("ui");
        let rt = Runtime::resolve(
            &host,
            Some(&f.root),
            Role::Primary,
            true,
            &mut report,
            Deadline(Instant::now() + Duration::from_secs(30)),
        )
        .unwrap();
        let result = ui::execute(
            &rt,
            &idb,
            &[UiAction::Pause(30)],
            false,
            10,
            true,
            &mut report,
        );
        let group: i32 = fs::read_to_string(&recorder_pid).unwrap().parse().unwrap();
        assert_ne!(
            unsafe { libc::kill(-group, 0) },
            0,
            "the recorder group is gone when the call returns"
        );
        (
            result.map_err(|e| e.code),
            serde_json::to_value(report).unwrap(),
        )
    };
    let (result, report) = invoke();
    assert_eq!(result, Ok(()), "{report}");
    let video = &report["result"]["video"];
    let path = Path::new(video["path"].as_str().unwrap());
    let bytes = fs::read(path).unwrap();
    assert_eq!(&bytes[4..8], b"ftyp");
    assert_eq!(video["bytes"], bytes.len());
    assert!(video["duration_ms"].as_u64().unwrap() >= 30, "{video}");
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(path.starts_with(&f.home));
    assert!(
        report["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "device_video" && a["path"] == video["path"])
    );
    assert_eq!(report["result"]["actions"][0]["status"], "done");
    assert_eq!(report["stage"], "ui_done");
    let videos = |dir: &Path| {
        fs::read_dir(dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("video-")
            })
            .count()
    };
    let cache = path.parent().unwrap().parent().unwrap().to_owned();
    assert_eq!(videos(&cache), 1);
    write(&silent, "");
    let (result, report) = invoke();
    assert_eq!(result, Err("recording_failed"), "{report}");
    assert!(report["result"].get("video").is_none());
    assert_eq!(
        videos(&cache),
        1,
        "a failed recording leaves no staging directory"
    );
}

#[test]
fn affected_tests_use_exact_verified_target_selectors_and_fall_back_for_app_changes() {
    use crate::{
        config::TestKind,
        operation::{Deadline, Report, Role},
        runtime::Runtime,
        testing,
    };
    if !isolated_runtime_fixture(
        "affected_tests_use_exact_verified_target_selectors_and_fall_back_for_app_changes",
    ) {
        return;
    }
    let (_tmp, f) = Fixture::new();
    f.closed_development_project();
    let pbx_path = f.bundle.join("project.pbxproj");
    let mut pbx = fs::read_to_string(&pbx_path).unwrap().replace(
        &format!("targets = ({APP_ID})"),
        &format!("targets = ({APP_ID}, {LIBRARY_ID}, {SECOND_APP_ID})"),
    );
    let mut tests = String::new();
    for (name, id) in [("UnitA", LIBRARY_ID), ("UnitB", SECOND_APP_ID)] {
        write(&f.root.join(format!("{name}.swift")), "let fixture = 1");
        pbx = pbx.replace(
            "    PROJECT = ",
            &format!(
                r#"    {id} = {{ isa = PBXNativeTarget; name = {name}; productType = "com.apple.product-type.bundle.unit-test"; buildPhases = ({name}_PHASE); buildConfigurationList = TARGET_CONFIGS; }};
    {name}_PHASE = {{ isa = PBXSourcesBuildPhase; files = ({name}_BUILD); }};
    {name}_BUILD = {{ isa = PBXBuildFile; fileRef = {name}_REF; }};
    {name}_REF = {{ isa = PBXFileReference; path = {name}.swift; sourceTree = SOURCE_ROOT; }};
    PROJECT = "#
            ),
        );
        tests.push_str(&format!(r#"<TestableReference skipped="NO"><BuildableReference BlueprintIdentifier="{id}" BlueprintName="{name}" ReferencedContainer="container:{BUNDLE}"/></TestableReference>"#));
    }
    write(&pbx_path, pbx);
    let scheme_path = f.bundle.join(SHARED);
    let scheme = fs::read_to_string(&scheme_path).unwrap().replace(
        "</Scheme>",
        &format!("<TestAction buildConfiguration=\"Debug\"><Testables>{tests}</Testables></TestAction></Scheme>"),
    );
    write(&scheme_path, scheme);
    let active = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64")],
    );
    let device = json!({"deviceId": PRIMARY});
    let settings = json!({"configurationId":"one","configurationName":"Default"});
    for (scope, targets) in [("all", &["UnitA", "UnitB"][..]), ("narrow", &["UnitA"][..])] {
        let count = targets.len();
        let summary = json!({
            "result":"Passed","totalTestCount":count,"passedTests":count,"failedTests":0,"skippedTests":0,"expectedFailures":0,
            "devicesAndConfigurations":[{"device":device,"testPlanConfiguration":settings,"passedTests":count,"failedTests":0,"skippedTests":0,"expectedFailures":0}],"testFailures":[]
        });
        let test_nodes: Vec<_> = targets.iter().map(|name| json!({
            "nodeType":"Unit test bundle","name":name,"children":[{"nodeType":"Test Case","name":"testFixture","nodeIdentifier":"Suite/testFixture()","result":"Passed"}]
        })).collect();
        let tree =
            json!({"devices":[device],"testPlanConfigurations":[settings],"testNodes":test_nodes});
        write(
            &f.base.join(format!("{scope}-summary")),
            summary.to_string(),
        );
        write(&f.base.join(format!("{scope}-tests")), tree.to_string());
    }
    let marker = f.base.join("test-mode");
    f.native(&format!(
        r#"
[ "${{17}}" = -resultBundlePath ] || exit 91
case "${{19}}:$#" in
 test:19) printf all > {marker} ;;
 -only-testing:UnitA:20) [ "${{20}}" = test ] && printf narrow > {marker} ;;
 *) exit 92 ;;
esac
/bin/mkdir "${{18}}""#,
        marker = shell_path(&marker),
    ));
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 simctl:list) printf '%s' {inventory} ;;
 simctl:bootstatus) [ "$3" = {PRIMARY} ] ;;
 xcresulttool:get) /bin/cat {base}/"$(/bin/cat {marker})-$4" ;;
 *) exit 91 ;;
esac"#,
            inventory = shell_quote(&active.to_string()),
            base = shell_path(&f.base),
            marker = shell_path(&marker),
        ),
    );
    let host = f.host();
    let invoke = || {
        let mut report = Report::new("test");
        let rt = Runtime::resolve(
            &host,
            Some(&f.root),
            Role::Primary,
            true,
            &mut report,
            Deadline(Instant::now() + Duration::from_secs(15)),
        )
        .unwrap();
        let plan = config::resolve_tests(&rt.root, &rt.selected, |path| host.plist(path)).unwrap();
        testing::fixture_affected(
            &rt,
            &rt.cache().unwrap(),
            &plan,
            TestKind::All,
            Some(&f.root),
            &mut report,
        )
        .unwrap();
        serde_json::to_value(report).unwrap()
    };
    let full = invoke();
    assert_eq!(
        full["result"]["affected"]["rationale"],
        "full_baseline_missing"
    );
    assert_eq!(full["result"]["affected"]["baseline_saved"], true);
    write(&f.root.join("UnitA.swift"), "let fixture = 2");
    let narrow = invoke();
    assert_eq!(
        narrow["result"]["affected"]["selected_targets"],
        json!(["UnitA"])
    );
    assert_eq!(
        narrow["result"]["affected"]["excluded_targets"],
        json!(["UnitB"])
    );
    assert_eq!(fs::read_to_string(&marker).unwrap(), "narrow");
    write(&f.root.join("App.swift"), "let revision = 2");
    let full = invoke();
    assert_eq!(
        full["result"]["affected"]["rationale"],
        "shared_or_unmapped_inputs_changed"
    );
    assert_eq!(
        full["result"]["affected"]["selected_targets"],
        json!(["UnitA", "UnitB"])
    );
    assert_eq!(fs::read_to_string(&marker).unwrap(), "all");
}

#[test]
fn runtime_switches_cloudkit_pair_sequentially_and_refuses_unknown_boots() {
    if !isolated_runtime_fixture(
        "runtime_switches_cloudkit_pair_sequentially_and_refuses_unknown_boots",
    ) {
        return;
    }
    use crate::{
        operation::{Deadline, Report, Role},
        runtime::Runtime,
    };
    let (_tmp, f) = Fixture::new();
    f.migrated();
    write(
        &f.root.join("biner.toml"),
        format!("{MIGRATED_APP}\n[app]\ncloudkit_container_id = \"iCloud.com.fixture.app\"\n"),
    );
    let state = f.base.join("sim-inventory");
    let ledger = f.base.join("sim-actions");
    let make = |primary, peer| {
        inventory(
            vec![device(PRIMARY, primary), device(PEER, peer)],
            vec![runtime("27.0", "arm64")],
        )
    };
    let shutdown = make("Shutdown", "Shutdown");
    write(&state, shutdown.to_string());
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"[ "$1" = simctl ] || exit 91
case "$2" in
 list) /bin/cat {state}; exit ;;
 boot) case "$3" in
  {primary}) printf '%s' {primary_booted} > {state} ;;
  {peer}) printf '%s' {peer_booted} > {state} ;;
  *) exit 91 ;;
 esac ;;
 shutdown) [ "$3" = {primary} ] || [ "$3" = {peer} ] || exit 91; printf '%s' {shut} > {state} ;;
 bootstatus) ;;
 *) exit 91 ;;
esac
printf '%s %s\n' "$2" "$3" >> {ledger}"#,
            state = shell_path(&state),
            ledger = shell_path(&ledger),
            primary = shell_quote(PRIMARY),
            peer = shell_quote(PEER),
            primary_booted = shell_quote(&make("Booted", "Shutdown").to_string()),
            peer_booted = shell_quote(&make("Shutdown", "Booted").to_string()),
            shut = shell_quote(&shutdown.to_string()),
        ),
    );
    let host = f.host();
    let mut report = Report::<()>::new("qa");
    let mut rt = Runtime::resolve(
        &host,
        Some(&f.root),
        Role::Primary,
        false,
        &mut report,
        // This single fixture runs three boots, two shutdowns and four
        // negative inventories through separate processes under one deadline.
        Deadline(Instant::now() + Duration::from_secs(120)),
    )
    .unwrap();
    let _slot = rt.cache().unwrap();
    rt.ready().unwrap();
    rt.switch_cloudkit(Role::Peer).unwrap();
    rt.switch_cloudkit(Role::Primary).unwrap();
    let expected = format!(
        "boot {PRIMARY}\nbootstatus {PRIMARY}\nshutdown {PRIMARY}\nboot {PEER}\nbootstatus {PEER}\nshutdown {PEER}\nboot {PRIMARY}\nbootstatus {PRIMARY}\n"
    );
    assert_eq!(fs::read_to_string(&ledger).unwrap(), expected);
    for state_value in [
        make("Shutdown", "Booted"),
        make("Booted", "Booted"),
        make("Unknown", "Shutdown"),
        make("Booting", "Booted"),
    ] {
        write(&state, state_value.to_string());
        assert!(matches!(
            rt.ready().unwrap_err().code,
            "other_pin_active" | "simulator_policy" | "destination_unavailable"
        ));
        assert!(matches!(
            rt.switch_cloudkit(Role::Peer).unwrap_err().code,
            "simulator_not_active" | "simulator_policy" | "destination_unavailable"
        ));
    }
    assert_eq!(fs::read_to_string(&ledger).unwrap(), expected);
}

#[test]
fn qa_builds_once_collects_before_tests_and_reuses_only_current_evidence() {
    if !isolated_runtime_fixture(
        "qa_builds_once_collects_before_tests_and_reuses_only_current_evidence",
    ) {
        return;
    }
    use crate::{
        operation::{Deadline, Report},
        qa,
    };
    let (_tmp, f) = Fixture::new();
    f.migrated();
    // No global git configuration, real checkout, developer identities or hooks.
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    ] {
        assert!(
            Command::new("/usr/bin/git")
                .env_clear()
                .env("HOME", &f.home)
                .env("PATH", "/usr/bin:/bin")
                .current_dir(&f.root)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    write(
        &f.root.join("biner.toml"),
        "schema_version=1\nscope='app'\n[app]\nbundle_id='com.fixture.app'\napple_team_override='TESTTEAM01'\n",
    );
    let config_file = f.root.join("biner.automation.toml");
    let contract = r#"schema_version=1
scope="app"
[qa]
journey=["Support/Journey/testSave"]
[[qa.screens]]
id="empty"
launch_args=["--fixture","Empty List"]
reference="Design/empty.png"
required=true
[[qa.screens]]
id="saved"
launch_args=["--fixture","Saved List"]
reference="Design/saved.png"
required=true
"#;
    write(&config_file, contract);
    let design = f.root.join("Design");
    fs::create_dir_all(&design).unwrap();
    let mut frame = image::RgbImage::new(64, 64);
    frame.save(design.join("launch.png")).unwrap();
    for x in 10..54 {
        frame.put_pixel(x, 32, image::Rgb([255; 3]));
    }
    for screen in ["empty", "saved"] {
        frame.save(design.join(format!("{screen}.png"))).unwrap();
    }
    let project = f.bundle.join("project.pbxproj");
    write(
        &project,
        fs::read_to_string(&project)
            .unwrap()
            .replace(
                "com.apple.product-type.framework",
                "com.apple.product-type.bundle.ui-testing",
            )
            .replace(
                "name = \"Second App\";",
                "name = \"Second App\"; buildConfigurationList = TARGET_CONFIGS;",
            )
            .replace(
                "SUPPORTED_PLATFORMS = macosx; IPHONEOS_DEPLOYMENT_TARGET = \"99\";",
                TARGET_SETTINGS,
            ),
    );
    write(
        &f.bundle.join(SHARED),
        format!(
            r#"<Scheme>
        <BuildAction><BuildActionEntries><BuildActionEntry buildForRunning="YES" buildForArchiving="YES">
            <BuildableReference BlueprintIdentifier="{APP_ID}" BlueprintName="{TARGET}" ReferencedContainer="container:{BUNDLE}"/>
        </BuildActionEntry></BuildActionEntries></BuildAction>
        <TestAction buildConfiguration="Debug"><Testables><TestableReference skipped="NO">
            <BuildableReference BlueprintIdentifier="{LIBRARY_ID}" BlueprintName="Support" ReferencedContainer="container:{BUNDLE}"/>
        </TestableReference></Testables></TestAction><ArchiveAction buildConfiguration="Release"/>
    </Scheme>"#
        ),
    );
    let ledger = f.base.join("events");
    let host = f.host();
    let deadline = Deadline(Instant::now() + Duration::from_secs(60));
    let invoke = |plan: bool, candidate: Option<&Path>, visual: Option<&Path>| {
        let project = config::automation(Some(&f.root), &host).unwrap();
        let mut report = Report::new("qa");
        let result = qa::perform(
            &host,
            &project,
            deadline,
            &mut report,
            plan,
            candidate,
            visual,
        );
        (result, report)
    };
    let (status, planned) = invoke(true, None, None);
    status.unwrap();
    assert!(
        planned.result.blockers.is_empty(),
        "{:?}",
        planned.result.blockers
    );
    assert!(!f.home.join("Library/Caches/biner").exists());
    assert_eq!(f.spawns(), 0);
    write(
        &config_file,
        contract.replace("[qa]", "[qa]\npurchase_mode='storekit_testing'"),
    );
    assert_eq!(
        invoke(false, None, None).0.unwrap_err().code,
        "purchase_qa_unverified"
    );
    assert_eq!(f.spawns(), 0);
    write(&config_file, contract);
    let app=f.home.join(format!("Library/Developer/CoreSimulator/Devices/{PRIMARY}/data/Containers/Bundle/Application/{PEER}/Fixture.app"));
    fs::create_dir_all(f.home.join("Library/Logs/DiagnosticReports")).unwrap();
    let device = json!({"deviceId":PRIMARY});
    let configuration = json!({"configurationId":"one","configurationName":"Default"});
    let summary = json!({"result":"Passed","totalTestCount":1,"passedTests":1,"failedTests":0,"skippedTests":0,"expectedFailures":0,
        "devicesAndConfigurations":[{"device":device,"testPlanConfiguration":configuration,"passedTests":1,"failedTests":0,"skippedTests":0,"expectedFailures":0}],"testFailures":[]});
    let url = "test://Support/Journey/testSave";
    let tests = json!({"devices":[device],"testPlanConfigurations":[configuration],"testNodes":[{"nodeType":"Test Plan","name":"Fixture Scheme","result":"Passed","children":[
        {"nodeType":"UI test bundle","name":"Support","children":[{"nodeType":"Test Case","name":"testSave","nodeIdentifier":"Journey/testSave()","nodeIdentifierURL":url,"result":"Passed"}]}]}]});
    let manifest = json!([{"testIdentifier":"Journey/testSave()","testIdentifierURL":url,"attachments":[
        {"exportedFileName":"proof.json","suggestedHumanReadableName":"biner-qa.json","isAssociatedWithFailure":false,"configurationName":"Default","deviceId":PRIMARY}]}]);
    let assertion = json!({"schema_version":1,"run_id":"%s","phase":"primary","test_id":"Support/Journey/testSave",
        "identity":{"bundle_id":"com.fixture.app","version":"1.0","build_number":"2","platform":"IOS"},
        "observation":{"kind":"journey","property":"saved list","expected":"groceries","observed":"groceries"}});
    f.native(&format!(r#"case "${{11}}" in
 build)
  printf 'build\n' >> {ledger}
  app="${{10}}/Build/Products/Debug-iphonesimulator/Fixture.app"
  /bin/mkdir -p "$app"
  printf '%s' '<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.fixture.app</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleSupportedPlatforms</key><array><string>iPhoneSimulator</string></array><key>CFBundleExecutable</key><string>Fixture</string><key>CFBundleShortVersionString</key><string>1.0</string><key>CFBundleVersion</key><string>2</string></dict></plist>' > "$app/Info.plist"
  printf executable > "$app/Fixture"
  /bin/chmod 700 "$app/Fixture"
  printf "Validate %s (in target '%s' from project '%s')\n" "$app" '{TARGET}' '{PROJECT}' ;;
 -parallel-testing-enabled)
  [ "${{12}}" = NO ] && [ "${{14}}" = 1 ] && [ "${{16}}" = 1 ] && [ "${{17}}" = -resultBundlePath ] || exit 92
  [ "${{19}}" = -only-testing:Support/Journey/testSave ] && [ "${{20}}" = test ] && [ "$#" = 20 ] || exit 92
  [ "$TEST_RUNNER_BINER_QA_PHASE" = primary ]
  printf 'test\n' >> {ledger}
  /bin/mkdir "${{18}}"
  printf {assertion} "$TEST_RUNNER_BINER_QA_RUN_ID" > "${{18}}/proof.json" ;;
 *) exit 91 ;;
esac"#,ledger=shell_path(&ledger),assertion=shell_quote(&assertion.to_string())));
    let active = inventory(
        vec![
            self::device(PRIMARY, "Booted"),
            self::device(PEER, "Shutdown"),
        ],
        vec![runtime("27.0", "arm64")],
    );
    script(
        &f.tools.join("xcrun"),
        &format!(
            r#"case "$1:$2" in
 vtool:*) printf ' platform IOSSIMULATOR\n' ;;
 simctl:list) printf '%s' {active} ;;
 simctl:bootstatus) [ "$3" = {PRIMARY} ] ;;
 simctl:install) /bin/mkdir -p {app}; /bin/cp "$4/Info.plist" "$4/Fixture" {app} ;;
 simctl:launch) [ "$4" = {PRIMARY} ] && [ "$6" = --fixture ] || exit 91
  printf '%s\n' "$7" >> {ledger}; printf '%s: 4321\n' "$5" ;;
 simctl:io) [ "$4" = screenshot ] && [ "$5" = --type=png ] || exit 91
  if ! /usr/bin/grep -q '^launch-frame$' {ledger}; then
    printf 'launch-frame\n' >> {ledger}; /bin/cp {blank} "$6"
  else
    printf 'capture\n' >> {ledger}; /bin/cp {png} "$6"
  fi ;;
 simctl:get_app_container) printf '%s\n' {app} ;;
 simctl:spawn) printf 'logs\n' >> {ledger}; printf '%s\n' '{{"finished":1,"count":0}}' ;;
 xcresulttool:get) case "$4" in
    summary) printf '%s' {summary} ;;
    tests) printf '%s' {tests} ;;
    *) exit 91 ;;
 esac ;;
 xcresulttool:export)
  [ "$3" = attachments ] && [ "$5" = 0.5.0 ] && [ "$7" = '{url}' ] || exit 91
  printf '%s' {manifest} > "${{11}}/manifest.json"
  /bin/cp "$9/proof.json" "${{11}}/proof.json" ;;
 *) exit 91 ;;
esac"#,
            active = shell_quote(&active.to_string()),
            ledger = shell_path(&ledger),
            app = shell_path(&app),
            blank = shell_path(&design.join("launch.png")),
            png = shell_path(&design.join("empty.png")),
            tests = shell_quote(&tests.to_string()),
            summary = shell_quote(&summary.to_string()),
            manifest = shell_quote(&manifest.to_string())
        ),
    );
    let (outcome, partial) = invoke(false, None, None);
    assert_eq!(outcome.unwrap_err().code, "visual_qa_missing");
    let candidate = partial.result.candidate.unwrap();
    let proof: Value = crate::operation::read_receipt(&candidate).unwrap();
    assert_eq!(
        fs::read_to_string(&ledger).unwrap(),
        "build\nEmpty List\nlaunch-frame\ncapture\ncapture\nSaved List\ncapture\ncapture\nlogs\ntest\n"
    );
    assert_eq!(
        proof["captures"][0]["capture_sha256"],
        crate::plan::hash(&fs::read(design.join("empty.png")).unwrap())
    );
    assert_eq!(f.spawns(), 2);
    let comparisons:Vec<_>=proof["captures"].as_array().unwrap().iter().map(|screen|json!({
        "id":screen["id"],"reference_sha256":screen["reference_sha256"],"capture_sha256":screen["capture_sha256"],"status":"PASS",
        "evidence":{"source":"visual_test","components":"Row spacing verified","icons":"Exported icons verified",
            "typography":"Body metrics verified","shadows":"Shadow radius verified","motion":"Animation timing verified","edge_states":"Empty state verified"}
    })).collect();
    let visual = f.base.join("comparison.json");
    crate::operation::save_receipt(&visual,&json!({"schema_version":1,"source_lineage":format!("sha256:{}",proof["lineage"]["sha256"].as_str().unwrap()),"screens":comparisons})).unwrap();
    invoke(false, Some(&candidate), Some(&visual)).0.unwrap();
    invoke(false, Some(&candidate), None).0.unwrap();
    let folder = candidate.parent().unwrap();
    let moved = folder.with_file_name("run-another");
    fs::rename(folder, &moved).unwrap();
    assert_eq!(
        invoke(false, Some(&moved.join("candidate.json")), None)
            .0
            .unwrap_err()
            .code,
        "qa_evidence_mismatch"
    );
    fs::rename(&moved, folder).unwrap();
    write(
        &f.root.join("App Sources/Edited.swift"),
        "let changed = true",
    );
    assert_eq!(
        invoke(false, Some(&candidate), None).0.unwrap_err().code,
        "qa_evidence_mismatch"
    );
    assert_eq!(f.spawns(), 2);
}

#[test]
fn archive_selection_uses_release_action_without_simulator_pins() {
    let (_tmp, f) = Fixture::new();
    f.migrated();
    let app = f.root.join("biner.toml");
    write(
        &app,
        "schema_version = 1\nscope = \"app\"\n[app]\napple_team_override = \"TESTTEAM01\"\nbundle_id = \"com.fixture.app\"\n",
    );
    let machine = f.base.join("biner.local.toml");
    write(
        &machine,
        "schema_version = 1\nscope = \"local\"\n[machine]\n",
    );
    chmod(&machine, 0o600);
    let scheme = f.bundle.join(SHARED);
    let release = |configuration| {
        format!(
            r#"<Scheme>
        <BuildAction><BuildActionEntries><BuildActionEntry buildForArchiving="YES" buildForRunning="NO">
            <BuildableReference BlueprintIdentifier="{APP_ID}" BlueprintName="{TARGET}" ReferencedContainer="container:{BUNDLE}"/>
        </BuildActionEntry></BuildActionEntries></BuildAction>
        <ArchiveAction buildConfiguration="{configuration}"/>
        </Scheme>"#
        )
    };
    write(&scheme, release("Release"));
    let host = f.host();
    let resolve =
        || config::resolve_distribution(&f.root, None, &f.home, false, |path| host.plist(path));
    let selected = resolve().unwrap();
    assert_eq!(selected.bundle_id, "com.fixture.app");
    assert_eq!(selected.team, "TESTTEAM01");
    assert!(selected.private_pins.iter().all(Option::is_none));
    write(&scheme, release("Debug"));
    assert!(matches!(resolve(), Err(reason) if reason.contains("Release Archive action")));
    assert_eq!(f.spawns(), 0);
}

const PROJECT: &str = "Native Project";
const BUNDLE: &str = "Native Project.xcodeproj";
const TARGET: &str = "Running App";
const SCHEME: &str = "Fixture Scheme";
const SHARED: &str = "xcshareddata/xcschemes/Fixture Scheme.xcscheme";
const APP_ID: &str = "A00000000000000000000001";
const LIBRARY_ID: &str = "A00000000000000000000002";
const SECOND_APP_ID: &str = "A00000000000000000000003";
const PRIMARY: &str = "abcdefab-cdef-1234-8abc-0123456789ab";
const PEER: &str = "22222222-2222-2222-2222-222222222222";
const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-0";
const HARNESS_ROOT: &str = "BINER_UNIT_BUILD_FIXTURE_ROOT";
const PRIVATE: &str = "PRIVATE_BUILD_FIXTURE_SELECTOR";
const MIGRATED_APP: &str = r#"schema_version = 1
scope = "app"

[integrations]
app_store_connect = true
revenuecat = true
sentry = true
"#;
const STUDIO_TOML: &str = r#"schema_version = 1
scope = "studio"

[studio]
physical_device_policy = "simulator_only"
manual_owner_app_testing = false
purchase_qa_mode = "account_free_simulator"
apple_sandbox_purchase_testing = "opt_in_only"
sandbox_apple_account_required = false
mandatory_testflight_distribution = false
simulator_limitations_policy = "standing_owner_accepted_not_tested"
local_target_mode = "simulator"
routine_max_booted_simulators = 1
icloud_pair_max_booted_simulators = 1
allowed_local_simulators = "pinned_pair_only"
simulator_runtime_policy = "existing_installed_runtimes_only"
routine_mobile_text_size = "default"
routine_accessibility_size_matrix = false
xcode_parallel_testing = false
"#;
const PROJECT_SETTINGS: &str = r#"
    SDKROOT = iphoneos;
    SUPPORTED_PLATFORMS = "iphoneos iphonesimulator";
    IPHONEOS_DEPLOYMENT_TARGET = "17.0";
"#;
const TARGET_SETTINGS: &str = r#"
    PRODUCT_BUNDLE_IDENTIFIER = com.fixture.app;
    IPHONEOS_DEPLOYMENT_TARGET = "18.0";
"#;
const GEN: &str = "name: Native Project
options:
  deploymentTarget:
    iOS: '18'
settings:
  base:
    SDKROOT: iphoneos
    SUPPORTED_PLATFORMS: iphoneos iphonesimulator
    IPHONEOS_DEPLOYMENT_TARGET: '17'
targets:
  Running App:
    type: application
    platform: iOS
    deploymentTarget: '18.0'
    configFiles:
      Debug: Build Settings/Private.xcconfig
    settings:
      PRODUCT_BUNDLE_IDENTIFIER: deliberately-ignored
      groups: [Private]
      base:
        IPHONEOS_DEPLOYMENT_TARGET: '17'
      configs:
        dEbUg:
          IPHONEOS_DEPLOYMENT_TARGET: '18.0.0'
        Release:
          SUPPORTED_PLATFORMS: macosx
          IPHONEOS_DEPLOYMENT_TARGET: '99'
schemes:
  Fixture Scheme: {}
";

struct Fixture {
    base: PathBuf,
    home: PathBuf,
    root: PathBuf,
    bundle: PathBuf,
    cwd: PathBuf,
    developer: PathBuf,
    tools: PathBuf,
}

impl Fixture {
    fn at(base: PathBuf) -> Self {
        let root = base.join("Native Checkout");
        Self {
            home: base.join("Account Home"),
            bundle: root.join(BUNDLE),
            cwd: root.join("App Sources/Nested"),
            developer: base.join("Fixture Xcode.app/Contents/Developer"),
            tools: base.join("Probe Fixtures"),
            base,
            root,
        }
    }

    fn new() -> (tempfile::TempDir, Self) {
        let temp = tempfile::tempdir().unwrap();
        let f = Self::at(temp.path().canonicalize().unwrap());
        for dir in [&f.home, &f.cwd, &f.sdks()] {
            fs::create_dir_all(dir).unwrap();
        }
        // Apple's SDKs tree need only be contained; it can be group-writable.
        chmod(&f.sdks(), 0o775);
        f.pins(Some(PRIMARY), "");
        f.pbx(PROJECT_SETTINGS, TARGET_SETTINGS);
        f.scheme(&f.bundle, &[&running_entry(BUNDLE, APP_ID, TARGET)]);
        f.native("printf 'fixture output\\n'");
        f.tool(
            "plutil",
            r#"[ "$#" -eq 6 ]
[ "$1" = -convert ] && [ "$2" = json ] && [ "$3" = -o ] && [ "$4" = - ] && [ "$5" = -- ] || exit 91
exec /usr/bin/plutil "$@""#,
        );
        f.tool(
            "xcode-select",
            &format!(
                "[ \"$#\" -eq 1 ]\n[ \"$1\" = -p ]\nprintf 'select\\n' >> {}\nprintf '%s\\n' {}",
                shell_path(&f.probe_log()),
                shell_path(&f.developer),
            ),
        );
        f.arch("arm64");
        f.sim(&inventory(
            vec![
                device(&PRIMARY.to_ascii_uppercase(), "Shutdown"),
                device(PEER, "Booted"),
            ],
            vec![runtime("27.0", "arm64")],
        ));
        (temp, f)
    }

    fn host(&self) -> BuildHost {
        BuildHost {
            cwd: self.cwd.clone(),
            home: self.home.clone(),
            developer_override: None,
            plutil: self.tools.join("plutil"),
            xcode_select: self.tools.join("xcode-select"),
            xcrun: self.tools.join("xcrun"),
            uname: self.tools.join("uname"),
        }
    }

    fn run(&self, explicit: Option<&Path>) -> Value {
        run_fixture(&self.host(), explicit)
    }

    fn pins(&self, primary: Option<&str>, app: &str) {
        let primary = primary.map_or_else(String::new, |id| {
            format!("  primary_simulator_udid: {id}\n")
        });
        write(
            &self.root.join("AGENTS.md"),
            format!(
                "# Fixture\n```yaml\nstudio:\n{primary}  icloud_peer_simulator_udid: {PEER}\napp:\n  bundle_id: com.fixture.app\n{app}```\n"
            ),
        );
    }

    fn migrated(&self) -> String {
        write(
            &self.root.join("AGENTS.md"),
            "# Project instructions only\n",
        );
        write(&self.root.join("biner.toml"), MIGRATED_APP);
        write(&self.base.join("biner.toml"), STUDIO_TOML);
        let machine = format!(
            r#"schema_version = 1
scope = "local"

[machine]
primary_simulator_name = "{PRIVATE}_primary"
primary_simulator_udid = "{PRIMARY}"
icloud_peer_simulator_name = "{PRIVATE}_peer"
icloud_peer_simulator_udid = "{PEER}"
cloudflare_account_label = "{PRIVATE}_account"
shared_env_file = "{PRIVATE}.envrc"
"#
        );
        let local = self.base.join("biner.local.toml");
        write(&local, &machine);
        chmod(&local, 0o600);
        machine
    }

    fn pbx(&self, project_settings: &str, target_settings: &str) {
        write(
            &self.bundle.join("project.pbxproj"),
            format!(
                r#"// !$*UTF8*$!
{{
  archiveVersion = 1;
  classes = {{}};
  objectVersion = 56;
  rootObject = PROJECT;
  objects = {{
    PROJECT = {{
      isa = PBXProject;
      targets = ({APP_ID}, {LIBRARY_ID}, {SECOND_APP_ID});
      buildConfigurationList = PROJECT_CONFIGS;
    }};
    {APP_ID} = {{
      isa = PBXNativeTarget;
      name = "{TARGET}";
      productType = "com.apple.product-type.application";
      buildConfigurationList = TARGET_CONFIGS;
    }};
    {LIBRARY_ID} = {{
      isa = PBXNativeTarget;
      name = Support;
      productType = "com.apple.product-type.framework";
    }};
    {SECOND_APP_ID} = {{
      isa = PBXNativeTarget;
      name = "Second App";
      productType = "com.apple.product-type.application";
    }};
    PROJECT_CONFIGS = {{ isa = XCConfigurationList; buildConfigurations = (PROJECT_DEBUG); }};
    TARGET_CONFIGS = {{ isa = XCConfigurationList; buildConfigurations = (TARGET_DEBUG, TARGET_RELEASE); }};
    PROJECT_DEBUG = {{ isa = XCBuildConfiguration; name = Debug; buildSettings = {{ {project_settings} }}; }};
    TARGET_DEBUG = {{ isa = XCBuildConfiguration; name = Debug; buildSettings = {{ {target_settings} }}; }};
    TARGET_RELEASE = {{
      isa = XCBuildConfiguration;
      name = Release;
      buildSettings = {{ SUPPORTED_PLATFORMS = macosx; IPHONEOS_DEPLOYMENT_TARGET = "99"; }};
    }};
  }};
}}
"#
            ),
        );
    }

    fn closed_development_project(&self) {
        write(&self.root.join("App.swift"), "let revision = 1");
        for path in [
            self.developer.parent().unwrap().join("version.plist"),
            self.sdks().join("iPhoneSimulator.sdk/SDKSettings.json"),
            self.developer
                .join("Toolchains/XcodeDefault.xctoolchain/usr/bin/swiftc"),
        ] {
            write(&path, "toolchain fixture");
        }
        write(
            &self.bundle.join("project.pbxproj"),
            format!(
                r#"// !$*UTF8*$!
{{
  archiveVersion = 1; classes = {{}}; objectVersion = 56;
  rootObject = PROJECT;
  objects = {{
    PROJECT = {{ isa = PBXProject; targets = ({APP_ID}); buildConfigurationList = PROJECT_CONFIGS; mainGroup = ROOT_GROUP; }};
    ROOT_GROUP = {{ isa = PBXGroup; sourceTree = "<group>"; children = (SOURCE); }};
    SOURCE = {{ isa = PBXFileReference; path = App.swift; sourceTree = "<group>"; }};
    SOURCES = {{ isa = PBXSourcesBuildPhase; files = (SOURCE_FILE); }};
    SOURCE_FILE = {{ isa = PBXBuildFile; fileRef = SOURCE; }};
    {APP_ID} = {{ isa = PBXNativeTarget; name = "{TARGET}"; productType = "com.apple.product-type.application"; buildPhases = (SOURCES); buildConfigurationList = TARGET_CONFIGS; }};
    PROJECT_CONFIGS = {{ isa = XCConfigurationList; buildConfigurations = (PROJECT_DEBUG); }};
    TARGET_CONFIGS = {{ isa = XCConfigurationList; buildConfigurations = (TARGET_DEBUG); }};
    PROJECT_DEBUG = {{ isa = XCBuildConfiguration; name = Debug; buildSettings = {{ {PROJECT_SETTINGS} }}; }};
    TARGET_DEBUG = {{ isa = XCBuildConfiguration; name = Debug; buildSettings = {{ {TARGET_SETTINGS} }}; }};
  }};
}}"#
            ),
        );
        write(
            &self.bundle.join(SHARED),
            format!(
                "<Scheme><BuildAction><BuildActionEntries>{}</BuildActionEntries></BuildAction></Scheme>",
                running_entry(BUNDLE, APP_ID, TARGET),
            ),
        );
    }

    fn scheme(&self, owner: &Path, entries: &[&str]) {
        write(
            &owner.join(SHARED),
            format!(
                r#"<?xml version="1.0"?>
<Scheme>
  <BuildAction><BuildActionEntries>
    {}
    <BuildActionEntry buildForRunning="NO" buildForArchiving="YES">
      <BuildableReference BlueprintIdentifier="NotRunning" BlueprintName="Archive" ReferencedContainer="container:Absent.xcodeproj"/>
    </BuildActionEntry>
  </BuildActionEntries></BuildAction>
  <LaunchAction><BuildableProductRunnable><BuildableReference BlueprintName="NotBuildEvidence"/></BuildableProductRunnable></LaunchAction>
</Scheme>
"#,
                entries.concat()
            ),
        );
    }

    fn workspace(&self, path: &Path, refs: &str) {
        write(
            &path.join("contents.xcworkspacedata"),
            format!(r#"<?xml version="1.0"?><Workspace version="1.0">{refs}</Workspace>"#),
        );
    }

    fn sdks(&self) -> PathBuf {
        self.developer
            .join("Platforms/iPhoneSimulator.platform/Developer/SDKs")
    }

    fn executable(&self) -> PathBuf {
        self.developer.join("usr/bin/xcodebuild")
    }

    fn probe_log(&self) -> PathBuf {
        self.base.join("probes")
    }

    fn tool(&self, name: &str, body: &str) {
        script(
            &self.tools.join(name),
            &format!(
                r#"[ "$HOME" = /var/empty ]
[ "$PATH" = /usr/bin:/bin:/usr/sbin:/sbin ]
[ "$LC_ALL" = C ]
[ "$NO_COLOR" = 1 ]
[ "$(pwd -P)" = {} ]
{body}"#,
                shell_path(&Path::new("/var/empty").canonicalize().unwrap()),
            ),
        );
    }

    fn sim_raw(&self, raw: &str) {
        self.tool(
            "xcrun",
            &format!(
                r#"if [ "$#" -ne 3 ] || [ "$1" != simctl ] || [ "$2" != list ] || [ "$3" != --json ]; then
  printf 'unexpected xcrun\n' >> {log}
  exit 91
fi
[ "${{DEVELOPER_DIR-}}" = {} ]
printf 'list\n' >> {log}
printf '%s\n' {}"#,
                shell_path(&self.developer),
                shell_quote(raw),
                log = shell_path(&self.probe_log()),
            ),
        );
    }

    fn sim(&self, inventory: &Value) {
        self.sim_raw(&inventory.to_string());
    }

    fn arch(&self, value: &str) {
        self.tool(
            "uname",
            &format!(
                "[ \"$#\" -eq 1 ]\n[ \"$1\" = -m ]\n[ -z \"${{DEVELOPER_DIR+x}}\" ]\nprintf 'arch\\n' >> {}\nprintf '%s\\n' {}",
                shell_path(&self.probe_log()),
                shell_quote(value),
            ),
        );
    }

    fn native(&self, body: &str) {
        script(
            &self.executable(),
            &format!(
                r#"printf 'spawn\n' >> {}
printf '%s\n' "$@" > {}
pwd -P > {}
/usr/bin/env | /usr/bin/cut -d= -f1 | /usr/bin/sort > {}
[ "$HOME" = {} ]
[ "$DEVELOPER_DIR" = {} ]
[ "$PATH" = /usr/bin:/bin:/usr/sbin:/sbin ]
[ "$LC_ALL" = C ]
[ "$NO_COLOR" = 1 ]
{body}"#,
                shell_path(&self.base.join("spawns")),
                shell_path(&self.base.join("argv")),
                shell_path(&self.base.join("cwd")),
                shell_path(&self.base.join("env-names")),
                shell_path(&self.home),
                shell_path(&self.developer),
            ),
        );
    }

    fn product(&self, suffix: &str) {
        self.native(&format!(
            r#"product="${{10}}/Build/Products/Debug-iphonesimulator/Product Space.app"
/bin/mkdir -p "$product"
printf '<plist version="1.0"><dict/></plist>\n' > "$product/Info.plist"
printf "Validate %s (in target '%s' from project '%s')\n" "$product" '{TARGET}' '{PROJECT}'
{suffix}"#
        ));
    }

    fn spawns(&self) -> usize {
        match fs::read_to_string(self.base.join("spawns")) {
            Ok(text) => text.lines().count(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => 0,
            Err(err) => panic!("could not read native spawn record: {err}"),
        }
    }

    fn subprocess(&self) -> Command {
        let (_, module) = module_path!().split_once("::").unwrap();
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            &format!("{module}::fixture_subprocess"),
            "--nocapture",
        ])
        .current_dir(&self.cwd)
        .env_clear()
        .env(HARNESS_ROOT, &self.base)
        .env("HOME", self.base.join("Wrong Home"))
        .env("PATH", &self.tools)
        .env("DEVELOPER_DIR", "/fixture-wrong-developer")
        .env("ASC_API_KEY", "fixture-only-credential")
        .env("GITHUB_TOKEN", "fixture-only-token")
        .env("HTTPS_PROXY", "http://fixture.invalid:1234")
        .env("DYLD_FALLBACK_LIBRARY_PATH", "/fixture-unused-library-path");
        cmd
    }

    fn reject(&self, report: &Value, code: FailureCode, before: Before, reason: &str) {
        self.assert_preflight(report, code, before, reason);
        assert_eq!(self.spawns(), 0, "unexpected native spawn: {report}");
        if matches!(before, Before::Scope | Before::Selection) {
            assert!(
                !self.probe_log().exists(),
                "invalid selection reached host probes"
            );
        }
        if !matches!(before, Before::Cache) {
            assert!(
                !self.home.join("Library").exists(),
                "preflight failure wrote the cache"
            );
        }
    }

    fn assert_preflight(&self, report: &Value, code: FailureCode, before: Before, reason: &str) {
        assert_eq!(report["status"], "FAIL", "{report}");
        assert_eq!(report["failure"]["code"], json!(code), "{report}");
        assert!(
            report["failure"]["message"]
                .as_str()
                .unwrap()
                .contains(reason),
            "{report}"
        );
        let project = (!matches!(before, Before::Scope)).then(|| self.root.to_string_lossy());
        let scheme = matches!(before, Before::Destination | Before::Cache).then_some(SCHEME);
        let destination = matches!(before, Before::Cache).then_some(PRIMARY);
        assert_eq!(
            report["project_path"].as_str(),
            project.as_deref(),
            "{report}"
        );
        assert_eq!(report["scheme"].as_str(), scheme, "{report}");
        assert_eq!(report["destination_udid"].as_str(), destination, "{report}");
        assert_eq!(report["configuration"], "Debug");
        for field in [
            "app_path",
            "derived_data_path",
            "log_path",
            "xcodebuild_exit_code",
        ] {
            assert_eq!(report[field], Value::Null, "{field}: {report}");
        }
        assert_eq!(report["diagnostics"], json!([]));
        assert_eq!(report["error_count"], 0);
        assert_eq!(report["warning_count"], 0);
        assert_eq!(report["diagnostics_truncated"], false);
        assert_eq!(report["log_truncated"], false);
    }
}

// Last preflight milestone: scope is unset, only scope is known, the scheme is known,
// or the destination is known too, respectively.
#[derive(Clone, Copy)]
enum Before {
    Scope,
    Selection,
    Destination,
    Cache,
}

fn run_fixture(host: &BuildHost, explicit: Option<&Path>) -> Value {
    let started = Instant::now();
    let mut report = BuildReport::new();
    let result = build(host, explicit, Duration::from_secs(30), &mut report);
    let expected_exit = u8::from(result.is_err());
    if let Err((code, message)) = result {
        report.fail(code, message);
    }
    assert_eq!(report.exit_code(), expected_exit);
    report.duration_ms = started.elapsed().as_millis();
    let mut out = Vec::new();
    report.write(&mut out, true).unwrap();
    assert!(out.ends_with(b"\n"));
    assert_eq!(out.split(|byte| *byte == b'\n').count(), 2);
    serde_json::from_slice(&out).unwrap()
}

fn running_entry(bundle: &str, id: &str, target: &str) -> String {
    format!(
        r#"<BuildActionEntry buildForRunning="YES">
             <BuildableReference BuildableIdentifier="primary" BlueprintIdentifier="{id}" BlueprintName="{target}" ReferencedContainer="container:{bundle}"/>
           </BuildActionEntry>"#
    )
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn script(path: &Path, body: &str) {
    write(path, format!("#!/bin/sh\nset -eu\n{body}\n"));
    chmod(path, 0o755);
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn shell_path(path: &Path) -> String {
    shell_quote(path.to_str().unwrap())
}

fn inventory(devices: Vec<Value>, runtimes: Vec<Value>) -> Value {
    json!({"devices": { (RUNTIME): devices }, "runtimes": runtimes})
}

fn runtime(version: &str, arch: &str) -> Value {
    json!({"identifier": RUNTIME, "version": version, "buildversion": "27-fixture-a", "platform": "iOS", "isAvailable": true, "supportedArchitectures": [arch]})
}

fn device(udid: &str, state: &str) -> Value {
    json!({"udid": udid, "name": "Unrelated Display Name", "state": state, "isAvailable": true, "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-17"})
}

fn pass(report: &Value) {
    pass_with_destination(report, Some(PRIMARY));
}

fn pass_with_destination(report: &Value, destination: Option<&str>) {
    assert_eq!(report["status"], "PASS", "{report}");
    assert_eq!(report["failure"], Value::Null);
    assert_eq!(report["xcodebuild_exit_code"], 0);
    assert_eq!(report["scheme"], SCHEME);
    assert_eq!(report["configuration"], "Debug");
    assert_eq!(report["destination_udid"], json!(destination));
}

fn reject_private_output(report: &Value) {
    let output = report.to_string().to_ascii_lowercase();
    for selector in [PRIVATE, PRIMARY, PEER] {
        assert!(
            !output.contains(&selector.to_ascii_lowercase()),
            "build leaked a private selector"
        );
    }
}

fn report_path<'a>(report: &'a Value, key: &str) -> &'a Path {
    let path = Path::new(
        report[key]
            .as_str()
            .unwrap_or_else(|| panic!("missing {key}: {report}")),
    );
    assert!(path.is_absolute(), "{path:?}");
    path
}

fn assert_args(f: &Fixture, report: &Value, flag: &str, bundle: &Path) {
    let args = fs::read_to_string(f.base.join("argv")).unwrap();
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        [
            flag,
            bundle.to_str().unwrap(),
            "-scheme",
            SCHEME,
            "-configuration",
            "Debug",
            "-destination",
            &format!("platform=iOS Simulator,id={PRIMARY}"),
            "-derivedDataPath",
            report_path(report, "derived_data_path").to_str().unwrap(),
            "build",
        ],
    );
}

fn snapshot(path: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    fn visit(root: &Path, dir: &Path, result: &mut BTreeMap<PathBuf, (u32, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            let (bytes, descend) = if meta.is_symlink() {
                (
                    fs::read_link(&path)
                        .unwrap()
                        .as_os_str()
                        .as_bytes()
                        .to_vec(),
                    false,
                )
            } else if meta.is_file() {
                (fs::read(&path).unwrap(), false)
            } else {
                (Vec::new(), true)
            };
            result.insert(
                path.strip_prefix(root).unwrap().into(),
                (meta.mode(), bytes),
            );
            if descend {
                visit(root, &path, result);
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(path, path, &mut result);
    result
}

#[test]
fn fixture_subprocess() {
    let Some(base) = env::var_os(HARNESS_ROOT) else {
        return;
    };
    let f = Fixture::at(base.into());
    let mut host = f.host();
    host.cwd = env::current_dir().unwrap();
    host.developer_override = Some(
        f.developer
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .as_os_str()
            .into(),
    );
    let report = run_fixture(&host, None);
    pass(&report);
    assert_args(&f, &report, "-project", &f.bundle);
    println!("fixture-json: {report}");
}

fn subprocess_report(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    let reports = stdout
        .match_indices("fixture-json: ")
        .map(|(index, marker)| stdout[index + marker.len()..].lines().next().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(reports.len(), 1, "{stdout}");
    serde_json::from_str(reports[0]).unwrap()
}

#[test]
fn isolated_implicit_build_has_exact_invocation_and_preserves_checkout() {
    let (_temp, f) = Fixture::new();
    write(&f.root.join("project.yml"), GEN);
    write(
        &f.root.join("PROJECT_CONTEXT.yaml"),
        "minimum_ios: '18.0.0'\nbundle_id: com.fixture.app\n",
    );
    f.pins(
        Some(PRIMARY),
        "  app_target: Running App\n  scheme: Fixture Scheme\n  deployment_target: '18'\n",
    );
    // XcodeGen groups and private configs are not standalone sources of build evidence.
    write(
        &f.root.join("Build Settings/Private.xcconfig"),
        "SDKROOT = macosx\nIPHONEOS_DEPLOYMENT_TARGET = 99\n",
    );
    symlink(f.base.join("nonexistent-private-env"), f.root.join(".env")).unwrap();
    f.product("");
    let before = snapshot(&f.root);
    let report = subprocess_report(f.subprocess().output().unwrap());
    assert_eq!(report_path(&report, "project_path"), f.root);
    let derived = report_path(&report, "derived_data_path");
    assert_eq!(
        report_path(&report, "app_path"),
        derived.join("Build/Products/Debug-iphonesimulator/Product Space.app")
    );
    assert_eq!(f.spawns(), 1);
    assert_eq!(fs::read_to_string(f.probe_log()).unwrap(), "list\narch\n");
    assert_eq!(
        Path::new(fs::read_to_string(f.base.join("cwd")).unwrap().trim_end()),
        Path::new("/var/empty").canonicalize().unwrap(),
    );
    let names = fs::read_to_string(f.base.join("env-names")).unwrap();
    // /bin/sh adds these process-local bookkeeping variables itself.
    assert_eq!(
        names
            .lines()
            .filter(|name| !matches!(*name, "PWD" | "SHLVL" | "_"))
            .collect::<Vec<_>>(),
        ["DEVELOPER_DIR", "HOME", "LC_ALL", "NO_COLOR", "PATH"],
    );
    let mut after = snapshot(&f.root);
    let (mode, config) = after.remove(Path::new("biner.toml")).unwrap();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!config.is_empty());
    assert_eq!(after, before);
}

#[test]
fn explicit_directory_project_and_workspace_variants() {
    let (_temp, f) = Fixture::new();
    let dir_alias = f.base.join("Checkout Alias");
    symlink(&f.root, &dir_alias).unwrap();
    for path in [&dir_alias, &f.root, &f.bundle] {
        let report = f.run(Some(path));
        pass(&report);
        assert_eq!(report_path(&report, "project_path"), f.root);
        assert_args(&f, &report, "-project", &f.bundle);
    }
    let workspace = f.root.join("Native Workspace.xcworkspace");
    write(
        &f.root.join("Notes.txt"),
        "allowed in-root non-project reference",
    );
    f.workspace(&workspace, &format!(r#"<Group location="group:."><FileRef location="group:{BUNDLE}"/><FileRef location="group:Notes.txt"/></Group>"#));
    write(&f.root.join("project.yml"), GEN);
    let report = f.run(Some(&workspace));
    pass(&report);
    assert_args(&f, &report, "-workspace", &workspace);

    let embedded = f.bundle.join("project.xcworkspace");
    f.workspace(&embedded, r#"<FileRef location="self:"/>"#);
    fs::remove_file(f.bundle.join(SHARED)).unwrap();
    f.scheme(
        &embedded,
        &[
            &running_entry(BUNDLE, APP_ID, TARGET),
            &running_entry(BUNDLE, LIBRARY_ID, "Support"),
        ],
    );
    let report = f.run(Some(&embedded));
    pass(&report);
    assert_eq!(report_path(&report, "project_path"), f.root);
    assert_args(&f, &report, "-workspace", &embedded);
    assert_eq!(f.spawns(), 5);
}

#[test]
fn migrated_builds_use_verified_local_destination_without_remote_inputs() {
    let (_temp, f) = Fixture::new();
    let machine = f.migrated();
    write(&f.root.join("project.yml"), GEN);
    let sourced = f.base.join("unexpected-env-execution");
    let shared_env = f.base.join(format!("{PRIVATE}.envrc"));
    write(
        &shared_env,
        format!("printf unexpected > {}\n", shell_path(&sourced)),
    );
    chmod(&shared_env, 0o600);
    f.product(&format!(
        "printf 'warning: native destination %s\\n' '{}'",
        PRIMARY.to_ascii_uppercase()
    ));

    let before = snapshot(&f.root);
    let implicit = f.run(None);
    pass_with_destination(&implicit, None);
    assert_args(&f, &implicit, "-project", &f.bundle);
    assert_eq!(implicit["warning_count"], 1);
    assert!(
        implicit["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains("native destination"),
        "{implicit}"
    );
    reject_private_output(&implicit);
    assert_eq!(snapshot(&f.root), before);

    let workspace = f.root.join("Outer.xcworkspace");
    f.workspace(
        &workspace,
        &format!(r#"<FileRef location="group:{BUNDLE}"/>"#),
    );
    write(
        &f.root.join("biner.toml"),
        format!(
            r#"{MIGRATED_APP}
[app]
bundle_id = "com.fixture.app"
xcode_project_or_workspace = "Outer.xcworkspace"
scheme = "{SCHEME}"
app_target = "{TARGET}"
deployment_target = "18"
supported_platforms = ["iphoneos", "iphonesimulator"]
"#
        ),
    );
    let before = snapshot(&f.root);
    let explicit = f.run(Some(&workspace));
    pass_with_destination(&explicit, None);
    assert_args(&f, &explicit, "-workspace", &workspace);
    reject_private_output(&explicit);
    assert_eq!(snapshot(&f.root), before);
    assert_eq!(f.spawns(), 2);
    assert_eq!(
        fs::read_to_string(f.probe_log()).unwrap(),
        "select\nlist\narch\nselect\nlist\narch\n"
    );
    assert!(!sourced.exists());
    assert_eq!(
        fs::read_to_string(f.base.join("biner.toml")).unwrap(),
        STUDIO_TOML,
    );
    let local = f.base.join("biner.local.toml");
    assert_eq!(fs::read_to_string(&local).unwrap(), machine);
    assert_eq!(fs::metadata(&local).unwrap().mode() & 0o777, 0o600);
}

#[test]
fn migrated_build_rejects_invalid_scopes_policy_and_machine_files() {
    let (_temp, f) = Fixture::new();
    let machine = f.migrated();
    let app = f.root.join("biner.toml");
    let studio = f.base.join("biner.toml");
    let local = f.base.join("biner.local.toml");
    let reject = |case: &str| {
        let report = f.run(None);
        assert_eq!(report["status"], "FAIL", "{case}: {report}");
        assert_eq!(
            report["failure"]["code"],
            json!(FailureCode::InvalidProject),
            "{case}: {report}"
        );
        assert!(report["scheme"].is_null(), "{case}: {report}");
        reject_private_output(&report);
    };

    let mut host = f.host();
    host.cwd = f.base.clone();
    f.reject(
        &run_fixture(&host, None),
        FailureCode::InvalidProject,
        Before::Scope,
        "Run biner build from",
    );

    for bad in [
        MIGRATED_APP.replace("schema_version = 1\n", ""),
        MIGRATED_APP.replace("schema_version = 1", "schema_version = 2"),
        MIGRATED_APP.replace("schema_version = 1", "schema_version = \"1\""),
        MIGRATED_APP.replace(
            "schema_version = 1",
            "schema_version = 1\nschema_version = 1",
        ),
        MIGRATED_APP.replace("scope = \"app\"", "scope = \"unknown\""),
        STUDIO_TOML.to_owned(),
        machine.clone(),
        format!("{MIGRATED_APP}\n[app]\nunknown_pin = \"{PRIVATE}\"\n"),
        format!("{MIGRATED_APP}\n[app]\nasc_app_id = 12345\n"),
        format!("{MIGRATED_APP}\n[app]\nxcode_project_or_workspace = \"../{PRIVATE}.xcodeproj\"\n"),
        format!("{MIGRATED_APP}\n[app]\nphysical_device_policy = \"allow_devices\"\n"),
        MIGRATED_APP.replace("sentry = true", "sentry = \"yes\""),
    ] {
        write(&app, &bad);
        let before = snapshot(&f.root);
        reject("invalid app manifest");
        assert_eq!(snapshot(&f.root), before);
    }
    write(&app, MIGRATED_APP);

    for policy in STUDIO_TOML.split_once("[studio]\n").unwrap().1.lines() {
        let (key, value) = policy.split_once(" = ").unwrap();
        let weaker = match value {
            "false" => "true",
            "1" => "2",
            _ => "\"unrestricted\"",
        };
        for bad in [
            STUDIO_TOML.replace(&format!("{policy}\n"), ""),
            STUDIO_TOML.replace(policy, &format!("{key} = {weaker}")),
        ] {
            write(&studio, &bad);
            reject(key);
            assert_eq!(fs::read_to_string(&studio).unwrap(), bad);
        }
    }
    write(&studio, STUDIO_TOML);

    for bad in [
        machine.replace("scope = \"local\"", "scope = \"studio\""),
        machine.replace("schema_version = 1", "schema_version = 2"),
        machine.replace(PEER, &PRIMARY.to_ascii_uppercase()),
        machine.replace(PRIMARY, PRIVATE),
        machine.replace(PEER, PRIVATE),
        format!("{machine}\napple_development_team = \"AB12CD34EF\"\n"),
        machine.replace(".envrc\"", "/../escape.envrc\""),
    ] {
        write(&local, &bad);
        reject("invalid machine manifest");
        assert_eq!(fs::read_to_string(&local).unwrap(), bad);
    }
    write(&local, &machine);
    chmod(&local, 0o640);
    reject("machine manifest readable by group");
    assert_eq!(fs::metadata(&local).unwrap().mode() & 0o777, 0o640);
    fs::remove_file(&local).unwrap();
    reject("machine manifest missing");
    assert!(!local.exists());

    let outside = f.base.join(PRIVATE);
    write(&outside, &machine);
    chmod(&outside, 0o600);
    symlink(&outside, &local).unwrap();
    reject("symlinked machine manifest");
    assert_eq!(fs::read_link(&local).unwrap(), outside);
    assert_eq!(fs::read_to_string(&outside).unwrap(), machine);

    assert_eq!(f.spawns(), 0);
    assert!(!f.probe_log().exists());
    assert!(!f.home.join("Library").exists());
}

#[test]
fn migrated_build_inventory_enforces_exact_pin_and_host_wide_boot_limit() {
    let (_temp, f) = Fixture::new();
    f.migrated();
    let before = snapshot(&f.root);
    let mut named_decoy = device(PEER, "Shutdown");
    named_decoy["name"] = json!(format!("{PRIVATE}_primary"));
    f.sim(&inventory(
        vec![named_decoy],
        vec![runtime("27.0", "arm64")],
    ));
    let report = f.run(None);
    f.reject(
        &report,
        FailureCode::DestinationUnavailable,
        Before::Destination,
        "pinned simulator was not found",
    );
    reject_private_output(&report);

    let other_runtime = "com.apple.CoreSimulator.SimRuntime.iOS-28-0";
    let mut other = runtime("28.0", "arm64");
    other["identifier"] = json!(other_runtime);
    let mut data = inventory(
        vec![device(PRIMARY, "Booted")],
        vec![runtime("27.0", "arm64"), other],
    );
    data["devices"][other_runtime] =
        json!([device("33333333-3333-3333-3333-333333333333", "Booted")]);
    f.sim(&data);
    let report = f.run(None);
    f.reject(
        &report,
        FailureCode::DestinationUnavailable,
        Before::Destination,
        "host-wide limit is one",
    );
    reject_private_output(&report);
    assert_eq!(
        fs::read_to_string(f.probe_log()).unwrap(),
        "select\nlist\narch\nselect\nlist\n"
    );
    assert_eq!(snapshot(&f.root), before);
}

#[test]
fn scope_and_lexical_bundle_selection_fail_before_publication() {
    use FailureCode::InvalidProject;
    let (_temp, f) = Fixture::new();
    let mut host = f.host();
    host.cwd = f.home.clone();
    f.reject(
        &run_fixture(&host, None),
        InvalidProject,
        Before::Scope,
        "Run biner build from",
    );
    write(&f.cwd.join(".git"), "scope barrier");
    f.reject(
        &f.run(None),
        InvalidProject,
        Before::Scope,
        "Run biner build from",
    );
    f.reject(
        &f.run(Some(&f.base.join("Not Present.xcodeproj"))),
        InvalidProject,
        Before::Scope,
        "Run biner build from",
    );
    let cross_root = f.base.join("Redirect.xcodeproj");
    let untyped = f.root.join("Untyped Alias");
    let wrong_suffix = f.root.join("Wrong.xcworkspace");
    for alias in [&cross_root, &untyped, &wrong_suffix] {
        symlink(&f.bundle, alias).unwrap();
        f.reject(
            &f.run(Some(alias)),
            InvalidProject,
            Before::Scope,
            "Run biner build from",
        );
    }
}

#[test]
fn rejects_invalid_bundle_workspace_and_scheme_evidence() {
    type Case = (&'static str, fn(&Fixture));
    let cases: &[Case] = &[
        ("Multiple Xcode bundles", |f| {
            fs::create_dir(f.root.join("Unrelated.xcodeproj")).unwrap()
        }),
        ("XcodeGen generation workflow", |f| {
            write(&f.root.join("project.yml"), "name: Missing Generated\n")
        }),
        ("XcodeGen generation workflow", |f| {
            write(&f.root.join("project.yml"), GEN);
            fs::create_dir(f.root.join("Unrelated.xcodeproj")).unwrap();
            fs::remove_file(f.bundle.join("project.pbxproj")).unwrap();
        }),
        ("readable, in-project Xcode", |f| {
            f.pins(
                Some(PRIMARY),
                "  xcode_project_or_workspace: ../Redirect.xcodeproj\n",
            )
        }),
        ("readable, in-project Xcode", |f| {
            let other = f.base.join("Outside.xcodeproj");
            fs::create_dir(&other).unwrap();
            symlink(other, f.root.join("Escaping.xcodeproj")).unwrap();
            f.pins(
                Some(PRIMARY),
                "  xcode_project_or_workspace: Escaping.xcodeproj\n",
            );
        }),
        ("readable, in-project Xcode", |f| {
            f.workspace(&f.root.join("Main.xcworkspace"), &format!(r#"<FileRef location="group:{BUNDLE}"/><FileRef location="group:Missing.xcodeproj"/>"#))
        }),
        ("readable, in-project Xcode", |f| {
            let outside = f.base.join("Outside.xcodeproj");
            fs::create_dir(&outside).unwrap();
            symlink(outside, f.root.join("Escaping.xcodeproj")).unwrap();
            f.workspace(&f.root.join("Main.xcworkspace"), &format!(r#"<FileRef location="group:{BUNDLE}"/><FileRef location="group:Escaping.xcodeproj"/>"#));
        }),
        ("readable, in-project Xcode", |f| {
            f.workspace(
                &f.root.join("Main.xcworkspace"),
                &format!(
                    r#"<FileRef location="group:{BUNDLE}"/><FileRef location="absolute:/tmp"/>"#
                ),
            )
        }),
        ("readable, in-project Xcode", |f| {
            let nested = f.root.join("Support/Nested.xcworkspace");
            f.workspace(
                &nested,
                &format!(r#"<FileRef location="group:../{BUNDLE}"/>"#),
            );
            f.workspace(&f.root.join("Main.xcworkspace"), &format!(r#"<FileRef location="group:{BUNDLE}"/><FileRef location="group:Support/Nested.xcworkspace"/>"#));
        }),
        ("readable, in-project Xcode", |f| {
            write(&f.root.join("project.yml"), GEN);
            let other = f.root.join("Other.xcodeproj");
            write(
                &other.join("project.pbxproj"),
                fs::read(f.bundle.join("project.pbxproj")).unwrap(),
            );
            let workspace = f.root.join("Main.xcworkspace");
            f.workspace(&workspace, &format!(r#"<FileRef location="group:{BUNDLE}"/><FileRef location="group:Other.xcodeproj"/>"#));
            fs::remove_file(f.bundle.join(SHARED)).unwrap();
            f.scheme(
                &workspace,
                &[&running_entry("Other.xcodeproj", APP_ID, TARGET)],
            );
            f.pins(
                Some(PRIMARY),
                "  xcode_project_or_workspace: Main.xcworkspace\n",
            );
        }),
        ("readable, in-project Xcode", |f| {
            write(
                &f.root.join("Other.xcodeproj/project.pbxproj"),
                "not a plist",
            );
            f.workspace(&f.root.join("Main.xcworkspace"), &format!(r#"<FileRef location="group:{BUNDLE}"/><FileRef location="group:Other.xcodeproj"/>"#));
        }),
        ("exactly one valid shared scheme", |f| {
            let original = f.bundle.join(SHARED);
            let user_scheme = f
                .bundle
                .join("xcuserdata/test.xcuserdatad/xcschemes/Fixture Scheme.xcscheme");
            write(&user_scheme, fs::read(&original).unwrap());
            fs::remove_file(original).unwrap();
        }),
        ("exactly one valid shared scheme", |f| {
            let workspace = f.root.join("Main.xcworkspace");
            f.workspace(
                &workspace,
                &format!(r#"<FileRef location="group:{BUNDLE}"/>"#),
            );
            f.scheme(&workspace, &[&running_entry(BUNDLE, APP_ID, TARGET)]);
            f.pins(Some(PRIMARY), "  scheme: Fixture Scheme\n");
        }),
        ("exactly one valid shared scheme", |f| {
            write(&f.root.join("project.yml"), GEN);
            f.pins(Some(PRIMARY), "  scheme: Different Scheme\n");
        }),
        ("exactly one valid shared scheme", |f| {
            write(&f.bundle.join(SHARED), "<Scheme><Broken></Scheme>")
        }),
        ("exactly one valid shared scheme", |f| {
            let selected = f.bundle.join(SHARED);
            let outside = f.base.join("Outside.xcscheme");
            fs::rename(&selected, &outside).unwrap();
            symlink(outside, selected).unwrap();
        }),
        ("exactly one declared app", |f| f.scheme(&f.bundle, &[])),
        ("exactly one declared app", |f| {
            f.scheme(
                &f.bundle,
                &[&running_entry(BUNDLE, APP_ID, "Wrong Blueprint")],
            )
        }),
        ("exactly one declared app", |f| {
            f.pins(Some(PRIMARY), "  app_target: Second App\n")
        }),
        ("exactly one declared app", |f| {
            f.pins(Some(PRIMARY), "  app_target: Running App\n");
            f.scheme(
                &f.bundle,
                &[
                    &running_entry(BUNDLE, APP_ID, TARGET),
                    &running_entry(BUNDLE, SECOND_APP_ID, "Second App"),
                ],
            );
        }),
        ("exactly one declared app", |f| {
            let other = f.root.join("Other.xcodeproj");
            write(
                &other.join("project.pbxproj"),
                fs::read(f.bundle.join("project.pbxproj")).unwrap(),
            );
            let workspace = f.root.join("Main.xcworkspace");
            f.workspace(
                &workspace,
                &format!(r#"<FileRef location="group:{BUNDLE}"/>"#),
            );
            fs::remove_file(f.bundle.join(SHARED)).unwrap();
            f.scheme(
                &workspace,
                &[&running_entry("Other.xcodeproj", APP_ID, TARGET)],
            );
        }),
        ("exactly one declared app", |f| {
            write(
                &f.root.join("project.yml"),
                GEN.replace("  Running App:", "  Second App:"),
            )
        }),
    ];
    for &(reason, alter) in cases {
        let (_temp, f) = Fixture::new();
        alter(&f);
        f.reject(
            &f.run(None),
            FailureCode::InvalidProject,
            Before::Selection,
            reason,
        );
    }

    let (_temp, f) = Fixture::new();
    let workspace = f.root.join("Main.xcworkspace");
    f.workspace(
        &workspace,
        &format!(r#"<FileRef location="group:{BUNDLE}"/>"#),
    );
    f.pins(
        Some(PRIMARY),
        "  xcode_project_or_workspace: Main.xcworkspace\n",
    );
    f.reject(
        &f.run(Some(&f.bundle)),
        FailureCode::InvalidProject,
        Before::Selection,
        "conflicting declarations",
    );
}

#[test]
fn rejects_invalid_documents_and_never_clobbers_project_configuration() {
    let (_temp, f) = Fixture::new();
    let toml = f.root.join("biner.toml");
    write(&toml, "[broken\n");
    chmod(&toml, 0o640);
    let before = snapshot(&f.root);
    let report = f.run(None);
    f.reject(
        &report,
        FailureCode::InvalidProject,
        Before::Selection,
        "invalid configuration",
    );
    // The location is reported, never the file content.
    let message = report["failure"]["message"].as_str().unwrap();
    assert!(message.contains("biner.toml line 1, column"), "{message}");
    assert!(!message.contains("broken"), "{message}");
    assert_eq!(snapshot(&f.root), before);

    fs::remove_file(&toml).unwrap();
    let outside = f.base.join("Existing Config");
    write(&outside, "# do not touch\n");
    symlink(&outside, &toml).unwrap();
    let before = snapshot(&f.root);
    f.reject(
        &f.run(None),
        FailureCode::InvalidProject,
        Before::Selection,
        "not a symbolic link",
    );
    assert_eq!(snapshot(&f.root), before);
    assert_eq!(fs::read_to_string(outside).unwrap(), "# do not touch\n");

    fs::remove_file(&toml).unwrap();
    write(
        &f.root.join("PROJECT_CONTEXT.yaml"),
        "project: Fixture\nminimum_ios: [\n",
    );
    let report = f.run(None);
    f.reject(
        &report,
        FailureCode::InvalidProject,
        Before::Selection,
        "Fix invalid PROJECT_CONTEXT.yaml or project.yml declarations. PROJECT_CONTEXT.yaml line ",
    );
    let message = report["failure"]["message"].as_str().unwrap();
    assert!(!message.contains("minimum_ios"), "{message}");
}

#[test]
fn rejects_conflicting_or_unverified_debug_settings() {
    type Case = (&'static str, fn(&Fixture));
    let cases: &[Case] = &[
        ("minimum deployment target", |f| {
            f.pins(Some(PRIMARY), "  deployment_target: '19'\n")
        }),
        ("minimum deployment target", |f| {
            f.pbx(
                "SDKROOT = iphonesimulator;",
                r#"IPHONEOS_DEPLOYMENT_TARGET = "$(UNRESOLVED)";"#,
            )
        }),
        ("minimum deployment target", |f| {
            f.pbx("SDKROOT = iphoneos;", TARGET_SETTINGS)
        }),
        ("minimum deployment target", |f| {
            f.pbx(
                r#"SDKROOT = iphoneos; SUPPORTED_PLATFORMS = "iOS";"#,
                TARGET_SETTINGS,
            )
        }),
        ("minimum deployment target", |f| {
            f.pbx(
                "SDKROOT = iphoneos; SUPPORTED_PLATFORMS = iphoneos;",
                TARGET_SETTINGS,
            )
        }),
        ("minimum deployment target", |f| {
            f.pbx(
                r#"SDKROOT = macosx; SUPPORTED_PLATFORMS = "iphoneos iphonesimulator";"#,
                TARGET_SETTINGS,
            )
        }),
        ("minimum deployment target", |f| {
            f.pins(
                Some(PRIMARY),
                "  supported_platforms: 'iphonesimulator macosx'\n",
            )
        }),
        ("minimum deployment target", |f| {
            write(&f.root.join("project.yml"), GEN.replace("'18.0.0'", "'99'"))
        }),
        ("exactly one declared app", |f| {
            write(
                &f.root.join("project.yml"),
                GEN.replace("platform: iOS", "platform: macOS"),
            )
        }),
        ("app bundle identifier", |f| {
            write(
                &f.root.join("PROJECT_CONTEXT.yaml"),
                "bundle_id: com.conflicting.app\n",
            )
        }),
        ("app bundle identifier", |f| {
            f.pbx(
                PROJECT_SETTINGS,
                r#"PRODUCT_BUNDLE_IDENTIFIER = "invalid id"; IPHONEOS_DEPLOYMENT_TARGET = "18";"#,
            )
        }),
    ];
    for &(reason, alter) in cases {
        let (_temp, f) = Fixture::new();
        alter(&f);
        f.reject(
            &f.run(None),
            FailureCode::InvalidProject,
            Before::Selection,
            reason,
        );
    }
}

#[test]
fn rejects_unsafe_xcode_and_invalid_simulator_inventory() {
    use FailureCode::{DestinationUnavailable, InvalidProject, XcodeUnavailable};
    for pin in [None, Some("not-a-udid")] {
        let (_temp, f) = Fixture::new();
        f.pins(pin, "");
        f.reject(
            &f.run(None),
            InvalidProject,
            Before::Selection,
            "literal primary simulator UDID",
        );
    }

    let (_temp, f) = Fixture::new();
    let mut host = f.host();
    host.developer_override = Some("/missing/Fixture Xcode.app".into());
    f.reject(
        &run_fixture(&host, None),
        XcodeUnavailable,
        Before::Destination,
        XCODE_UNAVAILABLE,
    );
    assert!(
        !f.probe_log().exists(),
        "an invalid nonempty override must not fall back"
    );
    let in_project = f.root.join("Fixture Xcode.app");
    fs::rename(f.developer.parent().unwrap().parent().unwrap(), &in_project).unwrap();
    host.developer_override = Some(in_project.into());
    f.reject(
        &run_fixture(&host, None),
        XcodeUnavailable,
        Before::Destination,
        XCODE_UNAVAILABLE,
    );
    assert!(!f.probe_log().exists());

    let (_temp, f) = Fixture::new();
    chmod(f.executable().parent().unwrap(), 0o775);
    f.reject(
        &f.run(None),
        XcodeUnavailable,
        Before::Destination,
        XCODE_UNAVAILABLE,
    );
    assert_eq!(fs::read_to_string(f.probe_log()).unwrap(), "select\n");

    let (_temp, f) = Fixture::new();
    fs::remove_dir(f.sdks()).unwrap();
    f.reject(
        &f.run(None),
        XcodeUnavailable,
        Before::Destination,
        XCODE_UNAVAILABLE,
    );

    let (_temp, f) = Fixture::new();
    let outside = f.base.join("Foreign Executable");
    fs::rename(f.executable(), &outside).unwrap();
    symlink(outside, f.executable()).unwrap();
    f.reject(
        &f.run(None),
        XcodeUnavailable,
        Before::Destination,
        XCODE_UNAVAILABLE,
    );

    let (_temp, f) = Fixture::new();
    f.sim_raw("{malformed");
    f.reject(
        &f.run(None),
        DestinationUnavailable,
        Before::Destination,
        "inventory could not be verified",
    );

    let cases = [
        (
            vec![device(PRIMARY, "Booting")],
            vec![runtime("27.0", "arm64")],
            "states are unresolved",
        ),
        (
            vec![device(PRIMARY, "Booted"), device(PEER, "Booted")],
            vec![runtime("27.0", "arm64")],
            "host-wide limit is one",
        ),
        (
            vec![device(PEER, "Shutdown")],
            vec![runtime("27.0", "arm64")],
            "pinned simulator was not found",
        ),
        (
            vec![device(PRIMARY, "Shutdown")],
            vec![],
            "runtime is not installed",
        ),
        (
            vec![device(PRIMARY, "Shutdown")],
            vec![runtime("17.9", "arm64")],
            "runtime is older",
        ),
        (
            vec![device(PRIMARY, "Shutdown")],
            vec![runtime("27.0", "x86_64")],
            "does not support the host architecture",
        ),
    ];
    for (devices, runtimes, reason) in cases {
        let (_temp, f) = Fixture::new();
        f.sim(&inventory(devices, runtimes));
        f.reject(
            &f.run(None),
            DestinationUnavailable,
            Before::Destination,
            reason,
        );
    }
    let (_temp, f) = Fixture::new();
    let mut host = f.host();
    host.developer_override = Some(OsString::new());
    f.arch("unknown");
    f.reject(
        &run_fixture(&host, None),
        DestinationUnavailable,
        Before::Destination,
        "Host architecture could not be verified",
    );
    assert_eq!(
        fs::read_to_string(f.probe_log()).unwrap(),
        "select\nlist\narch\n"
    );
}

#[test]
fn cache_reuses_derived_data_but_never_previous_product_evidence() {
    let (_temp, f) = Fixture::new();
    f.product("");
    let first = f.run(None);
    pass(&first);
    let derived = report_path(&first, "derived_data_path");
    let slot = derived.parent().unwrap();
    let product = report_path(&first, "app_path");
    let log = report_path(&first, "log_path");
    assert!(slot.starts_with(f.home.join("Library/Caches/biner/build-v1")));
    assert!(product.is_dir());
    assert_eq!(log.file_name().unwrap(), "xcodebuild.log");
    assert!(
        log.parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("attempt-")
    );
    for dir in [slot, derived, log.parent().unwrap()] {
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700, "{dir:?}");
    }
    for path in [log.to_owned(), slot.join("identity"), slot.join("lock")] {
        let meta = path.metadata().unwrap();
        assert!(meta.is_file(), "{path:?}");
        assert_eq!(meta.nlink(), 1, "{path:?}");
        assert_eq!(meta.mode() & 0o777, 0o600, "{path:?}");
    }
    let inode = slot.join("lock").metadata().unwrap().ino();
    let cached = fs::read(log).unwrap();
    assert!(cached.starts_with(b"Validate "));
    f.native("printf 'incremental output\\n'");
    let second = f.run(Some(&f.bundle));
    pass(&second);
    assert_eq!(report_path(&second, "derived_data_path"), derived);
    assert_eq!(slot.join("lock").metadata().unwrap().ino(), inode);
    assert!(product.is_dir());
    assert_eq!(second["app_path"], Value::Null);
    let next_log = report_path(&second, "log_path");
    assert_ne!(next_log, log);
    assert_eq!(fs::read(next_log).unwrap(), b"incremental output\n");
    assert_eq!(next_log.metadata().unwrap().len(), 19);
    assert_eq!(fs::read(log).unwrap(), cached);
    assert_eq!(f.spawns(), 2);
}

#[test]
fn rejects_symlink_cache_paths_and_foreign_or_unlabelled_slots() {
    let (_temp, f) = Fixture::new();
    let other = f.base.join("Other Cache");
    fs::create_dir(&other).unwrap();
    symlink(&other, f.home.join("Library")).unwrap();
    f.reject(&f.run(None), FailureCode::IoError, Before::Cache, CACHE_IO);
    assert!(fs::read_dir(other).unwrap().next().is_none());
    let mut host = f.host();
    host.home = f.root.clone();
    f.reject(
        &run_fixture(&host, Some(&f.bundle)),
        FailureCode::IoError,
        Before::Cache,
        CACHE_IO,
    );
    assert!(!f.root.join("Library").exists());

    let (_temp, f) = Fixture::new();
    let first = f.run(None);
    pass(&first);
    let slot = report_path(&first, "derived_data_path").parent().unwrap();
    let identity = slot.join("identity");
    let mut foreign = fs::read(&identity).unwrap();
    foreign[0] ^= 1;
    fs::write(&identity, &foreign).unwrap();
    f.assert_preflight(&f.run(None), FailureCode::IoError, Before::Cache, CACHE_IO);
    assert_eq!(fs::read(&identity).unwrap(), foreign);
    assert_eq!(f.spawns(), 1);

    fs::remove_file(&identity).unwrap();
    f.assert_preflight(&f.run(None), FailureCode::IoError, Before::Cache, CACHE_IO);
    assert!(!identity.exists());
    assert_eq!(f.spawns(), 1);
}

fn await_native_ready(listener: &TcpListener) -> io::Result<TcpStream> {
    let mut fd = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // The rendezvous starts after four separately bounded preflight probes.
    match unsafe { libc::poll(&mut fd, 1, 27_000) } {
        0 => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "waiting for native readiness",
            ));
        }
        rc if rc < 0 => return Err(io::Error::last_os_error()),
        _ => (),
    }
    let (stream, _) = listener.accept()?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    if line != "ready\n" {
        return Err(io::Error::other("unexpected native readiness message"));
    }
    Ok(stream)
}

#[test]
fn busy_cache_fails_while_an_independent_build_holds_the_slot() {
    let (_temp, f) = Fixture::new();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    f.native(&format!(
        "reply=$(/usr/bin/nc -w 27 127.0.0.1 {} <<'EOF'\nready\nEOF\n)\n[ \"$reply\" = release ]",
        listener.local_addr().unwrap().port(),
    ));
    let holder = f
        .subprocess()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut socket = match await_native_ready(&listener) {
        Ok(socket) => socket,
        Err(error) => {
            drop(listener);
            panic!(
                "cache holder did not signal readiness ({error}): {:?}",
                holder.wait_with_output()
            );
        }
    };
    let report = f.run(None);
    let spawn_count_while_held = f.spawns();
    // Release before asserting so either outcome lets the fixture subprocess finish.
    let release = socket
        .write_all(b"release\n")
        .and_then(|()| socket.shutdown(Shutdown::Write));
    let completed = holder.wait_with_output().unwrap();
    assert_eq!(
        spawn_count_while_held, 1,
        "second native build started: {report}"
    );
    f.assert_preflight(&report, FailureCode::CacheBusy, Before::Cache, CACHE_BUSY);
    release.unwrap();
    let completed = subprocess_report(completed);
    pass(&completed);
    let slot = report_path(&completed, "derived_data_path")
        .parent()
        .unwrap();
    assert_eq!(
        fs::read_dir(slot)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_str().unwrap().starts_with("attempt-"))
            .count(),
        1
    );
    assert_eq!(f.spawns(), 1);
}

#[test]
fn nonzero_status_overrides_a_success_banner_with_or_without_diagnostics() {
    for recognized in [true, false] {
        let (_temp, f) = Fixture::new();
        let body = if recognized {
            "printf '** BUILD SUCCEEDED **\\n'; printf 'xcodebuild: error: fixture compiler failed\\n' >&2; exit 65"
        } else {
            "printf '** BUILD SUCCEEDED **\\n'; exit 65"
        };
        f.product(body);
        let report = f.run(None);
        assert_eq!(report["status"], "FAIL", "{report}");
        assert_eq!(report["failure"]["code"], "xcodebuild_failed");
        assert_eq!(report["xcodebuild_exit_code"], 65);
        assert_eq!(report["app_path"], Value::Null);
        assert_eq!(report["error_count"], usize::from(recognized));
        assert_eq!(report["warning_count"], 0);
        assert_eq!(report["diagnostics_truncated"], false);
        assert_eq!(report["log_truncated"], false);
        let message = report["failure"]["message"].as_str().unwrap();
        if recognized {
            assert!(message.contains("See diagnostics"), "{report}");
            assert_eq!(
                report["diagnostics"][0]["message"],
                "fixture compiler failed"
            );
        } else {
            assert!(
                message.contains("without a recognized diagnostic"),
                "{report}"
            );
            assert_eq!(report["diagnostics"], json!([]));
        }
        let log = report_path(&report, "log_path");
        assert!(
            fs::read_to_string(log)
                .unwrap()
                .contains("** BUILD SUCCEEDED **")
        );
        assert_eq!(log.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(f.spawns(), 1);
    }
}
