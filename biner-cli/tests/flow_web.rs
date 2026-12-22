#![cfg(target_os = "macos")]

use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn biner(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_biner"));
    cmd.current_dir(root).env_remove("CLOUDFLARE_API_TOKEN");
    cmd
}

fn raw(root: &Path, args: &[&str]) -> Output {
    biner(root).args(args).output().unwrap()
}

fn run(root: &Path, args: &[&str], code: i32) -> Value {
    let out = biner(root).args(args).arg("--json").output().unwrap();
    parse(out, code, args)
}

fn parse(out: Output, code: i32, args: &[&str]) -> Value {
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "{args:?}\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert!(stdout.ends_with('\n'));
    value
}

fn init(root: &Path, platform: &str) {
    run(
        root,
        &[
            "init",
            "--platform",
            platform,
            "--name",
            "WebFixture",
            "--execute",
        ],
        0,
    );
}

fn config(root: &Path, value: &Value) {
    fs::write(
        root.join("biner.web.json"),
        serde_json::to_vec(value).unwrap(),
    )
    .unwrap();
}

#[derive(Default)]
struct CacheCleanup(Option<std::path::PathBuf>);

impl CacheCleanup {
    fn record(&mut self, report: &Value) {
        let path = Path::new(report["log"].as_str().unwrap());
        assert!(path.parent().unwrap().parent().unwrap().ends_with("web-v1"));
        self.0 = Some(path.parent().unwrap().to_owned());
    }
}

impl Drop for CacheCleanup {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[test]
fn standalone_web_routes_exact_commands_without_ios_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root, "web");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(root.join("biner.web.json")).unwrap()).unwrap()["framework"],
        "astro"
    );
    fs::write(root.join("package-lock.json"), "{}").unwrap();
    config(
        root,
        &json!({"schema":1,"framework":"next","commands":{
            "build":{"executable":"/bin/sh","args":["fixture.sh","spaces ; $(printf interpolated)"]},
            "screenshot":{"executable":"/bin/sh","args":["capture.sh","{url}","{output}"]}
        }}),
    );
    fs::write(
        root.join("fixture.sh"),
        "printf '%s\\n' \"$1\"; test -z \"${CLOUDFLARE_API_TOKEN:-}\"\n",
    )
    .unwrap();
    fs::write(
        root.join("capture.sh"),
        "test \"$1\" = http://127.0.0.1:3000/ || exit 11\n/bin/cp source.png \"$2\"\n",
    )
    .unwrap();
    image::RgbImage::from_pixel(6, 4, image::Rgb([20, 50, 80]))
        .save(root.join("source.png"))
        .unwrap();
    let doctor = run(root, &["doctor"], 0);
    assert_eq!(doctor["platform"], "Web");
    assert_eq!(doctor["package_manager"], "npm");
    assert_eq!(doctor["lockfiles"], json!(["package-lock.json"]));
    let out = biner(root)
        .env("CLOUDFLARE_API_TOKEN", "fixture-not-a-real-secret")
        .args(["build", "--target", "web", "--json"])
        .output()
        .unwrap();
    let report = parse(out, 0, &["build"]);
    let mut cleanup = CacheCleanup::default();
    cleanup.record(&report);
    assert_eq!(
        fs::read_to_string(report["log"].as_str().unwrap()).unwrap(),
        "spaces ; $(printf interpolated)\n"
    );
    let log = run(root, &["logs", "--operation", "build", "--tail", "1"], 0);
    assert!(!log["text"].as_str().unwrap().contains("interpolated"));
    let shot = run(root, &["screenshot", "--output", "evidence/capture.png"], 0);
    assert_eq!(
        (shot["width"].as_u64(), shot["height"].as_u64()),
        (Some(6), Some(4))
    );
    let old = fs::read(root.join("evidence/capture.png")).unwrap();
    run(root, &["screenshot", "--output", "evidence/capture.png"], 3);
    assert_eq!(fs::read(root.join("evidence/capture.png")).unwrap(), old);
    assert!(
        String::from_utf8_lossy(&raw(root, &["web", "deploy", "--help"]).stdout)
            .contains("--read-back")
    );
    assert!(
        run(root, &["archive"], 3)
            .to_string()
            .contains("selected platform")
    );

    let legacy = tempfile::tempdir().unwrap();
    fs::write(
        legacy.path().join("biner.toml"),
        "schema_version = 1\nscope = \"app\"\n",
    )
    .unwrap();
    let help = raw(legacy.path(), &["run", "--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--launch-arg"));
    assert!(!legacy.path().join("biner.web.json").exists());
}

fn evidence(root: &Path, name: &str, report: &Value) -> String {
    let dir = "docs/design/evidence";
    fs::create_dir_all(root.join(dir)).unwrap();
    let path = format!("{dir}/{name}.json");
    fs::write(root.join(&path), serde_json::to_vec(report).unwrap()).unwrap();
    path
}

