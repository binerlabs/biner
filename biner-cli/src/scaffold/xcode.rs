use super::{Args, Tree, conflict, init, sdk, unsafe_path};
use crate::{
    config,
    operation::{self, Deadline, Failed, Outcome},
    plan,
    process::{self, Tools},
    release_asc::trusted_tool,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

const RECEIPT: &str = "biner-generation.json";
const BLOCKED_LOCK: &str = "Provide an approved Package.resolved with --swift-lock before generating SDK-linked Xcode output. Biner never resolves packages.";

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum State {
    Planned,
    SwiftLockMissing,
    Generated,
    Unchanged,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Planned => "planned; use --generate --execute to run trusted local XcodeGen.",
            Self::SwiftLockMissing => BLOCKED_LOCK,
            Self::Generated => "generated; verified structure only, not compiled or run.",
            Self::Unchanged => "existing verified scaffold output was not changed.",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    schema_version: u8,
    input_sha256: String,
    xcodegen_version: String,
    files: BTreeMap<String, String>,
}

pub(super) struct Generation<'a> {
    root: &'a Path,
    pub name: String,
    basis: String,
}

pub(super) struct Tool {
    executable: PathBuf,
    version: String,
}

fn invalid() -> Failed {
    Failed::new(
        "xcodegen_output_invalid",
        "XcodeGen output did not match the exact application, test targets, shared scheme, build settings, source references or package pins. No generated project was installed.",
    )
}

fn base_command(profile: &str, stage: Option<&Path>) -> Command {
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.args(["-p", profile]);
    if let Some(stage) = stage {
        let mut param = std::ffi::OsString::from("WORK=");
        param.push(stage);
        cmd.arg("-D").arg(param);
    }
    cmd.env_clear()
        .current_dir(process::EMPTY)
        .env("PATH", process::SYSTEM_PATH)
        .env("LC_ALL", "C")
        .env("HOME", process::EMPTY);
    cmd
}

impl Tool {
    pub fn resolve(root: &Path, d: Deadline) -> Outcome<Self> {
        let _phase = crate::profile::phase("scaffold.xcodegen_preflight");
        let mut tools = Tools::new(Some(root));
        let executable = trusted_tool(&mut tools, "xcodegen", "xcodegen_unavailable")?.to_owned();
        if !mach_o(&executable) {
            return Err(Failed::blocked(
                "xcodegen_unavailable",
                "Use a trusted native XcodeGen binary, not a wrapper or script.",
            ));
        }
        let mut cmd = base_command(
            "(version 1)(allow default)(deny network*)(deny file-write*)",
            None,
        );
        cmd.arg(&executable).arg("--version");
        let out = operation::capture(cmd, d.capped(Duration::from_secs(5)), 1024)?;
        let version = std::str::from_utf8(&out.stdout).ok()
            .and_then(|s| s.trim().strip_prefix("Version: "))
            .filter(|v| out.status.success() && !out.truncated && supported(v))
            .ok_or_else(|| Failed::blocked("xcodegen_version", "Use trusted XcodeGen 2.46 or a compatible later 2.x release. No tool will be installed."))?;
        Ok(Self {
            executable,
            version: version.into(),
        })
    }
}

// Foundation ignores TMPDIR when creating item replacement directories.
// Resolve the OS-owned choice, never a caller-provided sandbox extension.
fn foundation_temp(d: Deadline) -> Outcome<PathBuf> {
    let mut cmd = Command::new("/usr/bin/getconf");
    cmd.env_clear()
        .current_dir(process::EMPTY)
        .arg("DARWIN_USER_TEMP_DIR");
    let out = operation::capture(cmd, d.capped(Duration::from_secs(5)), 4096)?;
    let path = std::str::from_utf8(&out.stdout)
        .ok()
        .filter(|_| out.status.success() && !out.truncated)
        .map(|p| Path::new(p.trim_end()))
        .filter(|p| p.is_absolute() && p.ends_with("T"))
        .ok_or_else(unsafe_path)?
        .canonicalize()?;
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || !path.starts_with("/private/var/folders")
    {
        return Err(unsafe_path());
    }
    Ok(path)
}

fn mach_o(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok()
        && matches!(
            u32::from_be_bytes(magic),
            0xfeedfacf | 0xcffaedfe | 0xcafebabe | 0xcafebabf
        )
}

fn supported(s: &str) -> bool {
    s.split('.').count() == 3
        && config::version(s)
            .is_some_and(|v| v.first() == Some(&2) && v.get(1).is_some_and(|&minor| minor >= 46))
}

