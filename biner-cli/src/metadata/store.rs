use super::{
    LocalError,
    input::{
        DOCUMENT_LIMIT, Fields, INFO_DIR, STANDARD_EULA, VERSION_DIR, app_info, check_locale,
        locale_files, localization, localization_paths, read, select_locales, version_copy,
    },
    local::entries,
    read_local, unique_json,
};
use crate::{
    config::{self, AutomationProject},
    operation::{Deadline, Failed, Outcome},
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

const POLICY: &str = "biner.automation.toml";

#[derive(Default)]
pub(crate) struct StoreAudit {
    pub configured: bool,
    pub files_expected: usize,
    pub files_read: usize,
    pub pairs_expected: usize,
    pub pairs_valid: usize,
    pub findings: Vec<StoreFinding>,
}

pub(crate) struct StoreFinding {
    pub path: PathBuf,
    pub line: Option<usize>,
    pub locale: Option<String>,
    pub code: &'static str,
    pub remediation: &'static str,
    pub unavailable: bool,
}

impl StoreAudit {
    fn issue(
        &mut self,
        path: impl AsRef<Path>,
        locale: Option<&str>,
        code: &'static str,
        remediation: &'static str,
        unavailable: bool,
    ) {
        self.findings.push(StoreFinding {
            path: path.as_ref().to_owned(),
            line: None,
            locale: locale.map(str::to_owned),
            code,
            remediation,
            unavailable,
        });
    }

    fn local_error(&mut self, path: &Path, locale: Option<&str>, error: LocalError) {
        let (code, remediation, unavailable) = match error {
            LocalError::Unsafe => (
                "storefront_unsafe_input",
                "Use an owned local storefront path without links.",
                false,
            ),
            LocalError::Missing => (
                "storefront_file_missing",
                "Provide the required locale JSON file.",
                true,
            ),
            LocalError::Limit => (
                "storefront_input_limit",
                "Keep local storefront files and directories within audit limits.",
                true,
            ),
            LocalError::Timeout => (
                "storefront_timeout",
                "Allow enough time to read required storefront inputs.",
                true,
            ),
            LocalError::Unavailable | LocalError::Changed => (
                "storefront_unreadable",
                "Make the required local storefront input readable and stable.",
                true,
            ),
        };
        self.issue(path, locale, code, remediation, unavailable);
    }

    fn filenames(&mut self, root: &Path, dir: &str, deadline: Deadline) -> BTreeSet<String> {
        match locale_files(root, dir, deadline) {
            Ok((locales, invalid)) => {
                self.configured |= invalid || !locales.is_empty();
                if invalid {
                    self.issue(
                        dir,
                        None,
                        "storefront_locale_invalid",
                        "Name each JSON using a canonical ASC locale, such as en-US or id.",
                        false,
                    );
                }
                locales
            }
            Err(error) => {
                self.configured = true;
                self.local_error(Path::new(dir), None, error);
                BTreeSet::new()
            }
        }
    }

    fn document(&mut self, root: &Path, path: &Path, locale: &str) -> Option<Fields> {
        let bytes = match read_local(root, path, DOCUMENT_LIMIT) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.local_error(path, Some(locale), error);
                return None;
            }
        };
        self.files_read += 1;
        let line = match unique_json(&bytes) {
            Ok(serde_json::Value::Object(fields)) => return Some(fields.into_iter().collect()),
            Ok(_) => None,
            Err(error) => Some(error.line()).filter(|line| *line != 0),
        };
        self.issue(
            path,
            Some(locale),
            "storefront_json_invalid",
            "Use one valid JSON object with no duplicate keys.",
            false,
        );
        self.findings.last_mut().unwrap().line = line;
        None
    }
}

#[derive(Default)]
struct VersionDirectories {
    versions: BTreeSet<String>,
    links: bool,
    invalid: bool,
}

fn version_directories(root: &Path, deadline: Deadline) -> Result<VersionDirectories, LocalError> {
    let mut result = VersionDirectories::default();
    for entry in entries(root, Path::new(VERSION_DIR), deadline)? {
        result.links |= entry.link;
        if entry.directory {
            match entry
                .name
                .into_string()
                .ok()
                .filter(|v| config::version(v).is_some())
            {
                Some(version) => {
                    result.versions.insert(version);
                }
                None => result.invalid = true,
            }
        }
    }
    Ok(result)
}

pub(crate) struct AsoText {
    pub name: String,
    pub subtitle: String,
    pub keywords: String,
    pub sources: [PathBuf; 2],
}

/// Read the same selected locale documents and apply the same text constraints
/// as metadata planning, without requiring screenshots or opening a provider.
pub(crate) fn aso_text(
    p: &AutomationProject,
    locale: &str,
    deadline: Deadline,
) -> Outcome<AsoText> {
    check_locale(locale)?;
    if !p.spec.metadata.locales.is_empty()
        && !p
            .spec
            .metadata
            .locales
            .iter()
            .any(|declared| declared == locale)
    {
        return Err(Failed::blocked(
            "aso_locale_undeclared",
            "Select an approved locale in metadata.locales.",
        ));
    }
    let missing_version = || {
        Failed::blocked(
            "aso_metadata_version",
            "Declare release.version or provide exactly one valid local metadata version directory.",
        )
    };
    let discovered;
    let version = if let Some(version) = p.spec.release.version.as_deref() {
        version
    } else {
        discovered = match version_directories(&p.root, deadline) {
            Ok(dirs) if !dirs.links && !dirs.invalid && dirs.versions.len() == 1 => dirs.versions,
            Err(LocalError::Timeout) => {
                deadline.left()?;
                return Err(missing_version());
            }
            _ => return Err(missing_version()),
        };
        discovered.first().unwrap()
    };
    let sources = localization_paths(version, locale);
    let load = |path: &Path| -> Outcome<Fields> {
        deadline.left()?;
        let bytes = read(&p.root, path, DOCUMENT_LIMIT)?;
        let serde_json::Value::Object(fields) = unique_json(&bytes)
            .map_err(|_| super::invalid("Use a metadata JSON object with no duplicate keys."))?
        else {
            return Err(super::invalid("Use a metadata JSON object."));
        };
        Ok(fields.into_iter().collect())
    };
    let mut info = load(&sources[0])?;
    let mut copy = load(&sources[1])?;
    localization(
        &info,
        &copy,
        p.spec.metadata.eula_url.as_deref().unwrap_or(STANDARD_EULA),
    )?;
    let take = |fields: &mut Fields, key| match fields.remove(key) {
        Some(serde_json::Value::String(value)) => value,
        _ => unreachable!("validated required text"),
    };
    Ok(AsoText {
        name: take(&mut info, "name"),
        subtitle: take(&mut info, "subtitle"),
        keywords: take(&mut copy, "keywords"),
        sources,
    })
}

