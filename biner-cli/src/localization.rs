//! Static native and storefront localization evidence. Never translates or publishes content.
use crate::{
    config::{self, AutomationProject},
    metadata::{self, LocalError},
    operation::{Common, Deadline, Failed, Outcome, Report},
    plan,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

mod catalog;
mod printf;
#[cfg(test)]
mod tests;

const POLICY_PATH: &str = "biner.automation.toml";
const MAX_INPUTS: usize = 100;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_TOTAL: u64 = 64 * 1024 * 1024;
const MAX_FINDINGS: usize = 500;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    catalogs: Vec<PathBuf>,
    locales: Vec<String>,
    fallbacks: BTreeMap<String, String>,
}

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Subcommand)]
enum Action {
    /// Audit declared local string catalogs and storefront copy without modifying them.
    Audit {
        #[command(flatten)]
        common: Common,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Serialize)]
struct Finding {
    severity: Severity,
    code: &'static str,
    path: PathBuf,
    location: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    locale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key_sha256: Option<String>,
    remediation: &'static str,
}

#[derive(Default, Serialize)]
struct Coverage {
    configured: bool,
    complete: bool,
    files_expected: usize,
    files_read: usize,
    checks_expected: usize,
    checks_passed: usize,
    fallbacks_used: usize,
}

#[derive(Default, Serialize)]
struct Checks {
    native_catalogs: Coverage,
    storefront_metadata: Coverage,
}

#[derive(Default, Serialize)]
struct ResultFields {
    findings: Vec<Finding>,
    findings_truncated: bool,
    coverage: Checks,
    errors: usize,
    unavailable: usize,
}

#[derive(Clone, Copy)]
struct Issue {
    code: &'static str,
    remediation: &'static str,
}

#[derive(Clone, Copy)]
struct Location<'a> {
    path: &'a Path,
    place: &'a str,
    line: Option<usize>,
    locale: Option<&'a str>,
    key_sha256: Option<&'a str>,
}

impl<'a> Location<'a> {
    fn file(path: &'a Path, place: &'a str) -> Self {
        Self {
            path,
            place,
            line: None,
            locale: None,
            key_sha256: None,
        }
    }
}

impl ResultFields {
    fn finding(&mut self, location: Location<'_>, severity: Severity, issue: Issue) {
        self.errors += usize::from(severity == Severity::Error);
        if self.findings.len() == MAX_FINDINGS {
            self.findings_truncated = true;
            // Prefer retaining a problem over an earlier informational finding.
            if severity == Severity::Info {
                return;
            }
            if let Some(index) = self
                .findings
                .iter()
                .rposition(|finding| finding.severity == Severity::Info)
            {
                self.findings.swap_remove(index);
            } else {
                return;
            }
        }
        self.findings.push(Finding {
            severity,
            code: issue.code,
            path: location.path.to_owned(),
            location: location.place.to_owned(),
            line: location.line,
            locale: location.locale.map(str::to_owned),
            key_sha256: location.key_sha256.map(str::to_owned),
            remediation: issue.remediation,
        });
    }

    fn unavailable(&mut self, location: Location<'_>, issue: Issue) {
        self.unavailable += 1;
        self.finding(location, Severity::Warning, issue);
    }

    fn outcome(&self) -> Outcome {
        if self.errors != 0 {
            Err(Failed::new(
                "localization_invalid",
                "Resolve the reported local localization defects.",
            ))
        } else if !self.coverage.native_catalogs.configured
            && !self.coverage.storefront_metadata.configured
        {
            Err(Failed::blocked(
                "localization_missing",
                "Declare localization.catalogs and locales or provide local storefront metadata.",
            ))
        } else if self.unavailable != 0 {
            Err(Failed::blocked(
                "localization_incomplete",
                "Provide the missing or unreadable localization inputs.",
            ))
        } else {
            Ok(())
        }
    }
}

