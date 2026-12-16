//! ASC CLI 7.16.0 (4ec961f). Only a complete scoped collection can prove absence.
use super::{Change, Deferred, Discovery};
use crate::{
    config::{self, AutomationProject},
    operation::{self, Deadline, Failed, Outcome},
    plan, process,
    release_asc::{self, Asc, Cli, ReleaseType, Response, Transport, identifier},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

fn incomplete() -> Failed {
    Failed::blocked(
        "asc_evidence_unverified",
        "Verify access and the exact Apple resource identifiers. The scoped ASC response was incomplete or ambiguous.",
    )
}

fn stale() -> Failed {
    Failed::blocked(
        "stale_plan",
        "Apple scope, inputs or intended changes differ. Review a new setup --plan --auth.",
    )
}

fn scope_error() -> Failed {
    Failed::blocked(
        "asc_app_team_mismatch",
        "Reconcile app.bundle_id, Apple team, registered prefix and ASC app binding with this project's ASC credential.",
    )
}

fn checked(response: Response) -> Outcome<Value> {
    if response.code != 0 {
        return Err(release_asc::response_failure(&response));
    }
    serde_json::from_slice(&response.stdout).map_err(|_| incomplete())
}

fn request(t: &mut impl Transport, write: bool, args: &[&str], d: Deadline) -> Outcome<Value> {
    let argv = args.iter().map(OsStr::new).collect::<Vec<_>>();
    retry_read(write, d, || t.call(write, &argv, d))
}

fn retry_read(
    write: bool,
    d: Deadline,
    mut perform: impl FnMut() -> Outcome<Response>,
) -> Outcome<Value> {
    let reply = perform()?;
    if !write && reply.code != 0 {
        // The CLI does not expose Retry-After on every error. Never retry a
        // throttled request or a 503 with an unknown server-imposed delay.
        let failure = reply
            .stderr
            .split(|b| *b == b'\n')
            .rfind(|line| !line.is_empty())
            .and_then(|line| serde_json::from_slice::<Value>(line).ok());
        if let Some(v) = failure
            && v["schema_version"] == 1
            && v["error"]["exit_code"] == reply.code
            && matches!(v["error"]["http_status"].as_u64(), Some(500 | 502 | 504))
            && d.left()? > Duration::from_secs(1)
            && super::retry_after(Duration::from_millis(200), d)?
        {
            return checked(perform()?);
        }
    }
    checked(reply)
}

fn array<'a>(v: &'a Value, field: &str) -> Outcome<&'a [Value]> {
    v[field]
        .as_array()
        .map(Vec::as_slice)
        .filter(|items| items.len() <= 2000)
        .ok_or_else(incomplete)
}

fn text<'a>(v: &'a Value, field: &str) -> Outcome<&'a str> {
    v[field]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(incomplete)
}

fn id<'a>(v: &'a Value, kind: &str) -> Outcome<&'a str> {
    let value = text(v, "id")?;
    if v["type"] != kind || !identifier(value) {
        return Err(incomplete());
    }
    Ok(value)
}

fn list(t: &mut impl Transport, args: &[&str], kind: &str, d: Deadline) -> Outcome<Vec<Value>> {
    let mut page = request(t, false, args, d)?;
    let rows = array(&page, "data")?;
    if !page["links"]["next"].is_null() && page["links"]["next"] != ""
        || !page["errors"].is_null()
        || page["meta"]["paging"]["total"]
            .as_u64()
            .is_some_and(|total| total != rows.len() as u64)
    {
        return Err(incomplete());
    }
    let mut seen = BTreeSet::new();
    for row in rows {
        if !seen.insert(id(row, kind)?) {
            return Err(incomplete());
        }
    }
    Ok(std::mem::take(
        page["data"].as_array_mut().ok_or_else(incomplete)?,
    ))
}

fn scope(p: &AutomationProject) -> Outcome<(&str, &str)> {
    let bundle = p
        .app
        .bundle_id
        .as_deref()
        .filter(|v| identifier(v) && !v.contains('_'))
        .ok_or_else(scope_error)?;
    let team = p
        .team()
        .filter(|v| {
            v.len() == 10
                && v.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        })
        .ok_or_else(scope_error)?;
    if p.app.asc_app_id.is_some()
        && !p.asc_id().is_some_and(|s| {
            !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
        })
    {
        return Err(scope_error());
    }
    Ok((team, bundle))
}

#[derive(Clone)]
struct Registration {
    id: String,
    app: Option<String>,
    name: String,
    app_linked: bool,
}

// One discovery phase, one exact app. No credentials, failures, or post-write
// observations are reused. All read lanes that may reach this account are serial.
#[derive(Default)]
pub(crate) struct ReadContext {
    scope: Option<(PathBuf, ConfigStamp)>,
    client: Option<Asc<Cli>>,
    registration: Option<Option<Registration>>,
    inventory: Option<Inventory>,
}

type ConfigStamp = (u64, u64, u64, i64, i64, i64, i64);

