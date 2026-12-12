use super::*;
use crate::{
    build::BuildHost,
    operation::{Failed, Outcome, owned_path},
};
use serde_json::Map;
use serde_yaml_ng::Value as Yaml;

#[path = "release_selection_configs.rs"]
mod configs;
#[path = "release_selection_paths.rs"]
mod paths;
use configs::{Configurations, Generator, SettingsMap, VERSION_KEYS, setting};
pub(super) use paths::{check_bundle_inputs, check_schemes, check_workspace, owned_reference};

pub(crate) enum PackageRequirement {
    ExactVersion(String),
    Revision(String),
    Unsupported,
}

pub(crate) struct ReleasePackage {
    pub location: String,
    pub requirement: PackageRequirement,
}

pub(crate) struct ReleaseInputs {
    pub bundle: PathBuf,
    pub app_project: PathBuf,
    pub source_root: Option<PathBuf>,
    pub scheme_file: PathBuf,
    pub scheme: String,
    pub target: String,
    pub configuration: String,
    pub bundle_id: Option<String>,
    pub project_settings: Map<String, Value>,
    pub target_settings: Map<String, Value>,
    pub project_base_config: Option<PathBuf>,
    pub target_base_config: Option<PathBuf>,
    pub release_settings: SettingsMap,
    pub generator_release_settings: SettingsMap,
    pub release_settings_complete: bool,
    pub release_config_files: Vec<PathBuf>,
    pub plist_file: Option<PathBuf>,
    pub generator_file: Option<PathBuf>,
    pub sources: Option<Vec<PathBuf>>,
    pub resources: Option<Vec<PathBuf>>,
    pub packages: Option<Vec<ReleasePackage>>,
    pub version_file: Option<PathBuf>,
    pub source_version: Option<String>,
    pub source_build: Option<String>,
    pub generated_version: Option<String>,
    pub generated_build: Option<String>,
    pub generator_version: Option<String>,
    pub generator_build: Option<String>,
    pub automation_version: Option<String>,
    pub automation_build: Option<String>,
    pub version_writable: bool,
    pub issues: Vec<&'static str>,
}

pub(crate) fn release_inputs(p: &AutomationProject, host: &BuildHost) -> Outcome<ReleaseInputs> {
    let root = &p.root;
    if !root.symlink_metadata().is_ok_and(|metadata| {
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0
    }) {
        return Err(invalid_declaration());
    }
    let context: Context = load(root, "PROJECT_CONTEXT.yaml")?
        .map(|value| serde_yaml_ng::from_value(value).map_err(|_| invalid_declaration()))
        .transpose()?
        .unwrap_or_default();
    let generator = load(root, "project.yml")?.map(Generator::new).transpose()?;
    let declaration = generator
        .as_ref()
        .map(Generator::selection)
        .unwrap_or_default();
    let mut plist = |path: &Path| host.plist(path);
    let native = native_selection(
        root,
        p.explicit_bundle.as_deref(),
        &p.app,
        &declaration,
        NativeAction::StaticArchive,
        &mut plist,
    )
    .map_err(|advice| {
        if advice == GENERATED_MISSING || advice == bundle_message(BundleError::Missing) {
            Failed::blocked("release_project_missing", advice)
        } else if advice == ARCHIVE_CONFIGURATION_MISMATCH {
            Failed::new("release_archive_configuration_mismatch", advice)
        } else {
            Failed::new("release_selection_invalid", advice)
        }
    })?;
    resolve(
        root,
        &p.app,
        &context,
        &p.spec.release,
        generator.as_ref(),
        native,
        plist,
    )
}

fn load(root: &Path, name: &str) -> Outcome<Option<Yaml>> {
    let path = root.join(name);
    match owned_path(root, &path, false) {
        Ok(_) => read(&path)
            .ok()
            .and_then(|text| serde_yaml_ng::from_str::<Yaml>(&text).ok())
            .filter(Yaml::is_mapping)
            .map(Some)
            .ok_or_else(invalid_declaration),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(invalid_declaration()),
    }
}

fn invalid_declaration() -> Failed {
    Failed::new(
        "release_declarations_invalid",
        "Use owned, readable native project and context declarations within the app root.",
    )
}

