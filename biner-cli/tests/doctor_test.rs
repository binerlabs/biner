#![cfg(target_os = "macos")]

use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Condvar, Mutex},
    thread,
    time::Duration,
};
use tempfile::TempDir;

const PRIMARY: &str = "11111111-1111-1111-1111-111111111111";
const PEER: &str = "22222222-2222-2222-2222-222222222222";
const REDACT: &str = "SECRET_FIXTURE_REDACT_ME";
const PLATFORM: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-0";
const OTHER: &str = "com.apple.CoreSimulator.SimRuntime.iOS-28-0";
const STUDIO_TOML: &str = r#"schema_version = 1
scope = "studio"

[studio]
rules_file = "AGENTS.md"
workflow_file = "indiehacker.md"
domain = "example.test"
bundle_id_prefix = "com.fixture"
apple_development_team = "AB12CD34EF"
primary_research_storefront = "us"
sentry_org = "fixture-org"
posthog_host = "https://posthog.example.test"
cloudflare_zone = "example.test"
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
preferred_release_branch = "main"
preferred_release_tag_prefix = "v"
"#;
const APP_TOML: &str = r#"schema_version = 1
scope = "app"

[app]
name = "App"
slug = "fixture"
bundle_id = "com.fixture.app"
sku = "FIXTURE"
xcode_project_or_workspace = "Outer.xcworkspace"
scheme = "App"
app_target = "Main"
deployment_target = "17.0"
supported_platforms = ["iphoneos", "iphonesimulator"]
primary_locale = "en-US"
asc_app_id = "12345"
apple_team_override = "AB12CD34EF"
cloudkit_container_id = "iCloud.com.fixture.app"
revenuecat_project_id = "projFixture"
revenuecat_apple_app_id = "appFixture"
revenuecat_entitlement_ids = ["premium"]
revenuecat_offering_ids = ["default"]
asc_subscription_group_ids = ["23678"]
asc_store_product_ids = ["com.fixture.app.premium"]
asc_iap_resource_ids = ["38456"]
revenuecat_product_ids = ["prodFixture"]
revenuecat_package_ids = ["pkgeFixture"]
internal_testflight_group_id = "44444444-4444-4444-4444-444444444444"
sentry_project_slug = "fixture-app"
sentry_project_id = "56789"
posthog_org_id = "55555555-5555-5555-5555-555555555555"
posthog_project_id = "67890"
posthog_host_override = "https://posthog.example.test"
cloudflare_account_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
cloudflare_zone_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
cloudflare_worker_name = "fixture-worker"
website_url = "https://example.test"
public_contact_email = "support@example.test"
github_repo = "fixture-org/fixture"

[integrations]
revenuecat = true
openaso = false
"#;
const MIGRATED_CONTEXT: &str = "\
project: App
slug: fixture
bundle_id: com.fixture.app
minimum_ios: '17'
urls:
  home: https://example.test
  support_email: support@example.test
services:
  app_store_connect:
    app_id: '12345'
    sku: FIXTURE
    lifetime_iap:
      product_id: com.fixture.app.premium
      resource_id: '38456'
    testflight:
      group_id: '44444444-4444-4444-4444-444444444444'
  revenuecat:
    project: projFixture
    app_store_app: appFixture
    product_id: prodFixture
    offering_id: default
    entitlement_id: premium
    package_id: pkgeFixture
";

fn machine_toml(primary: &str) -> String {
    format!(
        r#"schema_version = 1
scope = "local"

[machine]
cloudflare_account_label = "{REDACT}_account"
shared_env_file = "{REDACT}_shared.envrc"
app_secrets_backup_root = "~/{REDACT}_backups"
asc_private_key_path = "~/{REDACT}_asc.p8"
apple_iap_key_path = "~/{REDACT}_iap.p8"
primary_simulator_name = "{REDACT}_primary"
primary_simulator_udid = "{primary}"
icloud_peer_simulator_name = "{REDACT}_peer"
icloud_peer_simulator_udid = "{PEER}"
icloud_pair_account = "{REDACT}@example.test"
development_memory_budget_gb = 16
"#
    )
}

// Each CLI process launches many short-lived probes, including sandbox-exec.
// Bound simultaneous probe storms without changing any production deadlines.
static AVAILABLE: Mutex<usize> = Mutex::new(2);
static READY: Condvar = Condvar::new();

struct ProbeSlot;

impl ProbeSlot {
    fn acquire() -> Self {
        let mut slots = READY
            .wait_while(AVAILABLE.lock().unwrap(), |n| *n == 0)
            .unwrap();
        *slots -= 1;
        Self
    }
}

impl Drop for ProbeSlot {
    fn drop(&mut self) {
        *AVAILABLE.lock().unwrap() += 1;
        READY.notify_one();
    }
}

struct Fixture {
    _slot: ProbeSlot,
    _temp: TempDir,
    base: PathBuf,
    tools: PathBuf,
    home: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let slot = ProbeSlot::acquire();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let tools = base.join("bin");
        let project = base.join("app");
        let home = base.join("home");
        for dir in [&tools, &project, &home] {
            fs::create_dir(dir).unwrap();
        }
        // Keep one immutable executable per fixture. Parallel doctor runs should
        // not pay macOS first-execution checks for every generated tool or reply.
        script(&base.join("probe"), r#". "$0.body""#);
        let developer = base.join("developer");
        script(&developer.join("usr/bin/xcodebuild"), "exit 0");
        script(&developer.join("usr/bin/swiftc"), "exit 0");
        let f = Self {
            _slot: slot,
            _temp: temp,
            base,
            tools,
            home,
            project,
        };
        for (name, body) in [
            (
                "sw_vers",
                "printf 'ProductName: macOS\nProductVersion: 26.6.1\nBuildVersion: 25G76\n'",
            ),
            ("uname", "printf 'arm64\n'"),
            (
                "df",
                "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/fixture 1000 500 500 50%% /\n'",
            ),
            (
                "sysctl",
                "case \"$2\" in hw.memsize) printf '8589934592\n';; *) printf '1\n';; esac",
            ),
            ("pkgutil", "printf 'version: 27.2.1.0.5\n'"),
            (
                "git",
                "case \"$1\" in --version) printf 'git version 2.54.0\n';; *) exit 1;; esac",
            ),
            ("xcodebuild", "printf 'Xcode 27.2\nBuild version 27B52\n'"),
            ("plutil", "exec /bin/cat \"$6\""),
            ("xcodegen", "printf 'Version: 2.46.0\n'"),
            ("node", "printf 'v24.14.0\n'"),
            (
                "npm",
                "test \"$npm_config_update_notifier\" = false || exit 81; printf '11.9.0\n'; printf 'SECRET_FIXTURE_REDACT_ME\n' >&2",
            ),
        ] {
            f.tool(name, body);
        }
        f.tool(
            "xcode-select",
            &format!("printf '%s\\n' '{}'", developer.display()),
        );
        f.sim(
            &[(
                RUNTIME,
                vec![device(PRIMARY, "Shutdown"), device(PEER, "Shutdown")],
            )],
            vec![runtime(RUNTIME, "27.0", true)],
        );
        f
    }

