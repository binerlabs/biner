//! `cf` reports individual resources, not the account-wide inventory required by deploy.
use super::{
    AutomationProject, Deadline, Discovery, Failed, MAILBOX_PAGE, MailboxList, Outcome, Target,
    asset_bindings, conflict, deployment_version, id, mailbox, mailbox_contact, malformed,
};
use crate::providers::session::{CF_RELEASE, Session};
use serde_json::{Value, json};

pub(crate) fn session_status(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let target = Target::resolve(p)?;
    let session = Session::cloudflare(&p.root, &target.account, d)?;
    observe(
        &target,
        Params::of(session.version()),
        mailbox_contact(p, &target),
        |args| session.json(args),
        || crate::deploy::public_status(p, &target, d),
    )
}

const API: &str = "https://api.cloudflare.com/client/v4";

/// Path parameter names in the dry-run output, which cf 1.1.0 renamed.
#[derive(Clone, Copy)]
struct Params {
    version: &'static str,
    worker: &'static str,
    script: &'static str,
    version_worker: &'static str,
}

impl Params {
    fn of(version: &'static str) -> Self {
        if version == CF_RELEASE {
            Self {
                version,
                worker: "worker",
                script: "worker",
                version_worker: "worker",
            }
        } else {
            Self {
                version,
                worker: "worker-id",
                script: "script-name",
                version_worker: "worker-id",
            }
        }
    }
}

fn scope_error() -> Failed {
    Failed::blocked(
        "cloudflare_cli_scope",
        "The cf dry run did not match the pinned Cloudflare GET. Check the CLI and selected account.",
    )
}

