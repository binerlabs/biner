use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

#[test]
fn qa_local_plan_reports_missing_contract_without_creating_native_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let app = root.join("Example");
    fs::create_dir(&app).unwrap();
    fs::write(app.join("biner.toml"), "[integrations]\n").unwrap();
    for flags in [&["--plan"][..], &["--plan", "--project", ".", "--progress"]] {
        let result = Command::new(env!("CARGO_BIN_EXE_biner"))
            .current_dir(&app)
            .args(["qa", "--json"])
            .args(flags)
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(0), "{report}");
        assert_eq!(report["command"], "qa");
        assert_eq!(report["status"], "PLANNED");
        let progress = String::from_utf8(result.stderr).unwrap();
        if flags.contains(&"--progress") {
            assert!(progress.contains("QA Resolving QA plan"));
            assert!(progress.contains("QA finished (exit 0)"));
            assert!(!progress.contains("passed"));
        } else {
            assert!(progress.is_empty());
        }
        assert!(
            report["result"]["blockers"][0]
                .as_str()
                .unwrap()
                .contains("journey")
        );
        assert_eq!(report["result"]["built"], false);
        assert!(report["result"]["candidate"].is_null());
        assert_eq!(result.stdout.last(), Some(&b'\n'));
        assert_eq!(result.stdout.iter().filter(|&&c| c == b'\n').count(), 1);
    }
    assert_eq!(fs::read_dir(app).unwrap().count(), 1);
}

#[test]
fn qa_progress_keeps_json_and_blocked_exit_independent_of_stderr() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("biner.toml"), "[integrations]\n").unwrap();
    for progress in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_biner"));
        cmd.current_dir(tmp.path())
            .args(["qa", "--audit", "--json"]);
        if progress {
            cmd.arg("--progress");
        }
        let output = cmd.output().unwrap();
        assert_eq!(output.status.code(), Some(3));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["failure"]["code"], "qa_audit_missing");
        assert!(report["result"].get("progress").is_none());
        let stderr = String::from_utf8(output.stderr).unwrap();
        if progress {
            assert!(stderr.contains("QA Preflight"));
            assert!(stderr.contains("QA Production audit"));
            assert!(stderr.contains("QA blocked (exit 3)"));
            assert!(!stderr.contains(tmp.path().to_str().unwrap()));
        } else {
            assert!(stderr.is_empty());
        }
    }
}

