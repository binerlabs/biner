use super::*;
use crate::simulator::udid;
use serde_yaml_ng::Value as Yaml;
use toml::{Table, Value as Toml};

const LOCAL: &str = "biner.local.toml";
const STUDIO_INVALID: &str =
    "Studio biner.toml must declare schema version 1 and the binding v23.4 studio policy.";
const LOCAL_INVALID: &str = "Studio biner.local.toml must be an owner-only regular file; verify its scope, version, paths and distinct simulator UDIDs.";
const APP_INVALID: &str = "Project biner.toml has invalid configuration; check schema version 1, app scope, supported keys and value types.";
const MARKDOWN_INVALID: &str =
    "Fix unreadable or duplicate legacy YAML declarations in the project rules file.";
const MARKDOWN_CONFLICT: &str = "Legacy YAML pins conflict with TOML; reconcile the populated fields before removing the legacy block.";
const EVIDENCE_CONFLICT: &str = "Reconcile app TOML identity and service bindings with PROJECT_CONTEXT.yaml and canonical project evidence.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StudioFile {
    schema_version: u32,
    scope: StudioScope,
    studio: StudioPolicy,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum StudioScope {
    Studio,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StudioPolicy {
    rules_file: Option<String>,
    workflow_file: Option<String>,
    domain: Option<String>,
    bundle_id_prefix: Option<String>,
    apple_development_team: Option<String>,
    primary_research_storefront: Option<String>,
    sentry_org: Option<String>,
    posthog_host: Option<String>,
    cloudflare_zone: Option<String>,
    physical_device_policy: PhysicalDevicePolicy,
    manual_owner_app_testing: bool,
    purchase_qa_mode: PurchaseQaMode,
    apple_sandbox_purchase_testing: SandboxPolicy,
    sandbox_apple_account_required: bool,
    mandatory_testflight_distribution: bool,
    simulator_limitations_policy: LimitationsPolicy,
    local_target_mode: TargetMode,
    routine_max_booted_simulators: u8,
    icloud_pair_max_booted_simulators: u8,
    allowed_local_simulators: SimulatorSelection,
    simulator_runtime_policy: RuntimePolicy,
    routine_mobile_text_size: TextSize,
    routine_accessibility_size_matrix: bool,
    xcode_parallel_testing: bool,
    preferred_release_branch: Option<String>,
    preferred_release_tag_prefix: Option<String>,
}

macro_rules! fixed_policy {
    ($($name:ident: $value:ident),+ $(,)?) => { $(
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum $name { $value }
    )+ };
}

fixed_policy!(
    PhysicalDevicePolicy: SimulatorOnly,
    PurchaseQaMode: AccountFreeSimulator,
    SandboxPolicy: OptInOnly,
    LimitationsPolicy: StandingOwnerAcceptedNotTested,
    TargetMode: Simulator,
    SimulatorSelection: PinnedPairOnly,
    RuntimePolicy: ExistingInstalledRuntimesOnly,
    TextSize: Default,
    LocalScope: Local,
    AppScope: App,
);

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LocalMachine {
    cloudflare_account_label: Option<String>,
    shared_env_file: Option<String>,
    app_secrets_backup_root: Option<String>,
    asc_private_key_path: Option<String>,
    apple_iap_key_path: Option<String>,
    primary_simulator_name: Option<String>,
    primary_simulator_udid: Option<String>,
    icloud_peer_simulator_name: Option<String>,
    icloud_peer_simulator_udid: Option<String>,
    icloud_pair_account: Option<String>,
    development_memory_budget_gb: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalFile {
    schema_version: u32,
    scope: LocalScope,
    machine: LocalMachine,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppFile {
    schema_version: u32,
    scope: AppScope,
    #[serde(default)]
    app: App,
    #[serde(default)]
    integrations: Toggles,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyFile {
    #[serde(default)]
    integrations: Toggles,
}

#[derive(PartialEq, Eq)]
pub(super) enum FileRole {
    Absent,
    Studio,
    Local,
    App,
}

/// Typed decoding of a parsed table has no span. Only after a failure, decode
/// the app text again to locate an unknown key or a mistyped value.
pub(super) fn app_location(text: &str) -> Option<String> {
    let legacy = toml::from_str::<Table>(text)
        .is_ok_and(|t| !t.contains_key("schema_version") && !t.contains_key("scope"));
    let error = if legacy {
        toml::from_str::<LegacyFile>(text).err()?
    } else {
        match toml::from_str::<AppFile>(text) {
            Ok(file) => return unsupported_key(text, &file.app),
            Err(error) => error,
        }
    };
    error
        .span()
        .is_some()
        .then(|| toml_location(BINER_TOML, text, &error))
}

/// Locates the value of the first unsupported `[app]` key without naming it.
fn unsupported_key(text: &str, app: &App) -> Option<String> {
    #[derive(Deserialize)]
    struct Located {
        app: BTreeMap<String, toml::Spanned<Toml>>,
    }
    let key = app.unknown.keys().next()?;
    let located: Located = toml::from_str(text).ok()?;
    let span = located.app.get(key)?.span();
    Some(format!(
        "{BINER_TOML} {} (unsupported key)",
        position(text, span.start)
    ))
}

pub(super) fn typed_app(table: Table) -> Option<App> {
    let file: AppFile = table.try_into().ok()?;
    (file.schema_version == 1 && validate_app(&file.app)).then_some(file.app)
}

fn role(table: &Table) -> FileRole {
    match table.get("scope").and_then(Toml::as_str) {
        Some("studio") => FileRole::Studio,
        Some("local") => FileRole::Local,
        _ => FileRole::App,
    }
}

fn text_role(text: &str) -> FileRole {
    match toml::from_str::<Table>(text) {
        Ok(table) => role(&table),
        // A damaged marked studio/local file must not turn into an app marker or
        // disappear in favor of a farther studio. Read only root declarations.
        Err(_) => text
            .lines()
            .map(str::trim)
            .take_while(|line| !line.starts_with('['))
            .filter_map(|line| toml::from_str::<Table>(line).ok())
            .map(|table| role(&table))
            .find(|role| *role != FileRole::App)
            .unwrap_or(FileRole::App),
    }
}

pub(super) fn file_role(root: &Path) -> FileRole {
    let path = root.join(BINER_TOML);
    match read(&path) {
        Ok(text) => text_role(&text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => FileRole::Absent,
        Err(_) if present(&root.join(LOCAL)) => FileRole::Studio,
        Err(_) => FileRole::App,
    }
}

pub(super) fn studio_root<'a>(root: &'a Path, home: Option<&Path>) -> Option<&'a Path> {
    for path in root.ancestors().skip(1).take(16) {
        if path.parent().is_none() {
            break;
        }
        if file_role(path) == FileRole::Studio {
            return Some(path);
        }
        if home == Some(path) {
            break;
        }
    }
    None
}

fn initialize(root: &Path, path: &Path, typed: bool) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    if typed {
        file.write_all(b"schema_version = 1\nscope = \"app\"\n\n")?;
    }
    file.write_all(
        b"# Omitted keys leave integration selection to project evidence.\n[integrations]\n",
    )?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.error),
    }
}

