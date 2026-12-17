use super::{Report, ResultFields as QaFields, cloud_entitlement, local_file};
use crate::{
    archive,
    build::BuildHost,
    config::{self, AutomationProject, ReleaseInputs, Service},
    deploy,
    operation::{Deadline, Failed, Outcome},
};
use scan::Files;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

mod packages;
pub(crate) use packages::pinned_remote;
mod scan;

const MAX_FINDINGS: usize = 1000;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Config {
    files: Vec<PathBuf>,
    privacy_manifests: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Severity {
    #[serde(rename = "warning")]
    Unavailable,
    Error,
}

#[derive(Serialize)]
struct Finding {
    severity: Severity,
    code: &'static str,
    path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    remediation: &'static str,
}

#[derive(Serialize)]
pub(super) struct ResultFields {
    coverage: BTreeMap<&'static str, &'static str>,
    findings: Vec<Finding>,
    findings_truncated: bool,
    inspected_files: usize,
}

const RELEASE: &str = "release_inputs";
const SECRETS: &str = "literal_secrets";
const PRIVACY: &str = "privacy_manifests";
const ENTITLEMENTS: &str = "release_entitlements";
const SWIFT: &str = "swift_package_lock";
const ASTRO: &str = "astro_package_lock";

struct Audit<'a> {
    root: &'a Path,
    fields: ResultFields,
}

impl<'a> Audit<'a> {
    fn new(root: &'a Path) -> Self {
        Self {
            root,
            fields: ResultFields {
                coverage: BTreeMap::from([
                    (RELEASE, "pass"),
                    (SECRETS, "pass"),
                    (PRIVACY, "pass"),
                    (ENTITLEMENTS, "pass"),
                    (SWIFT, "pass"),
                    (ASTRO, "pass"),
                    ("network_vulnerabilities", "not_performed"),
                ]),
                findings: Vec::new(),
                findings_truncated: false,
                inspected_files: 0,
            },
        }
    }

    fn issue(
        &mut self,
        check: &'static str,
        severity: Severity,
        code: &'static str,
        path: Option<&Path>,
        line: Option<usize>,
        remediation: &'static str,
    ) {
        let status = match severity {
            Severity::Error => "fail",
            Severity::Unavailable => "unavailable",
        };
        if self.fields.coverage.get(check) != Some(&"fail") {
            self.fields.coverage.insert(check, status);
        }
        if self.fields.findings.len() == MAX_FINDINGS {
            self.fields.findings_truncated = true;
        } else {
            let path = path.and_then(|p| scan::safe_relative(self.root, p));
            self.fields.findings.push(Finding {
                severity,
                code,
                line: path.as_ref().and(line),
                path,
                remediation,
            });
        }
    }

    fn error(
        &mut self,
        check: &'static str,
        code: &'static str,
        path: Option<&Path>,
        help: &'static str,
    ) {
        self.issue(check, Severity::Error, code, path, None, help);
    }

    fn unavailable(
        &mut self,
        check: &'static str,
        code: &'static str,
        path: Option<&Path>,
        help: &'static str,
    ) {
        self.issue(check, Severity::Unavailable, code, path, None, help);
    }

    fn not_applicable(&mut self, check: &'static str) {
        if self.fields.coverage.get(check) == Some(&"pass") {
            self.fields.coverage.insert(check, "not_applicable");
        }
    }

    fn finish(&mut self) -> Outcome {
        self.fields.findings.sort_unstable_by(|a, b| {
            (&a.path, a.line, a.code, a.severity).cmp(&(&b.path, b.line, b.code, b.severity))
        });
        self.fields.findings.dedup_by(|a, b| {
            (a.severity, a.code, &a.path, a.line) == (b.severity, b.code, &b.path, b.line)
        });
        if self.fields.coverage.values().any(|s| *s == "fail") {
            return Err(Failed::new(
                "qa_audit_failed",
                "Resolve the local production audit findings before relying on these inputs.",
            ));
        }
        if self.fields.findings_truncated
            || self.fields.coverage.values().any(|s| *s == "unavailable")
        {
            return Err(Failed::blocked(
                "qa_audit_unavailable",
                "Complete the missing or unverified local production checks.",
            ));
        }
        Ok(())
    }
}

