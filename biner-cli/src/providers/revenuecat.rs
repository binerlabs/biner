//! RevenueCat CLI 1.0.1. Wire contracts: RevenueCat/cli v1.0.1 internal/{cli,api},
//! https://www.revenuecat.com/docs/tools/cli/commands and /docs/api-v2/{app,project,
//! product,entitlement,offering,package}. Only typed, non-interactive writes below.
use super::{Change, Discovery, session::Session};
use crate::{
    config::{App, AutomationProject},
    operation::{self, Deadline, Failed, Outcome},
    plan, process, release_asc,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const GUARD: &str =
    r#"(version 1) (allow default) (deny file-write* (require-not (literal "/dev/null")))"#;

fn contract() -> Failed {
    Failed::blocked(
        "revenuecat_evidence_unverified",
        "Expected complete RevenueCat 1.0.1 data for the selected project and resource. Check access and reconcile before writing.",
    )
}

fn conflict() -> Failed {
    Failed::blocked(
        "revenuecat_binding_conflict",
        "Reconcile the RevenueCat project, Apple app and catalog IDs with the approved active resources. Conflicting, ambiguous or archived resources cannot be adopted or replaced.",
    )
}

fn invalid() -> Failed {
    Failed::new(
        "invalid_revenuecat_catalog",
        "Use an app-relative, regular RevenueCat JSON catalog with unique identifiers, exact Apple product types and package/entitlement references to declared products.",
    )
}

fn id(s: &str) -> bool {
    release_asc::identifier(s)
        && !["sk_", "test_", "appl_"]
            .iter()
            .any(|prefix| s.starts_with(prefix))
}

fn resource_id<'a>(item: &'a Value, kind: &str) -> Outcome<&'a str> {
    if item["object"] != kind {
        return Err(contract());
    }
    item["id"].as_str().filter(|s| id(s)).ok_or_else(contract)
}

fn project_id(p: &AutomationProject) -> Outcome<&str> {
    // rc auth status intentionally withholds cached account identity for RC_API_KEY
    // (internal/cli/auth.go). projects create --name has no owner selector.
    p.app.revenuecat_project_id.as_deref().filter(|s| id(s)).ok_or_else(|| Failed::blocked(
        "unsupported_capability", "rc 1.0.1 cannot verify the account owner for project creation with RC_API_KEY. Select or create the approved project and set app.revenuecat_project_id.",
    ))
}

/// The app binding selects the project. RC_PROJECT_ID is optional, but when it
/// is set it must name the same project; every rc call passes the binding explicitly.
fn selected<'a>(project: &'a str, selector: Option<&OsStr>) -> Outcome<&'a str> {
    if selector.is_some_and(|selected| selected != project) {
        return Err(Failed::blocked(
            "revenuecat_project_mismatch",
            "Unset RC_PROJECT_ID or set it to the exact app.revenuecat_project_id.",
        ));
    }
    Ok(project)
}

fn operation_failed() -> Failed {
    Failed::new(
        "revenuecat_operation_failed",
        "RevenueCat did not complete the scoped operation. Check the CLI and reconcile remote state before retrying.",
    )
}

fn credentials_unavailable() -> Failed {
    Failed::blocked(
        "revenuecat_credentials_unavailable",
        "Provide a scoped RevenueCat v2 RC_API_KEY in the environment, or sign in once with `rc auth login` (rc 1.0.1 on a trusted PATH) using an account that can access the exact app.revenuecat_project_id. Biner never starts a login.",
    )
}

/// A present RC_API_KEY always selects the key path, even when it is unusable.
/// Only an absent key may fall back to the owner's existing rc session.
fn api_key(value: Option<OsString>) -> Outcome<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    value
        .into_string()
        .ok()
        .filter(|s| {
            !s.is_empty()
                && !s.starts_with("appl_")
                && !s.starts_with("test_")
                && s.bytes().all(|b| b.is_ascii_graphic())
        })
        .map(Some)
        .ok_or_else(|| {
            Failed::blocked(
                "revenuecat_credentials_unavailable",
                "Provide a scoped RevenueCat v2 RC_API_KEY in the environment, or unset it to use an existing rc session.",
            )
        })
}

struct Cli<'a> {
    executable: PathBuf,
    project: &'a str,
    key: String,
    deadline: Deadline,
}

fn command(executable: &Path) -> Command {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .args(["-p", GUARD])
        .arg(executable)
        .env_clear()
        .current_dir(process::EMPTY)
        .envs([
            ("PATH", process::SYSTEM_PATH),
            ("HOME", process::EMPTY),
            ("XDG_CONFIG_HOME", process::EMPTY),
            ("XDG_CACHE_HOME", process::EMPTY),
            ("XDG_STATE_HOME", process::EMPTY),
            ("CI", "1"),
            ("LC_ALL", "C"),
            ("NO_COLOR", "1"),
            ("DO_NOT_TRACK", "1"),
        ]);
    command
}

fn envelope(bytes: &[u8]) -> Outcome<Value> {
    envelope_data(serde_json::from_slice(bytes).map_err(|_| contract())?)
}

fn envelope_data(mut result: Value) -> Outcome<Value> {
    if result["schema_version"] != 1 || result.get("error").is_some() || !result["data"].is_object()
    {
        return Err(contract());
    }
    Ok(result["data"].take())
}

impl<'a> Cli<'a> {
    fn scoped(
        p: &AutomationProject,
        project: &'a str,
        key: String,
        deadline: Deadline,
    ) -> Outcome<Self> {
        let executable = release_asc::trusted_tool(
            &mut process::Tools::new(Some(&p.root)),
            "rc",
            "revenuecat_contract_unsupported",
        )?
        .to_owned();
        let mut version = command(&executable);
        version.args(["version", "--json", "--no-input"]);
        let output = operation::capture(version, deadline.capped(Duration::from_secs(5)), 8192)?;
        if !output.status.success()
            || output.truncated
            || envelope(&output.stdout)?["version"] != "1.0.1"
        {
            return Err(Failed::blocked(
                "revenuecat_contract_unsupported",
                "The version check failed. Use the native RevenueCat CLI rc 1.0.1.",
            ));
        }
        Ok(Self {
            executable,
            project,
            key,
            deadline,
        })
    }

    fn invocation(&self, args: &[&str]) -> Command {
        let mut cmd = command(&self.executable);
        cmd.env("RC_API_KEY", &self.key)
            .env("RC_PROJECT_ID", self.project)
            .args(args)
            .args(["--project-id", self.project, "--json", "--no-input"]);
        cmd
    }

    fn call(&self, args: &[&str], mutate: bool) -> Outcome<Value> {
        for attempt in 0..=2 {
            let until = if mutate {
                self.deadline
            } else {
                self.deadline.capped(Duration::from_secs(30))
            };
            let out = operation::capture_with_stderr(
                self.invocation(args),
                until,
                4 * 1024 * 1024,
                64 * 1024,
            )?;
            if out.truncated {
                return Err(contract());
            }
            match out.status.code() {
                Some(0) if args.starts_with(&["api", "GET"]) => {
                    // Unlike typed commands, `rc api` prints the raw v2 response.
                    return serde_json::from_slice(&out.stdout).map_err(|_| contract());
                }
                Some(0) => return envelope(&out.stdout),
                Some(4 | 5) => {
                    return Err(Failed::blocked(
                        "provider_access_denied",
                        "RevenueCat denied access or could not find the resource. Verify the project ID and scoped key permissions.",
                    ));
                }
                Some(6) => {
                    let error = serde_json::from_slice::<Value>(&out.stderr).ok();
                    let wait = error
                        .as_ref()
                        .filter(|e| e["schema_version"] == 1 && e["error"]["exit_code"] == 6)
                        .and_then(|e| e["error"]["retry_after_seconds"].as_u64())
                        .map(Duration::from_secs);
                    if !mutate
                        && attempt < 2
                        && let Some(delay) = wait
                        && !delay.is_zero()
                        && super::retry_after(delay, self.deadline)?
                    {
                        continue;
                    }
                    return Err(Failed::blocked(
                        "revenuecat_rate_limited",
                        "RevenueCat rate limited the request. Reconcile after the rate limit clears.",
                    ));
                }
                _ => return Err(operation_failed()),
            }
        }
        unreachable!("the last rate-limited attempt returns without retrying")
    }
}

trait Reader {
    fn get(&self, args: &[&str]) -> Outcome<Value>;
}

