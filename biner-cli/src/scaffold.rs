use crate::{
    archive,
    config::{self, InitialApp, Service},
    init::{self, IdentityArgs, unsafe_path},
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    plan,
};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

mod astro;
mod sdk;
mod xcode;

const RECEIPT: &str = "biner.scaffold.json";
const AUTOMATION: &str = "biner.automation.toml";
const CONTEXT: &str = "PROJECT_CONTEXT.yaml";
const NEXT: &str = "Implement the approved app and design; validate provider bindings and build, test and verify runtime behavior separately.";
const LEGACY_NEXT: &str = "Run xcodegen generate separately. Protocols are unconnected. Prepare approved dependencies and a lock separately for any Astro site.";

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    #[command(flatten)]
    identity: IdentityArgs,
    /// Explicitly start without integrations.
    #[arg(
        long,
        required_unless_present = "integration",
        conflicts_with = "integration"
    )]
    no_integrations: bool,
    /// Use template 1 (legacy) or 2 (versioned foundations) with explicit app identity.
    #[arg(long, requires_all=["project", "name", "slug", "bundle_id"])]
    template_version: String,
    #[arg(long, value_name = "IOS")]
    deployment_target: String,
    #[arg(long, value_name = "VERSION")]
    marketing_version: String,
    #[arg(long, value_name = "NUMBER")]
    build: String,
    /// Include a static Astro foundation; never installs dependencies or deploys.
    #[arg(long)]
    astro: bool,
    /// Template 2: versioned JSON with approved website origin, contact, and page copy.
    #[arg(long, requires = "astro", value_name = "FILE")]
    astro_content: Option<PathBuf>,
    /// Template 2: an approved npm v3 lock matching the generated website package.
    #[arg(long, requires = "astro", value_name = "FILE")]
    astro_lock: Option<PathBuf>,
    /// Template 2: apply an already approved monetization model; requires RevenueCat.
    #[arg(long, value_enum)]
    preset: Option<Preset>,
    /// Template 2: versioned JSON with explicitly approved SDK versions and CloudKit container.
    #[arg(long, value_name = "FILE")]
    sdk_spec: Option<PathBuf>,
    /// Approved SwiftPM v2/v3 Package.resolved for the exact SDK dependencies.
    #[arg(long, requires = "sdk_spec", value_name = "FILE")]
    swift_lock: Option<PathBuf>,
    /// Plan XcodeGen output, or generate and verify it with --execute; never builds.
    #[arg(long)]
    generate: bool,
    /// Approved rules and workflow directory (default: selected studio).
    #[arg(long, value_name = "DIR")]
    workflow_source: Option<PathBuf>,
    /// Tolerate an existing owned file at the project root, such as a research
    /// result or design brief. Repeatable; never hashed, created or modified.
    #[arg(long, value_name = "NAME")]
    workflow_input: Vec<String>,
    #[arg(long, conflicts_with = "execute")]
    plan: bool,
    /// Create only missing paths, invoking XcodeGen only with --generate.
    #[arg(long)]
    execute: bool,
}

#[derive(Clone, Copy, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
enum Preset {
    IosFreemium,
    IosHardPaywall,
}

#[derive(Default, Serialize)]
struct ResultFields {
    template_version: u8,
    identity: Option<InitialApp>,
    integrations: Vec<&'static str>,
    astro: bool,
    preset: Option<Preset>,
    sdk: BTreeMap<&'static str, sdk::State>,
    website: Option<astro::State>,
    xcode: Option<xcode::State>,
    xcode_project: Option<String>,
    paths: Vec<String>,
    sha256: BTreeMap<String, String>,
    workflow_inputs: Vec<String>,
    missing: Vec<String>,
    created: Vec<String>,
    next_action: &'static str,
}

