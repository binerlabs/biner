use crate::{
    archive,
    config::{self, InitialApp, Service},
    init::{self, IdentityArgs, unsafe_path},
    operation::{self, Common, Failed, Outcome, Report},
    plan,
};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

const RECEIPT: &str = "biner.scaffold.json";
const AUTOMATION: &str = "biner.automation.toml";
const CONTEXT: &str = "PROJECT_CONTEXT.yaml";
const NEXT: &str = "Run xcodegen generate separately. Protocols are unconnected. Prepare approved dependencies and a lock separately for any Astro site.";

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
    /// Use template 1 and supply explicit project, name, slug and bundle ID.
    #[arg(long, requires_all=["project", "name", "slug", "bundle_id"])]
    template_version: String,
    #[arg(long, value_name = "IOS")]
    deployment_target: String,
    #[arg(long, value_name = "VERSION")]
    marketing_version: String,
    #[arg(long, value_name = "NUMBER")]
    build: String,
    /// Include a static Astro foundation, without a lock or installed dependencies.
    #[arg(long)]
    astro: bool,
    /// Approved rules and workflow directory (default: selected studio).
    #[arg(long, value_name = "DIR")]
    workflow_source: Option<PathBuf>,
    #[arg(long, conflicts_with = "execute")]
    plan: bool,
    /// Create missing paths only, without running any generator or installer.
    #[arg(long)]
    execute: bool,
}