pub(crate) fn run(args: Args) -> u8 {
    let Action::Audit { common } = args.action;
    Report::perform("localization", &common, |report, deadline| {
        report.stage = "audit";
        let host = plan::host()?;
        config::check_project_input(common.project.as_deref(), &host)?;
        let p = config::automation(common.project.as_deref(), &host)?;
        inspect(&p, deadline, &mut report.result);
        if !common.json {
            for (name, coverage) in [
                ("Native catalogs", &report.result.coverage.native_catalogs),
                (
                    "Storefront metadata",
                    &report.result.coverage.storefront_metadata,
                ),
            ] {
                let summary = if !coverage.configured {
                    "not configured".to_owned()
                } else {
                    format!(
                        "{}/{} files read; {}/{} checks passed{}",
                        coverage.files_read,
                        coverage.files_expected,
                        coverage.checks_passed,
                        coverage.checks_expected,
                        if coverage.complete {
                            ""
                        } else {
                            " (incomplete)"
                        }
                    )
                };
                report.text.push(format!("{name}: {summary}."));
            }
            for finding in report.result.findings.iter().take(30) {
                let locale = finding.locale.as_deref().unwrap_or("-");
                let key = finding
                    .key_sha256
                    .as_deref()
                    .map(|hash| &hash[..12])
                    .unwrap_or("-");
                report.text.push(format!(
                    "{}: {} / {} [{}; key {}]. {}",
                    finding.code,
                    finding.path.display(),
                    finding.location,
                    locale,
                    key,
                    finding.remediation
                ));
            }
            if report.result.findings.len() > 30 || report.result.findings_truncated {
                report
                    .text
                    .push("Findings omitted; use --json for the bounded detailed report.".into());
            }
        }
        report.result.outcome()
    })
}

fn inspect(p: &AutomationProject, deadline: Deadline, result: &mut ResultFields) {
    if let Some(config) = &p.spec.localization {
        result.coverage.native_catalogs.configured = true;
        result.coverage.native_catalogs.files_expected = config.catalogs.len();
        match config.validate() {
            Ok(policy) => native(&p.root, &policy, deadline, result),
            Err(issue) => result.finding(
                Location::file(Path::new(POLICY_PATH), "localization"),
                Severity::Error,
                issue,
            ),
        }
        result.coverage.native_catalogs.complete = result.errors == 0 && result.unavailable == 0;
    }
    let storefront = metadata::audit_localizations(p, deadline);
    result.coverage.storefront_metadata = Coverage {
        configured: storefront.configured,
        complete: storefront.configured && storefront.findings.is_empty(),
        files_expected: storefront.files_expected,
        files_read: storefront.files_read,
        checks_expected: storefront.pairs_expected,
        checks_passed: storefront.pairs_valid,
        fallbacks_used: 0,
    };
    for finding in &storefront.findings {
        let location = Location {
            line: finding.line,
            locale: finding.locale.as_deref(),
            ..Location::file(&finding.path, "storefront")
        };
        let issue = Issue {
            code: finding.code,
            remediation: finding.remediation,
        };
        if finding.unavailable {
            result.unavailable(location, issue);
        } else {
            result.finding(location, Severity::Error, issue);
        }
    }
    result.findings.sort_unstable_by(|a, b| {
        (
            &a.path,
            &a.location,
            &a.locale,
            a.code,
            &a.key_sha256,
            &a.line,
        )
            .cmp(&(
                &b.path,
                &b.location,
                &b.locale,
                b.code,
                &b.key_sha256,
                &b.line,
            ))
    });
}

struct Policy<'a> {
    catalogs: Vec<&'a Path>,
    locales: BTreeSet<&'a str>,
    fallbacks: BTreeMap<&'a str, &'a str>,
}

impl Config {
    fn validate(&self) -> Result<Policy<'_>, Issue> {
        let invalid = |code, remediation| Issue { code, remediation };
        if self.catalogs.is_empty()
            || self.locales.is_empty()
            || self.catalogs.len() > MAX_INPUTS
            || self.locales.len() > MAX_INPUTS
            || self.fallbacks.len() > MAX_INPUTS
        {
            return Err(invalid(
                "catalog_policy_limits",
                "Declare between 1 and 100 catalog paths and native locales, with at most 100 fallback rules.",
            ));
        }
        let mut catalogs = Vec::with_capacity(self.catalogs.len());
        let mut path_aliases = BTreeSet::new();
        for path in &self.catalogs {
            let safe = path.to_str().filter(|raw| {
                raw.len() <= 512
                    && !raw.contains(['\\', ':'])
                    && !raw.chars().any(char::is_control)
                    && raw
                        .split('/')
                        .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
                    && path.extension().is_some_and(|ext| ext == "xcstrings")
            });
            if !safe.is_some_and(|raw| path_aliases.insert(raw.to_lowercase())) {
                return Err(invalid(
                    "catalog_path_invalid",
                    "Use unique project-relative .xcstrings paths without traversal or aliases.",
                ));
            }
            catalogs.push(path.as_path());
        }
        catalogs.sort_unstable();
        let mut normalized = BTreeMap::new();
        let mut locales = BTreeSet::new();
        for value in &self.locales {
            let key = locale_id(value).ok_or(invalid(
                "catalog_locale_invalid",
                "Use valid native locale tokens, such as en, fr-CA or zh-Hant.",
            ))?;
            if normalized.insert(key, value.as_str()).is_some() {
                return Err(invalid(
                    "catalog_locale_duplicate",
                    "Declare each native locale once, including case and separator aliases.",
                ));
            }
            locales.insert(value.as_str());
        }
        let mut fallbacks = BTreeMap::new();
        for (from, to) in &self.fallbacks {
            let error = invalid(
                "catalog_fallback_invalid",
                "Use unique, exact fallback locale spellings and target a declared native locale.",
            );
            let key = locale_id(from).ok_or(error)?;
            if !locales.contains(to.as_str())
                || normalized
                    .get(&key)
                    .is_some_and(|known| *known != from.as_str())
            {
                return Err(error);
            }
            normalized.insert(key, from.as_str());
            fallbacks.insert(from.as_str(), to.as_str());
        }
        for &origin in fallbacks.keys() {
            let mut current = origin;
            for _ in 0..fallbacks.len() {
                let Some(&next) = fallbacks.get(current) else {
                    break;
                };
                current = next;
            }
            if fallbacks.contains_key(current) {
                return Err(invalid(
                    "catalog_fallback_cycle",
                    "Remove cycles from native locale fallback rules.",
                ));
            }
        }
        Ok(Policy {
            catalogs,
            locales,
            fallbacks,
        })
    }
}