fn resolve(
    root: &Path,
    app: &App,
    context: &Context,
    automation: &crate::plan::Release,
    generator: Option<&Generator>,
    native: NativeSelection,
    mut plist: impl FnMut(&Path) -> Option<Value>,
) -> Outcome<ReleaseInputs> {
    let pbx = &native.pbx;
    let project = pbx.root().ok_or_else(invalid_declaration)?;
    let target = pbx
        .target(&native.target_id)
        .ok_or_else(invalid_declaration)?;
    let objects = pbx.data["objects"]
        .as_object()
        .ok_or_else(invalid_declaration)?;
    let source_root = paths::source_root(root, &native.app_project, project);
    let mut reader = configs::Reader::new(root);
    let release = Configurations::load(
        &mut reader,
        source_root.as_deref(),
        pbx,
        project,
        target,
        "Release",
    );
    let debug = Configurations::load(
        &mut reader,
        source_root.as_deref(),
        pbx,
        project,
        target,
        "Debug",
    );
    let gen_release =
        generator.map(|declaration| declaration.configuration(root, &native.app_target, "Release"));
    let gen_debug =
        generator.map(|declaration| declaration.configuration(root, &native.app_target, "Debug"));
    let archive_matches = generator
        .is_none_or(|declaration| declaration.archive_matches(&native.scheme, &native.app_target));

    let release_plist = resolve_plist(root, source_root.as_deref(), &release.effective, &mut plist);
    let debug_plist = resolve_plist(root, source_root.as_deref(), &debug.effective, &mut plist);
    let release_pair = release.version_source();
    let debug_pair = debug.version_source();
    let generated_version = version_setting(&release.effective, VERSION_KEYS[0]);
    let generated_build = version_setting(&release.effective, VERSION_KEYS[1]);
    let generator_version = gen_release
        .as_ref()
        .and_then(|declaration| version_setting(&declaration.settings, VERSION_KEYS[0]));
    let generator_build = gen_release
        .as_ref()
        .and_then(|declaration| version_setting(&declaration.settings, VERSION_KEYS[1]));
    let generated_values = [generated_version.as_deref(), generated_build.as_deref()];
    let automation_values = [
        automation.version.as_deref(),
        automation.build_number.as_deref(),
    ];
    let generator_values = [generator_version.as_deref(), generator_build.as_deref()];
    let generated_plist_values = [
        release_plist.version.as_deref(),
        release_plist.build.as_deref(),
    ];
    let mut issues = Vec::new();
    if !release.complete {
        issues.push("release_settings_unverified");
    }
    if !archive_matches {
        issues.push("release_scheme_conflict");
    }
    let generator_matches = gen_release
        .as_ref()
        .is_none_or(|declaration| declaration.matches(&release, &release_plist));
    if !generator_matches {
        issues.push("release_generator_unverified");
    }
    let bundle = resolve_bundle(
        app,
        context,
        &release,
        gen_release
            .as_ref()
            .map(|declaration| &declaration.settings),
        &release_plist,
    );
    if bundle.is_none() {
        issues.push("release_bundle_unverified");
    }
    let ios = release_is_ios(app, context, &release.effective);
    if !ios {
        issues.push("release_platform_unverified");
    }
    if !release_plist.verified {
        issues.push("release_info_plist_unverified");
    }
    let version_conflict = generated_values
        .into_iter()
        .zip(automation_values)
        .zip(generator_values)
        .zip(generated_plist_values)
        .any(|(((generated, declared), generator), plist)| {
            reconcile(
                [generated, declared, generator, plist]
                    .into_iter()
                    .flatten(),
            )
            .is_err()
        });
    if version_conflict {
        issues.push("release_version_conflict");
    } else if generated_values.contains(&None) || automation_values.contains(&None) {
        issues.push("release_version_unverified");
    }
    let shared = release_pair.is_some() && release_pair == debug_pair;
    if !shared {
        issues.push("version_shared_source_unverified");
    }
    let debug_verified = debug.complete
        && gen_debug
            .as_ref()
            .is_none_or(|declaration| declaration.matches(&debug, &debug_plist))
        && bundle.is_some()
        && resolve_bundle(
            app,
            context,
            &debug,
            gen_debug.as_ref().map(|declaration| &declaration.settings),
            &debug_plist,
        ) == bundle;
    if !debug_verified {
        issues.push("version_debug_unverified");
    }
    let unmasked = !release.ambiguous_versions
        && !debug.ambiguous_versions
        && gen_release
            .as_ref()
            .is_none_or(|declaration| !declaration.version_override)
        && gen_debug
            .as_ref()
            .is_none_or(|declaration| !declaration.version_override)
        && release_plist.version_variables
        && debug_plist.version_variables;
    if shared && !unmasked {
        issues.push("version_source_override");
    }
    let writable = shared
        && release.complete
        && debug_verified
        && generator_matches
        && archive_matches
        && ios
        && !version_conflict
        && !automation_values.contains(&None)
        && automation_values == generated_values
        && unmasked;
    if !writable {
        issues.push("version_source_not_writable");
    }

    let membership_base = source_root.as_deref().filter(|_| {
        release.complete
            && ["EXCLUDED_SOURCE_FILE_NAMES", "INCLUDED_SOURCE_FILE_NAMES"]
                .iter()
                .all(|key| {
                    release.effective.get(*key).is_none_or(|v| {
                        v.as_str().is_some_and(str::is_empty)
                            || v.as_array().is_some_and(Vec::is_empty)
                    })
                })
    });
    let sources = membership_base
        .and_then(|base| paths::membership(root, base, objects, target, "PBXSourcesBuildPhase"));
    let resources = membership_base
        .and_then(|base| paths::membership(root, base, objects, target, "PBXResourcesBuildPhase"));
    let packages = paths::packages(pbx, project, target);
    let release_config_files = release.files();
    let (version_file, source_version, source_build) = match release_pair {
        Some(pair) => (Some(pair.file), Some(pair.version), Some(pair.build)),
        None => (None, None, None),
    };
    Ok(ReleaseInputs {
        bundle: native.bundle,
        app_project: native.app_project,
        source_root,
        scheme_file: native.scheme_file,
        scheme: native.scheme,
        target: native.app_target,
        configuration: "Release".to_owned(),
        bundle_id: bundle,
        project_settings: release.project.raw.clone(),
        target_settings: release.target.raw.clone(),
        project_base_config: release.project.base,
        target_base_config: release.target.base,
        release_settings: release.effective,
        generator_release_settings: gen_release
            .map(|declaration| declaration.settings)
            .unwrap_or_default(),
        release_settings_complete: release.complete,
        release_config_files,
        plist_file: release_plist.file,
        generator_file: generator.map(|_| root.join("project.yml")),
        sources,
        resources,
        packages,
        version_file,
        source_version,
        source_build,
        generated_version,
        generated_build,
        generator_version,
        generator_build,
        automation_version: automation.version.clone(),
        automation_build: automation.build_number.clone(),
        version_writable: writable,
        issues,
    })
}