pub(super) fn run(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    report: &mut Report<QaFields>,
) -> Outcome {
    let config = p.spec.qa.audit.as_ref().ok_or_else(|| {
        Failed::blocked(
            "qa_audit_missing",
            "Declare [qa.audit] in biner.automation.toml to opt into production checks.",
        )
    })?;
    let mut audit = Audit::new(&p.root);
    let mut files = Files::new(&p.root, host, d);
    let release = match d.left().and_then(|_| config::release_inputs(p, host)) {
        Ok(release) => Some(release),
        Err(e) => {
            if e.code == "release_archive_configuration_mismatch" {
                audit.error(
                    RELEASE,
                    e.code,
                    None,
                    "Use the shared scheme's Release configuration for archiving the app target.",
                );
            } else {
                audit.unavailable(
                    RELEASE,
                    "release_selection_unverified",
                    None,
                    "Select one generated iOS app with a matching shared Release Archive scheme.",
                );
            }
            None
        }
    };
    if let Some(r) = &release {
        inspect_release(p, r, &mut audit);
        let pbx = r.app_project.join("project.pbxproj");
        let workspace = r.bundle.join("contents.xcworkspacedata");
        for path in [
            Some(&pbx),
            Some(&r.scheme_file),
            r.generator_file.as_ref(),
            r.plist_file.as_ref(),
            r.project_base_config.as_ref(),
            r.target_base_config.as_ref(),
            (r.bundle.extension().is_some_and(|x| x == "xcworkspace")).then_some(&workspace),
        ]
        .into_iter()
        .flatten()
        .chain(&r.release_config_files)
        {
            if !files.scan(path, false, &mut audit) {
                audit.unavailable(RELEASE, "release_file_unverified", Some(path),
                    "Verify that the selected Release input is bounded, readable and owner-controlled.");
            }
        }
    }
    for name in [
        "biner.toml",
        "PROJECT_CONTEXT.yaml",
        "biner.automation.toml",
        "project.yml",
    ] {
        let path = p.root.join(name);
        if files.exists(&path, SECRETS, &mut audit) {
            files.scan(&path, false, &mut audit);
        }
    }
    for path in declared_paths(config.files.iter(), &p.root, false, &mut audit) {
        files.scan(&path, true, &mut audit);
    }
    if let Some(paths) = release.as_ref().and_then(|r| r.sources.as_ref()) {
        files.members(paths, false, &mut audit);
    } else {
        audit.unavailable(
            SECRETS,
            "app_sources_unverified",
            None,
            "Resolve the selected app target's source membership.",
        );
    }
    let resources = release.as_ref().and_then(|r| r.resources.as_ref());
    if let Some(paths) = resources {
        files.members(paths, true, &mut audit);
    } else {
        audit.unavailable(
            SECRETS,
            "app_resources_unverified",
            None,
            "Resolve the selected app target's resources.",
        );
        audit.unavailable(
            PRIVACY,
            "app_resources_unverified",
            None,
            "Resolve the selected app target's resources.",
        );
    }
    if !files.resources_complete {
        audit.unavailable(
            PRIVACY,
            "app_resources_unverified",
            None,
            "Complete the bounded inspection of the selected app target's resource paths.",
        );
    }
    privacy(config, &mut files, resources.is_some(), &mut audit);
    if let Some(r) = &release {
        entitlements(p, r, &mut files, &mut audit);
    } else {
        audit.unavailable(
            ENTITLEMENTS,
            "release_entitlements_unverified",
            None,
            "Resolve the selected app target's Release settings.",
        );
    }
    packages::swift(release.as_ref(), &mut files, &mut audit);
    astro(p, d, &mut files, &mut audit);
    if d.left().is_err() {
        audit.unavailable(
            RELEASE,
            "audit_deadline",
            None,
            "Allow more time to complete the bounded local checks.",
        );
    }
    audit.fields.inspected_files = files.inspected();
    let outcome = audit.finish();
    report.text.push(format!(
        "Production audit: {} local files inspected; {} findings{}.",
        audit.fields.inspected_files,
        audit.fields.findings.len(),
        if audit.fields.findings_truncated {
            " (truncated)"
        } else {
            ""
        },
    ));
    for row in audit.fields.findings.iter().take(20) {
        let location = row
            .path
            .as_deref()
            .map(|p| match row.line {
                Some(line) => format!(" {}:{line}", p.display()),
                None => format!(" {}", p.display()),
            })
            .unwrap_or_default();
        report
            .text
            .push(format!("  {}{}: {}", row.code, location, row.remediation));
    }
    report.text.push("Static checks only. No build, privacy completeness or network vulnerability checks were performed.".into());
    report.result.production_audit = Some(audit.fields);
    outcome
}