fn locale_id(name: &str) -> Option<String> {
    if name.len() > 35 || !name.is_ascii() {
        return None;
    }
    let mut parts = name.split(['-', '_']).peekable();
    let language = parts.next()?;
    if !(2..=8).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let _ = parts.next_if(|part| part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphabetic()));
    let _ = parts.next_if(|part| {
        part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic())
            || part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit())
    });
    let mut variants = BTreeSet::new();
    for part in parts {
        if (!(5..=8).contains(&part.len())
            && !(part.len() == 4 && part.as_bytes()[0].is_ascii_digit()))
            || !part.bytes().all(|b| b.is_ascii_alphanumeric())
            || !variants.insert(part.to_ascii_lowercase())
        {
            return None;
        }
    }
    Some(name.to_ascii_lowercase().replace('_', "-"))
}

fn native(root: &Path, policy: &Policy<'_>, deadline: Deadline, result: &mut ResultFields) {
    let mut remaining = MAX_TOTAL;
    let mut identities = BTreeSet::new();
    for &path in &policy.catalogs {
        let location = Location::file(path, "catalog");
        if deadline.left().is_err() {
            result.unavailable(
                location,
                Issue {
                    code: "catalog_timeout",
                    remediation: "Allow enough time to read and check the declared catalogs.",
                },
            );
            break;
        }
        let (bytes, identity) = match metadata::read_identified(root, path, MAX_FILE.min(remaining))
        {
            Ok(document) => document,
            Err(error) => {
                let (code, remediation) = match error {
                    LocalError::Missing => (
                        "catalog_missing",
                        "Provide the declared local string catalog.",
                    ),
                    LocalError::Limit => (
                        "catalog_byte_limit",
                        "Keep catalogs within 8 MiB each and 64 MiB total.",
                    ),
                    LocalError::Unsafe => (
                        "catalog_unsafe",
                        "Use an owned regular string catalog with no linked path components.",
                    ),
                    LocalError::Changed | LocalError::Unavailable | LocalError::Timeout => (
                        "catalog_unreadable",
                        "Make the declared catalog readable and stable.",
                    ),
                };
                let issue = Issue { code, remediation };
                if matches!(error, LocalError::Unsafe) {
                    result.finding(location, Severity::Error, issue);
                } else {
                    result.unavailable(location, issue);
                }
                continue;
            }
        };
        remaining -= bytes.len() as u64;
        if !identities.insert(identity) {
            result.finding(location, Severity::Error, Issue { code: "catalog_path_invalid", remediation: "Declare each physical catalog file once, without pathname aliases." });
            continue;
        }
        result.coverage.native_catalogs.files_read += 1;
        match metadata::unique_json(&bytes) {
            Ok(value) => catalog::audit(&value, policy, deadline, location, result),
            Err(error) => result.finding(
                Location {
                    line: Some(error.line()).filter(|line| *line != 0),
                    ..location
                },
                Severity::Error,
                Issue {
                    code: "catalog_json_invalid",
                    remediation: "Use one valid JSON catalog without duplicate keys at any depth.",
                },
            ),
        }
    }
}
