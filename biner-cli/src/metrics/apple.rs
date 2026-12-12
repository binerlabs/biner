//! ASC 7.16.0 (4ec961f), internal/cli/analytics and internal/asc report results.
//! Apple Analytics Reports: App Store Downloads and Data completeness and
//! corrections. A newer processing date replaces the whole event-date batch.
use super::{
    Amount, Collection, DAY, Metric, Window, date, empty,
    intelligence::{Day, State},
    invalid, scope,
};
use crate::{
    config::AutomationProject,
    operation::{self, Deadline, Failed, Outcome},
    release_asc::{self, Asc, Cli, Response, Transport},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{OpenOptions, Permissions},
    io::{BufRead, BufReader, Read},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path},
};

const REPORT: &str = "App Downloads Standard";
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_LINE: u64 = 64 * 1024;
const TYPES: [(&str, &str); 5] = [
    ("first_time_downloads", "First-time Download"),
    ("redownloads", "Redownload"),
    ("manual_updates", "Manual update"),
    ("automatic_updates", "Auto-update"),
    ("restores", "Restore"),
];

fn json(response: Response) -> Outcome<Value> {
    if response.code != 0 {
        return Err(release_asc::response_failure(&response));
    }
    serde_json::from_slice(&response.stdout).map_err(|_| invalid())
}

fn read(cli: &mut impl Transport, args: &[&str], d: Deadline) -> Outcome<Value> {
    let args = args.iter().map(OsStr::new).collect::<Vec<_>>();
    json(cli.call(false, &args, d)?)
}

fn download(cli: &Cli, args: &[&str], dir: &Path, d: Deadline) -> Outcome<Value> {
    let args = args.iter().map(OsStr::new).collect::<Vec<_>>();
    json(cli.file_call(false, &args, dir, d)?)
}

fn page(reply: &Value) -> Outcome<&[Value]> {
    if reply["links"]["next"]
        .as_str()
        .is_some_and(|s| !s.is_empty())
    {
        return Err(invalid());
    }
    reply["data"]
        .as_array()
        .filter(|v| v.len() <= 2000)
        .map(Vec::as_slice)
        .ok_or_else(invalid)
}

fn id(resource: &Value, kind: &str) -> Outcome<String> {
    resource["id"]
        .as_str()
        .filter(|s| resource["type"] == kind && release_asc::identifier(s))
        .map(str::to_owned)
        .ok_or_else(invalid)
}

struct ReportId {
    request: String,
    report: String,
    name: String,
    access: String,
}

fn report(cli: &mut impl Transport, app: &str, d: Deadline) -> Outcome<ReportId> {
    let requests = read(
        cli,
        &["analytics", "requests", "--app", app, "--paginate"],
        d,
    )?;
    for access in ["ONGOING", "ONE_TIME_SNAPSHOT"] {
        let mut active = page(&requests)?.iter().filter(|v| {
            v["attributes"]["accessType"] == access
                && matches!(
                    v["attributes"]["stoppedDueToInactivity"],
                    Value::Null | Value::Bool(false)
                )
        });
        let Some(req) = active.next() else { continue };
        if active.next().is_some() {
            return Err(Failed::blocked(
                "analytics_request_ambiguous",
                "Reconcile duplicate active Apple analytics requests.",
            ));
        }
        let request = id(req, "analyticsReportRequests")?;
        let reports = read(
            cli,
            &[
                "analytics",
                "reports",
                "list",
                "--request-id",
                &request,
                "--paginate",
            ],
            d,
        )?;
        let mut matches = page(&reports)?.iter().filter(|row| {
            matches!(
                row["attributes"]["name"].as_str(),
                Some(REPORT | "App Store Downloads Standard" | "App Store Downloads")
            )
        });
        let item = matches.next().ok_or_else(|| {
            Failed::blocked(
                "downloads_report_missing",
                "Check access to App Downloads Standard and wait for Apple to prepare that report.",
            )
        })?;
        if matches.next().is_some() {
            return Err(invalid());
        }
        let report = id(item, "analyticsReports")?;
        let name = item["attributes"]["name"]
            .as_str()
            .ok_or_else(invalid)?
            .to_owned();
        return Ok(ReportId {
            request,
            report,
            name,
            access: access.to_owned(),
        });
    }
    Err(Failed::blocked(
        "analytics_request_missing",
        "Provide an existing active Apple analytics report request. Metrics never creates one.",
    ))
}

