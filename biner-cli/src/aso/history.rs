use super::{
    AsoReport, Failed, Outcome, bundle_id, evidence, live_id, mcp,
    research::{self, DEPTH, Keyword, Snapshot},
    storefront,
};
use crate::{
    build::{self, BuildHost},
    config::AutomationProject,
    operation::{self, Deadline},
    plan,
};
use serde::{Deserialize, Serialize};
use std::{fs::File, io, os::unix::ffi::OsStrExt, path::Path};

const MAX_REFERENCES: usize = 10_000;
const MAX_REFERENCE_BYTES: usize = 2 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    schema_version: u8,
    bundle_id: String,
    asc_app_id: String,
    storefront: String,
    source_version: String,
    depth: u32,
    observed_at: u64,
    snapshot_sha256: String,
}

pub(super) fn record(aso: &Path, data: &Snapshot, hash: &str) -> Outcome {
    let binding = data.binding.as_ref().ok_or_else(invalid)?;
    let reference = Reference {
        schema_version: 1,
        bundle_id: binding.bundle_id.clone(),
        asc_app_id: data.app_id.clone().ok_or_else(invalid)?,
        storefront: data.storefront.clone(),
        source_version: mcp::VERSION.into(),
        depth: DEPTH,
        observed_at: data.observed_at,
        snapshot_sha256: hash.into(),
    };
    let history = aso.join("history");
    build::directory(&history, 0o077)?;
    let dir = evidence::open_dir(aso, 0o077)?;
    evidence::child_dir(&dir, "history", 0o077)?;
    let bytes = serde_json::to_vec(&reference).map_err(|_| invalid())?;
    evidence::persist(aso, &history.join(format!("{hash}.json")), &bytes)?;
    dir.sync_all()?;
    Ok(())
}

fn invalid() -> Failed {
    Failed::new(
        "aso_history_invalid",
        "Local ASO history is incomplete, malformed, unsafe or changed while reading. Verify the private evidence before comparing rankings.",
    )
}

struct Binding<'a> {
    bundle: &'a str,
    asc: &'a str,
    country: &'a str,
}

pub(super) fn show(
    host: &BuildHost,
    p: &AutomationProject,
    deadline: Deadline,
    report: &mut AsoReport,
) -> Outcome {
    report.stage = "ranking_history";
    let (rows, failure) = rank_rows(
        host,
        p,
        &report.result.storefront,
        &report.result.requested,
        operation::now(),
        deadline,
    );
    let usable = rows.iter().filter(|r| r.change != "unavailable").count();
    report.result.partial = Some(usable != rows.len());
    report.text.push(format!(
        "{} · local top-{DEPTH} ranking history",
        report.result.storefront
    ));
    for row in &rows {
        let rank = |o: Option<Observation>| {
            o.and_then(|v| v.rank)
                .map_or_else(|| "—".into(), |n| n.to_string())
        };
        let detail = match (row.delta, row.reason) {
            (Some(d), _) => format!(" ({d:+})"),
            (_, Some(reason)) => format!(" ({reason})"),
            _ => String::new(),
        };
        report.text.push(format!(
            "{}: {} → {} · {}{detail}",
            row.term,
            rank(row.previous),
            rank(row.current),
            row.change
        ));
    }
    report.result.history = Some(rows);
    if let Some(e) = failure {
        return Err(e);
    }
    if usable == 0 {
        return Err(Failed::blocked(
            "aso_history_unavailable",
            "Declare the app bundle and exact ASC ID, then save distinct comparable observations with aso --rankings for these keywords and storefront.",
        ));
    }
    Ok(())
}

pub(super) fn rank_rows(
    host: &BuildHost,
    p: &AutomationProject,
    country: &str,
    requested: &[String],
    now: u64,
    deadline: Deadline,
) -> (Vec<Row>, Option<Failed>) {
    let _phase = crate::profile::phase("aso.rank_change");
    let asc = p.asc_id();
    let missing = |reason| {
        requested
            .iter()
            .map(|term| Series::default().row(term, reason))
            .collect()
    };
    match (
        p.app.bundle_id.as_deref().filter(|id| bundle_id(id)),
        asc.as_deref().filter(|id| live_id(id)),
    ) {
        (Some(bundle), Some(asc)) => {
            let binding = Binding {
                bundle,
                asc,
                country,
            };
            match read(host, &p.root, &binding, requested, now, deadline) {
                Ok(Some(series)) => (
                    requested
                        .iter()
                        .zip(series)
                        .map(|(term, s)| s.row(term, "missing_history"))
                        .collect(),
                    None,
                ),
                Ok(None) => (missing("missing_history"), None),
                Err(e) if e.code == "timeout" => (missing("timeout"), Some(e)),
                Err(_) => (missing("invalid_evidence"), Some(invalid())),
            }
        }
        _ => (missing("missing_identity"), None),
    }
}