fn conflict() -> Failed {
    Failed::new(
        "scaffold_conflict",
        "Use an empty destination, matching init declarations or an unmodified template with identical provenance.",
    )
}
fn workflow_input_invalid() -> Failed {
    Failed::new(
        "scaffold_workflow_input",
        "Declare each --workflow-input once as the name of an existing, owned regular file at the project root.",
    )
}
fn missing() -> Failed {
    Failed::blocked(
        "workflow_source_missing",
        "Provide owned, approved rules and workflow files at the studio policy paths under --workflow-source.",
    )
}
fn existing(root: &Path, name: &str) -> Outcome<Option<String>> {
    let path = root.join(name);
    match operation::owned_path(root, &path, false) {
        Ok(_) => Ok(Some(config::read(&path)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(unsafe_path()),
    }
}
fn managed(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or_default();
    ["Config", "Sources", "Tests", "UITests", "website"]
        .iter()
        .any(|dir| first.eq_ignore_ascii_case(dir))
}

fn xcode_bundle(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("xcodeproj") || ext.eq_ignore_ascii_case("xcworkspace")
        })
}

/// Validates declared workflow inputs against the existing project root.
/// `reserved` holds policy, init and automation paths; generated paths are
/// checked again once the complete tree is known.
fn workflow_inputs(
    root: &Path,
    names: &[String],
    reserved: &BTreeSet<String>,
) -> Outcome<BTreeSet<String>> {
    let mut unique = BTreeSet::new();
    for name in names {
        if name.is_empty()
            || name.starts_with('.')
            || name.contains(['/', '\\'])
            || !unique.insert(name.to_ascii_lowercase())
        {
            return Err(workflow_input_invalid());
        }
        if managed(name)
            || xcode_bundle(Path::new(name))
            || [RECEIPT, "project.yml", "biner.local.toml"]
                .into_iter()
                .chain(reserved.iter().map(String::as_str))
                .any(|s| s.eq_ignore_ascii_case(name))
        {
            return Err(conflict());
        }
        if operation::owned_path(root, &root.join(name), false).is_err() {
            return Err(workflow_input_invalid());
        }
    }
    Ok(names.iter().cloned().collect())
}
fn policy_file(root: &Path, name: &str) -> Outcome<String> {
    // Allowing a policy parent inside Sources would also admit arbitrary
    // pre-existing Swift files through XcodeGen's directory source membership.
    if managed(name)
        || name.split('/').any(|s| {
            xcode_bundle(Path::new(s))
                || s.is_empty()
                || s.starts_with('.')
                || s.contains('\\')
                || s.eq_ignore_ascii_case("biner.local.toml")
        })
        || !name.to_ascii_lowercase().ends_with(".md")
    {
        return Err(unsafe_path());
    }
    existing(root, name)
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(missing)
}

fn project(app: &InitialApp, args: &Args, sdk: &sdk::Spec) -> Outcome<String> {
    let name = &app.name;
    let unit = format!("{name}Tests");
    let ui = format!("{name}UITests");
    let host = format!("$(BUILT_PRODUCTS_DIR)/{name}.app/{name}");
    let settings = json!({"GENERATE_INFOPLIST_FILE":"YES", "SWIFT_VERSION":"5.0"});
    let mut application = settings.clone();
    application["PRODUCT_BUNDLE_IDENTIFIER"] = json!(app.bundle_id);
    application["INFOPLIST_KEY_UILaunchScreen_Generation"] = json!("YES");
    application["INFOPLIST_KEY_UIApplicationSceneManifest_Generation"] = json!("YES");
    // XcodeGen leaves SDKROOT = iphoneos only; build and run require explicit simulator support.
    application["SUPPORTED_PLATFORMS"] = json!("iphoneos iphonesimulator");
    if args.template_version == "2" {
        application["PRODUCT_MODULE_NAME"] = json!(module(app));
    }
    if sdk.packages().next().is_some() {
        application["INFOPLIST_FILE"] = json!("Config/AppInfo.plist");
    }
    let mut tests = settings.clone();
    tests["PRODUCT_BUNDLE_IDENTIFIER"] = json!(format!("{}.tests", app.bundle_id));
    tests["TEST_HOST"] = json!(host);
    tests["BUNDLE_LOADER"] = json!("$(TEST_HOST)");
    let mut ui_tests = settings;
    ui_tests["PRODUCT_BUNDLE_IDENTIFIER"] = json!(format!("{}.uitests", app.bundle_id));
    ui_tests["TEST_TARGET_NAME"] = json!(name);
    let mut project = json!({
        "name":name, "options":{"deploymentTarget":{"iOS":args.deployment_target}},
        "configs":{"Debug":"debug", "Release":"release"},
        "targets":{
            (name):{"type":"application", "platform":"iOS", "sources":["Sources"],
                "configFiles":{"Debug":"Config/Debug.xcconfig", "Release":"Config/Release.xcconfig"},
                "settings":{"base":application}},
            (&unit):{"type":"bundle.unit-test", "platform":"iOS", "sources":["Tests"],
                "dependencies":[{"target":name}], "settings":{"base":tests}},
            (&ui):{"type":"bundle.ui-testing", "platform":"iOS", "sources":["UITests"],
                "dependencies":[{"target":name}], "settings":{"base":ui_tests}}
        },
        "schemes":{(name):{"build":{"targets":{(name):"all"}},"run":{"config":"Debug"},
            "test":{"config":"Debug","targets":[unit,ui]}, "archive":{"config":"Release"}}}
    });
    if sdk.packages().next().is_some() {
        project["configFiles"] =
            json!({"Debug":"Config/Version.xcconfig","Release":"Config/Version.xcconfig"});
    }
    if sdk.cloudkit_container.is_some() {
        project["targets"][name]["settings"]["configs"] = json!({
            "Debug":{"CODE_SIGN_ENTITLEMENTS":"Config/App.Debug.entitlements"},
            "Release":{"CODE_SIGN_ENTITLEMENTS":"Config/App.Release.entitlements"}
        });
    }
    for package in sdk.packages() {
        project["packages"][package.product] =
            json!({"url":package.url,"exactVersion":package.version});
        if project["targets"][name]["dependencies"].is_null() {
            project["targets"][name]["dependencies"] = json!([]);
        }
        project["targets"][name]["dependencies"]
            .as_array_mut()
            .ok_or_else(conflict)?
            .push(json!({"package":package.product,"product":package.product}));
    }
    serde_yaml_ng::to_string(&project).map_err(|_| conflict())
}

