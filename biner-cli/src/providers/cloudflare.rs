//! Cloudflare v4 read adapter. No calls in this module can create a Worker or change DNS.
use super::{Discovery, http};
use crate::{
    config::{AutomationProject, Service},
    operation::{self, Deadline, Failed, Outcome},
    plan,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

mod cli;
pub(crate) use cli::session_status;

pub(crate) fn inspect(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    inspect_target(p, d, false)
}

pub(crate) fn status(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    inspect_target(p, d, true)
}

fn inspect_target(p: &AutomationProject, d: Deadline, live: bool) -> Outcome<Discovery> {
    let target = Target::resolve(p)?;
    let token = token()?;
    let remote = target.observe(&token, d)?;
    let mut blockers: Vec<String> = Vec::new();
    let mut routes = Vec::new();
    let https = if !live {
        "NOT_TESTED"
    } else if remote.domain_id.is_none() {
        blockers.push("The custom domain is not bound. Run deploy --plan --auth.".into());
        "PENDING"
    } else {
        match crate::deploy::public_status(p, &target, d) {
            Ok(pages) => {
                routes = pages;
                "PASS"
            }
            Err(e) if e.blocked => {
                blockers.push(e.message);
                "PENDING"
            }
            Err(e) => return Err(e),
        }
    };
    let mut evidence = json!({"status":"NOT_TESTED"});
    if live {
        evidence = mailbox(mailbox_contact(p, &target), &mut blockers, |list, page| {
            let path = match list {
                MailboxList::Rules => format!("/zones/{}/email/routing/rules", target.zone_id),
                MailboxList::Addresses => {
                    format!("/accounts/{}/email/routing/addresses", target.account)
                }
            };
            let path = format!("/client/v4{path}?page={page}&per_page={MAILBOX_PAGE}");
            let value = match http("api.cloudflare.com", &path, &token, None, d) {
                Ok(v) => v,
                Err(e) if e.blocked => return Ok(None),
                Err(e) => return Err(e),
            };
            if value["success"] != true {
                return Ok(None);
            }
            value["result"]
                .as_array()
                .cloned()
                .map(Some)
                .ok_or_else(malformed)
        })?;
    }
    Ok(Discovery {
        blockers,
        evidence: json!({
            "mailbox": evidence,
            "account_verified": true, "zone_verified": true, "worker": target.worker.name,
            "domain": target.domain(), "domain_bound": remote.domain_id.is_some(),
            "deployment_id": remote.deployment_id, "version_id": remote.version_id,
            "state": if remote.worker_id.is_none() { "AWAITING_DEPLOY" }
                     else if remote.domain_id.is_none() { "AWAITING_DOMAIN" }
                     else { "ASSETS_BOUND" },
            "https": https, "verified_public_routes":routes,
        }),
        ..Discovery::default()
    })
}

pub(crate) fn token() -> Outcome<String> {
    std::env::var("CLOUDFLARE_API_TOKEN")
        .ok()
        .filter(|s| !s.is_empty() && s.len() <= 4096 && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| {
            Failed::blocked(
                "cloudflare_token",
                "Provide a scoped CLOUDFLARE_API_TOKEN for this account and zone.",
            )
        })
}

#[derive(Serialize, PartialEq, Debug)]
pub(crate) struct Target {
    pub account: String,
    zone_id: String,
    zone: String,
    pub worker: Worker,
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Worker {
    pub name: String,
    compatibility_date: String,
    domains: [String; 1],
    workers_dev: bool,
    assets: Assets,
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Assets {
    html_handling: String,
    not_found_handling: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    worker: Worker,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub worker_id: Option<String>,
    pub deployment_id: Option<String>,
    pub version_id: Option<String>,
    pub domain_id: Option<String>,
    pub message_sha256: Option<String>,
}

pub(crate) fn read(root: &Path, path: &Path, limit: u64) -> Outcome<Vec<u8>> {
    let meta = operation::owned_path(root, path, false)?;
    if meta.len() > limit {
        return Err(Failed::new(
            "website_file_size",
            "A website input exceeds its size limit.",
        ));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?
        .take(meta.len() + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err(Failed::new(
            "website_changed",
            "Website file changed during inspection.",
        ));
    }
    Ok(bytes)
}

fn config_error() -> Failed {
    Failed::blocked(
        "unsupported_capability",
        "Use a literal cf/config defineConfig assets-only worker in cloudflare.config.ts with one domain, workersDev: false, force-trailing-slash and 404-page. Dynamic config, bindings and SSR are unsupported.",
    )
}

// Translate only the literal subset into JSON. Deserialize directly to a strict struct
// (including duplicate-key rejection). Never evaluate TypeScript, even during planning.
fn parse_config(text: &str) -> Outcome<Worker> {
    let mut tokens = Vec::new();
    let mut rest = text.trim_start();
    while let Some(first) = rest.as_bytes().first() {
        if rest.starts_with("//") {
            rest = rest
                .split_once('\n')
                .map_or("", |(_, tail)| tail.trim_start());
            continue;
        }
        let len = match first {
            b'\'' | b'"' => rest[1..].find(*first as char).ok_or_else(config_error)? + 2,
            b'{' | b'}' | b':' | b',' | b';' | b'(' | b')' | b'[' | b']' => 1,
            b'a'..=b'z' | b'A'..=b'Z' => rest.bytes().take_while(u8::is_ascii_alphabetic).count(),
            _ => return Err(config_error()),
        };
        let (word, tail) = rest.split_at(len);
        if word.contains(['\\', '\n', '\r']) || tokens.len() >= 128 {
            return Err(config_error());
        }
        tokens.push(word);
        rest = tail.trim_start();
    }
    let tokens = tokens.strip_suffix(&[";"]).unwrap_or(&tokens);
    let [
        "import",
        "{",
        "defineConfig",
        "}",
        "from",
        "\"cf/config\"" | "'cf/config'",
        rest @ ..,
    ] = tokens
    else {
        return Err(config_error());
    };
    let ["export", "default", "defineConfig", "(", body @ .., ")"] =
        rest.strip_prefix(&[";"]).unwrap_or(rest)
    else {
        return Err(config_error());
    };
    let mut out = String::new();
    for (index, &token) in body.iter().enumerate() {
        match token {
            "," if matches!(body.get(index + 1), Some(&"}") | Some(&"]")) => (),
            "false" | "{" | "}" | "[" | "]" | ":" | "," => out.push_str(token),
            _ => {
                let value = if token.starts_with(['\'', '"']) {
                    &token[1..token.len() - 1]
                } else if body.get(index + 1) == Some(&":") {
                    token
                } else {
                    return Err(config_error());
                };
                out.push_str(&serde_json::to_string(value).map_err(|_| config_error())?);
            }
        }
    }
    let worker = serde_json::from_str::<Config>(&out)
        .map_err(|_| config_error())?
        .worker;
    let date = worker.compatibility_date.as_bytes();
    if date.len() != 10
        || !date.iter().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
        || worker.workers_dev
        || worker.assets.html_handling != "force-trailing-slash"
        || worker.assets.not_found_handling != "404-page"
    {
        return Err(config_error());
    }
    Ok(worker)
}

fn id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn hostname(s: &str) -> bool {
    s.len() <= 253 && s.contains('.') && s.split('.').all(label)
}

fn belongs(host: &str, zone: &str) -> bool {
    host == zone || host.strip_suffix(zone).is_some_and(|p| p.ends_with('.'))
}

impl Target {
    pub(crate) fn standalone(
        account: &str,
        zone_id: &str,
        zone: &str,
        name: &str,
        domain: &str,
        compatibility_date: &str,
    ) -> Outcome<Self> {
        let date = compatibility_date.as_bytes();
        if !id(account)
            || !id(zone_id)
            || !hostname(zone)
            || !hostname(domain)
            || !belongs(domain, zone)
            || !label(name)
            || date.len() != 10
            || !date.iter().enumerate().all(|(i, b)| match i {
                4 | 7 => *b == b'-',
                _ => b.is_ascii_digit(),
            })
        {
            return Err(Failed::blocked(
                "cloudflare_binding",
                "Check the explicit Cloudflare account/zone IDs, Worker, custom domain and compatibility date.",
            ));
        }
        Ok(Self {
            account: account.into(),
            zone_id: zone_id.into(),
            zone: zone.into(),
            worker: Worker {
                name: name.into(),
                compatibility_date: compatibility_date.into(),
                domains: [domain.into()],
                workers_dev: false,
                assets: Assets {
                    html_handling: "force-trailing-slash".into(),
                    not_found_handling: "404-page".into(),
                },
            },
        })
    }

    pub fn domain(&self) -> &str {
        &self.worker.domains[0]
    }

    pub fn resolve(p: &AutomationProject) -> Outcome<Self> {
        let site = p.site.as_deref().ok_or_else(|| {
            Failed::blocked("astro_missing", "Declare one attached Astro website.")
        })?;
        operation::owned_path(&p.root, site, true)?;
        for name in [
            "wrangler.toml",
            "wrangler.jsonc",
            "wrangler.json",
            "wrangler.config.ts",
            "_worker.js",
            "functions",
        ] {
            if site.join(name).try_exists()? {
                return Err(Failed::blocked(
                    "unsupported_capability",
                    "Pages, Wrangler or mixed deployment configuration detected. Select an approved static cf Worker project separately; Biner never migrates it.",
                ));
            }
        }
        let path = site.join("cloudflare.config.ts");
        if !path.try_exists()? {
            return Err(config_error());
        }
        let worker = parse_config(
            std::str::from_utf8(&read(&p.root, &path, 65536)?).map_err(|_| config_error())?,
        )?;
        let missing = || {
            Failed::blocked(
                "cloudflare_binding",
                "Enable Cloudflare and match app website_url, cloudflare_account_id, cloudflare_zone_id and cloudflare_worker_name to the literal Worker and studio domain/cloudflare_zone.",
            )
        };
        let account = p
            .app
            .cloudflare_account_id
            .as_deref()
            .filter(|v| id(v))
            .ok_or_else(missing)?;
        let zone_id = p
            .app
            .cloudflare_zone_id
            .as_deref()
            .filter(|v| id(v))
            .ok_or_else(missing)?;
        let zone = p
            .studio
            .cloudflare_zone
            .as_deref()
            .filter(|v| hostname(v))
            .ok_or_else(missing)?;
        let domain = p
            .studio
            .domain
            .as_deref()
            .filter(|v| hostname(v))
            .ok_or_else(missing)?;
        let host = &worker.domains[0];
        if !p.enabled(Service::Cloudflare)
            || !hostname(host)
            || !belongs(host, zone)
            || !belongs(host, domain)
            || !label(&worker.name)
            || p.app.cloudflare_worker_name.as_ref() != Some(&worker.name)
            || p.app
                .website_url
                .as_deref()
                .and_then(|s| s.strip_prefix("https://"))
                .map(|s| s.strip_suffix('/').unwrap_or(s))
                != Some(host.as_str())
        {
            return Err(missing());
        }
        Ok(Self {
            account: account.into(),
            zone_id: zone_id.into(),
            zone: zone.into(),
            worker,
        })
    }

    pub fn observe(&self, token: &str, d: Deadline) -> Outcome<State> {
        self.discover(|path| {
            http(
                "api.cloudflare.com",
                &format!("/client/v4{path}"),
                token,
                None,
                d,
            )
        })
    }

    fn discover(&self, mut fetch: impl FnMut(&str) -> Outcome<Value>) -> Outcome<State> {
        let account = format!("/accounts/{}", self.account);
        let zone = format!("/zones/{}", self.zone_id);
        let name = &self.worker.name;
        let workers = format!("{account}/workers");
        let script = format!("{workers}/scripts/{name}");
        let mut get = |path: &str| -> Outcome<Value> {
            let v = fetch(path)?;
            if v["success"] != true
                || !v["errors"].as_array().is_some_and(Vec::is_empty)
                || v["result"].is_null()
            {
                return Err(Failed::blocked(
                    "cloudflare_access",
                    "Cloudflare rejected the read. Verify account, zone, DNS and Worker read permissions.",
                ));
            }
            Ok(v)
        };
        if get(&account)?["result"]["id"] != self.account {
            return Err(conflict());
        }
        self.check_zone(&get(&zone)?["result"])?;
        let mut state = State::default();
        let mut last = String::new();
        let mut total = None;
        let mut count = 0;
        for page in 1..=100 {
            let result = get(&format!(
                "{workers}/workers?order_by=name&order=asc&page={page}&per_page=100"
            ))?;
            let info = &result["result_info"];
            let entries = result["result"].as_array().ok_or_else(malformed)?;
            let size = info["total_count"].as_u64().ok_or_else(malformed)?;
            if info["page"] != page
                || info["count"] != entries.len()
                || total.is_some_and(|n| n != size)
                || size > 10000
            {
                return Err(malformed());
            }
            total = Some(size);
            for worker in entries {
                let current = worker["name"].as_str().ok_or_else(malformed)?;
                if current <= last.as_str() {
                    return Err(malformed());
                }
                last.clear();
                last.push_str(current);
                if current == name {
                    state.worker_id = Some(
                        worker["id"]
                            .as_str()
                            .filter(|v| id(v))
                            .ok_or_else(malformed)?
                            .into(),
                    );
                    if let Some(refs) = worker["references"].as_object() {
                        for (key, list) in refs {
                            if key != "domains"
                                && !list.is_null()
                                && !list.as_array().is_some_and(Vec::is_empty)
                            {
                                return Err(conflict());
                            }
                        }
                    }
                }
            }
            count += entries.len() as u64;
            if count == size {
                break;
            }
            if count > size || entries.is_empty() || page == 100 {
                return Err(malformed());
            }
        }
        let host = self.domain();
        let domains = get(&format!("{workers}/domains"))?;
        for domain in complete_list(&domains)? {
            let hostname = domain["hostname"].as_str().ok_or_else(malformed)?;
            let service = domain["service"].as_str().ok_or_else(malformed)?;
            if service != name && !hostname.eq_ignore_ascii_case(host) {
                continue;
            }
            if state.worker_id.is_none()
                || service != name
                || hostname != host
                || domain["zone_id"] != self.zone_id
                || domain["zone_name"] != self.zone
                || domain["environment"] != "production"
                || domain["enabled"] != true
                || domain["previews_enabled"] != false
                || state.domain_id.is_some()
            {
                return Err(conflict());
            }
            state.domain_id = Some(
                domain["id"]
                    .as_str()
                    .filter(|v| id(v))
                    .ok_or_else(malformed)?
                    .into(),
            );
        }
        if state.domain_id.is_none()
            && !complete_list(&get(&format!("{zone}/dns_records?name={host}"))?)?.is_empty()
        {
            return Err(conflict());
        }
        for route in complete_list(&get(&format!("{zone}/workers/routes"))?)? {
            let pattern = route["pattern"].as_str().ok_or_else(malformed)?;
            let pattern = pattern
                .split_once("://")
                .map_or(pattern, |(_, tail)| tail)
                .split('/')
                .next()
                .unwrap_or("");
            let pattern = pattern.trim_end_matches('.');
            let overlaps = match pattern.strip_prefix('*') {
                Some(suffix) => host
                    .get(host.len().saturating_sub(suffix.len())..)
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix)),
                None => pattern.eq_ignore_ascii_case(host),
            };
            if pattern.is_empty() || route["script"] == *name || overlaps {
                return Err(conflict());
            }
        }
        if let Some(worker_id) = &state.worker_id {
            let subdomain = get(&format!("{script}/subdomain"))?;
            if subdomain["result"]["enabled"] != false {
                return Err(conflict());
            }
            let deployments = get(&format!("{script}/deployments"))?;
            let active = &deployments["result"]["deployments"][0];
            let (deployment, version) = deployment_version(active)?;
            let detail = get(&format!("{workers}/workers/{worker_id}/versions/{version}"))?;
            let detail = &detail["result"];
            if !asset_bindings(&detail["bindings"]) {
                return Err(conflict());
            }
            self.check_assets(detail, version)?;
            state.deployment_id = Some(deployment.into());
            state.version_id = Some(version.into());
            state.message_sha256 = detail["annotations"]["workers/message"]
                .as_str()
                .map(|v| plan::hash(v.as_bytes()));
        }
        Ok(state)
    }

    fn check_zone(&self, zone: &Value) -> Outcome<()> {
        if zone["id"] != self.zone_id
            || zone["account"]["id"] != self.account
            || zone["name"] != self.zone
            || zone["status"] != "active"
        {
            return Err(conflict());
        }
        Ok(())
    }

    fn check_assets(&self, detail: &Value, version: &str) -> Outcome<()> {
        let assets = &detail["assets"]["config"];
        if detail["id"] != version
            || !detail["main_module"].is_null()
            || assets["html_handling"] != self.worker.assets.html_handling
            || assets["not_found_handling"] != self.worker.assets.not_found_handling
            || !matches!(assets["run_worker_first"], Value::Null | Value::Bool(false))
            || !matches!(assets["base_path"].as_str(), None | Some("/"))
        {
            return Err(conflict());
        }
        Ok(())
    }
}

fn asset_bindings(bindings: &Value) -> bool {
    bindings
        .as_array()
        .is_some_and(|v| v.iter().all(|b| b["type"] == "assets"))
}

fn deployment_version(active: &Value) -> Outcome<(&str, &str)> {
    let [version] = active["versions"]
        .as_array()
        .ok_or_else(malformed)?
        .as_slice()
    else {
        return Err(conflict());
    };
    if active["strategy"] != "percentage" || version["percentage"].as_f64() != Some(100.) {
        return Err(conflict());
    }
    let deployment = active["id"]
        .as_str()
        .filter(|s| uuid(s))
        .ok_or_else(malformed)?;
    let version = version["version_id"]
        .as_str()
        .filter(|s| uuid(s))
        .ok_or_else(malformed)?;
    Ok((deployment, version))
}

fn complete_list(v: &Value) -> Outcome<&[Value]> {
    let rows = v["result"].as_array().ok_or_else(malformed)?;
    let info = &v["result_info"];
    if !info.is_null()
        && (info["page"] != 1 || info["total_count"] != rows.len() || info["count"] != rows.len())
    {
        return Err(malformed());
    }
    Ok(rows)
}

#[derive(Clone, Copy)]
enum MailboxList {
    Rules,
    Addresses,
}

const MAILBOX_PAGE: usize = 50;
const MAILBOX_PAGES: u32 = 10;

/// The public contact address, only when Cloudflare Email Routing in the bound zone can route it.
fn mailbox_contact<'a>(p: &'a AutomationProject, target: &Target) -> Option<&'a str> {
    let contact = p.app.public_contact_email.as_deref()?;
    let (_, domain) = contact.rsplit_once('@')?;
    belongs(&domain.to_ascii_lowercase(), &target.zone).then_some(contact)
}

