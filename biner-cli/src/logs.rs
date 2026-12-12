use crate::{
    operation::{self, Common, Failed, Outcome, Report, Role},
    run::single_component,
    runtime::{self, Runtime},
    simulator::udid,
};
mod follow;
pub(crate) use follow::follow;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    ffi::CString,
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const LOG_BYTES: usize = 8 * 1024 * 1024;
const CRASH_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CRASHES: usize = 20;

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    simulator_role: Role,
    bundle_id: Option<String>,
    since_minutes: u32,
    entries: Vec<Entry>,
    unified_log: Option<&'static str>,
    crash_reports: Option<&'static str>,
    crashes: Vec<Crash>,
    malformed_events: usize,
}

#[derive(Serialize)]
struct Entry {
    timestamp: String,
    severity: Option<String>,
    category: Option<String>,
    message: String,
    source: &'static str,
}

#[derive(Serialize)]
struct Crash {
    timestamp: String,
    pid: Option<u64>,
    signal: Option<String>,
    reason: Option<String>,
    source: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEvent<'a> {
    timestamp: &'a str,
    process_image_path: Option<std::borrow::Cow<'a, str>>,
    subsystem: Option<std::borrow::Cow<'a, str>>,
    message_type: Option<std::borrow::Cow<'a, str>>,
    category: Option<std::borrow::Cow<'a, str>>,
    event_message: String,
}

pub(crate) fn parse_since(value: &str) -> Result<u32, String> {
    let factor = match value.as_bytes().last() {
        Some(b'm') => 1,
        Some(b'h') => 60,
        Some(b'd') => 1440,
        _ => 0,
    };
    let digits = value.get(..value.len().saturating_sub(1)).unwrap_or("");
    if factor != 0
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && let Some(minutes) = digits
            .parse::<u32>()
            .ok()
            .and_then(|n| n.checked_mul(factor))
            .filter(|n| (1..=1440).contains(n))
    {
        return Ok(minutes);
    }
    Err("expected 1m–24h using an m, h or d suffix".into())
}

pub(crate) fn run(common: Common, role: Role, since_minutes: u32, limit: u32) -> u8 {
    Report::<ResultFields>::perform("logs", &common, |report, deadline| {
        report.result.simulator_role = role;
        report.result.since_minutes = since_minutes;
        let host = runtime::system_host()?;
        let rt = Runtime::resolve(
            &host,
            common.project.as_deref(),
            role,
            false,
            report,
            deadline,
        )?;
        collect(&rt, since_minutes, limit, None, !common.json, report)
    })
}

