//! OpenASO research, local ranking history and separately approved tracking.
mod evidence;
mod history;
mod intelligence;
mod mcp;
mod research;
#[cfg(test)]
mod tests;

use crate::{
    build::{self, BuildHost},
    config::{self, AutomationProject, Service},
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    plan,
};
use mcp::{Client, Tool, invalid};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    keywords: Vec<String>,
    tracked_app: Option<String>,
    relevance: BTreeMap<String, BTreeMap<String, u8>>,
    non_brand_keywords: BTreeMap<String, Vec<String>>,
    scoring: intelligence::Scoring,
}

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    /// Comma-separated keywords, replacing [aso].keywords (1–100 terms).
    #[arg(long, value_name = "CSV")]
    keywords: Option<String>,
    /// OpenASO storefront, e.g. US, ID, GB (defaults to studio policy or US).
    #[arg(long, value_name = "CC")]
    storefront: Option<String>,
    /// Include up to 25 ranked apps per keyword, beyond the top-five preview.
    #[arg(long, conflicts_with = "track")]
    rankings: bool,
    /// Compare saved ranking observations locally; never contact OpenASO.
    #[arg(long, conflicts_with_all = ["rankings", "export", "track", "plan", "auth", "execute", "approve", "opportunities", "competitors", "compare_storefronts", "metadata_audit"])]
    history: bool,
    /// Review keyword opportunities with explicit relevance and comparable local rank changes.
    #[arg(long, conflicts_with = "track")]
    opportunities: bool,
    /// Scorecards for up to 10 explicitly selected public ASC app IDs.
    #[arg(long, value_name = "CSV", conflicts_with = "track")]
    competitors: Option<String>,
    /// Compare exactly two or three OpenASO storefronts without pooling their data.
    #[arg(long, value_name = "CSV", conflicts_with_all = ["storefront", "track"])]
    compare_storefronts: Option<String>,
    /// Audit approved local ASC metadata for one explicit locale and storefront without network access.
    #[arg(long, value_name = "LOCALE", requires = "storefront", conflicts_with_all = ["opportunities", "competitors", "compare_storefronts", "rankings", "track"])]
    metadata_audit: Option<String>,
    /// Export to a new private .json file (or .md for an intelligence report); never overwrite.
    #[arg(long, value_name = "PATH", conflicts_with = "track")]
    export: Option<PathBuf>,
    /// Plan adding keywords to one already tracked app, instead of research.
    #[arg(long)]
    track: bool,
    /// Plan only (default with --track); no MCP access unless --auth is set.
    #[arg(long, requires = "track", conflicts_with = "execute")]
    plan: bool,
    /// Read tracked apps and keywords from local OpenASO to prepare a diff.
    #[arg(long, requires = "track", conflicts_with = "execute")]
    auth: bool,
    /// Reconcile the exact tracking plan; additions require --approve.
    #[arg(long, requires = "track")]
    execute: bool,
    /// SHA-256 from a matching --track --plan --auth report.
    #[arg(long, value_name = "SHA256", requires = "execute")]
    approve: Option<String>,
}

#[derive(Default, Serialize)]
struct ResultFields {
    storefront: String,
    requested: Vec<String>,
    tracked_app_id: Option<String>,
    additions: Vec<String>,
    approval_digest: Option<String>,
    verified_at: Option<u64>,
    blockers: Vec<String>,
    reused: bool,
    research: Option<research::Snapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history: Option<Vec<history::Row>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    partial: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    intelligence: Option<intelligence::Brief>,
}

type AsoReport = Report<ResultFields>;
pub(crate) fn readiness(host: &BuildHost, d: Deadline) -> Outcome {
    let port = config::openaso_port(Some(&host.home))
        .map_err(|()| Failed::blocked("openaso_port", "Verify the OpenASO MCP port."))?;
    Client::connect(port, &std::env::temp_dir(), d)?.require(Tool::Explore)
}