fn open_history(host: &BuildHost, root: &Path) -> io::Result<Option<(File, File)>> {
    if build::existing_cache(&host.home, root)?.is_none() {
        return Ok(None);
    }
    let result: io::Result<_> = (|| {
        let mut dir = evidence::open_dir(&host.home, 0o022)?;
        let project = plan::hash(root.as_os_str().as_bytes());
        for (part, mask) in [
            ("Library", 0o022),
            ("Caches", 0o022),
            ("biner", 0o077),
            ("automation-v1", 0o077),
            (project.as_str(), 0o077),
            ("aso", 0o077),
        ] {
            dir = evidence::child_dir(&dir, part, mask)?;
        }
        let history = evidence::child_dir(&dir, "history", 0o077)?;
        Ok((dir, history))
    })();
    match result {
        Ok(dirs) => Ok(Some(dirs)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read(
    host: &BuildHost,
    root: &Path,
    binding: &Binding<'_>,
    terms: &[String],
    now: u64,
    deadline: Deadline,
) -> Outcome<Option<Vec<Series>>> {
    deadline.left()?;
    let Some((aso, history)) = open_history(host, root)? else {
        return Ok(None);
    };
    let stamp = history.metadata()?;
    let mut references = Vec::new();
    let mut count = 0;
    evidence::visit_names(&history, |name| -> Outcome {
        deadline.left()?;
        count += 1;
        if count > MAX_REFERENCES {
            return Err(invalid());
        }
        let hash = name
            .strip_suffix(".json")
            .filter(|s| evidence::sha256(s))
            .ok_or_else(invalid)?;
        let bytes = evidence::read_private(&history, name, MAX_REFERENCE_BYTES)?;
        let r: Reference = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if r.schema_version != 1
            || r.snapshot_sha256 != hash
            || !(1..=now).contains(&r.observed_at)
            || r.depth != DEPTH
            || !live_id(&r.asc_app_id)
            || !bundle_id(&r.bundle_id)
            || storefront(&r.storefront).as_ref().ok() != Some(&r.storefront)
            || !version_token(&r.source_version)
        {
            return Err(invalid());
        }
        references.push(r);
        Ok(())
    })?;
    references.sort_unstable_by(|a, b| {
        (a.observed_at, &a.snapshot_sha256).cmp(&(b.observed_at, &b.snapshot_sha256))
    });
    let mut series: Vec<_> = terms.iter().map(|_| Series::default()).collect();
    for reference in references {
        deadline.left()?;
        let data =
            research::read_snapshot(&aso, &reference.snapshot_sha256, &reference.source_version)?;
        let declared = data.validate_bound()?;
        if declared.bundle_id != reference.bundle_id
            || data.app_id.as_deref() != Some(reference.asc_app_id.as_str())
            || data.storefront != reference.storefront
            || data.observed_at != reference.observed_at
        {
            return Err(invalid());
        }
        if reference.bundle_id != binding.bundle
            || reference.asc_app_id != binding.asc
            || reference.storefront != binding.country
            || reference.source_version != mcp::VERSION
        {
            continue;
        }
        for k in data.keywords {
            if let Ok(i) = terms.binary_search(&k.term) {
                series[i].push(Sample::new(data.observed_at, &k)?);
            }
        }
        for term in data.failed {
            if let Ok(i) = terms.binary_search(&term) {
                series[i].push(Sample::failed(data.observed_at));
            }
        }
    }
    deadline.left()?;
    if !evidence::unchanged(&stamp, &history.metadata()?) {
        return Err(invalid());
    }
    Ok(Some(series))
}

fn version_token(s: &str) -> bool {
    s.len() <= 64
        && s.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct Observation {
    observed_at: u64,
    data_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_at_ms: Option<u64>,
    rank: Option<u32>,
}

#[derive(Serialize)]
pub(super) struct Row {
    term: String,
    depth: u32,
    previous: Option<Observation>,
    current: Option<Observation>,
    pub(super) change: &'static str,
    pub(super) delta: Option<i32>,
    reason: Option<&'static str>,
}

impl Row {
    pub(super) fn matching_delta(&self, data_at_ms: Option<u64>) -> Option<i32> {
        let current = self.current?;
        data_at_ms.filter(|ms| Some(*ms) == current.data_at_ms)?;
        self.delta
    }
}

#[derive(PartialEq, Eq)]
struct Sample {
    value: Observation,
    ranking: Option<String>,
    reason: Option<&'static str>,
}

impl Sample {
    fn new(observed_at: u64, k: &Keyword) -> Outcome<Self> {
        let apps = k.rankings.as_ref().ok_or_else(invalid)?;
        let reason = match (k.data_at, k.fresh_at_observation) {
            (None, _) => Some("undated_observation"),
            (Some(t), _) if t > observed_at => Some("future_provider_data"),
            (_, Some(true)) => None,
            _ => Some("stale_at_observation"),
        };
        let rank = k.snapshot_position.filter(|n| *n <= DEPTH);
        let reason = reason.or_else(|| {
            (rank.is_none() && apps.len() != DEPTH as usize && k.results != Some(apps.len() as u32))
                .then_some("incomplete_depth")
        });
        // A repeated provider timestamp may be reused only if the same results
        // count, raw position and ordered ASC IDs describe the ranking window.
        let ranking = k
            .data_at
            .map(|_| {
                let ids: Vec<_> = apps.iter().map(|a| a.id.as_str()).collect();
                plan::digest(&(k.results, k.snapshot_position, ids))
            })
            .transpose()?;
        Ok(Self {
            value: Observation {
                observed_at,
                data_at: k.data_at,
                data_at_ms: k.data_at_ms,
                rank: if reason.is_none() { rank } else { None },
            },
            ranking,
            reason,
        })
    }

    fn failed(observed_at: u64) -> Self {
        Self {
            value: Observation {
                observed_at,
                data_at: None,
                data_at_ms: None,
                rank: None,
            },
            ranking: None,
            reason: Some("failed_observation"),
        }
    }

    fn invalidate(&mut self, reason: &'static str) {
        self.value.rank = None;
        self.reason = Some(reason);
    }
}

struct ProviderTime {
    at: u64,
    ranking: String,
    conflict: bool,
}

#[derive(Default)]
struct Series {
    previous: Option<Sample>,
    current: Option<Sample>,
    newest: Option<ProviderTime>,
}

impl Series {
    fn push(&mut self, mut sample: Sample) {
        if let Some(at) = sample
            .value
            .data_at_ms
            .filter(|t| t / 1_000 <= sample.value.observed_at)
            && let Some(ranking) = &sample.ranking
        {
            match &mut self.newest {
                Some(high) if at < high.at => sample.invalidate("regressive_provider_data"),
                Some(high) if at == high.at => {
                    high.conflict |= *ranking != high.ranking;
                    if high.conflict {
                        sample.invalidate("conflicting_provider_data");
                    }
                }
                _ => {
                    self.newest = Some(ProviderTime {
                        at,
                        ranking: ranking.clone(),
                        conflict: false,
                    })
                }
            }
        }
        if let Some(current) = &mut self.current {
            if sample.value.observed_at == current.value.observed_at {
                if sample != *current {
                    current.invalidate("ambiguous_observation_time");
                    current.value.data_at = None;
                    current.value.data_at_ms = None;
                    current.ranking = None;
                }
                return;
            }
            if sample.value.data_at_ms.is_some()
                && sample.value.data_at_ms == current.value.data_at_ms
            {
                if sample.reason.is_none()
                    && let Some(reason) = current.reason
                {
                    sample.invalidate(reason);
                }
                self.current = Some(sample);
                return;
            }
        }
        self.previous = self.current.replace(sample);
    }

    fn row(self, term: &str, absent: &'static str) -> Row {
        let previous = self.previous.as_ref().map(|s| s.value);
        let current = self.current.as_ref().map(|s| s.value);
        let (change, delta, reason) = match (self.previous, self.current) {
            (_, None) => ("unavailable", None, Some(absent)),
            (_, Some(c)) if c.reason.is_some() => ("unavailable", None, c.reason),
            (None, _) => ("unavailable", None, Some("missing_previous_observation")),
            (Some(p), _) if p.reason.is_some() => ("unavailable", None, p.reason),
            (Some(p), Some(c)) => match (p.value.rank, c.value.rank) {
                (Some(p), Some(c)) => (
                    if p == c { "unchanged" } else { "moved" },
                    Some(p as i32 - c as i32),
                    None,
                ),
                (Some(_), None) => ("exited", None, None),
                (None, Some(_)) => ("entered", None, None),
                (None, None) => ("outside_depth", None, None),
            },
        };
        Row {
            term: term.to_owned(),
            depth: DEPTH,
            previous,
            current,
            change,
            delta,
            reason,
        }
    }
}