fn observe(
    target: &Target,
    keys: Params,
    contact: Option<&str>,
    mut run: impl FnMut(&[&str]) -> Outcome<Value>,
    public: impl FnOnce() -> Outcome<Vec<String>>,
) -> Outcome<Discovery> {
    // cf renders the query separately from the URL. Never follow a URL from its output.
    let mut dry_run = |args: &[&str],
                       command: &str,
                       url: &str,
                       params: &Value,
                       query: Option<&Value>|
     -> Outcome<Value> {
        let dry = run(&[args, &["--dry-run"]].concat())?;
        if dry["method"] != "GET"
            || dry["command"] != command
            || dry["url"] != url
            || dry["pathParams"] != *params
            || dry.get("query") != query
            || dry["bodyKind"] != "none"
        {
            return Err(scope_error());
        }
        run(args)
    };
    let mut get = |args: &[&str], command: &str, url: &str, params: Value, query: Option<Value>| {
        let value = dry_run(args, command, url, &params, query.as_ref())?;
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
        json!({ keys.worker: name }),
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
        json!({ keys.script: name }),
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
        json!({ keys.version_worker: worker_id, "version-id": version }),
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
    let zone = target.zone_id.as_str();
    let account = target.account.as_str();
    let mailbox = mailbox(contact, &mut blockers, |list, n| {
        let page = n.to_string();
        let per_page = MAILBOX_PAGE.to_string();
        let (args, command, url, params) = match list {
            MailboxList::Rules => (
                vec!["email-routing", "rules", "list-account", "--zone", zone],
                "cf email-routing rules list-account",
                format!("{API}/zones/{zone}/email/routing/rules"),
                json!({"account-or-zone":"zones","account-or-zone-id":zone}),
            ),
            MailboxList::Addresses => (
                vec!["email-routing", "addresses", "list"],
                "cf email-routing addresses list",
                format!("{API}/accounts/{account}/email/routing/addresses"),
                json!({}),
            ),
        };
        let args = [&args[..], &["--page", &page, "--per-page", &per_page]].concat();
        let query = json!({"page": n, "per_page": MAILBOX_PAGE});
        // A refused read leaves the mailbox unverified; a scope mismatch still stops.
        match dry_run(&args, command, &url, &params, Some(&query)) {
            Ok(Value::Array(rows)) => Ok(Some(rows)),
            Ok(_) => Err(malformed()),
            Err(e) if e.code == "cloudflare_cli_scope" => Err(e),
            Err(e) if e.blocked => Ok(None),
            Err(e) => Err(e),
        }
    })?;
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
            "scope":"zone_worker_deployment_assets_https_mailbox",
            "cf_version": keys.version, "mailbox": mailbox,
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
    use crate::providers::session::CF_BETA;

    fn beta() -> Params {
        Params::of(CF_BETA)
    }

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
            beta(),
            None,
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
            beta(),
            None,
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
                    beta(),
                    None,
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
                    beta(),
                    None,
                    |_| Ok(calls.next().unwrap()),
                    || panic!("unexpected HTTPS probe")
                )
                .is_err()
            );
        }
    }

    /// cf 1.1.0 renamed the Worker path parameters (shapes from its own `--dry-run`).
    fn release_fixture() -> (Target, Vec<Value>) {
        let (target, responses) = fixture();
        let mut responses = responses.to_vec();
        responses[2]["pathParams"] = json!({"worker":"orchard-web"});
        responses[4]["pathParams"] = json!({"worker":"orchard-web"});
        let worker = responses[6]["pathParams"]["worker-id"].clone();
        let version = responses[6]["pathParams"]["version-id"].clone();
        responses[6]["pathParams"] = json!({"worker":worker,"version-id":version});
        (target, responses)
    }

    fn rules_dry(target: &Target, page: u32) -> Value {
        json!({"command":"cf email-routing rules list-account","method":"GET",
            "url":format!("{API}/zones/{}/email/routing/rules", target.zone_id),
            "pathParams":{"account-or-zone":"zones","account-or-zone-id":target.zone_id},
            "query":{"page":page,"per_page":50},"bodyKind":"none"})
    }

    fn addresses_dry(target: &Target, page: u32) -> Value {
        json!({"command":"cf email-routing addresses list","method":"GET",
            "url":format!("{API}/accounts/{}/email/routing/addresses", target.account),
            "pathParams":{},"query":{"page":page,"per_page":50},"bodyKind":"none"})
    }

    fn rule(to: &str, enabled: bool, dest: &str) -> Value {
        json!({"id":"r","matchers":[{"type":"literal","field":"to","value":to}],
            "actions":[{"type":"forward","value":[dest]}],"enabled":enabled})
    }

    fn run_mailbox(
        target: &Target,
        mut tail: Vec<Value>,
        refuse_from: Option<usize>,
    ) -> Outcome<Discovery> {
        let (_, mut calls) = release_fixture();
        calls.append(&mut tail);
        let mut calls = calls.into_iter().enumerate();
        let mut seen = Vec::new();
        let result = observe(
            target,
            Params::of(CF_RELEASE),
            Some("hello@example.org"),
            |args| {
                let (i, response) = calls.next().expect("unexpected follow-up");
                seen.push(args.join(" "));
                if refuse_from.is_some_and(|n| i >= n) && args.last() != Some(&"--dry-run") {
                    return Err(Failed::blocked("cli_session_read_failed", "refused"));
                }
                Ok(response)
            },
            || Ok(vec!["/".into()]),
        );
        assert!(calls.next().is_none(), "unused responses");
        assert!(
            seen.iter()
                .filter(|a| a.starts_with("email-routing"))
                .all(|a| a.contains("--per-page 50"))
        );
        result
    }

    #[test]
    fn release_cli_and_mailbox_pass_without_exposing_destinations() {
        let (target, _) = release_fixture();
        let dest = "owner-private@example.net";
        let mut first: Vec<Value> = (0..49)
            .map(|i| rule(&format!("other{i}@example.org"), true, "x@example.net"))
            .collect();
        first.push(rule("HELLO@example.org", true, dest));
        let result = run_mailbox(
            &target,
            vec![
                rules_dry(&target, 1),
                json!(first),
                rules_dry(&target, 2),
                json!([]),
                addresses_dry(&target, 1),
                json!([{"email":dest,"verified":"2026-12-01T00:00:00Z"},{"email":"x@example.net","verified":null}]),
            ],
            None,
        )
        .unwrap();
        assert_eq!(result.evidence["cf_version"], CF_RELEASE);
        assert_eq!(result.evidence["mailbox"]["status"], "PASS");
        assert_eq!(result.evidence["mailbox"]["verified_destinations"], 1);
        assert!(result.blockers.is_empty());
        assert!(!result.evidence.to_string().contains("owner-private"));
    }

    #[test]
    fn mailbox_reports_unrouted_disabled_unverified_and_refused_reads() {
        let (target, _) = release_fixture();
        let unrouted = run_mailbox(
            &target,
            vec![
                rules_dry(&target, 1),
                json!([rule("other@example.org", true, "a@example.net")]),
            ],
            None,
        )
        .unwrap();
        assert_eq!(unrouted.evidence["mailbox"]["status"], "NOT_ROUTED");
        assert!(unrouted.blockers.is_empty());

        let disabled = run_mailbox(
            &target,
            vec![
                rules_dry(&target, 1),
                json!([rule("hello@example.org", false, "a@example.net")]),
            ],
            None,
        )
        .unwrap();
        assert_eq!(disabled.evidence["mailbox"]["status"], "DISABLED");
        assert_eq!(disabled.blockers.len(), 1);

        let unverified = run_mailbox(
            &target,
            vec![
                rules_dry(&target, 1),
                json!([rule("hello@example.org", true, "a@example.net")]),
                addresses_dry(&target, 1),
                json!([{"email":"a@example.net","verified":null}]),
            ],
            None,
        )
        .unwrap();
        assert_eq!(
            unverified.evidence["mailbox"]["status"],
            "UNVERIFIED_DESTINATION"
        );
        assert!(!unverified.blockers[0].contains("a@example.net"));

        // The rules read itself is refused: the mailbox stays unverified, nothing else fails.
        let refused =
            run_mailbox(&target, vec![rules_dry(&target, 1), json!(null)], Some(8)).unwrap();
        assert_eq!(refused.evidence["mailbox"]["status"], "NOT_VERIFIED");
        assert_eq!(refused.evidence["https"], "PASS");
    }

    #[test]
    fn mailbox_reads_stop_on_scope_mismatch_and_runaway_pagination() {
        let (target, _) = release_fixture();
        let mut wrong = rules_dry(&target, 1);
        wrong["url"] = json!(format!(
            "{API}/zones/{}/email/routing/rules",
            "e".repeat(32)
        ));
        assert_eq!(
            run_mailbox(&target, vec![wrong], None).err().unwrap().code,
            "cloudflare_cli_scope"
        );
        let full: Vec<Value> = (0..50)
            .map(|i| rule(&format!("o{i}@example.org"), true, "a@example.net"))
            .collect();
        let pages = (1..=10)
            .flat_map(|n| [rules_dry(&target, n), json!(full)])
            .collect();
        assert_eq!(
            run_mailbox(&target, pages, None).err().unwrap().code,
            "cloudflare_response"
        );
    }
}