fn valid_version(value: &str) -> bool {
    crate::archive::valid_number(value) && version(value).is_some()
}

fn version_setting(settings: &SettingsMap, key: &str) -> Option<String> {
    let value = settings.get(key)?;
    let text = if let Some(value) = value.as_str() {
        value.to_owned()
    } else if value.is_number() {
        value.to_string()
    } else {
        return None;
    };
    valid_version(&text).then_some(text)
}

fn release_is_ios(app: &App, context: &Context, settings: &SettingsMap) -> bool {
    let sdk = settings.get("SDKROOT");
    let supports_device = match settings.get("SUPPORTED_PLATFORMS") {
        Some(Value::String(words)) => Some(platforms_include_device(words.split_whitespace())),
        Some(Value::Array(words)) => Some(
            words.iter().all(Value::is_string)
                && platforms_include_device(words.iter().filter_map(Value::as_str)),
        ),
        Some(_) => Some(false),
        None => None,
    };
    let declared = app.supported_platforms.clone().map(Words::set);
    let minima = [
        scalar_text(app.deployment_target.as_ref()),
        scalar_text(context.minimum_ios.as_ref()),
    ];
    let ios_sdk = matches!(sdk.and_then(Value::as_str), Some("iphoneos" | "iOS"));
    (ios_sdk || (sdk.is_none() && supports_device == Some(true)))
        && supports_device != Some(false)
        && declared
            .as_ref()
            .is_none_or(|p| p.contains("iphoneos") || p.contains("iOS"))
        && if minima.iter().any(Option::is_some) {
            let effective = settings
                .get("IPHONEOS_DEPLOYMENT_TARGET")
                .and_then(configs::deployment_value);
            effective.is_some() && minima.iter().flatten().all(|v| version(v) == effective)
        } else {
            true
        }
}

fn platforms_include_device<'a>(platforms: impl IntoIterator<Item = &'a str>) -> bool {
    let mut device = false;
    for platform in platforms {
        if expression(platform) {
            return false;
        }
        device |= platform == "iphoneos";
    }
    device
}

const PLIST_IDENTITY_KEYS: [&str; 3] = [
    "CFBundleShortVersionString",
    "CFBundleVersion",
    "CFBundleIdentifier",
];

#[derive(Default)]
struct PlistEvidence {
    file: Option<PathBuf>,
    explicit: Option<Value>,
    verified: bool,
    version_variables: bool,
    version: Option<String>,
    build: Option<String>,
    bundle: Option<String>,
}