impl<'a> Generation<'a> {
    pub fn new(root: &'a Path, name: String, basis: String) -> Self {
        Self { root, name, basis }
    }

    pub fn preflight(
        &self,
        sdk: &sdk::Spec,
        requested: bool,
        state: &mut Option<State>,
        deadline: Deadline,
    ) -> Outcome<bool> {
        let bundle = self.root.join(&self.name);
        match bundle.symlink_metadata() {
            Ok(_) => {
                operation::owned_path(self.root, &bundle, true).map_err(|_| unsafe_path())?;
                let path = bundle.join(RECEIPT);
                operation::owned_path(&bundle, &path, false).map_err(|_| conflict())?;
                let receipt: Receipt =
                    serde_json::from_str(&config::read(&path)?).map_err(|_| conflict())?;
                if receipt.schema_version != 1
                    || receipt.input_sha256 != self.basis
                    || !supported(&receipt.xcodegen_version)
                    || files(&bundle, deadline)? != receipt.files
                    || !receipt.files.contains_key("project.pbxproj")
                {
                    return Err(conflict());
                }
                *state = Some(State::Unchanged);
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if requested {
                    *state = Some(if sdk.packages().next().is_some() && sdk.lock.is_none() {
                        State::SwiftLockMissing
                    } else {
                        State::Planned
                    });
                }
                Ok(false)
            }
            Err(_) => Err(unsafe_path()),
        }
    }

