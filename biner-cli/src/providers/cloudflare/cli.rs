//! `cf` reports individual resources, not the account-wide inventory required by deploy.
use super::{
    AutomationProject, Deadline, Discovery, Failed, Outcome, Target, asset_bindings, conflict,
    deployment_version, id, malformed,
};
use crate::providers::session::Session;
use serde_json::{Value, json};

pub(crate) fn session_status(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let target = Target::resolve(p)?;
    let session = Session::cloudflare(&p.root, &target.account, d)?;
    observe(
        &target,
        |args| session.json(args),
        || crate::deploy::public_status(p, &target, d),
    )
}

const API: &str = "https://api.cloudflare.com/client/v4";

fn observe(
    target: &Target,
    mut run: impl FnMut(&[&str]) -> Outcome<Value>,
    public: impl FnOnce() -> Outcome<Vec<String>>,
) -> Outcome<Discovery> {
    // cf renders the query separately from the URL. Never follow a URL from its output.
    let mut get = |args: &[&str], command: &str, url: &str, params: Value, query: Option<Value>| {
        let dry = run(&[args, &["--dry-run"]].concat())?;
        if dry["method"] != "GET"
            || dry["command"] != command
            || dry["url"] != url
            || dry["pathParams"] != params
            || dry.get("query") != query.as_ref()
            || dry["bodyKind"] != "none"
        {
            return Err(Failed::blocked(
                "cloudflare_cli_scope",
                "The cf dry run did not match the pinned Cloudflare GET. Check the CLI and selected account.",
            ));
        }
        let value = run(args)?;
        if !value.is_object()
            || ["success", "result", "error", "errors"]
                .iter()
                .any(|key| value.get(*key).is_some())
        {
            return Err(malformed());
        }
        Ok(value)
    };
    let zone = &target.zone_id;
    target.check_zone(&get(
        &["zones", "get", "--zone", zone],
        "cf zones get",
        &format!("{API}/zones/{zone}"),
        json!({"zone-id":zone}),
        None,
    )?)?;
    let base = format!("{API}/accounts/{}/workers", target.account);
    let name = &target.worker.name;
    let worker = get(
        &["workers", "get", name],
        "cf workers get",
        &format!("{base}/workers/{name}"),
        json!({"worker-id":name}),
        None,
    )?;
    let worker_id = check_worker(target, &worker)?;
    let deployments = get(
        &[
            "workers",
            "deployments",
            "list",
            "--worker",
            name,
            "--per-page",
            "1",
        ],
        "cf workers deployments list",
        &format!("{base}/scripts/{name}/deployments"),
        json!({"script-name":name}),
        Some(json!({"per_page":1})),
    )?;
    let [active] = deployments["deployments"]
        .as_array()
        .ok_or_else(malformed)?
        .as_slice()
    else {
        return Err(conflict());
    };
    let (deployment, version) = deployment_version(active)?;
    let detail = get(
        &[
            "workers",
            "versions",
            "get",
            version,
            "--worker-id",
            worker_id,
        ],
        "cf workers versions get",
        &format!("{base}/workers/{worker_id}/versions/{version}"),
        json!({"worker-id":worker_id,"version-id":version}),
        Some(json!({})),
    )?;
    // Unlike the token API, cf omits empty bindings on an assets version.
    if detail.get("bindings").is_some_and(|b| !asset_bindings(b))
        || detail
            .get("compatibility_date")
            .is_some_and(|v| v != &target.worker.compatibility_date)
        || !matches!(
            detail["assets"]["config"]["base_path"],
            Value::Null | Value::String(_)
        )
    {
        return Err(conflict());
    }
    target.check_assets(&detail, version)?;
    let mut blockers = Vec::new();
    let (https, routes) = match public() {
        Ok(routes) => ("PASS", routes),
        Err(e) if e.blocked => {
            blockers.push(e.message);
            ("PENDING", Vec::new())
        }
        Err(e) => return Err(e),
    };
    Ok(Discovery {
        blockers,
        evidence: json!({
            "scope":"zone_worker_deployment_assets_https",
            "zone_account_matched":true, "active_zone":target.zone,
            "worker":name, "domain":target.domain(), "domain_reference_matched":true,
            "deployment_id":deployment, "version_id":version, "assets_config_matched":true,
            "https":https, "verified_public_routes":routes,
        }),
        ..Discovery::default()
    })
}

