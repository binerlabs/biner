//! https://posthog.com/docs/api/{organizations,projects,queries}. No event
//! capture, configuration updates, plan changes or automatic project adoption.
use super::{Change, Discovery, http, sentry, session::Session};
use crate::{
    config::{self, AutomationProject},
    operation::{Deadline, Failed, Outcome},
    plan,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, ffi::OsString, path::Path};

const KEY: &str = "POSTHOG_PERSONAL_API_KEY";

fn mismatch() -> Failed {
    Failed::blocked(
        "posthog_target_mismatch",
        "Reconcile the PostHog region, organization, project ID and approved name. Do not use a demo or pending-deletion project.",
    )
}

fn invalid() -> Failed {
    Failed::new(
        "posthog_response_invalid",
        "PostHog returned incomplete or inconsistent project data. Check the selected region and read permissions.",
    )
}

fn region(host: &str) -> Outcome<(&'static str, &'static str)> {
    match host.strip_suffix('/').unwrap_or(host) {
        "https://us.posthog.com" | "https://us.i.posthog.com" => {
            Ok(("us.posthog.com", "https://us.i.posthog.com"))
        }
        "https://eu.posthog.com" | "https://eu.i.posthog.com" => {
            Ok(("eu.posthog.com", "https://eu.i.posthog.com"))
        }
        _ => Err(Failed::blocked(
            "unsupported_capability",
            "Set studio.posthog_host or app.posthog_host_override to the approved US or EU PostHog Cloud host.",
        )),
    }
}

fn uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

struct Target<'a> {
    host: &'static str,
    ingest: &'static str,
    org: &'a str,
    id: Option<u64>,
    name: Option<&'a str>,
}

impl<'a> Target<'a> {
    fn from(p: &'a AutomationProject) -> Outcome<Self> {
        let (host, ingest) = region(
            p.app
                .posthog_host_override
                .as_deref()
                .or(p.studio.posthog_host.as_deref())
                .unwrap_or_default(),
        )?;
        let org = p
            .app
            .posthog_org_id
            .as_deref()
            .filter(|s| uuid(s))
            .ok_or_else(|| {
                Failed::blocked(
                    "posthog_org_missing",
                    "Declare the exact app.posthog_org_id UUID for the approved region.",
                )
            })?;
        let pin = config::scalar_text(p.app.posthog_project_id.as_ref());
        let id = pin.as_deref().and_then(numeric_id);
        if p.app.posthog_project_id.is_some() && id.is_none() {
            return Err(mismatch());
        }
        let name = p.spec.setup.posthog_project_name.as_deref();
        if name.is_some_and(|s| {
            s.trim() != s || s.is_empty() || s.len() > 100 || s.chars().any(char::is_control)
        }) || env::var_os("POSTHOG_PROJECT_ID")
            .is_some_and(|s| Some(s.as_os_str()) != pin.as_deref().map(std::ffi::OsStr::new))
        {
            return Err(mismatch());
        }
        if id.is_none() && name.is_none() {
            return Err(Failed::blocked(
                "posthog_project_missing",
                "Bind app.posthog_project_id or declare setup.posthog_project_name to plan a new project.",
            ));
        }
        Ok(Self {
            host,
            ingest,
            org,
            id,
            name,
        })
    }

    fn projects(&self) -> String {
        format!("/api/organizations/{}/projects/", self.org)
    }

    fn missing(&self) -> Failed {
        let message = if self.id.is_some() {
            "Use POSTHOG_PERSONAL_API_KEY with project:read for the pinned project. For identity only, use status --service posthog --auth --cli-session."
        } else {
            "Bind a verified app.posthog_project_id for a project-scoped read, or provide POSTHOG_PERSONAL_API_KEY with organization:read and project:read for discovery."
        };
        Failed::blocked("posthog_credentials_missing", message)
    }

    /// A present key always selects the key path, even when it is unusable.
    /// Only an absent key may fall back to the owner's existing posthog-cli session.
    fn token(&self, value: Option<OsString>) -> Outcome<Option<String>> {
        let Some(value) = value else {
            return Ok(None);
        };
        value
            .into_string()
            .ok()
            .filter(|s| {
                s.starts_with("phx_") && s.len() > 4 && s.bytes().all(|b| b.is_ascii_graphic())
            })
            .map(Some)
            .ok_or_else(|| self.missing())
    }

    fn client(
        &self,
        token: String,
        d: Deadline,
    ) -> impl FnMut(&str, Option<&Value>) -> Outcome<Value> {
        move |path: &str, body: Option<&Value>| http(self.host, path, &token, body, d)
    }