/// Read-only Email Routing check for the public contact address. `fetch` returns one
/// page of rows, or `None` when the read was refused. Destination addresses never
/// leave this function; the evidence reports counts only.
fn mailbox(
    contact: Option<&str>,
    blockers: &mut Vec<String>,
    mut fetch: impl FnMut(MailboxList, u32) -> Outcome<Option<Vec<Value>>>,
) -> Outcome<Value> {
    let Some(contact) = contact else {
        return Ok(json!({"status":"N/A"}));
    };
    let mut all = |list| -> Outcome<Option<Vec<Value>>> {
        let mut rows = Vec::new();
        for page in 1..=MAILBOX_PAGES {
            let Some(batch) = fetch(list, page)? else {
                return Ok(None);
            };
            if batch.len() > MAILBOX_PAGE {
                return Err(malformed());
            }
            let last = batch.len() < MAILBOX_PAGE;
            rows.extend(batch);
            if last {
                return Ok(Some(rows));
            }
        }
        Err(malformed())
    };
    let Some(rules) = all(MailboxList::Rules)? else {
        return Ok(json!({"contact":contact,"status":"NOT_VERIFIED",
            "reason":"Email Routing rules could not be read with this access."}));
    };
    let mut matched = 0;
    let mut enabled = 0;
    let mut destinations: Vec<String> = Vec::new();
    let mut other_action = false;
    for rule in &rules {
        let matchers = rule["matchers"].as_array().ok_or_else(malformed)?;
        if !matchers.iter().any(|m| {
            m["type"] == "literal"
                && m["field"] == "to"
                && m["value"]
                    .as_str()
                    .is_some_and(|v| v.eq_ignore_ascii_case(contact))
        }) {
            continue;
        }
        matched += 1;
        if rule["enabled"] != true {
            continue;
        }
        enabled += 1;
        for action in rule["actions"].as_array().ok_or_else(malformed)? {
            if action["type"] != "forward" {
                other_action = true;
                continue;
            }
            for to in action["value"].as_array().ok_or_else(malformed)? {
                let to = to.as_str().ok_or_else(malformed)?.to_ascii_lowercase();
                if !destinations.contains(&to) {
                    destinations.push(to);
                }
            }
        }
    }
    let mut evidence = json!({"contact":contact,"rules":matched,"enabled_rules":enabled,
        "destinations":destinations.len()});
    let status = if matched == 0 {
        "NOT_ROUTED"
    } else if enabled == 0 {
        blockers.push(format!(
            "The Email Routing rule for {contact} is disabled. Enable it in Cloudflare; Biner does not change mail routing."
        ));
        "DISABLED"
    } else if destinations.is_empty() {
        "OTHER_ACTION"
    } else {
        let Some(addresses) = all(MailboxList::Addresses)? else {
            evidence["status"] = json!("NOT_VERIFIED");
            evidence["reason"] =
                json!("Email Routing destination addresses could not be read with this access.");
            return Ok(evidence);
        };
        let mut confirmed = Vec::new();
        for address in &addresses {
            let email = address["email"].as_str().ok_or_else(malformed)?;
            if address["verified"].as_str().is_some_and(|v| !v.is_empty()) {
                confirmed.push(email.to_ascii_lowercase());
            }
        }
        let verified = destinations
            .iter()
            .filter(|d| confirmed.contains(d))
            .count();
        evidence["verified_destinations"] = json!(verified);
        if verified == destinations.len() && !other_action {
            "PASS"
        } else if verified == destinations.len() {
            "OTHER_ACTION"
        } else {
            blockers.push(format!(
                "A forwarding destination for {contact} is not verified. Confirm the Cloudflare verification email, then rerun status."
            ));
            "UNVERIFIED_DESTINATION"
        }
    };
    evidence["status"] = json!(status);
    Ok(evidence)
}

