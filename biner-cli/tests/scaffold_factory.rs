use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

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

struct Fixture {
    _temp: tempfile::TempDir,
    studio: PathBuf,
    app: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let studio = temp.path().canonicalize().unwrap();
        fs::write(studio.join("biner.toml"), STUDIO).unwrap();
        let private = studio.join("biner.local.toml");
        fs::write(&private, "schema_version=1\nscope='local'\n[machine]\n").unwrap();
        fs::set_permissions(private, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(studio.join("AGENTS.md"), "Approved synthetic rules.\n").unwrap();
        fs::write(
            studio.join("indiehacker.md"),
            "Approved synthetic workflow.\n",
        )
        .unwrap();
        Self {
            _temp: temp,
            app: studio.join("fixture"),
            studio,
        }
    }

    fn document(&self, name: &str, data: &Value) -> PathBuf {
        let path = self.studio.join(name);
        fs::write(&path, serde_json::to_vec_pretty(data).unwrap()).unwrap();
        path
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_biner"));
        command
            .env_clear()
            .env("HOME", &self.studio)
            .current_dir(&self.studio);
        command
    }

    fn scaffold(&self, flags: &[&str], path: Option<&OsStr>) -> (i32, Value) {
        let mut command = self.command();
        if let Some(path) = path {
            command.env("PATH", path);
        }
        command
            .args(["scaffold", "--project"])
            .arg(&self.app)
            .args([
                "--name",
                "Timber Notes",
                "--slug",
                "timber-notes",
                "--bundle-id",
                "org.example.timber-notes",
                "--template-version",
                "2",
                "--deployment-target",
                "17.0",
                "--marketing-version",
                "1.2.3",
                "--build",
                "41",
                "--json",
            ])
            .args(flags);
        Self::report(command)
    }

    fn report(mut command: Command) -> (i32, Value) {
        let out = command.output().unwrap();
        let value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
        (out.status.code().unwrap(), value)
    }
}

fn code(response: (i32, Value), expected: i32) -> Value {
    assert_eq!(response.0, expected, "{}", response.1);
    response.1
}

fn website() -> Value {
    let copy = |heading: &str, description: &str| json!({"heading":heading,"description":description,"paragraphs":[description]});
    json!({
        "schema_version":1,
        "origin":"https://notes.example.org",
        "contact_email":"support@example.org",
        "landing":copy("Timber Notes", "Keep field notes on your device."),
        "privacy":copy("Privacy", "The fixture stores notes on your device only."),
        "support":copy("Support", "Contact support for help with this fixture."),
        "not_found":copy("Page not found", "Return to the home page for Timber Notes."),
        "terms":copy("Terms", "Approved synthetic terms for the disposable fixture."),
        "cloudflare":{"name":"timber-notes", "compatibility_date":"2026-02-28"}
    })
}

fn npm_lock() -> Value {
    let integrity = format!("sha512-{}==", "A".repeat(86));
    json!({"lockfileVersion":3,"packages":{
        "":{"name":"timber-notes","engines":{"node":">=22.23.4"},"dependencies":{"astro":"7.5.0"},"devDependencies":{"cf":"1.1.0"}},
        "node_modules/astro":{"version":"7.5.0","resolved":"https://registry.npmjs.org/astro/-/astro-7.5.0.tgz","integrity":integrity},
        "node_modules/cf":{"version":"1.1.0","resolved":"https://registry.npmjs.org/cf/-/cf-1.1.0.tgz","integrity":integrity}
    }})
}

