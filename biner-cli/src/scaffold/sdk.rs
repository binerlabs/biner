use super::{Args, Tree, input, module};
use crate::{
    config::{InitialApp, Service},
    operation::{Failed, Outcome},
    plan,
    providers::cloudflare::hostname,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(super) struct Package {
    pub product: &'static str,
    pub url: &'static str,
    identity: &'static str,
    pub version: &'static str,
    revision: &'static str,
    key: &'static str,
    service: Service,
}

// These versions are API contracts, not automatic upgrade targets. Choosing one
// in the app's approval input is mandatory; no SDK is fetched here.
const PACKAGES: [Package; 3] = [
    Package {
        product: "RevenueCat",
        url: "https://github.com/RevenueCat/purchases-ios",
        identity: "purchases-ios",
        version: "5.43.0",
        revision: "249432af6b37a3665e26ea6f4ffc869dcd445f01",
        key: "REVENUECAT_API_KEY",
        service: Service::RevenueCat,
    },
    Package {
        product: "Sentry",
        url: "https://github.com/getsentry/sentry-cocoa",
        identity: "sentry-cocoa",
        version: "8.57.0",
        revision: "e9bcb13a491c00da6c9d100fe73954aea9e9d8a6",
        key: "SENTRY_DSN",
        service: Service::Sentry,
    },
    Package {
        product: "PostHog",
        url: "https://github.com/PostHog/posthog-ios",
        identity: "posthog-ios",
        version: "3.88.0",
        revision: "31af709fd0987754aab8d537d5b54904b4591d6e",
        key: "POSTHOG_API_KEY",
        service: Service::PostHog,
    },
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    schema_version: u8,
    revenuecat: Option<String>,
    sentry: Option<String>,
    posthog: Option<String>,
    cloudkit_container: Option<String>,
}

#[derive(Default)]
pub(super) struct Spec {
    packages: Vec<&'static Package>,
    pub cloudkit_container: Option<String>,
    pub lock: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum State {
    Declared,
    Planned,
    PlannedLockMissing,
    GeneratedLockMissing,
    GeneratedUnbound,
    EntitlementDeclared,
}

pub(super) const LOCK_PATH: &str = "project.xcworkspace/xcshareddata/swiftpm/Package.resolved";
const RELEASE_BINDING: &str = "Config/SDK.Release.local.xcconfig";

const PLIST_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n";
const PLIST_TAIL: &str = "</dict>\n</plist>\n";

fn invalid() -> Failed {
    Failed::new(
        "scaffold_sdk_spec",
        "Supply SDK spec schema_version 1, enabled integrations only, exact supported versions (RevenueCat 5.43.0, Sentry 8.57.0, PostHog 3.88.0), and an approved iCloud container ID for private sync. Do not include keys or credentials.",
    )
}

impl Spec {
    pub fn load(args: &Args, cwd: &Path, root: &Path) -> Outcome<Self> {
        let Some(file) = &args.sdk_spec else {
            return Ok(Self::default());
        };
        let text = input(cwd, root, file, 64 * 1024)?;
        let spec: Selection = serde_json::from_str(&text).map_err(|_| invalid())?;
        let enabled = |service| args.identity.integration.contains(&service);
        if spec.schema_version != 1
            || spec.cloudkit_container.as_deref().is_some_and(|id| {
                !enabled(Service::CloudKit)
                    || !id.strip_prefix("iCloud.").is_some_and(|suffix| {
                        suffix.len() <= 150
                            && suffix.contains('.')
                            && suffix.split('.').all(|s| {
                                s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                            })
                    })
            })
        {
            return Err(invalid());
        }
        let mut packages = Vec::new();
        for (package, version) in PACKAGES
            .iter()
            .zip([spec.revenuecat, spec.sentry, spec.posthog])
        {
            if let Some(version) = version {
                if !enabled(package.service) || version != package.version {
                    return Err(invalid());
                }
                packages.push(package);
            }
        }
        if packages.is_empty() && spec.cloudkit_container.is_none() {
            return Err(invalid());
        }
        let lock = if let Some(file) = &args.swift_lock {
            let text = input(cwd, root, file, 256 * 1024)?;
            verify_lock(&text, &packages)?;
            Some(text)
        } else {
            None
        };
        Ok(Self {
            packages,
            cloudkit_container: spec.cloudkit_container,
            lock,
        })
    }

    pub fn packages(&self) -> impl Iterator<Item = &'static Package> + '_ {
        self.packages.iter().copied()
    }

    pub fn states(&self, enabled: &[Service], created: bool) -> BTreeMap<&'static str, State> {
        enabled
            .iter()
            .filter_map(|&service| {
                let state = if service == Service::CloudKit {
                    match (self.cloudkit_container.is_some(), created) {
                        (true, true) => State::EntitlementDeclared,
                        (true, false) => State::Planned,
                        _ => State::Declared,
                    }
                } else if PACKAGES.iter().any(|p| p.service == service) {
                    if self.packages().any(|p| p.service == service) {
                        match (self.lock.is_some(), created) {
                            (true, true) => State::GeneratedUnbound,
                            (false, true) => State::GeneratedLockMissing,
                            (true, false) => State::Planned,
                            (false, false) => State::PlannedLockMissing,
                        }
                    } else {
                        State::Declared
                    }
                } else {
                    return None;
                };
                Some((service.slug(), state))
            })
            .collect()
    }

    pub fn automation(&self, mut text: String) -> String {
        if !self.packages.is_empty() {
            text.push_str(&format!("\n[setup]\nsdk_config = \"{RELEASE_BINDING}\"\n"));
        }
        text
    }

    pub fn check_automation(&self, spec: &plan::Spec) -> Outcome {
        if !self.packages.is_empty() && spec.setup.sdk_config.as_deref() != Some(RELEASE_BINDING) {
            return Err(Failed::blocked(
                "scaffold_sdk_binding_conflict",
                "Reconcile [setup].sdk_config with the directly included Config/SDK.Release.local.xcconfig; scaffold never replaces an existing automation manifest.",
            ));
        }
        Ok(())
    }

    pub fn configuration(&self, tree: &mut Tree) -> Outcome {
        let has_packages = !self.packages.is_empty();
        for name in ["Debug", "Release"] {
            let config = if has_packages {
                tree.file(&format!("Config/SDK.{name}.local.xcconfig"), "// Only approved publishable SDK values belong here; never add management credentials.\n")?;
                format!("#include \"SDK.{name}.local.xcconfig\"\n")
            } else {
                "#include \"Version.xcconfig\"\n".into()
            };
            tree.file(&format!("Config/{name}.xcconfig"), config)?;
        }
        if has_packages {
            let mut plist = String::from(PLIST_HEAD);
            for package in self.packages() {
                plist.push_str(&format!(
                    "    <key>{}</key>\n    <string>$({})</string>\n",
                    package.key, package.key
                ));
                if package.service == Service::PostHog {
                    plist.push_str(
                        "    <key>POSTHOG_HOST</key>\n    <string>$(POSTHOG_HOST)</string>\n",
                    );
                }
            }
            plist.push_str(PLIST_TAIL);
            tree.file("Config/AppInfo.plist", plist)?;
        }
        if let Some(id) = &self.cloudkit_container {
            for (scope, environment) in [("Debug", "Development"), ("Release", "Production")] {
                tree.file(&format!("Config/App.{scope}.entitlements"), format!("{PLIST_HEAD}    <key>com.apple.developer.icloud-container-identifiers</key>\n    <array><string>{id}</string></array>\n    <key>com.apple.developer.icloud-services</key>\n    <array><string>CloudKit</string></array>\n    <key>com.apple.developer.icloud-container-environment</key>\n    <string>{environment}</string>\n{PLIST_TAIL}"))?;
            }
        }
        Ok(())
    }

    pub fn generate(&self, tree: &mut Tree, service: Service, app: &InitialApp) -> Outcome<bool> {
        let (name, adapter, tests) = match service {
            Service::RevenueCat if self.packages().any(|p| p.service == service) => (
                "RevenueCat",
                include_str!("swift/RevenueCat.swift").to_owned(),
                include_str!("swift/RevenueCatTests.swift"),
            ),
            Service::Sentry if self.packages().any(|p| p.service == service) => (
                "Sentry",
                include_str!("swift/Sentry.swift").to_owned(),
                include_str!("swift/SentryTests.swift"),
            ),
            Service::PostHog if self.packages().any(|p| p.service == service) => (
                "PostHog",
                include_str!("swift/PostHog.swift").to_owned(),
                include_str!("swift/PostHogTests.swift"),
            ),
            Service::CloudKit => {
                let Some(id) = &self.cloudkit_container else {
                    return Ok(false);
                };
                (
                    "CloudKit",
                    include_str!("swift/CloudKit.swift").replace("@CONTAINER_ID@", id),
                    include_str!("swift/CloudKitTests.swift"),
                )
            }
            _ => return Ok(false),
        };
        tree.file(
            &format!("Sources/Integrations/{name}Adapter.swift"),
            adapter,
        )?;
        tree.file(
            &format!("Tests/Integrations/{name}Tests.swift"),
            tests.replace("@MODULE@", &module(app)),
        )?;
        Ok(true)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Lock {
    version: u8,
    origin_hash: Option<String>,
    pins: Vec<Pin>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    identity: String,
    kind: String,
    location: String,
    state: PinState,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinState {
    version: Option<String>,
    revision: String,
    branch: Option<String>,
}

fn verify_lock(text: &str, packages: &[&Package]) -> Outcome {
    let invalid = || {
        Failed::new(
            "scaffold_swift_lock",
            "Provide the reviewed SwiftPM v2/v3 lock for the selected SDKs, with exact direct versions and immutable HTTPS repository pins. Do not use a branch or local package.",
        )
    };
    let lock: Lock = serde_json::from_str(text).map_err(|_| invalid())?;
    let hex = |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    if packages.is_empty()
        || !matches!(lock.version, 2 | 3)
        || lock.pins.len() > 128
        || lock.origin_hash.as_deref().is_some_and(|s| !hex(s, 64))
    {
        return Err(invalid());
    }
    let mut pins = BTreeMap::new();
    let mut locations = BTreeSet::new();
    for pin in lock.pins {
        let location = pin.location.strip_suffix(".git").unwrap_or(&pin.location);
        let Some((host, path)) = location
            .strip_prefix("https://")
            .and_then(|s| s.split_once('/'))
        else {
            return Err(invalid());
        };
        let safe_part = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        };
        if !hostname(host)
            || !path.split('/').all(safe_part)
            || !path
                .rsplit('/')
                .next()
                .is_some_and(|s| s.to_ascii_lowercase() == pin.identity)
            || pin.kind != "remoteSourceControl"
            || pin.state.branch.is_some()
            || !hex(&pin.state.revision, 40)
            || pin.state.version.as_deref().is_some_and(|s| !safe_part(s))
            || !locations.insert(location.to_ascii_lowercase())
            || pins
                .insert(
                    pin.identity,
                    (location.to_owned(), pin.state.version, pin.state.revision),
                )
                .is_some()
        {
            return Err(invalid());
        }
    }
    for p in packages {
        if !pins
            .get(p.identity)
            .is_some_and(|(url, version, revision)| {
                url.eq_ignore_ascii_case(p.url)
                    && version.as_deref() == Some(p.version)
                    && revision.eq_ignore_ascii_case(p.revision)
            })
        {
            return Err(invalid());
        }
    }
    Ok(())
}