    fn app(&self) {
        self.pins("");
        self.file("indiehacker.md", "# workflow");
        self.file("App.xcodeproj/project.pbxproj", "{\"objects\":{}}");
        self.file(
            "App.xcodeproj/xcshareddata/xcschemes/App.xcscheme",
            "<?xml version=\"1.0\"?><Scheme><BuildAction/></Scheme>",
        );
        self.file("project.yml", "name: App\ntargets:\n  Main:\n    type: application\n    platform: iOS\n    deploymentTarget: '17.0'\n    settings:\n      base:\n        PRODUCT_BUNDLE_IDENTIFIER: com.fixture.app\n        SUPPORTED_PLATFORMS: 'iphoneos iphonesimulator'\nschemes:\n  App: {}\n");
    }

    fn pins(&self, app: &str) {
        self.file("AGENTS.md", &format!("# Fixture\n```yaml\nstudio:\n  workflow_file: indiehacker.md\n  primary_simulator_udid: {PRIMARY}\n  icloud_peer_simulator_udid: {PEER}\napp:\n  bundle_id: com.fixture.app\n{app}```\n"));
    }

    fn tool(&self, name: &str, body: &str) {
        let path = self.tools.join(name);
        if !path.exists() {
            fs::hard_link(self.base.join("probe"), &path).unwrap();
        }
        write(&path.with_extension("body"), body);
    }
    fn file(&self, path: &str, data: &str) {
        write(&self.project.join(path), data);
    }

    fn sim(&self, devices: &[(&str, Vec<Value>)], runtimes: Vec<Value>) {
        let inventory = json!({"devices": devices.iter().map(|(k,v)| (*k,v)).collect::<BTreeMap<_,_>>(), "runtimes": runtimes});
        self.tool("xcrun",&format!("case \"$*\" in\n '--find swiftc') printf '%s\\n' '{}/developer/usr/bin/swiftc';;\n 'swift --version') printf 'swift-driver version 1.100 Swift version 6.4.2\\n';;\n 'cktool --version') printf '1.0.23001\\n';;\n 'simctl list --json') printf '%s\\n' '{}' ;;\n *) exit 91;;\nesac",self.base.display(),inventory));
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_biner"));
        cmd.env_clear()
            .env("PATH", &self.tools)
            .env("HOME", &self.home)
            .current_dir(&self.base);
        cmd
    }

    fn call(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }
    fn project(&self, auth: bool, vars: &[(&str, &str)]) -> Output {
        let mut cmd = self.cmd();
        cmd.args(["doctor", "--json", "--project"])
            .arg(&self.project)
            .envs(vars.iter().copied());
        if auth {
            cmd.arg("--auth");
        }
        cmd.output().unwrap()
    }

    fn asc(&self, version: &str, body: &str) {
        self.pins("  asc_app_id: '12345'\n");
        self.file(".asc/config.json", &format!("{{\"opaque\":\"{REDACT}\"}}"));
        chmod(&self.project.join(".asc/config.json"), 0o600);
        self.tool("asc",&format!("if test \"$*\" = --version; then printf '%s\\n' '{version}'; exit; fi\n[ \"$*\" = '--read-only --strict-auth --no-telemetry --error-format json apps list --bundle-id com.fixture.app --limit 1 --output json' ] || exit 84\n[ \"$HOME:$XDG_CONFIG_HOME:$XDG_CACHE_HOME:$XDG_STATE_HOME\" = '/var/empty:/var/empty:/var/empty:/var/empty' ] || exit 85\n[ \"$(pwd -P)\" = '/private/var/empty' ] || exit 86\n[ \"$ASC_BYPASS_KEYCHAIN\" = 1 ] && [ -f \"$ASC_CONFIG_PATH\" ] && [ -z \"$ASC_PROFILE$ASC_BEARER_TOKEN_COMMAND\" ] || exit 87\nif (printf bad > '{}') 2>/dev/null; then exit 88; fi\n{body}",self.project.join("remote-write").display()));
    }
}