pub(crate) fn run(args: Args) -> u8 {
    AsoReport::perform("aso", &args.common, |report, d| {
        let (host, p) = {
            let _phase = crate::profile::phase("aso.project");
            let host = plan::host()?;
            let p = config::automation(args.common.project.as_deref(), &host)?;
            (host, p)
        };
        report.project_path = Some(build::path_text(&p.root));
        if args.track && args.execute {
            let _lock = plan::lock(&host, &p.root)?;
            let _target = plan::target_lock(&host, &p.root, "openaso")?;
            let fresh = config::automation(Some(&p.root), &host)?;
            if fresh.root != p.root {
                return Err(Failed::blocked(
                    "stale_plan",
                    "Project identity changed. Plan again.",
                ));
            }
            return perform(&host, &fresh, &args, d, report);
        }
        if args.track {
            report.status = "PLANNED";
            if let Err(e) = perform(&host, &p, &args, d, report) {
                if !e.blocked {
                    return Err(e);
                }
                report.text.push(e.message.clone());
                report.result.blockers.push(e.message);
            }
            Ok(())
        } else {
            perform(&host, &p, &args, d, report)
        }
    })
}

fn perform(
    host: &BuildHost,
    p: &AutomationProject,
    args: &Args,
    d: Deadline,
    r: &mut AsoReport,
) -> Outcome {
    if args.compare_storefronts.is_none() {
        r.result.storefront = storefront(
            args.storefront
                .as_deref()
                .or(p.studio.primary_research_storefront.as_deref())
                .unwrap_or("US"),
        )?;
    }
    r.result.requested = match &args.keywords {
        Some(csv) => terms(csv.split(','))?,
        None if args.metadata_audit.is_some() && p.spec.aso.keywords.is_empty() => Vec::new(),
        None => terms(p.spec.aso.keywords.iter().map(String::as_str))?,
    };
    if args.history {
        let _phase = crate::profile::phase("aso.history");
        return history::show(host, p, d, r);
    }
    if let Some(locale) = &args.metadata_audit {
        return intelligence::metadata(host, p, locale, args, d, r);
    }
    let intelligence = intelligence::Selection::new(args, &r.result.storefront, p)?;
    if p.disabled(Service::OpenAso) {
        return Err(Failed::blocked(
            "openaso_disabled",
            "Enable openaso in the app integrations before querying or tracking.",
        ));
    }
    let asc = p.asc_id();
    if asc.as_deref().is_some_and(|id| !live_id(id)) {
        return Err(Failed::blocked(
            "openaso_app",
            "Set the exact numeric ASC app ID (at least six digits) or omit it for prelaunch research.",
        ));
    }
    if args.track {
        r.stage = "tracking_plan";
        selector(asc.as_deref(), p.spec.aso.tracked_app.as_deref())?;
        if !args.auth && !args.execute {
            return Err(Failed::blocked(
                "openaso_discovery",
                "Run aso --track --plan --auth with the same keywords and storefront to check the target and missing terms.",
            ));
        }
    }
    let port = config::openaso_port(Some(&host.home)).map_err(|()| {
        Failed::blocked(
            "openaso_port",
            "Verify the saved port in OpenASO MCP Server settings.",
        )
    })?;
    let dir = plan::dir(host, &p.root, "aso")?;
    let context = Context {
        host,
        p,
        dir: &dir,
        port,
        d,
    };
    if args.track {
        let _phase = crate::profile::phase("aso.tracking");
        tracking(&context, args, r)
    } else if let Some(selection) = intelligence {
        intelligence::run(&context, args, selection, r)
    } else {
        research::collect(&context, args, r)
    }
}

struct Context<'a> {
    host: &'a BuildHost,
    p: &'a AutomationProject,
    dir: &'a Path,
    port: u16,
    d: Deadline,
}

fn storefront(value: &str) -> Outcome<String> {
    // OpenASO v0.7.0 src/shared/countries.ts, not the distribution locale list.
    const CODES: &str = "US GB CA AU NZ IE DE FR ES IT NL BE CH AT PT SE NO DK FI PL CZ GR HU RO UA RU TR IL SA AE EG NG ZA IN PK JP KR CN HK TW SG MY TH ID PH VN BR MX AR CL CO";
    let value = value.to_ascii_uppercase();
    if CODES.split_ascii_whitespace().any(|v| v == value) {
        Ok(value)
    } else {
        Err(Failed::new(
            "openaso_storefront",
            "Use an OpenASO 0.7.0 storefront code, e.g. US, ID or GB.",
        ))
    }
}