fn declared_paths<'a>(
    paths: impl Iterator<Item = &'a PathBuf>,
    root: &Path,
    manifests: bool,
    audit: &mut Audit<'_>,
) -> BTreeSet<PathBuf> {
    let mut result = BTreeSet::new();
    let check = if manifests { PRIVACY } else { SECRETS };
    let mut unique = BTreeSet::new();
    for path in paths {
        let full = root.join(path);
        let valid = scan::safe_relative(root, &full)
            .is_some_and(|tail| tail.as_os_str() == path.as_os_str())
            && (!manifests || path.extension().is_some_and(|x| x == "xcprivacy"));
        if !valid || !unique.insert(path.to_string_lossy().to_lowercase()) {
            audit.error(check, "invalid_audit_path", None,
                "Use distinct project-relative paths to allowed files; privacy manifests must end in .xcprivacy.");
        } else {
            result.insert(full);
        }
    }
    result
}

fn inspect_release(p: &AutomationProject, r: &ReleaseInputs, audit: &mut Audit<'_>) {
    let pbx = r.app_project.join("project.pbxproj");
    if r.configuration != "Release"
        || p.app.scheme.as_ref().is_some_and(|name| name != &r.scheme)
        || p.app
            .app_target
            .as_ref()
            .is_some_and(|name| name != &r.target)
    {
        audit.error(RELEASE, "release_target_mismatch", Some(&r.scheme_file),
            "Reconcile the selected app target and shared Release Archive scheme with the declared target and scheme.");
    }
    if let Some(actual) = &r.bundle_id {
        if p.app
            .bundle_id
            .as_ref()
            .is_some_and(|expected| expected != actual)
        {
            audit.error(
                RELEASE,
                "release_bundle_mismatch",
                Some(&pbx),
                "Reconcile the declared and generated Release bundle identifiers.",
            );
        }
    } else {
        audit.unavailable(
            RELEASE,
            "release_bundle_unverified",
            Some(&pbx),
            "Declare and verify the literal Release app bundle identifier.",
        );
    }
    let mut version_unverified = false;
    for (declared, generated, source, generator) in [
        (
            &r.automation_version,
            &r.generated_version,
            &r.source_version,
            &r.generator_version,
        ),
        (
            &r.automation_build,
            &r.generated_build,
            &r.source_build,
            &r.generator_build,
        ),
    ] {
        let all = [declared, generated, source, generator];
        let invalid = all
            .iter()
            .filter_map(|value| value.as_deref())
            .any(|s| !archive::valid_number(s));
        let mut known = all.into_iter().filter_map(Option::as_deref);
        let first = known.next();
        if invalid || known.any(|s| Some(s) != first) {
            audit.error(RELEASE, "release_version_mismatch", Some(&pbx), "Reconcile literal Release version and build values with [release] in biner.automation.toml.");
        } else if declared.is_none() || generated.is_none() {
            version_unverified = true;
        }
    }
    if version_unverified {
        audit.unavailable(
            RELEASE,
            "release_version_unverified",
            Some(&pbx),
            "Provide verifiable Release version and build settings and [release] declarations.",
        );
    }
    if !r.release_settings_complete {
        audit.unavailable(RELEASE, "release_settings_unverified", Some(&pbx), "Use owned local Release configuration files and verify any dynamic settings separately.");
    }
    for &issue in &r.issues {
        match issue {
            "release_scheme_conflict" => audit.error(RELEASE, issue, r.generator_file.as_deref(),
                "Reconcile the generator's Release Archive action with the selected shared scheme and app target."),
            "release_version_conflict" => audit.error(RELEASE, issue, Some(&pbx),
                "Reconcile Release settings, generated or explicit Info.plist values, and [release] declarations."),
            "release_generator_unverified" => audit.unavailable(RELEASE, issue, r.generator_file.as_deref(),
                "Reconcile owned Release generator declarations with the generated project."),
            "release_info_plist_unverified" => audit.unavailable(RELEASE, issue, r.plist_file.as_deref(),
                "Verify Release version, build and bundle references in the app's generated or explicit Info.plist."),
            "release_platform_unverified" => audit.unavailable(RELEASE, issue, Some(&pbx),
                "Verify that the selected Release app target archives for iOS devices."),
            _ => (),
        }
    }
    for key in SETTING_KEYS {
        let unresolved = r
            .project_settings
            .keys()
            .chain(r.target_settings.keys())
            .chain(r.release_settings.keys())
            .chain(r.generator_release_settings.keys())
            .any(|k| {
                k.strip_prefix(key)
                    .is_some_and(|part| part.starts_with('['))
            });
        if unresolved {
            audit.unavailable(RELEASE, "conditional_release_setting", Some(&pbx), "Verify conditional Release settings separately; this audit does not evaluate conditions.");
        }
        for (value, path) in [
            (r.release_settings.get(key), Some(pbx.as_path())),
            (
                r.generator_release_settings.get(key),
                r.generator_file.as_deref(),
            ),
        ] {
            if let Some(value) = value {
                let facts = setting_facts(key, value);
                for (applies, code, why) in [
                    (
                        facts.debug,
                        "release_debug_definition",
                        "Remove DEBUG and TEST definitions from the app's Release compilation settings.",
                    ),
                    (
                        facts.testability,
                        "release_testability",
                        "Disable testability for the app's Release configuration.",
                    ),
                    (
                        facts.unoptimized,
                        "release_unoptimized",
                        "Enable optimization for the app's Release configuration.",
                    ),
                ] {
                    if applies {
                        audit.error(RELEASE, code, path, why);
                    }
                }
                if facts.dynamic || facts.define_next || facts.forward_next {
                    audit.unavailable(RELEASE, "dynamic_release_setting", path, "Verify the effective Release settings separately; the audit does not expand build variables.");
                }
            }
        }
    }
}

