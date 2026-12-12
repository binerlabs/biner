use super::{Analysis, Evidence, Key, Release, Row, Run, SCHEMA, State, amount, date};
use crate::{
    build,
    operation::{Failed, Outcome},
    plan,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufWriter, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

const LIMIT: usize = 32 * 1024 * 1024;
const MAX_ROWS: usize = 30_000;
const MAX_RELEASES: usize = 100;
const DAYS_RETAINED: u64 = 365;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    schema_version: u8,
    scope: String,
    rows: Vec<Row>,
    releases: Vec<Release>,
}

#[derive(Serialize)]
struct LedgerWrite<'a> {
    schema_version: u8,
    scope: &'a str,
    rows: Vec<&'a Row>,
    releases: Vec<&'a Release>,
}

fn cache_error() -> Failed {
    Failed::new(
        "metrics_snapshot_invalid",
        "The private aggregate history could not be opened or validated. Check cache permissions and history schema.",
    )
}

fn scope(run: &Run<'_>) -> Outcome<String> {
    plan::digest(&(run.command, plan::hash(run.root.as_os_str().as_bytes())))
}

fn dir(run: &Run<'_>, create: bool) -> Outcome<Option<PathBuf>> {
    let base = if create {
        build::private_cache(&run.host.home, run.root).map_err(|_| cache_error())?
    } else if let Some(base) =
        build::existing_cache(&run.host.home, run.root).map_err(|_| cache_error())?
    {
        base
    } else {
        return Ok(None);
    };
    let dir = base.join("metrics-v1");
    if create {
        build::directory(&dir, 0o077).map_err(|_| cache_error())?;
    }
    let base = build::checked_directory(&base, 0o077).map_err(|_| cache_error())?;
    let meta = match build::checked_directory(&dir, 0o077) {
        Ok(meta) => meta,
        Err(e) if !create && e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(cache_error()),
    };
    use std::os::unix::fs::MetadataExt;
    if base.dev() != meta.dev() {
        return Err(cache_error());
    }
    Ok(Some(dir))
}

fn read(file: &Path, scope: &str) -> Outcome<Option<Ledger>> {
    let bytes = match build::read_label(file, LIMIT) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(cache_error()),
    };
    let ledger: Ledger = serde_json::from_slice(&bytes).map_err(|_| cache_error())?;
    if ledger.schema_version != SCHEMA
        || ledger.scope != scope
        || ledger.rows.len() > MAX_ROWS
        || ledger.releases.len() > MAX_RELEASES
    {
        return Err(cache_error());
    }
    Ok(Some(ledger))
}

fn retention(now: u64) -> Outcome<String> {
    date(now.saturating_sub(DAYS_RETAINED * super::DAY))
}

pub(super) fn load(run: &Run<'_>, evidence: &mut Evidence) -> Outcome {
    let _phase = crate::profile::phase("metrics.history.load");
    let scope = scope(run)?;
    let ledger = dir(run, false)?
        .map(|dir| read(&dir.join(format!("{scope}.json")), &scope))
        .transpose()?
        .flatten();
    let Some(ledger) = ledger else {
        crate::profile::cache(false);
        return Ok(());
    };
    let minimum = retention(run.now)?;
    let mut rows: Vec<_> = ledger
        .rows
        .into_iter()
        .filter(|r| {
            r.key.period.end_exclusive > minimum
                && evidence.bindings.iter().any(|b| b.permits(&r.key.series))
        })
        .collect();
    let latest: BTreeMap<_, _> = rows
        .iter()
        .filter(|r| r.key.daily)
        .map(|r| ((&r.key.series, r.key.period.start.as_str()), r))
        .collect();
    // A window snapshot does not silently absorb a later daily correction made
    // while querying a different range. Recapture the exact period for a new delta.
    let stale: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.key.daily && r.value.is_some())
        .filter(|(_, r)| {
            r.available_dates.iter().enumerate().any(|(i, day)| {
                latest
                    .get(&(&r.key.series, day.as_str()))
                    .is_some_and(|point| {
                        match (point.processing_dates.first(), r.processing_dates.get(i)) {
                            (Some(a), Some(b)) => a > b,
                            _ => match (point.computed_at_unix_ms, r.computed_at_unix_ms) {
                                (Some(a), Some(b)) => a > b,
                                _ => {
                                    point.value.is_some()
                                        && point.observed_at_unix > r.observed_at_unix
                                }
                            },
                        }
                    })
            })
        })
        .map(|(i, _)| i)
        .collect();
    for i in stale {
        rows[i].state = State::Stale;
    }
    evidence.rows = rows;
    evidence.releases = ledger
        .releases
        .into_iter()
        .filter(|release| {
            run.now.saturating_sub(release.observed_at_unix) <= DAYS_RETAINED * super::DAY
                && evidence.bindings.iter().any(|b| {
                    b.service == super::Provider::Asc
                        && b.bundle == release.bundle_id
                        && b.namespace == release.namespace
                })
        })
        .collect();
    crate::profile::cache(!evidence.rows.is_empty() || !evidence.releases.is_empty());
    run.deadline.left().map(|_| ())
}

