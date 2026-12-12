use super::*;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Command,
    time::{Duration, Instant},
};

const APP_ID: &str = "12345";
const BUNDLE: &str = "org.example.version";
const XC: &str = "// retain\r\nMARKETING_VERSION  =  1.1.0 // existing comment\r\nCURRENT_PROJECT_VERSION = 41\r\n";
const TOML: &str = "schema_version=1\r\nscope = 'app'\r\n[release] # retain\r\nmode='manual'\r\nversion =  \"1.1.0\" # unchanged\r\n'build_number' = '41'\r\n";
const BEFORE_XC: &str = "Config/Version.xcconfig";
const STUDIO: &str = r#"schema_version=1
scope="studio"
[studio]
bundle_id_prefix="org.example"
preferred_release_tag_prefix="app-"
apple_development_team="TESTTEAM01"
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

const PBX: &str = r#"// !$*UTF8*$!
{
  rootObject = PROJECT;
  objects = {
    PROJECT = { isa = PBXProject; targets = (APP); buildConfigurationList = PROJECT_CONFIGS; };
    APP = { isa = PBXNativeTarget; name = VersionApp; productType = com.apple.product-type.application; buildConfigurationList = TARGET_CONFIGS; buildPhases = (); };
    PROJECT_CONFIGS = { isa = XCConfigurationList; buildConfigurations = (DEBUG, RELEASE); };
    TARGET_CONFIGS = { isa = XCConfigurationList; buildConfigurations = (TARGET_DEBUG, TARGET_RELEASE); };
    DEBUG = { isa = XCBuildConfiguration; name = Debug; buildSettings = {}; baseConfigurationReference = DEBUG_XC; };
    RELEASE = { isa = XCBuildConfiguration; name = Release; buildSettings = {}; baseConfigurationReference = RELEASE_XC; };
    TARGET_DEBUG = { isa = XCBuildConfiguration; name = Debug; buildSettings = { PRODUCT_BUNDLE_IDENTIFIER = org.example.version; SDKROOT = iphoneos; GENERATE_INFOPLIST_FILE = YES; }; };
    TARGET_RELEASE = { isa = XCBuildConfiguration; name = Release; buildSettings = { PRODUCT_BUNDLE_IDENTIFIER = org.example.version; SDKROOT = iphoneos; GENERATE_INFOPLIST_FILE = YES; }; };
    DEBUG_XC = { isa = PBXFileReference; path = Config/Debug.xcconfig; sourceTree = SOURCE_ROOT; };
    RELEASE_XC = { isa = PBXFileReference; path = Config/Release.xcconfig; sourceTree = SOURCE_ROOT; };
  };
}
"#;
const SHARED_SCHEME: &str = r#"<Scheme><BuildAction><BuildActionEntries>
<BuildActionEntry buildForRunning="YES" buildForArchiving="YES"><BuildableReference BlueprintName="VersionApp" BlueprintIdentifier="APP" ReferencedContainer="container:VersionApp.xcodeproj"/></BuildActionEntry>
</BuildActionEntries></BuildAction><ArchiveAction buildConfiguration="Release"/></Scheme>"#;

fn deadline() -> Deadline {
    Deadline(Instant::now() + Duration::from_secs(20))
}

struct Fixture {
    _sandbox: tempfile::TempDir,
    root: PathBuf,
    host: BuildHost,
}