fn config_stamp(root: &Path) -> Outcome<ConfigStamp> {
    let path = config::asc_config(root);
    if config::secret(&path) != config::Secret::Safe {
        return Err(Failed::blocked(
            "asc_credentials_unavailable",
            "Configure the project's owner-only .asc/config.json. Global accounts and Keychain are not used.",
        ));
    }
    let m = operation::owned_path(root, &path, false)?;
    Ok((
        m.dev(),
        m.ino(),
        m.size(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}

impl ReadContext {
    fn client(&mut self, p: &AutomationProject, d: Deadline) -> Outcome<&mut Asc<Cli>> {
        let stamp = config_stamp(&p.root)?;
        if let Some((root, previous)) = &self.scope {
            if root != &p.root || *previous != stamp {
                return Err(stale());
            }
        } else {
            let cli = Cli::verify_root(&p.root, d)?;
            if config_stamp(&p.root)? != stamp {
                return Err(stale());
            }
            self.client = Some(Asc(cli));
            self.scope = Some((p.root.clone(), stamp));
        }
        self.client.as_mut().ok_or_else(stale)
    }

    fn registration(
        &mut self,
        p: &AutomationProject,
        d: Deadline,
    ) -> Outcome<Option<Registration>> {
        let (team, bundle) = scope(p)?;
        self.client(p, d)?;
        if let Some(saved) = &self.registration {
            crate::profile::cache(true);
            return Ok(saved.clone());
        }
        crate::profile::cache(false);
        let cli = self.client.as_mut().ok_or_else(stale)?;
        let registration = registration(&mut cli.0, team, bundle, d)?;
        if let Some(reg) = &registration
            && let Some(app) = &reg.app
        {
            if p.asc_id().as_deref().is_some_and(|id| id != app)
                || !reg.app_linked && p.asc_id().as_deref() != Some(app.as_str())
            {
                return Err(scope_error());
            }
            // Match the exact scoped app even when the registration links it.
            verify_app(&mut cli.0, p, bundle, app, d)?;
        } else if p.asc_id().is_some() {
            return Err(scope_error());
        }
        self.registration = Some(registration.clone());
        Ok(registration)
    }

    fn inventory(&mut self, p: &AutomationProject, app: &str, d: Deadline) -> Outcome {
        self.client(p, d)?;
        if self.inventory.is_some() {
            crate::profile::cache(true);
        } else {
            crate::profile::cache(false);
            self.inventory = Some(inventory(
                &mut self.client.as_mut().ok_or_else(stale)?.0,
                app,
                d,
            )?);
        }
        Ok(())
    }
}

// bundleIds normally omits app, and requesting include=app returns HTTP 400.
// Join only exact identifiers under the same scoped credential.
fn registration_app(
    t: &mut impl Transport,
    row: &Value,
    bundle: &str,
    d: Deadline,
) -> Outcome<Option<String>> {
    let app = if let Some(link) = row["relationships"].get("app") {
        match link.get("data") {
            Some(Value::Null) => return Ok(None),
            Some(value) => id(value, "apps")?.to_owned(),
            None => return Err(incomplete()),
        }
    } else {
        let apps = list(
            t,
            &["apps", "list", "--bundle-id", bundle, "--paginate"],
            "apps",
            d,
        )?;
        match apps.as_slice() {
            [] => return Ok(None),
            [app] if app["attributes"]["bundleId"] == bundle => id(app, "apps")?.to_owned(),
            _ => return Err(scope_error()),
        }
    };
    if !app.bytes().all(|b| b.is_ascii_digit()) || app.starts_with('0') {
        return Err(scope_error());
    }
    Ok(Some(app))
}

fn registration(
    t: &mut impl Transport,
    team: &str,
    bundle: &str,
    d: Deadline,
) -> Outcome<Option<Registration>> {
    let bindings = list(
        t,
        &["bundle-ids", "list", "--identifier", bundle, "--paginate"],
        "bundleIds",
        d,
    )?;
    let row = match bindings.as_slice() {
        [] => return Ok(None),
        [row] => row,
        _ => return Err(scope_error()),
    };
    let attrs = &row["attributes"];
    if attrs["identifier"] != bundle
        || attrs["seedId"] != team
        || !matches!(attrs["platform"].as_str(), Some("IOS" | "UNIVERSAL"))
    {
        return Err(scope_error());
    }
    let app = registration_app(t, row, bundle, d)?;
    Ok(Some(Registration {
        id: id(row, "bundleIds")?.into(),
        app,
        name: text(attrs, "name")?.into(),
        app_linked: row["relationships"].get("app").is_some(),
    }))
}

fn registration_change(
    t: &mut impl Transport,
    team: &str,
    bundle: &str,
    name: &str,
    d: Deadline,
) -> Outcome<Change> {
    if name.is_empty()
        || name.trim() != name
        || name.starts_with(['@', '-'])
        || name.chars().any(char::is_control)
        || name.chars().count() > 100
    {
        return Err(Failed::blocked(
            "asc_bundle_name",
            "Set a literal app.name for the Apple registration.",
        ));
    }
    let apps = list(
        t,
        &["apps", "list", "--bundle-id", bundle, "--paginate"],
        "apps",
        d,
    )?;
    if !apps.is_empty() {
        return Err(scope_error());
    }
    // A seedId string in TOML alone is not evidence for an account. Require an
    // existing iOS registration on this prefix with a linked numeric ASC app.
    let rows = list(
        t,
        &["bundle-ids", "list", "--seed-id", team, "--paginate"],
        "bundleIds",
        d,
    )?;
    let mut witnesses = BTreeSet::new();
    for row in &rows {
        let attrs = &row["attributes"];
        let other = text(attrs, "identifier")?;
        if attrs["seedId"] != team || other.eq_ignore_ascii_case(bundle) {
            return Err(scope_error());
        }
        if matches!(attrs["platform"].as_str(), Some("IOS" | "UNIVERSAL"))
            && identifier(other)
            && let Some(app) = registration_app(t, row, other, d)?
        {
            witnesses.insert((id(row, "bundleIds")?, app));
        }
    }
    if witnesses.is_empty() {
        return Err(Failed::blocked(
            "asc_team_unverified",
            "Use the team's scoped ASC credential with an existing linked iOS registration on this prefix, or register this exact bundle in Apple Developer.",
        ));
    }
    Ok(Change {
        kind: "register_bundle".into(),
        target: bundle.into(),
        before: json!({"team_witness_sha256":plan::digest(&witnesses)?}),
        after: json!({"team":team,"name":name,"platform":"IOS"}),
    })
}

fn verify_app(
    t: &mut impl Transport,
    p: &AutomationProject,
    bundle: &str,
    app: &str,
    d: Deadline,
) -> Outcome {
    let rows = list(
        t,
        &["apps", "list", "--bundle-id", bundle, "--paginate"],
        "apps",
        d,
    )?;
    let [row] = rows.as_slice() else {
        return Err(scope_error());
    };
    let attrs = &row["attributes"];
    if row["id"] != app
        || attrs["bundleId"] != bundle
        || p.app.sku.as_deref().is_some_and(|sku| attrs["sku"] != sku)
        || p.app
            .primary_locale
            .as_deref()
            .is_some_and(|locale| attrs["primaryLocale"] != locale)
    {
        return Err(Failed::blocked(
            "asc_identity_conflict",
            "Reconcile the declared SKU and primary locale with the bound ASC app.",
        ));
    }
    Ok(())
}

fn mode_error() -> Failed {
    Failed::blocked(
        "asc_release_mode",
        "Set release.mode to manual, automatic or scheduled. Supply earliest_release_date only for scheduled, as a UTC ISO 8601 timestamp.",
    )
}

fn timestamp(value: &str) -> Option<i64> {
    // Accept whole-second ISO 8601 timestamps, including ASC's +00:00 spelling.
    let raw = value
        .strip_suffix('Z')
        .or_else(|| value.strip_suffix("+00:00"))?;
    if raw.len() != 19 || !raw.is_ascii() {
        return None;
    }
    let parts: Vec<_> = raw
        .split(['-', 'T', ':'])
        .map(str::parse::<i32>)
        .collect::<Result<_, _>>()
        .ok()?;
    let [year, month, day, hour, minute, second] = parts.as_slice() else {
        return None;
    };
    if !(1970..=9999).contains(year)
        || format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}") != raw
    {
        return None;
    }
    // timegm normalizes invalid calendar fields; only accept an exact round trip.
    let mut time = unsafe { std::mem::zeroed::<libc::tm>() };
    time.tm_year = year - 1900;
    time.tm_mon = month - 1;
    time.tm_mday = *day;
    time.tm_hour = *hour;
    time.tm_min = *minute;
    time.tm_sec = *second;
    let instant = unsafe { libc::timegm(&mut time) };
    ([
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec,
    ] == parts.as_slice())
    .then_some(instant)
}

fn release_mode(mode: &str, date: Option<&str>) -> Outcome<(ReleaseType, &'static str)> {
    match (mode, date) {
        ("manual", None) => Ok((ReleaseType::Manual, "MANUAL")),
        ("automatic", None) => Ok((ReleaseType::Automatic, "AFTER_APPROVAL")),
        ("scheduled", Some(date)) if timestamp(date).is_some() => {
            Ok((ReleaseType::Scheduled, "SCHEDULED"))
        }
        _ => Err(mode_error()),
    }
}

/// A declared release mode is validated; an undeclared one is a later gate
/// (Step 12) unless a schedule is supplied without it.
fn declared_mode(
    mode: Option<&str>,
    date: Option<&str>,
) -> Outcome<Option<(ReleaseType, &'static str)>> {
    match mode {
        Some(mode) => release_mode(mode, date).map(Some),
        None if date.is_some() => Err(mode_error()),
        None => Ok(None),
    }
}

fn release_mode_later(check: &'static str) -> Deferred {
    Deferred {
        check,
        reason: "release_mode_not_declared",
        consuming_step: "12",
    }
}

fn version<T: Transport>(
    asc: &mut Asc<T>,
    p: &AutomationProject,
    app: &str,
    result: &mut Discovery,
    d: Deadline,
) -> Outcome {
    let goal = &p.spec.release;
    if goal.version.is_none() && goal.mode.is_none() && goal.earliest_release_date.is_none() {
        return Ok(());
    }
    let identity = p.identity()?;
    let date = goal.earliest_release_date.as_deref();
    let declared = declared_mode(goal.mode.as_deref(), date)?;
    match asc.version(app, &identity, d) {
        Ok(current) => {
            let Some((expected, raw_mode)) = declared else {
                // Record the existing version; release type and schedule are
                // compared once release.mode is declared.
                result.evidence["version"] = json!({"id":current.id,"version":identity.version,
                    "mode":current.release,"release_mode_declared":false});
                result
                    .deferred
                    .push(release_mode_later("asc_release_mode_match"));
                return Ok(());
            };
            if current.release != expected
                || current.earliest_release_date.as_deref().map(timestamp) != date.map(timestamp)
            {
                return Err(Failed::blocked(
                    "release_mode_conflict",
                    "The existing ASC version has another release mode or schedule. Reconcile the approved intent; setup never overrides it.",
                ));
            }
            result.evidence["version"] = json!({"id":current.id,"version":identity.version,"mode":expected,"release_type":raw_mode,"earliest_release_date":date});
        }
        Err(err) if err.code == "asc_version_unverified" => {
            // The release verifier deliberately treats missing and ambiguous alike.
            let rows = list(
                &mut asc.0,
                &[
                    "versions",
                    "list",
                    "--app",
                    app,
                    "--platform",
                    "IOS",
                    "--version",
                    &identity.version,
                    "--include",
                    "app",
                    "--paginate",
                ],
                "appStoreVersions",
                d,
            )?;
            if !rows.is_empty() {
                return Err(err);
            }
            let Some((_, raw_mode)) = declared else {
                // Creating the version needs the release mode; never guess one.
                result.evidence["version"] = json!({"version":identity.version,"exists":false,"release_mode_declared":false});
                result
                    .deferred
                    .push(release_mode_later("asc_version_create"));
                return Ok(());
            };
            if p.asc_id().as_deref() != Some(app) {
                result.blockers.push("Bind the verified app.asc_app_id before creating a version, so setup and release share the exact version lock.".into());
                return Ok(());
            }
            if date
                .and_then(timestamp)
                .is_some_and(|when| when <= operation::now() as i64)
            {
                return Err(mode_error());
            }
            result.changes.push(Change{kind:"create_version".into(), target:app.into(), before:Value::Null, after:json!({"bundle":identity.bundle_id,"team":p.team(),"platform":"IOS","version":identity.version,"release_type":raw_mode,"earliest_release_date":date})});
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

fn write_resource(t: &mut impl Transport, action: &Change, d: Deadline) -> Outcome<String> {
    let target = action.target.as_str();
    let after = &action.after;
    let mut args = match action.kind.as_str() {
        "register_bundle" => vec![
            "bundle-ids",
            "create",
            "--identifier",
            target,
            "--name",
            text(after, "name")?,
            "--platform",
            "IOS",
            "--seed-id",
            text(after, "team")?,
        ],
        "create_version" => vec![
            "versions",
            "create",
            "--app",
            target,
            "--version",
            text(after, "version")?,
            "--platform",
            "IOS",
            "--release-type",
            text(after, "release_type")?,
        ],
        "enable_icloud" => vec![
            "bundle-ids",
            "capabilities",
            "add",
            "--bundle",
            target,
            "--capability",
            "ICLOUD",
        ],
        _ => return Err(stale()),
    };
    if let Some(date) = after["earliest_release_date"].as_str() {
        args.extend(["--earliest-release-date", date]);
    }
    let reply = request(t, true, &args, d)?;
    let kind = match action.kind.as_str() {
        "register_bundle" => "bundleIds",
        "create_version" => "appStoreVersions",
        _ => "bundleIdCapabilities",
    };
    Ok(id(&reply["data"], kind)?.to_owned())
}

pub(crate) fn inspect(
    p: &AutomationProject,
    d: Deadline,
    context: &mut ReadContext,
) -> Outcome<Discovery> {
    discover(p, d, context).map(|(result, _)| result)
}

pub(crate) fn apply(
    p: &AutomationProject,
    action: &Change,
    d: Deadline,
    before_write: impl FnOnce() -> Outcome,
) -> Outcome<String> {
    let mut context = ReadContext::default();
    let (result, files) = discover(p, d, &mut context)?;
    if result.changes.as_slice() != std::slice::from_ref(action) {
        return Err(stale());
    }
    let cli = &mut context.client(p, d)?.0;
    before_write()?;
    if let Some(files) = files {
        files.apply(cli, action, d)
    } else {
        write_resource(cli, action, d)
    }
}

fn discover(
    p: &AutomationProject,
    d: Deadline,
    context: &mut ReadContext,
) -> Outcome<(Discovery, Option<Files>)> {
    let (team, bundle) = scope(p)?;
    let mut result = Discovery {
        evidence: json!({"team":team,"bundle":bundle}),
        ..Discovery::default()
    };
    let mut files = None;
    match context.registration(p, d)? {
        None => {
            if p.asc_id().is_some() {
                return Err(scope_error());
            }
            if p.spec.setup.register_bundle {
                result.changes.push(registration_change(
                    &mut context.client(p, d)?.0,
                    team,
                    bundle,
                    p.app.name.as_deref().unwrap_or_default(),
                    d,
                )?);
            } else {
                result.blockers.push("Register this exact bundle or set setup.register_bundle = true and review another authenticated plan.".into());
            }
        }
        Some(reg) => {
            result.evidence["registration_id"] = json!(reg.id);
            result.evidence["registration_name_sha256"] = json!(plan::hash(reg.name.as_bytes()));
            if reg.app.is_none() {
                if p.asc_id().is_some()
                    || p.spec.setup.register_bundle
                        && p.app.name.as_deref() != Some(reg.name.as_str())
                {
                    return Err(scope_error());
                }
                result.blockers.push("unsupported_capability: ASC API cannot create an app record. Verify visibility or create one ASC app on the selected team with this registered bundle, approved SKU and primary locale, then bind app.asc_app_id.".into());
            } else {
                let app = reg.app.as_deref().ok_or_else(scope_error)?;
                result.evidence["app_id"] = json!(app);
                let downstream = (|| {
                    version(context.client(p, d)?, p, app, &mut result, d)?;
                    if result.changes.is_empty() && result.blockers.is_empty() {
                        files = catalog(context, p, app, &mut result, d)?;
                    }
                    Ok(())
                })();
                super::with_evidence(downstream, &result.evidence)?;
            }
        }
    }
    Ok((result, files))
}

#[derive(Serialize)]
struct Product {
    id: String,
    kind: String,
    group: Option<String>,
    state: String,
}

#[derive(Default)]
struct Inventory {
    products: BTreeMap<String, Product>,
    groups: BTreeMap<String, String>,
}

impl Inventory {
    fn add(&mut self, row: &Value, group: Option<&str>) -> Outcome {
        let attrs = &row["attributes"];
        let store = text(attrs, "productId")?;
        let kind = match group {
            Some(_) => "SUBSCRIPTION",
            None => match text(attrs, "inAppPurchaseType")? {
                kind @ ("CONSUMABLE" | "NON_CONSUMABLE" | "NON_RENEWING_SUBSCRIPTION") => kind,
                _ => return Err(incomplete()),
            },
        };
        let state = text(attrs, "state")?;
        if !identifier(store) || !identifier(state) || self.products.contains_key(store) {
            return Err(incomplete());
        }
        self.products.insert(
            store.into(),
            Product {
                id: id(
                    row,
                    if group.is_some() {
                        "subscriptions"
                    } else {
                        "inAppPurchases"
                    },
                )?
                .into(),
                kind: kind.into(),
                group: group.map(str::to_owned),
                state: state.into(),
            },
        );
        Ok(())
    }
}

fn inventory(t: &mut impl Transport, app: &str, d: Deadline) -> Outcome<Inventory> {
    let mut inv = Inventory::default();
    for row in list(
        t,
        &["iap", "list", "--app", app, "--paginate"],
        "inAppPurchases",
        d,
    )? {
        inv.add(&row, None)?;
    }
    let groups = list(
        t,
        &[
            "subscriptions",
            "groups",
            "list",
            "--app",
            app,
            "--paginate",
        ],
        "subscriptionGroups",
        d,
    )?;
    if groups.len() > 100 {
        return Err(incomplete());
    }
    for group in groups {
        let key = id(&group, "subscriptionGroups")?;
        inv.groups.insert(
            key.into(),
            text(&group["attributes"], "referenceName")?.into(),
        );
        for row in list(
            t,
            &["subscriptions", "list", "--group-id", key, "--paginate"],
            "subscriptions",
            d,
        )? {
            if let Some(parent) = row["relationships"]["group"].get("data")
                && id(parent, "subscriptionGroups")? != key
            {
                return Err(incomplete());
            }
            inv.add(&row, Some(key))?;
        }
    }
    Ok(inv)
}

pub(crate) fn store_products(
    p: &AutomationProject,
    d: Deadline,
    context: &mut ReadContext,
) -> Outcome<BTreeMap<String, String>> {
    let app = context
        .registration(p, d)?
        .and_then(|reg| reg.app)
        .ok_or_else(scope_error)?;
    context.inventory(p, &app, d)?;
    Ok(context
        .inventory
        .as_ref()
        .ok_or_else(stale)?
        .products
        .iter()
        .map(|(store, product)| (store.clone(), product.kind.clone()))
        .collect())
}

fn unsafe_input() -> Failed {
    Failed::new(
        "apple_input_invalid",
        "Use a nonempty regular file under the app root, without symlinks, external links or unsafe permissions (maximum 4 MiB).",
    )
}

fn input(root: &Path, path: &Path) -> Outcome<Vec<u8>> {
    let meta = operation::owned_path(root, path, false).map_err(|_| unsafe_input())?;
    if meta.len() == 0 || meta.len() > 4 * 1024 * 1024 {
        return Err(unsafe_input());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?
        .take(meta.len() + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() != meta.len() as usize {
        return Err(unsafe_input());
    }
    Ok(bytes)
}

fn local_path(root: &Path, relative: &str, extension: &str) -> Outcome<PathBuf> {
    let path = Path::new(relative);
    if !path.components().all(|c| matches!(c, Component::Normal(_)))
        || path.extension() != Some(OsStr::new(extension))
    {
        return Err(unsafe_input());
    }
    Ok(root.join(path))
}

trait FileTransport {
    fn invoke(&self, write: bool, args: &[&OsStr], root: &Path, d: Deadline) -> Outcome<Response>;
}

impl FileTransport for Cli {
    fn invoke(&self, write: bool, args: &[&OsStr], root: &Path, d: Deadline) -> Outcome<Response> {
        self.file_call(write, args, root, d)
    }
}

struct Files {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Files {
    fn new() -> Outcome<Self> {
        let temp = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let root = temp.path().canonicalize()?;
        Ok(Self { _temp: temp, root })
    }

    fn save(&self, name: &str, bytes: &[u8]) -> Outcome<PathBuf> {
        let path = self.root.join(name);
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        f.write_all(bytes)?;
        Ok(path)
    }

    fn call(
        &self,
        cli: &impl FileTransport,
        write: bool,
        args: &[&OsStr],
        d: Deadline,
    ) -> Outcome<Value> {
        retry_read(write, d, || cli.invoke(write, args, &self.root, d))
    }

    fn apply(&self, cli: &impl FileTransport, action: &Change, d: Deadline) -> Outcome<String> {
        let app = text(&action.after, "app")?;
        let manifest = self.root.join("catalog.json");
        let plan = self.root.join("plan.json");
        let receipt = self.call(
            cli,
            true,
            &[
                "catalog".as_ref(),
                "apply".as_ref(),
                "--app".as_ref(),
                app.as_ref(),
                "--file".as_ref(),
                manifest.as_os_str(),
                "--plan".as_ref(),
                plan.as_os_str(),
                "--output".as_ref(),
                "json".as_ref(),
            ],
            d,
        )?;
        if receipt["status"] != "applied"
            || receipt["appId"] != app
            || receipt["planSha256"] != action.after["plan_sha256"]
        {
            return Err(incomplete());
        }
        let actual = changed_item(&receipt)?.ok_or_else(incomplete)?;
        let resource = text(actual, "id")?;
        if actual["status"] != "applied"
            || !identifier(resource)
            || item_target(app, actual)? != action.target
            || action.kind
                != format!(
                    "catalog_{}_{}",
                    text(actual, "kind")?,
                    text(actual, "action")?
                )
        {
            return Err(incomplete());
        }
        Ok(resource.to_owned())
    }
}

fn bad_catalog() -> Failed {
    Failed::new(
        "asc_catalog_invalid",
        "Check setup.catalog against the ASC 7.16.0 catalog plan schema and approved product, group, price and territory identifiers.",
    )
}

fn unsupported_catalog() -> Failed {
    Failed::blocked(
        "unsupported_capability",
        "Use a non-destructive ASC catalog. Setup cannot replace a price or offer, remove availability, change a subscription term or submit an item for review.",
    )
}

fn changed_item(receipt: &Value) -> Outcome<Option<&Value>> {
    let mut changed = array(receipt, "items")?
        .iter()
        .filter(|i| i["action"] != "noop");
    let first = changed.next();
    if changed.next().is_some() {
        return Err(unsupported_catalog());
    }
    Ok(first)
}

fn item_target(app: &str, item: &Value) -> Outcome<String> {
    Ok(format!(
        "{app}:{}:{}",
        text(item, "kind")?,
        plan::hash(text(item, "key")?.as_bytes())
    ))
}

fn safe_item(item: &Value) -> Outcome {
    if item["status"] != "pending" || !item["error"].is_null() || item["deferred"] == true {
        return Err(incomplete());
    }
    let action = text(item, "action")?;
    let kind = text(item, "kind")?;
    if action == "noop" {
        return Ok(());
    }
    if action == "update" && !item["id"].as_str().is_some_and(identifier) {
        return Err(incomplete());
    }
    if !matches!(action, "create" | "update")
        || !matches!(
            kind,
            "group"
                | "subscription"
                | "inAppPurchase"
                | "groupLocalization"
                | "subscriptionLocalization"
                | "inAppPurchaseLocalization"
                | "subscriptionPricing"
                | "inAppPurchasePricing"
                | "subscriptionAvailability"
                | "inAppPurchaseAvailability"
        )
        || action == "update"
            && (kind.ends_with("Pricing")
                || kind == "subscription"
                    && (item["changes"].get("subscriptionPeriod").is_some()
                        || item["changes"].get("groupLevel").is_some()))
    {
        return Err(unsupported_catalog());
    }
    Ok(())
}

// ASC canonicalizes keys and escapes HTML before indenting the private plan.
// Strip only out-of-string whitespace; re-serializing would change those bytes.
fn compact_digest(raw: &[u8]) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let (mut quoted, mut escaped) = (false, false);
    for &b in raw {
        if quoted || !b.is_ascii_whitespace() {
            bytes.push(b);
        }
        if escaped {
            escaped = false;
        } else if b == b'"' {
            quoted = !quoted;
        } else if b == b'\\' {
            escaped = true;
        }
    }
    plan::hash(&bytes)
}

fn saved_plan(app: &str, manifest: &[u8], raw: &[u8], receipt: &Value) -> Outcome<Value> {
    let saved: Value = serde_json::from_slice(raw).map_err(|_| incomplete())?;
    let items = array(receipt, "items")?;
    let ops = array(&saved, "operations")?;
    let remote = text(&saved, "remoteSha256")?;
    if saved["schemaVersion"] != 1
        || saved["appId"] != app
        || receipt["appId"] != app
        || receipt["status"] != "planned"
        || saved["manifestSha256"] != plan::hash(manifest)
        || receipt["planSha256"] != compact_digest(raw)
        || remote.len() != 64
        || !remote.bytes().all(|b| b.is_ascii_hexdigit())
        || items.is_empty()
        || ops.len() != items.len()
    {
        return Err(incomplete());
    }
    for (op, item) in ops.iter().zip(items) {
        if op["item"] != *item || op.get("requiresConfirm").is_some_and(|v| v != false) {
            return Err(unsupported_catalog());
        }
        safe_item(item)?;
    }
    Ok(saved)
}

fn catalog_rows<'a>(source: &'a Value, key: &str) -> Outcome<&'a [Value]> {
    match source.get(key) {
        None => Ok(&[]),
        Some(items) => items
            .as_array()
            .map(Vec::as_slice)
            .filter(|v| v.len() <= 200)
            .ok_or_else(bad_catalog),
    }
}

fn unique_catalog_keys(source: &Value) -> Outcome {
    let mut groups = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for group in catalog_rows(source, "groups")? {
        let name = text(group, "referenceName").map_err(|_| bad_catalog())?;
        if !groups.insert(name)
            || group.get("id").is_some_and(|value| {
                !value
                    .as_str()
                    .is_some_and(|id| identifier(id) && ids.insert(id))
            })
        {
            return Err(bad_catalog());
        }
    }
    let mut products = BTreeSet::new();
    for product in catalog_rows(source, "subscriptions")?
        .iter()
        .chain(catalog_rows(source, "inAppPurchases")?)
    {
        let store = text(product, "productId").map_err(|_| bad_catalog())?;
        if !identifier(store) || !products.insert(store) {
            return Err(bad_catalog());
        }
    }
    Ok(())
}

fn pricing_currency(
    t: &mut impl Transport,
    source: &Value,
    currency: Option<&str>,
    d: Deadline,
) -> Outcome {
    let mut territories = BTreeSet::new();
    for row in catalog_rows(source, "subscriptions")?
        .iter()
        .chain(catalog_rows(source, "inAppPurchases")?)
    {
        if row.get("introductoryOffers").is_some() {
            return Err(unsupported_catalog());
        }
        if let Some(price) = row.get("pricing") {
            territories.insert(text(price, "baseTerritory")?);
            if !price["equalize"].is_boolean() && price.get("territories").is_none() {
                return Err(bad_catalog());
            }
            for override_price in catalog_rows(price, "territories")? {
                territories.insert(text(override_price, "territory")?);
            }
        }
    }
    if territories.is_empty() {
        return Ok(());
    }
    let mismatch = || {
        Failed::blocked(
            "asc_price_currency",
            "Set setup.catalog_currency to the approved three-letter currency. Use one currency per catalog and explicit ASC territory codes.",
        )
    };
    let currency = currency
        .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase()))
        .ok_or_else(mismatch)?;
    for row in list(
        t,
        &["pricing", "territories", "list", "--paginate"],
        "territories",
        d,
    )? {
        if territories.remove(id(&row, "territories")?) && row["attributes"]["currency"] != currency
        {
            return Err(mismatch());
        }
    }
    if !territories.is_empty() {
        return Err(mismatch());
    }
    Ok(())
}

// ASC may report many pending operations, and cannot save a plan for unresolved
// prices/localizations. Project only the next resource and its resolved parents;
// bind BOTH the approved original bytes and this one-write manifest.
fn stage_manifest(source: &Value, item: &Value) -> Outcome<Value> {
    let kind = text(item, "kind")?;
    let key = text(item, "key")?;
    let (family, field) = if kind.starts_with("group") {
        ("groups", "referenceName")
    } else if kind.starts_with("subscription") {
        ("subscriptions", "productId")
    } else if kind.starts_with("inAppPurchase") {
        ("inAppPurchases", "productId")
    } else {
        return Err(unsupported_catalog());
    };
    let (key, locale) = if kind.ends_with("Localization") {
        let (k, l) = key.rsplit_once('/').ok_or_else(bad_catalog)?;
        (k, Some(l))
    } else {
        (key, None)
    };
    let mut row = catalog_rows(source, family)?
        .iter()
        .find(|r| r[field] == key)
        .cloned()
        .ok_or_else(bad_catalog)?;
    let mut stage = json!({});
    if family == "subscriptions" {
        let mut group = catalog_rows(source, "groups")?
            .iter()
            .find(|g| g["referenceName"] == row["group"])
            .cloned()
            .ok_or_else(bad_catalog)?;
        group
            .as_object_mut()
            .ok_or_else(bad_catalog)?
            .remove("localizations");
        stage["groups"] = json!([group]);
    }
    let attrs = row.as_object_mut().ok_or_else(bad_catalog)?;
    if !kind.ends_with("Pricing") {
        attrs.remove("pricing");
    }
    if !kind.ends_with("Availability") {
        attrs.remove("availability");
    }
    if let Some(locale) = locale {
        let localized = attrs
            .get_mut("localizations")
            .and_then(Value::as_array_mut)
            .ok_or_else(bad_catalog)?;
        localized.retain(|r| r["locale"] == locale);
        if localized.len() != 1 {
            return Err(bad_catalog());
        }
    } else {
        attrs.remove("localizations");
    }
    stage[family] = Value::Array(vec![row]);
    Ok(stage)
}

fn plan_catalog(
    cli: &Cli,
    p: &AutomationProject,
    app: &str,
    source: &Value,
    raw: &[u8],
    result: &mut Discovery,
    d: Deadline,
) -> Outcome<Option<Files>> {
    let files = Files::new()?;
    let original = files.save("source.json", raw)?;
    let args: &[&OsStr] = &[
        "catalog".as_ref(),
        "plan".as_ref(),
        "--app".as_ref(),
        app.as_ref(),
        "--file".as_ref(),
        original.as_os_str(),
        "--output".as_ref(),
        "json".as_ref(),
    ];
    let preview = files.call(cli, false, args, d)?;
    if preview["appId"] != app || preview["status"] != "planned" {
        return Err(incomplete());
    }
    let items = array(&preview, "items")?;
    if items.is_empty() {
        return Err(incomplete());
    }
    let mut matched = BTreeMap::new();
    for current in items.iter().filter(|i| i["action"] == "noop") {
        safe_item(current)?;
        let resource = text(current, "id")?;
        if !identifier(resource)
            || matched
                .insert(item_target(app, current)?, resource)
                .is_some()
        {
            return Err(incomplete());
        }
    }
    result.evidence["matched_catalog_items"] = json!(matched);
    let mut pending = items.iter().filter(|i| i["action"] != "noop");
    let first = pending.next();
    let staged;
    let bytes = if let Some(item) = first {
        if item["deferred"] == true || text(item, "kind")?.ends_with("Version") {
            result.blockers.push("Create an editable ASC product or group version for the approved localization, then review a fresh catalog plan.".into());
            return Ok(None);
        }
        safe_item(item)?;
        if pending.next().is_some() {
            staged =
                serde_json::to_vec(&stage_manifest(source, item)?).map_err(|_| bad_catalog())?;
            staged.as_slice()
        } else {
            raw
        }
    } else {
        raw
    };
    let path = files.save("catalog.json", bytes)?;
    let saved = files.root.join("plan.json");
    let receipt = files.call(
        cli,
        false,
        &[
            "catalog".as_ref(),
            "plan".as_ref(),
            "--app".as_ref(),
            app.as_ref(),
            "--file".as_ref(),
            path.as_os_str(),
            "--out".as_ref(),
            saved.as_os_str(),
            "--output".as_ref(),
            "json".as_ref(),
        ],
        d,
    )?;
    let proof = saved_plan(app, bytes, &input(&files.root, &saved)?, &receipt)?;
    if changed_item(&receipt)? != first {
        return Err(stale());
    }
    result.evidence["catalog"] = json!({"source_sha256":plan::hash(raw),"plan_sha256":receipt["planSha256"],"pending":items.iter().filter(|i|i["action"]!="noop").count()});
    let Some(item) = first else {
        return Ok(None);
    };
    let kind = text(item, "kind")?;
    let key = text(item, "key")?;
    result.changes.push(Change {
        kind:format!("catalog_{}_{}",kind,text(item,"action")?),target:item_target(app,item)?,
        before:json!({"remote_sha256":proof["remoteSha256"],"resource_id":item["id"]}),
        after:json!({"team":p.team(),"app":app,"bundle":p.app.bundle_id,"source_sha256":plan::hash(raw),
            "manifest_sha256":proof["manifestSha256"],"plan_sha256":receipt["planSha256"],"item_sha256":plan::digest(item)?,
            "product_id":(!kind.starts_with("group")).then(||key.split('/').next()),"currency":p.spec.setup.catalog_currency,
            "pricing":item["changes"]["pricing"]}),
    });
    Ok(Some(files))
}

fn catalog(
    context: &mut ReadContext,
    p: &AutomationProject,
    app: &str,
    result: &mut Discovery,
    d: Deadline,
) -> Outcome<Option<Files>> {
    let pins = &p.app;
    let stores = pins.asc_store_product_ids.as_deref().unwrap_or_default();
    let iaps = pins.asc_iap_resource_ids.as_deref().unwrap_or_default();
    let groups = pins
        .asc_subscription_group_ids
        .as_deref()
        .unwrap_or_default();
    if p.spec.setup.catalog.is_none() && stores.is_empty() && iaps.is_empty() && groups.is_empty() {
        return Ok(None);
    }
    context.inventory(p, app, d)?;
    let inv = context.inventory.as_ref().ok_or_else(stale)?;
    let cli = &mut context.client.as_mut().ok_or_else(stale)?.0;
    if groups.iter().any(|id| !inv.groups.contains_key(id))
        || iaps.iter().any(|id| {
            !inv.products
                .values()
                .any(|row| row.id == *id && row.group.is_none())
        })
    {
        return Err(Failed::blocked(
            "asc_catalog_binding",
            "Verify the pinned IAP resource and subscription group IDs belong to this ASC app.",
        ));
    }
    let mut expected: BTreeSet<_> = stores.iter().cloned().collect();
    let mut files = None;
    if let Some(path) = p.spec.setup.catalog.as_deref() {
        let raw = input(&p.root, &local_path(&p.root, path, "json")?)?;
        let source: Value = serde_json::from_slice(&raw).map_err(|_| bad_catalog())?;
        unique_catalog_keys(&source)?;
        pricing_currency(cli, &source, p.spec.setup.catalog_currency.as_deref(), d)?;
        for row in catalog_rows(&source, "subscriptions")?
            .iter()
            .chain(catalog_rows(&source, "inAppPurchases")?)
        {
            let product = text(row, "productId")?;
            if !identifier(product) {
                return Err(bad_catalog());
            }
            expected.insert(product.into());
        }
        for group in catalog_rows(&source, "groups")? {
            let name = text(group, "referenceName")?;
            if let Some(id) = group["id"].as_str() {
                if !inv.groups.contains_key(id) {
                    return Err(incomplete());
                }
            } else if let Some((id, _)) = inv.groups.iter().find(|(_, n)| *n == name) {
                if inv.groups.values().filter(|n| *n == name).count() != 1 {
                    return Err(incomplete());
                }
                if groups.contains(id) {
                    continue;
                }
                result.evidence["group_id"] = json!(id);
                let target = item_target(app, &json!({"kind":"group","key":name}))?;
                result.evidence["matched_catalog_items"] = json!({(target):id});
                result.blockers.push("Bind the existing group's verified Apple ID in setup.catalog or app.asc_subscription_group_ids; a name alone cannot authorize adoption.".into());
                return Ok(None);
            }
        }
        files = plan_catalog(cli, p, app, &source, &raw, result, d)?;
    }
    let mut observed = BTreeMap::new();
    let mut missing = false;
    let mut ready = true;
    for key in &expected {
        let product = inv.products.get(key);
        missing |= product.is_none();
        ready &=
            product.is_some_and(|r| matches!(r.state.as_str(), "APPROVED" | "READY_TO_SUBMIT"));
        observed.insert(key, product);
    }
    for (store, row) in &inv.products {
        if iaps.contains(&row.id) || row.group.as_ref().is_some_and(|g| groups.contains(g)) {
            ready &= matches!(row.state.as_str(), "APPROVED" | "READY_TO_SUBMIT");
            observed.insert(store, Some(row));
        }
    }
    result.evidence["products"] = json!(observed);
    result.evidence["iap_review_attestation"] = "NOT_TESTED".into();
    if files.is_none() {
        if missing {
            result.blockers.push(
                "Verify missing pinned ASC product IDs or supply setup.catalog for creation."
                    .into(),
            );
        } else if !ready {
            result.blockers.push("Inspect the reported ASC product states. Resolve missing metadata, price, availability or review requirements; setup does not submit IAPs.".into());
        }
    }
    Ok(files)
}

// An absent diff alone is never proof: the provider may now be blocked at an
// earlier prerequisite, or responding for a different account.
pub(crate) fn observed(action: &Change, observed: &Discovery, receipt: Option<&str>) -> bool {
    let evidence = &observed.evidence;
    let expected = &action.after;
    let has_id = |v: &Value| {
        v.as_str()
            .is_some_and(|id| identifier(id) && receipt.is_none_or(|sent| sent == id))
    };
    match action.kind.as_str() {
        "register_bundle" => {
            evidence["team"] == expected["team"]
                && evidence["bundle"] == action.target
                && has_id(&evidence["registration_id"])
                && expected["name"].as_str().is_some_and(|name| {
                    evidence["registration_name_sha256"] == plan::hash(name.as_bytes())
                })
        }
        "create_version" => {
            evidence["app_id"] == action.target
                && evidence["team"] == expected["team"]
                && evidence["bundle"] == expected["bundle"]
                && has_id(&evidence["version"]["id"])
                && ["version", "release_type", "earliest_release_date"]
                    .into_iter()
                    .all(|field| evidence["version"][field] == expected[field])
        }
        "enable_icloud" => {
            evidence["registration_id"] == action.target
                && has_id(&evidence["capability_id"])
                && evidence["app_id"] == expected["app"]
                && [
                    "team",
                    "bundle",
                    "environment",
                    "container",
                    "entitlements_sha256",
                ]
                .into_iter()
                .all(|field| evidence[field] == expected[field])
        }
        kind if kind.starts_with("catalog_") => {
            let actual = &evidence["matched_catalog_items"][&action.target];
            evidence["app_id"] == expected["app"]
                && evidence["team"] == expected["team"]
                && evidence["bundle"] == expected["bundle"]
                && has_id(actual)
                && (action.before["resource_id"].is_null()
                    || *actual == action.before["resource_id"])
        }
        _ => false,
    }
}

pub(crate) fn local(p: &AutomationProject, service: config::Service) -> Outcome {
    scope(p)?;
    match service {
        config::Service::CloudKit => {
            cloud_scope(p)?;
            if let Some(path) = p.spec.setup.cloudkit_schema.as_deref() {
                input(&p.root, &local_path(&p.root, path, "ckdb")?)?;
            }
        }
        config::Service::Asc => {
            let goal = &p.spec.release;
            if goal.version.is_some() || goal.mode.is_some() {
                p.identity()?;
            }
            declared_mode(goal.mode.as_deref(), goal.earliest_release_date.as_deref())?;
            if let Some(file) = p.spec.setup.catalog.as_deref() {
                let raw = input(&p.root, &local_path(&p.root, file, "json")?)?;
                let source: Value = serde_json::from_slice(&raw).map_err(|_| bad_catalog())?;
                if !source.as_object().is_some_and(|object| {
                    object.keys().all(|k| {
                        matches!(k.as_str(), "groups" | "subscriptions" | "inAppPurchases")
                    })
                }) || ["groups", "subscriptions", "inAppPurchases"]
                    .into_iter()
                    .all(|key| source[key].as_array().is_none_or(Vec::is_empty))
                {
                    return Err(bad_catalog());
                }
                unique_catalog_keys(&source)?;
                for key in ["subscriptions", "inAppPurchases"] {
                    for row in catalog_rows(&source, key)? {
                        if text(row, "name").is_err() {
                            return Err(bad_catalog());
                        }
                        if key == "inAppPurchases"
                            && !matches!(
                                row["type"].as_str(),
                                Some("CONSUMABLE" | "NON_CONSUMABLE" | "NON_RENEWING_SUBSCRIPTION")
                            )
                            || key == "subscriptions"
                                && (text(row, "group").is_err()
                                    || text(row, "subscriptionPeriod").is_err())
                        {
                            return Err(bad_catalog());
                        }
                        if row.get("introductoryOffers").is_some() {
                            return Err(unsupported_catalog());
                        }
                        if row.get("pricing").is_some() && p.spec.setup.catalog_currency.is_none() {
                            return Err(Failed::blocked(
                                "asc_price_currency",
                                "Declare setup.catalog_currency for explicitly priced products.",
                            ));
                        }
                    }
                }
            }
        }
        _ => return Err(scope_error()),
    }
    Ok(())
}

const CONTAINERS: &str = "com.apple.developer.icloud-container-identifiers";
const SERVICES: &str = "com.apple.developer.icloud-services";

fn cloud_error() -> Failed {
    Failed::blocked(
        "cloudkit_scope_unverified",
        "Verify access to the configured iCloud container on the selected team, using CLOUDKIT_MANAGEMENT_TOKEN.",
    )
}

fn entitlements_error() -> Failed {
    Failed::blocked(
        "cloudkit_entitlements",
        "Set a literal Release CODE_SIGN_ENTITLEMENTS on the selected iOS target, with CloudKit and the exact app.cloudkit_container_id.",
    )
}

fn has_container(ent: &Value, container: &str) -> bool {
    ent[CONTAINERS]
        .as_array()
        .is_some_and(|values| values.iter().filter(|v| **v == container).count() == 1)
        && ent[SERVICES]
            .as_array()
            .is_some_and(|values| values.iter().any(|v| v == "CloudKit"))
}

pub(crate) fn entitlement_hash(p: &AutomationProject, d: Deadline) -> Outcome<String> {
    let (team, bundle) = scope(p)?;
    local_cloud(p, team, bundle, cloud_container(p)?, d)
}

fn local_cloud(
    p: &AutomationProject,
    team: &str,
    bundle: &str,
    container: &str,
    d: Deadline,
) -> Outcome<String> {
    let host = crate::build::BuildHost::system().ok_or_else(entitlements_error)?;
    let selected = config::resolve_distribution(
        &p.root,
        p.explicit_bundle.as_deref(),
        &host.home,
        false,
        |path| {
            d.left().ok()?;
            host.plist(path)
        },
    )
    .map_err(|reason| Failed::blocked("cloudkit_target", reason))?;
    if selected.team != team || selected.bundle_id != bundle {
        return Err(scope_error());
    }
    let relative = selected
        .entitlements_file
        .as_deref()
        .filter(|s| !s.contains('$'))
        .ok_or_else(entitlements_error)?;
    let base = selected
        .app_project
        .parent()
        .ok_or_else(entitlements_error)?;
    let path = local_path(base, relative, "entitlements")?;
    let bytes = input(&p.root, &path)?;
    let ent = host.plist(&path).ok_or_else(entitlements_error)?;
    d.left()?;
    if !has_container(&ent, container) || input(&p.root, &path)? != bytes {
        return Err(entitlements_error());
    }
    Ok(plan::hash(&bytes))
}

fn management_scope(teams: &Value, containers: &Value, team: &str, container: &str) -> Outcome {
    let found = array(teams, "teams")?
        .iter()
        .filter(|r| r["teamId"] == team)
        .count();
    let mut selected = array(containers, "containers")?
        .iter()
        .filter(|r| r["id"] == container);
    if found != 1
        || !containers["nextKey"].is_null()
        || selected
            .next()
            .is_none_or(|v| v["teamId"] != team || v["isHidden"] == true)
        || selected.next().is_some()
    {
        return Err(cloud_error());
    }
    Ok(())
}

fn schema_evidence(
    files: &Files,
    cli: &impl FileTransport,
    team: &str,
    container: &str,
    environment: &str,
    raw: &[u8],
    d: Deadline,
) -> Outcome<Value> {
    let path = files.save("approved.ckdb", raw)?;
    let export = files.root.join("remote.ckdb");
    let check = files.call(
        cli,
        false,
        &[
            "cloudkit".as_ref(),
            "schema".as_ref(),
            "validate".as_ref(),
            "--team-id".as_ref(),
            team.as_ref(),
            "--container".as_ref(),
            container.as_ref(),
            "--file".as_ref(),
            path.as_os_str(),
            "--output".as_ref(),
            "json".as_ref(),
        ],
        d,
    )?;
    if check["container"] != container
        || check["environment"] != "development"
        || check["valid"] != true
        || Path::new(text(&check, "file")?) != path
    {
        return Err(Failed::blocked(
            "cloudkit_schema_invalid",
            "Validate the approved .ckdb against this container's development environment.",
        ));
    }
    let receipt = files.call(
        cli,
        false,
        &[
            "cloudkit".as_ref(),
            "schema".as_ref(),
            "export".as_ref(),
            "--team-id".as_ref(),
            team.as_ref(),
            "--container".as_ref(),
            container.as_ref(),
            "--environment".as_ref(),
            environment.as_ref(),
            "--out".as_ref(),
            export.as_os_str(),
            "--output".as_ref(),
            "json".as_ref(),
        ],
        d,
    )?;
    let observed = input(&files.root, &export)?;
    if receipt["container"] != container
        || receipt["environment"] != environment
        || Path::new(text(&receipt, "out")?) != export
        || receipt["bytes"] != observed.len()
    {
        return Err(cloud_error());
    }
    Ok(
        json!({"development_validation":"PASS","environment":environment,"approved_sha256":plan::hash(raw),
        "export_sha256":plan::hash(&observed),"matches":observed==raw}),
    )
}

fn profile_error() -> Failed {
    Failed::blocked(
        "cloudkit_profile_unverified",
        "Verify an active iOS provisioning profile for this bundle and environment explicitly permits the pinned iCloud container; team membership alone cannot prove the link.",
    )
}

fn decode_profile(content: &str, d: Deadline) -> Outcome<Value> {
    // Apple TN3125: inspect ASC's CMS profile payload only for the container
    // allowlist. This is not a substitute for validation of a signed app.
    let files = Files::new()?;
    let run = |tool: &str, args: &[&str], path: &Path| -> Outcome<Vec<u8>> {
        let mut cmd = Command::new(tool);
        cmd.env_clear()
            .current_dir(&files.root)
            .env("HOME", process::EMPTY)
            .env("PATH", process::SYSTEM_PATH)
            .args(args)
            .arg(path);
        let output = operation::capture(cmd, d.capped(Duration::from_secs(5)), 2 * 1024 * 1024)?;
        if output.truncated || !output.status.success() || output.stdout.is_empty() {
            return Err(profile_error());
        }
        Ok(output.stdout)
    };
    let encoded = files.save("profile.b64", content.as_bytes())?;
    let cms = files.save(
        "profile.mobileprovision",
        &run("/usr/bin/base64", &["-D", "-i"], &encoded)?,
    )?;
    let plist = files.save(
        "payload.plist",
        &run("/usr/bin/security", &["cms", "-D", "-i"], &cms)?,
    )?;
    serde_json::from_slice(&run(
        "/usr/bin/plutil",
        &["-extract", "Entitlements", "json", "-o", "-"],
        &plist,
    )?)
    .map_err(|_| profile_error())
}

fn profile_allows(ent: &Value, team: &str, bundle: &str, container: &str) -> bool {
    ent["application-identifier"] == format!("{team}.{bundle}")
        && ent["com.apple.developer.team-identifier"] == team
        && ent[CONTAINERS]
            .as_array()
            .is_some_and(|v| v.iter().any(|id| id == container))
        && (ent[SERVICES] == "*" || has_container(ent, container))
}

fn profile_link(
    t: &mut impl Transport,
    reg: &Registration,
    team: &str,
    bundle: &str,
    container: &str,
    environment: &str,
    d: Deadline,
) -> Outcome<bool> {
    let path = format!("/v1/bundleIds/{}/profiles", reg.id);
    let profiles = list(
        t,
        &[
            "api",
            "GET",
            &path,
            "--query",
            "fields[profiles]=profileType,profileState,expirationDate,profileContent",
            "--paginate",
        ],
        "profiles",
        d,
    )?;
    let kind = if environment == "production" {
        "IOS_APP_STORE"
    } else {
        "IOS_APP_DEVELOPMENT"
    };
    for row in profiles {
        let attrs = &row["attributes"];
        if attrs["profileState"] != "ACTIVE"
            || attrs["profileType"] != kind
            || attrs["expirationDate"]
                .as_str()
                .and_then(timestamp)
                .is_none_or(|time| time <= operation::now() as i64)
        {
            continue;
        }
        let ent = decode_profile(text(attrs, "profileContent")?, d)?;
        if profile_allows(&ent, team, bundle, container) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn icloud_capability(
    t: &mut impl Transport,
    bundle_id: &str,
    d: Deadline,
) -> Outcome<Option<String>> {
    let caps = list(
        t,
        &[
            "bundle-ids",
            "capabilities",
            "list",
            "--bundle",
            bundle_id,
            "--paginate",
        ],
        "bundleIdCapabilities",
        d,
    )?;
    let mut found = None;
    for row in caps {
        if text(&row["attributes"], "capabilityType")? == "ICLOUD"
            && found
                .replace(id(&row, "bundleIdCapabilities")?.to_owned())
                .is_some()
        {
            return Err(incomplete());
        }
    }
    Ok(found)
}

fn cloud_container(p: &AutomationProject) -> Outcome<&str> {
    p.app
        .cloudkit_container_id
        .as_deref()
        .filter(|s| s.starts_with("iCloud.") && identifier(s))
        .ok_or_else(entitlements_error)
}

fn cloud_scope(p: &AutomationProject) -> Outcome<(&str, &str)> {
    let container = cloud_container(p)?;
    let environment=p.spec.setup.cloudkit_environment.as_deref().filter(|s|matches!(*s,"development"|"production"))
        .ok_or_else(||Failed::blocked("cloudkit_environment","Set setup.cloudkit_environment to development or production for schema comparison."))?;
    Ok((container, environment))
}

fn association_error() -> Failed {
    Failed::blocked(
        "cloudkit_association_unverified",
        "Verify the exact team, App ID, CloudKit setting and sole approved iCloud container in Apple Developer. Reconcile any extra links; do not detach or retry a write automatically.",
    )
}

/// Returns non-secret check results (booleans and counts). An association
/// failure carries the same results and the first failed check as evidence.
fn portal_association(
    team: &str,
    bundle: &str,
    registration: &str,
    container: &str,
    inventory: &Value,
    view: &Value,
) -> Outcome<Value> {
    let rows = array(inventory, "data")?;
    if !inventory["errors"].is_null()
        || !inventory["links"]["next"].is_null()
        || inventory["meta"]["paging"]["total"].as_u64() != Some(rows.len() as u64)
        || !view["errors"].is_null()
        || !view["links"]["next"].is_null()
    {
        return Err(incomplete());
    }
    let mut checks = json!({"listed_containers":rows.len(),"container_inventory_scoped":false,
        "container_listed":false,"capability_found":false,"capability_enabled":false,
        "capability_relations_match":false,"cloudkit_setting":false,"container_linked":false});
    let fail = |checks: &Value, check: &str| {
        let mut error = association_error();
        let mut evidence = checks.clone();
        evidence["failed_check"] = check.into();
        error.partial_evidence = Some(Box::new(evidence));
        error
    };
    let mut seen = BTreeSet::new();
    let mut resource = None;
    for row in rows {
        let rid = id(row, "cloudContainers")?;
        let attrs = &row["attributes"];
        if !seen.insert(rid) || attrs["prefix"] != team || attrs["hidden"] != false {
            return Err(fail(&checks, "container_inventory_scoped"));
        }
        let name = text(attrs, "identifier")?;
        if name.eq_ignore_ascii_case(container)
            && (name != container || resource.replace(rid).is_some())
        {
            return Err(fail(&checks, "container_listed"));
        }
    }
    checks["container_inventory_scoped"] = true.into();
    let resource = resource.ok_or_else(|| fail(&checks, "container_listed"))?;
    checks["container_listed"] = true.into();
    let app = &view["data"];
    if id(app, "bundleIds")? != registration
        || app["attributes"]["seedId"] != team
        || app["attributes"]["identifier"] != bundle
    {
        return Err(scope_error());
    }
    let expected = format!("{registration}_ICLOUD");
    let mut capabilities = array(view, "included")?.iter().filter(|row| {
        row["type"] == "bundleIdCapabilities"
            && (row["id"] == expected
                || row["relationships"]["capability"]["data"]["id"] == "ICLOUD")
    });
    let cap = capabilities
        .next()
        .ok_or_else(|| fail(&checks, "capability_found"))?;
    if capabilities.next().is_some() || cap["id"] != expected {
        return Err(fail(&checks, "capability_found"));
    }
    checks["capability_found"] = true.into();
    let attrs = &cap["attributes"];
    if attrs["enabled"] != true {
        return Err(fail(&checks, "capability_enabled"));
    }
    checks["capability_enabled"] = true.into();
    // ASC 7.16.0 web views can return a to-one relationship with only links
    // and no `data`. Compare a related ID only when the linkage is present.
    let relations = &cap["relationships"];
    let related = |name: &str, want: &str| {
        relations
            .get(name)
            .and_then(|r| r.get("data"))
            .filter(|data| !data.is_null())
            .is_none_or(|data| data["id"] == want)
    };
    if !related("capability", "ICLOUD") || !related("bundleId", registration) {
        return Err(fail(&checks, "capability_relations_match"));
    }
    checks["capability_relations_match"] = true.into();
    if !array(attrs, "settings")?.iter().any(|s| {
        s["key"] == "ICLOUD_VERSION"
            && s["options"].as_array().is_some_and(|options| {
                matches!(options.as_slice(), [o] if o["key"] == "XCODE_6"
                    && o.get("enabled").is_none_or(|v| v == true))
            })
    }) {
        return Err(fail(&checks, "cloudkit_setting"));
    }
    checks["cloudkit_setting"] = true.into();
    // Portal relationship totals can be zero even for a populated link.
    // Match the actual linkage, never the total or an unrelated included row.
    let links = &relations["cloudContainers"];
    let linked = array(links, "data")?;
    checks["linked_containers"] = linked.len().into();
    if !links["links"]["next"].is_null()
        || !matches!(linked, [link] if id(link,"cloudContainers")? == resource)
    {
        return Err(fail(&checks, "container_linked"));
    }
    checks["container_linked"] = true.into();
    Ok(checks)
}

/// App Privacy declarations through the owner's existing Apple web session; never logs in.
pub(crate) struct AppPrivacy(super::session::Session);

impl AppPrivacy {
    pub(crate) fn open(root: &Path, d: Deadline) -> Outcome<Self> {
        super::session::Session::apple(root, d).map(Self)
    }
}

impl crate::metadata::PrivacyWeb for AppPrivacy {
    fn read(&mut self, args: &[&str]) -> Outcome<Value> {
        self.0.json(args)
    }

    fn write(&mut self, args: &[&str]) -> Outcome<Value> {
        self.0.web_mutate(args, plan::unresolved)
    }

    fn stage(&mut self, bytes: &[u8]) -> Outcome<String> {
        self.0.stage_privacy(bytes)
    }
}

pub(crate) fn cloudkit_association(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let (team, bundle) = scope(p)?;
    let container = cloud_container(p)?;
    let entitlements = local_cloud(p, team, bundle, container, d)?;
    let reg = ReadContext::default()
        .registration(p, d)?
        .ok_or_else(scope_error)?;
    let session = super::session::Session::apple(&p.root, d)?;
    let inventory = session.json(&[
        "web",
        "icloud-containers",
        "list",
        "--developer-team",
        team,
        "--output",
        "json",
    ])?;
    let view = session.json(&[
        "web",
        "bundle-ids",
        "view",
        "--bundle-id",
        &reg.id,
        "--developer-team",
        team,
        "--output",
        "json",
    ])?;
    let mut evidence = json!({"team":team,"bundle":bundle,"registration_id":reg.id,"container":container,
        "entitlements_sha256":entitlements,"entitlements":"PASS","registration":"PASS",
        "container_access":"NOT_TESTED","profile_link":"NOT_TESTED","schema":"NOT_TESTED",
        "sync_qa":"NOT_TESTED"});
    let merge = |evidence: &mut Value, checks: &Value| {
        if let (Some(into), Some(from)) = (evidence.as_object_mut(), checks.as_object()) {
            into.extend(from.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    };
    match portal_association(team, bundle, &reg.id, container, &inventory, &view) {
        Ok(checks) => {
            merge(&mut evidence, &checks);
            evidence["icloud_enabled"] = true.into();
            evidence["container_association"] = "PASS".into();
            Ok(Discovery {
                evidence,
                ..Discovery::default()
            })
        }
        Err(mut error) => {
            if let Some(checks) = error.partial_evidence.take() {
                merge(&mut evidence, &checks);
            }
            evidence["container_association"] = "unverified".into();
            error.partial_evidence = Some(Box::new(evidence));
            Err(error)
        }
    }
}

pub(crate) fn inspect_cloudkit(
    p: &AutomationProject,
    d: Deadline,
    context: &mut ReadContext,
) -> Outcome<Discovery> {
    let (team, bundle) = scope(p)?;
    let (container, environment) = cloud_scope(p)?;
    let setup = &p.spec.setup;
    let entitlements = local_cloud(p, team, bundle, container, d)?;
    let reg = context.registration(p, d)?.ok_or_else(scope_error)?;
    let cli = &mut context.client(p, d)?.0;
    let files = Files::new()?;
    let (cap, managed) = cloud_access(cli, &files, &reg.id, team, container, d)?;
    let mut result = Discovery {
        evidence: json!({"team":team,"bundle":bundle,"registration_id":reg.id,"container":container,
        "app_id":reg.app,"entitlements_sha256":entitlements,
        "environment":environment,"capability_id":cap,"icloud_enabled":cap.is_some(),
        "entitlements":"PASS","registration":"PASS",
        "container_access":if managed { "PASS" } else { "NOT_TESTED" },
        "container_association":"NOT_TESTED","profile_link":"NOT_TESTED",
        "schema":"NOT_TESTED","sync_qa":"NOT_TESTED"}),
        ..Discovery::default()
    };
    if !managed {
        // ASC registration and the ICLOUD capability are verified without
        // CloudKit management access; container and schema checks wait for it.
        let later = |check| Deferred {
            check,
            reason: "cloudkit_credentials_missing",
            consuming_step: "09",
        };
        result.deferred.push(later("cloudkit_container_access"));
        if setup.cloudkit_schema.is_some() {
            result.deferred.push(later("cloudkit_schema"));
        }
    }
    if cap.is_none() {
        if setup.enable_icloud {
            result.changes.push(Change{kind:"enable_icloud".into(),target:reg.id,before:Value::Null,
                after:json!({"capability":"ICLOUD","team":team,"bundle":bundle,"app":reg.app,"container":container,"environment":environment,"entitlements_sha256":entitlements})});
        } else {
            result.blockers.push("Set setup.enable_icloud = true to plan adding ICLOUD on this exact bundle registration.".into());
        }
        return Ok(result);
    }
    if super::with_evidence(
        profile_link(cli, &reg, team, bundle, container, environment, d),
        &result.evidence,
    )? {
        result.evidence["profile_link"] = "PASS".into();
    } else {
        result.evidence["profile_link"] = "BLOCKED".into();
        result.blockers.push(profile_error().message);
    }
    match setup.cloudkit_schema.as_deref() {
        None => result.blockers.push("Set setup.cloudkit_schema to an approved, app-relative .ckdb to compare the stored schema.".into()),
        // Deferred above: schema comparison needs CloudKit management access.
        Some(_) if !managed => {}
        Some(path) => {
            let raw = input(&p.root, &local_path(&p.root, path, "ckdb")?)?;
            let proof = super::with_evidence(
                schema_evidence(&files, cli, team, container, environment, &raw, d),
                &result.evidence,
            )?;
            if proof["matches"] != true {
                result.blockers.push("The exported CloudKit schema differs from the approved .ckdb. Reconcile the named environment; setup never imports or deploys a schema.".into());
            }
            result.evidence["schema"] = proof;
        }
    }
    Ok(result)
}

// Called only after local entitlements and the exact ASC registration have matched.
// Returns the ICLOUD capability and whether CloudKit management access was verified.
fn cloud_access(
    cli: &mut (impl Transport + FileTransport),
    files: &Files,
    registration: &str,
    team: &str,
    container: &str,
    d: Deadline,
) -> Outcome<(Option<String>, bool)> {
    let teams = files.call(
        cli,
        false,
        &[
            "cloudkit".as_ref(),
            "teams".as_ref(),
            "list".as_ref(),
            "--output".as_ref(),
            "json".as_ref(),
        ],
        d,
    );
    let teams = match teams {
        Err(error) if error.code == "cloudkit_credentials_missing" => {
            // The ASC registration and ICLOUD capability are readable without
            // CloudKit management access. Only that ASC-scoped state may plan
            // or settle enable_icloud; container and schema checks are deferred.
            return Ok((icloud_capability(cli, registration, d)?, false));
        }
        other => other?,
    };
    if array(&teams, "teams")?
        .iter()
        .filter(|r| r["teamId"] == team)
        .count()
        != 1
    {
        return Err(cloud_error());
    }
    let containers = files.call(
        cli,
        false,
        &[
            "cloudkit".as_ref(),
            "containers".as_ref(),
            "list".as_ref(),
            "--team-id".as_ref(),
            team.as_ref(),
            "--paginate".as_ref(),
            "--output".as_ref(),
            "json".as_ref(),
        ],
        d,
    )?;
    management_scope(&teams, &containers, team, container)?;
    Ok((icloud_capability(cli, registration, d)?, true))
}

pub(crate) fn apply_cloudkit(
    p: &AutomationProject,
    action: &Change,
    d: Deadline,
    before_write: impl FnOnce() -> Outcome,
) -> Outcome<String> {
    let mut context = ReadContext::default();
    let fresh = inspect_cloudkit(p, d, &mut context)?;
    if fresh.changes.as_slice() != std::slice::from_ref(action) {
        return Err(stale());
    }
    let cli = &mut context.client(p, d)?.0;
    before_write()?;
    write_resource(cli, action, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, time::Instant};

    // Sanitized ASC 7.16.0 JSON:API envelopes, internal/cli/catalog/saved_plan.go,
    // internal/asc/output_catalog.go and internal/cloudkit/management.go.
    const TEAM: &str = "TESTTEAM01";
    const BUNDLE: &str = "com.example.fixture";
    const CONTAINER: &str = "iCloud.com.example.fixture";

    fn deadline() -> Deadline {
        Deadline(Instant::now() + Duration::from_secs(5))
    }
    fn response(value: Value) -> Response {
        Response {
            code: 0,
            stdout: serde_json::to_vec(&value).unwrap(),
            stderr: vec![],
        }
    }
    fn failure(status: u16) -> Response {
        Response{code:1,stdout:vec![],stderr:serde_json::to_vec(&json!({"schema_version":1,"error":{"exit_code":1,"http_status":status,"message":"private sentinel"}})).unwrap()}
    }

    #[derive(Default)]
    struct Wire {
        responses: VecDeque<Outcome<Response>>,
        calls: Vec<(bool, Vec<String>)>,
    }
    impl Wire {
        fn pages(rows: Vec<Value>) -> Self {
            Self {
                responses: rows
                    .into_iter()
                    .map(|v| Ok(response(json!({"data":v}))))
                    .collect(),
                ..Self::default()
            }
        }
    }
    impl Transport for Wire {
        fn call(&mut self, write: bool, args: &[&OsStr], _: Deadline) -> Outcome<Response> {
            self.calls.push((
                write,
                args.iter().map(|a| a.to_str().unwrap().into()).collect(),
            ));
            self.responses.pop_front().expect("unexpected request")
        }
    }

    fn binding(bundle: &str, team: &str, app: Value) -> Value {
        json!({"id":"REG1","type":"bundleIds","attributes":{"name":"Fixture","identifier":bundle,"platform":"IOS","seedId":team},"relationships":{"app":{"data":app}}})
    }

    #[test]
    fn omitted_bundle_link_requires_unique_pinned_app_and_exact_team() {
        let app = json!({"type":"apps","id":"200","attributes":{"bundleId":BUNDLE}});
        let mut row = binding(BUNDLE, TEAM, Value::Null);
        row["relationships"] = json!({"profiles":{"links":{}}});
        let mut wire = Wire::pages(vec![json!([row]), json!([app])]);
        assert_eq!(
            registration(&mut wire, TEAM, BUNDLE, deadline())
                .unwrap()
                .unwrap()
                .app
                .as_deref(),
            Some("200")
        );
        assert_eq!(
            wire.calls[0].1,
            ["bundle-ids", "list", "--identifier", BUNDLE, "--paginate"]
        );
        for (pin, team, apps, ok) in [
            (Some("200"), TEAM, json!([app]), true),
            (None, TEAM, json!([app]), false),
            (Some("201"), TEAM, json!([app]), false),
            (Some("200"), "WRONGTEAM1", json!([app]), false),
            (Some("200"), TEAM, json!([app, app]), false),
        ] {
            let mut asc = Asc(Wire::pages(vec![apps, json!([row])]));
            assert_eq!(asc.bind_bundle(BUNDLE, pin, team, deadline()).is_ok(), ok);
            assert!(
                asc.0
                    .calls
                    .iter()
                    .all(|(write, args)| !write && !args.iter().any(|arg| arg == "--include"))
            );
        }
        for link in [Value::Null, json!({"type":"apps","id":"201"})] {
            let mut asc = Asc(Wire::pages(vec![
                json!([app]),
                json!([binding(BUNDLE, TEAM, link)]),
            ]));
            assert!(
                asc.bind_bundle(BUNDLE, Some("200"), TEAM, deadline())
                    .is_err()
            );
        }
    }

    #[test]
    fn bundle_registration_needs_independent_team_proof_and_scoped_read_back() {
        let other = binding("com.example.other", TEAM, json!({"type":"apps","id":"200"}));
        let registered = binding(BUNDLE, TEAM, Value::Null);
        let mut wire = Wire::pages(vec![
            json!([]),
            json!([]),
            json!([other]),
            registered.clone(),
            json!([registered]),
        ]);
        assert!(
            registration(&mut wire, TEAM, BUNDLE, deadline())
                .unwrap()
                .is_none()
        );
        let action = registration_change(&mut wire, TEAM, BUNDLE, "Fixture", deadline()).unwrap();
        assert!(wire.calls.iter().all(|(write, _)| !*write));
        write_resource(&mut wire, &action, deadline()).unwrap();
        assert_eq!(
            wire.calls[3].1,
            [
                "bundle-ids",
                "create",
                "--identifier",
                BUNDLE,
                "--name",
                "Fixture",
                "--platform",
                "IOS",
                "--seed-id",
                TEAM
            ]
        );
        let read = registration(&mut wire, TEAM, BUNDLE, deadline())
            .unwrap()
            .unwrap();
        assert_eq!(read.id, "REG1");
        assert!(read.app.is_none());
        let mut wrong = Wire::pages(vec![
            json!([]),
            json!([binding(
                "com.example.other",
                "WRONGTEAM1",
                json!({"type":"apps","id":"200"})
            )]),
        ]);
        assert!(registration_change(&mut wrong, TEAM, BUNDLE, "Fixture", deadline()).is_err());
        assert!(wrong.calls.iter().all(|(write, _)| !*write));
        assert!(
            registration_change(
                &mut Wire::default(),
                TEAM,
                BUNDLE,
                "@file:secret",
                deadline()
            )
            .is_err()
        );
    }

    #[test]
    fn denial_incomplete_page_and_ambiguous_writes_never_authorize_replay() {
        for status in [403, 404] {
            let mut wire = Wire::default();
            wire.responses.push_back(Ok(failure(status)));
            let err = registration(&mut wire, TEAM, BUNDLE, deadline())
                .err()
                .unwrap();
            assert!(err.blocked && !err.message.contains("sentinel"));
            assert_eq!(wire.calls.len(), 1);
        }
        let mut wire = Wire::default();
        wire.responses
            .push_back(Ok(response(json!({"data":[],"links":{"next":"unread"}}))));
        assert!(registration(&mut wire, TEAM, BUNDLE, deadline()).is_err());
        wire.responses.push_back(Ok(failure(502)));
        wire.responses.push_back(Ok(response(json!({"data":[]}))));
        assert!(
            registration(&mut wire, TEAM, BUNDLE, deadline())
                .unwrap()
                .is_none()
        );
        wire.responses
            .push_back(Err(Failed::new("timeout", "unknown")));
        let action = Change {
            kind: "enable_icloud".into(),
            target: "REG1".into(),
            before: Value::Null,
            after: json!({}),
        };
        assert!(write_resource(&mut wire, &action, deadline()).is_err());
        wire.responses.push_back(Ok(response(json!({"data":[{"type":"bundleIdCapabilities","id":"C1","attributes":{"capabilityType":"ICLOUD"}}]}))));
        assert_eq!(
            icloud_capability(&mut wire, "REG1", deadline())
                .unwrap()
                .as_deref(),
            Some("C1")
        );
        assert_eq!(wire.calls.iter().filter(|(write, _)| *write).count(), 1);
    }

    #[test]
    fn scheduled_version_does_not_attach_or_override_a_build() {
        let when = "2031-07-01T00:00:00Z";
        assert!(release_mode("automatic", Some(when)).is_err());
        assert!(release_mode("scheduled", None).is_err());
        assert!(release_mode("scheduled", Some("2031-02-29T00:00:00Z")).is_err());
        let (_, mode) = release_mode("scheduled", Some(when)).unwrap();
        let mut wire = Wire::pages(vec![json!({"id":"V1","type":"appStoreVersions"})]);
        let action = Change {
            kind: "create_version".into(),
            target: "123".into(),
            before: Value::Null,
            after: json!({"release_type":mode,"version":"2.0","earliest_release_date":when}),
        };
        write_resource(&mut wire, &action, deadline()).unwrap();
        assert_eq!(
            wire.calls[0].1,
            [
                "versions",
                "create",
                "--app",
                "123",
                "--version",
                "2.0",
                "--platform",
                "IOS",
                "--release-type",
                "SCHEDULED",
                "--earliest-release-date",
                when
            ]
        );
    }

    #[test]
    fn maps_products_by_immutable_store_identifier_and_parent() {
        let iap = json!({"type":"inAppPurchases","id":"700","attributes":{"productId":"lifetime","inAppPurchaseType":"NON_CONSUMABLE","state":"APPROVED"}});
        let group = json!({"type":"subscriptionGroups","id":"701","attributes":{"referenceName":"Premium"}});
        let mut subscription = json!({"type":"subscriptions","id":"702","attributes":{"productId":"monthly","state":"READY_TO_SUBMIT"},
            "relationships":{"group":{"data":{"type":"subscriptionGroups","id":"701"}}}});
        let mut wire = Wire::pages(vec![json!([iap]), json!([group]), json!([subscription])]);
        let inv = inventory(&mut wire, "123", deadline()).unwrap();
        assert_eq!(inv.products["lifetime"].kind, "NON_CONSUMABLE");
        assert_eq!(inv.products["monthly"].group.as_deref(), Some("701"));
        assert_eq!(
            wire.calls[2].1,
            ["subscriptions", "list", "--group-id", "701", "--paginate"]
        );
        subscription["relationships"]["group"]["data"]["id"] = "other".into();
        let mut bad = Wire::pages(vec![json!([]), json!([group]), json!([subscription])]);
        assert!(inventory(&mut bad, "123", deadline()).is_err());
    }

    #[test]
    fn ambiguity_cannot_select_a_catalog_resource_or_bundle_witness() {
        for source in [
            json!({"groups":[{"referenceName":"Plus"},{"referenceName":"Plus"}]}),
            json!({"groups":[{"id":"1","referenceName":"A"},{"id":"1","referenceName":"B"}]}),
            json!({"subscriptions":[{"productId":"pro"}],"inAppPurchases":[{"productId":"pro"}]}),
        ] {
            assert!(unique_catalog_keys(&source).is_err());
        }
        let update = json!({"kind":"group","key":"Plus","action":"update","status":"pending"});
        assert!(safe_item(&update).is_err());
        let witness = binding(
            &BUNDLE.to_uppercase(),
            TEAM,
            json!({"type":"apps","id":"200"}),
        );
        let mut wire = Wire::pages(vec![json!([]), json!([witness])]);
        assert!(registration_change(&mut wire, TEAM, BUNDLE, "Fixture", deadline()).is_err());
        assert!(wire.calls.iter().all(|(write, _)| !*write));
    }

    #[test]
    fn catalog_binds_bytes_remote_plan_and_single_effect() {
        let source = json!({"groups":[{"referenceName":"Plus"}],"subscriptions":[{"productId":"monthly","name":"Plus Monthly","group":"Plus",
            "subscriptionPeriod":"ONE_MONTH","pricing":{"baseTerritory":"USA","customerPrice":"9.99","equalize":true}}]});
        let item = json!({"kind":"group","key":"Plus","action":"create","status":"pending","changes":{"referenceName":"Plus"}});
        let stage = stage_manifest(&source, &item).unwrap();
        assert_eq!(stage, json!({"groups":[{"referenceName":"Plus"}]}));
        let bytes = serde_json::to_vec(&stage).unwrap();
        let mut saved = json!({"schemaVersion":1,"appId":"123","manifestSha256":plan::hash(&bytes),"remoteSha256":plan::hash(b"remote"),
            "operations":[{"item":item}]});
        let raw = serde_json::to_vec_pretty(&saved).unwrap();
        let mut receipt = json!({"appId":"123","status":"planned","planSha256":plan::digest(&saved).unwrap(),"items":[item]});
        assert!(saved_plan("123", &bytes, &raw, &receipt).is_ok());
        assert!(saved_plan("123", b"changed", &raw, &receipt).is_err());
        assert!(saved_plan("other", &bytes, &raw, &receipt).is_err());
        saved["operations"][0]["requiresConfirm"] = true.into();
        let raw = serde_json::to_vec_pretty(&saved).unwrap();
        receipt["planSha256"] = plan::digest(&saved).unwrap().into();
        assert_eq!(
            saved_plan("123", &bytes, &raw, &receipt).unwrap_err().code,
            "unsupported_capability"
        );
        let price = json!({"kind":"subscriptionPricing","key":"monthly","action":"update","status":"pending"});
        assert!(safe_item(&price).is_err());
        let mut wire = Wire::pages(vec![
            json!([{"id":"USA","type":"territories","attributes":{"currency":"USD"}}]),
        ]);
        assert!(pricing_currency(&mut wire, &source, Some("EUR"), deadline()).is_err());
        assert!(wire.calls.iter().all(|(write, _)| !*write));
    }

    struct Catalog;
    impl FileTransport for Catalog {
        fn invoke(
            &self,
            write: bool,
            args: &[&OsStr],
            root: &Path,
            _: Deadline,
        ) -> Outcome<Response> {
            assert!(write);
            let manifest = root.join("catalog.json");
            let plan = root.join("plan.json");
            let expected: &[&OsStr] = &[
                "catalog".as_ref(),
                "apply".as_ref(),
                "--app".as_ref(),
                "123".as_ref(),
                "--file".as_ref(),
                manifest.as_os_str(),
                "--plan".as_ref(),
                plan.as_os_str(),
                "--output".as_ref(),
                "json".as_ref(),
            ];
            assert_eq!(args, expected);
            Ok(response(
                json!({"appId":"123","status":"applied","planSha256":crate::plan::hash(b"saved"),
                "items":[{"kind":"inAppPurchase","key":"lifetime","id":"301","action":"create","status":"applied"}]}),
            ))
        }
    }

    #[test]
    fn catalog_receipt_alone_does_not_retire_an_intent() {
        let files = Files::new().unwrap();
        let target = item_target("123", &json!({"kind":"inAppPurchase","key":"lifetime"})).unwrap();
        let mut change = Change {
            kind: "catalog_inAppPurchase_update".into(),
            target: target.clone(),
            before: json!({"resource_id":"301"}),
            after: json!({"team":TEAM,"bundle":BUNDLE,"app":"123","plan_sha256":plan::hash(b"saved")}),
        };
        let mut read = Discovery {
            evidence: json!({"team":TEAM,"bundle":BUNDLE,"app_id":"123"}),
            ..Discovery::default()
        };
        assert!(!observed(&change, &read, None));
        read.evidence["matched_catalog_items"] = json!({(target.clone()):"302"});
        assert!(!observed(&change, &read, None));
        read.evidence["matched_catalog_items"][&target] = "301".into();
        assert!(observed(&change, &read, None));
        assert!(files.apply(&Catalog, &change, deadline()).is_err());
        change.kind = "catalog_inAppPurchase_create".into();
        change.before = Value::Null;
        let id = files.apply(&Catalog, &change, deadline()).unwrap();
        assert!(observed(&change, &read, Some(&id)));
        assert!(!observed(&change, &read, Some("302")));
        change.after["plan_sha256"] = plan::hash(b"wrong").into();
        assert!(files.apply(&Catalog, &change, deadline()).is_err());
    }

    impl FileTransport for Wire {
        fn invoke(&self, write: bool, args: &[&OsStr], _: &Path, _: Deadline) -> Outcome<Response> {
            assert!(!write);
            assert_eq!(args[0], OsStr::new("cloudkit"));
            assert_eq!(args[1], OsStr::new("teams"));
            Err(Failed::blocked("cloudkit_credentials_missing", "No token"))
        }
    }

    #[test]
    fn portal_link_needs_the_exact_container_not_just_an_enabled_capability() {
        let inventory = json!({"meta":{"paging":{"total":1}},"data":[{
            "id":"C1","type":"cloudContainers","attributes":{"prefix":TEAM,"identifier":CONTAINER,"hidden":false}
        }]});
        let view = json!({"data":{"id":"REG1","type":"bundleIds","attributes":{"seedId":TEAM,"identifier":BUNDLE}},
            "included":[{"type":"bundleIdCapabilities","id":"REG1_ICLOUD","attributes":{"enabled":true,
                "settings":[{"key":"ICLOUD_VERSION","options":[{"key":"XCODE_6"}]}]},
                "relationships":{"bundleId":{"data":{"id":"REG1"}},"capability":{"data":{"id":"ICLOUD"}},
                    "cloudContainers":{"meta":{"paging":{"total":0}},"data":[{"id":"C1","type":"cloudContainers"}]}}}]});
        let verify = |list: &Value, app: &Value| {
            portal_association(TEAM, BUNDLE, "REG1", CONTAINER, list, app)
        };
        verify(&inventory, &view).unwrap();
        for (pointer, value) in [
            ("/data/0/attributes/prefix", json!("OTHER")),
            (
                "/data/0/attributes/identifier",
                json!("iCloud.com.example.other"),
            ),
            ("/data/0/attributes/hidden", json!(true)),
            ("/meta/paging/total", json!(2)),
        ] {
            let mut bad = inventory.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert!(verify(&bad, &view).is_err());
        }
        let mut more = inventory.clone();
        more["links"]["next"] = json!("/more");
        assert!(verify(&more, &view).is_err());
        more = inventory.clone();
        more["data"] = json!([inventory["data"][0], inventory["data"][0]]);
        more["meta"]["paging"]["total"] = json!(2);
        assert!(verify(&more, &view).is_err());
        for (pointer, value) in [
            ("/data/id", json!("REG2")),
            ("/data/attributes/identifier", json!("com.other")),
            ("/included/0/attributes/enabled", json!(false)),
            (
                "/included/0/attributes/settings/0/options/0/key",
                json!("XCODE_5"),
            ),
            ("/included/0/relationships/bundleId/data/id", json!("REG2")),
            ("/included/0/relationships/cloudContainers/data", json!([])),
            (
                "/included/0/relationships/cloudContainers/data/0/id",
                json!("C2"),
            ),
            (
                "/included/0/relationships/cloudContainers/data",
                json!([{"type":"cloudContainers","id":"C1"},{"type":"cloudContainers","id":"C2"}]),
            ),
        ] {
            let mut bad = view.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert!(verify(&inventory, &bad).is_err());
        }
    }

    #[test]
    fn missing_management_token_reads_only_the_scoped_asc_capability() {
        let files = Files::new().unwrap();
        let cap = json!({"type":"bundleIdCapabilities","id":"C1","attributes":{"capabilityType":"ICLOUD"}});
        for (rows, enabled) in [(json!([]), false), (json!([cap]), true)] {
            let mut wire = Wire::pages(vec![rows]);
            let (found, managed) =
                cloud_access(&mut wire, &files, "REG1", TEAM, CONTAINER, deadline()).unwrap();
            assert_eq!(wire.calls.len(), 1);
            assert!(!wire.calls[0].0);
            assert_eq!(
                wire.calls[0].1,
                [
                    "bundle-ids",
                    "capabilities",
                    "list",
                    "--bundle",
                    "REG1",
                    "--paginate"
                ]
            );
            // Management access was not verified, so container and schema
            // checks stay deferred; only the ASC capability is evidence.
            assert!(!managed);
            assert_eq!(found.as_deref(), enabled.then_some("C1"));
        }
        let mut wire = Wire::pages(vec![json!([cap, cap])]);
        let err = cloud_access(&mut wire, &files, "REG1", TEAM, CONTAINER, deadline()).unwrap_err();
        assert_eq!(err.code, "asc_evidence_unverified");
        assert!(err.partial_evidence.is_none());
    }

    // Sanitized subset of a real ASC 7.16.0 `web bundle-ids view` response: the
    // ICLOUD capability's to-one `bundleId` relationship carries links, no data.
    fn real_view() -> Value {
        let links = |path: &str| {
            json!({"self":format!("https://developer.apple.com:443/services-account/v1/bundleIdCapabilities/{path}"),
                "related":format!("https://developer.apple.com:443/services-account/v1/bundleIdCapabilities/{path}")})
        };
        json!({"data":{"type":"bundleIds","id":"REG1","attributes":{"identifier":"com.example.app",
                "permissions":{"edit":true,"delete":true},"seedId":"TEAM1","name":"Example","platform":"UNIVERSAL","wildcard":false}},
            "included":[
                {"type":"bundleIdCapabilities","id":"REG1_IN_APP_PURCHASE","attributes":{"ownerType":"BUNDLE","settings":null,"enabled":true},
                    "relationships":{"bundleId":{"links":links("REG1_IN_APP_PURCHASE/bundleId")},
                        "capability":{"data":{"type":"capabilities","id":"IN_APP_PURCHASE"}}}},
                {"type":"bundleIdCapabilities","id":"REG1_ICLOUD","attributes":{"ownerType":"BUNDLE",
                    "settings":[{"key":"ICLOUD_VERSION","options":[{"key":"XCODE_6"}]}],"editable":true,"inputs":null,"enabled":true},
                    "relationships":{
                        "appConsentBundleId":{"links":links("REG1_ICLOUD/appConsentBundleId")},
                        "bundleId":{"links":links("REG1_ICLOUD/bundleId")},
                        "capability":{"data":{"type":"capabilities","id":"ICLOUD"},"links":links("REG1_ICLOUD/capability")},
                        "cloudContainers":{"meta":{"paging":{"total":0,"limit":2147483647}},
                            "data":[{"type":"cloudContainers","id":"CONT1"}],"links":links("REG1_ICLOUD/cloudContainers")},
                        "macBundleId":{"links":links("REG1_ICLOUD/macBundleId")}}},
                {"type":"capabilities","id":"ICLOUD","attributes":{"name":"iCloud"}},
                {"type":"cloudContainers","id":"CONT1"}],
            "links":{"self":"https://developer.apple.com:443/services-account/v1/bundleIds/REG1"}})
    }

    #[test]
    fn real_portal_view_without_to_one_data_passes_and_mutations_fail_with_evidence() {
        let inventory = json!({"meta":{"paging":{"total":1}},"data":[{"id":"CONT1","type":"cloudContainers",
            "attributes":{"prefix":"TEAM1","identifier":"iCloud.com.example.app","hidden":false}}]});
        let verify = |list: &Value, view: &Value| {
            portal_association(
                "TEAM1",
                "com.example.app",
                "REG1",
                "iCloud.com.example.app",
                list,
                view,
            )
        };
        let view = real_view();
        let checks = verify(&inventory, &view).unwrap();
        for check in [
            "container_listed",
            "capability_found",
            "capability_relations_match",
            "cloudkit_setting",
            "container_linked",
        ] {
            assert_eq!(checks[check], true, "{check}");
        }
        assert_eq!(checks["linked_containers"], 1);
        let mut null_link = view.clone();
        null_link["included"][1]["relationships"]["bundleId"]["data"] = Value::Null;
        verify(&inventory, &null_link).unwrap();

        let failed = |list: &Value, view: &Value| {
            let error = verify(list, view).unwrap_err();
            assert_eq!(error.code, "cloudkit_association_unverified");
            let evidence = error.partial_evidence.unwrap();
            assert!(
                evidence
                    .as_object()
                    .unwrap()
                    .values()
                    .all(|v| v.is_boolean()
                        || v.is_u64()
                        || v.is_string() && !v.as_str().unwrap().contains("REG"))
            );
            evidence["failed_check"].as_str().unwrap().to_owned()
        };
        let mut other = inventory.clone();
        other["data"][0]["attributes"]["identifier"] = "iCloud.com.example.other".into();
        assert_eq!(failed(&other, &view), "container_listed");
        for (pointer, value, check) in [
            (
                "/included/1/relationships/bundleId",
                json!({"data":{"type":"bundleIds","id":"REG2"}}),
                "capability_relations_match",
            ),
            (
                "/included/1/relationships/capability/data/id",
                json!("OTHER"),
                "capability_relations_match",
            ),
            (
                "/included/1/attributes/enabled",
                json!(false),
                "capability_enabled",
            ),
            (
                "/included/1/attributes/settings/0/options/0/key",
                json!("XCODE_5"),
                "cloudkit_setting",
            ),
            (
                "/included/1/relationships/cloudContainers/data",
                json!([]),
                "container_linked",
            ),
            ("/included/1/id", json!("REG1_OTHER"), "capability_found"),
        ] {
            let mut bad = view.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert_eq!(failed(&inventory, &bad), check, "{pointer}");
        }
    }

    fn release_project(release: &str) -> AutomationProject {
        AutomationProject {
            root: "/nonexistent".into(),
            explicit_bundle: None,
            site: None,
            site_expected: false,
            findings: vec![],
            spec: plan::Spec::parse(&format!(
                "schema_version=1\nscope=\"app\"\n[release]\nversion=\"1.0\"\nbuild_number=\"1\"\n{release}"
            ))
            .unwrap(),
            app: toml::from_str(&format!(
                "name='Fixture'\nbundle_id='{BUNDLE}'\nasc_app_id='123'\napple_team_override='{TEAM}'"
            ))
            .unwrap(),
            studio: Default::default(),
            integrations: std::array::from_fn(|_| config::Integration {
                selection: config::Selection::Enabled,
                binding: None,
                id: None,
                conflict: false,
            }),
        }
    }

    #[test]
    fn undeclared_release_mode_defers_version_checks_without_blocking() {
        let existing = || {
            Wire {
                responses: [
                    Ok(response(json!({"data":[{"id":"V1","type":"appStoreVersions",
                    "attributes":{"versionString":"1.0","platform":"IOS","appVersionState":"PREPARE_FOR_SUBMISSION","releaseType":"MANUAL"},
                    "relationships":{"app":{"data":{"type":"apps","id":"123"}}}}]}))),
                    Ok(response(json!({"data":null}))),
                ]
                .into(),
                ..Wire::default()
            }
        };
        let observe = |release: &str, wire: Wire| {
            let mut asc = Asc(wire);
            let mut result = Discovery::default();
            let outcome = version(
                &mut asc,
                &release_project(release),
                "123",
                &mut result,
                deadline(),
            );
            assert!(asc.0.calls.iter().all(|(write, _)| !*write));
            outcome.map(|()| result)
        };
        let found = observe("", existing()).unwrap();
        assert_eq!(found.status(), "PENDING");
        assert_eq!(found.evidence["version"]["id"], "V1");
        assert_eq!(found.deferred[0].check, "asc_release_mode_match");
        assert_eq!(found.deferred[0].consuming_step, "12");

        let missing = observe("", Wire::pages(vec![json!([]), json!([])])).unwrap();
        assert!(missing.changes.is_empty() && missing.blockers.is_empty());
        assert_eq!(missing.deferred[0].check, "asc_version_create");
        assert_eq!(missing.deferred[0].reason, "release_mode_not_declared");

        // A declared mode keeps the existing create and conflict semantics.
        let planned = observe("mode=\"manual\"", Wire::pages(vec![json!([]), json!([])])).unwrap();
        assert!(planned.deferred.is_empty());
        assert_eq!(planned.changes[0].kind, "create_version");
        assert_eq!(planned.changes[0].after["release_type"], "MANUAL");
        let conflict = observe("mode=\"automatic\"", existing()).err().unwrap();
        assert_eq!(conflict.code, "release_mode_conflict");
        assert_eq!(
            declared_mode(None, Some("2031-07-01T00:00:00Z"))
                .unwrap_err()
                .code,
            "asc_release_mode"
        );
        assert!(declared_mode(Some("weekly"), None).is_err());
    }

    #[test]
    fn team_membership_is_not_container_authorization() {
        let teams = json!({"teams":[{"teamId":TEAM}]});
        let wrong = json!({"containers":[{"id":CONTAINER,"teamId":"OTHER"}]});
        assert!(management_scope(&teams, &wrong, TEAM, CONTAINER).is_err());
        let mut ent = json!({"com.apple.developer.icloud-container-identifiers":[CONTAINER],"com.apple.developer.icloud-services":["CloudKit"],
            "com.apple.developer.team-identifier":TEAM,"application-identifier":format!("{TEAM}.other.bundle")});
        assert!(has_container(&ent, CONTAINER));
        assert!(!profile_allows(&ent, TEAM, BUNDLE, CONTAINER));
        ent["application-identifier"] = format!("{TEAM}.{BUNDLE}").into();
        assert!(profile_allows(&ent, TEAM, BUNDLE, CONTAINER));
        ent[CONTAINERS] = json!(["*"]);
        assert!(!profile_allows(&ent, TEAM, BUNDLE, CONTAINER));
    }

    struct Schema;
    impl FileTransport for Schema {
        fn invoke(
            &self,
            write: bool,
            args: &[&OsStr],
            root: &Path,
            _: Deadline,
        ) -> Outcome<Response> {
            assert!(!write);
            assert_eq!(args[0], OsStr::new("cloudkit"));
            assert_eq!(args[1], OsStr::new("schema"));
            assert_eq!(args[4], OsStr::new(TEAM));
            assert_eq!(args[6], OsStr::new(CONTAINER));
            match args[2].to_str().unwrap() {
                "validate" => {
                    let path = Path::new(args[8]);
                    assert_eq!(path.parent(), Some(root));
                    assert_eq!(fs::read(path).unwrap(), b"approved");
                    Ok(response(
                        json!({"valid":true,"container":CONTAINER,"file":path,"environment":"development"}),
                    ))
                }
                "export" => {
                    assert_eq!(args[8], OsStr::new("production"));
                    let path = Path::new(args[10]);
                    assert_eq!(path.parent(), Some(root));
                    fs::write(path, b"other").unwrap();
                    Ok(response(
                        json!({"container":CONTAINER,"out":path,"environment":"production","bytes":5}),
                    ))
                }
                _ => panic!("unexpected CloudKit operation"),
            }
        }
    }

    #[test]
    fn development_validation_does_not_prove_production_schema_match() {
        let proof = schema_evidence(
            &Files::new().unwrap(),
            &Schema,
            TEAM,
            CONTAINER,
            "production",
            b"approved",
            deadline(),
        )
        .unwrap();
        assert_eq!(proof["development_validation"], "PASS");
        assert_eq!(proof["matches"], false);
    }
}