fn newer(old: &Row, incoming: &Row) -> bool {
    if incoming.key.daily {
        match (
            old.processing_dates.first(),
            incoming.processing_dates.first(),
        ) {
            (Some(old), Some(new)) if old != new => return new > old,
            (Some(_), None) => return false,
            (None, Some(_)) => return true,
            _ => (),
        }
    } else {
        // Never replace a retained complete aggregate with a partial attempt,
        // or a complete Apple period that includes an older correction batch.
        if old.state == State::Observed && incoming.state == State::Partial
            || old.available_dates == incoming.available_dates
                && old
                    .processing_dates
                    .iter()
                    .zip(&incoming.processing_dates)
                    .any(|(old, new)| old > new)
        {
            return false;
        }
    }
    match (old.computed_at_unix_ms, incoming.computed_at_unix_ms) {
        (Some(old), Some(new)) if old != new => return new > old,
        (Some(_), None) => return false,
        (None, Some(_)) => return true,
        _ => (),
    }
    if old.value.is_some()
        && incoming.value.is_none()
        && matches!(
            incoming.state,
            State::Unavailable | State::MissingOrSuppressed
        )
    {
        return false;
    }
    incoming.observed_at_unix >= old.observed_at_unix
}

pub(super) fn reconciled<'a>(
    existing: &'a [Row],
    captured: &'a [Row],
    cutoff: &str,
) -> Vec<&'a Row> {
    let mut merged = BTreeMap::<&Key, &Row>::new();
    for row in existing
        .iter()
        .chain(captured)
        .filter(|r| r.key.period.end_exclusive.as_str() > cutoff)
    {
        merged
            .entry(&row.key)
            .and_modify(|old| {
                if newer(old, row) {
                    *old = row;
                }
            })
            .or_insert(row);
    }
    let mut rows: Vec<_> = merged.into_values().collect();
    if rows.len() > MAX_ROWS {
        rows.sort_unstable_by(|a, b| {
            (&b.key.period.end_exclusive, &b.key).cmp(&(&a.key.period.end_exclusive, &a.key))
        });
        rows.truncate(MAX_ROWS);
        rows.sort_unstable_by(|a, b| a.key.cmp(&b.key));
    }
    rows
}

