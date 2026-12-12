use super::{
    Args, AsoReport, Client, Context, Failed, Outcome, Tool, bundle_id, evidence, history, invalid,
    live_id, mcp, normalize, storefront,
};
use crate::{operation, plan};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

const MAX_SNAPSHOT: usize = 2 * 1024 * 1024;
pub(super) const DAY: u64 = 86_400;
const MAX_CATALOG_TERMS: usize = 500;
const INTELLIGENCE_BATCH: usize = 10;
const MAX_TIME: u64 = 253_402_300_799; // 9999-12-31T23:59:59Z
pub(super) const DEPTH: u32 = 25;
const ORIGIN_PREFIX: &str = "OpenASO ";
const ORIGIN_SUFFIX: &str = " MCP / Apple public search (24h provider cache); popularity and difficulty are OpenASO estimates";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    schema_version: u8,
    pub(super) origin: String,
    pub(super) observed_at: u64,
    pub(super) storefront: String,
    pub(super) app_id: Option<String>,
    pub(super) keywords: Vec<Keyword>,
    pub(super) failed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) binding: Option<Binding>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub(super) bundle_id: String,
    requested: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Keyword {
    pub(super) term: String,
    pub(super) data_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) data_at_ms: Option<u64>,
    pub(super) fresh_at_observation: Option<bool>,
    pub(super) popularity: Option<u8>,
    pub(super) difficulty: Option<u8>,
    pub(super) results: Option<u32>,
    pub(super) snapshot_position: Option<u32>,
    pub(super) top_apps: Vec<String>,
    pub(super) rankings: Option<Vec<Competitor>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Competitor {
    pub(super) position: u32,
    pub(super) id: String,
    pub(super) name: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Index {
    query_sha256: String,
    snapshot_sha256: String,
}

#[derive(Clone, Copy)]
struct Query<'a> {
    country: &'a str,
    app: Option<&'a str>,
    bundle: Option<&'a str>,
    terms: &'a [String],
    rankings: bool,
}

fn query<'a>(
    ctx: &'a Context<'_>,
    country: &'a str,
    app: Option<&'a str>,
    terms: &'a [String],
    rankings: bool,
) -> Query<'a> {
    Query {
        country,
        app,
        bundle: ctx
            .p
            .app
            .bundle_id
            .as_deref()
            .filter(|id| rankings && app.is_some_and(live_id) && bundle_id(id)),
        terms,
        rankings,
    }
}

fn query_key(ctx: &Context<'_>, q: Query<'_>) -> Outcome<String> {
    plan::digest(&(
        1,
        mcp::VERSION,
        ctx.port,
        &ctx.p.app.slug,
        &ctx.p.app.bundle_id,
        q.app,
        q.country,
        q.terms,
        q.rankings,
    ))
}

impl Keyword {
    pub(super) fn fresh(&self, observed_at: u64, now: u64) -> bool {
        fresh(observed_at, now)
            && self.fresh_at_observation == Some(true)
            && self.data_at.is_some_and(|t| fresh(t, now))
    }