fn module(app: &InitialApp) -> String {
    format!("Biner_{}", app.bundle_id.replace(['.', '-'], "_"))
}

/// Read only a bounded, owned, non-linked approval input outside the project.
fn input(cwd: &Path, root: &Path, path: &Path, limit: u64) -> Outcome<String> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let path = cwd.join(path);
    let parent = path.parent().ok_or_else(unsafe_path)?;
    init::safe_dir(parent).map_err(|_| unsafe_path())?;
    if path.starts_with(root)
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(unsafe_path());
    }
    operation::owned_path(parent, &path, false).map_err(|_| unsafe_path())?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(Failed::new(
            "scaffold_input_size",
            "Use an approved input within the scaffold size limit.",
        ));
    }
    Ok(text)
}

fn approved(app: &mut toml::Table, can_set: bool, field: &'static str, value: &str) -> Outcome {
    match app.get(field) {
        Some(existing) if existing.as_str() == Some(value) => Ok(()),
        None if can_set => {
            app.insert(field.into(), toml::Value::String(value.into()));
            Ok(())
        }
        _ => Err(Failed::blocked(
            "scaffold_binding_conflict",
            format!(
                "Reconcile approved app.{field} in the existing manifest before running scaffold; existing declarations are never replaced."
            ),
        )),
    }
}