impl Fixture {
    fn new() -> Self {
        let sandbox = tempfile::tempdir().unwrap();
        let studio = sandbox.path().canonicalize().unwrap();
        let root = studio.join("fixture");
        let home = studio.join("home");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&root).unwrap();
        let mut host = BuildHost::system().unwrap();
        host.home = home;
        host.cwd = root.clone();
        Self {
            _sandbox: sandbox,
            root,
            host,
        }
    }

    fn write(&self, path: &str, text: &str) {
        let file = self.root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap()
    }

    fn git(&self, args: &[&str]) {
        let result = Command::new("/usr/bin/git")
            .env_clear()
            .env("HOME", &self.host.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("PATH", crate::process::SYSTEM_PATH)
            .current_dir(&self.root)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?}: {result:?}");
    }

    fn commit(&self) {
        self.git(&["add", "--all"]);
        self.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ]);
    }

    fn declarations(&self) {
        self.write(BEFORE_XC, XC);
        self.write(AUTOMATION, TOML);
    }

    fn native(&self) {
        let studio = self.root.parent().unwrap();
        fs::write(studio.join("biner.toml"), STUDIO).unwrap();
        let local = studio.join("biner.local.toml");
        fs::write(&local, "schema_version=1\nscope='local'\n[machine]\n").unwrap();
        fs::set_permissions(local, fs::Permissions::from_mode(0o600)).unwrap();
        self.write("biner.toml", &format!("schema_version=1\nscope='app'\n[app]\nname='VersionApp'\nslug='version-app'\nbundle_id='{BUNDLE}'\nasc_app_id='{APP_ID}'\napp_target='VersionApp'\nscheme='VersionApp'\n[integrations]\napp_store_connect=true\n"));
        self.write("VersionApp.xcodeproj/project.pbxproj", PBX);
        self.write(
            "VersionApp.xcodeproj/xcshareddata/xcschemes/VersionApp.xcscheme",
            SHARED_SCHEME,
        );
        for base in ["Config/Debug.xcconfig", "Config/Release.xcconfig"] {
            self.write(base, "#include \"Version.xcconfig\"\n");
        }
        self.declarations();
        fs::set_permissions(self.root.join(BEFORE_XC), fs::Permissions::from_mode(0o640)).unwrap();
        fs::set_permissions(
            self.root.join(AUTOMATION),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }

    fn args(&self, set: Option<(&str, &str)>, execute: bool, approve: Option<String>) -> Args {
        Args {
            common: Common {
                project: Some(self.root.clone()),
                json: true,
                timeout: 20,
            },
            show: set.is_none(),
            set: set.map(|(v, _)| v.to_owned()),
            build: set.map(|(_, b)| b.to_owned()),
            apply: plan::Apply {
                plan: !execute && set.is_some(),
                execute,
                approve,
            },
        }
    }

    fn command(&self, args: Args) -> Outcome<Report<ResultFields>> {
        let mut report = Report::new("version");
        run_with(&self.host, &args, &mut report, deadline())?;
        Ok(report)
    }

    fn failure(&self, args: Args) -> &'static str {
        self.command(args).err().expect("operation blocked").code
    }
}

fn values(version: &str, build: &str) -> Values {
    Values::new(version.into(), build.into()).unwrap()
}

#[test]
fn exact_literal_spans_preserve_quotes_comments_and_crlf() {
    let from = values("1.1.0", "41");
    let to = values("01.2.0", "042");
    let xc =
        format!("/*\nMARKETING_VERSION = 7\n*/\nOTHER_FIELD = \"https://example.invalid\"\n{XC}");
    assert_eq!(
        edit::xcconfig(&xc, &from, &to).unwrap(),
        xc.replace("1.1.0", "01.2.0").replace("= 41", "= 042")
    );
    assert_eq!(
        edit::automation(TOML, &from, &to).unwrap(),
        TOML.replace("\"1.1.0\"", "\"01.2.0\"")
            .replace("'41'", "'042'")
    );
    for text in [
        "schema_version=1\nscope='app'\nrelease.version='1.1.0'\nrelease.build_number='41'",
        "schema_version=1\nscope='app'\nrelease={version='1.1.0',build_number='41'}",
        "schema_version=1\nscope='app'\n[release]\nversion='''1.1.0'''\nbuild_number='41'",
        "schema_version=1\nscope='app'\n[release]\nversion='1.1.0'\nversion='1.1.0'\nbuild_number='41'",
    ] {
        assert!(edit::automation(text, &from, &to).is_err(), "{text}");
    }
    for text in [
        format!("{XC}CURRENT_PROJECT_VERSION[sdk=iphoneos*] = 41\n"),
        format!("{XC}MARKETING_VERSION = 1.1.0\n"),
        XC.replace("= 41", "= $(BUILD)"),
    ] {
        assert!(edit::xcconfig(&text, &from, &to).is_err(), "{text}");
    }
    for invalid in ["1..2", "-1", "1.2.3.4", "1e9", " 1", "4294967296"] {
        assert!(!valid(invalid));
    }
}