fn write(path: &Path, data: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}
fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
fn script(path: &Path, body: &str) {
    write(path, &format!("#!/bin/dash\n{body}\n"));
    chmod(path, 0o755);
}
fn runtime(id: &str, version: &str, available: bool) -> Value {
    json!({"identifier":id,"version":version,"platform":"iOS","isAvailable":available,"supportedArchitectures":["arm64"]})
}
fn device(id: &str, state: &str) -> Value {
    json!({"udid":id,"name":"Fixture iPhone","state":state,"deviceTypeIdentifier":PLATFORM,"isAvailable":true})
}
fn exit(out: &Output) -> i32 {
    out.status.code().unwrap()
}
fn clean(out: &Output) {
    assert!(
        out.stderr.is_empty(),
        "doctor must not write diagnostics to stderr"
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains(REDACT));
    assert!(!out.stdout.contains(&27));
}
fn report(out: &Output) -> Value {
    clean(out);
    assert!(out.stdout.ends_with(b"\n"));
    assert_eq!(out.stdout.iter().filter(|b| **b == b'\n').count(), 1);
    serde_json::from_slice(&out.stdout).unwrap()
}
#[track_caller]
fn checked_report(out: &Output, expected: i32) -> Value {
    let doc = report(out);
    assert_eq!(
        exit(out),
        expected,
        "required non-passing checks (id, status, ms): {:?}",
        doc["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["required"] == true && c["status"] != "PASS")
            .map(|c| (&c["id"], &c["status"], &c["duration_ms"]))
            .collect::<Vec<_>>()
    );
    doc
}
fn row<'a>(doc: &'a Value, id: &str) -> &'a Value {
    doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .unwrap_or_else(|| panic!("missing check {id}"))
}
fn check(doc: &Value, id: &str, status: &str, required: bool) {
    let row = row(doc, id);
    assert_eq!(row["status"], status, "{id}: {}", row["message"]);
    assert_eq!(row["required"], required, "{id}");
}
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
    fn visit(root: &Path, path: &Path, files: &mut BTreeMap<PathBuf, (Vec<u8>, u32)>) {
        for e in fs::read_dir(path).unwrap().map(Result::unwrap) {
            let p = e.path();
            let meta = e.metadata().unwrap();
            files.insert(
                p.strip_prefix(root).unwrap().to_owned(),
                (
                    if meta.is_file() {
                        fs::read(&p).unwrap()
                    } else {
                        vec![]
                    },
                    meta.permissions().mode(),
                ),
            );
            if meta.is_dir() {
                visit(root, &p, files);
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

#[test]
fn command_line_and_environment_schema() {
    let f = Fixture::new();
    for args in [&["--help"][..], &["doctor", "--help"]] {
        let out = f.call(args);
        assert_eq!(exit(&out), 0);
        let help = String::from_utf8(out.stdout).unwrap();
        assert!(help.contains("doctor"));
    }
    let help = f.call(&["--help"]);
    assert!(String::from_utf8_lossy(&help.stdout).contains("Biner Labs local development CLI"));
    assert_eq!(
        f.call(&["--version"]).stdout,
        concat!("biner ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
    for args in [
        &[][..],
        &["deploy", "--plan", "--execute"],
        &["doctor", "--project"],
    ] {
        let out = f.call(args);
        assert_eq!(exit(&out), 2);
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
    }
    let out = f.call(&["doctor", "--json"]);
    assert_eq!(exit(&out), 0, "{}", String::from_utf8_lossy(&out.stdout));
    let doc = report(&out);
    assert_eq!(doc.as_object().unwrap().len(), 7);
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["cli_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        doc["scope"],
        json!({"kind":"environment","project_path":null,"auth_requested":false})
    );
    assert!(doc["duration_ms"].is_u64());
    check(&doc, "simulators.single_boot", "PASS", true);
    check(&doc, "simulators.primary", "NOT_CHECKED", false);
    check(
        &doc,
        "integrations.app_store_connect.auth",
        "NOT_CHECKED",
        false,
    );
    let categories = [
        "system",
        "development",
        "project",
        "integrations",
        "simulators",
    ];
    let mut last = None;
    for c in doc["checks"].as_array().unwrap() {
        let rank = categories.iter().position(|s| c["category"] == *s).unwrap();
        let id = c["id"].as_str().unwrap();
        assert!(last.is_none_or(|tuple| tuple < (rank, id)));
        last = Some((rank, id));
        assert_eq!(c.as_object().unwrap().len(), 7);
        assert!(c["duration_ms"].is_u64());
    }
    assert_eq!(
        doc["summary"]
            .as_object()
            .unwrap()
            .values()
            .map(|v| v.as_u64().unwrap())
            .sum::<u64>(),
        doc["checks"].as_array().unwrap().len() as u64
    );
    let text = f.call(&["doctor"]);
    clean(&text);
    let text = String::from_utf8(text.stdout).unwrap();
    for heading in [
        concat!("Biner Labs CLI v", env!("CARGO_PKG_VERSION")),
        "SYSTEM",
        "DEVELOPMENT",
        "INTEGRATIONS",
        "SIMULATORS",
        "SUMMARY",
        "NOT_CHECKED",
        "Overall: WARN",
    ] {
        assert!(text.contains(heading), "{heading}");
    }
    assert!(!text.contains("\nPROJECT\n"));
    for dir in [&f.base, &f.home, &f.project] {
        assert!(!dir.join("biner.toml").exists());
    }
}

#[test]
fn explicit_and_implicit_project_selection_and_config_generation() {
    let f = Fixture::new();
    f.app();
    f.file("PROJECT_CONTEXT.yaml","website:\n  path: site\n  config: site/wrangler.toml\n  worker: fixture-worker\n  domain: example.test\n");
    f.file("site/package.json",r#"{"scripts":{"build":"astro build"},"dependencies":{"astro":"7.0.0"},"engines":{"node":">=22.0.0"}}"#);
    f.file("site/wrangler.toml", "# no execution");
    f.file("site/astro.config.mjs", REDACT);
    f.tool("cf", "printf '1.0.0-beta.26\\n'");
    let before = snapshot(&f.project);
    let first = f
        .cmd()
        .args(["doctor", "--json"])
        .current_dir(f.project.join("site"))
        .output()
        .unwrap();
    let doc = checked_report(&first, 0);
    let mut after = snapshot(&f.project);
    let (contents, _) = after.remove(Path::new("biner.toml")).unwrap();
    let config: toml::Table = toml::from_str(std::str::from_utf8(&contents).unwrap()).unwrap();
    assert!(config["integrations"].as_table().unwrap().is_empty());
    assert_eq!(before, after);
    assert_eq!(doc["scope"]["project_path"], f.project.to_str().unwrap());
    for id in [
        "project.root",
        "project.identity",
        "project.workflow",
        "project.xcode",
        "project.schemes",
        "project.website",
        "development.node",
        "development.npm",
        "integrations.cloudflare.binding",
        "simulators.primary",
    ] {
        check(&doc, id, "PASS", true);
    }
    assert!(
        row(&doc, "project.schemes")["message"]
            .as_str()
            .unwrap()
            .contains("App")
    );
    f.file("biner.toml", "[integrations]\nsentry = false\n");
    let before = snapshot(&f.project);
    let explicit = report(&f.project(false, &[]));
    assert_eq!(doc["scope"], explicit["scope"]);
    check(&explicit, "project.config", "PASS", true);
    check(&explicit, "integrations.sentry.selection", "SKIPPED", false);
    let bundle = f
        .cmd()
        .args(["doctor", "--project"])
        .arg(f.project.join("App.xcodeproj"))
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(doc["scope"], report(&bundle)["scope"]);
    let flags = f
        .cmd()
        .args(["doctor", "--auth", "--project"])
        .arg(&f.project)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(exit(&flags), 3);
    let auth = report(&flags);
    assert_eq!(auth["scope"]["auth_requested"], true);
    check(&auth, "integrations.cloudflare.auth", "NOT_CHECKED", true);
    assert_eq!(before, snapshot(&f.project));
    for path in [&f.home, &f.base.join("missing")] {
        let out = f
            .cmd()
            .args(["doctor", "--json", "--project"])
            .arg(path)
            .output()
            .unwrap();
        assert_eq!(exit(&out), 1);
        let bad = report(&out);
        assert!(bad["scope"]["project_path"].is_null());
        check(&bad, "project.root", "FAIL", true);
        assert!(!path.join("biner.toml").exists());
    }
}

#[test]
fn migrated_discovery_resolves_nearest_studio_without_yaml_or_sibling_defaults() {
    let mut f = Fixture::new();
    let studio = f.base.join("division");
    f.project = studio.join("app");
    f.app();
    f.file("AGENTS.md", "# Project instructions only\n");
    f.file(".git", "fixture boundary");
    f.file("Sources/Nested/Main.swift", "// fixture");
    let outer_local = f.base.join("biner.local.toml");
    write(&f.base.join("biner.toml"), STUDIO_TOML);
    write(
        &outer_local,
        &machine_toml("33333333-3333-3333-3333-333333333333"),
    );
    chmod(&outer_local, 0o600);
    let local = studio.join("biner.local.toml");
    write(&studio.join("biner.toml"), STUDIO_TOML);
    write(&local, &machine_toml(PRIMARY));
    chmod(&local, 0o600);

    let before = snapshot(&studio);
    let environment = f
        .cmd()
        .args(["doctor", "--json"])
        .current_dir(&studio)
        .output()
        .unwrap();
    let doc = report(&environment);
    assert_eq!(doc["scope"]["kind"], "environment");
    assert!(doc["scope"]["project_path"].is_null());
    check(&doc, "simulators.primary", "NOT_CHECKED", false);
    assert_eq!(snapshot(&studio), before);

    let nested = f
        .cmd()
        .args(["doctor", "--json"])
        .current_dir(f.project.join("Sources/Nested"))
        .output()
        .unwrap();
    let doc = checked_report(&nested, 0);
    assert_eq!(doc["scope"]["project_path"], f.project.to_str().unwrap());
    check(&doc, "project.config", "PASS", true);
    check(&doc, "project.identity", "PASS", true);
    check(&doc, "simulators.primary", "PASS", true);
    let mut after = snapshot(&studio);
    let (contents, mode) = after.remove(Path::new("app/biner.toml")).unwrap();
    assert_eq!(mode & 0o777, 0o600);
    let manifest: toml::Table = toml::from_str(std::str::from_utf8(&contents).unwrap()).unwrap();
    assert_eq!(manifest["schema_version"].as_integer(), Some(1));
    assert_eq!(manifest["scope"].as_str(), Some("app"));
    assert_eq!(after, before);

    write(
        &local,
        &machine_toml(PRIMARY).replace(&format!("primary_simulator_udid = \"{PRIMARY}\"\n"), ""),
    );
    let no_primary = f.project(false, &[]);
    assert_eq!(exit(&no_primary), 3);
    let doc = report(&no_primary);
    check(&doc, "project.config", "PASS", true);
    check(&doc, "simulators.primary", "UNKNOWN", true);

    fs::remove_file(&local).unwrap();
    let missing = f.project(false, &[]);
    assert_eq!(exit(&missing), 1);
    check(&report(&missing), "project.config", "FAIL", true);
    assert!(
        !local.exists(),
        "doctor must not generate a machine manifest"
    );

    // A migrated app cannot use an unmarked parent, sibling, or the home directory as its studio.
    fs::remove_file(studio.join("biner.toml")).unwrap();
    fs::remove_file(f.base.join("biner.toml")).unwrap();
    write(&studio.join("sibling/biner.toml"), STUDIO_TOML);
    write(&f.home.join("biner.toml"), STUDIO_TOML);
    let standalone = f.project(false, &[]);
    assert_eq!(exit(&standalone), 1);
    let doc = report(&standalone);
    assert_eq!(doc["scope"]["project_path"], f.project.to_str().unwrap());
    check(&doc, "project.config", "FAIL", true);
    assert_eq!(fs::read(f.project.join("biner.toml")).unwrap(), contents);
}

#[test]
fn migrated_workspace_reconciles_app_identity_bindings_and_transitional_pins() {
    let f = Fixture::new();
    f.app();
    f.file("AGENTS.md", "# Project instructions only\n");
    f.file(
        "Outer.xcworkspace/contents.xcworkspacedata",
        r#"<Workspace><FileRef location="group:App.xcodeproj"/></Workspace>"#,
    );
    f.file(
        "App.xcodeproj/project.pbxproj",
        &json!({"objects": {
            "APP": {"isa":"PBXNativeTarget", "name":"Main",
                    "productType":"com.apple.product-type.application",
                    "buildConfigurationList":"LIST"},
            "LIST": {"isa":"XCConfigurationList", "buildConfigurations":["DEBUG"]},
            "DEBUG": {"isa":"XCBuildConfiguration", "buildSettings":{
                "SUPPORTED_PLATFORMS":"iphoneos iphonesimulator",
                "PRODUCT_BUNDLE_IDENTIFIER":"com.fixture.app",
                "IPHONEOS_DEPLOYMENT_TARGET":"17.0",
                "DEVELOPMENT_TEAM":"AB12CD34EF"
            }}
        }})
        .to_string(),
    );
    let spec = fs::read_to_string(f.project.join("project.yml")).unwrap();
    f.file(
        "project.yml",
        &spec.replace(
            "    settings:",
            "    entitlements:\n      properties:\n        com.apple.developer.icloud-services: [CloudKit]\n        com.apple.developer.icloud-container-identifiers: [iCloud.com.fixture.app]\n    settings:",
        ),
    );
    write(&f.base.join("biner.toml"), STUDIO_TOML);
    let local = f.base.join("biner.local.toml");
    write(&local, &machine_toml(PRIMARY));
    chmod(&local, 0o600);
    f.file("biner.toml", APP_TOML);
    f.file("PROJECT_CONTEXT.yaml", MIGRATED_CONTEXT);
    for (tool, version) in [
        ("asc", "7.16.0"),
        ("rc", "rc version 1.0.1"),
        ("sentry", "4.7.0"),
        ("posthog-cli", "0.1.0"),
        ("cf", "1.0.0-beta.26"),
    ] {
        f.tool(
            tool,
            &format!("[ \"$*\" = --version ] || exit 97\nprintf '%s\\n' '{version}'"),
        );
    }
    let workspace = || {
        f.cmd()
            .args(["doctor", "--json", "--project"])
            .arg(f.project.join("Outer.xcworkspace"))
            .output()
            .unwrap()
    };
    let private = |out: &Output| {
        let doc = report(out);
        let stdout = std::str::from_utf8(&out.stdout).unwrap();
        for value in [PRIMARY, PEER] {
            assert!(!stdout.contains(value), "doctor leaked a machine UDID");
        }
        doc
    };
    let before = snapshot(&f.base);
    let out = workspace();
    assert_eq!(exit(&out), 0);
    let doc = private(&out);
    assert_eq!(doc["scope"]["project_path"], f.project.to_str().unwrap());
    for id in [
        "project.config",
        "project.identity",
        "project.xcode",
        "integrations.revenuecat.binding",
        "integrations.cloudkit.binding",
        "simulators.primary",
        "simulators.icloud_peer",
        "simulators.single_boot",
    ] {
        check(&doc, id, "PASS", true);
    }
    check(&doc, "integrations.openaso.selection", "SKIPPED", false);
    check(&doc, "integrations.revenuecat.auth", "NOT_CHECKED", false);
    assert_eq!(snapshot(&f.base), before);

    let app: toml::Table = toml::from_str(APP_TOML).unwrap();
    let studio: toml::Table = toml::from_str(STUDIO_TOML).unwrap();
    let machine: toml::Table = toml::from_str(&machine_toml(PRIMARY)).unwrap();
    let mut old_studio = json!(studio["studio"]);
    old_studio
        .as_object_mut()
        .unwrap()
        .extend(json!(machine["machine"]).as_object().unwrap().clone());
    old_studio["studio_directory"] = json!(format!("/{REDACT}/historical"));
    old_studio["historical_asc_cli_version"] = json!("0.0.0");
    let mut old_app = json!(app["app"]);
    old_app["supported_platforms"] = json!("iphoneos iphonesimulator");
    old_app["asc_app_id"] = json!(12345);
    let legacy = |app: &Value| {
        format!("# Temporary migration copy\n```yaml\nstudio: {old_studio}\napp: {app}\n```\n")
    };
    f.file("AGENTS.md", &legacy(&old_app));
    let before = snapshot(&f.base);
    let out = workspace();
    assert_eq!(exit(&out), 0);
    check(&private(&out), "project.config", "PASS", true);
    assert_eq!(snapshot(&f.base), before);

    for (key, replacement) in [
        ("revenuecat_package_ids", json!(["pkgeDifferent"])),
        ("unknown_populated_pin", json!(REDACT)),
    ] {
        let mut conflict = old_app.clone();
        conflict[key] = replacement;
        let agents = legacy(&conflict);
        f.file("AGENTS.md", &agents);
        let out = workspace();
        assert_eq!(exit(&out), 1, "{key}");
        check(&private(&out), "project.config", "FAIL", true);
        assert_eq!(
            fs::read_to_string(f.project.join("AGENTS.md")).unwrap(),
            agents
        );
    }

    f.file("AGENTS.md", "# Project instructions only\n");
    for (context, manifest, reason) in [
        (
            MIGRATED_CONTEXT.replace("com.fixture.app", "com.other.app"),
            APP_TOML.to_owned(),
            "PROJECT_CONTEXT.yaml",
        ),
        (
            MIGRATED_CONTEXT.replace("projFixture", "projOther"),
            APP_TOML.to_owned(),
            "PROJECT_CONTEXT.yaml",
        ),
        (
            MIGRATED_CONTEXT.replace(
                "resource_id: '38456'",
                "resource_id: com.fixture.app.premium",
            ),
            APP_TOML.to_owned(),
            "PROJECT_CONTEXT.yaml",
        ),
        (
            MIGRATED_CONTEXT.to_owned(),
            APP_TOML.replace("revenuecat = true", "revenuecat = false"),
            "disabled",
        ),
    ] {
        f.file("PROJECT_CONTEXT.yaml", &context);
        f.file("biner.toml", &manifest);
        let before = snapshot(&f.base);
        let out = workspace();
        assert_eq!(exit(&out), 1);
        let doc = private(&out);
        check(&doc, "project.config", "FAIL", true);
        assert!(
            row(&doc, "project.config")["message"]
                .as_str()
                .unwrap()
                .contains(reason),
            "{doc}"
        );
        assert_eq!(snapshot(&f.base), before);
    }
}

#[test]
fn required_config_fails_without_replacing_unsafe_entries() {
    let f = Fixture::new();
    f.app();
    let path = f.project.join("biner.toml");
    fs::create_dir(&path).unwrap();
    let out = f.project(false, &[]);
    assert_eq!(exit(&out), 1);
    check(&report(&out), "project.config", "FAIL", true);
    assert!(path.is_dir());
    fs::remove_dir(&path).unwrap();

    let outside = f.base.join("outside.toml");
    symlink(&outside, &path).unwrap();
    for target_exists in [false, true] {
        if target_exists {
            write(&outside, "[integrations]\n");
        }
        let out = f.project(false, &[]);
        assert_eq!(exit(&out), 1);
        check(&report(&out), "project.config", "FAIL", true);
        assert_eq!(fs::read_link(&path).unwrap(), outside);
        if target_exists {
            assert_eq!(fs::read_to_string(&outside).unwrap(), "[integrations]\n");
        } else {
            assert!(!outside.exists());
        }
    }
}

#[test]
fn required_config_fails_when_project_root_is_not_writable() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let f = Fixture::new();
    f.app();
    chmod(&f.project, 0o555);
    let out = f.project(false, &[]);
    chmod(&f.project, 0o755);
    assert_eq!(exit(&out), 1);
    let doc = report(&out);
    check(&doc, "project.config", "FAIL", true);
    assert!(
        row(&doc, "project.config")["message"]
            .as_str()
            .unwrap()
            .contains("Could not create required biner.toml")
    );
    assert!(!f.project.join("biner.toml").exists());
}

#[test]
fn config_conflicts_empty_malformed_and_path_escape() {
    let f = Fixture::new();
    f.app();
    f.file("PROJECT_CONTEXT.yaml", "");
    f.file("biner.toml", "");
    check(
        &report(&f.project(false, &[])),
        "project.config",
        "PASS",
        true,
    );
    for (name, contents) in [
        ("PROJECT_CONTEXT.yaml", "bundle_id: [not, scalar]"),
        ("AGENTS.md", "```yaml\nstudio: [\n```"),
        ("biner.toml", "[integrations]\nsentry = 'yes'"),
        ("biner.toml", "[integrations]\nfuture = false"),
        ("biner.toml", "[integrations"),
    ] {
        f.app();
        f.file("PROJECT_CONTEXT.yaml", "");
        f.file("biner.toml", "");
        f.file(name, contents);
        let out = f.project(false, &[]);
        assert_eq!(exit(&out), 1);
        let doc = report(&out);
        check(&doc, "project.config", "FAIL", true);
        check(&doc, "simulators.single_boot", "PASS", true);
        assert_eq!(fs::read_to_string(f.project.join(name)).unwrap(), contents);
    }
    f.app();
    f.file("biner.toml", "");
    f.pins("  revenuecat_project_id: projFirst\n");
    f.file(
        "PROJECT_CONTEXT.yaml",
        "services:\n  revenuecat:\n    project: projSecond\n",
    );
    let doc = report(&f.project(
        true,
        &[("RC_API_KEY", REDACT), ("RC_PROJECT_ID", "projFirst")],
    ));
    check(&doc, "project.config", "FAIL", true);
    check(&doc, "integrations.revenuecat.binding", "FAIL", true);
    f.file("biner.toml", "[integrations]\nrevenuecat = false\n");
    f.file("PROJECT_CONTEXT.yaml", "website:\n  path: ../outside\n");
    let doc = report(&f.project(false, &[]));
    check(&doc, "project.config", "FAIL", true);
    check(&doc, "project.website", "FAIL", true);
    write(
        &f.base.join("outside/package.json"),
        r#"{"dependencies":{"astro":"1"},"scripts":{"build":"astro build"}}"#,
    );
    symlink(f.base.join("outside"), f.project.join("linked")).unwrap();
    f.file("PROJECT_CONTEXT.yaml", "website:\n  path: linked\n");
    check(
        &report(&f.project(false, &[])),
        "project.website",
        "FAIL",
        true,
    );
}

#[test]
fn tool_required_disabled_undeclared_and_project_owned_path() {
    let f = Fixture::new();
    f.app();
    f.file(
        "biner.toml",
        "[integrations]\nrevenuecat = true\nsentry = false\n",
    );
    let project_bin = f.project.join("bin");
    script(&project_bin.join("rc"), "printf 'rc version 1.0.1\\n'");
    let links = f.base.join("links");
    fs::create_dir(&links).unwrap();
    symlink(project_bin.join("rc"), links.join("rc")).unwrap();
    let paths =
        std::env::join_paths([Path::new("relative"), &project_bin, &links, &f.tools]).unwrap();
    let out = f
        .cmd()
        .args(["doctor", "--json", "--project"])
        .arg(&f.project)
        .env("PATH", paths)
        .output()
        .unwrap();
    assert_eq!(exit(&out), 1);
    let doc = report(&out);
    check(&doc, "integrations.revenuecat.tool", "FAIL", true);
    check(&doc, "integrations.sentry.selection", "SKIPPED", false);
    check(&doc, "integrations.posthog.selection", "UNKNOWN", false);
    assert!(
        !doc["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "integrations.sentry.tool")
    );
}

#[test]
fn openaso_mcp_verifies_the_local_server_identity() {
    let f = Fixture::new();
    f.app();
    f.file(
        "biner.toml",
        "[integrations]\napp_store_connect = false\nrevenuecat = false\nsentry = false\nposthog = false\ncloudflare = false\ncloudkit = false\nopenaso = true\n",
    );
    symlink("/usr/bin/curl", f.tools.join("curl")).unwrap();
    let settings = f
        .home
        .join("Library/Application Support/OpenASO/app-state.json");
    for (server_name, auth, expected, status) in [
        ("openaso", false, "PASS", 0),
        ("openaso", true, "PASS", 0),
        (REDACT, false, "UNKNOWN", 3),
    ] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        write(&settings, &json!({"mcp":{"port":port}}).to_string());
        let endpoint = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), "POST /mcp HTTP/1.1");
            let mut length = None;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("Content-Length")
                {
                    length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; length.unwrap()];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["method"], "initialize");
            assert_eq!(request["params"]["protocolVersion"], "2025-06-18");
            let response = json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": {
                    "protocolVersion": request["params"]["protocolVersion"],
                    "serverInfo": {"name": server_name, "title": "OpenASO", "version": "0.7.0"},
                    "capabilities": {"tools": {"listChanged": true}}
                }
            })
            .to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len()
            )
            .unwrap();
        });
        let out = f.project(auth, &[("http_proxy", "http://127.0.0.1:1")]);
        let doc = checked_report(&out, status);
        check(&doc, "integrations.openaso.mcp", expected, true);
        endpoint.join().unwrap();
    }

    write(&settings, r#"{"mcp":{"port":0}}"#);
    check(
        &report(&f.project(false, &[])),
        "integrations.openaso.mcp",
        "UNKNOWN",
        true,
    );
    f.file("biner.toml", "[integrations]\nopenaso = false\n");
    let doc = report(&f.project(false, &[]));
    check(&doc, "integrations.openaso.selection", "SKIPPED", false);
    assert!(
        !doc["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "integrations.openaso.mcp")
    );
}

#[test]
fn workspace_static_target_and_optional_include_metadata() {
    let f = Fixture::new();
    f.app();
    fs::remove_file(f.project.join("project.yml")).unwrap();
    f.file("Outer.xcworkspace/contents.xcworkspacedata","<Workspace><Group location=\"group:\"><FileRef location=\"group:App.xcodeproj\"/></Group></Workspace>");
    f.file("App.xcodeproj/project.pbxproj",&json!({"objects":{
        "APP":{"isa":"PBXNativeTarget","name":"RealTarget","productType":"com.apple.product-type.application","buildConfigurationList":"LIST"},
        "LIST":{"isa":"XCConfigurationList","buildConfigurations":["DEBUG"]},
        "DEBUG":{"isa":"XCBuildConfiguration","baseConfigurationReference":"BASE","buildSettings":{"SUPPORTED_PLATFORMS":"iphoneos iphonesimulator","PRODUCT_BUNDLE_IDENTIFIER":"com.fixture.app","IPHONEOS_DEPLOYMENT_TARGET":"17.0"}},
        "BASE":{"isa":"PBXFileReference","path":"Config/Base.xcconfig","sourceTree":"SOURCE_ROOT"}
    }}).to_string());
    f.file("Config/Base.xcconfig", REDACT);
    for (body, hint) in [
        ("exit 128", "Git HEAD"),
        ("printf '#include <Private.xcconfig>\\n'", "quoted"),
        ("printf '#include \"../Private.xcconfig\"\\n'", "relative"),
    ] {
        f.tool(
            "git",
            &format!(
                "if [ \"$1\" = --version ]; then printf 'git version 2.54.0\\n'; else {body}; fi"
            ),
        );
        let doc = report(&f.project(false, &[]));
        check(&doc, "project.local_config", "UNKNOWN", true);
        assert!(
            row(&doc, "project.local_config")["message"]
                .as_str()
                .unwrap()
                .contains(hint)
        );
    }
    f.tool("git","if [ \"$1\" = --version ]; then printf 'git version 2.54.0\\n'; elif [ \"$8\" = 'HEAD:./Config/Base.xcconfig' ]; then printf '#include \"Secret.xcconfig\"\\n'; else exit 91; fi");
    // Check that the committed base drives verification even though the worktree content differs.
    let out = f.project(false, &[]);
    let doc = report(&out);
    check(&doc, "project.xcode", "PASS", true);
    check(&doc, "project.identity", "PASS", true);
    check(&doc, "project.local_config", "FAIL", true);
    f.file("Config/Secret.xcconfig", REDACT);
    chmod(&f.project.join("Config/Secret.xcconfig"), 0o600);
    check(
        &report(&f.project(false, &[])),
        "project.local_config",
        "PASS",
        true,
    );
}

#[test]
fn simulator_policy_across_runtimes_and_invalid_pins() {
    let f = Fixture::new();
    f.app();
    f.file("biner.toml", "[integrations]\ncloudkit = true\n");
    f.pins("  cloudkit_container_id: iCloud.com.fixture.app\n");
    let original = fs::read_to_string(f.project.join("project.yml")).unwrap();
    f.file("project.yml",&original.replace("    settings:","    entitlements:\n      properties:\n        com.apple.developer.icloud-services: [CloudKit]\n        com.apple.developer.icloud-container-identifiers: [iCloud.com.fixture.app]\n    settings:"));
    for (state, expected) in [
        ("Shutdown", "PASS"),
        ("Booted", "PASS"),
        ("Booting", "UNKNOWN"),
    ] {
        f.sim(
            &[(
                RUNTIME,
                vec![device(PRIMARY, state), device(PEER, "Shutdown")],
            )],
            vec![runtime(RUNTIME, "27.0", true)],
        );
        let doc = report(&f.project(false, &[]));
        check(&doc, "simulators.single_boot", expected, true);
        check(&doc, "simulators.icloud_peer", "PASS", true);
    }
    f.sim(
        &[
            (
                RUNTIME,
                vec![device(PRIMARY, "Booted"), device(PEER, "Shutdown")],
            ),
            (
                OTHER,
                vec![device("33333333-3333-3333-3333-333333333333", "Booted")],
            ),
        ],
        vec![runtime(RUNTIME, "27.0", true), runtime(OTHER, "28.0", true)],
    );
    let out = f.project(false, &[]);
    assert_eq!(exit(&out), 1);
    let doc = report(&out);
    check(&doc, "simulators.single_boot", "FAIL", true);
    assert!(
        row(&doc, "simulators.single_boot")["message"]
            .as_str()
            .unwrap()
            .starts_with('2')
    );
    let mut wrong = device(PRIMARY, "Shutdown");
    wrong["deviceTypeIdentifier"] = json!("com.apple.CoreSimulator.SimDeviceType.iPhone-16");
    for (devices, version, available, expected) in [
        (vec![wrong, device(PEER, "Shutdown")], "27.0", true, "FAIL"),
        (vec![device(PEER, "Shutdown")], "27.0", true, "FAIL"),
        (
            vec![device(PRIMARY, "Shutdown"), device(PEER, "Shutdown")],
            "27.0",
            false,
            "FAIL",
        ),
        (
            vec![device(PRIMARY, "Shutdown"), device(PEER, "Shutdown")],
            "16.4",
            true,
            "FAIL",
        ),
        (
            vec![device(PRIMARY, "Unknown"), device(PEER, "Shutdown")],
            "27.0",
            true,
            "UNKNOWN",
        ),
    ] {
        f.sim(
            &[(RUNTIME, devices)],
            vec![runtime(RUNTIME, version, available)],
        );
        check(
            &report(&f.project(false, &[])),
            "simulators.primary",
            expected,
            true,
        );
    }
    f.sim(
        &[(
            RUNTIME,
            vec![device(PRIMARY, "Shutdown"), device(PEER, "Shutdown")],
        )],
        vec![runtime(RUNTIME, "27.0", true)],
    );
    let pins = fs::read_to_string(f.project.join("AGENTS.md")).unwrap();
    f.file("AGENTS.md", &pins.replace(PEER, PRIMARY));
    check(
        &report(&f.project(false, &[])),
        "simulators.icloud_peer",
        "FAIL",
        true,
    );
    f.file("AGENTS.md", &pins.replace(PEER, "not-a-udid"));
    let out = f.project(false, &[]);
    assert_eq!(exit(&out), 3);
    check(&report(&out), "simulators.icloud_peer", "UNKNOWN", true);
}

#[test]
fn guarded_asc_reads_and_error_classification() {
    let f = Fixture::new();
    f.app();
    let success = "printf '%s\\n' '{\"data\":[{\"id\":\"12345\",\"attributes\":{\"bundleId\":\"com.fixture.app\",\"name\":\"SECRET_FIXTURE_REDACT_ME\"}}]}'";
    f.asc("7.16.0", success);
    f.file("biner.toml", "[integrations]\n");
    let before = snapshot(&f.project);
    let env = [
        ("ASC_BEARER_TOKEN_COMMAND", REDACT),
        ("ASC_PROFILE", REDACT),
    ];
    let local = f.project(false, &env);
    let doc = checked_report(&local, 0);
    check(
        &doc,
        "integrations.app_store_connect.auth",
        "NOT_CHECKED",
        false,
    );
    let live = f.project(true, &env);
    let doc = checked_report(&live, 0);
    for suffix in ["auth", "access"] {
        check(
            &doc,
            &format!("integrations.app_store_connect.{suffix}"),
            "PASS",
            true,
        );
    }
    assert_eq!(snapshot(&f.project), before);
    for (body, auth, access, code) in [
        ("printf '%s\\n' '{\"data\":[]}'".to_owned(),"PASS","FAIL",1),
        ("printf '%s\\n' '{\"data\":[{}]}'".to_owned(),"UNKNOWN","UNKNOWN",3),
        (format!("printf '%s\\n' '{{\"schema_version\":1,\"error\":{{\"exit_code\":4,\"http_status\":401,\"message\":\"{REDACT}\"}}}}' >&2; exit 4"),"FAIL","NOT_CHECKED",1),
        ("printf '%s\\n' '{\"schema_version\":1,\"error\":{\"exit_code\":4,\"http_status\":403}}' >&2; exit 4".to_owned(),"UNKNOWN","FAIL",1),
        ("printf '401 is not an envelope\\n' >&2; exit 4".to_owned(),"UNKNOWN","UNKNOWN",3),
    ] {
        f.asc("7.16.0",&body); let out=f.project(true,&[]); let doc=checked_report(&out,code);
        check(&doc,"integrations.app_store_connect.auth",auth,true); check(&doc,"integrations.app_store_connect.access",access,true);
    }
    f.asc("7.16.1", success);
    let out = f.project(true, &[]);
    assert_eq!(exit(&out), 3);
    check(
        &report(&out),
        "integrations.app_store_connect.auth",
        "NOT_CHECKED",
        true,
    );
    f.asc("7.16.0", success);
    chmod(&f.project.join(".asc/config.json"), 0o644);
    let doc = report(&f.project(true, &[]));
    check(&doc, "project.credentials", "WARN", false);
    check(
        &doc,
        "integrations.app_store_connect.auth",
        "NOT_CHECKED",
        true,
    );
    fs::remove_file(f.project.join(".asc/config.json")).unwrap();
    check(
        &report(&f.project(true, &[])),
        "integrations.app_store_connect.auth",
        "NOT_CHECKED",
        true,
    );
}

#[test]
fn guarded_rc_and_sentry_require_exact_environment() {
    let f = Fixture::new();
    f.app();
    f.file("PROJECT_CONTEXT.yaml","services:\n  revenuecat:\n    project: projFixture\n  sentry:\n    project: fixture-org/fixture-app\n    project_id: '12345'\n");
    f.tool("rc","if [ \"$*\" = --version ]; then printf 'rc version 1.0.1\\n'; exit; fi\n[ \"$*\" = 'projects show projFixture --project-id projFixture --json --no-input --no-color' ] && [ \"$RC_API_KEY\" = SECRET_FIXTURE_REDACT_ME ] && [ -z \"$RC_PROJECT_ID$RC_PROFILE\" ] || exit 97\nprintf '%s\\n' '{\"data\":{\"id\":\"projFixture\",\"name\":\"SECRET_FIXTURE_REDACT_ME\"}}'");
    f.tool("sentry","if [ \"$*\" = --version ]; then printf '4.7.0\\n'; exit; fi\n[ \"$*\" = 'project view fixture-org/fixture-app --fresh --json --fields id,slug,hasAccess,organization' ] && [ \"$SENTRY_AUTH_TOKEN\" = SECRET_FIXTURE_REDACT_ME ] && [ \"$SENTRY_URL\" = https://sentry.io ] && [ \"$SENTRY_NO_TELEMETRY\" = 1 ] && [ -z \"$SENTRY_ORG$SENTRY_PROJECT\" ] || exit 97\nprintf '%s\\n' '{\"id\":\"12345\",\"slug\":\"fixture-app\",\"hasAccess\":true,\"organization\":{\"slug\":\"fixture-org\"}}'");
    let mut env = [
        ("RC_API_KEY", REDACT),
        ("RC_PROJECT_ID", "projFixture"),
        ("RC_PROFILE", REDACT),
        ("SENTRY_AUTH_TOKEN", REDACT),
        ("SENTRY_ORG", "fixture-org"),
        ("SENTRY_PROJECT", "fixture-app"),
        ("SENTRY_URL", "invalid"),
    ];
    let out = f.project(true, &env);
    let doc = checked_report(&out, 0);
    for svc in ["revenuecat", "sentry"] {
        for part in ["auth", "access"] {
            check(&doc, &format!("integrations.{svc}.{part}"), "PASS", true);
        }
    }
    env[1].1 = "projAnother";
    env[5].1 = "other";
    let out = f.project(true, &env);
    assert_eq!(exit(&out), 3);
    let doc = report(&out);
    for svc in ["revenuecat", "sentry"] {
        check(
            &doc,
            &format!("integrations.{svc}.auth"),
            "NOT_CHECKED",
            true,
        );
    }
}