const SETTING_KEYS: [&str; 9] = [
    "SWIFT_ACTIVE_COMPILATION_CONDITIONS",
    "GCC_PREPROCESSOR_DEFINITIONS",
    "GCC_PREPROCESSOR_DEFINITIONS_NOT_USED_IN_PRECOMPS",
    "OTHER_SWIFT_FLAGS",
    "OTHER_CFLAGS",
    "OTHER_CPLUSPLUSFLAGS",
    "ENABLE_TESTABILITY",
    "SWIFT_OPTIMIZATION_LEVEL",
    "GCC_OPTIMIZATION_LEVEL",
];

fn setting_facts(key: &str, value: &Value) -> SettingFacts {
    let mut facts = SettingFacts::default();
    match value {
        Value::String(s) => facts.add(key, s),
        Value::Array(values) => {
            for value in values {
                if let Some(value) = value.as_str() {
                    facts.add(key, value);
                } else {
                    facts.dynamic = true;
                }
            }
        }
        Value::Bool(value) if key == "ENABLE_TESTABILITY" => facts.testability = *value,
        Value::Number(value) if key == "ENABLE_TESTABILITY" => match value.as_u64() {
            Some(1) => facts.testability = true,
            Some(0) => (),
            _ => facts.dynamic = true,
        },
        Value::Number(value) if key == "GCC_OPTIMIZATION_LEVEL" => {
            facts.unoptimized = value.as_u64() == Some(0)
        }
        _ => facts.dynamic = true,
    }
    facts
}

#[derive(Default)]
struct SettingFacts {
    debug: bool,
    testability: bool,
    unoptimized: bool,
    dynamic: bool,
    define_next: bool,
    forward_next: bool,
}