fn resolve_plist(
    root: &Path,
    source_root: Option<&Path>,
    settings: &SettingsMap,
    plist: &mut impl FnMut(&Path) -> Option<Value>,
) -> PlistEvidence {
    let generated = match settings.get("GENERATE_INFOPLIST_FILE") {
        Some(Value::Bool(value)) => *value,
        Some(value) if value.as_str() == Some("YES") => true,
        Some(value) if value.as_str() == Some("NO") => false,
        None => false,
        Some(_) => return PlistEvidence::default(),
    };
    let mut evidence = PlistEvidence::default();
    if settings
        .get("INFOPLIST_PREPROCESS")
        .is_some_and(|value| value.as_str() != Some("NO") && value.as_bool() != Some(false))
        || settings
            .get("INFOPLIST_EXPAND_BUILD_SETTINGS")
            .is_some_and(|value| value.as_str() != Some("YES") && value.as_bool() != Some(true))
    {
        return evidence;
    }
    let explicit = match settings.get("INFOPLIST_FILE") {
        None => None,
        Some(value) if value.as_str() == Some("") => None,
        Some(value) => {
            let path = source_root.and_then(|base| {
                let declared = value.as_str()?;
                let tail = [
                    "$(SRCROOT)/",
                    "${SRCROOT}/",
                    "$(PROJECT_DIR)/",
                    "${PROJECT_DIR}/",
                ]
                .iter()
                .find_map(|&prefix| declared.strip_prefix(prefix))
                .unwrap_or(declared);
                paths::literal_file(root, base, tail)
            });
            let Some(path) = path else { return evidence };
            let data = plist(&path);
            evidence.file = Some(path);
            if !data.as_ref().is_some_and(Value::is_object) {
                return evidence;
            }
            data
        }
    };
    let verify = |key: &str, variable: &str| {
        let override_key = format!("INFOPLIST_KEY_{key}");
        let value = explicit.as_ref().and_then(|v| v.get(key));
        let setting = settings.get(&override_key);
        let follows = |value: &Value| {
            value.as_str().is_some_and(|s| {
                s.strip_prefix("$(").and_then(|s| s.strip_suffix(')')) == Some(variable)
                    || s.strip_prefix("${").and_then(|s| s.strip_suffix('}')) == Some(variable)
            })
        };
        if [value, setting]
            .into_iter()
            .flatten()
            .any(|value| !value.is_string())
        {
            return (false, None);
        }
        let inherited = value.is_none_or(follows)
            && setting.is_none_or(follows)
            && (generated || value.is_some());
        let literal = reconcile(
            [value, setting]
                .into_iter()
                .flatten()
                .filter(|v| !follows(v))
                .filter_map(Value::as_str),
        )
        .ok()
        .flatten()
        .map(str::to_owned);
        (inherited, literal)
    };
    let version = verify(PLIST_IDENTITY_KEYS[0], VERSION_KEYS[0]);
    let build = verify(PLIST_IDENTITY_KEYS[1], VERSION_KEYS[1]);
    let bundle = verify(PLIST_IDENTITY_KEYS[2], "PRODUCT_BUNDLE_IDENTIFIER");
    evidence.verified = (generated || explicit.is_some())
        && (version.0 || version.1.as_deref().is_some_and(valid_version))
        && (build.0 || build.1.as_deref().is_some_and(valid_version))
        && (bundle.0 || bundle.1.as_deref().is_some_and(bundle_id));
    evidence.version_variables = evidence.verified && version.0 && build.0;
    evidence.version = version.1.filter(|v| valid_version(v));
    evidence.build = build.1.filter(|v| valid_version(v));
    evidence.bundle = bundle.1;
    evidence.explicit = explicit;
    evidence
}

fn resolve_bundle(
    app: &App,
    context: &Context,
    configs: &Configurations,
    generator: Option<&SettingsMap>,
    plist: &PlistEvidence,
) -> Option<String> {
    let id = setting(&configs.effective, "PRODUCT_BUNDLE_IDENTIFIER").filter(|v| bundle_id(v))?;
    let declared = app.bundle_id.as_deref().or(context.bundle_id.as_deref())?;
    let yaml = generator.and_then(|settings| settings.get("PRODUCT_BUNDLE_IDENTIFIER"));
    if !configs.complete
        || declared != id
        || context
            .bundle_id
            .as_deref()
            .is_some_and(|value| value != id)
        || yaml.is_some_and(|value| value.as_str() != Some(id))
        || plist.bundle.as_deref().is_some_and(|value| value != id)
        || configs.bundle_conflicts(id)
    {
        return None;
    }
    Some(id.to_owned())
}

#[cfg(test)]
#[path = "release_selection_tests.rs"]
mod tests;