impl Reader for Cli<'_> {
    fn get(&self, args: &[&str]) -> Outcome<Value> {
        self.call(args, false)
    }
}

enum Access<'a> {
    Key(Cli<'a>),
    Session(Session),
}

/// One credential bound to one project. Every call carries the project selector.
struct Api<'a> {
    project: &'a str,
    access: Access<'a>,
}

impl Api<'_> {
    fn source(&self) -> &'static str {
        match self.access {
            Access::Key(_) => "api_key",
            Access::Session(_) => "cli_session",
        }
    }

    fn call(&self, args: &[&str], mutate: bool) -> Outcome<Value> {
        let session = match &self.access {
            Access::Key(cli) => return cli.call(args, mutate),
            Access::Session(session) => session,
        };
        let mut argv = Vec::with_capacity(args.len() + 5);
        argv.extend_from_slice(args);
        argv.extend([
            "--project-id",
            self.project,
            "--json",
            "--no-input",
            "--no-color",
        ]);
        if mutate {
            // Same uncertain-write code as the key path, so setup reconciles.
            return envelope_data(session.mutate(&argv, operation_failed)?);
        }
        let response = session.json(&argv)?;
        if args.starts_with(&["api", "GET"]) {
            Ok(response)
        } else {
            envelope_data(response)
        }
    }
}

impl Reader for Api<'_> {
    fn get(&self, args: &[&str]) -> Outcome<Value> {
        self.call(args, false)
    }
}

fn session_mismatch(project: &str) -> Failed {
    Failed::blocked(
        "revenuecat_session_project_mismatch",
        format!(
            "The existing rc session cannot read RevenueCat project {project}. Run `rc auth login` with an account that can access that exact project, or provide RC_API_KEY. No login was attempted."
        ),
    )
}

// Session::open proves only the trusted rc 1.0.1 executable. Read the bound
// project back through the session before any catalog read or approved write.
fn session_api(project: &str, session: Outcome<Session>) -> Outcome<Api<'_>> {
    let session = session.map_err(|e| {
        if e.blocked {
            credentials_unavailable()
        } else {
            e
        }
    })?;
    let api = Api {
        project,
        access: Access::Session(session),
    };
    let detail = api
        .get(&["projects", "show", project])
        .map_err(|e| match e.code {
            "cli_session_read_failed" => session_mismatch(project),
            _ => e,
        })?;
    if resource_id(&detail, "project")? != project {
        return Err(session_mismatch(project));
    }
    Ok(api)
}

/// Setup credential: RC_API_KEY when present, otherwise the existing rc session.
fn api(p: &AutomationProject, d: Deadline) -> Outcome<Api<'_>> {
    let project = selected(project_id(p)?, env::var_os("RC_PROJECT_ID").as_deref())?;
    match api_key(env::var_os("RC_API_KEY"))? {
        Some(key) => Ok(Api {
            project,
            access: Access::Key(Cli::scoped(p, project, key, d)?),
        }),
        None => session_api(project, Session::open(&p.root, "rc", d)),
    }
}

pub(crate) struct BoundApp<'a> {
    pub app: &'a str,
    api: Api<'a>,
}

impl BoundApp<'_> {
    /// Metrics can request charts, not arbitrary CLI verbs or global flags.
    pub fn chart(&self, args: &[&str]) -> Outcome<Value> {
        let allowed = match args {
            ["charts", "options", chart] => id(chart),
            ["charts", "show", chart, filters @ ..] => id(chart) && !filters.is_empty() && filters.chunks(2).all(|pair| {
                matches!(pair, ["--filter", value] if !value.starts_with('-') && value.contains('=') && !value.chars().any(char::is_control))
            }),
            _ => false,
        };
        if !allowed {
            return Err(contract());
        }
        self.api.get(args)
    }
}

// Typed projects/apps list exhaust their cursors. Other CLI lists return one
// page; request continuations only for the same path and the last item seen.
fn list(api: &impl Reader, args: &[&str], path: &str) -> Outcome<Vec<Value>> {
    let mut page = api.get(args)?;
    let mut items = Vec::new();
    for _ in 0..50 {
        if page["object"] != "list" || page["url"] != path {
            return Err(contract());
        }
        let rows = page["items"].as_array_mut().ok_or_else(contract)?;
        if items.len() + rows.len() > 2000 {
            return Err(contract());
        }
        let empty = rows.is_empty();
        items.append(rows);
        let next = &page["next_page"];
        if next.is_null() || next == "" {
            return Ok(items);
        }
        if empty {
            return Err(contract());
        }
        let last = items.last().ok_or_else(contract)?;
        let cursor = last.get("product").unwrap_or(last)["id"]
            .as_str()
            .filter(|s| id(s))
            .ok_or_else(contract)?;
        let url = format!("{path}?starting_after={cursor}");
        if next != &url {
            return Err(contract());
        }
        page = api.get(&["api", "GET", url.strip_prefix("/v2").ok_or_else(contract)?])?;
    }
    Err(contract())
}

struct AppleApp {
    id: String,
    name: String,
    credentials: bool,
}

fn apple_app(
    api: &impl Reader,
    project: &str,
    project_name: Option<&str>,
    bundle: &str,
    pinned: Option<&str>,
) -> Outcome<Option<AppleApp>> {
    // Access to a pinned project is proved directly, never inferred from
    // organization-wide inventory, a display name, or a valid credential alone.
    verify_project(
        &api.get(&["projects", "show", project])?,
        project,
        project_name,
    )?;
    let mut candidate = None;
    let mut ids = BTreeSet::new();
    for app in list(
        api,
        &["apps", "list"],
        &format!("/v2/projects/{project}/apps"),
    )? {
        let app_id = resource_id(&app, "app")?;
        if !ids.insert(app_id.to_owned())
            || app["project_id"] != project
            || !app["type"].as_str().is_some_and(release_asc::identifier)
            || app["type"] != "app_store" && !app["app_store"].is_null()
            || app["mac_app_store"]["bundle_id"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(bundle))
        {
            return Err(conflict());
        }
        if app["type"] == "app_store" {
            let remote_bundle = app["app_store"]["bundle_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(contract)?;
            if remote_bundle != bundle && remote_bundle.eq_ignore_ascii_case(bundle) {
                return Err(conflict());
            }
        }
        if app["type"] == "app_store" && app["app_store"]["bundle_id"] == bundle {
            if pinned.is_some_and(|s| s != app_id) || candidate.replace(app_id.to_owned()).is_some()
            {
                return Err(conflict());
            }
        } else if pinned == Some(app_id) {
            return Err(conflict());
        }
    }
    let Some(id) = candidate else {
        return if pinned.is_some() {
            Err(conflict())
        } else {
            Ok(None)
        };
    };
    let detail = api.get(&["apps", "show", &id])?;
    verify_app(&detail, project, &id, bundle)?;
    let store = &detail["app_store"];
    Ok(Some(AppleApp {
        id,
        name: detail["name"].as_str().ok_or_else(contract)?.to_owned(),
        credentials: store["app_store_connect_api_key_configured"] == true
            && store["subscription_key_configured"] == true,
    }))
}

fn verify_project(detail: &Value, project: &str, name: Option<&str>) -> Outcome {
    if resource_id(detail, "project")? != project
        || !detail["name"].is_string()
        || name.is_some_and(|s| s != detail["name"])
    {
        return Err(conflict());
    }
    Ok(())
}

fn verify_app(detail: &Value, project: &str, app: &str, bundle: &str) -> Outcome {
    if resource_id(detail, "app")? != app
        || detail["project_id"] != project
        || detail["type"] != "app_store"
        || detail["app_store"]["bundle_id"] != bundle
    {
        return Err(conflict());
    }
    Ok(())
}

fn bundle(p: &AutomationProject) -> Outcome<&str> {
    p.app.bundle_id.as_deref().filter(|s| id(s)).ok_or_else(|| {
        Failed::blocked(
            "revenuecat_bundle_missing",
            "Set the intended app.bundle_id before resolving RevenueCat.",
        )
    })
}

pub(crate) fn binding(
    p: &AutomationProject,
    d: Deadline,
    cli_session: bool,
) -> Outcome<BoundApp<'_>> {
    let app = p
        .app
        .revenuecat_apple_app_id
        .as_deref()
        .filter(|s| id(s))
        .ok_or_else(|| {
            Failed::blocked(
                "revenuecat_app_unbound",
                "Bind the verified app.revenuecat_apple_app_id first.",
            )
        })?;
    let project_name = p.spec.setup.revenuecat_project_name.as_deref();
    let bundle = bundle(p)?;
    if cli_session {
        let project = p
            .app
            .revenuecat_project_id
            .as_deref()
            .filter(|s| id(s))
            .ok_or_else(|| {
                Failed::blocked(
                    "revenuecat_project_unbound",
                    "Set the approved app.revenuecat_project_id before reading RevenueCat.",
                )
            })?;
        let api = Api {
            project,
            access: Access::Session(Session::open(&p.root, "rc", d)?),
        };
        // Do not enumerate unrelated projects or apps in a user's session.
        verify_project(
            &api.get(&["projects", "show", project])?,
            project,
            project_name,
        )?;
        verify_app(&api.get(&["apps", "show", app])?, project, app, bundle)?;
        return Ok(BoundApp { app, api });
    }
    let project = selected(project_id(p)?, env::var_os("RC_PROJECT_ID").as_deref())?;
    let key = api_key(env::var_os("RC_API_KEY"))?.ok_or_else(|| {
        Failed::blocked(
            "revenuecat_credentials_unavailable",
            "Provide a scoped RevenueCat v2 RC_API_KEY in the environment, or read with --cli-session through an existing rc session.",
        )
    })?;
    let api = Api {
        project,
        access: Access::Key(Cli::scoped(p, project, key, d)?),
    };
    apple_app(&api, project, project_name, bundle, Some(app))?.ok_or_else(conflict)?;
    Ok(BoundApp { app, api })
}