#[test]
fn version_show_plan_apply_and_no_op_are_local_and_exact() {
    let t = Fixture::new();
    t.native();
    let xc = t.root.join(BEFORE_XC);
    assert!(
        Command::new("/bin/chmod")
            .args(["+a", "everyone deny execute"])
            .arg(&xc)
            .status()
            .unwrap()
            .success()
    );
    let attribute = "org.example.biner-fixture";
    assert!(
        Command::new("/usr/bin/xattr")
            .args(["-w", attribute, "fixture metadata"])
            .arg(&xc)
            .status()
            .unwrap()
            .success()
    );
    let shown = t.command(t.args(None, false, None)).unwrap();
    assert!(shown.result.write_eligible, "{:?}", shown.result.issues);
    assert_eq!(shown.result.generated.version.as_deref(), Some("1.1.0"));
    let no_op = t
        .command(t.args(Some(("1.1.0", "41")), true, None))
        .unwrap();
    assert_eq!(no_op.stage, "unchanged");
    assert!(no_op.result.changes.is_empty());
    assert!(no_op.result.approval_digest.is_none());
    assert!(!t.host.home.join("Library/Caches/biner").exists());

    t.git(&["init", "-q"]);
    t.commit();
    let requested = Some(("1.2.0", "42"));
    let planned = t.command(t.args(requested, false, None)).unwrap();
    let approval = planned.result.approval_digest.unwrap();
    assert_eq!(planned.result.changes[0].field, BUILD);
    assert_eq!(t.read(BEFORE_XC), XC);
    assert_eq!(t.read(AUTOMATION), TOML);
    for refused in [None, Some("0".repeat(64))] {
        assert_eq!(t.failure(t.args(requested, true, refused)), "stale_plan");
        assert_eq!(t.read(AUTOMATION), TOML);
    }
    let applied = t
        .command(t.args(requested, true, Some(approval.clone())))
        .unwrap();
    assert!(applied.result.applied);
    assert_eq!(
        t.failure(t.args(requested, true, Some(approval))),
        "stale_plan"
    );
    let acl = Command::new("/bin/ls")
        .arg("-lde")
        .arg(&xc)
        .output()
        .unwrap();
    assert!(acl.status.success());
    assert!(String::from_utf8_lossy(&acl.stdout).contains("everyone deny execute"));
    let metadata = Command::new("/usr/bin/xattr")
        .args(["-p", attribute])
        .arg(&xc)
        .output()
        .unwrap();
    assert!(metadata.status.success());
    assert_eq!(metadata.stdout, b"fixture metadata\n");
    assert_eq!(applied.result.generated.version.as_deref(), Some("1.2.0"));
    assert_eq!(
        t.read(BEFORE_XC),
        XC.replace("1.1.0", "1.2.0").replace("41", "42")
    );
    assert_eq!(
        t.read(AUTOMATION),
        TOML.replace("1.1.0", "1.2.0").replace("41", "42")
    );
    for (path, mode) in [(BEFORE_XC, 0o640), (AUTOMATION, 0o600)] {
        assert_eq!(
            fs::metadata(t.root.join(path))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            mode
        );
    }
    assert_eq!(
        t.command(t.args(None, false, None))
            .unwrap()
            .result
            .automation
            .build_number
            .as_deref(),
        Some("42")
    );
    assert!(transaction::check_pending(&t.host, &t.root).is_ok());
}

#[test]
fn version_blocks_dirty_hidden_and_stale_inputs_and_exact_tag() {
    let t = Fixture::new();
    t.native();
    t.git(&["init", "-q"]);
    t.commit();
    let requested = Some(("1.2.0", "42"));
    let args = || t.args(requested, false, None);
    let approval = t.command(args()).unwrap().result.approval_digest.unwrap();
    t.write("new.txt", "untracked");
    assert_eq!(t.failure(args()), "version_git_dirty");
    t.git(&["add", "new.txt"]);
    assert_eq!(t.failure(args()), "version_git_dirty");
    t.commit();
    assert_eq!(
        t.failure(t.args(requested, true, Some(approval))),
        "stale_plan"
    );
    t.git(&["update-index", "--assume-unchanged", AUTOMATION]);
    assert_eq!(t.failure(args()), "version_git_dirty");
    t.git(&["update-index", "--no-assume-unchanged", AUTOMATION]);
    t.git(&["tag", "app-1.2.0"]);
    assert_eq!(t.failure(args()), "version_tag_exists");
    assert!(
        t.command(t.args(None, false, None))
            .unwrap()
            .result
            .write_eligible
    );
    t.write(
        "VersionApp.xcodeproj/project.pbxproj",
        &PBX.replace(
            "GENERATE_INFOPLIST_FILE = YES;",
            "GENERATE_INFOPLIST_FILE = YES; MARKETING_VERSION = 99;",
        ),
    );
    let shown = t.command(t.args(None, false, None)).unwrap();
    assert_eq!(shown.result.generated.version.as_deref(), Some("99"));
    assert!(!shown.result.write_eligible);
    assert_eq!(t.failure(args()), "version_declarations_unverified");
}