pub(super) fn save(run: &Run<'_>, evidence: &Evidence) -> Outcome {
    let _phase = crate::profile::phase("metrics.history.save");
    if evidence.rows.is_empty() && evidence.releases.is_empty() {
        return Ok(());
    }
    let dir = dir(run, true)?.ok_or_else(cache_error)?;
    let scope = scope(run)?;
    let file = dir.join(format!("{scope}.json"));
    let _lock = build::exclusive_lock(&dir.join(format!("{scope}.lock")))?;
    let existing = read(&file, &scope)?;
    crate::profile::cache(existing.is_some());
    let cutoff = retention(run.now)?;
    let rows = reconciled(
        existing.as_ref().map_or(&[], |old| old.rows.as_slice()),
        &evidence.rows,
        &cutoff,
    );
    let mut releases = BTreeMap::new();
    for release in existing
        .iter()
        .flat_map(|old| &old.releases)
        .chain(&evidence.releases)
    {
        if run.now.saturating_sub(release.observed_at_unix) > DAYS_RETAINED * super::DAY {
            continue;
        }
        releases
            .entry((&release.bundle_id, &release.namespace))
            .and_modify(|old: &mut &Release| {
                if release.observed_at_unix >= old.observed_at_unix {
                    *old = release;
                }
            })
            .or_insert(release);
    }
    let mut releases: Vec<_> = releases.into_values().collect();
    if releases.len() > MAX_RELEASES {
        releases.sort_unstable_by(|a, b| {
            (
                std::cmp::Reverse(a.observed_at_unix),
                &a.bundle_id,
                &a.namespace,
            )
                .cmp(&(
                    std::cmp::Reverse(b.observed_at_unix),
                    &b.bundle_id,
                    &b.namespace,
                ))
        });
        releases.truncate(MAX_RELEASES);
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&dir)?;
    build::private_file(temporary.as_file())?;
    let mut writer = BufWriter::new(temporary.as_file_mut());
    serde_json::to_writer(
        &mut writer,
        &LedgerWrite {
            schema_version: SCHEMA,
            scope: &scope,
            rows,
            releases,
        },
    )
    .map_err(|_| cache_error())?;
    writer.into_inner().map_err(|_| cache_error())?;
    if temporary.as_file().metadata()?.len() > LIMIT as u64 {
        return Err(Failed::new(
            "metrics_snapshot_too_large",
            "The aggregate history exceeded its private storage limit. Use a narrower provider scope or date range.",
        ));
    }
    run.deadline.left()?;
    temporary.as_file().sync_all()?;
    temporary.persist(&file).map_err(|e| e.error)?;
    File::open(&dir)?.sync_all()?;
    Ok(())
}

#[derive(Clone, Copy)]
enum Format {
    Json,
    Csv,
    Markdown,
}

impl Format {
    fn of(file: &Path) -> Outcome<Self> {
        match file.extension().and_then(|ext| ext.to_str()) {
            Some("json") => Ok(Self::Json),
            Some("csv") => Ok(Self::Csv),
            Some("md") => Ok(Self::Markdown),
            _ => Err(Failed::new(
                "metrics_export_extension",
                "Choose a new private .json, .csv or .md file for aggregate export.",
            )),
        }
    }
}

fn export_error() -> Failed {
    Failed::new(
        "metrics_export_unsafe",
        "Choose a new file in an existing, owned, private directory outside the app, studio and Git worktrees. No files are overwritten.",
    )
}

pub(super) fn export(run: &Run<'_>, path: &Path, report: &Analysis) -> Outcome<PathBuf> {
    let _phase = crate::profile::phase("metrics.export");
    let format = Format::of(path)?;
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        run.host.cwd.join(path)
    };
    let (parent, name) = path
        .parent()
        .zip(path.file_name())
        .ok_or_else(export_error)?;
    let root = run.root;
    let studio = crate::config::studio_for(root, &run.host.home);
    if fs::canonicalize(parent).map_err(|_| export_error())? != parent
        || parent.starts_with(root)
        || studio.as_ref().is_some_and(|s| parent.starts_with(s))
        || parent
            .ancestors()
            .any(|dir| dir.join(".git").symlink_metadata().is_ok())
        || build::checked_directory(parent, 0o077).is_err()
    {
        return Err(export_error());
    }
    let out = parent.join(name);
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    build::private_file(temporary.as_file())?;
    let mut writer = BufWriter::new(temporary.as_file_mut());
    match format {
        Format::Json => {
            serde_json::to_writer_pretty(&mut writer, report).map_err(io::Error::other)?
        }
        Format::Csv => csv(&mut writer, report)?,
        Format::Markdown => markdown(&mut writer, report)?,
    }
    writer.into_inner().map_err(|_| export_error())?;
    run.deadline.left()?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(&out)
        .map_err(|_| export_error())?;
    File::open(parent)?.sync_all()?;
    Ok(out)
}