pub(crate) fn session_status(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let bound = binding(p, d, true)?;
    Ok(Discovery {
        evidence: json!({
            "project_id": bound.api.project,
            "apple_app_id": bound.app,
            "bundle_id": p.app.bundle_id,
            "app_store_verified": true,
        }),
        ..Discovery::default()
    })
}

pub(crate) fn session_catalog(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let (approved, hash) = catalog(p)?.ok_or_else(missing_catalog)?;
    let bound = binding(p, d, true)?;
    let mut diff = Diff::default();
    Graph {
        api: &bound.api,
        project: bound.api.project,
        apple: bound.app,
        app: &p.app,
    }
    .reconcile(&approved, &mut diff)?;
    let mut result = Discovery {
        evidence: json!({
            "project_id":bound.api.project,"apple_app_id":bound.app,"bundle_id":p.app.bundle_id,
            "app_store_verified":true,"catalog_sha256":hash,"catalog_ids":diff.ids,
            "apple_mappings_verified":diff.pending.is_empty(),
            "current_offering_verified":diff.current,"test_store_mappings_verified":diff.test_store,
            "asc_products":"NOT_TESTED","sdk":"NOT_TESTED","purchases":"NOT_TESTED"
        }),
        ..Discovery::default()
    };
    diff.report_gaps(&mut result);
    if !diff.pending.is_empty() {
        result.blockers.push("Reconcile missing Apple catalog resources, labels or links with an authenticated RevenueCat setup plan.".into());
    }
    Ok(result)
}

