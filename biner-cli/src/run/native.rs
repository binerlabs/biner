use crate::{
    config::{self, BundleKind},
    operation::{self, Failed, Outcome},
    runtime::Runtime,
};
use quick_xml::{Reader, events::Event};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

type Objects = Map<String, Value>;

pub(crate) struct ClosedProject {
    // Only exact, unshared Swift sources of test bundles with no dependents.
    test_sources: BTreeMap<PathBuf, String>,
}

fn unsupported() -> Failed {
    Failed::blocked(
        "development_graph_unsupported",
        "The selected inputs do not fit the supported local Swift project graph; use a normal Xcode build or full test suite.",
    )
}

impl ClosedProject {
    pub fn read(rt: &Runtime<'_>) -> Outcome<Self> {
        let _phase = crate::profile::phase("development_native_graph");
        if !matches!(rt.selected.kind, BundleKind::Project)
            || rt.selected.bundle != rt.selected.app_project
            || rt.selected.app_project.parent() != Some(&rt.root)
        {
            return Err(unsupported());
        }
        let file = rt.selected.bundle.join("project.pbxproj");
        let data = rt.host.plist(&file).ok_or_else(unsupported)?;
        let bundle_name = rt
            .selected
            .bundle
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(unsupported)?;
        let scheme = bounded_text(&rt.selected.scheme_file).ok_or_else(unsupported)?;
        if !scheme_closed(&scheme, bundle_name) {
            return Err(unsupported());
        }
        // A direct project still uses this implicit workspace. Never prove a
        // reuse if another workspace graph or a user-private scheme can win.
        let workspace = rt.selected.bundle.join("project.xcworkspace");
        match bounded_text(&workspace.join("contents.xcworkspacedata")) {
            Some(text) if !workspace_closed(&text) => return Err(unsupported()),
            None if workspace.exists() => return Err(unsupported()),
            _ => (),
        }
        for base in [&rt.selected.bundle, &workspace] {
            let users = base.join("xcuserdata");
            match fs::read_dir(users) {
                Ok(entries) => {
                    for entry in entries {
                        let dir = entry?.path().join("xcschemes");
                        match fs::read_dir(dir) {
                            Ok(mut files) => {
                                if files.any(|file| {
                                    file.is_err()
                                        || file.is_ok_and(|e| {
                                            e.path()
                                                .extension()
                                                .is_some_and(|ext| ext == "xcscheme")
                                        })
                                }) {
                                    return Err(unsupported());
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                            Err(e) => return Err(e.into()),
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        Self::from_pbx(&rt.root, &data).ok_or_else(unsupported)
    }

    pub fn test_owner(&self, path: &Path) -> Option<&str> {
        self.test_sources.get(path).map(String::as_str)
    }

    fn from_pbx(root: &Path, data: &Value) -> Option<Self> {
        let objects = data["objects"].as_object()?;
        let project = object(objects, &data["rootObject"])?;
        if project["isa"] != "PBXProject"
            || present(project, "projectReferences")
            || present(project, "packageReferences")
            || nonempty(project, "projectDirPath")
            || nonempty(project, "projectRoot")
        {
            return None;
        }
        let mut sources = BTreeMap::<PathBuf, Option<String>>::new();
        let mut source_inodes = BTreeMap::new();
        let mut target_names = BTreeSet::new();
        let mut depended_on = BTreeSet::new();
        let mut build_configs = BTreeSet::new();
        build_configs.insert(project["buildConfigurationList"].as_str()?);
        let targets = project["targets"].as_array()?;
        for target_id in targets {
            let target = object(objects, target_id)?;
            if target["isa"] != "PBXNativeTarget"
                || present(target, "fileSystemSynchronizedGroups")
                || present(target, "packageProductDependencies")
                || present(target, "buildRules")
            {
                return None;
            }
            let name = target["name"].as_str()?;
            if !target_names.insert(name) {
                return None;
            }
            let is_test = match target["productType"].as_str()? {
                "com.apple.product-type.bundle.unit-test"
                | "com.apple.product-type.bundle.ui-testing" => true,
                "com.apple.product-type.application"
                | "com.apple.product-type.framework"
                | "com.apple.product-type.library.static" => false,
                _ => return None,
            };
            build_configs.insert(target["buildConfigurationList"].as_str()?);
            for dependency_id in array(target, "dependencies")? {
                let dep = object(objects, dependency_id)?;
                let dest = dep.get("target")?.as_str()?;
                if dep["isa"] != "PBXTargetDependency" || !targets.iter().any(|id| id == dest) {
                    return None;
                }
                depended_on.insert(object(objects, &dep["target"])?["name"].as_str()?);
            }
            for phase_id in array(target, "buildPhases")? {
                let phase = object(objects, phase_id)?;
                let kind = phase["isa"].as_str()?;
                if !matches!(
                    kind,
                    "PBXSourcesBuildPhase" | "PBXResourcesBuildPhase" | "PBXFrameworksBuildPhase"
                ) || present(phase, "alwaysOutOfDate")
                {
                    return None;
                }
                for id in phase["files"].as_array()? {
                    let build_file = object(objects, id)?;
                    if build_file["isa"] != "PBXBuildFile"
                        || present(build_file, "settings")
                        || present(build_file, "productRef")
                    {
                        return None;
                    }
                    let ref_id = &build_file["fileRef"];
                    let reference = object(objects, ref_id)?;
                    let loc = reference_path(root, objects, ref_id, reference)?;
                    match (kind, loc) {
                        ("PBXSourcesBuildPhase", Location::Local(path))
                            if extension(&path) == Some("swift") =>
                        {
                            let info = operation::owned_path(root, &path, false).ok()?;
                            let relative = path.strip_prefix(root).ok()?.to_owned();
                            let observed = source_inodes
                                .entry((info.dev(), info.ino()))
                                .or_insert_with(|| relative.clone());
                            if observed != &relative {
                                return None;
                            }
                            let owner = is_test.then(|| name.to_owned());
                            sources
                                .entry(relative)
                                .and_modify(|current| {
                                    if *current != owner {
                                        *current = None;
                                    }
                                })
                                .or_insert(owner);
                        }
                        ("PBXResourcesBuildPhase", Location::Local(path)) if resource(&path) => {
                            if extension(&path) == Some("xcassets") {
                                check_asset_catalog(root, &path, 0)?;
                            }
                        }
                        ("PBXResourcesBuildPhase", Location::Group)
                            if reference["isa"] == "PBXVariantGroup" =>
                        {
                            for child in reference["children"].as_array()? {
                                match reference_path(root, objects, child, object(objects, child)?)?
                                {
                                    Location::Local(path) if resource(&path) && !path.is_dir() => {}
                                    _ => return None,
                                }
                            }
                        }
                        ("PBXFrameworksBuildPhase", Location::Sdk) => (),
                        ("PBXFrameworksBuildPhase", Location::Built)
                            if matches!(
                                extension(Path::new(reference["path"].as_str()?)),
                                Some("framework" | "a")
                            ) => {}
                        _ => return None,
                    }
                }
            }
        }
        for (id, value) in objects {
            match value["isa"].as_str()? {
                "PBXProject"
                | "PBXNativeTarget"
                | "PBXTargetDependency"
                | "PBXSourcesBuildPhase"
                | "PBXResourcesBuildPhase"
                | "PBXFrameworksBuildPhase"
                | "PBXBuildFile"
                | "XCBuildConfiguration"
                | "XCConfigurationList" => (),
                "PBXGroup" | "PBXVariantGroup" | "PBXFileReference" => {
                    reference_path(root, objects, &Value::String(id.clone()), value)?;
                }
                "PBXContainerItemProxy" if value["containerPortal"] == data["rootObject"] => (),
                _ => return None,
            }
        }
        for id in build_configs {
            let list = object(objects, &Value::String(id.to_owned()))?;
            let mut debug = 0;
            for config_id in list["buildConfigurations"].as_array()? {
                let config = object(objects, config_id)?;
                if config["name"] != "Debug" {
                    continue;
                }
                debug += 1;
                if config.as_object()?.keys().any(|key| {
                    !matches!(
                        key.as_str(),
                        "isa" | "name" | "buildSettings" | "baseConfigurationReference"
                    )
                }) {
                    return None;
                }
                for (key, value) in config["buildSettings"].as_object()? {
                    setting(root, root, key, value)?;
                }
                if let Some(id) = config.get("baseConfigurationReference") {
                    let Location::Local(path) =
                        reference_path(root, objects, id, object(objects, id)?)?
                    else {
                        return None;
                    };
                    xcconfig(root, &path, &mut BTreeSet::new(), &mut 128)?;
                }
            }
            if debug != 1 {
                return None;
            }
        }
        Some(Self {
            test_sources: sources
                .into_iter()
                .filter_map(|(path, name)| {
                    let name = name.filter(|name| !depended_on.contains(name.as_str()))?;
                    Some((path, name))
                })
                .collect(),
        })
    }
}

fn object<'a>(objects: &'a Objects, id: &Value) -> Option<&'a Value> {
    objects.get(id.as_str()?)
}

fn present(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(|v| match v {
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
        _ => true,
    })
}

fn nonempty(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(|v| v != "")
}

fn array<'a>(value: &'a Value, key: &str) -> Option<&'a [Value]> {
    match value.get(key) {
        Some(value) => Some(value.as_array()?.as_slice()),
        None => Some(&[]),
    }
}

fn extension(path: &Path) -> Option<&str> {
    path.extension()?.to_str()
}

fn local(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|p| {
        matches!(p, Component::Normal(name) if name.to_str().is_some_and(|s| {
            s != ".git" && !s.contains(['$', '~', '\\', '\n', '\r', '*', '?']) && !s.chars().any(char::is_control)
        }))
    })
}

fn resource(path: &Path) -> bool {
    match extension(path) {
        Some("xcassets") => path.is_dir(),
        Some(
            "plist" | "strings" | "stringsdict" | "xcstrings" | "json" | "txt" | "md" | "png"
            | "jpg" | "jpeg" | "heic" | "pdf" | "mp3" | "m4a" | "wav" | "mp4" | "ttf" | "otf"
            | "privacy" | "xcprivacy" | "storekit",
        ) => path.is_file(),
        _ => false,
    }
}

fn check_asset_catalog(root: &Path, dir: &Path, depth: usize) -> Option<()> {
    if depth > 24 {
        return None;
    }
    for entry in fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.symlink_metadata().ok()?.is_dir() {
            check_asset_catalog(root, &path, depth + 1)?;
        } else if path.file_name()?.to_str()? == "Contents.json" {
            let value: Value = serde_json::from_str(&bounded_text(&path)?).ok()?;
            check_asset_refs(root, dir, &value)?;
        }
    }
    Some(())
}

fn check_asset_refs(root: &Path, dir: &Path, value: &Value) -> Option<()> {
    match value {
        Value::Array(items) => {
            for item in items {
                check_asset_refs(root, dir, item)?;
            }
        }
        Value::Object(map) => {
            for (key, value) in map {
                if key.eq_ignore_ascii_case("filename") {
                    let name = value.as_str()?;
                    if !super::super::single_component(name)
                        || !local(Path::new(name))
                        || operation::owned_path(root, &dir.join(name), false).is_err()
                    {
                        return None;
                    }
                } else {
                    check_asset_refs(root, dir, value)?;
                }
            }
        }
        _ => (),
    }
    Some(())
}

enum Location {
    Local(PathBuf),
    Sdk,
    Built,
    Group,
}

fn reference_path(root: &Path, objects: &Objects, id: &Value, node: &Value) -> Option<Location> {
    let kind = node["isa"].as_str()?;
    let path = node.get("path").map(Value::as_str).unwrap_or(Some(""))?;
    let path = Path::new(path);
    if !path.as_os_str().is_empty() && !local(path) {
        return None;
    }
    let tree = node["sourceTree"].as_str()?;
    match kind {
        "PBXGroup" | "PBXVariantGroup" if matches!(tree, "<group>" | "SOURCE_ROOT") => {
            return Some(Location::Group);
        }
        "PBXFileReference" if !path.as_os_str().is_empty() => (),
        _ => return None,
    }
    match tree {
        "SOURCE_ROOT" => Some(Location::Local(root.join(path))),
        "<group>" => config::pbx_group(objects, id, path, root, 0).and_then(|p| {
            // This also rejects ignored or dynamically referenced ancestors.
            local(p.strip_prefix(root).ok()?).then_some(Location::Local(p))
        }),
        "SDKROOT"
            if (path.starts_with("System/Library/Frameworks")
                && extension(path) == Some("framework"))
                || (path.starts_with("usr/lib") && extension(path) == Some("tbd")) =>
        {
            Some(Location::Sdk)
        }
        "BUILT_PRODUCTS_DIR"
            if path.components().count() == 1
                && matches!(extension(path), Some("app" | "xctest" | "framework" | "a")) =>
        {
            Some(Location::Built)
        }
        _ => None,
    }
}

fn bounded_text(path: &Path) -> Option<String> {
    if path.symlink_metadata().ok()?.len() > 2 * 1024 * 1024 {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn scheme_closed(text: &str, bundle: &str) -> bool {
    let container = format!("container:{bundle}");
    xml_closed(
        text,
        |name, key, val| match (name, key) {
            (b"BuildableReference", b"ReferencedContainer") => val == container,
            _ => true,
        },
        &[
            b"ExecutionAction",
            b"PreActions",
            b"PostActions",
            b"PathRunnable",
        ],
    )
}

fn workspace_closed(text: &str) -> bool {
    xml_closed(
        text,
        |name, key, value| {
            (name != b"FileRef" && name != b"Group" || key != b"location") || value == "self:"
        },
        &[],
    )
}

fn xml_closed(
    text: &str,
    attribute: impl Fn(&[u8], &[u8], &str) -> bool,
    forbidden: &[&[u8]],
) -> bool {
    let mut reader = Reader::from_str(text);
    loop {
        match reader.read_event() {
            Ok(Event::Start(tag) | Event::Empty(tag)) => {
                if forbidden.contains(&tag.name().as_ref())
                    || !tag.attributes().all(|attr| {
                        attr.ok().is_some_and(|attr| {
                            attr.decode_and_unescape_value(reader.decoder())
                                .is_ok_and(|value| {
                                    attribute(tag.name().as_ref(), attr.key.as_ref(), &value)
                                })
                        })
                    })
                {
                    return false;
                }
            }
            Ok(Event::Eof) => return true,
            Ok(Event::DocType(_)) | Err(_) => return false,
            _ => (),
        }
    }
}

fn xcconfig(
    root: &Path,
    path: &Path,
    visited: &mut BTreeSet<PathBuf>,
    remaining: &mut usize,
) -> Option<()> {
    *remaining = remaining.checked_sub(1)?;
    if extension(path) != Some("xcconfig")
        || !visited.insert(path.to_owned())
        || operation::owned_path(root, path, false).is_err()
    {
        return None;
    }
    for line in bounded_text(path)?.lines() {
        let line = line.split_once("//").map_or(line, |(line, _)| line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(include) = line
            .strip_prefix("#include")
            .and_then(|v| v.trim().strip_prefix('"'))
            .and_then(|v| v.strip_suffix('"'))
        {
            let include = Path::new(include);
            if !local(include) {
                return None;
            }
            xcconfig(root, &path.parent()?.join(include), visited, remaining)?;
        } else {
            let (key, value) = line.split_once('=')?;
            // Conditional keys with '=' and continuations intentionally fail closed.
            setting(
                root,
                root,
                key.trim(),
                &Value::String(value.trim().trim_matches('"').to_owned()),
            )?;
        }
    }
    visited.remove(path);
    Some(())
}

fn setting(root: &Path, base: &Path, key: &str, value: &Value) -> Option<()> {
    if let Some(list) = value.as_array() {
        if !matches!(
            key,
            "SUPPORTED_PLATFORMS"
                | "LD_RUNPATH_SEARCH_PATHS"
                | "SWIFT_ACTIVE_COMPILATION_CONDITIONS"
                | "TARGETED_DEVICE_FAMILY"
        ) {
            return None;
        }
        for item in list {
            setting(root, base, key, item)?;
        }
        return Some(());
    }
    let text = match value {
        Value::String(text) => text.as_str(),
        Value::Bool(v) => {
            if *v {
                "YES"
            } else {
                "NO"
            }
        }
        Value::Number(n) => {
            return setting(root, base, key, &Value::String(n.to_string()));
        }
        _ => return None,
    };
    let literal =
        |s: &str| !s.contains(['$', '`', '\\', '\r', '\n']) && !s.chars().any(char::is_control);
    let path_input = || {
        let rel = text
            .strip_prefix("$(SRCROOT)/")
            .or_else(|| text.strip_prefix("$(PROJECT_DIR)/"))
            .unwrap_or(text);
        let rel = Path::new(rel);
        local(rel) && operation::owned_path(root, &base.join(rel), false).is_ok()
    };
    let valid = match key {
        "INFOPLIST_FILE" | "CODE_SIGN_ENTITLEMENTS" => path_input(),
        "SDKROOT" => matches!(text, "iphoneos" | "iphonesimulator"),
        "SUPPORTED_PLATFORMS" => {
            !text.is_empty()
                && text
                    .split_whitespace()
                    .all(|p| matches!(p, "iphoneos" | "iphonesimulator"))
        }
        "LD_RUNPATH_SEARCH_PATHS" => text.split_whitespace().all(|p| {
            matches!(
                p,
                "$(inherited)"
                    | "@executable_path/Frameworks"
                    | "@loader_path/Frameworks"
                    | "@executable_path/../../Frameworks"
            )
        }),
        "TEST_HOST" => text
            .strip_prefix("$(BUILT_PRODUCTS_DIR)/")
            .and_then(|tail| tail.split_once('/'))
            .is_some_and(|(app, exe)| {
                app.ends_with(".app")
                    && local(Path::new(app))
                    && local(Path::new(exe))
                    && !exe.contains('/')
            }),
        "PRODUCT_NAME" | "PRODUCT_MODULE_NAME" => {
            (literal(text) && local(Path::new(text)) && !text.contains('/'))
                || matches!(
                    text,
                    "$(TARGET_NAME)"
                        | "$(TARGET_NAME:c99extidentifier)"
                        | "$(PRODUCT_NAME:c99extidentifier)"
                )
        }
        "SWIFT_ACTIVE_COMPILATION_CONDITIONS" => text.split_whitespace().all(|word| {
            word == "$(inherited)" || word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        }),
        "BUNDLE_LOADER" => text == "$(TEST_HOST)",
        "ALWAYS_SEARCH_USER_PATHS" => text == "NO",
        "TEST_TARGET_NAME"
        | "IPHONEOS_DEPLOYMENT_TARGET"
        | "PRODUCT_BUNDLE_IDENTIFIER"
        | "TARGETED_DEVICE_FAMILY"
        | "SWIFT_VERSION"
        | "SWIFT_OPTIMIZATION_LEVEL"
        | "SWIFT_COMPILATION_MODE"
        | "SWIFT_STRICT_CONCURRENCY"
        | "SWIFT_DEFAULT_ACTOR_ISOLATION"
        | "ENABLE_TESTABILITY"
        | "GENERATE_INFOPLIST_FILE"
        | "ENABLE_PREVIEWS"
        | "CLANG_ENABLE_MODULES"
        | "CLANG_ENABLE_OBJC_ARC"
        | "CLANG_ENABLE_OBJC_WEAK"
        | "GCC_C_LANGUAGE_STANDARD"
        | "GCC_OPTIMIZATION_LEVEL"
        | "DEBUG_INFORMATION_FORMAT"
        | "MTL_ENABLE_DEBUG_INFO"
        | "MTL_FAST_MATH"
        | "COPY_PHASE_STRIP"
        | "ENABLE_NS_ASSERTIONS"
        | "DEAD_CODE_STRIPPING"
        | "ENABLE_USER_SCRIPT_SANDBOXING"
        | "ONLY_ACTIVE_ARCH"
        | "ENABLE_MODULE_VERIFIER"
        | "DEVELOPMENT_TEAM"
        | "CODE_SIGN_STYLE"
        | "CODE_SIGN_IDENTITY"
        | "CODE_SIGNING_ALLOWED"
        | "CODE_SIGNING_REQUIRED"
        | "MARKETING_VERSION"
        | "CURRENT_PROJECT_VERSION"
        | "VERSIONING_SYSTEM"
        | "LOCALIZATION_PREFERS_STRING_CATALOGS"
        | "SWIFT_EMIT_LOC_STRINGS"
        | "STRING_CATALOG_GENERATE_SYMBOLS"
        | "ASSETCATALOG_COMPILER_APPICON_NAME"
        | "ASSETCATALOG_COMPILER_GLOBAL_ACCENT_COLOR_NAME"
        | "ASSETCATALOG_COMPILER_GENERATE_SWIFT_ASSET_SYMBOL_EXTENSIONS" => literal(text),
        // Diagnostic and generated Info.plist settings do not locate code or compiler tools.
        _ if key.starts_with("CLANG_WARN_")
            || key.starts_with("GCC_WARN_")
            || key.starts_with("INFOPLIST_KEY_") =>
        {
            literal(text)
        }
        _ => false,
    };
    valid.then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn swift_test_mapping_excludes_shared_sources_and_targets_with_dependents() {
        let root = tempfile::tempdir().unwrap();
        for source in ["App.swift", "UnitA.swift", "UnitB.swift"] {
            fs::write(root.path().join(source), "let fixture = 1").unwrap();
        }
        let mut data = json!({
            "rootObject": "P", "objects": {
                "P": {"isa":"PBXProject","targets":["A","B","C"],"buildConfigurationList":"L"},
                "A": {"isa":"PBXNativeTarget","name":"App","productType":"com.apple.product-type.application","buildConfigurationList":"L","buildPhases":["AP"]},
                "B": {"isa":"PBXNativeTarget","name":"UnitA","productType":"com.apple.product-type.bundle.unit-test","buildConfigurationList":"L","buildPhases":["BP"]},
                "C": {"isa":"PBXNativeTarget","name":"UnitB","productType":"com.apple.product-type.bundle.unit-test","buildConfigurationList":"L","buildPhases":["CP"]},
                "AP": {"isa":"PBXSourcesBuildPhase","files":["AF"]},
                "BP": {"isa":"PBXSourcesBuildPhase","files":["BF"]},
                "CP": {"isa":"PBXSourcesBuildPhase","files":["CF"]},
                "AF": {"isa":"PBXBuildFile","fileRef":"AR"},
                "BF": {"isa":"PBXBuildFile","fileRef":"BR"},
                "CF": {"isa":"PBXBuildFile","fileRef":"CR"},
                "AR": {"isa":"PBXFileReference","sourceTree":"SOURCE_ROOT","path":"App.swift"},
                "BR": {"isa":"PBXFileReference","sourceTree":"SOURCE_ROOT","path":"UnitA.swift"},
                "CR": {"isa":"PBXFileReference","sourceTree":"SOURCE_ROOT","path":"UnitB.swift"},
                "L": {"isa":"XCConfigurationList","buildConfigurations":["D"]},
                "D": {"isa":"XCBuildConfiguration","name":"Debug","buildSettings":{}}
            }
        });
        let graph = ClosedProject::from_pbx(root.path(), &data).unwrap();
        assert_eq!(graph.test_owner(Path::new("App.swift")), None);
        assert_eq!(graph.test_owner(Path::new("UnitA.swift")), Some("UnitA"));
        assert_eq!(graph.test_owner(Path::new("UnitB.swift")), Some("UnitB"));

        data["objects"]["AP"]["files"] = json!(["AF", "BF"]);
        data["objects"]["A"]["dependencies"] = json!(["DEP"]);
        data["objects"]["DEP"] = json!({"isa":"PBXTargetDependency","target":"C"});
        let graph = ClosedProject::from_pbx(root.path(), &data).unwrap();
        assert_eq!(graph.test_owner(Path::new("UnitA.swift")), None);
        assert_eq!(graph.test_owner(Path::new("UnitB.swift")), None);

        data["objects"]["AP"]["isa"] = json!("PBXShellScriptBuildPhase");
        assert!(ClosedProject::from_pbx(root.path(), &data).is_none());
    }

    #[test]
    fn rejects_scripts_macros_external_settings_and_external_workspaces() {
        let root = Path::new("/fixture");
        assert!(
            setting(
                root,
                root,
                "OTHER_SWIFT_FLAGS",
                &json!("-load-plugin-executable /tmp/plugin")
            )
            .is_none()
        );
        assert!(setting(root, root, "LIBRARY_SEARCH_PATHS", &json!("$(EXTERNAL)")).is_none());
        assert!(
            setting(
                root,
                root,
                "INFOPLIST_FILE",
                &json!("$(SRCROOT)/../App.plist")
            )
            .is_none()
        );
        assert!(!scheme_closed(
            "<Scheme><BuildAction><PreActions><ExecutionAction/></PreActions></BuildAction></Scheme>",
            "App.xcodeproj"
        ));
        assert!(!scheme_closed(
            "<Scheme><BuildableReference ReferencedContainer=\"container:../Other.xcodeproj\"/></Scheme>",
            "App.xcodeproj"
        ));
        assert!(!workspace_closed(
            "<Workspace><FileRef location=\"group:Other.xcodeproj\"/></Workspace>"
        ));
        assert!(workspace_closed(
            "<Workspace><FileRef location=\"self:\"/></Workspace>"
        ));
    }
}