fn field(mut writer: impl Write, s: &str) -> io::Result<()> {
    writer.write_all(b"\"")?;
    // Spreadsheet apps can treat quoted cells as formulae. Prefix text that
    // could execute one. A bare decimal/count is safe, including negatives.
    let numeric = super::charts::parse_fixed(s, None).is_ok();
    if !numeric
        && s.trim_start_matches(char::is_whitespace)
            .starts_with(['=', '+', '-', '@'])
    {
        writer.write_all(b"'")?;
    }
    for (i, piece) in s.split('"').enumerate() {
        if i > 0 {
            writer.write_all(b"\"\"")?;
        }
        writer.write_all(piece.as_bytes())?;
    }
    writer.write_all(b"\"")
}

fn record(writer: &mut impl Write, fields: [&str; 28]) -> io::Result<()> {
    for (i, value) in fields.into_iter().enumerate() {
        if i > 0 {
            writer.write_all(b",")?;
        }
        field(&mut *writer, value)?;
    }
    writer.write_all(b"\r\n")
}

fn csv(writer: &mut impl Write, report: &Analysis) -> io::Result<()> {
    record(
        writer,
        [
            "kind",
            "id",
            "bundle_id",
            "service",
            "origin",
            "namespace",
            "metric",
            "definition",
            "event",
            "unit",
            "currency",
            "timezone",
            "start",
            "end_exclusive",
            "state",
            "value",
            "available_dates",
            "processing_dates",
            "observed_at_unix",
            "computed_at_unix_ms",
            "freshness",
            "failure_code",
            "current_id",
            "previous_id",
            "relative_change_percent",
            "percentage_point_change",
            "opportunity",
            "opportunity_guard",
        ],
    )?;
    record(
        writer,
        [
            "report",
            "",
            "",
            "",
            report.mode,
            "",
            "aggregate_schema_version",
            &format!(
                "Minimum samples per period: {}; minimum change: {}",
                optional(report.minimum_sample),
                optional(report.minimum_change_percent)
            ),
            "",
            "version",
            "",
            "UTC",
            &report.current_period.start,
            &report.current_period.end_exclusive,
            if report.partial {
                "partial"
            } else {
                "available"
            },
            &report.schema_version.to_string(),
            "",
            "",
            "",
            "",
            &format!("Observation age limit: {} days", report.stale_after_days),
            "",
            "",
            "",
            "",
            "",
            "",
            "",
        ],
    )?;
    for (i, row) in report.observations.iter().enumerate() {
        let s = &row.key.series;
        record(
            writer,
            [
                if row.key.daily { "day" } else { "period" },
                &i.to_string(),
                &s.bundle_id,
                s.service.service().slug(),
                &s.origin,
                &s.namespace,
                &s.metric,
                &s.definition,
                s.event.as_deref().unwrap_or(""),
                &s.unit,
                s.currency.as_deref().unwrap_or(""),
                &s.timezone,
                &row.key.period.start,
                &row.key.period.end_exclusive,
                &format!("{:?}", row.state),
                &amount(row.value.as_ref()),
                &row.available_dates.join(" "),
                &row.processing_dates.join(" "),
                &row.observed_at_unix.to_string(),
                &optional(row.computed_at_unix_ms),
                &row.freshness,
                row.failure_code.as_deref().unwrap_or(""),
                "",
                "",
                "",
                "",
                "",
                "",
            ],
        )?;
    }
    for row in &report.release_observations {
        record(
            writer,
            [
                "release",
                "",
                &row.bundle_id,
                "asc",
                "scoped_credential",
                &row.namespace,
                "delivery_state",
                &format!(
                    "App Store Connect delivery state for {} ({})",
                    row.version, row.build_number
                ),
                "",
                "",
                "",
                "",
                "",
                "",
                row.state.label(),
                "",
                "",
                "",
                &row.observed_at_unix.to_string(),
                "",
                if row.stale { "stale" } else { "as observed" },
                "",
                "",
                "",
                "",
                "",
                "",
                "",
            ],
        )?;
    }
    for c in &report.comparisons {
        record(
            writer,
            [
                "comparison",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                &amount(c.exact_delta.as_ref()),
                "",
                "",
                "",
                "",
                "",
                c.reason.unwrap_or(""),
                &optional(c.current_index),
                &optional(c.previous_index),
                &optional(c.relative_change_percent),
                &optional(c.percentage_point_change),
                c.opportunity.as_ref().map_or("", |o| o.review),
                c.opportunity_guard.unwrap_or(""),
            ],
        )?;
    }
    Ok(())
}