impl SettingFacts {
    fn add(&mut self, key: &str, value: &str) {
        for word in value
            .split_ascii_whitespace()
            .map(|word| word.trim_matches(['\'', '"', '\\']))
        {
            if matches!(word, "$(inherited)" | "${inherited}") {
                continue;
            }
            let forwarded = std::mem::take(&mut self.forward_next);
            if key == "OTHER_SWIFT_FLAGS" && word == "-Xcc"
                || matches!(key, "OTHER_CFLAGS" | "OTHER_CPLUSPLUSFLAGS")
                    && matches!(word, "-Xpreprocessor" | "-Xclang")
            {
                self.forward_next = true;
                continue;
            }
            self.dynamic |= word.contains(['$', '`']);
            let is_definitions = matches!(
                key,
                "SWIFT_ACTIVE_COMPILATION_CONDITIONS"
                    | "GCC_PREPROCESSOR_DEFINITIONS"
                    | "GCC_PREPROCESSOR_DEFINITIONS_NOT_USED_IN_PRECOMPS"
            );
            if let Some(definition) = word
                .strip_prefix("-D")
                .filter(|d| !d.is_empty())
                .or_else(|| (is_definitions || self.define_next).then_some(word))
            {
                self.debug |= matches!(definition.split('=').next(), Some("DEBUG" | "TEST"));
            }
            self.define_next = word == "-D";
            self.testability |=
                key == "OTHER_SWIFT_FLAGS" && !forwarded && word == "-enable-testing";
            if key == "ENABLE_TESTABILITY" {
                if ["yes", "true", "1"]
                    .iter()
                    .any(|v| word.eq_ignore_ascii_case(v))
                {
                    self.testability = true;
                } else if !["no", "false", "0"]
                    .iter()
                    .any(|v| word.eq_ignore_ascii_case(v))
                {
                    self.dynamic = true;
                }
            }
            self.unoptimized |= match key {
                "SWIFT_OPTIMIZATION_LEVEL" => word == "-Onone",
                "GCC_OPTIMIZATION_LEVEL" => word == "0",
                "OTHER_SWIFT_FLAGS" => word == "-Onone" || word == "-O0",
                "OTHER_CFLAGS" | "OTHER_CPLUSPLUSFLAGS" => word == "-O0",
                _ => false,
            };
        }
    }
}

fn entitlements(
    p: &AutomationProject,
    r: &ReleaseInputs,
    files: &mut Files<'_>,
    audit: &mut Audit<'_>,
) {
    let key = "CODE_SIGN_ENTITLEMENTS";
    let other = r.generator_release_settings.get(key);
    let value = r.release_settings.get(key);
    let cloud_required = p.enabled(Service::CloudKit)
        || p.app.cloudkit_container_id.is_some()
        || p.spec.setup.enable_icloud
        || p.spec.setup.cloudkit_environment.is_some()
        || p.spec.setup.cloudkit_schema.is_some();
    if !r.release_settings_complete
        || r.project_settings
            .keys()
            .chain(r.target_settings.keys())
            .chain(r.release_settings.keys())
            .chain(r.generator_release_settings.keys())
            .any(|k| {
                k.strip_prefix(key)
                    .is_some_and(|part| part.starts_with('['))
            })
    {
        audit.unavailable(ENTITLEMENTS, "release_entitlements_unverified", None,
            "Verify the effective Release signing entitlements without dynamic or conditional paths.");
    }
    let path_from = |v: &Value| entitlement_path(&p.root, r.source_root.as_deref()?, v);
    let path = value.and_then(path_from);
    if other.is_some() && other != value {
        let other = other.and_then(path_from);
        match (&path, other) {
            (Some(path), Some(other)) if path != &other => audit.error(
                ENTITLEMENTS, "release_entitlements_mismatch", r.generator_file.as_deref(),
                "Reconcile the generator and generated Release entitlements selection.",
            ),
            (Some(_), Some(_)) => (),
            _ => audit.unavailable(ENTITLEMENTS, "release_entitlements_unverified", r.generator_file.as_deref(),
                "Reconcile the generator and generated Release entitlements selection without dynamic paths."),
        }
    }
    if value.is_none_or(|v| v.as_str() == Some("")) {
        if cloud_required && r.release_settings_complete {
            audit.unavailable(ENTITLEMENTS, "cloudkit_entitlements_missing", None,
                "Select Release signing entitlements containing the declared CloudKit container and production environment.");
        } else {
            audit.not_applicable(ENTITLEMENTS);
        }
        return;
    }
    let Some(path) = path.and_then(|rel| local_file(&p.root, &rel).ok()) else {
        audit.unavailable(
            ENTITLEMENTS,
            "release_entitlements_unverified",
            None,
            "Use an owned project-relative Release CODE_SIGN_ENTITLEMENTS path.",
        );
        return;
    };
    let Some(data) = files.plist(&path, ENTITLEMENTS, audit) else {
        return;
    };
    if ["get-task-allow", "com.apple.security.get-task-allow"]
        .iter()
        .any(|key| data.get(*key).is_some_and(|v| v.as_bool() != Some(false)))
    {
        audit.error(
            ENTITLEMENTS,
            "release_debug_entitlement",
            Some(&path),
            "Remove get-task-allow from Release signing entitlements or set it to false.",
        );
    }
    let services = data.get("com.apple.developer.icloud-services");
    let ids = data.get("com.apple.developer.icloud-container-identifiers");
    let environment = data.get("com.apple.developer.icloud-container-environment");
    if (cloud_required || services.is_some() || ids.is_some() || environment.is_some())
        && (p.disabled(Service::CloudKit)
            || cloud_entitlement(p, &data, false).ok() != Some(true)
            || !services.is_some_and(string_list)
            || !ids
                .and_then(Value::as_array)
                .is_some_and(|ids| ids.len() == 1)
            || environment.and_then(Value::as_str) != Some("Production"))
    {
        audit.error(ENTITLEMENTS, "release_cloudkit_entitlements", Some(&path), "Reconcile the Release CloudKit service, declared container and Production environment.");
    }
}