fn scratch() -> Outcome<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?)
}

// Bound decompressed data, row length, and parsing time independently of CLI stdout.
fn rows<const N: usize>(
    file: &Path,
    keys: [&str; N],
    d: Deadline,
    mut row: impl FnMut([&str; N]) -> Outcome,
) -> Outcome {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(file)?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut columns = 0;
    let mut indexes = [usize::MAX; N];
    loop {
        d.left()?;
        line.clear();
        let len = reader
            .by_ref()
            .take(MAX_LINE + 1)
            .read_line(&mut line)
            .map_err(|_| invalid())?;
        if len == 0 {
            break;
        }
        if len as u64 > MAX_LINE {
            return Err(invalid());
        }
        let fields = line.trim_end_matches(['\n', '\r']).split('\t');
        if columns == 0 {
            for (i, field) in fields.enumerate() {
                columns += 1;
                if let Some(j) = keys
                    .iter()
                    .position(|key| *key == field.trim_start_matches('\u{feff}'))
                {
                    if indexes[j] != usize::MAX {
                        return Err(invalid());
                    }
                    indexes[j] = i;
                }
            }
            if indexes.contains(&usize::MAX) {
                return Err(invalid());
            }
        } else {
            let mut values = [""; N];
            let mut seen = 0;
            for (index, field) in fields.enumerate() {
                seen += 1;
                if let Some(i) = indexes.iter().position(|&i| i == index) {
                    values[i] = field;
                }
            }
            if seen != columns {
                return Err(invalid());
            }
            row(values)?;
        }
    }
    if columns == 0 {
        return Err(invalid());
    }
    Ok(())
}

fn checked_file<'a>(dir: &Path, meta: &'a Value, budget: &mut u64) -> Outcome<&'a Path> {
    let file = Path::new(meta["decompressedPath"].as_str().ok_or_else(invalid)?);
    if !file
        .strip_prefix(dir)
        .is_ok_and(|p| p.components().all(|c| matches!(c, Component::Normal(_))))
    {
        return Err(invalid());
    }
    let size = operation::owned_path(dir, file, false)?.len();
    if meta["decompressedSize"] != size || size == 0 {
        return Err(invalid());
    }
    *budget = budget.checked_sub(size).ok_or_else(|| {
        Failed::blocked(
            "report_too_large",
            "Reduce --days; the decompressed report limit is 128 MiB.",
        )
    })?;
    Ok(file)
}

fn ios(device: &str) -> bool {
    matches!(device, "iPhone" | "iPad" | "iPod touch")
}

type Counts = [Option<i64>; TYPES.len()];
type Batch = BTreeMap<String, Option<Counts>>;

fn segment(file: &Path, app: &str, w: &Window, batch: &mut Batch, d: Deadline) -> Outcome {
    rows(
        file,
        [
            "App Apple Identifier",
            "Date",
            "Device",
            "Download Type",
            "Counts",
        ],
        d,
        |[apple_id, day, device, kind, count]| {
            if apple_id != app {
                return Err(scope());
            }
            if day < w.start.as_str() || day >= w.end_exclusive.as_str() {
                return Ok(());
            }
            if w.dates.binary_search_by(|s| s.as_str().cmp(day)).is_err() {
                return Err(invalid());
            }
            if !batch.contains_key(day) {
                batch.insert(day.to_owned(), None);
            }
            if !ios(device) {
                return Ok(());
            }
            let bucket = batch
                .get_mut(day)
                .ok_or_else(invalid)?
                .get_or_insert([None; TYPES.len()]);
            let index = TYPES
                .iter()
                .position(|(_, label)| *label == kind)
                .ok_or_else(invalid)?;
            let n = count
                .parse::<i64>()
                .ok()
                .filter(|&n| n >= 0)
                .ok_or_else(invalid)?;
            bucket[index] = Some(
                bucket[index]
                    .unwrap_or_default()
                    .checked_add(n)
                    .ok_or_else(invalid)?,
            );
            Ok(())
        },
    )
}