#[test]
fn approved_website_plan_create_resume_and_conflict_are_deterministic() {
    let f = Fixture::new();
    let copy = f.document("website.json", &website());
    let lock = f.document("npm.lock.json", &npm_lock());
    let flags = [
        "--astro",
        "--astro-content",
        copy.to_str().unwrap(),
        "--astro-lock",
        lock.to_str().unwrap(),
        "--integration",
        "cloudflare",
    ];
    let plan = code(f.scaffold(&flags, None), 0);
    assert!(!f.app.exists());
    assert_eq!(plan["result"]["website"]["content"], "PLANNED");
    let mut args = flags.to_vec();
    args.push("--execute");
    let first = code(f.scaffold(&args, None), 0);
    assert_eq!(first["result"]["sha256"], plan["result"]["sha256"]);
    assert_eq!(
        first["result"]["website"]["content"],
        "GENERATED_UNVERIFIED"
    );
    assert_eq!(first["result"]["website"]["npm_lock"], "VALIDATED");
    let manifest: toml::Table =
        toml::from_str(&fs::read_to_string(f.app.join("biner.toml")).unwrap()).unwrap();
    assert_eq!(
        manifest["app"]["website_url"].as_str(),
        Some("https://notes.example.org")
    );
    assert!(manifest["app"].get("cloudflare_account_id").is_none());
    assert!(!f.app.join("biner.local.toml").exists());
    let mut validate = f.command();
    validate
        .args(["config", "validate", "--project"])
        .arg(&f.app)
        .arg("--json");
    code(Fixture::report(validate), 0);
    assert_eq!(
        code(f.scaffold(&args, None), 0)["result"]["created"],
        json!([])
    );
    for route in ["index", "privacy", "support", "terms", "404"] {
        assert!(
            f.app
                .join(format!("website/src/pages/{route}.astro"))
                .is_file()
        );
    }
    assert!(!f.app.join("website/dist").exists());
    let mut deploy = f.command();
    deploy
        .args(["deploy", "--build-only", "--project"])
        .arg(&f.app)
        .arg("--json");
    let no_modules = code(Fixture::report(deploy), 3);
    assert_eq!(no_modules["result"]["state"], "NOT_TESTED");
    let target = f.app.join("website/src/pages/privacy.astro");
    fs::write(&target, "Owner privacy edit").unwrap();
    assert_eq!(
        code(f.scaffold(&args, None), 1)["failure"]["code"],
        "scaffold_conflict"
    );
    assert_eq!(fs::read_to_string(target).unwrap(), "Owner privacy edit");
}

#[test]
fn absent_or_unapproved_website_inputs_never_produce_production_pages() {
    let f = Fixture::new();
    let mut bad = website();
    bad["privacy"]["paragraphs"] = json!([]);
    let file = f.document("incomplete.json", &bad);
    let report = code(
        f.scaffold(
            &[
                "--astro",
                "--astro-content",
                file.to_str().unwrap(),
                "--integration",
                "cloudflare",
                "--execute",
            ],
            None,
        ),
        3,
    );
    assert_eq!(report["failure"]["code"], "scaffold_astro_content");
    assert!(!f.app.exists());
    let report = code(
        f.scaffold(&["--astro", "--no-integrations", "--execute"], None),
        0,
    );
    assert_eq!(report["result"]["website"]["content"], "MISSING");
    assert!(!f.app.join("website/src/pages/index.astro").exists());
    let mut deploy = f.command();
    deploy
        .args(["deploy", "--build-only", "--project"])
        .arg(&f.app)
        .arg("--json");
    assert_eq!(
        code(Fixture::report(deploy), 3)["failure"]["code"],
        "website_origin"
    );
}

fn sdk_lock() -> Value {
    let pin = |identity: &str, repo: &str, version: &str, revision: &str| {
        json!({
            "identity":identity,"kind":"remoteSourceControl","location":repo,"state":{"version":version,"revision":revision}
        })
    };
    json!({"version":2,"pins":[
        pin("purchases-ios", "https://github.com/RevenueCat/purchases-ios", "5.43.0", "249432af6b37a3665e26ea6f4ffc869dcd445f01"),
        pin("sentry-cocoa", "https://github.com/getsentry/sentry-cocoa", "8.57.0", "e9bcb13a491c00da6c9d100fe73954aea9e9d8a6"),
        pin("posthog-ios", "https://github.com/PostHog/posthog-ios", "3.88.0", "31af709fd0987754aab8d537d5b54904b4591d6e")
    ]})
}

