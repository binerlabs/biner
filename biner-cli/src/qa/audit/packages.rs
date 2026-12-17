use super::{Audit, SWIFT, scan::Files};
use crate::config::{PackageRequirement, ReleaseInputs, ReleasePackage};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(super) fn swift(release: Option<&ReleaseInputs>, files: &mut Files<'_>, audit: &mut Audit<'_>) {
    let packages = match release.and_then(|r| r.packages.as_ref().map(|p| (r, p))) {
        Some((_, packages)) if packages.is_empty() => {
            audit.not_applicable(SWIFT);
            return;
        }
        Some(pair) => pair,
        None => {
            audit.unavailable(
                SWIFT,
                "swift_packages_unverified",
                None,
                "Resolve the app target's remote Swift package references.",
            );
            return;
        }
    };
    let (r, packages) = packages;
    let base = if r.bundle.extension().is_some_and(|x| x == "xcworkspace") {
        r.bundle.clone()
    } else {
        r.app_project.join("project.xcworkspace")
    };
    let lock = base.join("xcshareddata/swiftpm/Package.resolved");
    if !files.exists(&lock, SWIFT, audit) {
        audit.unavailable(
            SWIFT,
            "swift_package_lock_missing",
            Some(&lock),
            "Provide Package.resolved for the selected project or workspace.",
        );
        return;
    }
    let Some(bytes) = files.read(&lock, SWIFT, audit) else {
        return;
    };
    match verify(packages, &bytes) {
        Ok(true) => (),
        Ok(false) => audit.unavailable(SWIFT, "swift_package_requirement_unverified", Some(&lock),
            "Verify non-exact Swift package constraints separately; this audit compares exact versions and revisions only."),
        Err(code) => audit.error(SWIFT, code, Some(&lock),
            "Reconcile unique package identities, repository locations, and pinned exact versions or revisions in Package.resolved."),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Lock {
    version: u8,
    #[serde(rename = "originHash")]
    _origin_hash: Option<String>,
    pins: Vec<Pin>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pin {
    identity: String,
    kind: Kind,
    location: String,
    state: State,
}

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Kind {
    RemoteSourceControl,
    LocalSourceControl,
    Registry,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    branch: Option<String>,
    revision: Option<String>,
    version: Option<String>,
}

fn verify(references: &[ReleasePackage], bytes: &[u8]) -> Result<bool, &'static str> {
    const INVALID: &str = "swift_package_lock_invalid";
    const MISMATCH: &str = "swift_package_lock_mismatch";
    let lock: Lock = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if !matches!(lock.version, 2 | 3) || lock.pins.len() > 10_000 {
        return Err(INVALID);
    }
    let mut pins = BTreeMap::new();
    let mut locations = BTreeSet::new();
    for pin in &lock.pins {
        let id = pin.identity.to_ascii_lowercase();
        let state = &pin.state;
        if !identity(&id)
            || state.version.as_deref().is_some_and(|v| !semver(v))
            || state.revision.as_deref().is_some_and(|r| !revision(r))
            || state.branch.as_deref().is_some_and(|b| !literal(b))
            || state.branch.is_some() && state.version.is_some()
        {
            return Err(INVALID);
        }
        let loc = match pin.kind {
            Kind::RemoteSourceControl => {
                let loc = Repository::new(&pin.location).ok_or(INVALID)?;
                if loc.identity() != id
                    || state.revision.is_none()
                    || !locations.insert(loc.clone())
                {
                    return Err(INVALID);
                }
                Some(loc)
            }
            Kind::Registry
                if state.version.is_some()
                    && state.branch.is_none()
                    && state.revision.is_none()
                    && literal(&pin.location) =>
            {
                None
            }
            Kind::LocalSourceControl if state.revision.is_some() && literal(&pin.location) => None,
            _ => return Err(INVALID),
        };
        if pins.insert(id, (pin, loc)).is_some() {
            return Err(INVALID);
        }
    }
    let mut complete = true;
    let mut matched = BTreeSet::new();
    for reference in references {
        let repo = Repository::new(&reference.location).ok_or(MISMATCH)?;
        let id = repo.identity();
        if !matched.insert(id.clone()) {
            return Err(MISMATCH);
        }
        let (pin, location) = pins.get(&id).ok_or(MISMATCH)?;
        if location.as_ref() != Some(&repo) {
            return Err(MISMATCH);
        }
        match &reference.requirement {
            PackageRequirement::ExactVersion(v) if semver(v) => {
                if pin.state.version.as_ref() != Some(v) {
                    return Err(MISMATCH);
                }
            }
            PackageRequirement::Revision(rev) if revision(rev) => {
                if !pin
                    .state
                    .revision
                    .as_deref()
                    .is_some_and(|actual| rev.eq_ignore_ascii_case(actual))
                {
                    return Err(MISMATCH);
                }
            }
            _ => complete = false,
        }
    }
    Ok(complete)
}

/// True when Package.resolved pins only remote source-control checkouts at full
/// revisions and pins each declared repository location. Version requirements are
/// not compared: the lock is the hashed input a later build would resolve from.
pub(crate) fn pinned_remote(locations: &[String], bytes: &[u8]) -> bool {
    let Ok(lock) = serde_json::from_slice::<Lock>(bytes) else {
        return false;
    };
    let references = locations
        .iter()
        .map(|location| ReleasePackage {
            location: location.clone(),
            requirement: PackageRequirement::Unsupported,
        })
        .collect::<Vec<_>>();
    lock.pins
        .iter()
        .all(|pin| pin.kind == Kind::RemoteSourceControl && pin.state.revision.is_some())
        && verify(&references, bytes).is_ok()
}

fn literal(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn identity(value: &str) -> bool {
    literal(value)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        && value != "."
        && value != ".."
}

fn revision(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn semver(s: &str) -> bool {
    if !literal(s) {
        return false;
    }
    let identifiers = |tail: &str, prerelease: bool| {
        tail.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && (!prerelease
                    || !part.bytes().all(|b| b.is_ascii_digit())
                    || part.len() == 1
                    || !part.starts_with('0'))
        })
    };
    let (core, build) = s
        .split_once('+')
        .map_or((s, None), |(main, tail)| (main, Some(tail)));
    let (core, prerelease) = core
        .split_once('-')
        .map_or((core, None), |(main, tail)| (main, Some(tail)));
    let mut components = core.split('.');
    (0..3).all(|_| {
        components.next().is_some_and(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
        })
    }) && components.next().is_none()
        && prerelease.is_none_or(|tail| identifiers(tail, true))
        && build.is_none_or(|tail| identifiers(tail, false))
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Repository<'a> {
    transport: &'a str,
    host: String,
    path: &'a str,
}

impl<'a> Repository<'a> {
    fn new(value: &'a str) -> Option<Self> {
        if !literal(value) || value.contains(['?', '#', '\\', '%']) {
            return None;
        }
        let (transport, host, path) = if let Some(raw) = value.strip_prefix("git@") {
            let (host, path) = raw.split_once(':')?;
            ("ssh", host, path)
        } else {
            let (transport, raw) = value.split_once("://")?;
            let raw = match transport {
                "https" | "http" => raw,
                "ssh" => raw.strip_prefix("git@").unwrap_or(raw),
                _ => return None,
            };
            let (host, path) = raw.split_once('/')?;
            (transport, host, path)
        };
        if !host.contains('.')
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
        {
            return None;
        }
        let path = path.strip_suffix('/').unwrap_or(path);
        let path = path.strip_suffix(".git").unwrap_or(path);
        if path.split('/').any(|s| !identity(s)) {
            return None;
        }
        Some(Self {
            transport,
            host: host.to_ascii_lowercase(),
            path,
        })
    }

    fn identity(&self) -> String {
        Path::new(self.path)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pin(name: &str, location: &str, version: &str) -> serde_json::Value {
        json!({"identity": name, "kind": "remoteSourceControl", "location": location,
            "state": {"revision": "a".repeat(40), "version": version}})
    }

    #[test]
    fn exact_pins_match_identity_location_and_version_not_just_the_last_url_component() {
        let repo = "https://example.invalid/owner/Package.git";
        let mut reference = ReleasePackage {
            location: repo.into(),
            requirement: PackageRequirement::ExactVersion("1.2.3".into()),
        };
        let exact = pin("package", "https://EXAMPLE.invalid/owner/Package", "1.2.3");
        let other = pin(
            "transitive",
            "https://example.invalid/owner/transitive.git",
            "2.0.0",
        );
        let bytes = |pins| {
            serde_json::to_vec(&json!({"version": 3, "originHash": "opaque", "pins": pins}))
                .unwrap()
        };
        let passes = bytes(vec![exact.clone(), other]);
        assert_eq!(verify(std::slice::from_ref(&reference), &passes), Ok(true));
        assert!(
            verify(
                std::slice::from_ref(&reference),
                &bytes(vec![exact.clone(), exact.clone()])
            )
            .is_err()
        );
        assert!(
            verify(
                std::slice::from_ref(&reference),
                &bytes(vec![pin(
                    "package",
                    "https://example.invalid/other/Package",
                    "1.2.3"
                )])
            )
            .is_err()
        );
        assert!(
            verify(
                std::slice::from_ref(&reference),
                &bytes(vec![pin("package", repo, "1.2.4")])
            )
            .is_err()
        );
        reference.requirement = PackageRequirement::Unsupported;
        assert_eq!(verify(std::slice::from_ref(&reference), &passes), Ok(false));
        reference.requirement = PackageRequirement::Revision("A".repeat(40));
        let v2 = serde_json::to_vec(&json!({"version": 2, "pins": [exact]})).unwrap();
        assert_eq!(verify(&[reference], &v2), Ok(true));
    }
}