pub(super) fn load(
    root: &Path,
    home: Option<&Path>,
    initialize_app: bool,
) -> Result<(Pins, Toggles), Reason> {
    let path = root.join(BINER_TOML);
    let text = match read(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && initialize_app => {
            initialize(root, &path, studio_root(root, home).is_some())
                .map_err(|_| "Could not create required biner.toml in the project root.")?;
            read(&path)
        }
        result => result,
    }
    .map_err(|_| "Required biner.toml must be a readable regular file, not a symbolic link.")?;
    let table: Table = toml::from_str(&text)
        .map_err(|e| detailed(APP_INVALID, &toml_location(BINER_TOML, &text, &e)))?;
    validate_table(root, home, table).map_err(|reason| {
        if reason == APP_INVALID
            && let Some(at) = app_location(&text)
        {
            return detailed(APP_INVALID, &at);
        }
        reason
    })
}

pub(super) fn validate_table(
    root: &Path,
    home: Option<&Path>,
    table: Table,
) -> Result<(Pins, Toggles), Reason> {
    validate_proposal(root, home, table, &[])
}

pub(super) fn validate_proposal(
    root: &Path,
    home: Option<&Path>,
    table: Table,
    proposed_rules: &[&str],
) -> Result<(Pins, Toggles), Reason> {
    if !table.contains_key("schema_version") && !table.contains_key("scope") {
        let legacy: LegacyFile = table.try_into().map_err(|_| APP_INVALID)?;
        let pins = legacy_rules(root, "AGENTS.md")?
            .map(|map| serde_yaml_ng::from_value(map.into()).map_err(|_| MARKDOWN_INVALID))
            .transpose()?
            .unwrap_or_default();
        return Ok((pins, legacy.integrations));
    }
    if role(&table) != FileRole::App {
        return Err(APP_INVALID.into());
    }
    let base = studio_root(root, home)
        .ok_or("App biner.toml requires an ancestor with a versioned studio biner.toml.")?;
    let (studio_table, local_table) = studio_tables(base)?;
    let rules = studio_table
        .get("studio")
        .and_then(Toml::as_table)
        .and_then(|policy| policy.get("rules_file"))
        .and_then(Toml::as_str)
        .unwrap_or("AGENTS.md");
    for name in [Some("AGENTS.md"), (rules != "AGENTS.md").then_some(rules)]
        .into_iter()
        .flatten()
    {
        if let Some(pins) = legacy_rules(root, name)? {
            compare_legacy(&pins, &studio_table, &local_table, &table)?;
        }
    }
    for text in proposed_rules {
        if let Some(pins) = agents(text).ok_or(MARKDOWN_INVALID)? {
            compare_legacy(&pins, &studio_table, &local_table, &table)?;
        }
    }
    let app: AppFile = table.try_into().map_err(|_| APP_INVALID)?;
    let AppScope::App = app.scope;
    if app.schema_version != 1 || !validate_app(&app.app) {
        return Err(APP_INVALID.into());
    }
    let studio = decode_studio(base, home, Some(root), studio_table, local_table)?;
    Ok((
        Pins {
            studio,
            app: app.app,
        },
        app.integrations,
    ))
}

fn studio_tables(base: &Path) -> Result<(Table, Table), Reason> {
    let studio_text = read(&base.join(BINER_TOML)).map_err(|_| STUDIO_INVALID)?;
    let studio = toml::from_str(&studio_text).map_err(|e| {
        detailed(
            STUDIO_INVALID,
            &toml_location("studio biner.toml", &studio_text, &e),
        )
    })?;
    let local_text = match read_config(&base.join(LOCAL), true) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(
                "Studio biner.local.toml is missing; restore the owner-private machine manifest."
                    .into(),
            );
        }
        result => result.map_err(|_| LOCAL_INVALID)?,
    };
    let local = toml::from_str(&local_text)
        .map_err(|e| detailed(LOCAL_INVALID, &toml_location(LOCAL, &local_text, &e)))?;
    Ok((studio, local))
}