fn check_worker<'a>(target: &Target, worker: &'a Value) -> Outcome<&'a str> {
    let worker_id = worker["id"]
        .as_str()
        .filter(|s| id(s))
        .ok_or_else(malformed)?;
    let refs = worker["references"].as_object().ok_or_else(malformed)?;
    let [domain] = worker["references"]["domains"]
        .as_array()
        .ok_or_else(malformed)?
        .as_slice()
    else {
        return Err(conflict());
    };
    // The Worker reference uses a 40-hex domain ID, unlike the v4 domain list.
    if !domain["id"]
        .as_str()
        .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(malformed());
    }
    if worker["name"] != target.worker.name
        || domain["hostname"] != target.domain()
        || domain["zone_id"] != target.zone_id
        || domain["zone_name"] != target.zone
        || refs.iter().any(|(key, value)| {
            key != "domains" && !value.is_null() && !value.as_array().is_some_and(Vec::is_empty)
        })
        || worker
            .get("subdomain")
            .is_some_and(|v| v["enabled"] != false || v["previews_enabled"] != false)
        || worker
            .get("tail_consumers")
            .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
    {
        return Err(conflict());
    }
    Ok(worker_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Target, [Value; 8]) {
        let (t, mut api) = super::super::tests::fixture();
        let zone = format!("/zones/{}", t.zone_id);
        let base = format!("/accounts/{}/workers", t.account);
        let script = format!("{base}/scripts/orchard-web/deployments");
        let worker = "c".repeat(32);
        let version = "1a9a2eec-1234-1234-1234-123456780abc";
        let path = format!("{base}/workers/{worker}/versions/{version}");
        let mut detail = api.remove(&path).unwrap();
        detail.as_object_mut().unwrap().remove("bindings");
        let responses = [
            json!({"command":"cf zones get","method":"GET","url":format!("{API}{zone}"),"pathParams":{"zone-id":t.zone_id},"bodyKind":"none"}),
            api.remove(&zone).unwrap(),
            json!({"command":"cf workers get","method":"GET","url":format!("{API}{base}/workers/orchard-web"),"pathParams":{"worker-id":"orchard-web"},"bodyKind":"none"}),
            json!({"name":"orchard-web","id":worker,"references":{"domains":[{"id":"d".repeat(40),"hostname":t.domain(),"zone_id":t.zone_id,"zone_name":t.zone}],"queues":[]},"subdomain":{"enabled":false,"previews_enabled":false}}),
            json!({"command":"cf workers deployments list","method":"GET","url":format!("{API}{script}"),"pathParams":{"script-name":"orchard-web"},"query":{"per_page":1},"bodyKind":"none"}),
            api.remove(&script).unwrap(),
            json!({"command":"cf workers versions get","method":"GET","url":format!("{API}{path}"),"pathParams":{"worker-id":worker,"version-id":version},"query":{},"bodyKind":"none"}),
            detail,
        ];
        (t, responses)
    }

    #[test]
    fn verifies_only_the_selected_worker_and_public_routes() {
        let (target, responses) = fixture();
        let mut calls = responses.into_iter().enumerate();
        let result = observe(
            &target,
            |args| {
                let (i, response) = calls.next().unwrap();
                assert_eq!(args.last() == Some(&"--dry-run"), i % 2 == 0);
                Ok(response)
            },
            || Ok(vec!["/privacy/".into()]),
        )
        .unwrap();
        assert_eq!(
            result.evidence["verified_public_routes"],
            json!(["/privacy/"])
        );
        assert_eq!(result.evidence["https"], "PASS");
        assert!(!result.evidence.to_string().contains("sensitive"));
        let (_, mut responses) = fixture();
        responses[7]["bindings"] = json!([]);
        let mut responses = responses.into_iter();
        let pending = observe(
            &target,
            |_| Ok(responses.next().unwrap()),
            || Err(Failed::blocked("pending_domain", "Verify TLS.")),
        )
        .unwrap();
        assert_eq!(pending.evidence["https"], "PENDING");
        assert_eq!(pending.blockers, ["Verify TLS."]);
    }

    #[test]
    fn stops_before_any_misdirected_get_or_follow_up() {
        let (target, responses) = fixture();
        for (index, pointer, value) in [
            (0, "/method", json!("POST")),
            (
                0,
                "/url",
                json!(format!(
                    "https://api.cloudflare.com.example/client/v4/zones/{}",
                    target.zone_id
                )),
            ),
            (1, "/account/id", json!("e".repeat(32))),
            (1, "/status", json!("pending")),
            (
                2,
                "/url",
                json!(format!(
                    "{API}/accounts/{}/workers/workers/orchard-web",
                    "e".repeat(32)
                )),
            ),
            (2, "/pathParams/worker-id", json!("other")),
            (3, "/name", json!("other")),
            (3, "/id", json!("--help")),
            (
                3,
                "/references/domains/0/hostname",
                json!("other.example.org"),
            ),
            (3, "/references/domains/0/zone_id", json!("e".repeat(32))),
            (3, "/references/queues", json!([{"name":"other"}])),
            (4, "/query/per_page", json!(10)),
            (5, "/deployments/0/strategy", json!("other")),
            (5, "/deployments/0/versions/0/percentage", json!(75)),
            (5, "/deployments/0/versions/0/version_id", json!("../other")),
            (6, "/pathParams/version-id", json!("other")),
            (6, "/bodyKind", json!("json")),
            (7, "/id", json!("other")),
            (7, "/assets/config/html_handling", json!("none")),
            (
                7,
                "/assets/config/not_found_handling",
                json!("single-page-application"),
            ),
        ] {
            let mut changed = responses.clone();
            *changed[index].pointer_mut(pointer).unwrap() = value;
            let mut calls = changed.into_iter().take(index + 1);
            assert!(
                observe(
                    &target,
                    |_| Ok(calls.next().expect("unexpected follow-up")),
                    || panic!("unexpected HTTPS probe")
                )
                .is_err(),
                "{index}: {pointer}"
            );
        }
    }

    #[test]
    fn omitted_bindings_do_not_authorize_dynamic_workers() {
        let (target, responses) = fixture();
        for (key, value) in [
            ("bindings", json!([{"type":"secret_text"}])),
            ("main_module", json!("index.js")),
        ] {
            let mut changed = responses.clone();
            changed[7][key] = value;
            let mut calls = changed.into_iter();
            assert!(
                observe(
                    &target,
                    |_| Ok(calls.next().unwrap()),
                    || panic!("unexpected HTTPS probe")
                )
                .is_err()
            );
        }
    }
}