    // The session has one exact project read and no organization or create call.
    fn session(&self, open: impl FnOnce() -> Outcome<Session>) -> Outcome<Session> {
        if self.id.is_none() {
            return Err(Failed::blocked(
                "posthog_credentials_missing",
                "Provide POSTHOG_PERSONAL_API_KEY with organization:read and project:read to discover or create a project. A posthog-cli session can only read an already bound app.posthog_project_id.",
            ));
        }
        open().map_err(|e| {
            if e.blocked {
                Failed::blocked(
                    "posthog_credentials_missing",
                    "Provide POSTHOG_PERSONAL_API_KEY with project:read for the pinned project, or sign in once with `posthog-cli login` (posthog-cli 0.20.2 on a trusted PATH) using an account that can read the exact app.posthog_project_id. Biner never starts a login.",
                )
            } else {
                e
            }
        })
    }
}

type Call<'a> = dyn FnMut(&str, Option<&Value>) -> Outcome<Value> + 'a;

fn project_id(project: &Value, org: &str) -> Outcome<u64> {
    let id = project["id"]
        .as_u64()
        .filter(|v| *v > 0)
        .ok_or_else(invalid)?;
    if project["organization"] != org || project["project_id"] != id {
        return Err(mismatch());
    }
    Ok(id)
}

fn verify(project: &Value, target: &Target<'_>, expected_id: u64) -> Outcome<()> {
    if project_id(project, target.org)? != expected_id
        || (target.id.is_some() && project["api_host"] != target.ingest)
        || project["is_demo"] != false
        || project["is_pending_deletion"] != false
    {
        return Err(mismatch());
    }
    if target.name.is_some_and(|n| project["name"] != n) {
        return Err(Failed::blocked(
            "posthog_target_mismatch",
            "Verify setup.posthog_project_name against the approved PostHog project name, including case. Do not rename or adopt a project automatically.",
        ));
    }
    Ok(())
}

fn detail(target: &Target<'_>, id: u64, call: &mut Call<'_>) -> Outcome<Value> {
    // Project-scoped keys cannot read organization routes, even for the same ID.
    let project = if target.id.is_some() {
        call(&format!("/api/projects/{id}/"), None).map_err(|e| {
            if e.code == "provider_access_denied" {
                Failed::blocked(
                    e.code,
                    "Check the PostHog region, app.posthog_project_id and project:read access to that project. Denial does not prove absence.",
                )
            } else {
                e
            }
        })?
    } else {
        call(&format!("{}{id}/", target.projects()), None)?
    };
    verify(&project, target, id)?;
    Ok(project)
}

struct Inventory {
    candidate: Option<u64>,
    count: u64,
    ids: BTreeMap<u64, String>,
}

