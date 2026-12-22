use crate::report::State;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    num::NonZeroU16,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

#[path = "config_automation.rs"]
mod automation_config;
#[path = "build_selection.rs"]
mod build_selection;
#[path = "config_command.rs"]
pub(crate) mod command;
#[path = "config_manifest.rs"]
mod manifest;
pub(crate) use automation_config::*;
pub(crate) use build_selection::{
    BuildSelection, BundleKind, DistributionSelection, PackageRequirement, ReleaseInputs,
    ReleasePackage, TestKind, TestSelection, build_scope, release_inputs, resolve_build,
    resolve_distribution, resolve_simulator, resolve_tests,
};

const LIMIT: u64 = 1024 * 1024;
const BINER_TOML: &str = "biner.toml";

type Finding = (&'static str, State, bool, String);
/// A stable configuration reason, optionally followed by non-secret detail:
/// a file location or a conflicting field path, never file content.
pub(crate) type Reason = Cow<'static, str>;
type Loaded = Result<(Pins, Toggles), Reason>;
const DOCUMENTS_INVALID: &str = "Fix invalid PROJECT_CONTEXT.yaml or project.yml declarations.";

fn detailed(reason: &'static str, detail: &str) -> Reason {
    Cow::Owned(format!("{reason} {detail}."))
}

fn invalid_documents(detail: &str) -> Reason {
    detailed(DOCUMENTS_INVALID, detail)
}

/// 1-based line and column of a byte offset, without quoting the text.
fn position(text: &str, offset: usize) -> String {
    let mut end = offset.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let before = &text[..end];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    format!("line {line}, column {column}")
}

fn toml_location(file: &str, text: &str, error: &toml::de::Error) -> String {
    error.span().map_or_else(
        || format!("{file} is not valid TOML"),
        |span| format!("{file} {}", position(text, span.start)),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
#[value(rename_all = "lower")]
pub enum Service {
    Asc,
    RevenueCat,
    Sentry,
    PostHog,
    Cloudflare,
    CloudKit,
    OpenAso,
}

impl Service {
    pub const ALL: [Self; 7] = [
        Self::Asc,
        Self::RevenueCat,
        Self::Sentry,
        Self::PostHog,
        Self::Cloudflare,
        Self::CloudKit,
        Self::OpenAso,
    ];
    pub fn slug(self) -> &'static str {
        [
            "app_store_connect",
            "revenuecat",
            "sentry",
            "posthog",
            "cloudflare",
            "cloudkit",
            "openaso",
        ][self as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Enabled,
    Disabled,
    Undeclared,
}

pub struct Integration {
    pub selection: Selection,
    pub binding: Option<String>,
    pub id: Option<String>,
    pub conflict: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Pins {
    studio: Studio,
    app: App,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Studio {
    #[serde(skip)]
    pub preferred_release_tag_prefix: Option<String>,
    #[serde(skip)]
    pub rules_file: Option<String>,
    pub workflow_file: Option<String>,
    pub sentry_org: Option<String>,
    #[serde(skip)]
    pub domain: Option<String>,
    #[serde(skip)]
    pub cloudflare_zone: Option<String>,
    #[serde(skip)]
    pub primary_research_storefront: Option<String>,
    #[serde(skip)]
    pub posthog_host: Option<String>,
    #[serde(skip)]
    pub bundle_id_prefix: Option<String>,
    shared_env_file: Option<PathBuf>,
    asc_private_key_path: Option<PathBuf>,
    pub primary_simulator_udid: Option<String>,
    pub primary_simulator_name: Option<String>,
    pub icloud_peer_simulator_udid: Option<String>,
    pub icloud_peer_simulator_name: Option<String>,
    #[serde(skip)]
    pub apple_development_team: Option<String>,
    #[serde(skip)]
    apple_iap_key_path: Option<PathBuf>,
    #[serde(skip)]
    migrated: bool,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct App {
    pub name: Option<String>,
    pub slug: Option<String>,
    pub sku: Option<String>,
    pub primary_locale: Option<String>,
    pub apple_team_override: Option<String>,
    pub bundle_id: Option<String>,
    pub app_target: Option<String>,
    pub xcode_project_or_workspace: Option<String>,
    pub scheme: Option<String>,
    pub deployment_target: Option<Scalar>,
    pub supported_platforms: Option<Words>,
    pub asc_app_id: Option<Scalar>,
    pub revenuecat_project_id: Option<String>,
    pub sentry_project_slug: Option<String>,
    pub sentry_project_id: Option<Scalar>,
    pub posthog_project_id: Option<Scalar>,
    pub cloudflare_worker_name: Option<String>,
    pub cloudflare_account_id: Option<String>,
    pub cloudflare_zone_id: Option<String>,
    pub cloudkit_container_id: Option<String>,
    pub revenuecat_apple_app_id: Option<String>,
    pub revenuecat_entitlement_ids: Option<Vec<String>>,
    pub revenuecat_offering_ids: Option<Vec<String>>,
    pub asc_subscription_group_ids: Option<Vec<String>>,
    pub asc_store_product_ids: Option<Vec<String>>,
    pub asc_iap_resource_ids: Option<Vec<String>>,
    pub revenuecat_product_ids: Option<Vec<String>>,
    pub revenuecat_package_ids: Option<Vec<String>>,
    pub internal_testflight_group_id: Option<String>,
    pub posthog_org_id: Option<String>,
    pub posthog_host_override: Option<String>,
    pub website_url: Option<String>,
    pub public_contact_email: Option<String>,
    pub github_repo: Option<String>,
    #[serde(flatten)]
    unknown: BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Context {
    project: Option<String>,
    slug: Option<String>,
    bundle_id: Option<String>,
    minimum_ios: Option<Scalar>,
    urls: Urls,
    website: Option<Website>,
    services: Services,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Urls {
    home: Option<String>,
    support_email: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Website {
    path: Option<String>,
    config: Option<String>,
    worker: Option<String>,
    domain: Option<String>,
    binding: Option<CloudflareBinding>,
}

#[derive(Deserialize)]
struct CloudflareBinding {
    account_id: Option<String>,
    zone_id: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Services {
    app_store_connect: Option<AscBinding>,
    revenuecat: Option<RevenueCatBinding>,
    sentry: Option<ProjectBinding>,
    posthog: Option<ProjectBinding>,
    cloudkit: Option<CloudBinding>,
}
#[derive(Deserialize)]
struct AscBinding {
    app_id: Option<Scalar>,
    sku: Option<String>,
    lifetime_iap: Option<IapBinding>,
    testflight: Option<TestFlightBinding>,
}
#[derive(Deserialize)]
struct IapBinding {
    product_id: Option<String>,
    resource_id: Option<String>,
}
#[derive(Deserialize)]
struct TestFlightBinding {
    group_id: Option<String>,
}
#[derive(Deserialize)]
struct ProjectBinding {
    project: Option<String>,
    project_id: Option<Scalar>,
    org_id: Option<String>,
    host: Option<String>,
}
#[derive(Deserialize)]
struct RevenueCatBinding {
    project: Option<String>,
    app_store_app: Option<String>,
    product: Option<String>,
    product_id: Option<String>,
    offering_id: Option<String>,
    entitlement_id: Option<String>,
    package_id: Option<String>,
}
#[derive(Deserialize)]
struct CloudBinding {
    container: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub(crate) enum Scalar {
    Text(String),
    Number(u64),
    Decimal(f64),
}
impl Scalar {
    fn text(self) -> String {
        match self {
            Self::Text(s) => s,
            Self::Number(n) => n.to_string(),
            Self::Decimal(n) => n.to_string(),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub(crate) enum Words {
    Text(String),
    List(Vec<String>),
}
impl Words {
    fn set(self) -> BTreeSet<String> {
        match self {
            Self::Text(s) => s.split_whitespace().map(str::to_owned).collect(),
            Self::List(s) => s.into_iter().collect(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Toggles {
    app_store_connect: Option<bool>,
    revenuecat: Option<bool>,
    sentry: Option<bool>,
    posthog: Option<bool>,
    cloudflare: Option<bool>,
    cloudkit: Option<bool>,
    openaso: Option<bool>,
}
impl Toggles {
    fn values(&self) -> [Option<bool>; 7] {
        [
            self.app_store_connect,
            self.revenuecat,
            self.sentry,
            self.posthog,
            self.cloudflare,
            self.cloudkit,
            self.openaso,
        ]
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Gen {
    name: Option<String>,
    options: GenOptions,
    targets: BTreeMap<String, GenTarget>,
    schemes: BTreeMap<String, serde_yaml_ng::Value>,
    packages: BTreeMap<String, GenPackage>,
    settings: Option<serde_yaml_ng::Value>,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct GenOptions {
    deployment_target: BTreeMap<String, Scalar>,
    development_language: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct GenTarget {
    #[serde(rename = "type")]
    kind: String,
    platform: String,
    deployment_target: Option<Scalar>,
    settings: GenSettings,
    dependencies: Vec<GenDependency>,
    entitlements: GenEntitlements,
    config_files: BTreeMap<String, String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct GenSettings {
    #[serde(deserialize_with = "present_value")]
    base: Option<Settings>,
    #[serde(deserialize_with = "present_value")]
    configs: Option<BTreeMap<String, Settings>>,
    #[serde(deserialize_with = "present_value")]
    groups: Option<serde_yaml_ng::Value>,
    #[serde(flatten)]
    direct: Settings,
}

fn present_value<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "SCREAMING_SNAKE_CASE")]
struct Settings {
    product_bundle_identifier: Option<String>,
    development_team: Option<String>,
    iphoneos_deployment_target: Option<Scalar>,
    supported_platforms: Option<Words>,
    code_sign_entitlements: Option<String>,
    sdkroot: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct GenDependency {
    package: Option<String>,
    product: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct GenPackage {
    url: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct GenEntitlements {
    properties: Entitlements,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Entitlements {
    #[serde(rename = "com.apple.developer.icloud-services")]
    services: Vec<String>,
    #[serde(rename = "com.apple.developer.icloud-container-identifiers")]
    containers: Vec<String>,
}

#[derive(Default)]
struct Target {
    name: String,
    settings: Vec<Settings>,
    deployment: Option<Scalar>,
    platform: Option<String>,
    packages: Vec<String>,
    base_configs: Vec<PathBuf>,
    entitlements: Entitlements,
}

pub enum Scope {
    Environment,
    Invalid,
    Project {
        root: PathBuf,
        explicit_bundle: Option<PathBuf>,
    },
}

pub struct Project {
    pub studio: Studio,
    pub bundle_id: Option<String>,
    pub auth_config_valid: bool,
    pub minimum: Option<Vec<u32>>,
    pub simulator_supported: Option<bool>,
    pub native: bool,
    pub xcodegen: bool,
    pub website: bool,
    pub npm: bool,
    pub integrations: [Integration; 7],
    pub findings: Vec<Finding>,
}

impl Project {
    pub fn service(&self, service: Service) -> &Integration {
        &self.integrations[service as usize]
    }
}

fn bundle_type(path: &Path) -> Option<&str> {
    path.extension()?
        .to_str()
        .filter(|ext| matches!(*ext, "xcodeproj" | "xcworkspace"))
}
/// Classify the marker without initializing a missing manifest or probing providers.
pub(crate) fn workflow_marker(root: &Path) -> Option<bool> {
    match manifest::file_role(root) {
        manifest::FileRole::Absent => None,
        manifest::FileRole::App => Some(true),
        manifest::FileRole::Studio | manifest::FileRole::Local => Some(false),
    }
}

pub(crate) fn native_marker(root: &Path, name: &str) -> Result<String, String> {
    let home = std::env::home_dir();
    if manifest::studio_root(root, home.as_deref()).is_none() {
        return Ok("[integrations]\n".into());
    }
    let marker = format!(
        "schema_version = 1\nscope = \"app\"\n[app]\nname = {}\n[integrations]\n",
        toml::Value::String(name.into())
    );
    let table = toml::from_str(&marker).map_err(|_| "Invalid project name")?;
    manifest::validate_table(root, home.as_deref(), table).map_err(|e| e.into_owned())?;
    Ok(marker)
}

pub(crate) fn workflow_name(root: &Path) -> Result<Option<String>, String> {
    let home = std::env::home_dir();
    manifest::load(root, home.as_deref(), false)
        .map(|(pins, _)| pins.app.name)
        .map_err(|e| e.into_owned())
}

fn marker(root: &Path) -> bool {
    match manifest::file_role(root) {
        manifest::FileRole::Studio | manifest::FileRole::Local => false,
        manifest::FileRole::App => true,
        manifest::FileRole::Absent => {
            ["PROJECT_CONTEXT.yaml", "project.yml"]
                .iter()
                .any(|name| present(&root.join(name)))
                || fs::read_dir(root)
                    .is_ok_and(|rows| rows.flatten().any(|e| bundle_type(&e.path()).is_some()))
        }
    }
}

pub fn scope(explicit: Option<&Path>, cwd: &Path, home: Option<&Path>) -> Scope {
    if let Some(path) = explicit {
        let Ok(path) = path.canonicalize() else {
            return Scope::Invalid;
        };
        if !path.is_dir() || fs::read_dir(&path).is_err() {
            return Scope::Invalid;
        }
        if bundle_type(&path).is_some() {
            let parent = path.parent().expect("absolute bundle has a parent");
            let root = if bundle_type(parent) == Some("xcodeproj") {
                parent.parent().expect("absolute project has a parent")
            } else {
                parent
            }
            .to_owned();
            return if marker(&root) {
                Scope::Project {
                    root,
                    explicit_bundle: Some(path),
                }
            } else {
                Scope::Invalid
            };
        }
        return if marker(&path) {
            Scope::Project {
                root: path,
                explicit_bundle: None,
            }
        } else {
            Scope::Invalid
        };
    }
    for root in cwd.ancestors().take(17) {
        if root.parent().is_none() || home == Some(root) {
            break;
        }
        if bundle_type(root).is_none() && marker(root) {
            return Scope::Project {
                root: root.into(),
                explicit_bundle: None,
            };
        }
        if present(&root.join(".git")) {
            break;
        }
    }
    Scope::Environment
}

fn present(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}
fn relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .to_str()
            .is_some_and(|s| !s.chars().any(char::is_control) && !s.contains(['$', '~', '\\']))
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

fn within(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let mut resolved = root.to_owned();
    for part in path
        .strip_prefix(root)
        .map_err(io::Error::other)?
        .components()
    {
        match part {
            Component::Normal(segment) => {
                resolved.push(segment);
                resolved = resolved.canonicalize()?;
                if !resolved.starts_with(root) {
                    return Err(io::Error::other("path outside root"));
                }
            }
            Component::ParentDir if resolved != root => {
                resolved.pop();
            }
            Component::CurDir => (),
            _ => return Err(io::Error::other("invalid local path")),
        }
    }
    Ok(resolved)
}

fn declared(root: &Path, value: &str) -> io::Result<PathBuf> {
    let path = Path::new(value);
    if !relative(path) {
        return Err(io::Error::other("invalid declared path"));
    }
    within(root, &root.join(path))
}

pub(crate) fn read(path: &Path) -> io::Result<String> {
    read_config(path, false)
}

fn read_config(path: &Path, private: bool) -> io::Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.len() > LIMIT
        || private && (meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0)
    {
        return Err(io::Error::other("invalid config file size or type"));
    }
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(io::Error::other("config file exceeds limit"));
    }
    Ok(text)
}

fn document<T: Default>(
    root: &Path,
    name: &str,
    parse: impl FnOnce(&str) -> Option<T>,
    invalid: &mut bool,
) -> T {
    if !present(&root.join(name)) {
        return T::default();
    }
    let parsed = read(&root.join(name)).ok().and_then(|s| parse(&s));
    *invalid |= parsed.is_none();
    parsed.unwrap_or_default()
}

/// Parses one optional YAML document and records `<name> line L, column C`
/// in `invalid` on failure; the default value stands in for invalid input.
fn yaml_document<T: DeserializeOwned + Default>(
    root: &Path,
    name: &str,
    invalid: &mut Option<String>,
) -> T {
    let path = root.join(name);
    if !present(&path) {
        return T::default();
    }
    read(&path)
        .map_err(|_| "is unreadable, linked or larger than 1 MiB".to_owned())
        .and_then(|text| parse_yaml(&text))
        .unwrap_or_else(|at| {
            let detail = invalid.get_or_insert_with(String::new);
            if !detail.is_empty() {
                detail.push_str("; ");
            }
            detail.push_str(&format!("{name} {at}"));
            T::default()
        })
}

fn documents(
    root: &Path,
    home: Option<&Path>,
    initialize: bool,
) -> (Loaded, Context, Gen, Option<String>) {
    let mut invalid = None;
    let context = yaml_document(root, "PROJECT_CONTEXT.yaml", &mut invalid);
    let spec = yaml_document(root, "project.yml", &mut invalid);
    let settings = manifest::load(root, home, initialize).and_then(|(pins, toggles)| {
        if pins.studio.migrated {
            manifest::evidence(&pins, &toggles, &context)?;
        }
        Ok((pins, toggles))
    });
    (settings, context, spec, invalid)
}

pub fn openaso_port(home: Option<&Path>) -> Result<u16, ()> {
    #[derive(Deserialize)]
    struct AppState {
        mcp: Option<McpSettings>,
    }

    #[derive(Deserialize)]
    struct McpSettings {
        port: Option<NonZeroU16>,
    }

    let port = if let Some(home) = home {
        match read(&home.join("Library/Application Support/OpenASO/app-state.json")) {
            Ok(text) => serde_json::from_str::<AppState>(&text)
                .map_err(|_| ())?
                .mcp
                .and_then(|mcp| mcp.port),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(()),
        }
    } else {
        None
    };
    Ok(port.map_or(2776, NonZeroU16::get))
}

fn yaml<T: DeserializeOwned + Default>(text: &str) -> Option<T> {
    parse_yaml(text).ok()
}

/// The error is only the location: serde messages can quote values.
fn parse_yaml<T: DeserializeOwned + Default>(text: &str) -> Result<T, String> {
    serde_yaml_ng::from_str::<Option<T>>(text)
        .map(Option::unwrap_or_default)
        .map_err(|e| {
            e.location().map_or_else(
                || "is not valid YAML".to_owned(),
                |at| format!("line {}, column {}", at.line(), at.column()),
            )
        })
}

fn agents(text: &str) -> Option<Option<serde_yaml_ng::Mapping>> {
    let mut fence = None;
    let mut start = 0;
    let mut offset = 0;
    let mut pins = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some((symbol, count, is_yaml)) = fence {
            if trimmed.len() >= count && trimmed.bytes().all(|byte| byte == symbol) {
                if is_yaml {
                    let block = &text[start..offset];
                    if let Ok(serde_yaml_ng::Value::Mapping(map)) = serde_yaml_ng::from_str(block) {
                        if map.contains_key("studio") || map.contains_key("app") {
                            if pins.is_some() {
                                return None;
                            }
                            pins = Some(map);
                        }
                    } else if block
                        .lines()
                        .any(|l| l.starts_with("studio:") || l.starts_with("app:"))
                    {
                        return None;
                    }
                }
                fence = None;
            }
        } else if let Some(symbol @ (b'`' | b'~')) = trimmed.bytes().next() {
            let count = trimmed.bytes().take_while(|byte| *byte == symbol).count();
            if count >= 3 {
                fence = Some((
                    symbol,
                    count,
                    matches!(trimmed[count..].trim(), "yaml" | "yml"),
                ));
                start = offset + line.len();
            }
        }
        offset += line.len();
    }
    if fence.is_some_and(|(_, _, is_yaml)| is_yaml)
        && text[start..]
            .lines()
            .any(|l| l.starts_with("studio:") || l.starts_with("app:"))
    {
        return None;
    }
    Some(pins)
}

fn row(
    rows: &mut Vec<Finding>,
    id: &'static str,
    status: State,
    required: bool,
    message: impl Into<String>,
) {
    rows.push((id, status, required, message.into()));
}

fn reconcile<T: Eq>(values: impl IntoIterator<Item = T>) -> Result<Option<T>, ()> {
    let mut values = values.into_iter();
    let first = values.next();
    if values.any(|next| Some(&next) != first.as_ref()) {
        Err(())
    } else {
        Ok(first)
    }
}

fn nonempty(s: String) -> Option<String> {
    (!s.trim().is_empty()).then_some(s)
}
fn literal(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 160
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}
fn numeric(s: &str) -> bool {
    !s.is_empty() && s.len() <= 24 && s.bytes().all(|b| b.is_ascii_digit())
}
fn bundle_id(s: &str) -> bool {
    literal(s) && s.contains('.') && s.split('.').all(|part| !part.is_empty()) && !s.contains('_')
}
fn revenuecat(s: &str) -> bool {
    s.len() <= 80
        && s.strip_prefix("proj").is_some_and(|s| {
            let s = s.strip_prefix('_').unwrap_or(s);
            !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}
fn selector(s: &str) -> bool {
    s.split_once('/')
        .is_some_and(|(a, b)| literal(a) && literal(b))
}
pub(crate) fn display_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 120
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._()-+".contains(&b))
}

pub fn version(s: &str) -> Option<Vec<u32>> {
    if s.len() > 32 {
        return None;
    }
    let mut n: Vec<u32> = s
        .split('.')
        .map(|part| numeric(part).then(|| part.parse().ok()).flatten())
        .collect::<Option<_>>()?;
    if n.len() > 4 {
        return None;
    }
    while n.len() > 1 && n.last() == Some(&0) {
        n.pop();
    }
    Some(n)
}

fn chosen<T: Eq>(values: impl IntoIterator<Item = T>, invalid: &mut bool) -> Option<T> {
    reconcile(values).unwrap_or_else(|()| {
        *invalid = true;
        None
    })
}

fn literal_settings(s: Option<String>) -> Option<String> {
    s.and_then(nonempty).filter(|s| !s.contains(['$', '#']))
}
fn static_field<T: Eq>(
    sets: &[Settings],
    f: impl Fn(&Settings) -> Option<T>,
) -> Result<Option<T>, ()> {
    let mut complete = true;
    let result = reconcile(sets.iter().filter_map(|settings| {
        let value = f(settings);
        complete &= value.is_some();
        value
    }))?;
    Ok(result.filter(|_| complete))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Doctor,
    Build,
}

enum BundleError {
    Invalid,
    Unreadable,
    Missing,
    MissingGenerated,
    Ambiguous,
}

fn bundle(
    root: &Path,
    explicit: Option<&Path>,
    pin: Option<String>,
    gen_name: Option<String>,
    policy: Policy,
) -> Result<PathBuf, BundleError> {
    let validate = |path: &Path, canonical: PathBuf| {
        if policy == Policy::Build
            && (bundle_type(path).is_none()
                || bundle_type(path) != bundle_type(&canonical)
                || !canonical.is_dir())
        {
            Err(BundleError::Invalid)
        } else {
            Ok(canonical)
        }
    };
    let resolve =
        |path: &Path| validate(path, within(root, path).map_err(|_| BundleError::Invalid)?);
    let pin = pin
        .and_then(nonempty)
        .map(|pin| {
            let canonical = declared(root, &pin).map_err(|_| BundleError::Invalid)?;
            validate(Path::new(&pin), canonical)
        })
        .transpose()?;
    if let Some(path) = explicit {
        if pin.as_deref().is_some_and(|pin| pin != path) {
            return Err(BundleError::Invalid);
        }
        return Ok(path.into());
    }
    if let Some(pin) = pin {
        return Ok(pin);
    }
    if let Some(name) = gen_name.and_then(nonempty) {
        if !display_name(&name) {
            return Err(BundleError::Invalid);
        }
        let path = root.join(format!("{name}.xcodeproj"));
        if policy == Policy::Build {
            match path.symlink_metadata() {
                Ok(_) => return resolve(&path),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Err(BundleError::MissingGenerated);
                }
                Err(_) => return Err(BundleError::Invalid),
            }
        }
        if present(&path) {
            return resolve(&path);
        }
    }
    let entries = fs::read_dir(root).map_err(|_| BundleError::Unreadable)?;
    let mut workspaces = Vec::new();
    let mut projects = Vec::new();
    for entry in entries {
        let path = entry.map_err(|_| BundleError::Unreadable)?.path();
        match bundle_type(&path) {
            Some("xcworkspace") => workspaces.push(path),
            Some("xcodeproj") => projects.push(path),
            _ => (),
        }
    }
    let selected = if workspaces.is_empty() {
        &projects
    } else {
        &workspaces
    };
    match selected.as_slice() {
        [one] => resolve(one),
        [] => Err(BundleError::Missing),
        _ => Err(BundleError::Ambiguous),
    }
}

fn xml(path: &Path) -> Option<String> {
    read(path).ok()
}

fn schemes(
    root: &Path,
    selected: &Path,
    project: Option<&Path>,
    required: Option<&str>,
) -> Result<Vec<String>, State> {
    let candidates = scheme_files(
        root,
        std::iter::once(selected).chain(project.filter(|p| *p != selected)),
        required,
        Policy::Doctor,
    )?;
    Ok(candidates
        .into_iter()
        .map(|s| s.name)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

struct SchemeFile<'a> {
    name: String,
    owner: &'a Path,
    path: PathBuf,
}

fn scheme_files<'a>(
    root: &Path,
    bases: impl IntoIterator<Item = &'a Path>,
    required: Option<&str>,
    policy: Policy,
) -> Result<Vec<SchemeFile<'a>>, State> {
    let mut result = Vec::new();
    let mut invalid = false;
    for base in bases {
        let dir = base.join("xcshareddata/xcschemes");
        if !present(&dir) {
            continue;
        }
        let dir = within(root, &dir).map_err(|_| State::Fail)?;
        for item in fs::read_dir(dir).map_err(|_| State::Unknown)? {
            let path = item.map_err(|_| State::Unknown)?.path();
            if path.extension().is_none_or(|suffix| suffix != "xcscheme") {
                continue;
            }
            let name = path.file_stem().and_then(|s| s.to_str());
            if policy == Policy::Build && required.is_some_and(|needed| name != Some(needed)) {
                continue;
            }
            let Some(name) = name.filter(|s| display_name(s)) else {
                invalid = true;
                continue;
            };
            if required.is_some_and(|needed| needed != name) {
                continue;
            }
            let canonical = within(root, &path).ok();
            if let Some(path) = canonical.filter(|p| {
                xml(p).is_some_and(|xml| xml_events(&xml, b"Scheme", |_| Some(())).is_some())
            }) {
                result.push(SchemeFile {
                    name: name.to_owned(),
                    owner: base,
                    path,
                });
            } else {
                invalid = true;
            }
        }
    }
    if invalid {
        Err(State::Unknown)
    } else if result.is_empty() {
        Err(State::Fail)
    } else {
        Ok(result)
    }
}

fn xml_events(
    text: &str,
    expected: &[u8],
    mut visit: impl FnMut(&quick_xml::events::Event<'_>) -> Option<()>,
) -> Option<()> {
    use quick_xml::{Reader, events::Event};
    let mut reader = Reader::from_str(text);
    reader.config_mut().check_comments = true;
    let mut depth = 0usize;
    let mut found = false;
    loop {
        let event = reader.read_event().ok()?;
        match &event {
            Event::Start(e) | Event::Empty(e) if depth == 0 => {
                if found || e.name().as_ref() != expected {
                    return None;
                }
                found = true;
                if matches!(event, Event::Start(_)) {
                    depth += 1;
                }
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.checked_sub(1)?,
            Event::Text(text) if depth == 0 && !text.iter().all(u8::is_ascii_whitespace) => {
                return None;
            }
            Event::DocType(_) => return None,
            Event::Eof => return (found && depth == 0).then_some(()),
            _ => (),
        }
        visit(&event)?;
    }
}

fn workspace(root: &Path, ws: &Path, policy: Policy) -> Option<Vec<PathBuf>> {
    use quick_xml::events::Event;
    let text = xml(&within(root, &ws.join("contents.xcworkspacedata")).ok()?)?;
    let mut groups = vec![Some(ws.parent()?.to_owned())];
    let mut members = BTreeSet::new();
    xml_events(&text, b"Workspace", |event| {
        match event {
            Event::Start(e) | Event::Empty(e)
                if matches!(e.name().as_ref(), b"Group" | b"FileRef") =>
            {
                let is_group = e.name().as_ref() == b"Group";
                let mut path = None;
                for attr in e.attributes() {
                    let attr = attr.ok()?;
                    if attr.key.as_ref() != b"location" {
                        continue;
                    }
                    let location = attr.unescape_value().ok()?;
                    if let Some((kind, rest)) = location.split_once(':') {
                        let tail = Path::new(rest);
                        let usable = !tail.is_absolute()
                            && !rest.contains(['$', '~', '\\'])
                            && !rest.chars().any(char::is_control);
                        let base = match kind {
                            "group" => groups.last()?.as_deref(),
                            "container" => ws.parent(),
                            _ => None,
                        };
                        if usable {
                            path = if policy == Policy::Build
                                && !is_group
                                && kind == "self"
                                && rest.is_empty()
                                && ws
                                    .file_name()
                                    .is_some_and(|name| name == "project.xcworkspace")
                            {
                                ws.parent()
                                    .filter(|p| bundle_type(p) == Some("xcodeproj"))
                                    .map(Path::to_owned)
                            } else {
                                let Some(lexical) = base.map(|base| base.join(tail)) else {
                                    if policy == Policy::Build {
                                        return None;
                                    }
                                    continue;
                                };
                                let canonical = within(root, &lexical).ok();
                                if policy == Policy::Build
                                    && (bundle_type(&lexical) == Some("xcworkspace")
                                        || canonical.as_deref().is_some_and(|p| {
                                            bundle_type(p) == Some("xcworkspace")
                                                || (bundle_type(&lexical).is_some()
                                                    && bundle_type(&lexical) != bundle_type(p))
                                        }))
                                {
                                    return None;
                                }
                                canonical
                            };
                        }
                    }
                }
                if policy == Policy::Build {
                    let path = path.as_ref()?;
                    let verified = if is_group || bundle_type(path) == Some("xcodeproj") {
                        path.is_dir()
                    } else {
                        path.is_file()
                    };
                    if !verified {
                        return None;
                    }
                }
                if is_group && matches!(event, Event::Start(_)) {
                    groups.push(path);
                } else if !is_group
                    && let Some(path) = path
                    && bundle_type(&path) == Some("xcodeproj")
                {
                    members.insert(path);
                }
            }
            Event::End(e) if e.name().as_ref() == b"Group" => {
                groups.pop()?;
            }
            _ => (),
        }
        Some(())
    })?;
    if policy == Policy::Build && members.is_empty() {
        return None;
    }
    Some(members.into_iter().collect())
}

fn pbx_payload(
    root: &Path,
    path: &Path,
    plist: &mut impl FnMut(&Path) -> Option<Value>,
) -> Option<Value> {
    let file = within(root, &path.join("project.pbxproj")).ok()?;
    if !file.is_file() {
        return None;
    }
    plist(&file)
}

fn pbx(
    root: &Path,
    path: &Path,
    plist: &mut impl FnMut(&Path) -> Option<Value>,
) -> Option<Vec<Target>> {
    let data = pbx_payload(root, path, plist)?;
    pbx_targets(path, &data)
}

fn pbx_targets(path: &Path, data: &Value) -> Option<Vec<Target>> {
    let objects = data.get("objects")?.as_object()?;
    let get = |key: &Value| objects.get(key.as_str()?);
    let mut targets = Vec::new();
    for item in objects.values().filter(|v| {
        v["isa"] == "PBXNativeTarget" && v["productType"] == "com.apple.product-type.application"
    }) {
        let Some(name) = item["name"].as_str() else {
            continue;
        };
        let mut target = Target {
            name: name.to_owned(),
            ..Target::default()
        };
        let configs = get(&item["buildConfigurationList"])
            .and_then(|v| v["buildConfigurations"].as_array())?;
        for cfg in configs {
            let config = get(cfg)?;
            let settings = Settings::deserialize(&config["buildSettings"]).ok()?;
            if let Some(base) = get(&config["baseConfigurationReference"]) {
                let relative_path = base["path"]
                    .as_str()
                    .map(Path::new)
                    .filter(|path| relative(path));
                if let Some(p) = relative_path {
                    if base["sourceTree"] == "SOURCE_ROOT" {
                        target.base_configs.push(path.parent()?.join(p));
                    } else if base["sourceTree"] == "<group>" {
                        if let Some(resolved) = pbx_group(
                            objects,
                            &config["baseConfigurationReference"],
                            p,
                            path.parent()?,
                            0,
                        ) {
                            target.base_configs.push(resolved);
                        } else {
                            target.base_configs.push(PathBuf::new());
                        }
                    } else {
                        target.base_configs.push(PathBuf::new());
                    }
                } else {
                    target.base_configs.push(PathBuf::new());
                }
            }
            target.settings.push(settings);
        }
        if let Some(deps) = item["packageProductDependencies"].as_array() {
            for dep in deps.iter().filter_map(get) {
                if let Some(name) = dep["productName"].as_str() {
                    target.packages.push(name.to_owned());
                }
                if let Some(url) = get(&dep["package"]).and_then(|v| v["repositoryURL"].as_str()) {
                    target.packages.push(url.to_owned());
                }
            }
        }
        targets.push(target);
    }
    Some(targets)
}

pub(crate) fn pbx_group(
    objects: &serde_json::Map<String, Value>,
    id: &Value,
    tail: &Path,
    root: &Path,
    depth: usize,
) -> Option<PathBuf> {
    if depth >= 16 {
        return None;
    }
    let mut parents = objects.iter().filter(|(_, v)| {
        v["isa"] == "PBXGroup"
            && v["children"]
                .as_array()
                .is_some_and(|children| children.contains(id))
    });
    let Some((id, group)) = parents.next() else {
        return Some(root.join(tail));
    };
    if parents.next().is_some() {
        return None;
    }
    let tail = if let Some(p) = group["path"].as_str() {
        let p = Path::new(p);
        if !relative(p) {
            return None;
        }
        p.join(tail)
    } else {
        tail.to_owned()
    };
    match group["sourceTree"].as_str()? {
        "SOURCE_ROOT" => Some(root.join(tail)),
        "<group>" => pbx_group(objects, &Value::String(id.clone()), &tail, root, depth + 1),
        _ => None,
    }
}

fn package_matches(package: &str, names: &[&str]) -> bool {
    let suffix = package
        .rsplit('/')
        .next()
        .unwrap_or(package)
        .trim_end_matches(".git");
    names.iter().any(|name| name.eq_ignore_ascii_case(suffix))
}

fn ios_platform(s: &str) -> bool {
    matches!(s, "iOS" | "iphoneos" | "iphonesimulator")
}
fn ios_target(target: &Target) -> bool {
    target.platform.as_deref().is_some_and(ios_platform)
        || target.settings.iter().any(|s| {
            s.sdkroot.as_deref().is_some_and(ios_platform)
                || s.supported_platforms.as_ref().is_some_and(|p| match p {
                    Words::Text(s) => s.split_whitespace().any(ios_platform),
                    Words::List(s) => s.iter().any(|p| ios_platform(p)),
                })
        })
}

fn pick(targets: Vec<Target>, name: Option<&str>) -> Result<Option<Target>, ()> {
    let mut candidates = targets.into_iter().filter(|target| {
        name.is_some_and(|n| n == target.name) || (name.is_none() && ios_target(target))
    });
    let first = candidates.next();
    if candidates.next().is_some() {
        Err(())
    } else {
        Ok(first)
    }
}

fn gen_target(
    spec: Gen,
    root: &Path,
    pin: Option<&str>,
) -> (Result<Option<Target>, ()>, Option<Scalar>) {
    let targets = spec
        .targets
        .into_iter()
        .filter(|(_, t)| t.kind == "application")
        .map(|(name, t)| {
            let mut packages = Vec::new();
            for dep in t.dependencies {
                if let Some(package) = dep.package {
                    if let Some(url) = spec.packages.get(&package).and_then(|p| p.url.as_ref()) {
                        packages.push(url.clone());
                    }
                    packages.push(package);
                }
                packages.extend(dep.product);
            }
            let mut settings = vec![t.settings.base.unwrap_or_default(), t.settings.direct];
            settings.extend(
                t.settings
                    .configs
                    .into_iter()
                    .flat_map(BTreeMap::into_values),
            );
            let base_configs = t
                .config_files
                .into_values()
                .map(|p| {
                    if relative(Path::new(&p)) {
                        root.join(p)
                    } else {
                        PathBuf::new()
                    }
                })
                .collect();
            Target {
                name,
                settings,
                deployment: t.deployment_target,
                platform: Some(t.platform),
                packages,
                base_configs,
                entitlements: t.entitlements.properties,
            }
        })
        .collect::<Vec<_>>();
    let selected = if pin.is_none() && targets.len() == 1 {
        Ok(targets.into_iter().next())
    } else {
        pick(targets, pin)
    };
    (
        selected,
        spec.options
            .deployment_target
            .into_iter()
            .find_map(|(k, v)| (k == "iOS").then_some(v)),
    )
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Package {
    dependencies: BTreeMap<String, String>,
    dev_dependencies: BTreeMap<String, String>,
    scripts: BTreeMap<String, String>,
    engines: BTreeMap<String, String>,
    package_manager: Option<String>,
}

fn package(root: &Path, site: &Path) -> Option<Package> {
    serde_json::from_str(&read(&within(root, &site.join("package.json")).ok()?).ok()?).ok()
}
fn astro(package: &Package) -> bool {
    package
        .dependencies
        .get("astro")
        .or_else(|| package.dev_dependencies.get("astro"))
        .is_some_and(|s| !s.trim().is_empty())
}

const CLOUDFLARE_CONFIGS: [&str; 4] = [
    "cloudflare.config.ts",
    "wrangler.toml",
    "wrangler.json",
    "wrangler.jsonc",
];

fn cloudflare_config_present(root: &Path, website: Option<&Website>) -> bool {
    if let Some(path) = website.and_then(|w| w.config.as_deref()) {
        return declared(root, path).is_ok_and(|p| p.is_file());
    }
    let paths = match website.and_then(|w| w.path.as_deref()) {
        Some(path) => [Some(path), None],
        None => [Some("website"), Some("web")],
    };
    paths.into_iter().flatten().any(|path| {
        declared(root, path).is_ok_and(|site| {
            package(root, &site).is_some_and(|p| astro(&p))
                && CLOUDFLARE_CONFIGS
                    .iter()
                    .any(|name| within(root, &site.join(name)).is_ok_and(|p| p.is_file()))
        })
    })
}

fn site(
    root: &Path,
    website: Option<Website>,
    rows: &mut Vec<Finding>,
) -> (bool, bool, bool, Option<String>, bool) {
    let (found, unsafe_path) = select_site(root, website.as_ref());
    let explicit = website.unwrap_or_default();
    let (site, p) = match found {
        Ok(pair) => pair,
        Err(status) => {
            row(
                rows,
                "website",
                status,
                status != State::Skipped,
                if status == State::Skipped {
                    "No attached Astro site declared."
                } else {
                    "Attached Astro site could not be verified."
                },
            );
            return (
                status != State::Skipped,
                false,
                false,
                explicit.worker,
                unsafe_path,
            );
        }
    };
    let competing = [
        "yarn.lock",
        "pnpm-lock.yaml",
        "bun.lock",
        "bun.lockb",
        "deno.lock",
    ]
    .iter()
    .any(|name| present(&site.join(name)) || present(&root.join(name)));
    let npm_lock = present(&site.join("package-lock.json"));
    let npm = match &p.package_manager {
        Some(s) => s
            .strip_prefix("npm@")
            .is_some_and(|suffix| !suffix.is_empty()),
        None => npm_lock || !competing,
    };
    let build = p.scripts.get("build").is_some_and(|s| !s.trim().is_empty());
    let config = ["astro.config.mjs", "astro.config.js", "astro.config.ts"]
        .iter()
        .filter(|n| within(root, &site.join(n)).is_ok_and(|p| p.is_file()))
        .count();
    let engine = p.engines.get("node").filter(|s| {
        !s.is_empty()
            && s.len() <= 80
            && s.bytes()
                .all(|b| b.is_ascii_digit() || b".* <>=~^|-xX".contains(&b))
    });
    let state = if !build {
        State::Fail
    } else if !npm || config > 1 {
        State::Unknown
    } else {
        State::Pass
    };
    let mut msg = if state == State::Pass {
        format!(
            "Attached Astro site has an npm build script; Astro config {}.",
            if config == 1 {
                "present"
            } else {
                "not declared"
            }
        )
    } else {
        "Attached Astro build or npm layout could not be verified.".into()
    };
    if let Some(engine) = engine {
        msg.push_str(&format!(" Declared Node range: {engine}."));
    }
    row(rows, "website", state, true, msg);
    let cf = if let Some(path) = explicit.config.and_then(nonempty) {
        if declared(root, &path).is_ok_and(|p| p.is_file() && fs::File::open(p).is_ok()) {
            State::Pass
        } else {
            State::Fail
        }
    } else {
        let mut present_count = 0;
        let mut valid_count = 0;
        for name in CLOUDFLARE_CONFIGS {
            let path = site.join(name);
            if present(&path) {
                present_count += 1;
                if within(root, &path).is_ok_and(|p| p.is_file() && fs::File::open(p).is_ok()) {
                    valid_count += 1;
                }
            }
        }
        match (present_count, valid_count) {
            (0, _) => State::Skipped,
            (1, 1) => State::Pass,
            (1, _) => State::Fail,
            _ => State::Unknown,
        }
    };
    let domain = explicit.domain.as_deref().filter(|s| bundle_id(s));
    let unsafe_domain = explicit
        .domain
        .as_ref()
        .is_some_and(|s| !s.is_empty() && domain.is_none());
    if cf != State::Skipped || explicit.worker.is_some() || domain.is_some() {
        row(
            rows,
            "website_config",
            cf,
            matches!(cf, State::Fail | State::Unknown),
            if cf == State::Pass {
                "Local Cloudflare configuration is present; no deployment was checked."
            } else {
                "Cloudflare configuration file was not verified."
            },
        );
    }
    (
        true,
        npm,
        cf == State::Pass,
        explicit.worker,
        unsafe_domain || matches!(cf, State::Fail | State::Unknown),
    )
}

#[derive(PartialEq, Eq)]
pub enum Secret {
    Safe,
    Missing,
    Unsafe,
}

pub fn secret(path: &Path) -> Secret {
    // Refuse symlinks in ancestors as well as the leaf.
    for parent in path.ancestors().skip(1) {
        match parent.symlink_metadata() {
            Ok(meta) if meta.is_dir() => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Secret::Missing,
            _ => return Secret::Unsafe,
        }
    }
    match path.symlink_metadata() {
        Ok(meta)
            if meta.is_file()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.mode() & 0o077 == 0 =>
        {
            Secret::Safe
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Secret::Missing,
        _ => Secret::Unsafe,
    }
}

pub fn asc_config(base: &Path) -> PathBuf {
    base.join(".asc/config.json")
}

fn credentials(root: &Path, studio: &Studio, service: &[Integration; 7], rows: &mut Vec<Finding>) {
    let enabled = |s: Service| service[s as usize].selection == Selection::Enabled;
    if ![
        Service::Asc,
        Service::RevenueCat,
        Service::Sentry,
        Service::PostHog,
        Service::Cloudflare,
        Service::CloudKit,
    ]
    .into_iter()
    .any(enabled)
    {
        row(
            rows,
            "credentials",
            State::Skipped,
            false,
            "No applicable credential inputs declared.",
        );
        return;
    }
    let mut paths = vec![root.join(".envrc")];
    let mut unsafe_path = false;
    let mut add = |path: &Path| {
        if path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
        {
            paths.push(path.to_owned());
        } else if relative(path) {
            paths.push(root.join(path));
        } else {
            unsafe_path = true;
        }
    };
    if let Some(path) = &studio.shared_env_file {
        add(path);
    }
    if enabled(Service::Asc)
        && let Some(path) = &studio.asc_private_key_path
    {
        add(path);
    }
    if enabled(Service::RevenueCat)
        && let Some(path) = &studio.apple_iap_key_path
    {
        add(path);
    }
    if enabled(Service::Asc) {
        paths.push(asc_config(root));
    }
    let mut counters = [0; 3];
    for path in paths {
        counters[secret(&path) as usize] += 1;
    }
    let mut names = Vec::new();
    for (svc, keys) in [
        (Service::RevenueCat, &["RC_API_KEY", "RC_PROJECT_ID"][..]),
        (
            Service::Sentry,
            &["SENTRY_AUTH_TOKEN", "SENTRY_ORG", "SENTRY_PROJECT"],
        ),
        (
            Service::PostHog,
            &["POSTHOG_CLI_TOKEN", "POSTHOG_PROJECT_ID"],
        ),
        (Service::Cloudflare, &["CLOUDFLARE_API_TOKEN"]),
        (Service::CloudKit, &["CKTOOL_MANAGEMENT_TOKEN"]),
    ] {
        if enabled(svc) {
            names.extend(
                keys.iter()
                    .copied()
                    .filter(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty())),
            );
        }
    }
    let status = if unsafe_path || counters[2] > 0 {
        State::Warn
    } else {
        State::Pass
    };
    row(
        rows,
        "credentials",
        status,
        false,
        format!(
            "Credential metadata only: {} safe, {} absent, {} unsafe; inherited names present: {}.",
            counters[0],
            counters[1],
            counters[2] + usize::from(unsafe_path),
            if names.is_empty() {
                "none".into()
            } else {
                names.join(", ")
            }
        ),
    );
}

fn local_configs(
    root: &Path,
    base: BTreeSet<&PathBuf>,
    expects_sdk: bool,
    rows: &mut Vec<Finding>,
    mut committed: impl FnMut(&Path) -> Option<String>,
) {
    let mut state = State::Skipped;
    let mut mandatory = false;
    let mut unknown =
        "Base XCConfig path is missing, outside the project or not an .xcconfig file.";
    let rank = |s| match s {
        State::Fail => 4,
        State::Unknown => 3,
        State::Warn => 2,
        State::Pass => 1,
        _ => 0,
    };
    let mut update = |s| {
        if rank(s) > rank(state) {
            state = s;
        }
    };
    for path in base {
        let Some(path) = within(root, path).ok() else {
            update(State::Unknown);
            continue;
        };
        // Never read an untracked or ignored override, even if directly referenced.
        if path.extension().is_none_or(|ext| ext != "xcconfig") {
            update(State::Unknown);
            continue;
        }
        let Some(text) = committed(&path) else {
            unknown = "Cannot read the base XCConfig from Git HEAD. Check Git access and the committed non-secret base file. Uncommitted or ignored contents are not inspected.";
            update(State::Unknown);
            continue;
        };
        update(State::Pass);
        for line in text.lines() {
            let trimmed = line.trim_start();
            let (optional, rest) = if let Some(rest) = trimmed.strip_prefix("#include?") {
                (true, rest)
            } else if let Some(rest) = trimmed.strip_prefix("#include") {
                (false, rest)
            } else {
                continue;
            };
            mandatory |= !optional;
            let Some(include) = rest
                .trim_start()
                .strip_prefix('"')
                .and_then(|s| s.split_once('"'))
                .map(|(path, _)| Path::new(path))
                .filter(|path| relative(path))
            else {
                unknown = "Use a quoted, literal relative #include or #include? path in the committed base XCConfig.";
                update(State::Unknown);
                continue;
            };
            let parent = path.parent().expect("resolved base has parent");
            match secret(&parent.join(include)) {
                Secret::Safe => (),
                Secret::Unsafe if !optional => update(State::Fail),
                Secret::Unsafe => update(State::Warn),
                Secret::Missing if !optional => update(State::Fail),
                Secret::Missing if expects_sdk => update(State::Warn),
                Secret::Missing => (),
            }
        }
    }
    row(
        rows,
        "local_config",
        state,
        matches!(state, State::Fail | State::Unknown) || (state == State::Pass && mandatory),
        match state {
            State::Pass => "Base XCConfig inspected; local include values were not read.",
            State::Skipped => "No base XCConfig references declared.",
            State::Fail => "A mandatory local XCConfig include is missing or unsafe.",
            State::Warn => "An optional local XCConfig include is missing or unsafe.",
            _ => unknown,
        },
    );
}

fn integration(
    toggle: Option<bool>,
    evidence: bool,
    values: impl IntoIterator<Item = String>,
    validate: impl Fn(&str) -> bool,
    ids: impl IntoIterator<Item = String>,
) -> Integration {
    let mut invalid = false;
    let binding = reconcile(values.into_iter().filter_map(nonempty).filter(|v| {
        let good = validate(v);
        invalid |= !good;
        good
    }));
    let id = reconcile(ids.into_iter().filter_map(nonempty).filter(|v| {
        let good = numeric(v);
        invalid |= !good;
        good
    }));
    let positive = evidence || matches!(&binding, Ok(Some(_))) || matches!(&id, Ok(Some(_)));
    let conflict =
        invalid || binding.is_err() || id.is_err() || (positive && toggle == Some(false));
    let selection = if positive || conflict || toggle == Some(true) {
        Selection::Enabled
    } else if toggle == Some(false) {
        Selection::Disabled
    } else {
        Selection::Undeclared
    };
    Integration {
        selection,
        binding: binding.ok().flatten(),
        id: id.ok().flatten(),
        conflict,
    }
}

pub fn inspect(
    root: &Path,
    explicit: Option<&Path>,
    home: Option<&Path>,
    plist: impl FnMut(&Path) -> Option<Value>,
    committed: impl FnMut(&Path) -> Option<String>,
) -> Project {
    inspect_documents(
        root,
        explicit,
        documents(root, home, true),
        plist,
        Some(committed),
    )
}

fn inspect_documents(
    root: &Path,
    explicit: Option<&Path>,
    (settings, context, spec, documents_error): (Loaded, Context, Gen, Option<String>),
    mut plist: impl FnMut(&Path) -> Option<Value>,
    committed: Option<impl FnMut(&Path) -> Option<String>>,
) -> Project {
    let mut rows = Vec::new();
    row(
        &mut rows,
        "root",
        State::Pass,
        true,
        "Project root selected.",
    );
    for (id, name) in [("agents", "AGENTS.md"), ("context", "PROJECT_CONTEXT.yaml")] {
        let exists = present(&root.join(name));
        row(
            &mut rows,
            id,
            if exists { State::Pass } else { State::Skipped },
            false,
            format!("{name} {}.", if exists { "present" } else { "not present" }),
        );
    }
    let options_error = settings
        .as_ref()
        .err()
        .cloned()
        .or_else(|| documents_error.as_deref().map(invalid_documents));
    let mut invalid = options_error.is_some();
    let (Pins { studio, app }, toggles) = settings.unwrap_or_default();
    let apple_evidence = manifest::apple_evidence(&app);
    let revenuecat_evidence = manifest::revenuecat_evidence(&app);
    let workflow = studio.workflow_file.clone().and_then(nonempty);
    let workflow_status = match declared(root, workflow.as_deref().unwrap_or("indiehacker.md")) {
        Ok(p) if p.is_file() && fs::File::open(&p).is_ok() => State::Pass,
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            invalid = true;
            State::Fail
        }
        _ if workflow.is_some() => State::Fail,
        _ => State::Warn,
    };
    row(
        &mut rows,
        "workflow",
        workflow_status,
        workflow.is_some() || workflow_status == State::Fail,
        if workflow_status == State::Pass {
            "Canonical workflow file is present."
        } else {
            "Canonical workflow file is missing or unsafe."
        },
    );
    let target_name = app.app_target.and_then(nonempty);
    let selected = bundle(
        root,
        explicit,
        app.xcode_project_or_workspace,
        spec.name.clone(),
        Policy::Doctor,
    )
    .map_err(|error| match error {
        BundleError::Unreadable | BundleError::Ambiguous => State::Unknown,
        _ => State::Fail,
    });
    if selected == Err(State::Fail) && explicit.is_some() {
        invalid = true;
    }
    let scheme_pin = app.scheme.and_then(nonempty);
    if scheme_pin.as_ref().is_some_and(|s| !display_name(s)) {
        invalid = true;
    }
    let gen_scheme =
        (spec.schemes.len() == 1).then(|| spec.schemes.keys().next().expect("one scheme").clone());
    if scheme_pin
        .as_ref()
        .zip(gen_scheme.as_ref())
        .is_some_and(|(a, b)| a != b)
    {
        invalid = true;
    }
    if studio.migrated {
        invalid |= !manifest::locale_matches(
            app.primary_locale.as_deref(),
            spec.options.development_language.as_deref(),
        );
    }
    let (generated, gen_min) = gen_target(spec, root, target_name.as_deref());
    let mut identity_unknown = generated.is_err();
    let mut generated = generated.ok().flatten();
    let platforms_pin = app
        .supported_platforms
        .map(Words::set)
        .filter(|s| !s.is_empty());
    let mut native = platforms_pin
        .as_ref()
        .is_none_or(|p| p.iter().any(|s| ios_platform(s)));
    if generated
        .as_ref()
        .and_then(|t| t.platform.as_deref())
        .is_some_and(|p| !p.is_empty() && !ios_platform(p))
    {
        native = false;
    }
    let mut static_target = None;
    let mut verified_bundle = None;
    let mut xcode_status = selected.as_ref().err().copied().unwrap_or(State::Unknown);
    if native && let Ok(path) = &selected {
        match bundle_type(path) {
            Some("xcodeproj") if path.is_dir() => {
                if within(root, &path.join("project.pbxproj"))
                    .is_ok_and(|p| p.is_file() && fs::File::open(p).is_ok())
                {
                    xcode_status = State::Pass;
                    verified_bundle = Some(path.clone());
                    if let Some(targets) = pbx(root, path, &mut plist) {
                        if generated.is_none()
                            && target_name.is_none()
                            && targets.len() == 1
                            && !ios_target(&targets[0])
                            && targets[0]
                                .settings
                                .iter()
                                .any(|s| s.sdkroot.is_some() || s.supported_platforms.is_some())
                        {
                            native = false;
                        }
                        let pin = target_name
                            .as_deref()
                            .or(generated.as_ref().map(|t| t.name.as_str()));
                        match pick(targets, pin) {
                            Ok(target) => static_target = target,
                            Err(()) => identity_unknown = true,
                        }
                    }
                } else {
                    xcode_status = State::Fail;
                }
            }
            Some("xcworkspace") if path.is_dir() => {
                if let Some(members) = workspace(root, path, Policy::Doctor) {
                    let pin = target_name
                        .as_deref()
                        .or(generated.as_ref().map(|t| t.name.as_str()));
                    let mut found = Vec::new();
                    for member in members {
                        if let Some(targets) = pbx(root, &member, &mut plist) {
                            match pick(targets, pin) {
                                Ok(Some(target)) => found.push((member, target)),
                                Err(()) => identity_unknown = true,
                                Ok(None) => (),
                            }
                        }
                    }
                    if let [(member, target)] = found.as_mut_slice() {
                        xcode_status = State::Pass;
                        verified_bundle = Some(std::mem::take(member));
                        static_target = Some(std::mem::take(target));
                    } else {
                        identity_unknown = true;
                    }
                } else {
                    xcode_status = State::Fail;
                }
            }
            _ => xcode_status = State::Fail,
        }
    }
    if generated.is_none() && static_target.as_ref().is_some_and(|t| !ios_target(t)) {
        native = false;
    }
    let mut identifiers: Vec<_> = [app.bundle_id, context.bundle_id]
        .into_iter()
        .flatten()
        .filter_map(nonempty)
        .collect();
    let mut mins: Vec<_> = [
        app.deployment_target,
        gen_min,
        context.minimum_ios,
        generated.as_mut().and_then(|t| t.deployment.take()),
    ]
    .into_iter()
    .flatten()
    .map(Scalar::text)
    .filter_map(nonempty)
    .collect();
    let mut platforms: Vec<_> = platforms_pin.into_iter().collect();
    let mut ent_paths = Vec::new();
    let mut teams: Vec<_> = app
        .apple_team_override
        .or_else(|| studio.apple_development_team.clone())
        .into_iter()
        .collect();
    if let Some(target) = &generated {
        teams.extend(
            target
                .settings
                .iter()
                .filter_map(|s| literal_settings(s.development_team.clone())),
        );
        identifiers.extend(
            target
                .settings
                .iter()
                .filter_map(|s| literal_settings(s.product_bundle_identifier.clone())),
        );
        mins.extend(
            target
                .settings
                .iter()
                .filter_map(|s| scalar_text(s.iphoneos_deployment_target.as_ref())),
        );
        platforms.extend(
            target
                .settings
                .iter()
                .filter_map(|s| valid_platforms(s.supported_platforms.as_ref())),
        );
        ent_paths.extend(
            target
                .settings
                .iter()
                .filter_map(|s| literal_settings(s.code_sign_entitlements.clone())),
        );
    }
    if let Some(target) = &static_target {
        if studio.migrated {
            indicators(
                &mut teams,
                static_field(&target.settings, |s| {
                    literal_settings(s.development_team.clone())
                }),
                &mut invalid,
            );
        }
        indicators(
            &mut identifiers,
            static_field(&target.settings, |s| {
                literal_settings(s.product_bundle_identifier.clone())
            }),
            &mut invalid,
        );
        indicators(
            &mut mins,
            static_field(&target.settings, |s| {
                scalar_text(s.iphoneos_deployment_target.as_ref())
            }),
            &mut invalid,
        );
        indicators(
            &mut platforms,
            static_field(&target.settings, |s| {
                valid_platforms(s.supported_platforms.as_ref())
            }),
            &mut invalid,
        );
        let paths = target
            .settings
            .iter()
            .filter_map(|s| literal_settings(s.code_sign_entitlements.clone()));
        let before = ent_paths.len();
        ent_paths.extend(paths);
        if ent_paths.len() != before + target.settings.len() {
            // Partial settings cannot establish a binding; keep conflicts visible.
            invalid |= reconcile(ent_paths[before..].iter()).is_err();
            ent_paths.truncate(before);
        }
    }
    if studio.migrated {
        invalid |= teams.iter().any(|id| !manifest::team_id(id)) || reconcile(teams).is_err();
    }
    invalid |= identifiers.iter().any(|id| !bundle_id(id));
    let id = chosen(
        identifiers.into_iter().filter(|id| bundle_id(id)),
        &mut invalid,
    );
    let mins = mins.into_iter().map(|s| version(&s)).collect::<Vec<_>>();
    invalid |= mins.iter().any(Option::is_none);
    let minimum = chosen(mins.into_iter().flatten(), &mut invalid);
    // iOS as a family does not constrain simulator/device support.
    platforms.retain(|p| p.len() != 1 || !p.contains("iOS"));
    let platform_set = chosen(platforms, &mut invalid);
    let sim = platform_set.as_ref().map(|p| p.contains("iphonesimulator"));
    if platform_set.is_some_and(|p| !p.iter().any(|s| ios_platform(s))) {
        native = false;
    }
    row(
        &mut rows,
        "platform",
        if native { State::Pass } else { State::Unknown },
        true,
        if native {
            "Native iOS diagnostics selected."
        } else {
            "Declared platform is not supported by this release."
        },
    );
    identity_unknown |= target_name.is_some() && generated.is_none() && static_target.is_none();
    let identity = native
        && !identity_unknown
        && id.is_some()
        && minimum.is_some()
        && (generated.is_some() || static_target.is_some());
    row(
        &mut rows,
        "identity",
        if !native {
            State::Skipped
        } else if identity {
            State::Pass
        } else {
            State::Unknown
        },
        native,
        if identity {
            "iOS application identity and deployment target resolved."
        } else {
            "A unique iOS application identity and deployment target were not verified."
        },
    );
    if !native {
        xcode_status = State::Skipped;
    }
    row(
        &mut rows,
        "xcode",
        xcode_status,
        native,
        if xcode_status == State::Pass {
            "Xcode bundle and project file verified."
        } else {
            "Xcode bundle or application project was not verified."
        },
    );
    let scheme_result = if native {
        selected.as_ref().map_err(|s| *s).and_then(|p| {
            schemes(
                root,
                p,
                verified_bundle.as_deref(),
                scheme_pin.as_deref().or(gen_scheme.as_deref()),
            )
        })
    } else {
        Err(State::Skipped)
    };
    match scheme_result {
        Ok(names) => row(
            &mut rows,
            "schemes",
            State::Pass,
            true,
            format!("Verified shared Xcode schemes: {}.", names.join(", ")),
        ),
        Err(state) => row(
            &mut rows,
            "schemes",
            state,
            native,
            "Required shared Xcode scheme was not verified.",
        ),
    }
    let (website, npm, cloudflare, worker, bad_site) = site(root, context.website, &mut rows);
    invalid |= bad_site;
    let mut entitlements = generated
        .as_mut()
        .map(|t| std::mem::take(&mut t.entitlements))
        .unwrap_or_default();
    // Debug and Release may name different files (Development vs Production).
    // Reconcile service and container identity, not just the filenames.
    ent_paths.sort_unstable();
    ent_paths.dedup();
    let mut observed = false;
    for path in ent_paths {
        let Some(e) = declared(root, &path)
            .ok()
            .filter(|p| p.is_file())
            .and_then(|p| plist(&p))
            .and_then(|value| serde_json::from_value::<Entitlements>(value).ok())
        else {
            invalid = true;
            break;
        };
        if (observed || !entitlements.services.is_empty()) && entitlements.services != e.services
            || (observed || !entitlements.containers.is_empty())
                && entitlements.containers != e.containers
        {
            invalid = true;
            break;
        }
        entitlements = e;
        observed = true;
    }
    let has_package = |names: &[&str]| {
        generated
            .iter()
            .chain(static_target.iter())
            .flat_map(|t| &t.packages)
            .any(|package| package_matches(package, names))
    };
    let [asc, rc, sentry, posthog, cf, ck, aso] = toggles.values();
    let service = context.services;
    #[derive(Default, Deserialize)]
    struct RcFile {
        project_id: Option<String>,
    }
    let mut rc_invalid = false;
    let rc_file: RcFile = document(
        root,
        ".revenuecat.json",
        |s| serde_json::from_str(s).ok(),
        &mut rc_invalid,
    );
    let sentry_pin = match (
        studio.sentry_org.as_deref(),
        app.sentry_project_slug.and_then(nonempty),
    ) {
        (Some(org), Some(slug)) if !org.is_empty() => Some(format!("{org}/{slug}")),
        (_, Some(_)) => {
            invalid = true;
            None
        }
        _ => None,
    };
    let cloud_service = entitlements.services.iter().any(|s| s == "CloudKit");
    let cloud_pin = app.cloudkit_container_id.and_then(nonempty);
    let cloud_context = service
        .cloudkit
        .and_then(|s| s.container)
        .and_then(nonempty);
    let mut cloud_binding = integration(
        ck,
        cloud_service,
        cloud_pin
            .into_iter()
            .chain(cloud_context)
            .chain(entitlements.containers.iter().cloned()),
        |s| s.starts_with("iCloud.") && bundle_id(s),
        [],
    );
    if !cloud_service
        || !entitlements
            .containers
            .iter()
            .any(|s| Some(s) == cloud_binding.binding.as_ref())
    {
        cloud_binding.binding = None;
    }
    let mut integrations = [
        integration(
            asc,
            apple_evidence,
            [
                app.asc_app_id,
                service.app_store_connect.and_then(|s| s.app_id),
            ]
            .into_iter()
            .flatten()
            .map(Scalar::text),
            numeric,
            [],
        ),
        integration(
            rc,
            revenuecat_evidence || has_package(&["RevenueCat", "purchases-ios"]),
            [
                app.revenuecat_project_id,
                service.revenuecat.and_then(|s| s.project),
                rc_file.project_id,
            ]
            .into_iter()
            .flatten(),
            revenuecat,
            [],
        ),
        integration(
            sentry,
            has_package(&["Sentry", "sentry-cocoa"]),
            [
                sentry_pin,
                service.sentry.as_ref().and_then(|s| s.project.clone()),
            ]
            .into_iter()
            .flatten(),
            selector,
            [
                app.sentry_project_id,
                service.sentry.and_then(|s| s.project_id),
            ]
            .into_iter()
            .flatten()
            .map(Scalar::text),
        ),
        integration(
            posthog,
            app.posthog_org_id.is_some()
                || app.posthog_host_override.is_some()
                || has_package(&["PostHog", "posthog-ios"]),
            app.posthog_project_id.map(Scalar::text).into_iter().chain(
                service
                    .posthog
                    .and_then(|s| s.project)
                    .and_then(nonempty)
                    .map(|s| s.split_whitespace().next().unwrap_or_default().to_owned()),
            ),
            numeric,
            [],
        ),
        integration(
            cf,
            cloudflare
                || [app.cloudflare_account_id, app.cloudflare_zone_id]
                    .into_iter()
                    .flatten()
                    .filter_map(nonempty)
                    .any(|s| literal(&s)),
            [app.cloudflare_worker_name, worker].into_iter().flatten(),
            literal,
            [],
        ),
        cloud_binding,
        integration(aso, false, [], literal, []),
    ];
    integrations[Service::RevenueCat as usize].conflict |= rc_invalid;
    invalid |= integrations.iter().any(|s| s.conflict);
    if let Some(committed) = committed {
        let base = generated
            .iter()
            .chain(static_target.iter())
            .flat_map(|t| &t.base_configs)
            .collect();
        local_configs(
            root,
            base,
            [Service::RevenueCat, Service::Sentry, Service::PostHog]
                .into_iter()
                .any(|s| integrations[s as usize].selection == Selection::Enabled),
            &mut rows,
            committed,
        );
        credentials(root, &studio, &integrations, &mut rows);
    }
    row(
        &mut rows,
        "config",
        if invalid { State::Fail } else { State::Pass },
        true,
        options_error.unwrap_or(Cow::Borrowed(if invalid {
            "Project configuration has invalid or contradictory declarations."
        } else {
            "No invalid or contradictory readiness declarations found."
        })),
    );
    Project {
        studio,
        bundle_id: id.filter(|_| identity),
        auth_config_valid: !invalid,
        minimum,
        simulator_supported: sim,
        native,
        xcodegen: native && present(&root.join("project.yml")),
        website,
        npm,
        integrations,
        findings: rows,
    }
}

pub(crate) fn scalar_text(s: Option<&Scalar>) -> Option<String> {
    match s? {
        Scalar::Text(s) => literal_settings(Some(s.clone())),
        Scalar::Number(n) => Some(n.to_string()),
        Scalar::Decimal(n) => Some(n.to_string()),
    }
}

fn valid_platforms(words: Option<&Words>) -> Option<BTreeSet<String>> {
    let set: BTreeSet<_> = match words? {
        Words::Text(s) => s.split_whitespace().map(str::to_owned).collect(),
        Words::List(s) => s.iter().cloned().collect(),
    };
    (!set.is_empty() && set.iter().all(|s| literal(s))).then_some(set)
}

fn indicators<T>(values: &mut Vec<T>, value: Result<Option<T>, ()>, invalid: &mut bool) {
    match value {
        Ok(v) => values.extend(v),
        Err(()) => *invalid = true,
    }
}