pub(crate) fn audit_localizations(p: &AutomationProject, deadline: Deadline) -> StoreAudit {
    let declared = &p.spec.metadata.locales;
    let discover = declared.is_empty();
    let mut audit = StoreAudit {
        configured: !discover,
        ..Default::default()
    };
    let info = if discover {
        audit.filenames(&p.root, INFO_DIR, deadline)
    } else {
        BTreeSet::new()
    };
    let candidates = if p.spec.release.version.is_none() {
        match version_directories(&p.root, deadline) {
            Ok(dirs) => {
                audit.configured |= dirs.links || dirs.invalid || !dirs.versions.is_empty();
                if dirs.invalid {
                    audit.issue(
                        VERSION_DIR,
                        None,
                        "storefront_version_invalid",
                        "Use a numeric release version for each storefront version directory.",
                        false,
                    );
                }
                if dirs.links {
                    audit.local_error(Path::new(VERSION_DIR), None, LocalError::Unsafe);
                }
                dirs.versions
            }
            Err(LocalError::Missing) => BTreeSet::new(),
            Err(error) => {
                audit.configured = true;
                audit.local_error(Path::new(VERSION_DIR), None, error);
                BTreeSet::new()
            }
        }
    } else {
        BTreeSet::new()
    };
    let version = p
        .spec
        .release
        .version
        .as_deref()
        .or_else(|| (candidates.len() == 1).then(|| candidates.first().unwrap().as_str()));
    let versions = match (version, discover) {
        (Some(version), true) => {
            audit.filenames(&p.root, &format!("{VERSION_DIR}/{version}"), deadline)
        }
        _ => BTreeSet::new(),
    };
    if !audit.configured {
        return audit;
    }
    if version.is_none() {
        audit.issue(
            POLICY,
            None,
            "storefront_version_missing",
            "Declare release.version or provide a single local storefront version directory.",
            true,
        );
    }
    let mut locales = match select_locales(declared, &info, &versions) {
        Ok(locales) => locales,
        Err(_) => {
            audit.issue(
                POLICY,
                None,
                "storefront_locale_invalid",
                "Declare unique canonical ASC locales under metadata.locales.",
                false,
            );
            return audit;
        }
    };
    match p.app.primary_locale.as_deref() {
        None => audit.issue(
            "biner.toml",
            None,
            "storefront_primary_missing",
            "Declare app.primary_locale before auditing storefront localization.",
            true,
        ),
        Some(primary) if check_locale(primary).is_err() => audit.issue(
            "biner.toml",
            None,
            "storefront_primary_invalid",
            "Use a canonical ASC locale for app.primary_locale.",
            false,
        ),
        Some(primary) => {
            if locales.insert(primary.to_owned()) && !discover {
                audit.issue(
                    POLICY,
                    Some(primary),
                    "storefront_primary_omitted",
                    "Include app.primary_locale in metadata.locales.",
                    false,
                );
            }
        }
    }
    if locales.is_empty() {
        audit.issue(
            INFO_DIR,
            None,
            "storefront_locales_missing",
            "Declare the required storefront locales or provide the paired locale files.",
            true,
        );
    }
    audit.pairs_expected = locales.len();
    audit.files_expected = locales.len() * 2;
    let eula = p.spec.metadata.eula_url.as_deref().unwrap_or(STANDARD_EULA);
    for locale in locales {
        if deadline.left().is_err() {
            audit.local_error(Path::new(POLICY), None, LocalError::Timeout);
            break;
        }
        let [info_path, version_path] = localization_paths(version.unwrap_or_default(), &locale);
        let valid_info = audit
            .document(&p.root, &info_path, &locale)
            .is_some_and(|fields| {
                if app_info(&fields).is_ok() {
                    return true;
                }
                audit.issue(
                    &info_path,
                    Some(&locale),
                    "storefront_info_invalid",
                    "Check approved app-info name, subtitle and privacy URLs.",
                    false,
                );
                false
            });
        let valid_copy = version.is_some() && audit.document(&p.root, &version_path, &locale).is_some_and(|fields| {
            if let Err(error) = version_copy(&fields, eula) {
                let (code, remediation) = if error.code == "metadata_eula_missing" {
                    ("storefront_eula_missing", "Include the exact approved HTTPS EULA link in the version description.")
                } else {
                    ("storefront_copy_invalid", "Check the required version-copy fields, lengths and HTTPS URLs.")
                };
                audit.issue(&version_path, Some(&locale), code, remediation, false);
                return false;
            }
            true
        });
        audit.pairs_valid += usize::from(valid_info && valid_copy);
    }
    audit
}