#[test]
fn qa_rejects_conflicting_evidence_modes_before_project_resolution() {
    for flags in [
        &["--plan", "--candidate", "file"][..],
        &["--visual-report", "file"],
        &["--bind-archive", "file"],
        &[
            "--candidate",
            "file",
            "--visual-report",
            "file",
            "--bind-archive",
            "file",
        ],
        &["--audit", "--plan"],
        &["--audit", "--candidate", "file"],
        &["--audit", "--visual-report", "file"],
        &["--audit", "--bind-archive", "file"],
        &["--timeout", "3601"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_biner"))
            .args(["qa", "--json"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
    }
}

#[test]
fn production_audit_is_opt_in_and_redacts_partial_results() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().canonicalize().unwrap();
    fs::write(app.join("biner.toml"), "[integrations]\n").unwrap();
    let absent = audit(&app, 3);
    assert_eq!(absent["failure"]["code"], "qa_audit_missing");

    contract(&app, "files = ['Extra.swift']\n");
    fs::write(
        app.join("Extra.swift"),
        concat!(
            "// let password = \"COMMENT_ONLY_FIXTURE\"\n",
            "let apiToken = \"PRIVATE_FIXTURE_TOKEN\"\n",
            "let settings = [\"password\": \"$SYMBOL_PREFIX_FIXTURE\"]\n",
            "let injected = [\"password\": \"$(PASSWORD)\"]\n",
        ),
    )
    .unwrap();
    let report = audit(&app, 1);
    let findings = findings(&report);
    assert!(
        findings
            .iter()
            .any(|row| row["code"] == "release_selection_unverified")
    );
    let secret = findings
        .iter()
        .find(|row| row["code"] == "literal_secret_assignment")
        .unwrap();
    assert_eq!(secret["path"], "Extra.swift");
    assert_eq!(secret["line"], 2);
    let secret_lines: Vec<_> = findings
        .iter()
        .filter(|row| row["code"] == "literal_secret_assignment")
        .map(|row| row["line"].as_u64().unwrap())
        .collect();
    assert_eq!(secret_lines, [2, 3]);
    let text = report.to_string();
    assert!(!text.contains("PRIVATE_FIXTURE_TOKEN") && !text.contains("COMMENT_ONLY_FIXTURE"));
    assert!(!text.contains("SYMBOL_PREFIX_FIXTURE"));
    let output = Command::new(env!("CARGO_BIN_EXE_biner"))
        .current_dir(&app)
        .args(["qa", "--audit"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Extra.swift:2") && !text.contains("PRIVATE_FIXTURE_TOKEN"));
    assert_eq!(fs::read_dir(&app).unwrap().count(), 3);
}

#[test]
fn production_audit_checks_selected_release_privacy_and_offline_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let studio = tmp.path().canonicalize().unwrap();
    put(&studio, "biner.toml", STUDIO);
    put(
        &studio,
        "biner.local.toml",
        "schema_version=1\nscope='local'\n[machine]\n",
    );
    fs::set_permissions(
        studio.join("biner.local.toml"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();

    let app = studio.join("Example");
    put(
        &app,
        "biner.toml",
        concat!(
            "schema_version=1\nscope='app'\n",
            "[app]\nbundle_id='org.example.fixture'\napp_target='Example'\nscheme='Example'\n",
            "[integrations]\ncloudkit=false\n"
        ),
    );
    contract(
        &app,
        "privacy_manifests = ['Resources/PrivacyInfo.xcprivacy']\n",
    );
    put(&app, "Sources/App.swift", "import SwiftUI\n");
    put(
        &app,
        "Tests/NotInApp.swift",
        "let token = \"TEST_TARGET_ONLY_FIXTURE\"\n",
    );
    put(
        &app,
        "Resources/PrivacyInfo.xcprivacy",
        &plist("<key>NSPrivacyTracking</key><false/>"),
    );
    put(
        &app,
        "Example.xcodeproj/xcshareddata/xcschemes/Example.xcscheme",
        SCHEME,
    );
    put(&app, "Example.xcodeproj/project.pbxproj", &pbx("", true));
    put(
        &app,
        "website/package.json",
        r#"{"scripts":{"build":"astro build"},"dependencies":{"astro":"7.5.0"}}"#,
    );

    let missing = audit(&app, 3);
    for code in ["astro_lock_missing", "swift_package_lock_missing"] {
        assert!(
            findings(&missing).iter().any(|row| row["code"] == code),
            "{code}: {missing}"
        );
    }
    let swift_path = "Example.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved";
    let mut swift = json!({"version": 2, "pins": [{
        "identity": "fixturepackage", "kind": "remoteSourceControl",
        "location": "https://example.invalid/team/FixturePackage.git",
        "state": {"version": "1.2.3", "revision": "a".repeat(40)},
    }]});
    put(&app, swift_path, &swift.to_string());
    let package: Value =
        serde_json::from_slice(&fs::read(app.join("website/package.json")).unwrap()).unwrap();
    let mut lock = json!({"lockfileVersion": 3, "packages": {
        "": package,
        "node_modules/astro": {
            "version": "7.5.0", "resolved": "https://registry.npmjs.org/astro/-/astro-7.5.0.tgz",
            "integrity": format!("sha512-{}==", "A".repeat(86)),
        }
    }});
    put(&app, "website/package-lock.json", &lock.to_string());
    let good = audit(&app, 0);
    let coverage = &good["result"]["production_audit"]["coverage"];
    assert_eq!(coverage["release_inputs"], "pass");
    assert_eq!(coverage["release_entitlements"], "not_applicable");
    assert_eq!(coverage["privacy_manifests"], "pass");
    assert_eq!(coverage["astro_package_lock"], "pass");
    assert_eq!(coverage["swift_package_lock"], "pass");
    assert_eq!(coverage["network_vulnerabilities"], "not_performed");

    // A binary plist with one string entry: token = "$BINARY_FIXTURE_ONLY".
    fs::write(
        app.join("Resources/PrivacyInfo.xcprivacy"),
        b"bplist00\xd1\x01\x02Utoken_\x10\x14$BINARY_FIXTURE_ONLY\x08\x0b\x11\
          \x00\x00\x00\x00\x00\x00\x01\x01\x00\x00\x00\x00\x00\x00\x00\x03\
          \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x28",
    )
    .unwrap();
    let binary_secret = audit(&app, 1);
    assert!(findings(&binary_secret).iter().any(|row| {
        row["code"] == "literal_secret_assignment"
            && row["path"] == "Resources/PrivacyInfo.xcprivacy"
            && row.get("line").is_none()
    }));
    assert!(!binary_secret.to_string().contains("BINARY_FIXTURE_ONLY"));

    put(
        &app,
        "Example.xcodeproj/project.pbxproj",
        &pbx(
            concat!(
                "OTHER_SWIFT_FLAGS = \"-Xcc -D -Xcc TEST -enable-testing\";",
                "SWIFT_OPTIMIZATION_LEVEL = \"-Onone\"; CODE_SIGN_ENTITLEMENTS = Release.entitlements;"
            ),
            false,
        ),
    );
    put(
        &app,
        "Release.entitlements",
        &plist("<key>get-task-allow</key><true/>"),
    );
    put(
        &app,
        "Resources/PrivacyInfo.xcprivacy",
        &plist("<key>NSPrivacyTracking</key><string>not a boolean</string>"),
    );
    lock["packages"]["node_modules/astro"]["integrity"] = json!("not-sha512");
    put(&app, "website/package-lock.json", &lock.to_string());
    swift["pins"][0]["state"]["version"] = json!("1.2.4");
    put(&app, swift_path, &swift.to_string());
    let defects = audit(&app, 1);
    assert!(!defects.to_string().contains("TEST_TARGET_ONLY_FIXTURE"));
    for code in [
        "release_debug_definition",
        "release_testability",
        "release_unoptimized",
        "release_debug_entitlement",
        "privacy_manifest_invalid",
        "privacy_manifest_not_bundled",
        "astro_lock_invalid",
        "swift_package_lock_mismatch",
    ] {
        assert!(
            findings(&defects).iter().any(|row| row["code"] == code),
            "{code}: {defects}"
        );
    }

    let app_manifest = fs::read_to_string(app.join("biner.toml")).unwrap().replace(
        "[integrations]\ncloudkit=false",
        "cloudkit_container_id='iCloud.org.example.fixture'\n[integrations]\ncloudkit=true",
    );
    put(&app, "biner.toml", &app_manifest);
    put(
        &app,
        "Release.entitlements",
        &plist(concat!(
            "<key>com.apple.developer.icloud-services</key><array><string>CloudKit</string></array>",
            "<key>com.apple.developer.icloud-container-identifiers</key><array><string>iCloud.org.example.fixture</string></array>",
            "<key>com.apple.developer.icloud-container-environment</key><string>Development</string>",
        )),
    );
    let wrong_environment = audit(&app, 1);
    assert!(
        findings(&wrong_environment)
            .iter()
            .any(|row| row["code"] == "release_cloudkit_entitlements")
    );
    assert!(
        !findings(&wrong_environment)
            .iter()
            .any(|row| row["code"] == "release_debug_entitlement")
    );

    put(
        &app,
        "Example.xcodeproj/xcshareddata/xcschemes/Example.xcscheme",
        &SCHEME.replace(
            r#"buildConfiguration="Release""#,
            r#"buildConfiguration="Debug""#,
        ),
    );
    let wrong_archive = audit(&app, 1);
    assert!(
        findings(&wrong_archive)
            .iter()
            .any(|row| row["code"] == "release_archive_configuration_mismatch")
    );
    assert!(!app.join("website/node_modules").exists());
    assert!(!app.join(".asc").exists());
    assert!(!app.join(".git").exists());
}

fn audit(app: &Path, expected: i32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_biner"))
        .current_dir(app)
        .args(["qa", "--audit", "--json"])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(expected), "{report}");
    assert_eq!(report["stage"], "production_audit");
    assert_eq!(report["result"]["built"], false);
    assert!(report["result"]["candidate"].is_null());
    assert!(report["artifacts"].as_array().unwrap().is_empty());
    assert_eq!(output.stdout.last(), Some(&b'\n'));
    assert_eq!(output.stdout.iter().filter(|&&c| c == b'\n').count(), 1);
    assert!(output.stderr.is_empty());
    report
}

fn findings(report: &Value) -> &[Value] {
    report["result"]["production_audit"]["findings"]
        .as_array()
        .unwrap()
}

fn contract(app: &Path, audit: &str) {
    put(
        app,
        "biner.automation.toml",
        &format!(
            "schema_version=1\nscope='app'\n[release]\nversion='1.2.3'\nbuild_number='42'\n[qa.audit]\n{audit}"
        ),
    );
}

fn put(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn plist(dict: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>{dict}</dict></plist>"#
    )
}

const SCHEME: &str = r#"<?xml version="1.0"?>
<Scheme>
  <BuildAction><BuildActionEntries><BuildActionEntry buildForArchiving="YES" buildForRunning="YES">
    <BuildableReference BlueprintIdentifier="APP" BlueprintName="Example" ReferencedContainer="container:Example.xcodeproj"/>
  </BuildActionEntry></BuildActionEntries></BuildAction>
  <ArchiveAction buildConfiguration="Release"/>
</Scheme>
"#;

fn pbx(release: &str, privacy: bool) -> String {
    let resource = if privacy { "PRIVACY_BUILD" } else { "" };
    format!(
        r#"// !$*UTF8*$!
{{
  archiveVersion = 1;
  classes = {{}};
  objectVersion = 56;
  rootObject = PROJECT;
  objects = {{
    PROJECT = {{ isa = PBXProject; targets = (APP); buildConfigurationList = PROJECT_CONFIGS; mainGroup = MAIN; developmentRegion = en; packageReferences = (PACKAGE); }};
    MAIN = {{ isa = PBXGroup; children = (APP_FILE, PRIVACY_FILE); sourceTree = "<group>"; }};
    APP = {{
      isa = PBXNativeTarget; name = Example; productType = "com.apple.product-type.application";
      buildConfigurationList = APP_CONFIGS; buildPhases = (SOURCES, RESOURCES); packageProductDependencies = (PACKAGE_PRODUCT);
    }};
    PACKAGE = {{ isa = XCRemoteSwiftPackageReference; repositoryURL = "https://example.invalid/team/FixturePackage.git"; requirement = {{ kind = exactVersion; version = 1.2.3; }}; }};
    PACKAGE_PRODUCT = {{ isa = XCSwiftPackageProductDependency; package = PACKAGE; productName = FixturePackage; }};
    APP_FILE = {{ isa = PBXFileReference; path = Sources/App.swift; sourceTree = SOURCE_ROOT; lastKnownFileType = sourcecode.swift; }};
    PRIVACY_FILE = {{ isa = PBXFileReference; path = Resources/PrivacyInfo.xcprivacy; sourceTree = SOURCE_ROOT; lastKnownFileType = text.xml; }};
    APP_BUILD = {{ isa = PBXBuildFile; fileRef = APP_FILE; }};
    PRIVACY_BUILD = {{ isa = PBXBuildFile; fileRef = PRIVACY_FILE; }};
    SOURCES = {{ isa = PBXSourcesBuildPhase; files = (APP_BUILD); }};
    RESOURCES = {{ isa = PBXResourcesBuildPhase; files = ({resource}); }};
    PROJECT_CONFIGS = {{ isa = XCConfigurationList; buildConfigurations = (PROJECT_DEBUG, PROJECT_RELEASE); }};
    PROJECT_DEBUG = {{ isa = XCBuildConfiguration; name = Debug; buildSettings = {{}}; }};
    PROJECT_RELEASE = {{ isa = XCBuildConfiguration; name = Release; buildSettings = {{}}; }};
    APP_CONFIGS = {{ isa = XCConfigurationList; buildConfigurations = (DEBUG, RELEASE); }};
    DEBUG = {{ isa = XCBuildConfiguration; name = Debug; buildSettings = {{
        SDKROOT = iphoneos; SUPPORTED_PLATFORMS = "iphoneos iphonesimulator";
        IPHONEOS_DEPLOYMENT_TARGET = 17.0; PRODUCT_BUNDLE_IDENTIFIER = org.example.fixture;
        SWIFT_ACTIVE_COMPILATION_CONDITIONS = DEBUG; SWIFT_OPTIMIZATION_LEVEL = "-Onone"; ENABLE_TESTABILITY = YES;
    }}; }};
    RELEASE = {{ isa = XCBuildConfiguration; name = Release; buildSettings = {{
        SDKROOT = iphoneos; SUPPORTED_PLATFORMS = "iphoneos iphonesimulator";
        IPHONEOS_DEPLOYMENT_TARGET = 17.0; PRODUCT_BUNDLE_IDENTIFIER = org.example.fixture;
        GENERATE_INFOPLIST_FILE = YES; MARKETING_VERSION = 1.2.3; CURRENT_PROJECT_VERSION = 42;
        {release}
    }}; }};
  }};
}}
"#
    )
}

const STUDIO: &str = r#"schema_version=1
scope="studio"
[studio]
bundle_id_prefix="org.example"
physical_device_policy="simulator_only"
manual_owner_app_testing=false
purchase_qa_mode="account_free_simulator"
apple_sandbox_purchase_testing="opt_in_only"
sandbox_apple_account_required=false
mandatory_testflight_distribution=false
simulator_limitations_policy="standing_owner_accepted_not_tested"
local_target_mode="simulator"
routine_max_booted_simulators=1
icloud_pair_max_booted_simulators=1
allowed_local_simulators="pinned_pair_only"
simulator_runtime_policy="existing_installed_runtimes_only"
routine_mobile_text_size="default"
routine_accessibility_size_matrix=false
xcode_parallel_testing=false
"#;