fn malformed() -> Failed {
    Failed::new(
        "cloudflare_response",
        "The Cloudflare v4 response is incomplete or inconsistent; verify list permissions and pagination before retrying.",
    )
}
fn conflict() -> Failed {
    Failed::blocked(
        "cloudflare_conflict",
        "Verify the active account and zone, a dedicated static Worker without traffic splits or other bindings, and exclusive production domain routing. Biner will not take over DNS or remove bindings.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
        import { defineConfig } from "cf/config";
        // No entrypoint
        export default defineConfig({
            worker: {
                name: 'orchard-web', compatibilityDate: "2026-10-11",
                domains:["orchard.example.org"], workersDev:false,
                assets:{ htmlHandling:"force-trailing-slash", notFoundHandling:"404-page", },
            },
        });"#;

    #[test]
    fn only_literal_single_domain_assets_workers() {
        assert_eq!(
            parse_config(CONFIG).unwrap().domains,
            ["orchard.example.org"]
        );
        for bad in [
            CONFIG.replace("'orchard-web'", "process.env.NAME"),
            CONFIG.replace("workersDev:false", "workersDev:true"),
            CONFIG.replace("name:", "entrypoint:'app.ts', name:"),
            CONFIG.replace("name:", "name:'other',name:"),
            CONFIG.replace("defineConfig({", "defineConfig(() => {"),
            CONFIG.replace("cf/config", "./config"),
            CONFIG.replace("domains:[", "domains:['other.example.org',"),
            CONFIG.replace("assets:{", "assets:{directory:'dist',"),
            format!("{CONFIG} fetch('https://example.org');"),
        ] {
            assert!(parse_config(&bad).is_err());
        }
        assert!(!belongs("myexample.org", "example.org"));
        assert!(!hostname("example.org@elsewhere.net"));
    }

    // Sanitized shapes from Cloudflare v4 Accounts/Get, Zones/Get, Workers/List,
    // Domains/List, Deployments/List and Versions/Get (cf 1.1.0 `schema workers`).
    pub(super) fn fixture() -> (Target, BTreeMap<String, Value>) {
        let target = Target {
            account: "a".repeat(32),
            zone_id: "b".repeat(32),
            zone: "example.org".into(),
            worker: parse_config(CONFIG).unwrap(),
        };
        let worker_id = "c".repeat(32);
        let account = format!("/accounts/{}", target.account);
        let zone = format!("/zones/{}", target.zone_id);
        let base = format!("{account}/workers");
        let script = format!("{base}/scripts/orchard-web");
        let version = "1a9a2eec-1234-1234-1234-123456780abc";
        let mut m = BTreeMap::new();
        m.insert(account, json!({"id":target.account}));
        m.insert(zone.clone(),json!({"id":target.zone_id,"account":{"id":target.account},"name":"example.org","status":"active"}));
        m.insert(
            format!("{base}/workers?order_by=name&order=asc&page=1&per_page=100"),
            json!([{"id":worker_id,"name":"orchard-web"}]),
        );
        m.insert(format!("{base}/domains"),json!([{"hostname":"orchard.example.org","service":"orchard-web","environment":"production","id":"d".repeat(32),"zone_id":target.zone_id,"zone_name":"example.org","enabled":true,"previews_enabled":false}]));
        m.insert(format!("{zone}/workers/routes"), json!([]));
        m.insert(
            format!("{zone}/dns_records?name=orchard.example.org"),
            json!([]),
        );
        m.insert(format!("{script}/subdomain"), json!({"enabled":false}));
        m.insert(format!("{script}/deployments"),json!({"deployments":[{"id":"01234567-aaaa-bbbb-cccc-0123456789ab","strategy":"percentage","versions":[{"version_id":version,"percentage":100}]}]}));
        m.insert(format!("{base}/workers/{worker_id}/versions/{version}"),json!({"id":version,"annotations":{"workers/message":"sensitive provider note"},"bindings":[],"assets":{"config":{"not_found_handling":"404-page","html_handling":"force-trailing-slash"}}}));
        (target, m)
    }
    use std::collections::BTreeMap;
    fn observe(target: &Target, m: &BTreeMap<String, Value>) -> Outcome<State> {
        target.discover(|p| {
            let body = m.get(p).expect("unexpected endpoint");
            let mut v = json!({"result":body,"success":true,"errors":[]});
            if let Some(rows) = body.as_array() {
                v["result_info"] = json!({"count":rows.len(),"total_count":rows.len(),"page":1});
            }
            Ok(v)
        })
    }

    #[test]
    fn scoped_existing_target_and_safe_new_domain() {
        let (target, mut m) = fixture();
        let state = observe(&target, &m).unwrap();
        assert!(state.domain_id.is_some());
        assert!(!serde_json::to_string(&state).unwrap().contains("sensitive"));
        for (k, v) in &mut m {
            if k.contains("workers?") || k.ends_with("/domains") {
                *v = json!([]);
            }
        }
        assert_eq!(observe(&target, &m).unwrap(), State::default());
        *m.iter_mut()
            .find(|(k, _)| k.contains("dns_records"))
            .unwrap()
            .1 = json!([{"name":"orchard.example.org"}]);
        assert_eq!(
            observe(&target, &m).unwrap_err().code,
            "cloudflare_conflict"
        );
    }

    #[test]
    fn route_hostnames_are_case_insensitive_and_label_scoped() {
        let (target, mut responses) = fixture();
        let path = format!("/zones/{}/workers/routes", target.zone_id);
        for route in ["https://ORCHARD.example.org/*", "*.EXAMPLE.ORG/*", "*/*"] {
            responses.insert(path.clone(), json!([{"pattern":route,"script":"other"}]));
            assert_eq!(
                observe(&target, &responses).unwrap_err().code,
                "cloudflare_conflict"
            );
        }
        responses.insert(
            path,
            json!([{"pattern":"chard.example.org/*","script":"other"}]),
        );
        assert!(observe(&target, &responses).unwrap().domain_id.is_some());
    }

    #[test]
    fn never_adopt_conflicting_resources_or_infer_absence_from_errors() {
        let (target, m) = fixture();
        for (selector, pointer, value) in [
            ("/zones/", "/account/id", json!("other")),
            ("/domains", "/0/service", json!("elsewhere")),
            (
                "/deployments",
                "/deployments/0/versions/0/percentage",
                json!(50),
            ),
            ("/versions/", "/id", json!("other")),
            ("/versions/", "/bindings", json!([{"type":"secret_text"}])),
            ("/versions/", "/bindings", Value::Null),
            ("/subdomain", "/enabled", json!(true)),
        ] {
            let mut changed = m.clone();
            let item = changed
                .iter_mut()
                .find(|(k, v)| k.contains(selector) && v.pointer(pointer).is_some())
                .unwrap()
                .1;
            *item.pointer_mut(pointer).unwrap() = value;
            assert_eq!(
                observe(&target, &changed).unwrap_err().code,
                "cloudflare_conflict"
            );
        }
        assert_eq!(
            target
                .discover(|_| Ok(json!({"success":false,"result":null,"errors":[{"code":10000}]})))
                .unwrap_err()
                .code,
            "cloudflare_access"
        );
    }
}