#[test]
fn transaction_rolls_back_pair_and_retains_intervening_edits_and_recovery() {
    let t = Fixture::new();
    t.declarations();
    let dir = plan::dir(&t.host, &t.root, "version").unwrap();
    let xc = transaction::Original::read(&t.root, &t.root.join(BEFORE_XC)).unwrap();
    let spec = transaction::Original::read(&t.root, &t.root.join(AUTOMATION)).unwrap();
    let files = [(&xc, "new xcconfig"), (&spec, "new automation")];
    let failed_verification = || Err(Failed::new("fixture_verification", "read-back failed"));
    let failed =
        transaction::apply(&t.root, &dir, files, deadline(), failed_verification).unwrap_err();
    assert_eq!(failed.code, "fixture_verification");
    assert_eq!(t.read(BEFORE_XC), XC);
    assert_eq!(t.read(AUTOMATION), TOML);
    assert!(transaction::check_pending(&t.host, &t.root).is_ok());

    // Re-open proof after rollback; the exchange can update inode ctimes.
    let xc = transaction::Original::read(&t.root, &t.root.join(BEFORE_XC)).unwrap();
    let spec = transaction::Original::read(&t.root, &t.root.join(AUTOMATION)).unwrap();
    let files = [(&xc, "new xcconfig"), (&spec, "new automation")];
    let failed = transaction::apply(&t.root, &dir, files, deadline(), || {
        t.write(AUTOMATION, "intervening edit");
        failed_verification()
    })
    .unwrap_err();
    assert_eq!(failed.code, "version_recovery_required");
    assert_eq!(t.read(BEFORE_XC), XC);
    assert_eq!(t.read(AUTOMATION), "intervening edit");
    let marker: serde_json::Value =
        crate::operation::read_receipt(&dir.join("pending.json")).unwrap();
    let original = |i: usize| {
        fs::read_to_string(dir.join(marker["files"][i]["original"].as_str().unwrap())).unwrap()
    };
    assert_eq!(original(0), XC);
    assert_eq!(original(1), TOML);
    assert_eq!(
        transaction::check_pending(&t.host, &t.root)
            .unwrap_err()
            .code,
        "version_recovery_required"
    );
}

#[test]
fn transaction_will_not_open_links_or_replace_stale_sources() {
    let t = Fixture::new();
    t.declarations();
    fs::hard_link(t.root.join(AUTOMATION), t.root.join("alias")).unwrap();
    assert!(transaction::Original::read(&t.root, &t.root.join(AUTOMATION)).is_err());
    fs::remove_file(t.root.join("alias")).unwrap();
    symlink("Config", t.root.join("linked")).unwrap();
    assert!(transaction::Original::read(&t.root, &t.root.join("linked/Version.xcconfig")).is_err());
    let xc = transaction::Original::read(&t.root, &t.root.join(BEFORE_XC)).unwrap();
    let spec = transaction::Original::read(&t.root, &t.root.join(AUTOMATION)).unwrap();
    t.write(AUTOMATION, "intervening edit");
    let dir = plan::dir(&t.host, &t.root, "version").unwrap();
    let outcome = transaction::apply(
        &t.root,
        &dir,
        [(&xc, "new xcconfig"), (&spec, "new automation")],
        deadline(),
        || unreachable!(),
    );
    assert_eq!(outcome.unwrap_err().code, "stale_plan");
    assert_eq!(t.read(BEFORE_XC), XC);
    assert_eq!(t.read(AUTOMATION), "intervening edit");
    assert!(transaction::check_pending(&t.host, &t.root).is_ok());
}

