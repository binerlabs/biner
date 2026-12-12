use super::{Args, AsoReport, Client, Context, Failed, Outcome, Tool, invalid, live_id, mcp};
use crate::{build, operation, plan};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

const MAX_SNAPSHOT: usize = 2 * 1024 * 1024;
const DAY: u64 = 86_400;
const ORIGIN: &str = "OpenASO 0.7.0 MCP / Apple public search (24h provider cache); popularity and difficulty are OpenASO estimates";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    schema_version: u8,
    origin: String,
    observed_at: u64,
    storefront: String,
    app_id: Option<String>,
    keywords: Vec<Keyword>,
    failed: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Keyword {
    term: String,
    data_at: Option<u64>,
    fresh_at_observation: Option<bool>,
    popularity: Option<u8>,
    difficulty: Option<u8>,
    results: Option<u32>,
    snapshot_position: Option<u32>,
    top_apps: Vec<String>,
    rankings: Option<Vec<Competitor>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Competitor {
    position: u32,
    id: String,
    name: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Index {
    query_sha256: String,
    snapshot_sha256: String,
}

struct Query<'a> {
    country: &'a str,
    app: Option<&'a str>,
    terms: &'a [String],
    rankings: bool,
}

pub(super) fn collect(ctx: &Context<'_>, args: &Args, r: &mut AsoReport) -> Outcome {
    r.stage = "research_inputs";
    let export = args
        .export
        .as_deref()
        .map(|p| destination(&ctx.host.cwd, p))
        .transpose()?;
    let asc = ctx.p.asc_id();
    let query = Query {
        country: &r.result.storefront,
        app: asc.as_deref(),
        terms: &r.result.requested,
        rankings: args.rankings,
    };
    let key = plan::digest(&(
        1,
        mcp::VERSION,
        ctx.port,
        &ctx.p.app.slug,
        &ctx.p.app.bundle_id,
        query.app,
        query.country,
        query.terms,
        query.rankings,
    ))?;
    let index = ctx.dir.join(format!("index-{key}.json"));
    r.stage = "research_cache";
    let (data, path) = if let Some(cached) = cached(&index, &key, &query, operation::now())? {
        r.result.reused = true;
        cached
    } else {
        r.stage = "openaso_discovery";
        let mut client = Client::connect(ctx.port, ctx.dir, ctx.d)?;
        r.stage = "explore_keywords";
        let data = explore(&mut client, &query)?;
        let path = store(&index, key, &data)?;
        (data, path)
    };
    r.artifact("aso_snapshot", &path);
    if let Some(path) = export {
        r.stage = "research_export";
        export_new(&path, &data)?;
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
        return Err(Failed::blocked(
            "openaso_partial",
            "Some terms failed or returned stale or undated results. Inspect the snapshot and retry after the OpenASO rate limit clears.",
        ));
    }
    Ok(())
}

fn explore(client: &mut Client, q: &Query<'_>) -> Outcome<Snapshot> {
    if q.rankings {
        client.require(Tool::Ranking)?;
    }
    let mut keywords = Vec::with_capacity(q.terms.len());
    let mut failed = Vec::new();
    for chunk in q.terms.chunks(50) {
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
            let mut keyword = keyword(row, q.app.is_some())?;
            if q.rankings {
                let response = client.call(
                    Tool::Ranking,
                    json!({"country":q.country,"term":term,"limit":25}),
                )?;
                keyword.rankings = Some(rankings(&response, &keyword, q)?);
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
    let observed_at = operation::now();
    for k in &mut keywords {
        if k.fresh_at_observation.is_none() {
            k.fresh_at_observation = k.data_at.map(|t| fresh(t, observed_at));
        }
    }
    Ok(Snapshot {
        schema_version: 1,
        origin: ORIGIN.into(),
        observed_at,
        storefront: q.country.into(),
        app_id: q.app.map(str::to_owned),
        keywords,
        failed,
    })
}

fn optional_number<T: serde::de::DeserializeOwned>(row: &Value, key: &str) -> Outcome<Option<T>> {
    let n = row.get(key).ok_or_else(invalid)?;
    Option::deserialize(n).map_err(|_| invalid())
}

fn keyword(row: &Value, with_app: bool) -> Outcome<Keyword> {
    let results: Option<u32> = optional_number(row, "results")?;
    let popularity: Option<u8> = optional_number(row, "popularity")?;
    let difficulty: Option<u8> = optional_number(row, "difficulty")?;
    let position = if with_app {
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
    Ok(Keyword {
        term: row["term"].as_str().ok_or_else(invalid)?.to_owned(),
        data_at: data_time(row)?,
        fresh_at_observation: None,
        popularity,
        difficulty,
        results,
        snapshot_position: position,
        top_apps: apps.iter().map(app_name).collect::<Outcome<_>>()?,
        rankings: None,
    })
}

fn app_name(v: &Value) -> Outcome<String> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(invalid)
}

fn rankings(row: &Value, k: &Keyword, q: &Query<'_>) -> Outcome<Vec<Competitor>> {
    let apps = row["apps"].as_array().ok_or_else(invalid)?;
    if row["country"] != q.country
        || row["term"] != k.term
        || data_time(row)? != k.data_at
        || apps.len() > 25
        || optional_number::<u32>(row, "results")? != k.results
        || k.results.is_some_and(|n| apps.len() != n.min(25) as usize)
        || optional_number::<u8>(row, "popularity")? != k.popularity
        || optional_number::<u8>(row, "difficulty")? != k.difficulty
    {
        return Err(invalid());
    }
    let mut seen = BTreeSet::new();
    let mut competitors = Vec::with_capacity(apps.len());
    for (i, a) in apps.iter().enumerate() {
        let position = (i + 1) as u32;
        let id = a["id"].as_str().ok_or_else(invalid)?;
        if a["position"] != position
            || !live_id(id)
            || !seen.insert(id)
            || (q.app == Some(id)) != (k.snapshot_position == Some(position))
        {
            return Err(invalid());
        }
        competitors.push(Competitor {
            position,
            id: id.to_owned(),
            name: app_name(&a["name"])?,
        });
    }
    Ok(competitors)
}

fn fresh(t: u64, now: u64) -> bool {
    now.checked_sub(t).is_some_and(|age| age < DAY)
}

fn data_time(row: &Value) -> Outcome<Option<u64>> {
    match row.get("updated") {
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
        Some(epoch as u64)
    }
}

fn cached(path: &Path, key: &str, q: &Query<'_>, now: u64) -> Outcome<Option<(Snapshot, PathBuf)>> {
    let index = match operation::read_receipt::<Index>(path) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if index.query_sha256 != key
        || index.snapshot_sha256.len() != 64
        || !index.snapshot_sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    let path = path.with_file_name(format!("snapshot-{}.json", index.snapshot_sha256));
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    build::private_file(&file)?;
    let mut bytes = Vec::new();
    file.take(MAX_SNAPSHOT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_SNAPSHOT || plan::hash(&bytes) != index.snapshot_sha256 {
        return Err(invalid());
    }
    let data: Snapshot = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if data.schema_version != 1
        || data.origin != ORIGIN
        || data.storefront != q.country
        || data.app_id.as_deref() != q.app
    {
        return Err(invalid());
    }
    if !data.failed.is_empty()
        || !fresh(data.observed_at, now)
        || data.keywords.iter().any(|k| {
            k.fresh_at_observation != Some(true) || k.data_at.is_none_or(|t| !fresh(t, now))
        })
    {
        return Ok(None);
    }
    let mut terms: BTreeSet<_> = q.terms.iter().collect();
    if data
        .keywords
        .iter()
        .any(|k| !terms.remove(&k.term) || k.rankings.is_some() != q.rankings)
        || !terms.is_empty()
    {
        return Err(invalid());
    }
    Ok(Some((data, path)))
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
    let path = index.with_file_name(format!("snapshot-{hash}.json"));
    let dir = index.parent().ok_or_else(invalid)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&path).map_err(|e| e.error)?;
    File::open(dir)?.sync_all()?;
    operation::save_receipt(
        index,
        &Index {
            query_sha256: key,
            snapshot_sha256: hash,
        },
    )?;
    Ok(path)
}

fn destination(cwd: &Path, path: &Path) -> Outcome<PathBuf> {
    let bad = || {
        Failed::new(
            "openaso_export",
            "Choose a new .json path with an existing, owned, non-shared parent; avoid symlinks and traversal.",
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
        || path.extension().is_none_or(|s| s != "json")
        || !matches!(path.symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound)
    {
        return Err(bad());
    }
    Ok(path)
}

fn export_new(path: &Path, data: &Snapshot) -> Outcome {
    let parent = path.parent().ok_or_else(invalid)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(tmp.as_file_mut(), data).map_err(|_| invalid())?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_requires_both_fresh_observation_and_fresh_provider_data() {
        let base = tempfile::tempdir().unwrap();
        let index = base.path().join("index.json");
        let terms = ["tea".to_string()];
        let q = Query {
            country: "US",
            app: None,
            terms: &terms,
            rankings: false,
        };
        let t = utc("2024-02-29T00:00:00.999Z").unwrap();
        assert_eq!(t, 1_709_164_800);
        assert!(utc("2023-02-29T00:00:00.999Z").is_none());
        let data = Snapshot {
            schema_version: 1,
            origin: ORIGIN.into(),
            observed_at: t + 150,
            storefront: "US".into(),
            app_id: None,
            failed: vec![],
            keywords: vec![Keyword {
                term: "tea".into(),
                data_at: Some(t),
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
        std::fs::write(path, b"{}").unwrap();
        assert!(cached(&index, "key", &q, t + 300).is_err());
    }

    #[test]
    fn export_is_private_noclobber_and_does_not_follow_links() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().canonicalize().unwrap();
        let dest = destination(&root, Path::new("result.json")).unwrap();
        let data = Snapshot {
            schema_version: 1,
            origin: ORIGIN.into(),
            observed_at: 100,
            storefront: "GB".into(),
            app_id: None,
            keywords: vec![],
            failed: vec!["term".into()],
        };
        export_new(&dest, &data).unwrap();
        assert_eq!(dest.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(export_new(&dest, &data).is_err());
        assert!(destination(&root, &dest).is_err());
        std::os::unix::fs::symlink(&root, root.join("link")).unwrap();
        assert!(destination(&root, Path::new("link/other.json")).is_err());
        assert!(destination(&root, Path::new("../other.json")).is_err());
    }
}