fn decode_studio(
    base: &Path,
    home: Option<&Path>,
    app: Option<&Path>,
    studio: Table,
    local: Table,
) -> Result<Studio, &'static str> {
    let studio: StudioFile = studio.try_into().map_err(|_| STUDIO_INVALID)?;
    let local: LocalFile = local.try_into().map_err(|_| LOCAL_INVALID)?;
    let (StudioScope::Studio, LocalScope::Local) = (studio.scope, local.scope);
    if studio.schema_version != 1 || !validate_policy(&studio.studio, app) {
        return Err(STUDIO_INVALID);
    }
    if local.schema_version != 1 {
        return Err(LOCAL_INVALID);
    }
    machine_config(studio.studio, local.machine, base, home)
}

// Studio-only checks must not read a synthetic app or reconcile app-specific
// YAML pins with an empty manifest. The actual app is validated separately.
pub(super) fn studio_config(base: &Path, home: &Path) -> Result<Studio, Reason> {
    let (studio, local) = studio_tables(base)?;
    Ok(decode_studio(base, Some(home), None, studio, local)?)
}

fn rules_name(path: &Path) -> bool {
    relative(path)
        && path
            .components()
            .any(|part| matches!(part, Component::Normal(_)))
}

fn rules_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    let path = Path::new(name);
    if !rules_name(path) {
        return Err(io::Error::other("invalid rules or workflow path"));
    }
    let mut path_from_root = root.to_owned();
    for part in path {
        path_from_root.push(part);
        if path_from_root
            .symlink_metadata()
            .is_ok_and(|m| m.is_symlink())
        {
            return Err(io::Error::other("symbolic link in rules or workflow path"));
        }
    }
    Ok(path_from_root)
}

fn legacy_rules(root: &Path, name: &str) -> Result<Option<serde_yaml_ng::Mapping>, &'static str> {
    match rules_path(root, name).and_then(|path| read(&path)) {
        Ok(text) => agents(&text).ok_or(MARKDOWN_INVALID),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(MARKDOWN_INVALID),
    }
}

fn compare_legacy(
    pins: &serde_yaml_ng::Mapping,
    studio: &Table,
    local: &Table,
    app: &Table,
) -> Result<(), &'static str> {
    for (group, fields) in pins {
        let group = group.as_str().ok_or(MARKDOWN_CONFLICT)?;
        let tables = match group {
            "studio" => [studio.get("studio"), local.get("machine")],
            "app" => [app.get("app"), None],
            _ => return Err(MARKDOWN_CONFLICT),
        };
        if fields.is_null() {
            continue;
        }
        for (key, old) in fields.as_mapping().ok_or(MARKDOWN_CONFLICT)? {
            let key = key.as_str().ok_or(MARKDOWN_CONFLICT)?;
            if old.is_null()
                || group == "studio"
                    && matches!(key, "studio_directory" | "historical_asc_cli_version")
            {
                continue;
            }
            let same = tables
                .iter()
                .flatten()
                .filter_map(|v| v.get(key))
                .any(|new| same_pin(key, old, new));
            if !same {
                return Err(MARKDOWN_CONFLICT);
            }
        }
    }
    Ok(())
}

fn same_pin(key: &str, old: &Yaml, new: &Toml) -> bool {
    match (old, new) {
        (Yaml::String(a), Toml::String(b)) => a == b,
        (Yaml::Bool(a), Toml::Boolean(b)) => a == b,
        (Yaml::Number(a), Toml::Integer(b)) => a.as_i64() == Some(*b),
        (Yaml::Number(a), Toml::String(b)) if key == "deployment_target" || a.is_u64() => {
            a.to_string() == *b
        }
        (Yaml::Sequence(a), Toml::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_pin(key, a, b))
        }
        (Yaml::String(a), Toml::Array(b)) if key == "supported_platforms" => a
            .split_whitespace()
            .map(Some)
            .eq(b.iter().map(Toml::as_str)),
        _ => false,
    }
}

fn value(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && s.len() <= 256 && !s.chars().any(char::is_control)
}

fn https(s: &str) -> bool {
    s.strip_prefix("https://").is_some_and(|tail| {
        let (host, path) = tail.split_once('/').unwrap_or((tail, ""));
        bundle_id(host)
            && !path.contains(['?', '#', '\\'])
            && !path.chars().any(char::is_whitespace)
    })
}