fn optional<T: ToString>(value: Option<T>) -> String {
    value.map(|n| n.to_string()).unwrap_or_default()
}

fn markdown(writer: &mut impl Write, report: &Analysis) -> io::Result<()> {
    writeln!(
        writer,
        "# Aggregate metrics\n\nSource: {}. Period: {} to {} (exclusive). Daily points are available in JSON or CSV when requested.\n",
        report.mode, report.current_period.start, report.current_period.end_exclusive
    )?;
    writeln!(
        writer,
        "| App | Source | Metric | Value | Timezone | State | Covered days | Observed (Unix) |\n|---|---|---|---:|---|---|---:|---:|"
    )?;
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('|', "\\|")
            .replace(['\r', '\n'], " ")
    };
    for row in report.observations.iter().filter(|r| !r.key.daily) {
        let s = &row.key.series;
        writeln!(
            writer,
            "| {} | {} | {} ({}) | {} {} | {} | {:?} | {} | {} |",
            escape(&s.bundle_id),
            s.service.service().slug(),
            escape(s.event.as_deref().unwrap_or(&s.metric)),
            row.key.period.start,
            escape(&amount(row.value.as_ref())),
            escape(s.currency.as_deref().unwrap_or(&s.unit)),
            escape(&s.timezone),
            row.state,
            row.available_dates.len(),
            row.observed_at_unix
        )?;
    }
    for row in &report.release_observations {
        writeln!(
            writer,
            "\n- {} release {} ({}): {} (observed {}, {}).",
            escape(&row.bundle_id),
            escape(&row.version),
            escape(&row.build_number),
            row.state.label(),
            row.observed_at_unix,
            if row.stale { "stale" } else { "as observed" }
        )?;
    }
    if let Some(previous) = &report.previous_period {
        writeln!(
            writer,
            "\n## Comparisons\n\nPrevious: {} to {} (exclusive).",
            previous.start, previous.end_exclusive
        )?;
        if let (Some(sample), Some(change)) = (report.minimum_sample, report.minimum_change_percent)
        {
            writeln!(
                writer,
                "Review thresholds: {sample} samples in each period and at least {change}% relative change or {change} percentage points for cohorts.\n"
            )?;
        }
        for c in &report.comparisons {
            let Some(i) = c.current_index.or(c.previous_index) else {
                continue;
            };
            let s = &report.observations[i].key.series;
            let change = c.reason.map(str::to_owned).unwrap_or_else(|| {
                c.percentage_point_change
                    .map(|n| format!("{n:+.2} percentage points"))
                    .unwrap_or_else(|| amount(c.exact_delta.as_ref()))
            });
            writeln!(
                writer,
                "- {} {} {} ({}; {}): {}. {}",
                escape(&s.bundle_id),
                s.service.service().slug(),
                escape(s.event.as_deref().unwrap_or(&s.metric)),
                escape(s.currency.as_deref().unwrap_or(&s.unit)),
                escape(&s.timezone),
                escape(&change),
                c.opportunity
                    .as_ref()
                    .map_or_else(|| c.opportunity_guard.unwrap_or(""), |o| o.review)
            )?;
        }
    }
    Ok(())
}