    pub(super) fn complete_top(&self, top: u32) -> bool {
        self.rankings.as_ref().is_some_and(|apps| {
            apps.len() >= top as usize || self.results == Some(apps.len() as u32)
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    scope: String,
    terms: BTreeMap<String, String>,
}

pub(super) struct Observation {
    pub(super) keyword: Keyword,
    pub(super) observed_at: u64,
    pub(super) snapshot_sha256: String,
    pub(super) reused: bool,
}

pub(super) struct Observations {
    pub(super) rows: BTreeMap<String, Observation>,
    pub(super) errors: Vec<Failed>,
}

impl Observations {
    fn merge(&mut self, snapshot: Snapshot, hash: &str, requested: &[String], reused: bool) {
        for k in snapshot.keywords {
            if requested.binary_search(&k.term).is_err() {
                continue;
            }
            let order = |k: &Keyword, at| (k.data_at_ms.or(k.data_at.map(|s| s * 1_000)), at);
            if self.rows.get(&k.term).is_none_or(|old| {
                order(&old.keyword, old.observed_at) <= order(&k, snapshot.observed_at)
            }) {
                self.rows.insert(
                    k.term.clone(),
                    Observation {
                        keyword: k,
                        observed_at: snapshot.observed_at,
                        snapshot_sha256: hash.to_owned(),
                        reused,
                    },
                );
            }
        }
    }
}

fn read_catalog(ctx: &Context<'_>, dir: &File, q: Query<'_>) -> Outcome<(String, Catalog)> {
    let scope = query_key(ctx, Query { terms: &[], ..q })?;
    let name = format!("intelligence-v1-{scope}.json");
    let catalog = match evidence::read_private(dir, &name, 256 * 1024) {
        Ok(bytes) => {
            let catalog: Catalog = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            if catalog.scope != scope
                || catalog.terms.len() > MAX_CATALOG_TERMS
                || catalog.terms.values().any(|hash| !evidence::sha256(hash))
            {
                return Err(invalid());
            }
            catalog
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Catalog {
            scope,
            terms: BTreeMap::new(),
        },
        Err(e) => return Err(e.into()),
    };
    Ok((name, catalog))
}

fn merge_catalog(
    dir: &File,
    q: Query<'_>,
    catalog: &Catalog,
    observations: &mut Observations,
    d: crate::operation::Deadline,
) -> Outcome {
    let mut groups: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for term in q.terms {
        if let Some(hash) = catalog.terms.get(term)
            && observations
                .rows
                .get(term)
                .is_none_or(|row| row.snapshot_sha256 != *hash)
        {
            groups.entry(hash).or_default().push(term.clone());
        }
    }
    for (hash, requested) in groups {
        d.left()?;
        let data = read_snapshot(dir, hash, mcp::VERSION)?;
        let mut terms: Vec<_> = data
            .keywords
            .iter()
            .map(|k| k.term.clone())
            .chain(data.failed.iter().cloned())
            .collect();
        terms.sort_unstable();
        check_scope(&data, &Query { terms: &terms, ..q })?;
        if requested
            .iter()
            .any(|term| !data.keywords.iter().any(|k| k.term == *term))
        {
            return Err(invalid());
        }
        observations.merge(data, hash, &requested, true);
    }
    Ok(())
}

fn indexed_snapshot(ctx: &Context<'_>, q: Query<'_>) -> Outcome<Option<(Snapshot, String)>> {
    let key = query_key(ctx, q)?;
    let index = ctx.dir.join(format!("index-{key}.json"));
    cached_snapshot(&index, &key, &q)?
        .map(|(data, path)| {
            let hash = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix("snapshot-"))
                .ok_or_else(invalid)?;
            Ok((data, hash.to_owned()))
        })
        .transpose()
}

#[derive(Default)]
pub(super) struct Session {
    client: Option<Client>,
    halted: Option<Failed>,
}

impl Session {
    pub(super) fn fetch<T>(
        &mut self,
        ctx: &Context<'_>,
        request: impl FnOnce(&mut Client) -> Outcome<T>,
    ) -> Outcome<T> {
        if let Some(error) = &self.halted {
            return Err(error.clone());
        }
        if self.client.is_none() {
            match Client::connect(ctx.port, ctx.dir, ctx.d) {
                Ok(client) => self.client = Some(client),
                Err(error) => {
                    self.halted = Some(error.clone());
                    return Err(error);
                }
            }
        }
        let result = request(self.client.as_mut().ok_or_else(invalid)?);
        if let Err(error) = &result
            && error.code != "unsupported_capability"
        {
            // The installed MCP contract does not classify per-tool Apple
            // outages/rate limits. Do not fan out after a rejected read.
            self.halted = Some(error.clone());
        }
        result
    }
}

/// Resolve one scoped lookup from private evidence first. Resume with only
/// unresolved terms; each committed snapshot reflects an actual observation.
pub(super) fn observations(
    ctx: &Context<'_>,
    country: &str,
    terms: &[String],
    ranked: bool,
    client: &mut Session,
    now: impl Fn() -> u64,
) -> Outcome<Observations> {
    let asc = ctx.p.asc_id();
    let q = query(ctx, country, asc.as_deref(), terms, ranked);
    let mut result = Observations {
        rows: BTreeMap::new(),
        errors: Vec::new(),
    };
    let stamp = now();
    let (index, mut catalog, missing) = {
        let _phase = crate::profile::phase("aso.intelligence_cache");
        let dir = evidence::open_dir(ctx.dir, 0o077)?;
        let (index, catalog) = read_catalog(ctx, &dir, q)?;
        if let Some((snapshot, hash)) = indexed_snapshot(ctx, q)? {
            result.merge(snapshot, &hash, terms, true);
        }
        merge_catalog(&dir, q, &catalog, &mut result, ctx.d)?;
        // Rankings contain the same core query plus a deeper ordered window.
        // A plain snapshot can never stand in for a ranking snapshot.
        if !ranked
            && terms.iter().any(|term| {
                !result
                    .rows
                    .get(term)
                    .is_some_and(|o| o.keyword.fresh(o.observed_at, stamp))
            })
        {
            let ranked_query = query(ctx, country, asc.as_deref(), terms, true);
            if let Some((snapshot, hash)) = indexed_snapshot(ctx, ranked_query)? {
                result.merge(snapshot, &hash, terms, true);
            }
            let (_, ranked_catalog) = read_catalog(ctx, &dir, ranked_query)?;
            merge_catalog(&dir, ranked_query, &ranked_catalog, &mut result, ctx.d)?;
        }
        let mut missing = Vec::new();
        for term in terms {
            let hit = result
                .rows
                .get(term)
                .is_some_and(|o| o.keyword.fresh(o.observed_at, stamp));
            crate::profile::cache(hit);
            if !hit {
                missing.push(term.clone());
            }
        }
        (index, catalog, missing)
    };
    let _phase = crate::profile::phase("aso.keyword_reads");
    for chunk in missing.chunks(INTELLIGENCE_BATCH) {
        let q = Query { terms: chunk, ..q };
        let data = match client.fetch(ctx, |c| explore(c, &q, &now, INTELLIGENCE_BATCH, true)) {
            Ok(data) => data,
            Err(error) => {
                result.errors.push(error);
                break;
            }
        };
        data.validate(q.rankings, q.terms)?;
        let key = query_key(ctx, q)?;
        let query_index = ctx.dir.join(format!("index-{key}.json"));
        let path = store(&query_index, key, &data)?;
        let hash = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|name| name.strip_prefix("snapshot-"))
            .ok_or_else(invalid)?;
        for keyword in &data.keywords {
            if keyword.fresh(data.observed_at, data.observed_at) {
                catalog.terms.insert(keyword.term.clone(), hash.to_owned());
            }
        }
        while catalog.terms.len() > MAX_CATALOG_TERMS {
            let obsolete = catalog
                .terms
                .keys()
                .find(|term| terms.binary_search(term).is_err())
                .cloned()
                .ok_or_else(invalid)?;
            catalog.terms.remove(&obsolete);
        }
        operation::save_receipt(&ctx.dir.join(&index), &catalog)?;
        let stop = data.keywords.is_empty();
        if !data.failed.is_empty() {
            result.errors.push(partial());
        }
        result.merge(data, hash, terms, false);
        if stop {
            break;
        }
    }
    Ok(result)
}

pub(super) fn collect(ctx: &Context<'_>, args: &Args, r: &mut AsoReport) -> Outcome {
    collect_with_clock(ctx, args, r, operation::now)
}

pub(super) fn collect_with_clock(
    ctx: &Context<'_>,
    args: &Args,
    r: &mut AsoReport,
    now: impl Fn() -> u64,
) -> Outcome {
    r.stage = "research_inputs";
    let export = args
        .export
        .as_deref()
        .map(|p| destination(&ctx.host.cwd, p, false))
        .transpose()?;
    let asc = ctx.p.asc_id();
    let query = query(
        ctx,
        &r.result.storefront,
        asc.as_deref(),
        &r.result.requested,
        args.rankings,
    );
    let key = query_key(ctx, query)?;
    let index = ctx.dir.join(format!("index-{key}.json"));
    r.stage = "research_cache";
    let reused = {
        let _phase = crate::profile::phase("aso.research_cache");
        cached(&index, &key, &query, now())?
    };
    crate::profile::cache(reused.is_some());
    let (data, path) = if let Some(cached) = reused {
        r.result.reused = true;
        cached
    } else {
        r.stage = "openaso_discovery";
        let mut client = Client::connect(ctx.port, ctx.dir, ctx.d)?;
        r.stage = "explore_keywords";
        let _phase = crate::profile::phase("aso.keyword_reads");
        let data = explore(&mut client, &query, now, 50, query.bundle.is_some())?;
        data.validate(query.rankings, query.terms)?;
        let path = store(&index, key, &data)?;
        (data, path)
    };
    r.artifact("aso_snapshot", &path);
    if let Some(path) = export {
        r.stage = "research_export";
        export_new(&path, |file| {
            serde_json::to_writer(file, &data).map_err(|_| invalid())
        })?;
        r.artifact("aso_export", &path);
    }
    r.stage = "research";
    r.text.push(format!(
        "{} · {} · observed {}{}",
        data.storefront,
        data.origin,
        data.observed_at,
        if r.result.reused {
            " (reused snapshot)"
        } else {
            ""
        }
    ));
    for k in &data.keywords {
        let score = |v: Option<u8>| v.map_or_else(|| "unavailable".into(), |n| n.to_string());
        r.text.push(format!(
            "{}: popularity {}, difficulty {}, snapshot rank {}, top apps: {}{}",
            k.term,
            score(k.popularity),
            score(k.difficulty),
            k.snapshot_position
                .map_or_else(|| "unavailable".into(), |n| n.to_string()),
            k.top_apps.join(", "),
            if k.fresh_at_observation == Some(true) {
                ""
            } else {
                " (stale or undated)"
            }
        ));
    }
    let incomplete = !data.failed.is_empty()
        || data
            .keywords
            .iter()
            .any(|k| k.fresh_at_observation != Some(true));
    r.result.research = Some(data);
    if incomplete {
        return Err(partial());
    }
    Ok(())
}

fn partial() -> Failed {
    Failed::blocked(
        "openaso_partial",
        "Some terms failed or returned stale or undated results. Inspect the report and retry after the OpenASO rate limit clears.",
    )
}

fn explore(
    client: &mut Client,
    q: &Query<'_>,
    now: impl FnOnce() -> u64,
    batch: usize,
    allow_ranking_rejection: bool,
) -> Outcome<Snapshot> {
    if q.rankings {
        client.require(Tool::Ranking)?;
    }
    let mut keywords = Vec::with_capacity(q.terms.len());
    let mut failed = Vec::new();
    for chunk in q.terms.chunks(batch) {
        let mut args = json!({"country":q.country,"terms":chunk,"refresh":false});
        if let Some(id) = q.app {
            args["app"] = json!(id);
        }
        let page = client.call(Tool::Explore, args)?;
        if page["country"] != q.country
            || match q.app {
                Some(id) => page["app"]["id"] != id,
                None => page.get("app").is_some(),
            }
        {
            return Err(invalid());
        }
        let mut pending: BTreeSet<_> = chunk.iter().map(String::as_str).collect();
        for row in page["keywords"].as_array().ok_or_else(invalid)? {
            let term = row["term"].as_str().ok_or_else(invalid)?;
            if !pending.remove(term) {
                return Err(invalid());
            }
            let mut keyword = keyword(row, q)?;
            if q.rankings {
                let response = match client.call(
                    Tool::Ranking,
                    json!({"country":q.country,"term":term,"limit":DEPTH}),
                ) {
                    Ok(response) => response,
                    // An explicit per-term rejection is missing evidence, not a
                    // reason to discard the other independently verified terms.
                    Err(e) if allow_ranking_rejection && e.code == "openaso_tool" => {
                        failed.push(keyword.term);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                keyword.rankings = Some(rankings(&response, &keyword, q, &row["updated"])?);
                if response["stale"].as_bool().ok_or_else(invalid)? {
                    keyword.fresh_at_observation = Some(false);
                }
            }
            keywords.push(keyword);
        }
        if let Some(errors) = page.get("failed") {
            for item in errors.as_array().ok_or_else(invalid)? {
                let term = item["term"].as_str().ok_or_else(invalid)?;
                if !pending.remove(term) || !item["error"].is_string() {
                    return Err(invalid());
                }
                failed.push(term.to_owned());
            }
        }
        if !pending.is_empty() {
            return Err(invalid());
        }
    }
    let observed_at = now();
    for k in &mut keywords {
        if k.fresh_at_observation.is_none() {
            k.fresh_at_observation = k.data_at.map(|t| fresh(t, observed_at));
        }
    }
    Ok(Snapshot {
        schema_version: 1,
        origin: format!("{ORIGIN_PREFIX}{}{ORIGIN_SUFFIX}", mcp::VERSION),
        observed_at,
        storefront: q.country.into(),
        app_id: q.app.map(str::to_owned),
        keywords,
        failed,
        binding: q.bundle.map(|id| Binding {
            bundle_id: id.to_owned(),
            requested: q.terms.to_vec(),
        }),
    })
}

fn optional_number<T: serde::de::DeserializeOwned>(row: &Value, key: &str) -> Outcome<Option<T>> {
    let n = row.get(key).ok_or_else(invalid)?;
    Option::deserialize(n).map_err(|_| invalid())
}

fn keyword(row: &Value, q: &Query<'_>) -> Outcome<Keyword> {
    let results: Option<u32> = optional_number(row, "results")?;
    let popularity: Option<u8> = optional_number(row, "popularity")?;
    let difficulty: Option<u8> = optional_number(row, "difficulty")?;
    let position = if q.app.is_some() {
        optional_number(row, "position")?
    } else if row.get("position").is_some() {
        return Err(invalid());
    } else {
        None
    };
    let apps = row["topApps"].as_array().ok_or_else(invalid)?;
    if apps.len() > 5
        || results.is_some_and(|n| apps.len() != n.min(5) as usize)
        || popularity.is_some_and(|n| !(5..=100).contains(&n))
        || difficulty.is_some_and(|n| n > 100)
        || position.is_some_and(|n| n == 0 || results.is_none_or(|count| n > count))
    {
        return Err(invalid());
    }
    let data_at_ms = data_time(row)?;
    Ok(Keyword {
        term: row["term"].as_str().ok_or_else(invalid)?.to_owned(),
        data_at: data_at_ms.map(|t| t / 1_000),
        data_at_ms,
        fresh_at_observation: None,
        popularity,
        difficulty,
        results,
        snapshot_position: position,
        top_apps: apps.iter().map(app_name).collect::<Outcome<_>>()?,
        rankings: None,
    })
}

pub(super) fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}

fn app_name(v: &Value) -> Outcome<String> {
    v.as_str()
        .filter(|s| valid_name(s))
        .map(str::to_owned)
        .ok_or_else(invalid)
}

fn rankings(row: &Value, k: &Keyword, q: &Query<'_>, updated: &Value) -> Outcome<Vec<Competitor>> {
    let apps = row["apps"].as_array().ok_or_else(invalid)?;
    if row["country"] != q.country
        || row["term"] != k.term
        || row.get("updated") != Some(updated)
        || apps.len() > DEPTH as usize
        || optional_number::<u32>(row, "results")? != k.results
        || optional_number::<u8>(row, "popularity")? != k.popularity
        || optional_number::<u8>(row, "difficulty")? != k.difficulty
    {
        return Err(invalid());
    }
    let competitors: Vec<_> = apps
        .iter()
        .map(|a| {
            Ok(Competitor {
                position: a["position"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(invalid)?,
                id: a["id"].as_str().ok_or_else(invalid)?.to_owned(),
                name: app_name(&a["name"])?,
            })
        })
        .collect::<Outcome<_>>()?;
    if !valid_rankings(&competitors, k, q.app) {
        return Err(invalid());
    }
    Ok(competitors)
}

fn valid_rankings(apps: &[Competitor], k: &Keyword, app: Option<&str>) -> bool {
    let mut seen = BTreeSet::new();
    apps.len() <= DEPTH as usize
        && k.results
            .is_none_or(|n| apps.len() == n.min(DEPTH) as usize)
        && k.snapshot_position
            .is_none_or(|n| n > DEPTH || n as usize <= apps.len())
        && apps.iter().enumerate().all(|(i, a)| {
            a.position == (i + 1) as u32
                && live_id(&a.id)
                && seen.insert(a.id.as_str())
                && valid_name(&a.name)
                && (app == Some(a.id.as_str())) == (k.snapshot_position == Some(a.position))
        })
}

pub(super) fn fresh(t: u64, now: u64) -> bool {
    now.checked_sub(t).is_some_and(|age| age < DAY)
}

fn data_time(row: &Value) -> Outcome<Option<u64>> {
    timestamp(row, "updated")
}

pub(super) fn timestamp(row: &Value, key: &str) -> Outcome<Option<u64>> {
    match row.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => utc(s).map(Some).ok_or_else(invalid),
        _ => Err(invalid()),
    }
}

// OpenASO emits JS Date.toISOString(), always UTC with three fractional digits.
fn utc(s: &str) -> Option<u64> {
    if s.len() != 24
        || !s.bytes().zip(b"0000-00-00T00:00:00.000Z").all(|(v, f)| {
            if *f == b'0' {
                v.is_ascii_digit()
            } else {
                v == *f
            }
        })
    {
        return None;
    }
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    tm.tm_year = s[0..4].parse::<i32>().ok()? - 1900;
    tm.tm_mon = s[5..7].parse::<i32>().ok()? - 1;
    tm.tm_mday = s[8..10].parse().ok()?;
    tm.tm_hour = s[11..13].parse().ok()?;
    tm.tm_min = s[14..16].parse().ok()?;
    tm.tm_sec = s[17..19].parse().ok()?;
    let fields = |v: &libc::tm| {
        (
            v.tm_year, v.tm_mon, v.tm_mday, v.tm_hour, v.tm_min, v.tm_sec,
        )
    };
    let original = fields(&tm);
    let epoch = unsafe { libc::timegm(&mut tm) };
    if epoch < 0 || fields(&tm) != original {
        None
    } else {
        Some(epoch as u64 * 1_000 + s[20..23].parse::<u64>().ok()?)
    }
}

fn cached(path: &Path, key: &str, q: &Query<'_>, now: u64) -> Outcome<Option<(Snapshot, PathBuf)>> {
    let data = cached_snapshot(path, key, q)?;
    Ok(data.filter(|(snapshot, _)| {
        snapshot.failed.is_empty()
            && fresh(snapshot.observed_at, now)
            && snapshot
                .keywords
                .iter()
                .all(|k| k.fresh(snapshot.observed_at, now))
    }))
}

fn cached_snapshot(path: &Path, key: &str, q: &Query<'_>) -> Outcome<Option<(Snapshot, PathBuf)>> {
    let dir = evidence::open_dir(path.parent().ok_or_else(invalid)?, 0o077)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(invalid)?;
    let bytes = match evidence::read_private(&dir, name, 64 * 1024) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let index: Index = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if index.query_sha256 != key {
        return Err(invalid());
    }
    let data = read_snapshot(&dir, &index.snapshot_sha256, mcp::VERSION)?;
    check_scope(&data, q)?;
    Ok(Some((
        data,
        path.with_file_name(snapshot_name(&index.snapshot_sha256)),
    )))
}

fn check_scope(data: &Snapshot, q: &Query<'_>) -> Outcome {
    if data.storefront != q.country
        || data.app_id.as_deref() != q.app
        || data
            .binding
            .as_ref()
            .is_some_and(|b| Some(b.bundle_id.as_str()) != q.bundle)
    {
        return Err(invalid());
    }
    data.validate(q.rankings, q.terms)
}

fn snapshot_name(hash: &str) -> String {
    format!("snapshot-{hash}.json")
}

pub(super) fn read_snapshot(dir: &File, hash: &str, source: &str) -> Outcome<Snapshot> {
    if !evidence::sha256(hash) {
        return Err(invalid());
    }
    let bytes = evidence::read_private(dir, &snapshot_name(hash), MAX_SNAPSHOT)?;
    if plan::hash(&bytes) != hash {
        return Err(invalid());
    }
    let data: Snapshot = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if data.schema_version != 1
        || data
            .origin
            .strip_prefix(ORIGIN_PREFIX)
            .and_then(|s| s.strip_suffix(ORIGIN_SUFFIX))
            != Some(source)
        || !(1..=MAX_TIME).contains(&data.observed_at)
        || storefront(&data.storefront).as_ref().ok() != Some(&data.storefront)
        || data.app_id.as_deref().is_some_and(|app| !live_id(app))
    {
        return Err(invalid());
    }
    Ok(data)
}

impl Snapshot {
    pub(super) fn validate_bound(&self) -> Outcome<&Binding> {
        let binding = self.binding.as_ref().ok_or_else(invalid)?;
        self.validate(true, &binding.requested)?;
        Ok(binding)
    }

    fn validate(&self, ranked: bool, requested: &[String]) -> Outcome {
        if !(1..=MAX_TIME).contains(&self.observed_at)
            || requested.is_empty()
            || requested.len() > 100
            || requested.windows(2).any(|pair| pair[0] >= pair[1])
            || requested.iter().any(|term| {
                term.is_empty()
                    || term.encode_utf16().count() > 100
                    || term.chars().any(char::is_control)
                    || normalize(term) != *term
            })
            || self.keywords.len() + self.failed.len() != requested.len()
            || self.binding.as_ref().is_some_and(|b| {
                !ranked
                    || self.app_id.is_none()
                    || !bundle_id(&b.bundle_id)
                    || b.requested != requested
            })
        {
            return Err(invalid());
        }
        let mut pending: BTreeSet<_> = requested.iter().map(String::as_str).collect();
        let bound = self.binding.is_some();
        for k in &self.keywords {
            if !pending.remove(k.term.as_str())
                || k.data_at.is_some_and(|t| t > MAX_TIME)
                || (bound || k.data_at_ms.is_some()) && k.data_at_ms.map(|t| t / 1_000) != k.data_at
                || match k.fresh_at_observation {
                    None => k.data_at.is_some(),
                    Some(true) => k.data_at.is_none_or(|t| !fresh(t, self.observed_at)),
                    Some(false) => false,
                }
                || k.top_apps.len() > 5
                || k.results
                    .is_some_and(|n| k.top_apps.len() != n.min(5) as usize)
                || k.top_apps.iter().any(|s| !valid_name(s))
                || k.popularity.is_some_and(|n| !(5..=100).contains(&n))
                || k.difficulty.is_some_and(|n| n > 100)
                || k.snapshot_position.is_some_and(|n| {
                    self.app_id.is_none() || n == 0 || k.results.is_none_or(|total| n > total)
                })
                || k.rankings.is_some() != ranked
                || k.rankings
                    .as_ref()
                    .is_some_and(|apps| !valid_rankings(apps, k, self.app_id.as_deref()))
            {
                return Err(invalid());
            }
        }
        if self
            .failed
            .iter()
            .any(|term| !pending.remove(term.as_str()))
            || !pending.is_empty()
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn store(index: &Path, key: String, data: &Snapshot) -> Outcome<PathBuf> {
    let bytes = serde_json::to_vec(data).map_err(|_| invalid())?;
    if bytes.len() > MAX_SNAPSHOT {
        return Err(Failed::new(
            "openaso_snapshot",
            "Snapshot exceeds 2 MiB. Request fewer keywords.",
        ));
    }
    let hash = plan::hash(&bytes);
    let path = index.with_file_name(snapshot_name(&hash));
    let dir = index.parent().ok_or_else(invalid)?;
    evidence::persist(dir, &path, &bytes)?;
    if data.binding.is_some() {
        history::record(dir, data, &hash)?;
    }
    operation::save_receipt(
        index,
        &Index {
            query_sha256: key,
            snapshot_sha256: hash,
        },
    )?;
    Ok(path)
}

pub(super) fn destination(cwd: &Path, path: &Path, markdown: bool) -> Outcome<PathBuf> {
    let bad = || {
        Failed::new(
            "openaso_export",
            if markdown {
                "Choose a new .json or .md path with an existing, owned, non-shared parent; avoid symlinks and traversal."
            } else {
                "Choose a new .json path with an existing, owned, non-shared parent; avoid symlinks and traversal."
            },
        )
    };
    let path = cwd.join(path);
    let parent = path.parent().ok_or_else(bad)?;
    let meta = parent.symlink_metadata()?;
    if !meta.is_dir()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o022 != 0
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || parent.canonicalize()? != parent
        || path
            .extension()
            .is_none_or(|s| !(s == "json" || markdown && s == "md"))
        || !matches!(path.symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound)
    {
        return Err(bad());
    }
    Ok(path)
}

pub(super) fn export_new(path: &Path, write: impl FnOnce(&mut File) -> Outcome) -> Outcome {
    let parent = path.parent().ok_or_else(invalid)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    write(tmp.as_file_mut())?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn reuse_requires_both_fresh_observation_and_fresh_provider_data() {
        let base = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let index = base.path().join("index.json");
        let terms = ["tea".to_string()];
        let q = Query {
            country: "US",
            app: None,
            bundle: None,
            terms: &terms,
            rankings: false,
        };
        let ms = utc("2024-02-29T00:00:00.999Z").unwrap();
        assert_eq!(ms, 1_709_164_800_999);
        assert!(utc("2023-02-29T00:00:00.999Z").is_none());
        let t = ms / 1_000;
        let data = Snapshot {
            schema_version: 1,
            origin: format!("{ORIGIN_PREFIX}{}{ORIGIN_SUFFIX}", mcp::VERSION),
            observed_at: t + 150,
            storefront: "US".into(),
            app_id: None,
            binding: None,
            failed: vec![],
            keywords: vec![Keyword {
                term: "tea".into(),
                data_at: Some(t),
                data_at_ms: None,
                fresh_at_observation: Some(true),
                popularity: Some(17),
                difficulty: Some(20),
                results: Some(0),
                snapshot_position: None,
                top_apps: vec![],
                rankings: None,
            }],
        };
        let path = store(&index, "key".into(), &data).unwrap();
        assert!(cached(&index, "key", &q, t + DAY - 1).unwrap().is_some());
        assert!(cached(&index, "key", &q, t + DAY).unwrap().is_none());
        assert!(cached(&index, "key", &q, t + 149).unwrap().is_none());
        assert!(cached(&index, "other", &q, t + 300).is_err());
        std::fs::write(&path, b"{}").unwrap();
        assert!(cached(&index, "key", &q, t + 300).is_err());
        assert!(store(&index, "key".into(), &data).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"{}");
    }

    #[test]
    fn cache_read_rechecks_old_unbound_rankings_even_when_expired() {
        let base = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let index = base.path().join("index.json");
        let terms = ["tea".to_owned()];
        let q = Query {
            country: "GB",
            app: Some("123456700"),
            bundle: Some("org.example.fixture"),
            terms: &terms,
            rankings: true,
        };
        let mut data = Snapshot {
            schema_version: 1,
            origin: format!("{ORIGIN_PREFIX}{}{ORIGIN_SUFFIX}", mcp::VERSION),
            observed_at: 20,
            storefront: "GB".into(),
            app_id: q.app.map(str::to_owned),
            binding: None,
            failed: vec![],
            keywords: vec![Keyword {
                term: "tea".into(),
                data_at: Some(19),
                data_at_ms: None,
                fresh_at_observation: Some(true),
                popularity: None,
                difficulty: None,
                results: Some(1),
                snapshot_position: Some(1),
                top_apps: vec!["Example".into()],
                rankings: Some(vec![Competitor {
                    position: 1,
                    id: "123456700".into(),
                    name: "Example".into(),
                }]),
            }],
        };
        store(&index, "key".into(), &data).unwrap();
        assert!(cached(&index, "key", &q, 21).unwrap().is_some());
        assert!(!base.path().join("history").exists());
        // Hash and query index are self-consistent, but the Apple identity is not.
        data.keywords[0].rankings.as_mut().unwrap()[0].id = "123456701".into();
        store(&index, "key".into(), &data).unwrap();
        assert!(cached(&index, "key", &q, DAY + 21).is_err());
    }

    #[test]
    fn export_is_private_noclobber_and_does_not_follow_links() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().canonicalize().unwrap();
        let dest = destination(&root, Path::new("result.json"), false).unwrap();
        let data = Snapshot {
            schema_version: 1,
            origin: format!("{ORIGIN_PREFIX}{}{ORIGIN_SUFFIX}", mcp::VERSION),
            observed_at: 100,
            storefront: "GB".into(),
            app_id: None,
            binding: None,
            keywords: vec![],
            failed: vec!["term".into()],
        };
        let write = |file: &mut File| serde_json::to_writer(file, &data).map_err(|_| invalid());
        export_new(&dest, write).unwrap();
        assert_eq!(dest.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(export_new(&dest, write).is_err());
        assert!(destination(&root, &dest, false).is_err());
        std::os::unix::fs::symlink(&root, root.join("link")).unwrap();
        assert!(destination(&root, Path::new("link/other.json"), false).is_err());
        assert!(destination(&root, Path::new("../other.json"), false).is_err());
    }
}