pub(super) fn team_id(s: &str) -> bool {
    s.len() == 10
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn optional(value: &Option<String>, check: impl Fn(&str) -> bool) -> bool {
    value.as_deref().is_none_or(check)
}

fn validate_policy(policy: &StudioPolicy, root: Option<&Path>) -> bool {
    let StudioPolicy {
        rules_file,
        workflow_file,
        domain,
        bundle_id_prefix,
        apple_development_team,
        primary_research_storefront,
        sentry_org,
        posthog_host,
        cloudflare_zone,
        physical_device_policy: PhysicalDevicePolicy::SimulatorOnly,
        manual_owner_app_testing,
        purchase_qa_mode: PurchaseQaMode::AccountFreeSimulator,
        apple_sandbox_purchase_testing: SandboxPolicy::OptInOnly,
        sandbox_apple_account_required,
        mandatory_testflight_distribution,
        simulator_limitations_policy: LimitationsPolicy::StandingOwnerAcceptedNotTested,
        local_target_mode: TargetMode::Simulator,
        routine_max_booted_simulators,
        icloud_pair_max_booted_simulators,
        allowed_local_simulators: SimulatorSelection::PinnedPairOnly,
        simulator_runtime_policy: RuntimePolicy::ExistingInstalledRuntimesOnly,
        routine_mobile_text_size: TextSize::Default,
        routine_accessibility_size_matrix,
        xcode_parallel_testing,
        preferred_release_branch,
        preferred_release_tag_prefix,
    } = policy;
    [rules_file, workflow_file].into_iter().all(|p| {
        optional(p, |s| match root {
            Some(root) => rules_path(root, s).is_ok(),
            None => rules_name(Path::new(s)),
        })
    }) && [domain, bundle_id_prefix, cloudflare_zone]
        .into_iter()
        .all(|p| optional(p, bundle_id))
        && optional(apple_development_team, team_id)
        && optional(primary_research_storefront, |s| {
            s.len() == 2 && s.bytes().all(|b| b.is_ascii_lowercase())
        })
        && optional(sentry_org, literal)
        && optional(posthog_host, https)
        && !manual_owner_app_testing
        && !sandbox_apple_account_required
        && !mandatory_testflight_distribution
        && *routine_max_booted_simulators == 1
        && *icloud_pair_max_booted_simulators == 1
        && !routine_accessibility_size_matrix
        && !xcode_parallel_testing
        && optional(preferred_release_branch, |s| s.split('/').all(literal))
        && optional(preferred_release_tag_prefix, literal)
}

fn machine_config(
    policy: StudioPolicy,
    machine: LocalMachine,
    base: &Path,
    home: Option<&Path>,
) -> Result<Studio, &'static str> {
    let resolved = |s: Option<String>| -> Result<Option<PathBuf>, &'static str> {
        s.map(|s| {
            if !value(&s) || s.contains(['$', '\\']) {
                return Err(LOCAL_INVALID);
            }
            if let Some(rest) = s.strip_prefix("~/") {
                let tail = Path::new(rest);
                if !relative(tail) {
                    return Err(LOCAL_INVALID);
                }
                return Ok(home.ok_or(LOCAL_INVALID)?.join(tail));
            }
            let path = Path::new(&s);
            if path.is_absolute()
                && !s.contains('~')
                && path
                    .components()
                    .all(|p| matches!(p, Component::RootDir | Component::Normal(_)))
            {
                return Ok(PathBuf::from(s));
            }
            if relative(path) {
                return Ok(base.join(path));
            }
            Err(LOCAL_INVALID)
        })
        .transpose()
    };
    if ![
        &machine.primary_simulator_udid,
        &machine.icloud_peer_simulator_udid,
    ]
    .into_iter()
    .all(|s| optional(s, udid))
        || machine
            .primary_simulator_udid
            .as_ref()
            .zip(machine.icloud_peer_simulator_udid.as_ref())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        || [
            &machine.primary_simulator_name,
            &machine.icloud_peer_simulator_name,
            &machine.icloud_pair_account,
            &machine.cloudflare_account_label,
        ]
        .into_iter()
        .any(|s| !optional(s, value))
        || machine.development_memory_budget_gb == Some(0)
    {
        return Err(LOCAL_INVALID);
    }
    resolved(machine.app_secrets_backup_root)?;
    Ok(Studio {
        rules_file: policy.rules_file,
        preferred_release_tag_prefix: policy.preferred_release_tag_prefix,
        workflow_file: policy.workflow_file,
        domain: policy.domain,
        cloudflare_zone: policy.cloudflare_zone,
        primary_research_storefront: policy.primary_research_storefront,
        posthog_host: policy.posthog_host,
        bundle_id_prefix: policy.bundle_id_prefix,
        sentry_org: policy.sentry_org,
        shared_env_file: resolved(machine.shared_env_file)?,
        asc_private_key_path: resolved(machine.asc_private_key_path)?,
        apple_iap_key_path: resolved(machine.apple_iap_key_path)?,
        primary_simulator_udid: machine.primary_simulator_udid,
        primary_simulator_name: machine.primary_simulator_name,
        icloud_peer_simulator_udid: machine.icloud_peer_simulator_udid,
        icloud_peer_simulator_name: machine.icloud_peer_simulator_name,
        apple_development_team: policy.apple_development_team,
        migrated: true,
    })
}

fn typed_scalar(s: &Option<Scalar>, check: impl Fn(&str) -> bool) -> bool {
    match s {
        Some(Scalar::Text(s)) => check(s),
        None => true,
        _ => false,
    }
}