pub(crate) fn collect(
    rt: &Runtime<'_>,
    since_minutes: u32,
    limit: u32,
    since_unix: Option<u64>,
    text: bool,
    report: &mut Report<ResultFields>,
) -> Outcome {
    report.result.simulator_role = rt.role;
    report.result.since_minutes = since_minutes;
    let bundle = rt.bundle_id()?;
    report.result.bundle_id = Some(bundle.into());
    rt.require_active()?;
    let app = installed(rt, bundle)?;
    let predicate = app.predicate(bundle).ok_or_else(installed_error)?;
    report.stage = "collecting";
    let output = rt.sim(
        &[
            "spawn",
            rt.pin(),
            "log",
            "show",
            "--style",
            "ndjson",
            "--last",
            &format!("{since_minutes}m"),
            "--predicate",
            &predicate,
            "--no-pager",
            "--info",
        ],
        LOG_BYTES,
    )?;
    let mut clipped = output.truncated;
    report.logs_truncated = output.truncated;
    if output.status.success() {
        let (entries, problems, complete) = events(
            &output.stdout,
            |event| app.attributed(event, bundle),
            limit as usize,
            &mut clipped,
            &|s, clipped| rt.clean(s, clipped),
        );
        report.result.entries = entries;
        report.result.malformed_events = problems;
        report.result.unified_log = Some(if complete && problems == 0 && !output.truncated {
            "verified"
        } else {
            "partial"
        });
    } else {
        report.result.unified_log = Some("unavailable");
    }
    let host_crashes = rt.host.home.join("Library/Logs/DiagnosticReports");
    let min = since_unix
        .unwrap_or_else(|| operation::now().saturating_sub(u64::from(since_minutes) * 60));
    let (source, crashes) = crash_reports(rt, &app, &host_crashes, min, &mut clipped)?;
    report.result.crashes = crashes;
    report.result.crash_reports = Some(source);
    if text {
        report.text.push(format!(
            "{} log entries, {} attributed crash reports ({source})",
            report.result.entries.len(),
            report.result.crashes.len()
        ));
        report
            .text
            .extend(report.result.entries.iter().take(8).map(|entry| {
                format!(
                    "{} {} {}",
                    entry.timestamp,
                    entry.severity.as_deref().unwrap_or("-"),
                    entry.message
                )
            }));
    }
    report.diagnostics_truncated = clipped;
    rt.require_active()?;
    if report.result.unified_log == Some("unavailable")
        || report.result.unified_log == Some("partial") && report.result.entries.is_empty()
    {
        return Err(Failed::blocked(
            "unified_log_unverified",
            "simctl did not return complete attributable app logs. Inspect crash evidence separately.",
        ));
    }
    report.stage = "collected";
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Coverage {
    pub entries: usize,
    pub crashes: usize,
    pub unified_log: String,
    pub crash_reports: String,
}

impl ResultFields {
    pub(crate) fn coverage(&self) -> Coverage {
        Coverage {
            entries: self.entries.len(),
            crashes: self.crashes.len(),
            unified_log: self.unified_log.unwrap_or("unavailable").into(),
            crash_reports: self.crash_reports.unwrap_or("unavailable").into(),
        }
    }
}

struct Installed {
    device_data: PathBuf,
    executable: PathBuf,
}

fn installed_error() -> Failed {
    Failed::blocked(
        "installed_app_unverified",
        "Run the intended app on the selected simulator; its installed executable could not be verified.",
    )
}

fn installed(rt: &Runtime<'_>, bundle: &str) -> Outcome<Installed> {
    let out = rt.sim(&["get_app_container", rt.pin(), bundle, "app"], 16 * 1024)?;
    if !out.status.success() || out.truncated {
        return Err(installed_error());
    }
    let raw = std::str::from_utf8(&out.stdout)
        .map_err(|_| installed_error())?
        .trim_end_matches('\n');
    if raw.chars().any(char::is_control) {
        return Err(installed_error());
    }
    let app = Path::new(raw);
    let devices = rt.host.home.join("Library/Developer/CoreSimulator/Devices");
    let tail = app.strip_prefix(&devices).map_err(|_| installed_error())?;
    let native_pin = tail
        .iter()
        .next()
        .and_then(|s| s.to_str())
        .filter(|pin| pin.eq_ignore_ascii_case(rt.pin()))
        .ok_or_else(installed_error)?;
    let device_data = devices.join(native_pin).join("data");
    // CoreSimulator creates its data directory group-writable below the private Library.
    if operation::owned_path(&rt.host.home, &devices.join(native_pin), true).is_err()
        || !device_data.symlink_metadata().is_ok_and(|m| {
            m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o002 == 0
        })
        || !operation::owned_path(&device_data, app, true)
            .is_ok_and(|_| app.canonicalize().is_ok_and(|p| p == app))
    {
        return Err(installed_error());
    }
    let info = app.join("Info.plist");
    operation::owned_path(app, &info, false).map_err(|_| installed_error())?;
    let metadata = rt.host.plist(&info).ok_or_else(installed_error)?;
    if metadata["CFBundleIdentifier"] != bundle || metadata["CFBundlePackageType"] != "APPL" {
        return Err(installed_error());
    }
    let executable = app.join(
        metadata["CFBundleExecutable"]
            .as_str()
            .filter(|n| single_component(n))
            .ok_or_else(installed_error)?,
    );
    operation::owned_path(app, &executable, false).map_err(|_| installed_error())?;
    if !device_executable(&device_data, &executable, &executable) {
        return Err(installed_error());
    }
    Ok(Installed {
        device_data,
        executable,
    })
}

impl Installed {
    fn predicate(&self, bundle: &str) -> Option<String> {
        let exact = literal(self.executable.to_str()?)?;
        let prefix = literal(&format!(
            "{}/Containers/Bundle/Application/",
            self.device_data.to_str()?
        ))?;
        let suffix = literal(&format!(
            "/{}/{}",
            self.executable.parent()?.file_name()?.to_str()?,
            self.executable.file_name()?.to_str()?
        ))?;
        let subsystem = literal(bundle)?;
        Some(format!(
            "processImagePath == {exact} OR (subsystem == {subsystem} AND processImagePath BEGINSWITH {prefix} AND processImagePath ENDSWITH {suffix})"
        ))
    }

    fn attributed(&self, event: &RawEvent<'_>, bundle: &str) -> bool {
        event.process_image_path.as_deref().is_some_and(|path| {
            let path = Path::new(path);
            path == self.executable
                || event.subsystem.as_deref() == Some(bundle)
                    && device_executable(&self.device_data, &self.executable, path)
        })
    }
}

fn literal(value: &str) -> Option<String> {
    (!value.chars().any(char::is_control))
        .then(|| format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")))
}

fn events(
    bytes: &[u8],
    attributed: impl Fn(&RawEvent<'_>) -> bool,
    limit: usize,
    clipped: &mut bool,
    clean: &impl Fn(&str, &mut bool) -> String,
) -> (Vec<Entry>, usize, bool) {
    let mut entries = Vec::new();
    let mut malformed = 0;
    let mut complete = false;
    for line in bytes
        .split(|&b| b == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|l| !l.is_empty())
    {
        match serde_json::from_slice::<RawEvent<'_>>(line) {
            Ok(event) if attributed(&event) => entries.push(Entry {
                timestamp: clean(event.timestamp, clipped),
                severity: event.message_type.as_deref().map(|s| clean(s, clipped)),
                category: event.category.as_deref().map(|s| clean(s, clipped)),
                message: clean(&event.event_message, clipped),
                source: "unified_log",
            }),
            Ok(_) => (),
            Err(_)
                if serde_json::from_slice::<Value>(line)
                    .is_ok_and(|v| v["finished"] == 1 && v["count"].is_u64()) =>
            {
                complete = true
            }
            Err(_) => malformed += 1,
        }
    }
    entries.sort_unstable_by(|a, b| {
        (&b.timestamp, &a.message, &a.category, &a.severity).cmp(&(
            &a.timestamp,
            &b.message,
            &b.category,
            &b.severity,
        ))
    });
    *clipped |= entries.len() > limit;
    entries.truncate(limit);
    (entries, malformed, complete)
}

fn device_executable(device: &Path, installed: &Path, supplied: &Path) -> bool {
    supplied
        .strip_prefix(device)
        .is_ok_and(|tail| application_tail(installed, tail))
}

fn crash_executable(app: &Installed, supplied: &Path) -> bool {
    if device_executable(&app.device_data, &app.executable, supplied) {
        return true;
    }
    // Apple's IPS writer can replace the account component with the literal USER.
    let base = "/Users/USER/Library/Developer/CoreSimulator/Devices";
    let Some(pin) = app
        .device_data
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .filter(|p| udid(p))
    else {
        return false;
    };
    let Ok(relative) = supplied.strip_prefix(base) else {
        return false;
    };
    let Some(device) = relative
        .components()
        .next()
        .and_then(|c| c.as_os_str().to_str())
    else {
        return false;
    };
    device.eq_ignore_ascii_case(pin)
        && relative
            .strip_prefix(Path::new(device).join("data"))
            .is_ok_and(|tail| application_tail(&app.executable, tail))
}

fn application_tail(installed: &Path, tail: &Path) -> bool {
    let Ok(tail) = tail.strip_prefix("Containers/Bundle/Application") else {
        return false;
    };
    let mut parts = tail.iter();
    parts.next().and_then(|p| p.to_str()).is_some_and(udid)
        && parts.next() == installed.parent().and_then(Path::file_name)
        && parts.next() == installed.file_name()
        && parts.next().is_none()
}

fn crash_reports(
    rt: &Runtime<'_>,
    app: &Installed,
    root: &Path,
    min: u64,
    clipped: &mut bool,
) -> Outcome<(&'static str, Vec<Crash>)> {
    let mut crashes = Vec::new();
    let mut partial = false;
    if root
        .parent()
        .is_none_or(|p| operation::owned_path(&rt.host.home, p, true).is_err())
        || !root.symlink_metadata().is_ok_and(|m| {
            m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o002 == 0
        })
    {
        return Ok(("unavailable", crashes));
    }
    let Ok(dir) = fs::read_dir(root) else {
        return Ok(("unavailable", crashes));
    };
    let Some(name) = app.executable.file_name().and_then(|name| name.to_str()) else {
        return Ok(("unavailable", crashes));
    };
    let prefix = format!("{name}-");
    let mut files = 0;
    let bundle = rt.bundle_id()?;
    for (index, entry) in dir.enumerate() {
        if index >= 2048 {
            partial = true;
            break;
        }
        let Ok(entry) = entry else {
            partial = true;
            continue;
        };
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "ips")
            || !entry
                .file_name()
                .to_str()
                .is_some_and(|f| f.starts_with(&prefix))
        {
            continue;
        }
        rt.deadline.left()?;
        let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        else {
            partial = true;
            continue;
        };
        let Ok(meta) = file.metadata() else {
            partial = true;
            continue;
        };
        if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } {
            partial = true;
            continue;
        }
        if meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .is_some_and(|t| t.as_secs() < min)
        {
            continue;
        }
        if files >= 32 {
            partial = true;
            break;
        }
        files += 1;
        let mut bytes = Vec::new();
        if meta.len() > CRASH_BYTES
            || file.take(CRASH_BYTES + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() as u64 > CRASH_BYTES
        {
            partial = true;
            continue;
        }
        match crash(&bytes, app, bundle, min, &mut |s| rt.clean(s, clipped)) {
            Ok(Some(crash)) => crashes.push(crash),
            Ok(None) => {}
            Err(()) => partial = true,
        }
    }
    crashes.sort_unstable_by(|a, b| (&b.timestamp, &b.pid).cmp(&(&a.timestamp, &a.pid)));
    partial |= crashes.len() > MAX_CRASHES;
    crashes.truncate(MAX_CRASHES);
    *clipped |= partial;
    Ok((if partial { "partial" } else { "checked" }, crashes))
}

fn crash(
    bytes: &[u8],
    app: &Installed,
    bundle: &str,
    min: u64,
    clean: &mut impl FnMut(&str) -> String,
) -> Result<Option<Crash>, ()> {
    let first = bytes.iter().position(|&b| b == b'\n').ok_or(())?;
    let header: Value = serde_json::from_slice(&bytes[..first]).map_err(|_| ())?;
    if header["bug_type"] != "309" {
        return Ok(None);
    }
    let event: Value = serde_json::from_slice(&bytes[first + 1..]).map_err(|_| ())?;
    if event["bundleInfo"]["CFBundleIdentifier"] != bundle
        || !event["procPath"]
            .as_str()
            .is_some_and(|path| crash_executable(app, Path::new(path)))
    {
        return Ok(None);
    }
    let timestamp = event["captureTime"].as_str().ok_or(())?;
    let actual = parse_capture_time(timestamp).ok_or(())?;
    if actual < min || actual > operation::now().saturating_add(60) {
        return Ok(None);
    }
    Ok(Some(Crash {
        timestamp: clean(timestamp),
        pid: event["pid"].as_u64().filter(|&p| p > 0),
        signal: event["exception"]["signal"].as_str().map(&mut *clean),
        reason: event["termination"]["indicator"].as_str().map(clean),
        source: "local_ips",
    }))
}

fn parse_capture_time(s: &str) -> Option<u64> {
    let split = s.split_ascii_whitespace().collect::<Vec<_>>();
    let [date, time, offset] = split.as_slice() else {
        return None;
    };
    let (clock, nanos) = time.split_once('.').unwrap_or((time, ""));
    if !nanos.bytes().all(|b| b.is_ascii_digit())
        || date.len() != 10
        || clock.len() != 8
        || offset.len() != 5
    {
        return None;
    }
    let sign = match offset.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let hours: i64 = offset.get(1..3)?.parse().ok()?;
    let minutes: i64 = offset.get(3..5)?.parse().ok()?;
    if !(0..=23).contains(&hours) || !(0..=59).contains(&minutes) {
        return None;
    }
    let input = CString::new(format!("{date} {clock}")).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let end = unsafe { libc::strptime(input.as_ptr(), c"%Y-%m-%d %H:%M:%S".as_ptr(), &mut tm) };
    if end.is_null() || unsafe { *end } != 0 {
        return None;
    }
    let utc = unsafe { libc::timegm(&mut tm) };
    u64::try_from(utc - sign * (hours * 3600 + minutes * 60)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn log_predicate_and_parser_exclude_unrelated_processes() {
        assert_eq!(
            literal("/App \"name\"\\Exec").unwrap(),
            "\"/App \\\"name\\\"\\\\Exec\""
        );
        assert!(literal("/bad\npath").is_none());
        let exact = |event: &RawEvent<'_>| event.process_image_path.as_deref() == Some("/App");
        let raw = br#"{"timestamp":"2026-01-01 00:01:02","eventMessage":"Bearer simulated-secret","processImagePath":"/App"}
{"timestamp":"2026-01-01 00:01:03","eventMessage":"unrelated","processImagePath":"/App2"}
{"timestamp":"2026-01-01 00:01:04","eventMessage":"bad\u001b text","processImagePath":"/App"}
malformed
{"finished":1,"count":3}
"#;
        let mut clipped = false;
        let (entries, malformed, complete) =
            events(raw, exact, 1, &mut clipped, &crate::build_report::field);
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].message.contains('\u{1b}'));
        assert_eq!(malformed, 1);
        assert!(complete && clipped);
        let (all, _, _) = events(raw, exact, 2, &mut false, &crate::build_report::field);
        assert!(!all[1].message.contains("simulated-secret"));
        assert!(
            events(
                b"{\"finished\":1,\"count\":0}\n",
                exact,
                1,
                &mut false,
                &crate::build_report::field
            )
            .0
            .is_empty()
        );
    }

    #[test]
    fn crash_attribution_requires_exact_bundle_and_simulator_container() {
        let data = PathBuf::from("/fixture/22222222-2222-2222-2222-222222222222/data");
        let executable = data
            .join("Containers/Bundle/Application/11111111-1111-1111-1111-111111111111/App.app/App");
        let app = Installed {
            device_data: data,
            executable: executable.clone(),
        };
        let build = |path: &Path, bundle: &str| {
            format!(
                "{{\"bug_type\":\"309\"}}\n{}",
                json!({"bundleInfo":{"CFBundleIdentifier":bundle},"procPath":path,"captureTime":"2026-01-01 01:00:00.01 +0100","pid":42})
            )
        };
        let parse = |path: &Path, bundle, min| {
            crash(
                build(path, bundle).as_bytes(),
                &app,
                "test.example.app",
                min,
                &mut str::to_owned,
            )
            .unwrap()
        };
        assert_eq!(
            parse(&executable, "test.example.app", 1767225600)
                .unwrap()
                .pid,
            Some(42)
        );
        assert!(parse(&executable, "test.example.app", 1767225601).is_none());
        assert!(parse(&executable, "test.other.app", 0).is_none());
        let anonymized = Path::new(
            "/Users/USER/Library/Developer/CoreSimulator/Devices/22222222-2222-2222-2222-222222222222/data/Containers/Bundle/Application/11111111-1111-1111-1111-111111111111/App.app/App",
        );
        assert!(parse(anonymized, "test.example.app", 0).is_some());
        assert!(parse(Path::new("/foreign/App.app/App"), "test.example.app", 0).is_none());
        assert!(
            crash(
                b"not an ips",
                &app,
                "test.example.app",
                0,
                &mut str::to_owned
            )
            .is_err()
        );
    }

    #[test]
    fn window_is_bounded_without_lenient_numbers() {
        assert_eq!(parse_since("24h"), Ok(1440));
        assert_eq!(parse_since("1d"), Ok(1440));
        for bad in [
            "",
            "0m",
            "25h",
            "2d",
            "1s",
            "-1h",
            "+1m",
            "1💬",
            "9999999999999999999999m",
        ] {
            assert!(parse_since(bad).is_err());
        }
    }
}