#[test]
fn generation_uses_only_approved_sdk_pins_and_preserves_existing_output() {
    let f = Fixture::new();
    let spec = f.document("sdk.json", &json!({"schema_version":1,"revenuecat":"5.43.0","sentry":"8.57.0","posthog":"3.88.0","cloudkit_container":"iCloud.org.example.timber-notes"}));
    let flags = [
        "--integration",
        "revenuecat",
        "--integration",
        "sentry",
        "--integration",
        "posthog",
        "--integration",
        "cloudkit",
        "--preset",
        "ios-freemium",
        "--sdk-spec",
        spec.to_str().unwrap(),
    ];
    let plan = code(
        f.scaffold(&[flags.as_slice(), &["--generate"]].concat(), None),
        0,
    );
    assert_eq!(plan["result"]["xcode"], "SWIFT_LOCK_MISSING");
    let blocked = code(
        f.scaffold(
            &[flags.as_slice(), &["--generate", "--execute"]].concat(),
            None,
        ),
        3,
    );
    assert_eq!(blocked["failure"]["code"], "scaffold_swift_lock_missing");
    assert!(!f.app.exists());
    let mut bad = sdk_lock();
    bad["pins"][0]["state"]["revision"] = "0000000000000000000000000000000000000000".into();
    let lock = f.document("Package.resolved", &bad);
    assert_eq!(
        code(
            f.scaffold(
                &[
                    flags.as_slice(),
                    &["--swift-lock", lock.to_str().unwrap(), "--execute"]
                ]
                .concat(),
                None
            ),
            1
        )["failure"]["code"],
        "scaffold_swift_lock"
    );
    assert!(!f.app.exists());
    let lock = f.document("Package.resolved", &sdk_lock());
    let first = code(
        f.scaffold(&[flags.as_slice(), &["--execute"]].concat(), None),
        0,
    );
    assert_eq!(first["result"]["sdk"]["cloudkit"], "ENTITLEMENT_DECLARED");
    assert_eq!(
        first["result"]["sdk"]["revenuecat"],
        "GENERATED_LOCK_MISSING"
    );
    let local = f.app.join("Config/SDK.Release.local.xcconfig");
    assert_eq!(
        fs::metadata(local).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut args = [
        flags.as_slice(),
        &[
            "--swift-lock",
            lock.to_str().unwrap(),
            "--generate",
            "--execute",
        ],
    ]
    .concat();
    let path = std::env::var_os("PATH");
    let (exit, generated) = f.scaffold(&args, path.as_deref());
    if exit == 3 && generated["failure"]["code"] == "xcodegen_unavailable" {
        assert!(!f.app.join("Timber Notes.xcodeproj").exists());
        return;
    }
    assert_eq!(exit, 0, "{generated}");
    assert_eq!(generated["result"]["xcode"], "GENERATED");
    let bundle = f.app.join("Timber Notes.xcodeproj");
    let lock_out = bundle.join("project.xcworkspace/xcshareddata/swiftpm/Package.resolved");
    assert_eq!(fs::read(lock_out).unwrap(), fs::read(&lock).unwrap());
    let second = code(f.scaffold(&args, None), 0);
    assert_eq!(second["result"]["xcode"], "UNCHANGED");
    assert_eq!(second["result"]["created"], json!([]));
    let mut validate = f.command();
    validate
        .args(["config", "validate", "--project"])
        .arg(&f.app)
        .arg("--json");
    code(Fixture::report(validate), 0);
    let owner_file = bundle.join("owner.txt");
    fs::write(&owner_file, "Owner file").unwrap();
    assert_eq!(
        code(f.scaffold(&args, None), 1)["failure"]["code"],
        "scaffold_conflict"
    );
    assert_eq!(fs::read_to_string(owner_file).unwrap(), "Owner file");
    args.pop();
    assert_eq!(
        code(f.scaffold(&args, None), 1)["failure"]["code"],
        "scaffold_conflict"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn native_only_xcodegen_plan_and_execution_never_require_app_or_simulator_state() {
    let f = Fixture::new();
    let flags = ["--no-integrations", "--generate"];
    let report = code(f.scaffold(&flags, None), 0);
    assert_eq!(report["result"]["xcode"], "PLANNED");
    assert!(!f.app.exists());
    let flags = ["--no-integrations", "--generate", "--execute"];
    let path = std::env::var_os("PATH");
    match f.scaffold(&flags, path.as_deref()) {
        (3, report) if report["failure"]["code"] == "xcodegen_unavailable" => {
            assert!(!f.app.exists())
        }
        result => {
            let report = code(result, 0);
            assert_eq!(report["result"]["xcode"], "GENERATED");
            assert!(
                f.app
                    .join("Timber Notes.xcodeproj/xcshareddata/xcschemes/Timber Notes.xcscheme")
                    .is_file()
            );
            assert_eq!(
                code(f.scaffold(&flags, None), 0)["result"]["created"],
                json!([])
            );
        }
    }
}

#[test]
fn generation_does_not_run_project_scripts_or_clobber_existing_bundle() {
    let f = Fixture::new();
    fs::create_dir(&f.app).unwrap();
    let launcher = f.studio.join("xcodegen");
    fs::write(&launcher, "#!/bin/sh\nexit 91\n").unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    let flags = ["--no-integrations", "--generate", "--execute"];
    assert_eq!(
        code(f.scaffold(&flags, Some(f.studio.as_os_str())), 3)["failure"]["code"],
        "xcodegen_unavailable"
    );
    assert!(!f.app.join("project.yml").exists());
    let fake = f.app.join("Timber Notes.xcodeproj");
    fs::create_dir(&fake).unwrap();
    let owned = fake.join("project.pbxproj");
    fs::write(&owned, "Owner output").unwrap();
    assert_eq!(
        code(f.scaffold(&flags, None), 1)["failure"]["code"],
        "scaffold_conflict"
    );
    assert_eq!(fs::read_to_string(owned).unwrap(), "Owner output");
    assert!(!f.app.join(Path::new("biner.scaffold.json")).exists());
}

const RESEARCH: &str = "APP_RESEARCH_RESULT.md";
const BRIEF: &str = "PRODUCT_VISUAL_DESIGN_BRIEF.pdf";

impl Fixture {
    /// An app folder as the workflow hands it over: policy copies, the manual,
    /// research and brief documents, and a git repository.
    fn workflow_folder(&self) {
        fs::write(
            self.studio.join("manual.md"),
            "Approved synthetic manual.\n",
        )
        .unwrap();
        fs::create_dir(&self.app).unwrap();
        for name in ["AGENTS.md", "indiehacker.md", "manual.md"] {
            fs::copy(self.studio.join(name), self.app.join(name)).unwrap();
        }
        fs::write(self.app.join(RESEARCH), "Owner research.\n").unwrap();
        fs::write(self.app.join(BRIEF), b"%PDF-1.7 owner brief").unwrap();
        fs::create_dir(self.app.join(".git")).unwrap();
        fs::write(self.app.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    fn inputs(&self) -> Vec<(PathBuf, Vec<u8>)> {
        [RESEARCH, BRIEF, "manual.md", ".git/HEAD"]
            .iter()
            .map(|name| {
                let path = self.app.join(name);
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect()
    }
}

fn failure(response: (i32, Value)) -> Value {
    code(response, 1)["failure"]["code"].clone()
}

#[test]
fn declared_workflow_inputs_and_git_are_tolerated_but_never_managed() {
    let f = Fixture::new();
    f.workflow_folder();
    let before = f.inputs();
    let flags = [
        "--no-integrations",
        "--workflow-input",
        BRIEF,
        "--workflow-input",
        RESEARCH,
    ];
    let plan = code(f.scaffold(&flags, None), 0);
    assert_eq!(plan["result"]["workflow_inputs"], json!([RESEARCH, BRIEF]));
    let mut args = flags.to_vec();
    args.push("--execute");
    let first = code(f.scaffold(&args, None), 0);
    assert_eq!(first["result"]["sha256"], plan["result"]["sha256"]);
    assert_eq!(first["result"]["workflow_inputs"], json!([RESEARCH, BRIEF]));
    for report in [&plan, &first] {
        let paths = report["result"]["paths"].as_array().unwrap();
        for name in [RESEARCH, BRIEF, "manual.md", ".git"] {
            assert!(!paths.contains(&json!(name)), "{name} became managed");
        }
    }
    let receipt = fs::read_to_string(f.app.join("biner.scaffold.json")).unwrap();
    assert!(!receipt.contains(RESEARCH) && !receipt.contains(BRIEF));
    assert!(!receipt.contains("manual.md"));
    assert_eq!(
        code(f.scaffold(&args, None), 0)["result"]["created"],
        json!([])
    );
    for (path, bytes) in before {
        assert_eq!(fs::read(&path).unwrap(), bytes, "{}", path.display());
    }
}

#[test]
fn undeclared_or_edited_workflow_files_still_conflict() {
    let f = Fixture::new();
    f.workflow_folder();
    // Undeclared research and brief documents.
    assert_eq!(
        failure(f.scaffold(&["--no-integrations"], None)),
        "scaffold_conflict"
    );
    let declared = [
        "--no-integrations",
        "--workflow-input",
        RESEARCH,
        "--workflow-input",
        BRIEF,
    ];
    fs::write(f.app.join("notes.txt"), "Unrelated owner file.\n").unwrap();
    assert_eq!(failure(f.scaffold(&declared, None)), "scaffold_conflict");
    fs::remove_file(f.app.join("notes.txt")).unwrap();
    // A manual that differs from the studio master must be declared.
    fs::write(f.app.join("manual.md"), "Owner edited manual.\n").unwrap();
    assert_eq!(failure(f.scaffold(&declared, None)), "scaffold_conflict");
    let mut with_manual = declared.to_vec();
    with_manual.extend(["--workflow-input", "manual.md"]);
    code(f.scaffold(&with_manual, None), 0);
    // A symlinked .git is never tolerated.
    fs::rename(f.app.join(".git"), f.studio.join("repository")).unwrap();
    std::os::unix::fs::symlink(f.studio.join("repository"), f.app.join(".git")).unwrap();
    assert_eq!(failure(f.scaffold(&with_manual, None)), "scaffold_conflict");
    assert!(!f.app.join("biner.scaffold.json").exists());
}

#[test]
fn workflow_inputs_cannot_claim_generated_or_missing_paths() {
    let f = Fixture::new();
    f.workflow_folder();
    fs::write(f.app.join("project.yml"), "Owner project\n").unwrap();
    for name in [
        "project.yml",
        "AGENTS.md",
        "biner.toml",
        "Sources",
        "App.xcodeproj",
    ] {
        assert_eq!(
            failure(f.scaffold(&["--no-integrations", "--workflow-input", name], None)),
            "scaffold_conflict",
            "{name}"
        );
    }
    fs::remove_file(f.app.join("project.yml")).unwrap();
    fs::create_dir(f.app.join("docs")).unwrap();
    fs::write(f.app.join("docs/brief.pdf"), "nested").unwrap();
    fs::create_dir(f.app.join("research")).unwrap();
    for name in ["missing.md", "docs/brief.pdf", "research", ".env", RESEARCH] {
        let mut args = vec!["--no-integrations", "--workflow-input", BRIEF];
        args.extend(["--workflow-input", name]);
        if name == RESEARCH {
            args.extend(["--workflow-input", "app_research_result.md"]);
        }
        assert_eq!(
            failure(f.scaffold(&args, None)),
            "scaffold_workflow_input",
            "{name}"
        );
    }
    assert!(!f.app.join("biner.scaffold.json").exists());
    assert_eq!(
        fs::read_to_string(f.app.join(RESEARCH)).unwrap(),
        "Owner research.\n"
    );
}
