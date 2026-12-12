//! https://posthog.com/docs/api/{organizations,projects,queries}. No event
//! capture, configuration updates, plan changes or automatic project adoption.
use super::{Change, Discovery, http, sentry};
use crate::{
    config::{self, AutomationProject},
    operation::{Deadline, Failed, Outcome},
    plan,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, env};

fn mismatch() -> Failed {
    Failed::blocked(
        "posthog_target_mismatch",
        "Reconcile the PostHog region, organization, project ID and approved name. Do not use a demo or pending-deletion project.",
    )
}

fn invalid() -> Failed {
    Failed::new(
        "posthog_response_invalid",
        "PostHog did not return a complete, consistent organization project inventory. Check permissions and repeat discovery.",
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
        let id = pin
            .as_deref()
            .map(|s| {
                s.parse::<u64>()
                    .ok()
                    .filter(|v| *v != 0 && !s.starts_with('0'))
                    .ok_or_else(mismatch)
            })
            .transpose()?;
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

    fn client(&self, d: Deadline) -> Outcome<impl FnMut(&str, Option<&Value>) -> Outcome<Value>> {
        let token = env::var("POSTHOG_PERSONAL_API_KEY").ok().filter(|s| s.starts_with("phx_") && s.len() > 4 && s.bytes().all(|b| b.is_ascii_graphic())).ok_or_else(|| Failed::blocked("posthog_credentials_missing", "Provide POSTHOG_PERSONAL_API_KEY with organization:read and project:read in the selected region. The SDK token cannot authenticate this operation."))?;
        Ok(move |path: &str, body: Option<&Value>| http(self.host, path, &token, body, d))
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
        || target.name.is_some_and(|n| project["name"] != n)
        || project["is_demo"] != false
        || project["is_pending_deletion"] != false
    {
        return Err(mismatch());
    }
    Ok(())
}

fn detail(target: &Target<'_>, id: u64, call: &mut Call<'_>) -> Outcome<Value> {
    let project = call(&format!("{}{id}/", target.projects()), None)?;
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
    let org = call(&format!("/api/organizations/{}/", target.org), None)?;
    if org["id"] != target.org || org["is_active"] != true || org["is_pending_deletion"] != false {
        return Err(mismatch());
    }
    let mut discovery = Discovery {
        evidence: json!({"host":target.host,"org":target.org,"project_id":null,"bound":false,"sdk_verified":false}),
        ..Default::default()
    };
    let id = if let Some(id) = target.id {
        id
    } else {
        let name = target.name.ok_or_else(mismatch)?;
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

pub(crate) fn inspect(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let target = Target::from(p)?;
    let mut client = target.client(d)?;
    discover(&target, &mut client, |key, host| {
        sentry::sdk_bindings(p, &[("POSTHOG_API_KEY", key), ("POSTHOG_HOST", host)], d)
    })
}

fn create(target: &Target<'_>, action: &Change, call: &mut Call<'_>) -> Outcome<()> {
    let current = discover(target, call, |_, _| false)?;
    if current.changes.as_slice() != std::slice::from_ref(action) {
        return Err(plan::stale());
    }
    let name = target.name.ok_or_else(mismatch)?;
    let created = call(&target.projects(), Some(&json!({"name":name})))?;
    verify(&created, target, project_id(&created, target.org)?)
}

pub(crate) fn apply(p: &AutomationProject, action: &Change, d: Deadline) -> Outcome<()> {
    let target = Target::from(p)?;
    let mut client = target.client(d)?;
    create(&target, action, &mut client)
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
    let mut client = target.client(d)?;
    aggregate(&target, body, &mut client)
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
        json!({"id":42,"project_id":42,"name":"Reader","organization":ORG,"is_demo":false,"is_pending_deletion":false,"api_token":"phc_private_sentinel"})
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
        let mut target = target();
        let action = discover(&target, &mut |p, b| get(p, b, false), |_, _| false)
            .unwrap()
            .changes
            .remove(0);
        let mut writes = 0;
        create(&target, &action, &mut |p, b| {
            if let Some(body) = b {
                assert_eq!(p, PROJECTS);
                assert_eq!(*body, json!({"name":"Reader"}));
                writes += 1;
                Ok(row())
            } else {
                get(p, b, false)
            }
        })
        .unwrap();
        assert_eq!(writes, 1);
        let found = discover(&target, &mut |p, b| get(p, b, true), |_, _| true).unwrap();
        assert!(found.changes.is_empty() && !found.blockers.is_empty());
        assert_eq!(
            found.evidence["manifest_patch"]["app"]["posthog_project_id"],
            "42"
        );
        assert_eq!(
            create(&target, &action, &mut |p, b| get(p, b, true))
                .unwrap_err()
                .code,
            "stale_plan"
        );
        target.id = Some(42);
        let bound = discover(&target, &mut |p, b| get(p, b, true), |key, host| {
            key == "phc_private_sentinel" && host == "https://eu.i.posthog.com"
        })
        .unwrap();
        assert!(bound.blockers.is_empty() && bound.changes.is_empty());
        assert!(
            !serde_json::to_string(&bound)
                .unwrap()
                .contains("private_sentinel")
        );
        let missing = discover(&target, &mut |p, b| get(p, b, true), |_, _| false).unwrap();
        assert!(missing.evidence["bound"] == true && !missing.blockers.is_empty());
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
            let result = create(&target(), &action, &mut |p, b| {
                if b.is_some() {
                    calls += 1;
                    return Err(Failed::blocked(code, "No result"));
                }
                get(p, b, false)
            });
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
                get(path, b, true)
            }
        })
        .unwrap();
        assert_eq!(r["results"][0][0], 0);
        for field in [
            "organization",
            "project_id",
            "id",
            "is_demo",
            "is_pending_deletion",
            "name",
        ] {
            let failed = aggregate(&target, &body, &mut |path, b| {
                let mut project = get(path, b, true)?;
                project[field] = Value::Null;
                Ok(project)
            });
            assert!(failed.is_err());
        }
    }
}