fn sdk(
    api: &impl Reader,
    project: &str,
    app: &str,
    matches: impl Fn(&str) -> bool,
) -> Outcome<bool> {
    let keys = list(
        api,
        &["apps", "keys", app],
        &format!("/v2/projects/{project}/apps/{app}/public_api_keys"),
    )?;
    for item in &keys {
        if item["object"] != "public_api_key" || item["app_id"] != app {
            return Err(conflict());
        }
    }
    Ok(keys.iter().any(|item| {
        item["environment"] == "production"
            && item["key"]
                .as_str()
                .is_some_and(|key| key.starts_with("appl_") && key.len() > 5 && matches(key))
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    current_offering: Option<String>,
    test_store_app_id: Option<String>,
    products: Vec<Product>,
    entitlements: Vec<Mapping>,
    offerings: Vec<Offering>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Product {
    store_id: String,
    test_store_id: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    display_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    lookup_key: String,
    display_name: String,
    store_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Offering {
    lookup_key: String,
    display_name: String,
    packages: Vec<Mapping>,
}

fn label(s: &str, max: usize) -> bool {
    !s.is_empty() && s.trim() == s && !s.chars().any(char::is_control) && s.chars().count() <= max
}

fn unique<'a>(items: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
    let mut keys = BTreeSet::new();
    for (key, name) in items {
        if !label(key, 200) || !label(name, 1500) || !keys.insert(key) {
            return false;
        }
    }
    true
}

impl Catalog {
    fn validate(&self, app: &App) -> Outcome {
        let stores: BTreeSet<_> = self.products.iter().map(|p| p.store_id.as_str()).collect();
        let valid_mappings = |entries: &[Mapping], package: bool| {
            unique(
                entries
                    .iter()
                    .map(|m| (m.lookup_key.as_str(), m.display_name.as_str())),
            ) && entries.iter().all(|m| {
                !m.store_ids.is_empty()
                    && (!package || m.store_ids.len() == 1)
                    && m.store_ids.iter().all(|s| stores.contains(s.as_str()))
                    && m.store_ids.iter().collect::<BTreeSet<_>>().len() == m.store_ids.len()
            })
        };
        let mut test_ids = BTreeSet::new();
        if self
            .test_store_app_id
            .as_deref()
            .is_some_and(|s| !id(s) || Some(s) == app.revenuecat_apple_app_id.as_deref())
            || self
                .products
                .iter()
                .any(|p| match (&self.test_store_app_id, &p.test_store_id) {
                    (Some(_), Some(key)) => !release_asc::identifier(key) || !test_ids.insert(key),
                    (None, None) => false,
                    _ => true,
                })
            || self
                .current_offering
                .as_ref()
                .is_some_and(|key| !self.offerings.iter().any(|o| &o.lookup_key == key))
        {
            return Err(invalid());
        }
        if stores.is_empty()
            || stores.len() != self.products.len()
            || self.products.iter().any(|p| {
                !id(&p.store_id)
                    || !label(&p.display_name, 1500)
                    || !matches!(
                        p.kind.as_str(),
                        "subscription"
                            | "non_renewing_subscription"
                            | "consumable"
                            | "non_consumable"
                    )
                    || app
                        .asc_store_product_ids
                        .as_ref()
                        .is_some_and(|ids| !ids.contains(&p.store_id))
            })
            || !valid_mappings(&self.entitlements, false)
            || !unique(
                self.offerings
                    .iter()
                    .map(|o| (o.lookup_key.as_str(), o.display_name.as_str())),
            )
            || self
                .offerings
                .iter()
                .any(|o| !valid_mappings(&o.packages, true))
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn apple(&self, store: &BTreeMap<String, String>) -> Outcome {
        if self.products.iter().any(|p| {
            store
                .get(&p.store_id)
                .is_none_or(|kind| !kind.eq_ignore_ascii_case(&p.kind))
        }) {
            return Err(Failed::blocked(
                "revenuecat_asc_mismatch",
                "Create or reconcile the exact product IDs and types on this App Store Connect app before changing RevenueCat.",
            ));
        }
        Ok(())
    }
}

fn catalog(p: &AutomationProject) -> Outcome<Option<(Catalog, String)>> {
    let Some(name) = p.spec.setup.revenuecat_catalog.as_deref() else {
        return Ok(None);
    };
    if Path::new(name).is_absolute() {
        return Err(invalid());
    }
    let path = p.root.join(name);
    let meta = operation::owned_path(&p.root, &path, false).map_err(|_| invalid())?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    let actual = file.metadata()?;
    if actual.dev() != meta.dev() || actual.ino() != meta.ino() || actual.len() > 65536 {
        return Err(invalid());
    }
    let mut bytes = Vec::with_capacity(actual.len() as usize);
    file.take(65537).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != actual.len() {
        return Err(invalid());
    }
    let catalog: Catalog = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    catalog.validate(&p.app)?;
    Ok(Some((catalog, plan::hash(&bytes))))
}

pub(crate) fn local(p: &AutomationProject) -> Outcome {
    catalog(p)?;
    selected(project_id(p)?, env::var_os("RC_PROJECT_ID").as_deref())?;
    bundle(p)?;
    Ok(())
}

fn missing_catalog() -> Failed {
    Failed::blocked(
        "revenuecat_catalog_missing",
        "Declare setup.revenuecat_catalog to verify the approved Apple product, entitlement, offering and package mappings.",
    )
}

struct Pending {
    change: Change,
    // Never deserialize executable arguments from an approval artifact.
    argv: Vec<String>,
}

#[derive(Default)]
struct Diff {
    pending: Vec<Pending>,
    current: Option<bool>,
    test_store: Option<bool>,
    verified: BTreeSet<String>,
    verified_creates: BTreeMap<String, String>,
    ids: BTreeMap<&'static str, BTreeSet<String>>,
    scope: String,
}

impl Diff {
    fn report_gaps(&self, result: &mut Discovery) {
        if self.current == Some(false) {
            result.blockers.push("Verify the approved current offering in RevenueCat. Biner does not switch live offerings.".into());
        }
        if self.test_store == Some(false) {
            result.blockers.push("Reconcile missing Test Store products or links on the pinned Test Store app. Biner does not write Test Store resources.".into());
        }
    }

    // Positive postconditions, not merely absence from the next diff: removing
    // a parent can also make an attachment disappear from the action list.
    fn verify(&mut self, argv: &[&str]) -> Outcome {
        self.verified.insert(plan::digest(&argv)?);
        Ok(())
    }
    fn verify_create(&mut self, argv: &[&str], id: &str) -> Outcome {
        let request = plan::digest(&argv)?;
        self.verified_creates.insert(request, id.to_owned());
        Ok(())
    }
    fn push(&mut self, argv: &[&str], target: &str, before: Value) -> Outcome {
        let after = json!({"scope_sha256": self.scope, "request_sha256": plan::digest(&argv)?});
        let change = Change {
            kind: format!("revenuecat.{}.{}", argv[0], argv[1]),
            target: target.to_owned(),
            before,
            after,
        };
        self.pending.push(Pending {
            change,
            argv: argv.iter().map(|s| s.to_string()).collect(),
        });
        Ok(())
    }

    fn remember(
        &mut self,
        kind: &'static str,
        remote: &Value,
        display: &str,
        pinned: Option<&Vec<String>>,
    ) -> Outcome<String> {
        let rid = remote["id"].as_str().ok_or_else(contract)?;
        if !self.ids.entry(kind).or_default().insert(rid.to_owned()) {
            return Err(conflict());
        }
        if remote["display_name"] == display {
            self.verify(&[kind, "update", rid, "--display-name", display])?;
        } else {
            if !(remote["display_name"].is_string()
                || kind == "products" && remote.get("display_name") == Some(&Value::Null))
            {
                return Err(contract());
            }
            if !pinned.is_some_and(|ids| ids.iter().any(|id| id == rid)) {
                return Err(Failed::blocked(
                    "revenuecat_unbound_update",
                    "Bind the existing RevenueCat resource ID in app.revenuecat_*_ids before renaming it.",
                ));
            }
            self.push(
                &[kind, "update", rid, "--display-name", display],
                rid,
                json!({"display_name_sha256":plan::digest(&remote["display_name"])?}),
            )?;
        }
        Ok(rid.to_owned())
    }

    fn pins(&self, app: &App) -> Outcome {
        for (kind, pins) in [
            ("products", &app.revenuecat_product_ids),
            ("entitlements", &app.revenuecat_entitlement_ids),
            ("offerings", &app.revenuecat_offering_ids),
            ("packages", &app.revenuecat_package_ids),
        ] {
            if let Some(pins) = pins
                && pins
                    .iter()
                    .any(|id| self.ids.get(kind).is_none_or(|known| !known.contains(id)))
            {
                return Err(conflict());
            }
        }
        Ok(())
    }
}

struct Graph<'a, T> {
    api: &'a T,
    project: &'a str,
    apple: &'a str,
    app: &'a App,
}

#[derive(Default)]
struct Products {
    apple: BTreeMap<String, Value>,
    // Keyed by the corresponding Apple store ID, not by Test Store SKU.
    test: BTreeMap<String, Value>,
}

impl<T: Reader> Graph<'_, T> {
    fn products(&self, catalog: &Catalog, diff: &mut Diff) -> Outcome<Products> {
        let mut test_skus = BTreeMap::new();
        if let Some(test) = catalog.test_store_app_id.as_deref() {
            let detail = self.api.get(&["apps", "show", test])?;
            if test == self.apple
                || resource_id(&detail, "app")? != test
                || detail["project_id"] != self.project
                || detail["type"] != "test_store"
                || !detail["app_store"].is_null()
            {
                return Err(conflict());
            }
            for product in &catalog.products {
                test_skus.insert(
                    product.test_store_id.as_deref().ok_or_else(invalid)?,
                    product,
                );
            }
        }
        let mut products = Products::default();
        let mut ids = BTreeSet::new();
        for item in list(
            self.api,
            &["products", "list"],
            &format!("/v2/projects/{}/products", self.project),
        )? {
            let rid = resource_id(&item, "product")?;
            if !ids.insert(rid.to_owned()) {
                return Err(conflict());
            }
            let owner = item["app_id"]
                .as_str()
                .filter(|s| id(s))
                .ok_or_else(contract)?;
            if owner != self.apple && Some(owner) != catalog.test_store_app_id.as_deref() {
                continue;
            }
            let sku = item["store_identifier"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(contract)?;
            if owner == self.apple {
                if products.apple.insert(sku.to_owned(), item).is_some() {
                    return Err(conflict());
                }
            } else if let Some(desired) = test_skus.get(sku)
                && (item["state"] != "active"
                    || item["type"] != desired.kind
                    || products
                        .test
                        .insert(desired.store_id.clone(), item)
                        .is_some())
            {
                return Err(conflict());
            }
        }
        diff.test_store = catalog
            .test_store_app_id
            .as_ref()
            .map(|_| products.test.len() == catalog.products.len());
        Ok(products)
    }

    fn index(&self, kind: &str, args: &[&str], path: &str) -> Outcome<BTreeMap<String, Value>> {
        let mut by_key = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for item in list(
            self.api,
            args,
            &format!("/v2/projects/{}/{path}", self.project),
        )? {
            let rid = resource_id(&item, kind)?;
            if !ids.insert(rid.to_owned()) {
                return Err(conflict());
            }
            if matches!(kind, "entitlement" | "offering") && item["project_id"] != self.project {
                return Err(conflict());
            }
            let key = item["lookup_key"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(contract)?;
            if by_key.insert(key.to_owned(), item).is_some() {
                return Err(conflict());
            }
        }
        Ok(by_key)
    }

    fn links(
        &self,
        diff: &mut Diff,
        kind: &str,
        parent: &str,
        mapping: &Mapping,
        products: &Products,
        test_app: Option<&str>,
    ) -> Outcome {
        let mut missing = BTreeMap::new();
        for store in &mapping.store_ids {
            for product in [products.apple.get(store), products.test.get(store)]
                .into_iter()
                .flatten()
            {
                missing.insert(resource_id(product, "product")?, product);
            }
        }
        for entry in list(
            self.api,
            &[kind, "products", parent],
            &format!("/v2/projects/{}/{kind}/{parent}/products", self.project),
        )? {
            let product = if kind == "packages" {
                &entry["product"]
            } else {
                &entry
            };
            let rid = resource_id(product, "product")?;
            let owner = product["app_id"]
                .as_str()
                .filter(|s| id(s))
                .ok_or_else(contract)?;
            if owner != self.apple && Some(owner) != test_app {
                if missing.contains_key(rid) {
                    return Err(conflict());
                }
                continue;
            }
            let expected = missing.remove(rid).ok_or_else(conflict)?;
            if expected["app_id"] != owner
                || product["state"] != "active"
                || product["store_identifier"] != expected["store_identifier"]
                || product["type"] != expected["type"]
                || (kind == "packages" && entry["eligibility_criteria"] != "all")
            {
                return Err(conflict());
            }
            if owner == self.apple {
                diff.verify(&[kind, "attach", parent, rid])?;
            }
        }
        for (product, row) in missing {
            if row["app_id"] != self.apple {
                diff.test_store = Some(false);
                continue;
            }
            diff.push(
                &[kind, "attach", parent, product],
                &format!("{parent}/{product}"),
                Value::Null,
            )?;
        }
        Ok(())
    }

    fn reconcile(&self, catalog: &Catalog, diff: &mut Diff) -> Outcome {
        let key_label = |key: &str| {
            if id(key) || key.strip_prefix("$rc_").is_some_and(id) {
                key.to_owned()
            } else {
                plan::hash(key.as_bytes())
            }
        };
        let products = self.products(catalog, diff)?;
        let test = catalog.test_store_app_id.as_deref();
        for desired in &catalog.products {
            let key = &desired.store_id;
            let create = [
                "products",
                "create",
                "--app-id",
                self.apple,
                "--store-id",
                key,
                "--type",
                &desired.kind,
                "--display-name",
                &desired.display_name,
            ];
            if let Some(row) = products.apple.get(key) {
                if row["type"] != desired.kind || row["state"] != "active" {
                    return Err(conflict());
                }
                let product = diff.remember(
                    "products",
                    row,
                    &desired.display_name,
                    self.app.revenuecat_product_ids.as_ref(),
                )?;
                if row["display_name"] == desired.display_name {
                    diff.verify_create(&create, &product)?;
                }
            } else {
                diff.push(&create, &format!("{}/{key}", self.apple), Value::Null)?;
            }
        }
        let entitlements = self.index("entitlement", &["entitlements", "list"], "entitlements")?;
        for entry in &catalog.entitlements {
            let create = [
                "entitlements",
                "create",
                "--lookup-key",
                &entry.lookup_key,
                "--display-name",
                &entry.display_name,
            ];
            if let Some(row) = entitlements.get(&entry.lookup_key) {
                if row["state"] != "active" {
                    return Err(conflict());
                }
                let ent = diff.remember(
                    "entitlements",
                    row,
                    &entry.display_name,
                    self.app.revenuecat_entitlement_ids.as_ref(),
                )?;
                if row["display_name"] == entry.display_name {
                    diff.verify_create(&create, &ent)?;
                }
                self.links(diff, "entitlements", &ent, entry, &products, test)?;
            } else {
                diff.test_store = test.map(|_| false);
                diff.push(&create, &key_label(&entry.lookup_key), Value::Null)?;
            }
        }
        let offerings = self.index("offering", &["offerings", "list"], "offerings")?;
        if let Some(key) = &catalog.current_offering {
            let mut current = None;
            for (lookup, row) in &offerings {
                if row["is_current"].as_bool().ok_or_else(contract)?
                    && current.replace(lookup).is_some()
                {
                    return Err(conflict());
                }
            }
            diff.current = Some(current == Some(key));
        }
        for offering in &catalog.offerings {
            let create = [
                "offerings",
                "create",
                "--lookup-key",
                &offering.lookup_key,
                "--display-name",
                &offering.display_name,
            ];
            let Some(row) = offerings.get(&offering.lookup_key) else {
                diff.test_store = test.map(|_| false);
                diff.push(&create, &key_label(&offering.lookup_key), Value::Null)?;
                continue;
            };
            if row["state"] != "active" {
                return Err(conflict());
            }
            let offer = diff.remember(
                "offerings",
                row,
                &offering.display_name,
                self.app.revenuecat_offering_ids.as_ref(),
            )?;
            if row["display_name"] == offering.display_name {
                diff.verify_create(&create, &offer)?;
            }
            let packages = self.index(
                "package",
                &["offerings", "packages", &offer],
                &format!("offerings/{offer}/packages"),
            )?;
            for entry in &offering.packages {
                let create = [
                    "packages",
                    "create",
                    &offer,
                    "--lookup-key",
                    &entry.lookup_key,
                    "--display-name",
                    &entry.display_name,
                ];
                if let Some(row) = packages.get(&entry.lookup_key) {
                    let pkg = diff.remember(
                        "packages",
                        row,
                        &entry.display_name,
                        self.app.revenuecat_package_ids.as_ref(),
                    )?;
                    if row["display_name"] == entry.display_name {
                        diff.verify_create(&create, &pkg)?;
                    }
                    self.links(diff, "packages", &pkg, entry, &products, test)?;
                } else {
                    diff.test_store = test.map(|_| false);
                    diff.push(
                        &create,
                        &format!("{offer}/{}", key_label(&entry.lookup_key)),
                        Value::Null,
                    )?;
                }
            }
        }
        diff.pins(self.app)
    }
}

fn discover(
    p: &AutomationProject,
    api: &Api<'_>,
    d: Deadline,
    apple_context: &mut super::apple::ReadContext,
) -> Outcome<(Discovery, Vec<Pending>)> {
    let catalog = catalog(p)?;
    let project = api.project;
    let bundle = bundle(p)?;
    let project_name = p.spec.setup.revenuecat_project_name.as_deref();
    let pinned = p.app.revenuecat_apple_app_id.as_deref();
    let apple = apple_app(api, project, project_name, bundle, pinned)?;
    let mut result = Discovery {
        evidence: json!({
            "credential_source": api.source(),
            "project_id": project, "apple_app_id": apple.as_ref().map(|app| &app.id),
            "bundle_id": bundle, "apple_app_verified": apple.is_some(),
            "asc_catalog": "NOT_TESTED", "runtime_purchases": "NOT_TESTED",
        }),
        ..Discovery::default()
    };
    let mut diff = Diff {
        scope: plan::digest(&(
            project,
            project_name,
            pinned,
            bundle,
            p.team(),
            p.asc_id(),
            catalog.as_ref().map(|(_, hash)| hash),
            &p.app.revenuecat_product_ids,
            &p.app.revenuecat_entitlement_ids,
            &p.app.revenuecat_offering_ids,
            &p.app.revenuecat_package_ids,
        ))?,
        ..Diff::default()
    };
    let mut sdk_verified = false;
    let mut credentials = false;
    let mut catalog_verified = false;
    if let Some(app) = &apple {
        if p.app.name.as_deref() == Some(app.name.as_str()) {
            diff.verify_create(
                &[
                    "apps",
                    "create",
                    "--type",
                    "app_store",
                    "--bundle-id",
                    bundle,
                    "--name",
                    &app.name,
                ],
                &app.id,
            )?;
        }
        credentials = app.credentials;
        result.evidence["apple_credentials_configured"] = json!(credentials);
        if !credentials {
            result.blockers.push("Configure the Apple IAP and App Store Connect credentials for this exact RevenueCat app. Biner never uploads Apple keys.".into());
        }
        if p.spec.setup.sdk_config.is_some() {
            match sdk(api, project, &app.id, |key| {
                super::sentry::sdk_matches(p, "REVENUECAT_API_KEY", key, d)
            }) {
                Ok(ok) => sdk_verified = ok,
                Err(e) if e.code == "provider_access_denied" => result.blockers.push(e.message),
                Err(e) => return super::with_evidence(Err(e), &result.evidence),
            }
        }
        result.evidence["sdk_verified"] = json!(sdk_verified);
        if !sdk_verified {
            result.blockers.push("Match REVENUECAT_API_KEY in the target's setup.sdk_config to the production App Store public SDK key.".into());
        }
        if pinned.is_none() {
            result.blockers.push("Verify and pin app.revenuecat_apple_app_id to this exact App Store app before planning catalog writes.".into());
        } else if let Some((approved, _)) = &catalog {
            let check = super::apple::store_products(p, d, apple_context)
                .and_then(|store| approved.apple(&store));
            super::with_evidence(check, &result.evidence)?;
            result.evidence["asc_catalog"] = "PASS".into();
            let graph = Graph {
                api,
                project,
                apple: &app.id,
                app: &p.app,
            };
            super::with_evidence(graph.reconcile(approved, &mut diff), &result.evidence)?;
            catalog_verified = diff.pending.is_empty();
        } else {
            result.blockers.push(missing_catalog().message);
        }
    } else {
        let name = p
            .app
            .name
            .as_deref()
            .filter(|s| label(s, 255))
            .ok_or_else(|| {
                Failed::blocked(
                    "revenuecat_app_name_missing",
                    "Set app.name for the new RevenueCat Apple app.",
                )
            })?;
        if !project_name.is_some_and(|s| label(s, 255)) || catalog.is_none() {
            return Err(Failed::blocked(
                "revenuecat_app_intent_missing",
                "Set setup.revenuecat_project_name and setup.revenuecat_catalog to request a new App Store app in the bound RevenueCat project.",
            ));
        }
        let store = super::with_evidence(
            super::apple::store_products(p, d, apple_context),
            &result.evidence,
        )?;
        if let Some((approved, _)) = &catalog {
            super::with_evidence(approved.apple(&store), &result.evidence)?;
            result.evidence["asc_catalog"] = "PASS".into();
        }
        diff.push(
            &[
                "apps",
                "create",
                "--type",
                "app_store",
                "--bundle-id",
                bundle,
                "--name",
                name,
            ],
            &format!("{project}/{bundle}"),
            Value::Null,
        )?;
    }
    diff.report_gaps(&mut result);
    result.evidence["apple_credentials_configured"] = json!(credentials);
    result.evidence["sdk_verified"] = json!(sdk_verified);
    result.evidence["catalog_verified"] =
        json!(catalog_verified && diff.current != Some(false) && diff.test_store != Some(false));
    result.evidence["current_offering_verified"] = json!(diff.current);
    result.evidence["test_store_mappings_verified"] = json!(diff.test_store);
    result.evidence["catalog_ids"] = json!(diff.ids);
    result.evidence["scope_sha256"] = json!(diff.scope);
    result.evidence["verified_requests"] = json!(diff.verified);
    result.evidence["verified_creates"] = json!(diff.verified_creates);
    Ok((result, diff.pending))
}

pub(crate) fn observed(action: &Change, fresh: &Discovery, receipt: Option<&str>) -> bool {
    let Some(request) = action.after["request_sha256"].as_str() else {
        return false;
    };
    if fresh.evidence["scope_sha256"] != action.after["scope_sha256"] {
        return false;
    }
    if action.kind.ends_with(".create") {
        return fresh.evidence["verified_creates"][request]
            .as_str()
            .is_some_and(|rid| id(rid) && receipt.is_none_or(|r| r == rid));
    }
    receipt.is_none_or(|r| r == action.target)
        && fresh.evidence["verified_requests"]
            .as_array()
            .is_some_and(|verified| verified.contains(&action.after["request_sha256"]))
}

pub(crate) fn inspect(
    p: &AutomationProject,
    d: Deadline,
    apple: &mut super::apple::ReadContext,
) -> Outcome<Discovery> {
    let (mut result, pending) = discover(p, &api(p, d)?, d, apple)?;
    result.changes = pending.into_iter().map(|entry| entry.change).collect();
    Ok(result)
}

pub(crate) fn apply(
    p: &AutomationProject,
    action: &Change,
    d: Deadline,
    before_write: impl FnOnce() -> Outcome,
) -> Outcome<Option<String>> {
    let api = api(p, d)?;
    let (_, pending) = discover(p, &api, d, &mut super::apple::ReadContext::default())?;
    let next = pending
        .into_iter()
        .find(|op| &op.change == action)
        .ok_or_else(|| {
            Failed::blocked(
                "stale_plan",
                "RevenueCat inputs or state changed. Review a fresh authenticated plan.",
            )
        })?;
    let args: Vec<_> = next.argv.iter().map(String::as_str).collect();
    before_write()?;
    let response = api.call(&args, true)?;
    if args[1] == "attach" {
        let parent = if args[0] == "packages" {
            "package_id"
        } else {
            "entitlement_id"
        };
        if response["ok"] != true
            || response[parent] != args[2]
            || response["product_ids"] != json!([args[3]])
        {
            return Err(contract());
        }
        Ok(None)
    } else {
        let rid = resource_id(&response, args[0].trim_end_matches('s'))?;
        if args[1] == "update" && rid != args[2] {
            return Err(conflict());
        }
        Ok(Some(rid.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, time::Instant};

    // Sanitized v2 examples from /docs/api-v2/{project,app,product,package,
    // entitlement,offering}; CLI envelopes and association shapes from
    // github.com/RevenueCat/cli/tree/v1.0.1/internal/cli.
    struct Fixture(BTreeMap<&'static str, Value>);

    impl Reader for Fixture {
        fn get(&self, args: &[&str]) -> Outcome<Value> {
            let command = args.join(" ");
            Ok(self
                .0
                .get(command.as_str())
                .unwrap_or_else(|| panic!("unexpected request: {command}"))
                .clone())
        }
    }

    fn page(path: &str, items: Value) -> Value {
        json!({"object":"list","url":format!("/v2/projects/projX/{path}"),"items":items})
    }

    fn product() -> Value {
        json!({"object":"product","id":"prodX","type":"non_consumable","app_id":"appX","state":"active","store_identifier":"com.example.pro","display_name":"Lifetime"})
    }

    fn data() -> Fixture {
        let project = json!({"object":"project","id":"projX","name":"Example"});
        let app = json!({"object":"app","name":"Example iOS","id":"appX","type":"app_store","project_id":"projX","app_store":{"bundle_id":"com.example","subscription_key_configured":true,"app_store_connect_api_key_configured":true}});
        Fixture(BTreeMap::from([
            ("projects show projX", project),
            ("apps list", page("apps", json!([app]))),
            ("apps show appX", app),
            (
                "apps keys appX",
                page(
                    "apps/appX/public_api_keys",
                    json!([{"object":"public_api_key","app_id":"appX","key":"test_private","environment":"production"},{"object":"public_api_key","app_id":"appX","key":"appl_owned","environment":"production"}]),
                ),
            ),
            ("products list", page("products", json!([product()]))),
            (
                "entitlements list",
                page(
                    "entitlements",
                    json!([{"object":"entitlement","id":"entlX","project_id":"projX","lookup_key":"pro","display_name":"Pro","state":"active"}]),
                ),
            ),
            (
                "entitlements products entlX",
                page("entitlements/entlX/products", json!([product()])),
            ),
            (
                "offerings list",
                page(
                    "offerings",
                    json!([{"object":"offering","id":"ofrngX","lookup_key":"default","project_id":"projX","display_name":"Standard","is_current":true,"state":"active"}]),
                ),
            ),
            (
                "offerings packages ofrngX",
                page(
                    "offerings/ofrngX/packages",
                    json!([{"object":"package","id":"pkgX","lookup_key":"$rc_lifetime","display_name":"Lifetime"}]),
                ),
            ),
            (
                "packages products pkgX",
                page(
                    "packages/pkgX/products",
                    json!([{"product":product(),"eligibility_criteria":"all"}]),
                ),
            ),
        ]))
    }

    fn approved() -> Catalog {
        serde_json::from_value(json!({
            "products":[{"store_id":"com.example.pro","type":"non_consumable","display_name":"Lifetime"}],
            "entitlements":[{"lookup_key":"pro","display_name":"Pro","store_ids":["com.example.pro"]}],
            "offerings":[{"lookup_key":"default","display_name":"Standard","packages":[{"lookup_key":"$rc_lifetime","display_name":"Lifetime","store_ids":["com.example.pro"]}]}]
        })).unwrap()
    }

    fn plan_graph(api: &Fixture, app: &App) -> Outcome<Diff> {
        let mut diff = Diff {
            scope: "scope".into(),
            ..Diff::default()
        };
        Graph {
            api,
            app,
            project: "projX",
            apple: "appX",
        }
        .reconcile(&approved(), &mut diff)?;
        Ok(diff)
    }

    #[test]
    fn scoped_identity_cannot_cross_projects_bundles_or_test_store() {
        let mut api = data();
        let bind =
            |api: &Fixture| apple_app(api, "projX", Some("Example"), "com.example", Some("appX"));
        assert!(bind(&api).unwrap().unwrap().credentials);
        assert!(apple_app(&api, "projX", Some("Other"), "com.example", None).is_err());
        assert!(apple_app(&api, "projX", None, "com.example", Some("appOther")).is_err());
        api.0.get_mut("apps show appX").unwrap()["type"] = json!("test_store");
        assert!(bind(&api).is_err());
        api.0.get_mut("apps list").unwrap()["items"][0]["project_id"] = json!("projOther");
        assert!(bind(&api).is_err());
        api.0.get_mut("apps list").unwrap()["items"] = json!([]);
        assert!(bind(&api).is_err());
        assert!(
            apple_app(&api, "projX", None, "com.example", None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn pinned_details_require_the_exact_project_app_store_and_bundle() {
        let api = data();
        let project = &api.0["projects show projX"];
        assert!(verify_project(project, "projOther", None).is_err());
        assert!(verify_project(project, "projX", Some("Other")).is_err());
        let detail = &api.0["apps show appX"];
        assert!(verify_app(detail, "projX", "appX", "com.example").is_ok());
        assert!(verify_app(detail, "projOther", "appX", "com.example").is_err());
        assert!(verify_app(detail, "projX", "appOther", "com.example").is_err());
        assert!(verify_app(detail, "projX", "appX", "com.Example").is_err());
        let mut test = detail.clone();
        test["type"] = json!("test_store");
        assert!(verify_app(&test, "projX", "appX", "com.example").is_err());
    }

    #[test]
    fn test_store_can_coexist_but_cannot_hide_an_apple_app() {
        let mut api = data();
        let find = |api: &Fixture| apple_app(api, "projX", None, "com.example", None);
        let test = json!({"object":"app","id":"testApp","project_id":"projX","type":"test_store"});
        let apple = api.0["apps show appX"].clone();
        api.0.get_mut("apps list").unwrap()["items"] = json!([test, apple]);
        assert_eq!(find(&api).unwrap().unwrap().id, "appX");
        api.0.get_mut("apps list").unwrap()["items"][0]["id"] = json!("appX");
        assert!(find(&api).is_err());
        api.0.get_mut("apps list").unwrap()["items"] = json!([apple]);
        api.0.get_mut("apps list").unwrap()["items"][0]["type"] = json!("test_store");
        assert!(find(&api).is_err());
    }

    #[test]
    fn sdk_requires_production_key_for_this_apple_app() {
        let mut api = data();
        assert!(sdk(&api, "projX", "appX", |k| k == "appl_owned").unwrap());
        assert!(!sdk(&api, "projX", "appX", |k| k == "test_private").unwrap());
        api.0.get_mut("apps keys appX").unwrap()["items"][1]["environment"] = json!("sandbox");
        assert!(!sdk(&api, "projX", "appX", |_| true).unwrap());
        api.0.get_mut("apps keys appX").unwrap()["items"][1]["app_id"] = json!("appOther");
        assert!(sdk(&api, "projX", "appX", |_| true).is_err());
    }

    #[test]
    fn catalog_rejects_unknown_targets_duplicates_and_wrong_apple_type() {
        let mut desired = approved();
        let app = App::default();
        desired.validate(&app).unwrap();
        desired
            .apple(&BTreeMap::from([(
                "com.example.pro".into(),
                "NON_CONSUMABLE".into(),
            )]))
            .unwrap();
        assert!(
            desired
                .apple(&BTreeMap::from([(
                    "com.example.pro".into(),
                    "SUBSCRIPTION".into()
                )]))
                .is_err()
        );
        assert!(desired.apple(&BTreeMap::new()).is_err());
        desired.entitlements[0].store_ids[0] = "com.example.other".into();
        assert!(desired.validate(&app).is_err());
        let mut desired = approved();
        desired.products.extend(approved().products);
        assert!(desired.validate(&app).is_err());
        let mut desired = approved();
        desired.offerings[0].packages[0]
            .store_ids
            .push("com.example.pro".into());
        assert!(desired.validate(&app).is_err());
    }

    #[test]
    fn test_store_products_and_current_offering_are_separate_read_only_checks() {
        let app = App::default();
        let mut desired = approved();
        desired.current_offering = Some("default".into());
        desired.test_store_app_id = Some("appT".into());
        assert!(desired.validate(&app).is_err());
        desired.products[0].test_store_id = Some("test_lifetime".into());
        desired.validate(&app).unwrap();
        let mut api = data();
        api.0.insert(
            "apps show appT",
            json!({"object":"app","id":"appT","project_id":"projX","type":"test_store"}),
        );
        let test = json!({"object":"product","id":"prodT","app_id":"appT","state":"active","store_identifier":"test_lifetime","type":"non_consumable"});
        let check = |api: &Fixture| -> Outcome<Diff> {
            let mut diff = Diff::default();
            Graph {
                api,
                app: &app,
                project: "projX",
                apple: "appX",
            }
            .reconcile(&desired, &mut diff)?;
            assert!(diff.pending.is_empty());
            Ok(diff)
        };
        assert_eq!(check(&api).unwrap().test_store, Some(false));
        for key in ["products list", "entitlements products entlX"] {
            api.0.get_mut(key).unwrap()["items"] = json!([product(), test]);
        }
        assert_eq!(check(&api).unwrap().test_store, Some(false));
        api.0.get_mut("packages products pkgX").unwrap()["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"product":test,"eligibility_criteria":"all"}));
        let observed = check(&api).unwrap();
        assert_eq!(
            (observed.current, observed.test_store),
            (Some(true), Some(true))
        );
        api.0.get_mut("offerings list").unwrap()["items"][0]["is_current"] = json!(false);
        assert_eq!(check(&api).unwrap().current, Some(false));
        for (key, pointer, bad) in [
            ("apps show appT", "/project_id", "other"),
            ("apps show appT", "/type", "app_store"),
            ("products list", "/items/1/type", "subscription"),
            (
                "packages products pkgX",
                "/items/1/eligibility_criteria",
                "other",
            ),
            ("entitlements products entlX", "/items/1/id", "other"),
        ] {
            let value = std::mem::replace(
                api.0.get_mut(key).unwrap().pointer_mut(pointer).unwrap(),
                json!(bad),
            );
            assert!(check(&api).is_err());
            *api.0.get_mut(key).unwrap().pointer_mut(pointer).unwrap() = value;
        }
    }

    #[test]
    fn create_only_resolved_nodes_and_prove_partial_success_before_replanning() {
        let mut api = data();
        let app = App::default();
        let complete = plan_graph(&api, &app).unwrap();
        assert!(complete.pending.is_empty());
        let confirmed = Discovery {
            evidence: json!({"scope_sha256":complete.scope,"verified_requests":complete.verified,"verified_creates":complete.verified_creates}),
            ..Discovery::default()
        };
        for name in ["entitlements products entlX", "packages products pkgX"] {
            api.0.get_mut(name).unwrap()["items"] = json!([]);
        }
        let links = plan_graph(&api, &app).unwrap();
        assert_eq!(links.pending.len(), 2);
        assert_eq!(
            links.pending[0].argv,
            ["entitlements", "attach", "entlX", "prodX"]
        );
        assert_eq!(
            links.pending[1].argv,
            ["packages", "attach", "pkgX", "prodX"]
        );
        for op in &links.pending {
            assert!(observed(&op.change, &confirmed, None));
        }
        for name in ["products list", "entitlements list", "offerings list"] {
            api.0.get_mut(name).unwrap()["items"] = json!([]);
        }
        let empty = plan_graph(&api, &app).unwrap();
        let lost = Discovery {
            evidence: json!({"scope_sha256":empty.scope,"verified_requests":empty.verified}),
            ..Discovery::default()
        };
        assert!(!observed(&links.pending[0].change, &lost, None));
        assert_eq!(empty.pending.len(), 3);
        assert_eq!(
            empty.pending[0].argv,
            [
                "products",
                "create",
                "--app-id",
                "appX",
                "--store-id",
                "com.example.pro",
                "--type",
                "non_consumable",
                "--display-name",
                "Lifetime"
            ]
        );
        assert_eq!(
            empty.pending[1].argv,
            [
                "entitlements",
                "create",
                "--lookup-key",
                "pro",
                "--display-name",
                "Pro"
            ]
        );
        assert_eq!(
            empty.pending[2].argv,
            [
                "offerings",
                "create",
                "--lookup-key",
                "default",
                "--display-name",
                "Standard"
            ]
        );
        for op in &empty.pending {
            assert!(observed(&op.change, &confirmed, None));
            assert!(!observed(&op.change, &confirmed, Some("other")));
        }
        assert!(observed(
            &empty.pending[0].change,
            &confirmed,
            Some("prodX")
        ));
        let mut partial = data();
        partial.0.get_mut("offerings packages ofrngX").unwrap()["items"] = json!([]);
        let packages = plan_graph(&partial, &app).unwrap();
        assert_eq!(packages.pending.len(), 1);
        assert_eq!(
            packages.pending[0].argv,
            [
                "packages",
                "create",
                "ofrngX",
                "--lookup-key",
                "$rc_lifetime",
                "--display-name",
                "Lifetime"
            ]
        );
        assert!(observed(
            &packages.pending[0].change,
            &confirmed,
            Some("pkgX")
        ));
    }

    #[test]
    fn display_update_needs_bound_resource_and_exact_before_state() {
        let mut api = data();
        api.0.get_mut("products list").unwrap()["items"][0]["display_name"] = json!("old value");
        let mut app = App::default();
        assert!(plan_graph(&api, &app).is_err());
        app.revenuecat_product_ids = Some(vec!["prodX".into()]);
        let first = plan_graph(&api, &app).unwrap();
        assert_eq!(
            first.pending[0].argv,
            ["products", "update", "prodX", "--display-name", "Lifetime"]
        );
        assert!(
            !serde_json::to_string(&first.pending[0].change)
                .unwrap()
                .contains("old value")
        );
        api.0.get_mut("products list").unwrap()["items"][0]["display_name"] =
            json!("another value");
        let second = plan_graph(&api, &app).unwrap();
        assert_ne!(first.pending[0].change, second.pending[0].change);
        api.0.get_mut("packages products pkgX").unwrap()["items"][0]["product"]["id"] =
            json!("prodOther");
        assert!(plan_graph(&api, &app).is_err());
    }

    #[test]
    fn rejects_incomplete_pages_and_conflicting_resource_parents() {
        let mut api = data();
        let app = App::default();
        api.0.get_mut("products list").unwrap()["next_page"] =
            json!("https://other.invalid/v2/projects/projX/products?starting_after=prodX");
        assert!(plan_graph(&api, &app).is_err());
        api.0.get_mut("products list").unwrap()["next_page"] =
            json!("/v2/projects/projX/products?starting_after=prodX");
        let mut other = product();
        other["app_id"] = json!("testApp");
        other["id"] = json!("prodTest");
        api.0.insert(
            "api GET /projects/projX/products?starting_after=prodX",
            page("products", json!([other])),
        );
        assert!(plan_graph(&api, &app).unwrap().pending.is_empty());
        api.0.get_mut("entitlements list").unwrap()["items"][0]["project_id"] = json!("projOther");
        assert!(plan_graph(&api, &app).is_err());
    }

    #[test]
    fn isolated_cli_uses_known_args_and_never_forwards_provider_errors() {
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("rc");
        fs::write(&executable,r#"#!/bin/sh
[ "$HOME" = /var/empty ] && [ "$DO_NOT_TRACK" = 1 ] && [ "$RC_API_KEY" = sk_fixture ] && [ "$RC_PROJECT_ID" = projX ] || exit 1
[ "$PWD" = /var/empty ] || [ "$PWD" = /private/var/empty ] || exit 1
case "$*" in
"projects list --project-id projX --json --no-input") printf '%s\n' '{"schema_version":1,"data":{"items":[]}}' ;;
"apps list --project-id projX --json --no-input") printf '%s\n' '{"schema_version":1,"error":{"exit_code":4,"type":"authorization_error","message":"sk_fixture"}}' >&2; exit 4 ;;
"apps create --project-id projX --json --no-input") printf '%s\n' '{"schema_version":1,"error":{"exit_code":6,"retry_after_seconds":1}}' >&2; exit 6 ;;
*) exit 1 ;;
esac
"#).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let cli = || Cli {
            executable: executable.clone(),
            project: "projX",
            key: "sk_fixture".into(),
            deadline: Deadline(Instant::now() + Duration::from_secs(30)),
        };
        assert_eq!(
            cli().get(&["projects", "list"]).unwrap(),
            json!({"items":[]})
        );
        let denied = cli().get(&["apps", "list"]).unwrap_err();
        assert_eq!(denied.code, "provider_access_denied");
        assert!(!denied.message.contains("sk_fixture"));
        assert_eq!(
            cli().call(&["apps", "create"], true).unwrap_err().code,
            "revenuecat_rate_limited"
        );
        assert!(envelope(br#"{"schema_version":1,"data":{},"error":{}}"#).is_err());
        assert!(envelope(br#"{"schema_version":2,"data":{}}"#).is_err());
    }

    #[test]
    fn app_binding_selects_the_project_and_env_can_only_confirm_it() {
        assert_eq!(selected("projX", None).unwrap(), "projX");
        assert_eq!(
            selected("projX", Some(OsStr::new("projX"))).unwrap(),
            "projX"
        );
        let other = selected("projX", Some(OsStr::new("projOther"))).unwrap_err();
        assert_eq!(other.code, "revenuecat_project_mismatch");
        assert!(other.blocked);
    }

    #[test]
    fn a_present_key_keeps_the_key_path_even_when_unusable() {
        assert_eq!(api_key(None).unwrap(), None);
        assert_eq!(
            api_key(Some("sk_fixture".into())).unwrap().as_deref(),
            Some("sk_fixture")
        );
        for unusable in ["", "appl_public", "test_key", "sk bad"] {
            let error = api_key(Some(unusable.into())).unwrap_err();
            assert_eq!(error.code, "revenuecat_credentials_unavailable");
        }
    }

    fn rc_session(dir: &Path, project: Option<&str>) -> Outcome<Session> {
        let reply = |data: Value| json!({"schema_version":1,"data":data}).to_string();
        let api = data();
        let suffix = "--project-id projX --json --no-input --no-color";
        let mut cases = vec![
            (
                format!("apps list {suffix}"),
                reply(api.0["apps list"].clone()),
            ),
            (
                format!("apps show appX {suffix}"),
                reply(api.0["apps show appX"].clone()),
            ),
            (
                format!("entitlements attach entlX prodX {suffix}"),
                reply(json!({"ok":true,"entitlement_id":"entlX","product_ids":["prodX"]})),
            ),
        ];
        if let Some(id) = project {
            cases.push((
                format!("projects show projX {suffix}"),
                reply(json!({"object":"project","id":id,"name":"Example"})),
            ));
        }
        let mut script = String::from(
            "#!/bin/sh\n[ -z \"$RC_API_KEY$RC_PROJECT_ID\" ] || exit 9\ncase \"$*\" in\n\"--version\") echo 'rc version 1.0.1' ;;\n",
        );
        for (args, out) in cases {
            script.push_str(&format!("\"{args}\") printf '%s\\n' '{out}' ;;\n"));
        }
        script.push_str("*) exit 4 ;;\nesac\n");
        let exe = dir.join("rc");
        fs::write(&exe, script).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        Session::fixture(
            "rc",
            exe,
            Deadline(Instant::now() + Duration::from_secs(30)),
        )
    }

    #[test]
    fn absent_key_uses_the_session_only_for_the_bound_project() {
        let temp = tempfile::tempdir().unwrap();
        let api = session_api("projX", rc_session(temp.path(), Some("projX"))).unwrap();
        assert_eq!(api.source(), "cli_session");
        // Setup reads and approved writes carry the bound project explicitly.
        let app = apple_app(&api, "projX", Some("Example"), "com.example", Some("appX"))
            .unwrap()
            .unwrap();
        assert_eq!(app.id, "appX");
        let attached = api
            .call(&["entitlements", "attach", "entlX", "prodX"], true)
            .unwrap();
        assert_eq!(attached["product_ids"], json!(["prodX"]));
        // A failed write may have committed, so setup must reconcile it.
        let failed = api
            .call(&["packages", "attach", "pkgX", "prodX"], true)
            .unwrap_err();
        assert_eq!(failed.code, "revenuecat_operation_failed");
        assert!(!failed.blocked);
        // Writes outside the approved shapes never reach rc.
        for args in [
            &["projects", "create", "--name", "Other"][..],
            &["apps", "list"],
        ] {
            let refused = api.call(args, true).unwrap_err();
            assert_eq!(refused.code, "cli_session_unsupported");
        }
    }

    #[test]
    fn session_without_access_to_the_bound_project_is_blocked_before_writes() {
        let temp = tempfile::tempdir().unwrap();
        for project in [Some("projOther"), None] {
            let error = session_api("projX", rc_session(temp.path(), project))
                .err()
                .unwrap();
            assert_eq!(error.code, "revenuecat_session_project_mismatch");
            assert!(error.blocked);
            assert!(error.message.contains("rc auth login") && error.message.contains("projX"));
        }
    }

    #[test]
    fn absent_key_without_a_session_names_both_credential_options() {
        let missing = Failed::blocked("cli_session_unsupported", "No eligible rc executable.");
        let error = session_api("projX", Err(missing)).err().unwrap();
        assert_eq!(error.code, "revenuecat_credentials_unavailable");
        assert!(error.blocked);
        assert!(error.message.contains("RC_API_KEY") && error.message.contains("rc auth login"));
        let timeout = Failed::new("timeout", "Slow fixture");
        assert_eq!(
            session_api("projX", Err(timeout)).err().unwrap().code,
            "timeout"
        );
    }
}