    pub fn generate(
        &self,
        tool: Tool,
        tree: &Tree,
        args: &Args,
        sdk: &sdk::Spec,
        deadline: Deadline,
    ) -> Outcome {
        let _phase = crate::profile::phase("scaffold.xcodegen_generate");
        let stage = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(self.root.parent().ok_or_else(unsafe_path)?)?;
        let base = stage.path();
        // Never expose project-local specs, config overrides, scripts or includes to the generator.
        for (rel, text) in &tree.0 {
            deadline.left()?;
            if rel == "project.yml"
                || ["Config", "Sources", "Tests", "UITests"]
                    .contains(&rel.split('/').next().unwrap_or_default())
            {
                init::create(&base.join(rel), text.as_deref())?;
            }
        }
        let mut temp = std::ffi::OsString::from("TEMP=");
        temp.push(foundation_temp(deadline)?);
        let mut cmd = base_command(
            r##"(version 1)(allow default)(deny network*)
            (deny file-write* (require-all
              (require-not (subpath (param "WORK")))
              (require-not (require-all (subpath (param "TEMP"))
                (regex #"/T/([A-F0-9]+-[A-F0-9]+-[A-F0-9]+-[A-F0-9]+-[A-F0-9]+-[0-9]+-[A-F0-9]+(/|$)|TemporaryItems/NSIRD_xcodegen_)")))
              (require-not (literal "/dev/null"))))"##,
            Some(base),
        );
        cmd.arg("-D")
            .arg(temp)
            .env("USER", "biner")
            .current_dir(base)
            .arg(&tool.executable)
            .args(["generate", "--no-env", "--quiet", "--spec", "project.yml"])
            .arg("--project-root")
            .arg(base)
            .arg("--project")
            .arg(base);
        let output = operation::capture(cmd, deadline.capped(Duration::from_secs(25)), 64 * 1024)?;
        if !output.status.success() || output.truncated {
            return Err(Failed::new(
                "xcodegen_failed",
                "The trusted generator did not complete successfully in private offline staging. Check the compatible XcodeGen version and literal scaffold inputs.",
            ));
        }
        drop(_phase);
        let _phase = crate::profile::phase("scaffold.xcodegen_verify");
        let bundle = base.join(&self.name);
        operation::owned_path(base, &bundle, true).map_err(|_| invalid())?;
        verify_project(base, &bundle, tree, args, sdk, deadline).ok_or_else(invalid)?;
        if let Some(lock) = &sdk.lock {
            // SwiftPM consumes the approved exact bytes; XcodeGen does not resolve dependencies.
            let path = bundle.join(sdk::LOCK_PATH);
            let mut parent = bundle.clone();
            for part in ["project.xcworkspace", "xcshareddata", "swiftpm"] {
                parent.push(part);
                match parent.symlink_metadata() {
                    Ok(_) => {
                        operation::owned_path(&bundle, &parent, true).map_err(|_| invalid())?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => init::create(&parent, None)?,
                    Err(_) => return Err(invalid()),
                }
            }
            init::create(&path, Some(lock))?;
        }
        let expected = Receipt {
            schema_version: 1,
            input_sha256: self.basis.clone(),
            xcodegen_version: tool.version,
            files: files(&bundle, deadline)?,
        };
        let bytes = serde_json::to_string(&expected).map_err(|_| invalid())?;
        init::create(&bundle.join(RECEIPT), Some(&bytes))?;
        deadline.left()?;
        init::safe_dir(self.root)?;
        publish(&bundle, &self.root.join(&self.name))?;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn publish(from: &Path, to: &Path) -> Outcome {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes()).map_err(|_| unsafe_path())?;
    let to = CString::new(to.as_os_str().as_bytes()).map_err(|_| unsafe_path())?;
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::AlreadyExists {
        Err(conflict())
    } else {
        Err(e.into())
    }
}

#[cfg(not(target_os = "macos"))]
fn publish(_: &Path, _: &Path) -> Outcome {
    Err(Failed::blocked(
        "xcodegen_unavailable",
        "XcodeGen generation requires macOS with atomic no-clobber publication.",
    ))
}

fn files(root: &Path, d: Deadline) -> Outcome<BTreeMap<String, String>> {
    fn walk(
        root: &Path,
        dir: &Path,
        depth: u8,
        count: &mut u16,
        found: &mut BTreeMap<String, String>,
        d: Deadline,
    ) -> Outcome {
        if depth > 8 {
            return Err(invalid());
        }
        for entry in fs::read_dir(dir)? {
            d.left()?;
            *count += 1;
            if *count > 128 {
                return Err(invalid());
            }
            let entry = entry?;
            let path = entry.path();
            let name = path
                .strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(invalid)?;
            if name == RECEIPT {
                continue;
            }
            if entry.file_type()?.is_dir() {
                operation::owned_path(root, &path, true)?;
                found.insert(format!("{name}/"), String::new());
                walk(root, &path, depth + 1, count, found, d)?;
            } else {
                let bytes = crate::providers::cloudflare::read(root, &path, 4 * 1024 * 1024)?;
                found.insert(name.into(), plan::hash(&bytes));
            }
        }
        Ok(())
    }
    let mut found = BTreeMap::new();
    walk(root, root, 0, &mut 0, &mut found, d)?;
    Ok(found)
}

fn document<T: serde::de::DeserializeOwned>(path: &Path, d: Deadline) -> Option<T> {
    let mut cmd = Command::new("/usr/bin/plutil");
    cmd.env_clear()
        .current_dir(process::EMPTY)
        .args(["-convert", "json", "-o", "-", "--"])
        .arg(path);
    let out = operation::capture(cmd, d.capped(Duration::from_secs(5)), 4 * 1024 * 1024).ok()?;
    (out.status.success() && !out.truncated)
        .then(|| serde_json::from_slice(&out.stdout).ok())
        .flatten()
}

fn verify_project(
    base: &Path,
    bundle: &Path,
    tree: &Tree,
    args: &Args,
    sdk: &sdk::Spec,
    d: Deadline,
) -> Option<()> {
    let name = args.identity.name.as_deref()?;
    let id = args.identity.bundle_id.as_deref()?;
    let minimum = config::version(&args.deployment_target)?;
    let pbx = bundle.join("project.pbxproj");
    operation::owned_path(bundle, &pbx, false).ok()?;
    let project: Value = document(&pbx, d)?;
    let objects = project["objects"].as_object()?;
    let get = |key: &Value| objects.get(key.as_str()?);
    let root = get(&project["rootObject"])?;
    let project_configs = configs(objects, root)?;
    let targets = root["targets"].as_array()?;
    if sdk.packages().next().is_some() {
        for cfg in project_configs.values() {
            if resolve(objects, &cfg["baseConfigurationReference"], base)?
                != base.join("Config/Version.xcconfig")
            {
                return None;
            }
        }
    }
    if root["isa"] != "PBXProject" || targets.len() != 3 {
        return None;
    }
    let mut references = BTreeMap::new();
    for (target, kind, namespace, folder) in [
        (name.into(), "application", id.into(), "Sources"),
        (
            format!("{name}Tests"),
            "bundle.unit-test",
            format!("{id}.tests"),
            "Tests",
        ),
        (
            format!("{name}UITests"),
            "bundle.ui-testing",
            format!("{id}.uitests"),
            "UITests",
        ),
    ] {
        let (reference, target_obj) = targets.iter().find_map(|r| {
            let t = get(r)?;
            (t["name"] == target).then_some((r.as_str()?, t))
        })?;
        if target_obj["isa"] != "PBXNativeTarget"
            || target_obj["productType"] != format!("com.apple.product-type.{kind}")
        {
            return None;
        }
        let config = configs(objects, target_obj)?;
        for scope in ["Debug", "Release"] {
            let entry = config[scope];
            let s = &entry["buildSettings"];
            let p = &project_configs[scope]["buildSettings"];
            let setting = |key: &str| s[key].as_str().or_else(|| p[key].as_str());
            if setting("PRODUCT_BUNDLE_IDENTIFIER") != Some(namespace.as_str())
                || setting("IPHONEOS_DEPLOYMENT_TARGET")
                    .and_then(config::version)
                    .as_ref()
                    != Some(&minimum)
                || setting("SDKROOT") != Some("iphoneos")
            {
                return None;
            }
            if kind == "application" {
                if resolve(objects, &entry["baseConfigurationReference"], base)?
                    != base.join(format!("Config/{scope}.xcconfig"))
                    || setting("MARKETING_VERSION").is_some()
                    || setting("CURRENT_PROJECT_VERSION").is_some()
                    || setting("CODE_SIGN_ENTITLEMENTS")
                        != sdk
                            .cloudkit_container
                            .as_ref()
                            .map(|_| format!("Config/App.{scope}.entitlements"))
                            .as_deref()
                    || sdk.packages().next().is_some()
                        && setting("INFOPLIST_FILE") != Some("Config/AppInfo.plist")
                {
                    return None;
                }
            } else if kind == "bundle.unit-test" {
                if setting("TEST_HOST")
                    != Some(format!("$(BUILT_PRODUCTS_DIR)/{name}.app/{name}").as_str())
                {
                    return None;
                }
            } else if setting("TEST_TARGET_NAME") != Some(name) {
                return None;
            }
        }
        let prefix = format!("{folder}/");
        let expected: BTreeSet<_> = tree
            .0
            .keys()
            .filter(|f| f.starts_with(&prefix) && f.ends_with(".swift"))
            .map(|f| base.join(f))
            .collect();
        let mut linked = BTreeSet::new();
        for phase in target_obj["buildPhases"].as_array()? {
            let phase = get(phase)?;
            match phase["isa"].as_str()? {
                "PBXSourcesBuildPhase" => {
                    for item in phase["files"].as_array()? {
                        let file = get(item)?;
                        if !linked.insert(resolve(objects, &file["fileRef"], base)?) {
                            return None;
                        }
                    }
                }
                "PBXFrameworksBuildPhase" | "PBXResourcesBuildPhase" => (),
                _ => return None,
            }
        }
        if linked != expected {
            return None;
        }
        if kind == "application" {
            verify_packages(objects, root, target_obj, sdk)?;
        } else {
            let deps = target_obj["dependencies"].as_array()?;
            let [dep] = deps.as_slice() else {
                return None;
            };
            if get(&get(dep)?["target"])?["name"] != name {
                return None;
            }
        }
        references.insert(target, reference);
    }
    let scheme_dir = bundle.join("xcshareddata/xcschemes");
    let path = scheme_dir.join(format!("{name}.xcscheme"));
    if fs::read_dir(&scheme_dir).ok()?.count() != 1 {
        return None;
    }
    operation::owned_path(bundle, &path, false).ok()?;
    let scheme: Scheme = quick_xml::de::from_str(&config::read(&path).ok()?).ok()?;
    let app = references[name];
    let expected = [
        references[&format!("{name}Tests")],
        references[&format!("{name}UITests")],
    ];
    let container = format!("container:{}", bundle.file_name()?.to_str()?);
    let correct = |reference: &Reference| reference.container == container;
    (scheme.run.config == "Debug"
        && scheme.run.runnable.reference.id == app
        && correct(&scheme.run.runnable.reference)
        && scheme.archive.config == "Release"
        && scheme.test.config == "Debug"
        && scheme.test.testables.rows.len() == 2
        && expected.iter().all(|id| {
            scheme.test.testables.rows.iter().any(|row| {
                row.skipped == "NO" && row.reference.id == *id && correct(&row.reference)
            })
        })
        && scheme.build.entries.rows.iter().any(|entry| {
            entry.archive == "YES" && entry.reference.id == app && correct(&entry.reference)
        }))
    .then_some(())
}

fn resolve(objects: &Map<String, Value>, reference: &Value, base: &Path) -> Option<PathBuf> {
    let f = objects.get(reference.as_str()?)?;
    let path = Path::new(f["path"].as_str()?);
    if f["isa"] != "PBXFileReference"
        || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    match f["sourceTree"].as_str()? {
        "SOURCE_ROOT" => Some(base.join(path)),
        "<group>" => config::pbx_group(objects, reference, path, base, 0),
        _ => None,
    }
}

fn configs<'a>(
    objects: &'a Map<String, Value>,
    entry: &Value,
) -> Option<BTreeMap<&'a str, &'a Value>> {
    let list = objects.get(entry["buildConfigurationList"].as_str()?)?["buildConfigurations"]
        .as_array()?;
    let [a, b] = list.as_slice() else {
        return None;
    };
    let mut configs = BTreeMap::new();
    for key in [a, b] {
        let config = objects.get(key.as_str()?)?;
        if config["isa"] != "XCBuildConfiguration"
            || configs.insert(config["name"].as_str()?, config).is_some()
        {
            return None;
        }
    }
    (configs.contains_key("Debug") && configs.contains_key("Release")).then_some(configs)
}

fn verify_packages(
    objects: &Map<String, Value>,
    root: &Value,
    app: &Value,
    sdk: &sdk::Spec,
) -> Option<()> {
    let get = |key: &Value| objects.get(key.as_str()?);
    let pins = root["packageReferences"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let products = app["packageProductDependencies"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let count = sdk.packages().count();
    if pins.len() != count || products.len() != count {
        return None;
    }
    for package in sdk.packages() {
        let pin = pins.iter().find(|key| {
            get(key).is_some_and(|p| {
                p["isa"] == "XCRemoteSwiftPackageReference"
                    && p["repositoryURL"] == package.url
                    && p["requirement"]["kind"] == "exactVersion"
                    && p["requirement"]["version"] == package.version
            })
        })?;
        let product = products.iter().find(|key| {
            get(key).is_some_and(|p| {
                p["isa"] == "XCSwiftPackageProductDependency"
                    && p["productName"] == package.product
                    && p["package"] == *pin
            })
        })?;
        if !app["buildPhases"]
            .as_array()?
            .iter()
            .filter_map(get)
            .any(|p| {
                p["isa"] == "PBXFrameworksBuildPhase"
                    && p["files"].as_array().is_some_and(|files| {
                        files
                            .iter()
                            .filter_map(get)
                            .any(|f| f["productRef"] == *product)
                    })
            })
        {
            return None;
        }
    }
    Some(())
}

#[derive(Deserialize)]
struct Scheme {
    #[serde(rename = "BuildAction")]
    build: Build,
    #[serde(rename = "LaunchAction")]
    run: Run,
    #[serde(rename = "ArchiveAction")]
    archive: Configuration,
    #[serde(rename = "TestAction")]
    test: Test,
}
#[derive(Deserialize)]
struct Configuration {
    #[serde(rename = "@buildConfiguration")]
    config: String,
}
#[derive(Deserialize)]
struct Build {
    #[serde(rename = "BuildActionEntries")]
    entries: Entries,
}
#[derive(Deserialize)]
struct Entries {
    #[serde(rename = "BuildActionEntry")]
    rows: Vec<Entry>,
}
#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "@buildForArchiving")]
    archive: String,
    #[serde(rename = "BuildableReference")]
    reference: Reference,
}
#[derive(Deserialize)]
struct Run {
    #[serde(rename = "@buildConfiguration")]
    config: String,
    #[serde(rename = "BuildableProductRunnable")]
    runnable: Runnable,
}
#[derive(Deserialize)]
struct Runnable {
    #[serde(rename = "BuildableReference")]
    reference: Reference,
}
#[derive(Deserialize)]
struct Test {
    #[serde(rename = "@buildConfiguration")]
    config: String,
    #[serde(rename = "Testables")]
    testables: Testables,
}
#[derive(Deserialize)]
struct Testables {
    #[serde(rename = "TestableReference")]
    rows: Vec<Testable>,
}
#[derive(Deserialize)]
struct Testable {
    #[serde(rename = "@skipped")]
    skipped: String,
    #[serde(rename = "BuildableReference")]
    reference: Reference,
}
#[derive(Deserialize)]
struct Reference {
    #[serde(rename = "@BlueprintIdentifier")]
    id: String,
    #[serde(rename = "@ReferencedContainer")]
    container: String,
}