// Do not forward a pagination URL. Only reconstruct the expected next offset
// on this exact endpoint, after checking origin, scope and stable total count.
fn inventory(target: &Target<'_>, name: &str, call: &mut Call<'_>) -> Outcome<Inventory> {
    let base = target.projects();
    let mut path = format!("{base}?limit=100");
    let mut total = None;
    let mut inv = Inventory {
        candidate: None,
        count: 0,
        ids: BTreeMap::new(),
    };
    for _ in 0..25 {
        let page = call(&path, None)?;
        let count = page["count"].as_u64().ok_or_else(invalid)?;
        if total.replace(count).is_some_and(|prior| prior != count) {
            return Err(invalid());
        }
        let rows = page["results"].as_array().ok_or_else(invalid)?;
        for row in rows {
            let id = project_id(row, target.org)?;
            let n = row["name"].as_str().ok_or_else(invalid)?;
            if inv.ids.insert(id, plan::hash(n.as_bytes())).is_some() {
                return Err(invalid());
            }
            let demo = row["is_demo"].as_bool().ok_or_else(invalid)?;
            if !demo {
                inv.count += 1;
            }
            if n.trim().eq_ignore_ascii_case(name)
                && (demo || n != name || inv.candidate.replace(id).is_some())
            {
                return Err(mismatch());
            }
        }
        let offset = inv.ids.len();
        match page.get("next") {
            Some(Value::Null) if offset as u64 == count => return Ok(inv),
            Some(Value::String(next)) if rows.len() == 100 && (offset as u64) < count => {
                path = format!("{base}?limit=100&offset={offset}");
                if *next != format!("https://{}{path}", target.host)
                    && *next != format!("https://{}{base}?offset={offset}&limit=100", target.host)
                {
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
    }
    Err(Failed::blocked(
        "posthog_pagination_limit",
        "PostHog project inventory exceeds the discovery limit. Bind an existing project by its exact ID.",
    ))
}

// Mirrors PostHog/posthog: posthog/project_creation_limits.py, constants.py,
// models/organization.py. Project creation has a hard server-side plan gate;
// also prove capacity before including it in an approval, without billing writes.
fn capacity(org: &Value, inventory: &Inventory) -> Outcome<u64> {
    if !matches!(org["membership_level"].as_u64(), Some(8 | 15)) {
        return Err(Failed::blocked(
            "posthog_inventory_unverified",
            "Use an organization administrator or owner credential with visibility of all projects for creation.",
        ));
    }
    let projects = org["projects"].as_array().ok_or_else(invalid)?;
    let mut ids = BTreeMap::new();
    for row in projects {
        let id = row["id"].as_u64().ok_or_else(invalid)?;
        let name = row["name"].as_str().ok_or_else(invalid)?;
        if row["organization_id"] != org["id"]
            || ids.insert(id, plan::hash(name.as_bytes())).is_some()
        {
            return Err(invalid());
        }
    }
    if inventory.ids != ids {
        return Err(invalid());
    }
    let mut features = org["available_product_features"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter(|v| v["key"] == "organizations_projects");
    let limit = match features.next() {
        None => 1,
        Some(feature) => match feature.get("limit") {
            Some(Value::Null) => 2000,
            Some(v) => v.as_u64().ok_or_else(invalid)?.min(2000),
            None => return Err(invalid()),
        },
    };
    if features.next().is_some() {
        return Err(invalid());
    }
    if inventory.count >= limit {
        return Err(Failed::blocked(
            "posthog_project_limit",
            "No additional PostHog project is included. Bind an existing approved project; setup never upgrades the plan.",
        ));
    }
    Ok(limit)
}

fn discover(
    target: &Target<'_>,
    call: &mut Call<'_>,
    sdk: impl FnOnce(&str, &str) -> bool,
) -> Outcome<Discovery> {
    let mut discovery = Discovery {
        evidence: json!({
            "host":target.host,"org":target.org,"project_id":null,"bound":false,"sdk_verified":false,
            "read_scope": if target.id.is_some() { "project" } else { "organization" }
        }),
        ..Default::default()
    };
    let id = if let Some(id) = target.id {
        id
    } else {
        let name = target.name.ok_or_else(mismatch)?;
        let org = call(&format!("/api/organizations/{}/", target.org), None)?;
        if org["id"] != target.org
            || org["is_active"] != true
            || org["is_pending_deletion"] != false
        {
            return Err(mismatch());
        }
        let inv = inventory(target, name, call)?;
        let Some(id) = inv.candidate else {
            let limit = capacity(&org, &inv)?;
            let name_hash = plan::hash(name.as_bytes());
            discovery.changes.push(Change {kind:"posthog.project.create".into(), target: format!("{}/{}/{}", target.host, target.org, name_hash),
                before:json!({"projects_sha256":plan::digest(&inv.ids)?,"used":inv.count,"limit":limit}), after:json!({"name_sha256":name_hash})});
            return Ok(discovery);
        };
        id
    };
    let project = detail(target, id, call)?;
    discovery.evidence["project_id"] = json!(id.to_string());
    if target.id.is_none() {
        discovery.evidence["name_sha256"] =
            json!(plan::hash(target.name.ok_or_else(mismatch)?.as_bytes()));
        discovery.evidence["manifest_patch"] = json!({"app":{"posthog_project_id":id.to_string()}});
        discovery.blockers.push("Verify the observed project and bind app.posthog_project_id in biner.toml. A matching name alone is not authorization.".into());
    } else {
        discovery.evidence["bound"] = json!(true);
        let verified = project["api_token"].as_str().is_some_and(|key| {
            key.starts_with("phc_")
                && key.len() > 4
                && key.bytes().all(|b| b.is_ascii_graphic())
                && sdk(key, target.ingest)
        });
        discovery.evidence["sdk_verified"] = json!(verified);
        if !verified {
            discovery.blockers.push("Link PostHog to the Release target and match POSTHOG_API_KEY and regional POSTHOG_HOST in the approved setup.sdk_config.".into());
        }
    }
    Ok(discovery)
}

fn numeric_id(s: &str) -> Option<u64> {
    s.parse().ok().filter(|_| !s.starts_with(['0', '+']))
}

pub(crate) fn local(p: &AutomationProject) -> Outcome {
    Target::from(p).map(|_| ())
}

pub(crate) fn observed(action: &Change, fresh: &Discovery, receipt: Option<&str>) -> bool {
    let e = &fresh.evidence;
    let mut parts = action.target.split('/');
    let (Some(host), Some(org), Some(hash), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    e["host"] == host
        && e["org"] == org
        && e["name_sha256"] == hash
        && action.after["name_sha256"] == hash
        && e["project_id"]
            .as_str()
            .is_some_and(|id| numeric_id(id).is_some() && receipt.is_none_or(|r| r == id))
}

pub(crate) fn inspect(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let target = Target::from(p)?;
    let sdk = |key: &str, host: &str| {
        sentry::sdk_bindings(p, &[("POSTHOG_API_KEY", key), ("POSTHOG_HOST", host)], d)
    };
    let Some(token) = target.token(env::var_os(KEY))? else {
        let cli = target.session(|| Session::open(&p.root, "posthog-cli", d))?;
        return session_discover(&target, &cli, sdk);
    };
    let mut found = discover(&target, &mut target.client(token, d), sdk)?;
    found.evidence["credential_source"] = json!("api_key");
    Ok(found)
}

// Same discovery as the key path, but the only route is the pinned project
// read through posthog-cli project-get with an explicit --project-id.
fn session_discover(
    target: &Target<'_>,
    cli: &Session,
    sdk: impl FnOnce(&str, &str) -> bool,
) -> Outcome<Discovery> {
    let id = target.id.ok_or_else(mismatch)?;
    let route = format!("/api/projects/{id}/");
    let mut found = discover(
        target,
        &mut |path: &str, body: Option<&Value>| {
            if body.is_some() || path != route {
                return Err(Failed::blocked(
                    "unsupported_capability",
                    "A posthog-cli session can only read the bound app.posthog_project_id during setup.",
                ));
            }
            project_get(cli, id).map_err(|e| match e.code {
                "cli_session_read_failed" => Failed::blocked(
                    "posthog_session_project_mismatch",
                    format!("The existing posthog-cli session cannot read PostHog project {id}. Run `posthog-cli login` with an account that can access that exact project, or provide POSTHOG_PERSONAL_API_KEY with project:read. No login was attempted."),
                ),
                _ => e,
            })
        },
        sdk,
    )?;
    found.evidence["credential_source"] = json!("cli_session");
    Ok(found)
}

fn create(
    target: &Target<'_>,
    action: &Change,
    call: &mut Call<'_>,
    before_write: impl FnOnce() -> Outcome,
) -> Outcome<String> {
    let current = discover(target, call, |_, _| false)?;
    if current.changes.as_slice() != std::slice::from_ref(action) {
        return Err(plan::stale());
    }
    let name = target.name.ok_or_else(mismatch)?;
    before_write()?;
    let created = call(&target.projects(), Some(&json!({"name":name})))?;
    let id = project_id(&created, target.org)?;
    verify(&created, target, id)?;
    Ok(id.to_string())
}

pub(crate) fn apply(
    p: &AutomationProject,
    action: &Change,
    d: Deadline,
    before_write: impl FnOnce() -> Outcome,
) -> Outcome<String> {
    let target = Target::from(p)?;
    // posthog-cli has no supported project-create call here; creation stays key-only.
    let token = target.token(env::var_os(KEY))?.ok_or_else(|| {
        Failed::blocked(
            "posthog_credentials_missing",
            "Provide POSTHOG_PERSONAL_API_KEY with access to create projects in app.posthog_org_id. A posthog-cli session cannot create PostHog projects.",
        )
    })?;
    create(&target, action, &mut target.client(token, d), before_write)
}

fn aggregate(target: &Target<'_>, body: &Value, call: &mut Call<'_>) -> Outcome<Value> {
    // The metrics module builds the static event, bundle and window filters.
    // No CLI input is interpreted here as a route, SQL statement or API type.
    let id = target.id.ok_or_else(mismatch)?;
    if body["query"]["kind"] != "HogQLQuery"
        || !body["query"]["query"].as_str().is_some_and(|s| {
            s.starts_with("SELECT count() AS total FROM events WHERE ")
                && s.contains("$app_namespace")
                && !s.contains(';')
        })
    {
        return Err(Failed::blocked(
            "posthog_query_unsupported",
            "Use the app-scoped event count query from metrics.",
        ));
    }
    detail(target, id, call)?;
    call(&format!("/api/projects/{id}/query/"), Some(body))
}

pub(crate) fn query(p: &AutomationProject, body: &Value, d: Deadline) -> Outcome<Value> {
    let target = Target::from(p)?;
    let token = target
        .token(env::var_os(KEY))?
        .ok_or_else(|| target.missing())?;
    aggregate(&target, body, &mut target.client(token, d))
}

// The CLI's project-get response includes secrets. Check it here and return
// only the pinned ID, never the project, even to the status reporter.
fn project_cli(target: &Target<'_>, root: &Path, d: Deadline) -> Outcome<(Session, String)> {
    let id = target.id.ok_or_else(|| {
        Failed::blocked(
            "posthog_project_missing",
            "Bind app.posthog_project_id before reading an existing PostHog project.",
        )
    })?;
    let cli = Session::open(root, "posthog-cli", d)?;
    verify(&project_get(&cli, id)?, target, id)?;
    Ok((cli, id.to_string()))
}

fn project_get(cli: &Session, id: u64) -> Outcome<Value> {
    cli.json(&[
        "api",
        "call",
        "--project-id",
        &id.to_string(),
        "--json",
        "project-get",
        &format!(r#"{{"id":{id}}}"#),
    ])
}

pub(crate) fn session_status(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let target = Target::from(p)?;
    let (_, id) = project_cli(&target, &p.root, d)?;
    Ok(Discovery {
        evidence: json!({
            "host": target.host, "api_host": target.ingest, "org": target.org,
            "project_id": id, "bound": true, "is_demo": false, "is_pending_deletion": false,
        }),
        ..Default::default()
    })
}

// Accept only the metrics::events template. In particular, execute-sql must
// never receive a caller-supplied predicate, unscoped fallback or extra query.
fn session_sql<'a>(body: &'a Value, bundle: &str, events: &[String]) -> Option<&'a str> {
    let query = &body["query"];
    if body.as_object()?.len() != 2
        || body["refresh"] != "force_blocking"
        || query.as_object()?.len() != 2
        || query["kind"] != "HogQLQuery"
        || bundle.is_empty()
        || !bundle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return None;
    }
    let sql = query["query"].as_str()?;
    let (event, window) = sql
        .strip_prefix("SELECT count() AS total FROM events WHERE properties.$app_namespace = '")?
        .strip_prefix(bundle)?
        .strip_prefix("' AND event = '")?
        .split_once("' AND toUnixTimestamp(timestamp) >= ")?;
    if event.trim().is_empty()
        || event.len() > 100
        || !event
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_$ .:-".contains(&b))
        || !events.iter().any(|name| name == event)
    {
        return None;
    }
    let (start, end) = window.split_once(" AND toUnixTimestamp(timestamp) < ")?;
    let (start, end) = (numeric_id(start)?, numeric_id(end)?);
    const DAY: u64 = 86_400;
    (start.is_multiple_of(DAY)
        && end.is_multiple_of(DAY)
        && (DAY..=90 * DAY).contains(&end.checked_sub(start)?)
        && end <= crate::operation::now())
    .then_some(sql)
}

fn cli_count(reply: &Value, query: &Value) -> Outcome<Value> {
    let incomplete = || {
        Failed::blocked(
            "posthog_aggregate_unverified",
            "PostHog CLI did not return a complete, matching single-count result.",
        )
    };
    if reply.as_object().is_none_or(|o| o.len() != 3)
        || reply["query"] != *query
        || reply["__formatted_results_override"] != reply["results"]
    {
        return Err(incomplete());
    }
    let table = reply["results"].as_str().ok_or_else(incomplete)?;
    // A missing $app_namespace can produce a warning followed by `total\n0`.
    // Never strip annotations, interpret prose or take the last numeric line.
    let raw = table.strip_prefix("total\n").ok_or_else(|| {
        Failed::blocked(
            "posthog_attribution_unverified",
            "Check that PostHog records $app_namespace for this app. An annotated or missing count cannot establish attribution.",
        )
    })?;
    let count = if raw == "0" {
        0
    } else {
        numeric_id(raw)
            .and_then(|n| i64::try_from(n).ok())
            .ok_or_else(incomplete)?
    };
    Ok(json!({"results":[[count]]}))
}

pub(crate) fn session_query(p: &AutomationProject, body: &Value, d: Deadline) -> Outcome<Value> {
    let target = Target::from(p)?;
    let sql = session_sql(
        body,
        p.app.bundle_id.as_deref().ok_or_else(mismatch)?,
        &p.spec.metrics.posthog_events,
    )
    .ok_or_else(|| {
        Failed::blocked(
            "posthog_query_unsupported",
            "Use the app-scoped event count query from metrics.",
        )
    })?;
    let (cli, id) = project_cli(&target, &p.root, d)?;
    let reply = cli.json(&[
        "api",
        "call",
        "--project-id",
        &id,
        "--json",
        "execute-sql",
        &json!({"query":sql}).to_string(),
    ])?;
    cli_count(&reply, &body["query"])
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG: &str = "00000000-0000-4000-8000-000000000001";
    const DETAIL: &str = "/api/organizations/00000000-0000-4000-8000-000000000001/";
    const PROJECTS: &str = "/api/organizations/00000000-0000-4000-8000-000000000001/projects/";

    fn target() -> Target<'static> {
        Target {
            host: "eu.posthog.com",
            ingest: "https://eu.i.posthog.com",
            org: ORG,
            id: None,
            name: Some("Reader"),
        }
    }

    // Sanitized projects API list/detail and OrganizationSerializer shapes.
    fn row() -> Value {
        json!({"id":42,"project_id":42,"name":"Reader","organization":ORG,"is_demo":false,"is_pending_deletion":false,"api_host":"https://eu.i.posthog.com","api_token":"phc_private_sentinel"})
    }

    fn get(path: &str, post: Option<&Value>, exists: bool) -> Outcome<Value> {
        assert!(post.is_none());
        if path == DETAIL {
            Ok(
                json!({"id":ORG,"projects":[],"membership_level":15,"is_active":true,"is_pending_deletion":false,"available_product_features":[{"key":"organizations_projects","limit":2}]}),
            )
        } else if path == format!("{PROJECTS}?limit=100") {
            Ok(if exists {
                json!({"count":1,"next":null,"results":[row()]})
            } else {
                json!({"count":0,"next":null,"results":[]})
            })
        } else if exists && path == format!("{PROJECTS}42/") {
            Ok(row())
        } else {
            panic!("Unexpected provider path: {path}")
        }
    }

    #[test]
    fn exact_create_reconciles_without_adoption_or_sdk_token_disclosure() {
        let target = target();
        let action = discover(&target, &mut |p, b| get(p, b, false), |_, _| false)
            .unwrap()
            .changes
            .remove(0);
        let mut writes = 0;
        let receipt = create(
            &target,
            &action,
            &mut |p, b| {
                if let Some(body) = b {
                    assert_eq!(p, PROJECTS);
                    assert_eq!(*body, json!({"name":"Reader"}));
                    writes += 1;
                    Ok(row())
                } else {
                    get(p, b, false)
                }
            },
            || Ok(()),
        )
        .unwrap();
        assert_eq!(writes, 1);
        let mut found = discover(&target, &mut |p, b| get(p, b, true), |_, _| true).unwrap();
        assert!(found.changes.is_empty() && !found.blockers.is_empty());
        assert!(observed(&action, &found, Some(&receipt)));
        assert!(!observed(&action, &found, Some("43")));
        found.evidence["org"] = json!("other");
        assert!(!observed(&action, &found, None));
        assert_eq!(
            found.evidence["manifest_patch"]["app"]["posthog_project_id"],
            "42"
        );
        assert_eq!(
            create(&target, &action, &mut |p, b| get(p, b, true), || panic!(
                "prewrite must not run for stale state"
            ))
            .unwrap_err()
            .code,
            "stale_plan"
        );
    }

    #[test]
    fn pinned_project_needs_one_scoped_read_and_separate_sdk_evidence() {
        let mut target = target();
        target.id = Some(42);
        for linked in [true, false] {
            let mut reads = 0;
            let found = discover(
                &target,
                &mut |path, body| {
                    assert!(body.is_none());
                    assert_eq!(path, "/api/projects/42/");
                    reads += 1;
                    Ok(row())
                },
                |key, host| {
                    linked && key == "phc_private_sentinel" && host == "https://eu.i.posthog.com"
                },
            )
            .unwrap();
            assert_eq!(reads, 1);
            assert!(found.changes.is_empty());
            assert_eq!(found.evidence["read_scope"], "project");
            assert_eq!(found.evidence["org"], ORG);
            assert_eq!(found.evidence["project_id"], "42");
            assert_eq!(found.evidence["bound"], true);
            assert_eq!(found.evidence["sdk_verified"], linked);
            assert_eq!(found.blockers.is_empty(), linked);
            assert!(
                !serde_json::to_string(&found)
                    .unwrap()
                    .contains("private_sentinel")
            );
        }
    }

    #[test]
    fn denial_never_switches_scope_or_plans_a_replacement() {
        for (id, expected) in [(Some(42), "/api/projects/42/"), (None, DETAIL)] {
            let mut target = target();
            target.id = id;
            let mut calls = 0;
            let error = discover(
                &target,
                &mut |path, body| {
                    assert!(body.is_none());
                    assert_eq!(path, expected);
                    calls += 1;
                    Err(Failed::blocked("provider_access_denied", "Denied"))
                },
                |_, _| panic!("No verified project"),
            )
            .err()
            .unwrap();
            assert_eq!(calls, 1);
            assert!(error.blocked);
            assert_eq!(error.code, "provider_access_denied");
            if id.is_some() {
                assert!(error.message.contains("project:read"));
            }
        }
    }

    #[test]
    fn creation_respects_entitlements_visibility_and_inventory_consistency() {
        let mut inventory = Inventory {
            candidate: None,
            count: 1,
            ids: BTreeMap::from([(42, plan::hash(b"Reader"))]),
        };
        let mut org = get(DETAIL, None, false).unwrap();
        assert!(capacity(&org, &inventory).is_err());
        org["projects"] = json!([{"id":42,"organization_id":ORG,"name":"Reader"}]);
        assert_eq!(capacity(&org, &inventory).unwrap(), 2);
        org["available_product_features"] = json!([]);
        assert_eq!(
            capacity(&org, &inventory).unwrap_err().code,
            "posthog_project_limit"
        );
        org["available_product_features"] = json!([{"key":"organizations_projects","limit":null}]);
        inventory.count = 2000;
        assert!(capacity(&org, &inventory).is_err());
        inventory.count = 1;
        org["membership_level"] = json!(1);
        assert!(capacity(&org, &inventory).is_err());
    }

    #[test]
    fn incomplete_inventory_foreign_pagination_and_ambiguous_matches_block_writes() {
        for mut page in [
            json!({"count":1,"next":null,"results":[]}),
            json!({"count":1,"next":"https://other.test/api/organizations/","results":[]}),
            json!({"count":2,"next":null,"results":[row(),{"id":41,"project_id":41,"name":"Reader","organization":ORG,"is_demo":false}]}),
            json!({"count":1,"next":null,"results":[{"id":42,"project_id":42,"name":"Reader","organization":"wrong","is_demo":false}]}),
        ] {
            let mut calls = 0;
            let result = inventory(&target(), "Reader", &mut |p, b| {
                assert!(b.is_none() && p.starts_with(PROJECTS));
                calls += 1;
                Ok(page.take())
            });
            assert!(result.is_err());
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn denied_or_ambiguous_writes_cannot_replay_in_adapter() {
        let action = discover(&target(), &mut |p, b| get(p, b, false), |_, _| false)
            .unwrap()
            .changes
            .remove(0);
        for code in ["provider_access_denied", "timeout"] {
            let mut calls = 0;
            let authorized = std::cell::Cell::new(false);
            let result = create(
                &target(),
                &action,
                &mut |p, b| {
                    if b.is_some() {
                        assert!(authorized.get());
                        calls += 1;
                        return Err(Failed::blocked(code, "No result"));
                    }
                    get(p, b, false)
                },
                || {
                    authorized.set(true);
                    Ok(())
                },
            );
            assert_eq!(result.unwrap_err().code, code);
            assert_eq!(calls, 1);
        }
        assert!(region("https://eu.posthog.com.attacker.test").is_err());
        assert_eq!(
            region("https://us.i.posthog.com").unwrap().0,
            "us.posthog.com"
        );
    }

    #[test]
    fn session_project_requires_exact_region_identity_and_active_flags() {
        let mut target = target();
        target.id = Some(42);
        let mut project = row();
        verify(&project, &target, 42).unwrap();
        for (field, other) in [
            ("api_host", json!("https://us.i.posthog.com")),
            ("organization", json!("foreign")),
            ("id", json!(43)),
            ("project_id", json!("42")),
            ("name", json!("reader")),
            ("is_demo", json!(true)),
            ("is_pending_deletion", Value::Null),
        ] {
            let mut wrong = project.clone();
            wrong[field] = other;
            let failure = verify(&wrong, &target, 42).unwrap_err();
            assert!(!failure.message.contains("private_sentinel"));
        }
        project["id"] = json!(43);
        project["project_id"] = json!(43);
        assert!(verify(&project, &target, 42).is_err());
    }

    #[test]
    fn session_sql_rejects_changed_predicates_events_and_windows() {
        let sql = "SELECT count() AS total FROM events WHERE properties.$app_namespace = 'example.reader' AND event = '$screen' AND toUnixTimestamp(timestamp) >= 1709164800 AND toUnixTimestamp(timestamp) < 1709251200";
        let body =
            |s: &str| json!({"query":{"kind":"HogQLQuery","query":s},"refresh":"force_blocking"});
        let events = ["$screen".into()];
        let valid = |s: &str| session_sql(&body(s), "example.reader", &events).is_some();
        assert!(valid(sql));
        for other in [
            sql.replace("example.reader", "example.other"),
            sql.replace("$screen", "other"),
            sql.replace("$screen", "$screen' OR 'a'='a"),
            sql.replace(" AND event", " OR event"),
            sql.replace("1709164800", "1709164801"),
            sql.replace("1709251200", "1709164800"),
            format!("{sql} UNION SELECT count() FROM events"),
        ] {
            assert!(!valid(&other));
        }
    }

    #[test]
    fn session_counts_require_exact_unannotated_single_cell_tables() {
        let query = json!({"kind":"HogQLQuery","query":"scoped query"});
        let reply = |table: &str| json!({"query":query,"results":table,"__formatted_results_override":table});
        for n in [0, 17, i64::MAX] {
            let result = cli_count(&reply(&format!("total\n{n}")), &query).unwrap();
            assert_eq!(result, json!({"results":[[n]]}));
        }
        let warning = reply("<warning>SECRET_RESPONSE $app_namespace</warning>\n\ntotal\n0");
        let failure = cli_count(&warning, &query).unwrap_err();
        assert_eq!(failure.code, "posthog_attribution_unverified");
        assert!(!failure.message.contains("SECRET_RESPONSE"));
        for raw in [
            "",
            "01",
            "+1",
            "-1",
            "1.0",
            "0\n1",
            "1\t2",
            "9223372036854775808",
        ] {
            assert!(cli_count(&reply(&format!("total\n{raw}")), &query).is_err());
        }
        for (field, other) in [
            ("query", json!({"kind":"HogQLQuery","query":"other"})),
            ("__formatted_results_override", json!("total\n2")),
            ("hasMore", json!(true)),
            ("error", json!("SECRET_RESPONSE")),
            ("query_status", json!({"complete":false})),
        ] {
            let mut invalid = reply("total\n1");
            invalid[field] = other;
            assert!(cli_count(&invalid, &query).is_err());
        }
    }

    fn pinned() -> Target<'static> {
        Target {
            id: Some(42),
            ..target()
        }
    }

    fn posthog_session(dir: &Path, reply: Option<Value>) -> Outcome<Session> {
        use std::os::unix::fs::PermissionsExt;
        let mut script = String::from(
            "#!/bin/sh\n[ -z \"$POSTHOG_PERSONAL_API_KEY$POSTHOG_CLI_TOKEN\" ] || exit 9\ncase \"$*\" in\n\"--version\") echo 'posthog-cli 0.20.2' ;;\n",
        );
        if let Some(project) = reply {
            script.push_str(&format!(
                "\"api call --project-id 42 --json project-get {{\\\"id\\\":42}}\") printf '%s\\n' '{project}' ;;\n"
            ));
        }
        script.push_str("*) exit 1 ;;\nesac\n");
        let exe = dir.join("posthog-cli");
        std::fs::write(&exe, script).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        Session::fixture(
            "posthog-cli",
            exe,
            Deadline(std::time::Instant::now() + std::time::Duration::from_secs(30)),
        )
    }

    #[test]
    fn a_present_key_keeps_the_key_path_even_when_unusable() {
        let bound = pinned();
        assert_eq!(bound.token(None).unwrap(), None);
        assert_eq!(
            bound.token(Some("phx_fixture".into())).unwrap().as_deref(),
            Some("phx_fixture")
        );
        for unusable in ["", "phc_public", "phx_", "phx_a b"] {
            let error = bound.token(Some(unusable.into())).unwrap_err();
            assert_eq!(error.code, "posthog_credentials_missing");
        }
        // Discovery and creation need organization routes a session cannot read.
        let error = target()
            .session(|| panic!("an unbound project must not open a session"))
            .err()
            .unwrap();
        assert_eq!(error.code, "posthog_credentials_missing");
        assert!(error.message.contains("POSTHOG_PERSONAL_API_KEY"));
    }

    #[test]
    fn absent_key_reads_only_the_pinned_project_through_the_session() {
        let temp = tempfile::tempdir().unwrap();
        let target = pinned();
        let cli = target
            .session(|| posthog_session(temp.path(), Some(row())))
            .unwrap();
        let found = session_discover(&target, &cli, |key, host| {
            key == "phc_private_sentinel" && host == "https://eu.i.posthog.com"
        })
        .unwrap();
        assert!(found.changes.is_empty() && found.blockers.is_empty());
        assert_eq!(found.evidence["credential_source"], "cli_session");
        assert_eq!(found.evidence["read_scope"], "project");
        assert_eq!(found.evidence["project_id"], "42");
        assert_eq!(found.evidence["bound"], true);
        assert_eq!(found.evidence["sdk_verified"], true);
        assert!(
            !serde_json::to_string(&found)
                .unwrap()
                .contains("private_sentinel")
        );
    }

    #[test]
    fn session_without_the_pinned_project_is_blocked() {
        let temp = tempfile::tempdir().unwrap();
        let target = pinned();
        let mut other = row();
        other["id"] = json!(43);
        other["project_id"] = json!(43);
        for (reply, code) in [
            (Some(other), "posthog_target_mismatch"),
            (None, "posthog_session_project_mismatch"),
        ] {
            let cli = posthog_session(temp.path(), reply).unwrap();
            let error = session_discover(&target, &cli, |_, _| panic!("No verified project"))
                .err()
                .unwrap();
            assert_eq!(error.code, code);
            assert!(error.blocked);
        }
        let cli = posthog_session(temp.path(), None).unwrap();
        let error = session_discover(&target, &cli, |_, _| false).err().unwrap();
        assert!(error.message.contains("posthog-cli login") && error.message.contains("42"));
    }

    #[test]
    fn absent_key_without_a_session_names_both_credential_options() {
        let error = pinned()
            .session(|| Err(Failed::blocked("cli_session_unsupported", "No posthog-cli")))
            .err()
            .unwrap();
        assert_eq!(error.code, "posthog_credentials_missing");
        assert!(error.blocked);
        assert!(
            error.message.contains("POSTHOG_PERSONAL_API_KEY")
                && error.message.contains("posthog-cli login")
        );
    }

    #[test]
    fn query_requires_matching_project_before_posting_counts() {
        let mut target = target();
        target.id = Some(42);
        let body = json!({"query":{"kind":"HogQLQuery","query":"SELECT count() AS total FROM events WHERE properties.$app_namespace = 'example.reader' AND event = 'Open' AND toUnixTimestamp(timestamp) >= 1 AND toUnixTimestamp(timestamp) < 2"},"refresh":"force_blocking"});
        let r = aggregate(&target, &body, &mut |path, b| {
            if let Some(sent) = b {
                assert_eq!(path, "/api/projects/42/query/");
                assert_eq!(sent, &body);
                Ok(json!({"results":[[0]]}))
            } else {
                assert_eq!(path, "/api/projects/42/");
                Ok(row())
            }
        })
        .unwrap();
        assert_eq!(r["results"][0][0], 0);
        for field in [
            "api_host",
            "organization",
            "project_id",
            "id",
            "is_demo",
            "is_pending_deletion",
            "name",
        ] {
            let failed = aggregate(&target, &body, &mut |path, b| {
                assert_eq!(path, "/api/projects/42/");
                assert!(b.is_none());
                let mut project = row();
                project[field] = Value::Null;
                Ok(project)
            });
            assert!(failed.is_err());
        }
    }
}