#[test]
fn failed_qa_recovery_local_plan_hold_and_no_release_closure() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root, "web");
    config(
        root,
        &json!({"schema":1,"commands":{
            "build":{"executable":"/bin/sh","args":["build.sh"]},
            "test":{"executable":"/bin/sh","args":["-c","test -f build.sh"]},
            "qa":{"executable":"/bin/sh","args":["-c","test ! -e fail-browser"]}
        },"deployment":{"adapter":"cloudflare-workers","preview":{
            "account_id":"11111111111111111111111111111111","zone_id":"22222222222222222222222222222222",
            "zone":"example.test","worker":"web-preview-fixture","domain":"preview.example.test","compatibility_date":"2026-01-01"
        }}}),
    );
    fs::write(root.join("build.sh"), "set -eu\n/bin/mkdir -p dist\nprintf '<html><h1>Fixture</h1></html>' > dist/index.html\nprintf '<html><h1>Missing</h1></html>' > dist/404.html\n").unwrap();
    fs::write(root.join("fail-browser"), "fixture failure").unwrap();
    run(
        root,
        &[
            "sprint",
            "new",
            "001-web",
            "--goal",
            "Fix Web behavior",
            "--task",
            "Fix browser recovery",
            "--kind",
            "bug-fix",
        ],
        0,
    );
    run(root, &["sprint", "start", "001-web"], 0);
    run(root, &["task", "start"], 0);
    let unit = run(root, &["test"], 0);
    let mut cleanup = CacheCleanup::default();
    cleanup.record(&unit);
    let unit_path = evidence(root, "unit", &unit);
    run(
        root,
        &[
            "task",
            "verify",
            "--command",
            "biner test",
            "--evidence",
            &unit_path,
            "--outcome",
            "Unit command passed",
            "--exit-code",
            "0",
        ],
        0,
    );
    run(root, &["task", "accept"], 0);
    run(root, &["build"], 0);
    let failed = run(root, &["qa"], 1);
    let failed_path = evidence(root, "failed-browser", &failed);
    run(
        root,
        &[
            "sprint",
            "advance",
            "001-web",
            "--command",
            "biner qa",
            "--evidence",
            &failed_path,
            "--outcome",
            "Browser case failed",
            "--exit-code",
            "1",
        ],
        1,
    );
    assert_eq!(run(root, &["next"], 0)["phase"], "qa");
    assert!(
        run(root, &["deploy", "--plan"], 3)
            .to_string()
            .contains("QA did not pass")
    );

    fs::remove_file(root.join("fail-browser")).unwrap();
    run(root, &["build"], 0);
    let qa = run(root, &["qa"], 0);
    let qa_path = evidence(root, "browser", &qa);
    run(
        root,
        &[
            "sprint",
            "advance",
            "001-web",
            "--command",
            "biner qa",
            "--evidence",
            &qa_path,
            "--outcome",
            "Browser and unit commands passed",
            "--exit-code",
            "0",
        ],
        0,
    );
    run(
        root,
        &[
            "sprint",
            "advance",
            "001-web",
            "--outcome",
            "Reviewed local evidence",
        ],
        0,
    );
    let plan = run(root, &["deploy", "--plan", "--environment", "preview"], 0);
    assert_eq!(plan["state"], "local_plan");
    assert!(plan["approval_digest"].is_null());
    assert!(
        run(
            root,
            &["deploy", "--execute", "--approve", &"c".repeat(64)],
            3
        )
        .to_string()
        .contains("stale_plan")
    );
    fs::write(
        root.join("dist/index.html"),
        "<html>changed after QA</html>",
    )
    .unwrap();
    assert!(
        run(root, &["deploy", "--plan"], 3)
            .to_string()
            .contains("stale")
    );
    run(root, &["sprint", "hold", "001-web"], 0);
    let held = run(root, &["next"], 0);
    assert_eq!(held["project_state"], "paused");
    assert_eq!(held["phase"], "release");
    assert_eq!(held["progress"]["verified"], 1);
    run(root, &["sprint", "resume", "001-web"], 0);
    run(
        root,
        &[
            "sprint",
            "complete",
            "001-web",
            "--outcome",
            "Closed without deployment",
        ],
        0,
    );
    run(
        root,
        &[
            "sprint",
            "new",
            "002-web",
            "--goal",
            "Plan another fix",
            "--task",
            "Inspect logs",
            "--kind",
            "bug-fix",
        ],
        0,
    );
    assert_eq!(
        run(root, &["sprint", "show", "001-web"], 0)["sprint"]["status"],
        "completed"
    );
    assert_eq!(
        run(root, &["sprint", "show", "002-web"], 0)["sprint"]["status"],
        "planned"
    );
}

// Run inside a second copy of this test executable when the fixture's configured
// foreground dev command starts. No Python, Node or external service is needed.
#[test]
#[ignore = "child process launched by dev_server_is_readable_and_stoppable"]
fn web_http_fixture_process() {
    let port: u16 = fs::read_to_string("port.txt").unwrap().parse().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    for client in listener.incoming() {
        let mut client = client.unwrap();
        let mut bytes = [0u8; 2048];
        match client.read(&mut bytes) {
            Ok(0) | Err(_) => (),
            Ok(_) => {
                let _ = client.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                );
            }
        }
    }
}

#[test]
fn dev_server_is_readable_and_stoppable() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root, "web");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    fs::write(root.join("port.txt"), port.to_string()).unwrap();
    config(
        root,
        &json!({"schema":1,"dev":{"ready_url":format!("http://127.0.0.1:{port}/")},"commands":{
            "dev":{"executable":std::env::current_exe().unwrap(),"args":["--ignored","--exact","web_http_fixture_process"]}
        }}),
    );
    let child = biner(root)
        .args(["run", "--timeout", "4", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if run(root, &["web", "dev", "status"], 0)["state"] == "ready" {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(run(root, &["web", "dev", "status"], 0)["state"], "ready");
    run(root, &["web", "dev", "stop"], 0);
    let report = parse(child.wait_with_output().unwrap(), 0, &["run"]);
    let mut cleanup = CacheCleanup::default();
    cleanup.record(&report);
    assert_eq!(report["state"], "stopped");
    let connected = TcpStream::connect(("127.0.0.1", port));
    assert!(
        connected.is_err(),
        "the owned listening socket should be gone"
    );
}