fn entitlement_path(root: &Path, base: &Path, value: &Value) -> Option<PathBuf> {
    let value = value.as_str()?;
    let tail = [
        "$(SRCROOT)/",
        "$(PROJECT_DIR)/",
        "${SRCROOT}/",
        "${PROJECT_DIR}/",
    ]
    .iter()
    .find_map(|&prefix| value.strip_prefix(prefix))
    .unwrap_or(value);
    if tail.is_empty() || Path::new(tail).is_absolute() || tail.contains(['$', '`']) {
        return None;
    }
    let full = base.join(tail);
    let rel = scan::safe_relative(root, &full)?;
    (full.as_os_str() == root.join(&rel).as_os_str()).then_some(rel)
}

fn privacy(config: &Config, files: &mut Files<'_>, resources_known: bool, audit: &mut Audit<'_>) {
    let declared = declared_paths(config.privacy_manifests.iter(), files.root, true, audit);
    let mut manifests = std::mem::take(&mut files.privacy_resources);
    for path in declared {
        if !manifests.contains(&path) && resources_known && files.resources_complete {
            audit.error(
                PRIVACY,
                "privacy_manifest_not_bundled",
                Some(&path),
                "Include this required privacy manifest in the selected app target's resources.",
            );
        }
        manifests.insert(path);
    }
    if manifests.is_empty() && resources_known && files.resources_complete {
        audit.not_applicable(PRIVACY);
    }
    for path in manifests {
        if let Some(data) = files.plist(&path, PRIVACY, audit)
            && !valid_privacy(&data)
        {
            audit.error(PRIVACY, "privacy_manifest_invalid", Some(&path), "Verify privacy manifest field types, domains, collected-data entries, and accessed API reason arrays.");
        }
    }
}