type Vintages<'a> = BTreeMap<String, (&'a str, Option<Counts>)>;

fn batches<'a>(
    meta: &'a Value,
    dir: &Path,
    app: &str,
    w: &Window,
    d: Deadline,
) -> Outcome<Vintages<'a>> {
    let mut latest = Vintages::new();
    let mut segments = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut instances = BTreeSet::new();
    let mut budget = MAX_BYTES;
    let today = date(w.as_of_unix)?;
    for instance in meta["instances"].as_array().ok_or_else(invalid)? {
        let processed = instance["processingDate"].as_str().ok_or_else(invalid)?;
        let iid = instance["instanceId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        if !instances.insert(iid)
            || instances.len() > 366
            || !super::intelligence::day_label(processed)
            || processed < w.start.as_str()
            || processed > today.as_str()
        {
            return Err(invalid());
        }
        let root = Path::new(instance["outputDir"].as_str().ok_or_else(invalid)?);
        if root.parent() != Some(dir) {
            return Err(invalid());
        }
        operation::owned_path(dir, root, true)?;
        let mut batch = Batch::new();
        let parts = instance["segments"]
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or_else(invalid)?;
        for part in parts {
            let sid = part["segmentId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            let file = checked_file(root, part, &mut budget)?;
            if !segments.insert(sid) || !files.insert(file) || segments.len() > 4096 {
                return Err(invalid());
            }
            segment(file, app, w, &mut batch, d)?;
        }
        for (day, values) in batch {
            if processed < day.as_str() {
                return Err(invalid());
            }
            if let Some((old, _)) = latest.get(&day) {
                if *old == processed {
                    return Err(invalid());
                }
                if *old > processed {
                    continue;
                }
            }
            latest.insert(day, (processed, values));
        }
    }
    Ok(latest)
}

fn daily_instances(cli: &mut impl Transport, report: &str, d: Deadline) -> Outcome {
    let reply = read(
        cli,
        &[
            "analytics",
            "instances",
            "list",
            "--report-id",
            report,
            "--granularity",
            "DAILY",
            "--limit",
            "1",
        ],
        d,
    )?;
    match reply["data"].as_array().ok_or_else(invalid)?.as_slice() {
        [] if reply["links"]["next"].is_null() => Err(Failed::blocked(
            "downloads_not_reported",
            "Apple lists the downloads report but has not published a daily instance. Retry after processing; this is not zero downloads.",
        )),
        [instance] if instance["attributes"]["granularity"] == "DAILY" => {
            id(instance, "analyticsReportInstances")?;
            Ok(())
        }
        _ => Err(invalid()),
    }
}

fn downloads(cli: &mut Cli, app: &str, w: &Window, d: Deadline) -> Outcome<Vec<Metric>> {
    let target = report(cli, app, d)?;
    daily_instances(cli, &target.report, d)?;
    let temp = scratch()?;
    let dir = temp.path().canonicalize()?;
    let output = dir.join("reports");
    let path = output.to_str().ok_or_else(invalid)?;
    let meta = download(
        cli,
        &[
            "analytics",
            "download",
            "--app",
            app,
            "--report",
            &target.report,
            "--granularity",
            "DAILY",
            "--since",
            &w.start,
            "--output-dir",
            path,
            "--decompress",
            "--output-format",
            "json",
        ],
        &dir,
        d,
    )?;
    if meta["appId"] != app
        || meta["requestId"] != target.request
        || meta["accessType"] != target.access
        || meta["reportId"] != target.report
        || meta["reportName"] != target.name
        || meta["granularity"] != "DAILY"
        || meta["since"] != w.start
        || meta["outputDir"] != path
    {
        return Err(scope());
    }
    operation::owned_path(&dir, &output, true)?;
    let latest = batches(&meta, &output, app, w, d)?;
    if latest.values().all(|(_, values)| values.is_none()) && !w.details {
        return Err(empty());
    }
    let freshness = if target.access == "ONGOING" {
        "Newest Apple batch per date; the last two days may still be incomplete."
    } else {
        "Historical one-time Apple snapshot, not live. Last two days may still be incomplete."
    };
    TYPES
        .into_iter()
        .enumerate()
        .map(|(metric_index, (key, label))| {
            let mut m = Metric::new(key, label, "iOS device events", freshness);
            m.snapshot_series = target.access != "ONGOING";
            let mut total = 0_i64;
            for (i, day) in w.dates.iter().enumerate() {
                let (vintage, values) = latest.get(day).copied().unzip();
                let count = values.flatten().and_then(|values| values[metric_index]);
                if let Some((n, vintage)) = count.zip(vintage) {
                    total = total.checked_add(n).ok_or_else(invalid)?;
                    m.available_dates.push(day.clone());
                    m.processing_dates.push(vintage.into());
                }
                let provisional =
                    w.first_unix + i as u64 * DAY >= w.as_of_unix.saturating_sub(2 * DAY);
                if count.is_some() && provisional {
                    m.provisional_dates.push(day.clone());
                }
                if w.details {
                    let state = if count.is_none() {
                        State::MissingOrSuppressed
                    } else if provisional {
                        State::Provisional
                    } else {
                        State::Observed
                    };
                    m.daily
                        .push(Day::new(day, state, count.map(Amount::Count), vintage));
                }
            }
            let amount = (!m.available_dates.is_empty())
                .then_some(Amount::Count(total))
                .ok_or_else(empty);
            Ok(m.finish(amount))
        })
        .collect()
}

fn units(file: &Path, app: &str, sku: &str, day: &str, d: Deadline) -> Outcome<Option<i64>> {
    let expected = format!("{}/{}/{}", &day[5..7], &day[8..], &day[..4]);
    let mut total = None;
    rows(
        file,
        [
            "Apple Identifier",
            "SKU",
            "Begin Date",
            "End Date",
            "Product Type Identifier",
            "Device",
            "Units",
        ],
        d,
        |[id, key, from, to, kind, device, n]| {
            if from != expected || to != expected {
                return Err(invalid());
            }
            if id != app {
                return Ok(());
            }
            if sku != key {
                return Err(scope());
            }
            if !ios(device) || !matches!(kind, "1" | "1F" | "1T" | "1E" | "1EP" | "1EU") {
                return Ok(());
            }
            let n = n
                .strip_suffix(".00")
                .unwrap_or(n)
                .parse::<i64>()
                .map_err(|_| invalid())?;
            total = Some(total.unwrap_or(0_i64).checked_add(n).ok_or_else(invalid)?);
            Ok(())
        },
    )?;
    Ok(total)
}

fn sales(
    cli: &mut Cli,
    p: &AutomationProject,
    app: &str,
    w: &Window,
    d: Deadline,
    m: &mut Metric,
) -> Outcome<Amount> {
    let vendor = std::env::var("ASC_VENDOR_NUMBER")
        .ok()
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            Failed::blocked(
                "vendor_number_missing",
                "Provide the scoped ASC_VENDOR_NUMBER for daily Sales and Trends reports.",
            )
        })?;
    let info = read(
        cli,
        &["apps", "view", "--id", app, "--fields", "bundleId,sku"],
        d,
    )?;
    let data = &info["data"];
    let sku = data["attributes"]["sku"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(scope)?;
    if id(data, "apps")? != app
        || data["attributes"]["bundleId"].as_str() != p.app.bundle_id.as_deref()
        || p.app.sku.as_deref().is_some_and(|s| s != sku)
    {
        return Err(scope());
    }
    let mut budget = MAX_BYTES;
    let mut sum = 0_i64;
    for day in &w.dates {
        d.left()?;
        let temp = scratch()?;
        let dir = temp.path().canonicalize()?;
        let out = dir.join("sales.tsv.gz");
        let meta = download(
            cli,
            &[
                "analytics",
                "sales",
                "--type",
                "SALES",
                "--subtype",
                "SUMMARY",
                "--frequency",
                "DAILY",
                "--date",
                day,
                "--allow-missing",
                "--decompress",
                "--output",
                out.to_str().ok_or_else(invalid)?,
                "--output-format",
                "json",
            ],
            &dir,
            d,
        )?;
        if meta["vendorNumber"] != vendor
            || meta["reportType"] != "SALES"
            || meta["reportSubType"] != "SUMMARY"
            || meta["frequency"] != "DAILY"
            || meta["reportDate"] != *day
        {
            return Err(scope());
        }
        if meta["available"] == false {
            if w.details {
                m.daily.push(Day::new(day, State::Unavailable, None, None));
            }
            continue;
        }
        let file = checked_file(&dir, &meta, &mut budget)?;
        let value = units(file, app, sku, day, d)?;
        if let Some(n) = value {
            sum = sum.checked_add(n).ok_or_else(invalid)?;
            m.available_dates.push(day.clone());
        }
        if w.details {
            m.daily.push(Day::new(
                day,
                if value.is_some() {
                    State::Observed
                } else {
                    State::MissingOrSuppressed
                },
                value.map(Amount::Count),
                None,
            ));
        }
    }
    if m.available_dates.is_empty() {
        return Err(empty());
    }
    Ok(Amount::Count(sum))
}