// A sorted tree ensures each parent is created before its children. None means directory.
#[derive(Default)]
struct Tree(BTreeMap<String, Option<String>>);
impl Tree {
    fn directory(&mut self, name: &str) -> Outcome {
        if self.0.entry(name.to_owned()).or_default().is_some() {
            return Err(conflict());
        }
        Ok(())
    }
    fn file(&mut self, name: &str, text: impl Into<String>) -> Outcome {
        for parent in Path::new(name)
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
        {
            self.directory(parent.to_str().ok_or_else(unsafe_path)?)?;
        }
        if self.0.insert(name.into(), Some(text.into())).is_some() {
            return Err(conflict());
        }
        Ok(())
    }
    fn contents(&self, name: &str) -> Outcome<&str> {
        self.0
            .get(name)
            .and_then(Option::as_deref)
            .ok_or_else(conflict)
    }
    fn native(&mut self, app: &InitialApp, args: &Args, sdk: &sdk::Spec) -> Outcome {
        self.file("project.yml", project(app, args, sdk)?)?;
        self.file(
            "Config/Version.xcconfig",
            format!(
                "MARKETING_VERSION = {}\nCURRENT_PROJECT_VERSION = {}\n",
                args.marketing_version, args.build
            ),
        )?;
        sdk.configuration(self)?;
        self.directory("Sources/Core")?;
        self.directory("Sources/Features")?;
        if args.template_version == "2" {
            self.file(".gitignore",                 "/Config/SDK.*.local.xcconfig\n/biner.local.toml\n/.envrc\n/.env\n/website/node_modules/\n/website/dist/\n**/xcuserdata/\n",)?;
            self.file(
                "Sources/App/App.swift",
                include_str!("scaffold/swift/App.swift"),
            )?;
            self.file(
                "Sources/App/ApplicationConfiguration.swift",
                include_str!("scaffold/swift/ApplicationConfiguration.swift")
                    .replace("@BUNDLE_ID@", &app.bundle_id),
            )?;
            self.file(
                "Tests/ApplicationConfigurationTests.swift",
                include_str!("scaffold/swift/ApplicationConfigurationTests.swift")
                    .replace("@MODULE@", &module(app)),
            )?;
        } else {
            self.file("Sources/App/App.swift", "import SwiftUI\n\n@main\nstruct Application: App {\n    var body: some Scene {\n        WindowGroup { EmptyView() }\n    }\n}\n")?;
        }
        self.file("Tests/IdentityTests.swift",format!("import XCTest\n\nfinal class IdentityTests: XCTestCase {{\n    func testApplicationBundle() {{\n        XCTAssertEqual(Bundle.main.bundleIdentifier, \"{}\")\n    }}\n}}\n",app.bundle_id))?;
        self.file("UITests/LaunchTests.swift", "import XCTest\n\nfinal class LaunchTests: XCTestCase {\n    @MainActor\n    func testForeground() {\n        let app = XCUIApplication()\n        app.launch()\n        XCTAssertTrue(app.wait(for: .runningForeground, timeout: 15))\n    }\n}\n")?;
        for s in &args.identity.integration {
            if sdk.generate(self, *s, app)? {
                continue;
            }
            let (name, method) = match s {
                Service::RevenueCat => (
                    "RevenueCatEntitlements",
                    "func isActive(entitlement: String) async throws -> Bool",
                ),
                Service::Sentry => ("SentryErrorRecording", "func record(error: any Error)"),
                Service::PostHog => (
                    "PostHogEventRecording",
                    "func record(event: String, properties: [String: String])",
                ),
                Service::CloudKit => ("CloudKitSynchronization", "func synchronize() async throws"),
                _ => continue,
            };
            self.file(&format!("Sources/Integrations/{name}.swift"),format!("// Unconnected boundary; no provider or SDK is configured.\nprotocol {name} {{\n    {method}\n}}\n"))?;
        }
        if let Some(preset) = args.preset {
            self.file(
                "Sources/App/MonetizationModel.swift",
                format!(
                    "enum MonetizationModel: String {{\n    case freemium, hardPaywall\n\n    static let approved: Self = .{}\n}}\n",
                    match preset {
                        Preset::IosFreemium => "freemium",
                        Preset::IosHardPaywall => "hardPaywall",
                    },
                ),
            )?;
        }
        Ok(())
    }
    fn check(
        &self,
        root: &Path,
        existing_allowed: &BTreeSet<String>,
        resume: bool,
        d: Deadline,
    ) -> Outcome<Vec<String>> {
        let mut missing = Vec::new();
        let mut unique = BTreeSet::new();
        for (name, bytes) in &self.0 {
            d.left()?;
            if !unique.insert(name.to_lowercase()) {
                return Err(conflict());
            }
            let path = root.join(name);
            match operation::owned_path(root, &path, bytes.is_none()) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => missing.push(name.clone()),
                Err(_) => return Err(unsafe_path()),
                Ok(meta) => {
                    if name.starts_with("Config/SDK.")
                        && name.ends_with(".local.xcconfig")
                        && meta.mode() & 0o777 != 0o600
                    {
                        return Err(unsafe_path());
                    }
                    if !resume && !existing_allowed.contains(name.as_str()) {
                        return Err(conflict());
                    }
                    if let Some(bytes) = bytes {
                        if !init::matches_file(&path, bytes.as_bytes())? {
                            return Err(conflict());
                        }
                    } else if managed(name) {
                        // Never resume into edited source, test or site trees.
                        // Only enumerate known owned directories, never their unknown children.
                        for entry in fs::read_dir(&path)? {
                            d.left()?;
                            let child = entry?.file_name();
                            let child = child.to_str().ok_or_else(unsafe_path)?;
                            if !self.0.contains_key(&format!("{name}/{child}")) {
                                return Err(conflict());
                            }
                        }
                    }
                }
            }
        }
        Ok(missing)
    }
}