fn validate_app(app: &App) -> bool {
    let w = &app.supported_platforms;
    if !app.unknown.is_empty()
        || !optional(&app.name, value)
        || !optional(&app.sku, value)
        || !optional(&app.apple_team_override, team_id)
        || !optional(&app.scheme, display_name)
        || !optional(&app.app_target, display_name)
        || !optional(&app.xcode_project_or_workspace, |s| {
            relative(Path::new(s)) && bundle_type(Path::new(s)).is_some()
        })
        || !optional(&app.bundle_id, bundle_id)
        || !optional(&app.cloudkit_container_id, |s| {
            s.starts_with("iCloud.") && bundle_id(s)
        })
        || !optional(&app.revenuecat_project_id, revenuecat)
        || !optional(&app.github_repo, selector)
        || !optional(&app.website_url, https)
        || !optional(&app.posthog_host_override, https)
        || !optional(&app.public_contact_email, |s| {
            s.split_once('@')
                .is_some_and(|(a, b)| value(a) && !a.contains(char::is_whitespace) && bundle_id(b))
        })
        || !typed_scalar(&app.deployment_target, |s| version(s).is_some())
        || [
            &app.asc_app_id,
            &app.sentry_project_id,
            &app.posthog_project_id,
        ]
        .into_iter()
        .any(|s| !typed_scalar(s, numeric))
        || !matches!(w, None | Some(Words::List(_)))
        || [
            &app.slug,
            &app.primary_locale,
            &app.revenuecat_apple_app_id,
            &app.internal_testflight_group_id,
            &app.sentry_project_slug,
            &app.posthog_org_id,
            &app.cloudflare_account_id,
            &app.cloudflare_zone_id,
            &app.cloudflare_worker_name,
        ]
        .into_iter()
        .any(|s| !optional(s, literal))
    {
        return false;
    }
    [
        if let Some(Words::List(xs)) = w {
            Some(xs)
        } else {
            None
        },
        app.revenuecat_entitlement_ids.as_ref(),
        app.revenuecat_offering_ids.as_ref(),
        app.asc_subscription_group_ids.as_ref(),
        app.asc_store_product_ids.as_ref(),
        app.asc_iap_resource_ids.as_ref(),
        app.revenuecat_product_ids.as_ref(),
        app.revenuecat_package_ids.as_ref(),
    ]
    .into_iter()
    .flatten()
    .all(|xs| {
        !xs.is_empty()
            && xs.iter().all(|s| value(s))
            && xs.iter().collect::<BTreeSet<_>>().len() == xs.len()
    }) && w
        .as_ref()
        .is_none_or(|w| valid_platforms(Some(w)).is_some())
}

pub(super) fn apple_evidence(app: &App) -> bool {
    app.asc_app_id.is_some()
        || app.asc_subscription_group_ids.is_some()
        || app.asc_store_product_ids.is_some()
        || app.asc_iap_resource_ids.is_some()
        || app.internal_testflight_group_id.is_some()
}

pub(super) fn revenuecat_evidence(app: &App) -> bool {
    app.revenuecat_project_id.is_some()
        || app.revenuecat_apple_app_id.is_some()
        || app.revenuecat_entitlement_ids.is_some()
        || app.revenuecat_offering_ids.is_some()
        || app.revenuecat_product_ids.is_some()
        || app.revenuecat_package_ids.is_some()
}

pub(super) fn reject_disabled(
    toggles: &Toggles,
    service: Service,
    evidence: bool,
) -> Result<(), &'static str> {
    let Toggles {
        app_store_connect,
        revenuecat,
        sentry,
        posthog,
        cloudflare,
        cloudkit,
        openaso,
    } = toggles;
    let toggle = match service {
        Service::Asc => app_store_connect,
        Service::RevenueCat => revenuecat,
        Service::Sentry => sentry,
        Service::PostHog => posthog,
        Service::Cloudflare => cloudflare,
        Service::CloudKit => cloudkit,
        Service::OpenAso => openaso,
    };
    if evidence && *toggle == Some(false) {
        return Err(
            "An integration disabled in biner.toml conflicts with positive project evidence.",
        );
    }
    Ok(())
}

pub(super) fn locale_matches(a: Option<&str>, b: Option<&str>) -> bool {
    a.zip(b).is_none_or(|(a, b)| {
        let language = |s: &str| s.find('-').unwrap_or(s.len());
        a.eq_ignore_ascii_case(b)
            || (language(a) == a.len() || language(b) == b.len())
                && a[..language(a)].eq_ignore_ascii_case(&b[..language(b)])
    })
}

fn includes_known(set: Option<&Vec<String>>, value: Option<&str>) -> bool {
    set.zip(value)
        .is_none_or(|(set, value)| set.iter().any(|s| s == value))
}