fn strings(value: &Value, valid: impl Fn(&str) -> bool, nonempty: bool) -> bool {
    value.as_array().is_some_and(|values| {
        let mut unique = BTreeSet::new();
        (!nonempty || !values.is_empty())
            && values
                .iter()
                .all(|v| v.as_str().is_some_and(|s| valid(s) && unique.insert(s)))
    })
}
fn string_list(value: &Value) -> bool {
    strings(value, |s| !s.trim().is_empty(), true)
}
fn privacy_token(value: Option<&Value>, prefix: &str) -> bool {
    value
        .and_then(Value::as_str)
        .and_then(|s| s.strip_prefix(prefix))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn valid_privacy(data: &Value) -> bool {
    data.is_object()
        && data.get("NSPrivacyTracking").is_none_or(Value::is_boolean)
        && data.get("NSPrivacyTrackingDomains").is_none_or(|domains| {
            strings(
                domains,
                |s| {
                    s.len() <= 253
                        && s.contains('.')
                        && s.split('.').all(|label| {
                            !label.is_empty()
                                && label.len() <= 63
                                && !label.starts_with('-')
                                && !label.ends_with('-')
                                && label
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        })
                },
                false,
            )
        })
        && data.get("NSPrivacyCollectedDataTypes").is_none_or(|rows| {
            rows.as_array().is_some_and(|rows| {
                let mut types = BTreeSet::new();
                rows.iter().all(|row| {
                    let kind = row.get("NSPrivacyCollectedDataType");
                    privacy_token(kind, "NSPrivacyCollectedDataType")
                        && types.insert(kind.and_then(Value::as_str))
                        && row
                            .get("NSPrivacyCollectedDataTypeLinked")
                            .is_some_and(Value::is_boolean)
                        && row
                            .get("NSPrivacyCollectedDataTypeTracking")
                            .is_some_and(Value::is_boolean)
                        && row
                            .get("NSPrivacyCollectedDataTypePurposes")
                            .is_some_and(|values| {
                                strings(
                                    values,
                                    |s| {
                                        s.strip_prefix("NSPrivacyCollectedDataTypePurpose")
                                            .is_some_and(|s| {
                                                !s.is_empty()
                                                    && s.bytes().all(|b| b.is_ascii_alphanumeric())
                                            })
                                    },
                                    true,
                                )
                            })
                })
            })
        })
        && data.get("NSPrivacyAccessedAPITypes").is_none_or(|rows| {
            rows.as_array().is_some_and(|rows| {
                let mut types = BTreeSet::new();
                rows.iter().all(|row| {
                    let kind = row.get("NSPrivacyAccessedAPIType");
                    privacy_token(kind, "NSPrivacyAccessedAPICategory")
                        && types.insert(kind.and_then(Value::as_str))
                        && row
                            .get("NSPrivacyAccessedAPITypeReasons")
                            .is_some_and(|values| {
                                strings(
                                    values,
                                    |s| {
                                        s.split_once('.').is_some_and(|(code, number)| {
                                            code.len() == 4
                                                && code.bytes().all(|b| {
                                                    b.is_ascii_digit() || b.is_ascii_uppercase()
                                                })
                                                && !number.is_empty()
                                                && number.bytes().all(|b| b.is_ascii_digit())
                                        })
                                    },
                                    true,
                                )
                            })
                })
            })
        })
}

fn astro(p: &AutomationProject, d: Deadline, files: &mut Files<'_>, audit: &mut Audit<'_>) {
    let Some(site) = &p.site else {
        if p.site_expected {
            audit.unavailable(
                ASTRO,
                "astro_site_unverified",
                None,
                "Reconcile one attached local Astro site before checking its npm lock.",
            );
        } else {
            audit.not_applicable(ASTRO);
        }
        return;
    };
    let manifest = site.join("package.json");
    let lock = site.join("package-lock.json");
    if !files.exists(&manifest, ASTRO, audit) || !files.exists(&lock, ASTRO, audit) {
        audit.unavailable(
            ASTRO,
            "astro_lock_missing",
            Some(&lock),
            "Provide package.json and a single npm v3 lock for the attached Astro site.",
        );
        return;
    }
    if let Err(e) = deploy::check_package_lock(site, d, |path| {
        let bytes = files.read(path, ASTRO, audit).ok_or_else(|| {
            Failed::blocked(
                "astro_lock_unverified",
                "The attached website's package inputs could not be inspected.",
            )
        })?;
        deploy::parse_package_json(&bytes)
    }) {
        let advice = "Reconcile the attached site's package.json, pinned Astro dependency, and single npm v3 lock.";
        if e.blocked || e.code == "timeout" {
            audit.unavailable(ASTRO, "astro_lock_unverified", Some(&lock), advice);
        } else {
            audit.error(ASTRO, "astro_lock_invalid", Some(&lock), advice);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn audit_does_not_initialize_cache_or_conventional_qa() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let app = root.join("app");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join("biner.toml"), "[integrations]\n").unwrap();
        std::fs::write(
            app.join("biner.automation.toml"),
            "schema_version=1\nscope='app'\n[qa.audit]\n",
        )
        .unwrap();
        let mut host = BuildHost::system().unwrap();
        host.home = home;
        host.cwd = app;
        let p = config::automation(None, &host).unwrap();
        let mut report = Report::new("qa");
        assert_eq!(
            run(
                &host,
                &p,
                Deadline(std::time::Instant::now() + std::time::Duration::from_secs(2)),
                &mut report
            )
            .unwrap_err()
            .code,
            "qa_audit_unavailable"
        );
        assert!(!host.home.join("Library").exists());
        assert!(!report.result.built);
    }

    #[test]
    fn release_settings_detect_active_flags_but_do_not_expand_variables() {
        for (key, value) in [
            (
                "GCC_PREPROCESSOR_DEFINITIONS",
                json!(["$(inherited)", "DEBUG=1"]),
            ),
            ("OTHER_SWIFT_FLAGS", json!(["-D", "TEST"])),
            ("OTHER_SWIFT_FLAGS", json!(["-Xcc", "-D", "-Xcc", "DEBUG"])),
            ("OTHER_CFLAGS", json!("-DDEBUG")),
            (
                "OTHER_CFLAGS",
                json!("-Xpreprocessor -D -Xpreprocessor TEST"),
            ),
        ] {
            assert!(setting_facts(key, &value).debug);
        }
        assert!(setting_facts("ENABLE_TESTABILITY", &json!(true)).testability);
        assert!(setting_facts("OTHER_SWIFT_FLAGS", &json!("-enable-testing")).testability);
        assert!(setting_facts("SWIFT_OPTIMIZATION_LEVEL", &json!("-Onone")).unoptimized);
        assert!(setting_facts("GCC_OPTIMIZATION_LEVEL", &json!(0)).unoptimized);
        let both = setting_facts("OTHER_SWIFT_FLAGS", &json!("-DDEBUG -Onone"));
        assert!(both.debug && both.unoptimized);
        assert!(setting_facts("OTHER_SWIFT_FLAGS", &json!("$(FLAGS) -DDEBUGGER")).dynamic);
        let production = setting_facts("OTHER_SWIFT_FLAGS", &json!("$(inherited) -DDEBUGGER -O"));
        assert!(!(production.dynamic || production.debug || production.unoptimized));
    }

    #[test]
    fn privacy_manifests_require_typed_entries_and_reason_arrays() {
        let good = json!({
            "NSPrivacyTracking": false,
            "NSPrivacyTrackingDomains": ["example.invalid"],
            "NSPrivacyCollectedDataTypes": [{
                "NSPrivacyCollectedDataType": "NSPrivacyCollectedDataTypeEmailAddress",
                "NSPrivacyCollectedDataTypeLinked": true,
                "NSPrivacyCollectedDataTypeTracking": false,
                "NSPrivacyCollectedDataTypePurposes": ["NSPrivacyCollectedDataTypePurposeAppFunctionality"]
            }],
            "NSPrivacyAccessedAPITypes": [{
                "NSPrivacyAccessedAPIType": "NSPrivacyAccessedAPICategoryUserDefaults",
                "NSPrivacyAccessedAPITypeReasons": ["CA92.1"]
            }]
        });
        assert!(valid_privacy(&good));
        let mut invalid = good.clone();
        invalid["NSPrivacyAccessedAPITypes"][0]["NSPrivacyAccessedAPITypeReasons"] = json!([]);
        assert!(!valid_privacy(&invalid));
        invalid = good.clone();
        invalid["NSPrivacyTrackingDomains"][0] = json!("https://example.invalid/private");
        assert!(!valid_privacy(&invalid));
        invalid = good;
        invalid["NSPrivacyCollectedDataTypes"][0]["NSPrivacyCollectedDataTypeTracking"] =
            json!("false");
        assert!(!valid_privacy(&invalid));
    }
}