pub(super) fn collect(
    p: &AutomationProject,
    bundle: &str,
    w: &Window,
    d: Deadline,
    collection: Collection,
) -> Outcome<Vec<Metric>> {
    let mut asc = Asc(Cli::verify_root(&p.root, d)?);
    let app = asc.bind_bundle(
        bundle,
        p.asc_id().as_deref(),
        p.team().ok_or_else(scope)?,
        d,
    )?;
    let mut metrics = downloads(&mut asc.0, &app, w, d).unwrap_or_else(|e| {
        vec![
            Metric::new(
                "downloads",
                REPORT,
                "iOS device events",
                "Apple reports can lag two days.",
            )
            .finish(Err(e)),
        ]
    });
    // Portfolio reads app-scoped downloads, not vendor-wide Sales and Trends.
    if collection != Collection::App {
        return Ok(metrics);
    }
    let mut m = Metric::new(
        "app_units",
        "Sales and Trends: net iOS app units including refunds, excluding IAP, bundles, updates and redownloads.",
        "units",
        "Pacific report dates matching the requested day labels, not UTC instants. Usually available next day by 08:00 PT.",
    );
    m.timezone = "America/Los_Angeles";
    let result = sales(&mut asc.0, p, &app, w, d, &mut m);
    metrics.push(m.finish(result));
    Ok(metrics)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        fs,
        time::{Duration, Instant},
    };

    fn deadline() -> Deadline {
        Deadline(Instant::now() + Duration::from_secs(5))
    }

    struct Fake(usize, Value);
    impl Transport for Fake {
        fn call(&mut self, mutate: bool, args: &[&OsStr], _: Deadline) -> Outcome<Response> {
            assert!(!mutate);
            self.0 += 1;
            let data = match self.0 {
                1 => {
                    assert_eq!(
                        args,
                        ["analytics", "requests", "--app", "11", "--paginate"].map(OsStr::new)
                    );
                    json!([{"type":"analyticsReportRequests","id":"r","attributes":{"accessType":"ONGOING","stoppedDueToInactivity":false}}])
                }
                2 => {
                    assert_eq!(
                        args,
                        [
                            "analytics",
                            "reports",
                            "list",
                            "--request-id",
                            "r",
                            "--paginate"
                        ]
                        .map(OsStr::new)
                    );
                    self.1.take()
                }
                3 => {
                    assert_eq!(
                        args,
                        [
                            "analytics",
                            "instances",
                            "list",
                            "--report-id",
                            "standard",
                            "--granularity",
                            "DAILY",
                            "--limit",
                            "1"
                        ]
                        .map(OsStr::new)
                    );
                    self.1.take()
                }
                _ => unreachable!(),
            };
            Ok(Response {
                code: 0,
                stdout: json!({"data":data}).to_string().into_bytes(),
                stderr: vec![],
            })
        }
    }

    #[test]
    fn only_existing_standard_reports_are_selected() {
        let mut rows = json!([{"type":"analyticsReports","id":"detail","attributes":{"name":"App Downloads Detailed"}},
            {"type":"analyticsReports","id":"standard","attributes":{"name":"App Downloads Standard"}}]);
        let target = report(&mut Fake(0, rows.clone()), "11", deadline()).unwrap();
        assert_eq!(target.report, "standard");
        rows[0]["attributes"]["name"] = json!("App Store Downloads Standard");
        assert!(report(&mut Fake(0, rows), "11", deadline()).is_err());
    }

    #[test]
    fn unpublished_downloads_are_neither_zero_nor_an_access_error() {
        let missing = daily_instances(&mut Fake(2, json!([])), "standard", deadline()).unwrap_err();
        assert_eq!(missing.code, "downloads_not_reported");
        let mut rows = json!([{"type":"analyticsReportInstances","id":"day1","attributes":{"granularity":"DAILY"}}]);
        daily_instances(&mut Fake(2, rows.clone()), "standard", deadline()).unwrap();
        rows[0]["attributes"]["granularity"] = json!("WEEKLY");
        assert!(daily_instances(&mut Fake(2, rows), "standard", deadline()).is_err());
    }

    #[test]
    fn corrections_replace_the_entire_day_across_segments_in_any_order() {
        let w = Window::new(1_709_251_200, 7).unwrap();
        let tmp = scratch().unwrap();
        let root = tmp.path();
        let part = |dir: &Path, id: &str, rows: &str| {
            let file = dir.join(id);
            let text = format!("Date\tApp Apple Identifier\tDevice\tDownload Type\tCounts\n{rows}");
            fs::write(&file, &text).unwrap();
            json!({"segmentId":id,"decompressedPath":file,"decompressedSize":text.len()})
        };
        let old = root.join("a");
        let new = root.join("b");
        fs::create_dir(&old).unwrap();
        fs::create_dir(&new).unwrap();
        let meta = json!({"instances":[
            {"instanceId":"b","outputDir":new,"processingDate":"2024-03-01","segments":[
                part(&new,"b1","2024-02-28\t11\tiPhone\tFirst-time Download\t3\n2024-02-29\t11\tiPad\tRestore\t4\n"),
                part(&new,"b2","2024-02-28\t11\tiPhone\tFirst-time Download\t1\n2024-02-28\t11\tMac\tRedownload\t22\n")]},
            {"instanceId":"a","outputDir":old,"processingDate":"2024-02-29","segments":[
                part(&old,"a1","2024-02-28\t11\tiPhone\tRedownload\t9\n")]}
        ]});
        let days = batches(&meta, root, "11", &w, deadline()).unwrap();
        assert_eq!(
            days["2024-02-28"],
            ("2024-03-01", Some([Some(4), None, None, None, None]))
        );
        assert_eq!(
            days["2024-02-29"],
            ("2024-03-01", Some([None, None, None, None, Some(4)]))
        );
        assert!(batches(&meta, root, "12", &w, deadline()).is_err());
    }

    #[test]
    fn sales_are_not_downloads_iap_or_other_apps() {
        let tmp = scratch().unwrap();
        let file = tmp.path().join("sales.tsv");
        let headers =
            "Apple Identifier\tSKU\tBegin Date\tEnd Date\tProduct Type Identifier\tDevice\tUnits\n";
        let row = |id, kind: &str, value| {
            format!("{id}\tReader\t02/29/2024\t02/29/2024\t{kind}\tiPhone\t{value}.00\n")
        };
        let read = |id| units(&file, id, "Reader", "2024-02-29", deadline()).unwrap();
        fs::write(
            &file,
            format!(
                "{headers}{}{}{}{}",
                row(11, "1F", 5),
                row(11, "1F", -1),
                row(11, "7", 10),
                row(22, "IA1", 80)
            ),
        )
        .unwrap();
        assert_eq!(read("11"), Some(4));
        assert_eq!(read("22"), None);
        assert!(units(&file, "11", "Other", "2024-02-29", deadline()).is_err());
    }
}