#[test]
fn local_version_evidence_validates_receipt_binding_digest_and_journal_filename() {
    let t = Fixture::new();
    let identity = Identity {
        bundle_id: BUNDLE.into(),
        version: "1.2.0".into(),
        build_number: "42".into(),
        platform: Platform::Ios,
    };
    let observe = |asc, identity| {
        release::local_version_evidence(&t.host, &t.root, asc, identity, deadline())
    };
    let before = plan::digest(&observe(Some(APP_ID), &identity).unwrap()).unwrap();
    assert!(!t.host.home.join("Library/Caches/biner").exists());
    let base = crate::build::private_cache(&t.host.home, &t.root)
        .unwrap()
        .join(archive::RELEASE_CACHE);
    crate::build::directory(&base, 0o077).unwrap();
    let store = base.join("reconcile");
    crate::build::directory(&store, 0o077).unwrap();
    assert_eq!(
        before,
        plan::digest(&observe(Some(APP_ID), &identity).unwrap()).unwrap()
    );
    let archive_hash = "a".repeat(64);
    let ipa_hash = "b".repeat(64);
    let name = release::key(&[
        APP_ID,
        &identity.version,
        &identity.build_number,
        &archive_hash,
        &ipa_hash,
    ]);
    let journal = store.join(format!("{name}.json"));
    let mut state = json!({"schema_version": 1, "app": APP_ID, "version": "asc-version-resource", "identity": identity, "digest": ipa_hash, "upload_started": 1});
    crate::operation::save_receipt(&journal, &state).unwrap();
    let failure = || {
        observe(Some(APP_ID), &identity)
            .err()
            .expect("blocked delivery proof")
            .code
    };
    assert_eq!(failure(), "version_release_evidence_unverified");
    let attempt = base.join("attempt-fixture");
    crate::build::directory(&attempt, 0o077).unwrap();
    let receipt_path = attempt.join(archive::RECEIPT);
    let mut receipt = json!({
        "schema_version": 1,
        "created_at_unix": 1,
        "binding": {"project": t.root, "xcode_bundle": t.root.join("VersionApp.xcodeproj"), "target": "VersionApp", "scheme": "VersionApp", "configuration": "Release", "team": "TESTTEAM01", "asc_app_id": APP_ID, "asc_disabled": false},
        "identity": identity, "archive_sha256": archive_hash, "archive_signing": "distribution",
        "ipa": {"relative_path": "export-Abc123/output/App.ipa", "sha256": ipa_hash},
    });
    crate::operation::save_receipt(&receipt_path, &receipt).unwrap();
    assert_eq!(failure(), "version_upload_unresolved");
    state["upload_id"] = json!("upload-fixture");
    state["build_id"] = json!("build-fixture");
    crate::operation::save_receipt(&journal, &state).unwrap();
    assert_eq!(failure(), "version_build_reused");
    let alias = Identity {
        version: "01.02".into(),
        build_number: "042.0".into(),
        ..identity.clone()
    };
    assert_eq!(
        observe(Some(APP_ID), &alias).err().unwrap().code,
        "version_build_reused"
    );
    let next = Identity {
        build_number: "43".into(),
        ..identity.clone()
    };
    let original_evidence = plan::digest(&observe(Some(APP_ID), &next).unwrap()).unwrap();
    receipt["binding"]["team"] = json!("OTHERTEAM1");
    crate::operation::save_receipt(&receipt_path, &receipt).unwrap();
    assert_ne!(
        original_evidence,
        plan::digest(&observe(Some(APP_ID), &next).unwrap()).unwrap()
    );
    receipt["ipa"]["relative_path"] = json!("elsewhere/App.ipa");
    crate::operation::save_receipt(&receipt_path, &receipt).unwrap();
    assert_eq!(failure(), "version_release_evidence_unverified");
    receipt["binding"]["team"] = json!("TESTTEAM01");
    receipt["ipa"]["relative_path"] = json!("export-Abc123/output/App.ipa");
    crate::operation::save_receipt(&receipt_path, &receipt).unwrap();
    state["item_started"] = json!(2);
    crate::operation::save_receipt(&journal, &state).unwrap();
    assert_eq!(failure(), "version_release_evidence_unverified");
    state["item_started"] = serde_json::Value::Null;
    crate::operation::save_receipt(&journal, &state).unwrap();
    assert_eq!(
        observe(Some("999"), &identity).err().unwrap().code,
        "version_release_evidence_unverified"
    );
    receipt["binding"]["project"] = json!(t.root.join("another"));
    crate::operation::save_receipt(&receipt_path, &receipt).unwrap();
    assert_eq!(failure(), "version_release_evidence_unverified");
    receipt["binding"]["project"] = json!(t.root);
    crate::operation::save_receipt(&receipt_path, &receipt).unwrap();
    fs::rename(&journal, store.join(format!("{}.json", "c".repeat(64)))).unwrap();
    assert_eq!(failure(), "version_release_evidence_unverified");
}