/// On conflict, names the field paths and documents that disagree. Values are
/// shown only for public identity fields; other bindings report presence only.
pub(super) fn evidence(pins: &Pins, toggles: &Toggles, context: &Context) -> Result<(), Reason> {
    let App {
        name,
        slug,
        sku,
        bundle_id,
        public_contact_email,
        website_url,
        asc_app_id,
        asc_store_product_ids,
        asc_iap_resource_ids,
        internal_testflight_group_id,
        revenuecat_project_id,
        revenuecat_apple_app_id,
        revenuecat_product_ids,
        revenuecat_offering_ids,
        revenuecat_entitlement_ids,
        revenuecat_package_ids,
        sentry_project_slug,
        sentry_project_id,
        posthog_project_id,
        posthog_org_id,
        posthog_host_override,
        cloudflare_worker_name,
        cloudflare_account_id,
        cloudflare_zone_id,
        cloudkit_container_id,
        ..
    } = &pins.app;
    let Services {
        app_store_connect: asc,
        revenuecat: rc,
        sentry,
        posthog,
        cloudkit,
    } = &context.services;
    let cf = context.website.as_ref();
    let cf_binding = cf.and_then(|v| v.binding.as_ref());
    let iap = asc.as_ref().and_then(|v| v.lifetime_iap.as_ref());
    let tf = asc.as_ref().and_then(|v| v.testflight.as_ref());
    let sentry_selector = sentry_project_slug
        .as_ref()
        .zip(pins.studio.sentry_org.as_ref())
        .map(|(s, o)| format!("{o}/{s}"));
    let posthog_id = posthog
        .as_ref()
        .and_then(|v| v.project.as_deref())
        .and_then(|v| v.split_whitespace().next());
    let app_asc_id = scalar_text(asc_app_id.as_ref());
    let context_asc_id = scalar_text(asc.as_ref().and_then(|v| v.app_id.as_ref()));
    let app_sentry_id = scalar_text(sentry_project_id.as_ref());
    let context_sentry_id = scalar_text(sentry.as_ref().and_then(|v| v.project_id.as_ref()));
    let app_posthog_id = scalar_text(posthog_project_id.as_ref());
    let context_posthog_id = scalar_text(posthog.as_ref().and_then(|v| v.project_id.as_ref()));
    // (app.<field>, PROJECT_CONTEXT.yaml path, public identity, app value, context value)
    let conflict = [
        (
            "name",
            "project",
            true,
            name.as_deref(),
            context.project.as_deref(),
        ),
        ("slug", "slug", true, slug.as_deref(), context.slug.as_deref()),
        (
            "bundle_id",
            "bundle_id",
            true,
            bundle_id.as_deref(),
            context.bundle_id.as_deref(),
        ),
        (
            "sku",
            "services.app_store_connect.sku",
            false,
            sku.as_deref(),
            asc.as_ref().and_then(|v| v.sku.as_deref()),
        ),
        (
            "website_url",
            "urls.home",
            false,
            website_url.as_deref().map(|s| s.trim_end_matches('/')),
            context
                .urls
                .home
                .as_deref()
                .map(|s| s.trim_end_matches('/')),
        ),
        (
            "public_contact_email",
            "urls.support_email",
            false,
            public_contact_email.as_deref(),
            context.urls.support_email.as_deref(),
        ),
        (
            "asc_app_id",
            "services.app_store_connect.app_id",
            true,
            app_asc_id.as_deref(),
            context_asc_id.as_deref(),
        ),
        (
            "internal_testflight_group_id",
            "services.app_store_connect.testflight.group_id",
            false,
            internal_testflight_group_id.as_deref(),
            tf.and_then(|v| v.group_id.as_deref()),
        ),
        (
            "revenuecat_project_id",
            "services.revenuecat.project",
            false,
            revenuecat_project_id.as_deref(),
            rc.as_ref().and_then(|v| v.project.as_deref()),
        ),
        (
            "revenuecat_apple_app_id",
            "services.revenuecat.app_store_app",
            false,
            revenuecat_apple_app_id.as_deref(),
            rc.as_ref().and_then(|v| v.app_store_app.as_deref()),
        ),
        (
            "sentry_project_slug (with studio sentry_org)",
            "services.sentry.project",
            false,
            sentry_selector.as_deref(),
            sentry.as_ref().and_then(|v| v.project.as_deref()),
        ),
        (
            "sentry_project_id",
            "services.sentry.project_id",
            false,
            app_sentry_id.as_deref(),
            context_sentry_id.as_deref(),
        ),
        (
            "posthog_project_id",
            "services.posthog.project",
            false,
            app_posthog_id.as_deref(),
            posthog_id,
        ),
        (
            "posthog_project_id",
            "services.posthog.project_id",
            false,
            app_posthog_id.as_deref(),
            context_posthog_id.as_deref(),
        ),
        (
            "posthog_org_id",
            "services.posthog.org_id",
            false,
            posthog_org_id.as_deref(),
            posthog.as_ref().and_then(|v| v.org_id.as_deref()),
        ),
        (
            "posthog_host_override",
            "services.posthog.host",
            false,
            posthog_host_override.as_deref(),
            posthog.as_ref().and_then(|v| v.host.as_deref()),
        ),
        (
            "cloudflare_worker_name",
            "website.worker",
            false,
            cloudflare_worker_name.as_deref(),
            cf.and_then(|v| v.worker.as_deref()),
        ),
        (
            "cloudflare_account_id",
            "website.binding.account_id",
            false,
            cloudflare_account_id.as_deref(),
            cf_binding.and_then(|v| v.account_id.as_deref()),
        ),
        (
            "cloudflare_zone_id",
            "website.binding.zone_id",
            false,
            cloudflare_zone_id.as_deref(),
            cf_binding.and_then(|v| v.zone_id.as_deref()),
        ),
        (
            "cloudkit_container_id",
            "services.cloudkit.container",
            true,
            cloudkit_container_id.as_deref(),
            cloudkit.as_ref().and_then(|v| v.container.as_deref()),
        ),
    ]
    .into_iter()
    .find_map(|(field, path, public, a, b)| {
        let (a, b) = a.zip(b).filter(|(a, b)| a != b)?;
        Some(if public {
            format!(
                "Conflict: biner.toml app.{field} is {a:?} but PROJECT_CONTEXT.yaml {path} is {b:?}"
            )
        } else {
            format!(
                "Conflict: biner.toml app.{field} differs from PROJECT_CONTEXT.yaml {path} (both present; values withheld)"
            )
        })
    })
    .or_else(|| {
        [
            (
                "asc_store_product_ids",
                "services.app_store_connect.lifetime_iap.product_id",
                asc_store_product_ids.as_ref(),
                iap.and_then(|v| v.product_id.as_deref()),
            ),
            (
                "asc_iap_resource_ids",
                "services.app_store_connect.lifetime_iap.resource_id",
                asc_iap_resource_ids.as_ref(),
                iap.and_then(|v| v.resource_id.as_deref()),
            ),
            (
                "revenuecat_product_ids",
                "services.revenuecat.product_id (or product)",
                revenuecat_product_ids.as_ref(),
                rc.as_ref()
                    .and_then(|v| v.product_id.as_deref().or(v.product.as_deref())),
            ),
            (
                "revenuecat_offering_ids",
                "services.revenuecat.offering_id",
                revenuecat_offering_ids.as_ref(),
                rc.as_ref().and_then(|v| v.offering_id.as_deref()),
            ),
            (
                "revenuecat_entitlement_ids",
                "services.revenuecat.entitlement_id",
                revenuecat_entitlement_ids.as_ref(),
                rc.as_ref().and_then(|v| v.entitlement_id.as_deref()),
            ),
            (
                "revenuecat_package_ids",
                "services.revenuecat.package_id",
                revenuecat_package_ids.as_ref(),
                rc.as_ref().and_then(|v| v.package_id.as_deref()),
            ),
        ]
        .into_iter()
        .find(|(.., set, value)| !includes_known(*set, *value))
        .map(|(field, path, ..)| {
            format!(
                "Conflict: PROJECT_CONTEXT.yaml {path} is not listed in biner.toml app.{field} (both present; values withheld)"
            )
        })
    });
    if let Some(detail) = conflict {
        return Err(detailed(EVIDENCE_CONFLICT, &detail));
    }
    for (service, evidence) in [
        (
            Service::Asc,
            apple_evidence(&pins.app) || context_asc_id.is_some() || iap.is_some() || tf.is_some(),
        ),
        (
            Service::RevenueCat,
            revenuecat_evidence(&pins.app) || rc.as_ref().is_some_and(|v| v.project.is_some()),
        ),
        (
            Service::Sentry,
            sentry_project_slug.is_some()
                || app_sentry_id.is_some()
                || context_sentry_id.is_some()
                || sentry.as_ref().is_some_and(|v| v.project.is_some()),
        ),
        (
            Service::PostHog,
            app_posthog_id.is_some()
                || posthog_org_id.is_some()
                || posthog_host_override.is_some()
                || posthog_id.is_some()
                || context_posthog_id.is_some(),
        ),
        (
            Service::Cloudflare,
            cloudflare_worker_name.is_some()
                || cloudflare_account_id.is_some()
                || cloudflare_zone_id.is_some()
                || cf_binding.is_some()
                || cf.is_some_and(|v| v.worker.is_some()),
        ),
        (
            Service::CloudKit,
            cloudkit_container_id.is_some()
                || cloudkit.as_ref().is_some_and(|v| v.container.is_some()),
        ),
    ] {
        reject_disabled(toggles, service, evidence).map_err(|reason| {
            detailed(
                reason,
                &format!(
                    "Conflict: biner.toml integrations.{} is false",
                    service.slug()
                ),
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn complete_legacy_inventory_allows_identical_cutover_but_not_missing_or_changed_values() {
        let tmp = tempfile::tempdir().unwrap();
        let studio = tmp.path().canonicalize().unwrap();
        let app = studio.join("app");
        fs::create_dir(&app).unwrap();
        let studio_config = r#"
schema_version = 1
scope = "studio"
[studio]
rules_file = "AGENTS.md"
workflow_file = "indiehacker.md"
domain = "example.test"
bundle_id_prefix = "test.example"
apple_development_team = "ABCDEFGH12"
primary_research_storefront = "us"
sentry_org = "example-org"
posthog_host = "https://data.example.test"
cloudflare_zone = "example.test"
physical_device_policy = "simulator_only"
manual_owner_app_testing = false
purchase_qa_mode = "account_free_simulator"
apple_sandbox_purchase_testing = "opt_in_only"
sandbox_apple_account_required = false
mandatory_testflight_distribution = false
simulator_limitations_policy = "standing_owner_accepted_not_tested"
local_target_mode = "simulator"
routine_max_booted_simulators = 1
icloud_pair_max_booted_simulators = 1
allowed_local_simulators = "pinned_pair_only"
simulator_runtime_policy = "existing_installed_runtimes_only"
routine_mobile_text_size = "default"
routine_accessibility_size_matrix = false
xcode_parallel_testing = false
preferred_release_branch = "main"
preferred_release_tag_prefix = "v"
"#;
        let local_config = r#"
schema_version = 1
scope = "local"
[machine]
cloudflare_account_label = "Example machine label"
shared_env_file = "shared.envrc"
app_secrets_backup_root = "~/private/backup"
asc_private_key_path = "~/private/store.p8"
apple_iap_key_path = "~/private/commerce.p8"
primary_simulator_name = "Primary"
primary_simulator_udid = "AAAAAAAA-0000-0000-0000-000000000001"
icloud_peer_simulator_name = "Peer"
icloud_peer_simulator_udid = "AAAAAAAA-0000-0000-0000-000000000002"
icloud_pair_account = "owner@example.test"
development_memory_budget_gb = 8
"#;
        let app_config = r#"
schema_version = 1
scope = "app"
[app]
name = "Fixture"
slug = "fixture"
bundle_id = "test.example.fixture"
sku = "FIXTURE"
xcode_project_or_workspace = "Fixture.xcodeproj"
scheme = "Fixture"
app_target = "Main"
deployment_target = "17.0"
supported_platforms = ["iphoneos", "iphonesimulator"]
primary_locale = "en-US"
asc_app_id = "12345"
apple_team_override = "IJKLMNOP34"
cloudkit_container_id = "iCloud.test.example.fixture"
revenuecat_project_id = "proj_fixture"
revenuecat_apple_app_id = "app_fixture"
revenuecat_entitlement_ids = ["ent_fixture"]
revenuecat_offering_ids = ["ofrng_fixture"]
asc_subscription_group_ids = ["456"]
asc_store_product_ids = ["test.example.purchase"]
asc_iap_resource_ids = ["789"]
revenuecat_product_ids = ["prod_fixture"]
revenuecat_package_ids = ["pkg_fixture"]
internal_testflight_group_id = "testflight-fixture"
sentry_project_slug = "fixture"
sentry_project_id = "34567"
posthog_org_id = "fixture-org"
posthog_project_id = "56789"
posthog_host_override = "https://data.example.test"
cloudflare_account_id = "fixture-account"
cloudflare_zone_id = "fixture-zone"
cloudflare_worker_name = "fixture"
website_url = "https://fixture.example.test"
public_contact_email = "support@example.test"
github_repo = "example/fixture"
[integrations]
openaso = true
"#;
        let section = |text: &str, key: &str| -> Table {
            toml::from_str::<Table>(text)
                .unwrap()
                .remove(key)
                .unwrap()
                .try_into()
                .unwrap()
        };
        let mut legacy_studio = section(studio_config, "studio");
        legacy_studio.extend(section(local_config, "machine"));
        legacy_studio.insert("studio_directory".into(), Toml::String("/derived".into()));
        legacy_studio.insert(
            "historical_asc_cli_version".into(),
            Toml::String("1.2.3".into()),
        );
        let legacy_app = section(app_config, "app");
        let legacy = serde_yaml_ng::to_string(&BTreeMap::from([
            ("studio", legacy_studio),
            ("app", legacy_app),
        ]))
        .unwrap();
        let rules = app.join("AGENTS.md");
        fs::write(&rules, format!("```yaml\n{legacy}```\n")).unwrap();
        fs::write(studio.join(BINER_TOML), studio_config).unwrap();
        fs::write(studio.join(LOCAL), local_config).unwrap();
        fs::set_permissions(studio.join(LOCAL), fs::Permissions::from_mode(0o600)).unwrap();
        let app_path = app.join(BINER_TOML);
        fs::write(&app_path, app_config).unwrap();
        let (pins, toggles) = load(&app, Some(&studio), true).unwrap();
        assert_eq!(toggles.openaso, Some(true));
        assert_eq!(
            pins.studio.shared_env_file,
            Some(studio.join("shared.envrc"))
        );
        assert_eq!(
            pins.studio.asc_private_key_path,
            Some(studio.join("private/store.p8"))
        );
        assert_eq!(
            pins.app.asc_iap_resource_ids.as_deref(),
            Some(&["789".to_owned()][..])
        );

        fs::write(
            &app_path,
            app_config.replace("revenuecat_package_ids = [\"pkg_fixture\"]\n", ""),
        )
        .unwrap();
        assert_eq!(
            load(&app, Some(&studio), true).err().as_deref(),
            Some(MARKDOWN_CONFLICT)
        );
        fs::write(&app_path, app_config).unwrap();
        fs::write(
            &rules,
            format!("```yaml\n{legacy}```\n```yaml\napp:\n  name: Fixture\n```\n"),
        )
        .unwrap();
        assert_eq!(
            load(&app, Some(&studio), true).err().as_deref(),
            Some(MARKDOWN_INVALID)
        );
        fs::write(&rules, "# Rules without operational values\n").unwrap();
        for _ in 0..2 {
            assert!(load(&app, Some(&studio), true).is_ok());
            assert_eq!(fs::read_to_string(&app_path).unwrap(), app_config);
        }
    }

    #[test]
    fn evidence_conflicts_name_the_field_and_withhold_non_identity_values() {
        let toggles = Toggles::default();
        let mut pins = Pins::default();
        pins.app.cloudkit_container_id = Some("iCloud.org.example.one".into());
        let mut context = Context::default();
        context.services.cloudkit = Some(CloudBinding {
            container: Some("iCloud.org.example.two".into()),
        });
        let err = evidence(&pins, &toggles, &context).unwrap_err();
        assert!(err.starts_with(EVIDENCE_CONFLICT), "{err}");
        assert!(err.contains(r#"biner.toml app.cloudkit_container_id is "iCloud.org.example.one" but PROJECT_CONTEXT.yaml services.cloudkit.container is "iCloud.org.example.two""#), "{err}");

        let mut pins = Pins::default();
        pins.app.public_contact_email = Some("one@private.example".into());
        let mut context = Context::default();
        context.urls.support_email = Some("two@private.example".into());
        let err = evidence(&pins, &toggles, &context).unwrap_err();
        assert!(err.contains("biner.toml app.public_contact_email differs from PROJECT_CONTEXT.yaml urls.support_email (both present; values withheld)"), "{err}");
        assert!(!err.contains("private.example"), "{err}");

        let mut pins = Pins::default();
        pins.app.asc_store_product_ids = Some(vec!["private.one".into()]);
        let mut context = Context::default();
        context.services.app_store_connect = Some(AscBinding {
            app_id: None,
            sku: None,
            lifetime_iap: Some(IapBinding {
                product_id: Some("private.two".into()),
                resource_id: None,
            }),
            testflight: None,
        });
        let err = evidence(&pins, &toggles, &context).unwrap_err();
        assert!(err.contains("PROJECT_CONTEXT.yaml services.app_store_connect.lifetime_iap.product_id is not listed in biner.toml app.asc_store_product_ids"), "{err}");
        assert!(!err.contains("private."), "{err}");

        let toggles = Toggles {
            sentry: Some(false),
            ..Toggles::default()
        };
        let mut pins = Pins::default();
        pins.app.sentry_project_slug = Some("app".into());
        let err = evidence(&pins, &toggles, &Context::default()).unwrap_err();
        assert!(err.contains("integrations.sentry is false"), "{err}");
    }
}