#[derive(Default, Serialize)]
struct ResultFields {
    template_version: u8,
    identity: Option<InitialApp>,
    integrations: Vec<&'static str>,
    astro: bool,
    paths: Vec<String>,
    sha256: BTreeMap<String, String>,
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

fn project(app: &InitialApp, minimum: &str) -> Outcome<String> {
    let name = &app.name;
    let unit = format!("{name}Tests");
    let ui = format!("{name}UITests");
    let host = format!("$(BUILT_PRODUCTS_DIR)/{name}.app/{name}");
    let settings = json!({"GENERATE_INFOPLIST_FILE":"YES", "SWIFT_VERSION":"5.0"});
    let mut application = settings.clone();
    application["PRODUCT_BUNDLE_IDENTIFIER"] = json!(app.bundle_id);
    application["INFOPLIST_KEY_UILaunchScreen_Generation"] = json!("YES");
    application["INFOPLIST_KEY_UIApplicationSceneManifest_Generation"] = json!("YES");
    let mut tests = settings.clone();
    tests["PRODUCT_BUNDLE_IDENTIFIER"] = json!(format!("{}.tests", app.bundle_id));
    tests["TEST_HOST"] = json!(host);
    tests["BUNDLE_LOADER"] = json!("$(TEST_HOST)");
    let mut ui_tests = settings;
    ui_tests["PRODUCT_BUNDLE_IDENTIFIER"] = json!(format!("{}.uitests", app.bundle_id));
    ui_tests["TEST_TARGET_NAME"] = json!(name);
    serde_yaml_ng::to_string(&json!({
        "name":name, "options":{"deploymentTarget":{"iOS":minimum}},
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
    })).map_err(|_|conflict())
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
    fn native(&mut self, app: &InitialApp, args: &Args) -> Outcome {
        self.file("project.yml", project(app, &args.deployment_target)?)?;
        self.file(
            "Config/Version.xcconfig",
            format!(
                "MARKETING_VERSION = {}\nCURRENT_PROJECT_VERSION = {}\n",
                args.marketing_version, args.build
            ),
        )?;
        for name in ["Config/Debug.xcconfig", "Config/Release.xcconfig"] {
            self.file(name, "#include \"Version.xcconfig\"\n")?;
        }
        self.directory("Sources/Core")?;
        self.directory("Sources/Features")?;
        self.file("Sources/App/App.swift", "import SwiftUI\n\n@main\nstruct Application: App {\n    var body: some Scene {\n        WindowGroup { EmptyView() }\n    }\n}\n")?;
        self.file("Tests/IdentityTests.swift",format!("import XCTest\n\nfinal class IdentityTests: XCTestCase {{\n    func testApplicationBundle() {{\n        XCTAssertEqual(Bundle.main.bundleIdentifier, \"{}\")\n    }}\n}}\n",app.bundle_id))?;
        self.file("UITests/LaunchTests.swift", "import XCTest\n\nfinal class LaunchTests: XCTestCase {\n    @MainActor\n    func testForeground() {\n        let app = XCUIApplication()\n        app.launch()\n        XCTAssertTrue(app.wait(for: .runningForeground, timeout: 15))\n    }\n}\n")?;
        for s in &args.identity.integration {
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
        if args.astro {
            let package = json!({"name":app.slug,"private":true,"scripts":{"build":"astro build"},"engines":{"node":">=22.23.4"},"dependencies":{"astro":"7.5.0"}});
            self.file("website/package.json", format!("{package:#}\n"))?;
            // The approved ASCII display-name alphabet excludes HTML and Astro metacharacters.
            self.file("website/src/pages/index.astro",format!("<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\" /><title>{}</title></head><body></body></html>\n",app.name))?;
        }
        Ok(())
    }
    fn check(
        &self,
        root: &Path,
        existing_allowed: &BTreeSet<String>,
        resume: bool,
    ) -> Outcome<Vec<String>> {
        let mut missing = Vec::new();
        let mut unique = BTreeSet::new();
        for (name, bytes) in &self.0 {
            if !unique.insert(name.to_lowercase()) {
                return Err(conflict());
            }
            let path = root.join(name);
            match operation::owned_path(root, &path, bytes.is_none()) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => missing.push(name.clone()),
                Err(_) => return Err(unsafe_path()),
                Ok(_) => {
                    if !resume && !existing_allowed.contains(name.as_str()) {
                        return Err(conflict());
                    }
                    if let Some(bytes) = bytes {
                        if config::read(&path)? != *bytes {
                            return Err(conflict());
                        }
                    } else if managed(name) {
                        // Never resume into edited source, test or site trees.
                        // Only enumerate known owned directories, never their unknown children.
                        for entry in fs::read_dir(&path)? {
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
        let host = plan::host()?;
        let name = args.identity.name.as_deref().unwrap_or_default();
        if args.template_version != "1"
            || !config::display_name(name)
            || !name.as_bytes()[0].is_ascii_alphanumeric()
            || name.trim() != name
            || config::version(&args.deployment_target).is_none()
            || [&args.marketing_version, &args.build]
                .iter()
                .any(|s| !archive::valid_number(s) || config::version(s).is_none())
        {
            return Err(Failed::new(
                "invalid_template",
                "Use template 1, a plain Xcode name beginning with a letter or digit, an iOS target and literal numeric versions.",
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
        if !absent.contains(&".") {
            for entry in fs::read_dir(&root)? {
                d.left()?;
                let entry = entry?;
                let entry = entry.file_name();
                let file = entry.to_str().ok_or_else(unsafe_path)?;
                let generated = receipt.is_some()
                    && (matches!(
                        file,
                        RECEIPT | "project.yml" | "Config" | "Sources" | "Tests" | "UITests"
                    ) || args.astro && file == "website");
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
        for path in &init::PATHS[2..] {
            tree.directory(path)?;
        }
        tree.file(
            "biner.toml",
            match manifest {
                Some(t) => t,
                None => config::read(&root.join("biner.toml"))?,
            },
        )?;
        tree.file(CONTEXT, existing(&root, CONTEXT)?.unwrap_or(context))?;
        let automation = existing(&root, AUTOMATION)?.unwrap_or_else(|| format!(
            "schema_version = 1\nscope = \"app\"\n\n[release]\nversion = \"{}\"\nbuild_number = \"{}\"\n",
            args.marketing_version, args.build
        ));
        let release = plan::Spec::parse(&automation)?.release;
        if release.version.as_ref() != Some(&args.marketing_version)
            || release.build_number.as_ref() != Some(&args.build)
        {
            return Err(conflict());
        }
        tree.file(AUTOMATION, automation)?;
        tree.native(&app, &args)?;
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
        let out = &mut r.result;
        out.identity = Some(app);
        out.template_version = 1;
        out.astro = args.astro;
        out.next_action = NEXT;
        out.integrations = args.identity.integration.iter().map(|s| s.slug()).collect();
        out.integrations.sort_unstable();
        out.integrations.dedup();
        if out.integrations.len() != args.identity.integration.len() {
            return Err(conflict());
        }
        for (name, contents) in &tree.0 {
            out.paths.push(name.clone());
            if let Some(contents) = contents {
                out.sha256
                    .insert(name.clone(), plan::hash(contents.as_bytes()));
            }
        }
        let proof = json!({"schema_version":1,"template_version":1,"identity":out.identity,"integrations":out.integrations,"astro":out.astro,"paths":out.paths,"sha256":out.sha256});
        tree.file(RECEIPT, format!("{proof:#}\n"))?;
        let mut paths = tree.check(&root, &allowed, receipt.is_some())?;
        if absent.contains(&".") {
            out.missing.push(".".into());
        }
        if receipt.is_none() {
            paths.retain(|n| n != RECEIPT);
            out.missing.push(RECEIPT.into());
        }
        out.missing.extend(paths);
        if args.execute {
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
            if !tree.check(&root, &allowed, true)?.is_empty() {
                return Err(conflict());
            }
            config::automation(Some(&root), &host)?;
            out.missing.clear();
            r.stage = "scaffolded";
            r.text.push(format!("Created {} paths.", out.created.len()));
        } else {
            r.stage = "PLANNED";
            r.status = "PLANNED";
            r.text.push(format!(
                "Template 1: {name} · {} · {}",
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
        r.text.push(NEXT.into());
        Ok(())
    })
}