// Match normalizeTerm and JS string length in OpenASO v0.7.0.
fn normalize(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c == '\u{feff}')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn terms<'a>(input: impl Iterator<Item = &'a str>) -> Outcome<Vec<String>> {
    let mut result = BTreeSet::new();
    for (i, raw) in input.take(101).enumerate() {
        let term = normalize(raw);
        if i >= 100
            || term.is_empty()
            || raw.chars().any(char::is_control)
            || term.encode_utf16().count() > 100
        {
            return Err(Failed::new(
                "openaso_terms",
                "Use 1–100 nonempty keywords, each at most 100 UTF-16 units, without control characters.",
            ));
        }
        result.insert(term);
    }
    if result.is_empty() {
        return Err(Failed::blocked(
            "openaso_keywords",
            "Supply --keywords or [aso].keywords.",
        ));
    }
    Ok(result.into_iter().collect())
}

fn live_id(s: &str) -> bool {
    (6..=32).contains(&s.len()) && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
}

fn bundle_id(s: &str) -> bool {
    s.len() <= 255
        && s.contains('.')
        && s.split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn placeholder(s: &str) -> bool {
    s.strip_prefix("tmp_").is_some_and(|id| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

#[derive(Clone, Copy)]
enum Selector<'a> {
    Live(&'a str),
    Placeholder(&'a str),
}
fn selector<'a>(asc: Option<&'a str>, tracked: Option<&'a str>) -> Outcome<Selector<'a>> {
    match (asc, tracked) {
        (Some(id), None) if live_id(id) => Ok(Selector::Live(id)),
        (None, Some(id))
            if !id.trim().is_empty() && id.len() <= 128 && !id.chars().any(char::is_control) =>
        {
            Ok(Selector::Placeholder(id))
        }
        _ => Err(Failed::blocked(
            "openaso_target",
            "Use the app's ASC app ID or, before it exists, set [aso].tracked_app to one exact unreleased OpenASO ID or unique name, not both.",
        )),
    }
}

struct State {
    id: String,
    tracked: BTreeSet<String>,
}

fn read_state(client: &mut Client, target: Selector<'_>, country: &str) -> Outcome<State> {
    let apps = client.call(Tool::Apps, json!({}))?;
    let mut candidates = apps["apps"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter(|app| match target {
            Selector::Live(id) => app["id"] == id,
            Selector::Placeholder(id) if placeholder(id) => app["id"] == id,
            Selector::Placeholder(name) => app["name"] == name,
        });
    let mismatch = || {
        Failed::blocked(
            "openaso_target",
            "Verify one matching tracked app and its default storefront in OpenASO. Use the exact placeholder ID for ambiguous names.",
        )
    };
    let app = candidates.next().ok_or_else(mismatch)?;
    let id = app["id"].as_str().ok_or_else(invalid)?;
    let temporary = matches!(target, Selector::Placeholder(_));
    if candidates.next().is_some()
        || app["country"] != country
        || app["unreleased"] != temporary
        || (temporary && !placeholder(id))
        || apps["apps"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .filter(|v| v["id"] == id)
            .count()
            != 1
    {
        return Err(mismatch());
    }
    let rows = client.call(
        Tool::Tracked,
        json!({"app":id,"country":country,"scope":"tracked","limit":1000}),
    )?;
    let n = rows["total"].as_u64().ok_or_else(invalid)?;
    let keywords = rows["keywords"].as_array().ok_or_else(invalid)?;
    if n > 1000 {
        return Err(Failed::blocked(
            "openaso_limit",
            "OpenASO exposes at most 1,000 tracked keywords per storefront. Reconcile this larger set directly in OpenASO.",
        ));
    }
    if rows["app"]["id"] != id
        || rows["country"] != country
        || rows["scope"] != "tracked"
        || n != keywords.len() as u64
        || app["keywords"] != n
    {
        return Err(invalid());
    }
    let mut tracked = BTreeSet::new();
    for row in keywords {
        let term = row["term"].as_str().ok_or_else(invalid)?;
        if term.is_empty() || normalize(term) != term || !tracked.insert(term.to_owned()) {
            return Err(invalid());
        }
    }
    Ok(State {
        id: id.to_owned(),
        tracked,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    schema_version: u8,
    approval_digest: String,
    app_id: String,
    storefront: String,
    expected: String,
    verified_at: Option<u64>,
}

fn unresolved() -> Failed {
    Failed::blocked(
        "mutation_unresolved",
        "OpenASO additions have not been verified exactly. Inspect the tracked terms in OpenASO and re-run the same --track --execute for read-back; do not replay the write.",
    )
}

fn reconcile(path: &Path, state: &State, country: &str, execute: bool) -> Outcome<Option<String>> {
    let mut prior = match operation::read_receipt::<Intent>(path) {
        Ok(prior) => prior,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if prior.schema_version != 1 || prior.app_id != state.id || prior.storefront != country {
        return Err(unresolved());
    }
    if prior.verified_at.is_none() {
        if prior.expected != plan::digest(&state.tracked)? {
            return Err(unresolved());
        }
        if execute {
            prior.verified_at = Some(operation::now());
            operation::save_receipt(path, &prior)?;
        }
    }
    Ok(Some(prior.approval_digest))
}

fn tracking(ctx: &Context<'_>, args: &Args, r: &mut AsoReport) -> Outcome {
    r.stage = "openaso_discovery";
    let mut client = Client::connect(ctx.port, ctx.dir, ctx.d)?;
    let asc = ctx.p.asc_id();
    let target = selector(asc.as_deref(), ctx.p.spec.aso.tracked_app.as_deref())?;
    let country = &r.result.storefront;
    let before = read_state(&mut client, target, country)?;
    r.result.tracked_app_id = Some(before.id.clone());
    let path = ctx.dir.join(format!(
        "tracking-{}.json",
        plan::digest(&(&before.id, country))?
    ));
    let last_approval = reconcile(&path, &before, country, args.execute)?;
    r.result.verified_at = Some(operation::now());
    let additions = &mut r.result.additions;
    additions.extend(
        r.result
            .requested
            .iter()
            .filter(|term| !before.tracked.contains(*term))
            .cloned(),
    );
    r.stage = "tracking_plan";
    if additions.is_empty() {
        r.text.push(format!(
            "{}: all requested terms are already tracked in {country}.",
            before.id
        ));
        return Ok(());
    }
    if before.tracked.len() + additions.len() > 1000 {
        return Err(Failed::blocked(
            "openaso_limit",
            "Reduce the additions to keep the tracked set verifiable within 1,000 terms.",
        ));
    }
    client.require(Tool::Add)?;
    let prior = plan::digest(&before.tracked)?;
    let mut expected = before.tracked;
    expected.extend(additions.iter().cloned());
    let expected_digest = plan::digest(&expected)?;
    let action = json!({"method":"add_keywords","version":mcp::VERSION,"port":ctx.port,
        "bundle":ctx.p.app.bundle_id,"slug":ctx.p.app.slug,"app":before.id,"selector":ctx.p.spec.aso.tracked_app,
        "country":country,"requested":r.result.requested,"additions":additions,"before":prior,"after":expected_digest,
        "prior_approval":last_approval});
    r.text.push(format!(
        "{} ({country}): add {}",
        before.id,
        additions.join(", ")
    ));
    let digest = plan::authorize(
        ctx.host,
        &ctx.p.root,
        "aso",
        &action,
        args.approve.as_deref(),
        args.execute,
    )?;
    r.result.approval_digest = Some(digest.clone());
    if !args.execute {
        r.text.push(format!(
            "To approve these additions, repeat with --track --execute --approve {digest}."
        ));
        return Ok(());
    }
    let mut intent = Intent {
        schema_version: 1,
        approval_digest: digest,
        app_id: before.id,
        storefront: country.clone(),
        expected: expected_digest,
        verified_at: None,
    };
    ctx.d.left()?;
    r.stage = "add_keywords";
    operation::save_receipt(&path, &intent)?;
    r.result.verified_at = None;
    let ack = client.call(
        Tool::Add,
        json!({"app":intent.app_id,"country":country,"terms":additions}),
    );
    r.stage = "tracking_readback";
    // An interrupted response is not permission to send the mutation again.
    let after = read_state(&mut client, target, country).map_err(|_| unresolved())?;
    if after.id != intent.app_id || after.tracked != expected {
        return Err(unresolved());
    }
    if !ack.as_ref().is_ok_and(|v| {
        v["app"]["id"] == intent.app_id
            && v["country"] == *country
            && v["added"] == additions.len() as u64
            && v.get("failed").is_none()
    }) {
        r.text.push(
            "Add response was inconclusive; the exact tracked set was verified by fresh read-back."
                .into(),
        );
    }
    intent.verified_at = Some(operation::now());
    operation::save_receipt(&path, &intent)?;
    r.result.verified_at = intent.verified_at;
    r.text
        .push("Verified the complete tracked set in OpenASO.".into());
    Ok(())
}