pub(crate) fn run(args: Args) -> u8 {
    Report::<ResultFields>::perform("scaffold", &args.common, |r, d| {
        let planning = crate::profile::phase("scaffold.plan");
        let host = plan::host()?;
        let name = args.identity.name.as_deref().unwrap_or_default();
        if !matches!(args.template_version.as_str(), "1" | "2")
            || !config::display_name(name)
            || !name.as_bytes()[0].is_ascii_alphanumeric()
            || name.trim() != name
            || config::version(&args.deployment_target).is_none_or(|version| {
                args.template_version == "2" && version.first().is_none_or(|&major| major < 16)
            })
            || [&args.marketing_version, &args.build]
                .iter()
                .any(|s| !archive::valid_number(s) || config::version(s).is_none())
        {
            return Err(Failed::new(
                "invalid_template",
                "Use template 1 or 2, a plain Xcode name beginning with a letter or digit, an iOS target (16 or later for template 2) and literal numeric versions.",
            ));
        }
        if args.template_version == "1"
            && (args.preset.is_some()
                || args.sdk_spec.is_some()
                || args.astro_content.is_some()
                || args.astro_lock.is_some())
        {
            return Err(Failed::new(
                "scaffold_template_option",
                "Use template 2 for presets, SDK specs and approved Astro inputs.",
            ));
        }
        if args.preset.is_some() && !args.identity.integration.contains(&Service::RevenueCat) {
            return Err(Failed::blocked(
                "scaffold_preset_integration",
                "Select the approved RevenueCat integration explicitly when using a paid preset.",
            ));
        }
        let root = init::resolve(&args.common, &host)?;
        if args
            .common
            .project
            .as_ref()
            .is_none_or(|p| host.cwd.join(p) != root)
        {
            return Err(unsafe_path());
        }
        r.project_path = Some(crate::build::path_text(&root));
        let absent = init::preflight(&root)?;
        let base = config::studio_for(&root, &host.home).ok_or_else(|| {
            Failed::blocked(
                "studio_missing",
                "Select a directory under a versioned Biner studio.",
            )
        })?;
        init::safe_dir(&base)?;
        if root
            .ancestors()
            .take_while(|dir| *dir != base)
            .any(xcode_bundle)
        {
            return Err(unsafe_path());
        }
        for name in ["biner.toml", "biner.local.toml"] {
            operation::owned_path(&base, &base.join(name), false).map_err(|_| unsafe_path())?;
        }
        let studio = config::studio_policy(&root, &host.home)?;
        if let Some(parent) = root.parent()
            && parent != base
        {
            operation::owned_path(&base, parent, true)?;
        }
        let source = args
            .workflow_source
            .as_ref()
            .map(|p| host.cwd.join(p))
            .unwrap_or(base);
        init::safe_dir(&source).map_err(|_| missing())?;
        let rules = studio.rules_file.as_deref().unwrap_or("AGENTS.md");
        let workflow = studio.workflow_file.as_deref().unwrap_or("indiehacker.md");
        let mut tree = Tree::default();
        tree.file(rules, policy_file(&source, rules)?)?;
        tree.file(workflow, policy_file(&source, workflow)?)?;
        let mut allowed: BTreeSet<_> = tree.0.keys().cloned().collect();
        allowed.extend(
            init::PATHS
                .into_iter()
                .chain([AUTOMATION])
                .map(str::to_owned),
        );
        let receipt = existing(&root, RECEIPT)?;
        let bundle = format!("{name}.xcodeproj");
        let inputs = workflow_inputs(&root, &args.workflow_input, &allowed)?;
        if !absent.contains(&".") {
            for entry in fs::read_dir(&root)? {
                d.left()?;
                let entry = entry?;
                let entry = entry.file_name();
                let file = entry.to_str().ok_or_else(unsafe_path)?;
                if inputs.contains(file) {
                    continue;
                }
                // Workflow context that already lives in every app folder.
                if file == ".git" {
                    if root.join(file).symlink_metadata()?.is_dir() {
                        continue;
                    }
                    return Err(conflict());
                }
                if file == "manual.md" && !allowed.contains(file) {
                    // The studio master next to the policy files; any edit
                    // must be declared with --workflow-input instead.
                    let master = existing(&source, file).ok().flatten();
                    if master.is_some_and(|master| {
                        operation::owned_path(&root, &root.join(file), false).is_ok()
                            && init::matches_file(&root.join(file), master.as_bytes())
                                .unwrap_or(false)
                    }) {
                        continue;
                    }
                    return Err(conflict());
                }
                let generated = receipt.is_some()
                    && (matches!(
                        file,
                        RECEIPT | "project.yml" | "Config" | "Sources" | "Tests" | "UITests"
                    ) || args.astro && file == "website"
                        || args.template_version == "2" && file == ".gitignore"
                        || file == bundle);
                if !generated && !allowed.contains(file) {
                    return Err(conflict());
                }
                if file == "project.yml" {
                    operation::owned_path(&root, &root.join(file), false)
                        .map_err(|_| unsafe_path())?;
                }
            }
        }
        let (app, manifest, context) = init::declarations(&root, &host, &args.identity)?;
        let sdk = sdk::Spec::load(&args, &host.cwd, &root)?;
        let website = astro::Site::load(&args, &host.cwd, &root)?;
        for path in &init::PATHS[2..] {
            tree.directory(path)?;
        }
        let can_set = manifest.is_some();
        let manifest = match manifest {
            Some(t) => t,
            None => config::read(&root.join("biner.toml"))?,
        };
        let manifest = if sdk.cloudkit_container.is_some() || website.has_content() {
            let mut table: toml::Table = toml::from_str(&manifest).map_err(|_| conflict())?;
            let identity = table
                .get_mut("app")
                .and_then(toml::Value::as_table_mut)
                .ok_or_else(conflict)?;
            if let Some(container) = &sdk.cloudkit_container {
                approved(identity, can_set, "cloudkit_container_id", container)?;
            }
            website.bind(identity, can_set)?;
            if can_set {
                toml::to_string(&table).map_err(|_| conflict())?
            } else {
                manifest
            }
        } else {
            manifest
        };
        tree.file("biner.toml", manifest)?;
        tree.file(CONTEXT, existing(&root, CONTEXT)?.unwrap_or(context))?;
        let previous_automation = existing(&root, AUTOMATION)?;
        let automation = match previous_automation {
            Some(text) => text,
            None => website.automation(sdk.automation(format!(
                "schema_version = 1\nscope = \"app\"\n\n[release]\nversion = \"{}\"\nbuild_number = \"{}\"\n",
                args.marketing_version, args.build
            ))),
        };
        let spec = plan::Spec::parse(&automation)?;
        website.check_automation(&spec)?;
        sdk.check_automation(&spec)?;
        let release = spec.release;
        if release.version.as_ref() != Some(&args.marketing_version)
            || release.build_number.as_ref() != Some(&args.build)
        {
            return Err(conflict());
        }
        tree.file(AUTOMATION, automation)?;
        tree.native(&app, &args, &sdk)?;
        let out = &mut r.result;
        out.website = website.generate(&mut tree, &app, d)?;
        out.sdk = sdk.states(&args.identity.integration, false);
        let mut proposed_rules = vec![tree.contents(rules)?];
        if workflow.eq_ignore_ascii_case("AGENTS.md") {
            proposed_rules.push(tree.contents(workflow)?);
        }
        config::validate_scaffold(
            &root,
            &host.home,
            tree.contents("biner.toml")?,
            tree.contents(CONTEXT)?,
            &proposed_rules,
            tree.contents("project.yml")?,
            &args.identity.integration,
        )?;
        out.identity = Some(app);
        out.template_version = if args.template_version == "2" { 2 } else { 1 };
        out.astro = args.astro;
        out.preset = args.preset;
        out.next_action = if args.template_version == "1" && !args.generate {
            LEGACY_NEXT
        } else {
            NEXT
        };
        out.integrations = args.identity.integration.iter().map(|s| s.slug()).collect();
        out.integrations.sort_unstable();
        out.integrations.dedup();
        if out.integrations.len() != args.identity.integration.len() {
            return Err(conflict());
        }
        // A workflow input must never shadow any generated top-level path.
        if tree.0.keys().chain([&bundle]).any(|path| {
            let top = path.split('/').next().unwrap_or_default();
            inputs.iter().any(|input| input.eq_ignore_ascii_case(top))
        }) {
            return Err(conflict());
        }
        out.workflow_inputs = inputs.into_iter().collect();
        for (name, contents) in &tree.0 {
            out.paths.push(name.clone());
            if let Some(contents) = contents {
                out.sha256
                    .insert(name.clone(), plan::hash(contents.as_bytes()));
            }
        }
        let mut proof = json!({"schema_version":1,"template_version":out.template_version,"identity":out.identity,"integrations":out.integrations,"astro":out.astro,"paths":out.paths,"sha256":out.sha256});
        if let Some(preset) = args.preset {
            proof["preset"] = json!(preset);
        }
        let proof = format!("{proof:#}\n");
        tree.file(RECEIPT, proof)?;
        let mut paths = tree.check(&root, &allowed, receipt.is_some(), d)?;
        let basis = plan::digest(&(
            tree.contents(RECEIPT)?,
            sdk.lock.as_deref().map(|lock| plan::hash(lock.as_bytes())),
        ))?;
        let xcode = xcode::Generation::new(&root, bundle, basis);
        let generated = xcode.preflight(&sdk, args.generate, &mut out.xcode, d)?;
        if out.xcode.is_some() {
            out.xcode_project = Some(xcode.name.clone());
        }
        if absent.contains(&".") {
            out.missing.push(".".into());
        }
        if receipt.is_none() {
            paths.retain(|n| n != RECEIPT);
            out.missing.push(RECEIPT.into());
        }
        out.missing.extend(paths);
        let generator = if args.execute && args.generate && !generated {
            if matches!(out.xcode, Some(xcode::State::SwiftLockMissing)) {
                return Err(Failed::blocked(
                    "scaffold_swift_lock_missing",
                    xcode::State::SwiftLockMissing.label(),
                ));
            }
            Some(xcode::Tool::resolve(&root, d)?)
        } else {
            None
        };
        drop(planning);
        if args.execute {
            let _creating = crate::profile::phase("scaffold.create");
            r.stage = "creating";
            for name in &out.missing {
                d.left()?;
                if name == "." {
                    init::create(&root, None)?;
                } else {
                    init::safe_dir(&root)?;
                    let path = root.join(name);
                    if let Some(parent) = path.parent()
                        && parent != root
                    {
                        operation::owned_path(&root, parent, true)?;
                    }
                    init::create(&path, tree.0[name].as_deref())?;
                }
                out.created.push(name.clone());
            }
            if !tree.check(&root, &allowed, true, d)?.is_empty() {
                return Err(conflict());
            }
            config::automation(Some(&root), &host)?;
            out.missing.clear();
            out.sdk = sdk.states(&args.identity.integration, true);
            if let Some(website) = &mut out.website {
                website.mark_created();
            }
            drop(_creating);
            r.stage = "scaffolded";
            if let Some(generator) = generator {
                r.stage = "xcodegen";
                xcode.generate(generator, &tree, &args, &sdk, d)?;
                out.xcode = Some(xcode::State::Generated);
                out.created.push(xcode.name);
                r.stage = "scaffolded";
            }
            r.text.push(format!("Created {} paths.", out.created.len()));
        } else {
            r.stage = "PLANNED";
            r.status = "PLANNED";
            r.text.push(format!(
                "Template {}: {name} · {} · {}",
                out.template_version,
                args.identity.slug.as_deref().unwrap_or_default(),
                args.identity.bundle_id.as_deref().unwrap_or_default()
            ));
            for n in &out.paths {
                r.text.push(format!(
                    "{n} {}",
                    out.sha256.get(n).map_or("directory", String::as_str)
                ));
            }
            r.text.push(format!("Missing: {}", out.missing.join(", ")));
        }
        if let Some(state) = out.xcode {
            r.text.push(format!("Xcode project: {}", state.label()));
        }
        if let Some(website) = &out.website {
            r.text
                .extend(website.blockers.iter().map(|blocker| (*blocker).into()));
        }
        r.text.push(out.next_action.into());
        Ok(())
    })
}
