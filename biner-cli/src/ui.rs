//! Drive the app UI on the active pinned simulator through a private, trusted idb companion.
use crate::{
    build_process,
    operation::{self, Common, Failed, Outcome, Report, Role},
    process,
    record::{self, Recorder},
    release_asc,
    runtime::{self, Runtime},
};
use serde::Serialize;
use serde_json::Value;
use std::{
    fs,
    os::unix::{
        fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MAX_ACTIONS: usize = 16;
const MAX_ELEMENTS: usize = 200;
const MAX_FIELD: usize = 200;
const MAX_COORDINATE: u32 = 4096;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    /// Ordered UI action, repeat up to 16: tap:X,Y | tap-id:ID | tap-label:LABEL | type:TEXT |
    /// swipe:X1,Y1,X2,Y2 | wait-id:ID | wait-label:LABEL | pause:MS. Stops at the first failure.
    #[arg(long = "action", value_name = "ACTION", value_parser = parse_action)]
    actions: Vec<UiAction>,
    /// Return interactable accessibility elements after the actions (default when no action is given).
    #[arg(long)]
    describe: bool,
    /// Seconds a wait-id or wait-label action waits for its element.
    #[arg(long, value_name = "SECONDS", default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=60))]
    wait_timeout: u64,
    /// Record the screen during the actions as a private H.264 video (result.video).
    #[arg(long)]
    record: bool,
    /// Use the peer only for an explicit sequential CloudKit QA phase.
    #[arg(long, value_enum, default_value = "primary")]
    simulator: Role,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UiAction {
    Tap { x: u32, y: u32 },
    TapId(String),
    TapLabel(String),
    Type(String),
    Swipe { x1: u32, y1: u32, x2: u32, y2: u32 },
    WaitId(String),
    WaitLabel(String),
    Pause(u64),
}

impl UiAction {
    fn kind(&self) -> &'static str {
        match self {
            Self::Tap { .. } => "tap",
            Self::TapId(_) => "tap-id",
            Self::TapLabel(_) => "tap-label",
            Self::Type(_) => "type",
            Self::Swipe { .. } => "swipe",
            Self::WaitId(_) => "wait-id",
            Self::WaitLabel(_) => "wait-label",
            Self::Pause(_) => "pause",
        }
    }

    /// `idb ui` arguments and the failure code; free text always follows `--`.
    /// A pause runs locally and has no idb arguments.
    fn argv(&self, wait_timeout: u64) -> Option<(Vec<String>, &'static str)> {
        let owned = |parts: &[&str]| parts.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let marker = |command: &str, key: &str, value: &str| {
            owned(&[command, "--match-key", key, "--json", "--", value])
        };
        let wait = |key: &str, value: &str| {
            owned(&[
                "wait",
                "--match-key",
                key,
                "--timeout",
                &wait_timeout.to_string(),
                "--json",
                "--",
                value,
            ])
        };
        Some(match self {
            Self::Tap { x, y } => (
                owned(&["tap", &x.to_string(), &y.to_string(), "--json"]),
                "ui_action_failed",
            ),
            Self::TapId(id) => (marker("tap", "AXUniqueId", id), "ui_action_failed"),
            Self::TapLabel(label) => (marker("tap", "AXLabel", label), "ui_action_failed"),
            Self::Type(text) => (owned(&["text", "--json", "--", text]), "ui_action_failed"),
            Self::Swipe { x1, y1, x2, y2 } => {
                let mut argv = vec!["swipe".to_owned()];
                argv.extend([x1, y1, x2, y2].map(u32::to_string));
                argv.push("--json".to_owned());
                (argv, "ui_action_failed")
            }
            Self::WaitId(id) => (wait("AXUniqueId", id), "ui_element_not_found"),
            Self::WaitLabel(label) => (wait("AXLabel", label), "ui_element_not_found"),
            Self::Pause(_) => return None,
        })
    }
}

fn coordinates<const N: usize>(raw: &str) -> Option<[u32; N]> {
    let mut values = [0; N];
    let mut parts = raw.split(',');
    for value in &mut values {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) || part.len() > 4 {
            return None;
        }
        *value = part.parse().ok().filter(|v| *v <= MAX_COORDINATE)?;
    }
    parts.next().is_none().then_some(values)
}

fn text(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() || raw.len() > 256 || raw.chars().any(char::is_control) {
        return Err("UI action text must be 1–256 bytes without control characters");
    }
    Ok(raw.to_owned())
}

pub(crate) fn parse_action(raw: &str) -> Result<UiAction, &'static str> {
    const COORDINATES: &str =
        "UI action coordinates are whole points from 0 to 4096, comma-separated without spaces";
    let (kind, value) = raw.split_once(':').ok_or(
        "use KIND:VALUE, for example tap:120,640, tap-id:ID, type:TEXT or wait-label:LABEL",
    )?;
    Ok(match kind {
        "tap" => {
            let [x, y] = coordinates(value).ok_or(COORDINATES)?;
            UiAction::Tap { x, y }
        }
        "swipe" => {
            let [x1, y1, x2, y2] = coordinates(value).ok_or(COORDINATES)?;
            UiAction::Swipe { x1, y1, x2, y2 }
        }
        "tap-id" => UiAction::TapId(text(value)?),
        "tap-label" => UiAction::TapLabel(text(value)?),
        "type" => UiAction::Type(text(value)?),
        "wait-id" => UiAction::WaitId(text(value)?),
        "wait-label" => UiAction::WaitLabel(text(value)?),
        "pause" => UiAction::Pause(
            value
                .parse::<u64>()
                .ok()
                .filter(|ms| (1..=10_000).contains(ms) && value.bytes().all(|b| b.is_ascii_digit()))
                .ok_or("pause takes 1–10000 milliseconds")?,
        ),
        _ => {
            return Err(
                "unknown UI action; use tap, tap-id, tap-label, type, swipe, wait-id, wait-label or pause",
            );
        }
    })
}

/// Trusted `idb` client and `idb_companion` executables outside the project.
pub(crate) struct Idb {
    pub client: PathBuf,
    pub companion: PathBuf,
}

impl Idb {
    pub(crate) fn resolve(root: &Path) -> Outcome<Self> {
        let mut tools = process::Tools::new(Some(root));
        let client =
            release_asc::trusted_tool(&mut tools, "idb", "ui_tool_unavailable")?.to_path_buf();
        let companion =
            release_asc::trusted_tool(&mut tools, "idb_companion", "ui_tool_unavailable")?
                .to_path_buf();
        Ok(Self { client, companion })
    }
}

/// One private companion bound to the active pin through a socket in a 0700 directory.
pub(crate) struct Session {
    child: Child,
    dir: tempfile::TempDir,
    sock: PathBuf,
}

fn companion_failed(message: &str) -> Failed {
    Failed::new("ui_companion_failed", message)
}

impl Session {
    pub(crate) fn start(rt: &Runtime<'_>, idb: &Idb) -> Outcome<Self> {
        rt.require_active()?;
        let dir = tempfile::Builder::new()
            .prefix("bui-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(std::env::temp_dir())?;
        let sock = dir.path().join("c.sock");
        if sock.as_os_str().len() >= 100 {
            return Err(Failed::new(
                "ui_socket_path_too_long",
                "The temporary directory path is too long for a private companion socket; use a shorter TMPDIR.",
            ));
        }
        let log = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.path().join("companion.log"))?;
        let mut command = Command::new(&idb.companion);
        command
            .args(["--udid", rt.pin(), "--grpc-domain-sock"])
            .arg(&sock)
            .env_clear()
            .env("PATH", process::SYSTEM_PATH)
            .env("HOME", &rt.host.home)
            .env("DEVELOPER_DIR", &rt.xcode.developer)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0);
        let child = command
            .spawn()
            .map_err(|_| companion_failed("Could not start the trusted idb_companion."))?;
        // Dropping the session on any failure below stops the companion group.
        let mut session = Self { child, dir, sock };
        let ready = rt.deadline.capped(Duration::from_secs(20));
        loop {
            if build_process::cancelled() {
                return Err(Failed::new("cancelled", "UI automation was cancelled."));
            }
            if session.child.try_wait()?.is_some() {
                return Err(companion_failed(
                    "idb_companion exited before it was ready; check that it supports the selected Xcode and simulator.",
                ));
            }
            if fs::symlink_metadata(&session.sock).is_ok_and(|m| m.file_type().is_socket()) {
                return Ok(session);
            }
            rt.deadline.left()?;
            let left = ready
                .left()
                .map_err(|_| companion_failed("idb_companion did not become ready in time."))?;
            thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    fn idb(&self, idb: &Idb, rt: &Runtime<'_>, args: &[String]) -> Outcome<operation::Captured> {
        let mut command = Command::new(&idb.client);
        command
            .arg("--companion")
            .arg(&self.sock)
            .arg("ui")
            .args(args)
            .env_clear()
            .env("PATH", process::SYSTEM_PATH)
            .env("HOME", self.dir.path())
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        operation::capture(command, rt.deadline, 4 * 1024 * 1024)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let group = -(self.child.id() as i32);
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        unsafe { libc::kill(group, libc::SIGTERM) };
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        unsafe { libc::kill(group, libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

#[derive(Serialize)]
pub(crate) struct Frame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Serialize)]
pub(crate) struct Element {
    pub label: Option<String>,
    pub id: Option<String>,
    pub value: Option<String>,
    pub role: Option<String>,
    pub frame: Option<Frame>,
}

fn describe_unverified() -> Failed {
    Failed::new(
        "ui_describe_unverified",
        "idb did not return a readable accessibility description of the screen.",
    )
}

fn element(row: &Value, rt: &Runtime<'_>, truncated: &mut bool) -> Element {
    let mut field = |keys: &[&str]| {
        let raw = keys.iter().find_map(|key| row.get(*key)?.as_str())?;
        let clean = rt.clean(raw, truncated);
        if clean.chars().count() > MAX_FIELD {
            *truncated = true;
            Some(clean.chars().take(MAX_FIELD).collect())
        } else {
            Some(clean)
        }
    };
    let label = field(&["AXLabel"]);
    let id = field(&["AXUniqueId"]);
    let value = field(&["AXValue"]);
    let role = field(&["type", "role"]);
    let frame = row.get("frame").and_then(|frame| {
        let number = |key: &str| frame.get(key)?.as_f64().filter(|v| v.is_finite());
        Some(Frame {
            x: number("x")?,
            y: number("y")?,
            width: number("width")?,
            height: number("height")?,
        })
    });
    Element {
        label,
        id,
        value,
        role,
        frame,
    }
}

/// Interactable elements on screen, capped at 200; the flag reports any truncation.
pub(crate) fn describe(
    session: &Session,
    idb: &Idb,
    rt: &Runtime<'_>,
) -> Outcome<(Vec<Element>, bool)> {
    let output = session.idb(
        idb,
        rt,
        &["describe-all", "--json", "--filter", "interactable"].map(str::to_owned),
    )?;
    if !output.status.success() || output.truncated {
        return Err(describe_unverified());
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| describe_unverified())?;
    let rows = match serde_json::from_str::<Vec<Value>>(text) {
        Ok(rows) => rows,
        Err(_) => text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| describe_unverified())?,
    };
    if !rows.iter().all(Value::is_object) {
        return Err(describe_unverified());
    }
    let mut truncated = rows.len() > MAX_ELEMENTS;
    let elements = rows
        .iter()
        .take(MAX_ELEMENTS)
        .map(|row| element(row, rt, &mut truncated))
        .collect();
    Ok((elements, truncated))
}

#[derive(Serialize)]
pub(crate) struct ActionOutcome {
    pub index: usize,
    pub kind: &'static str,
    pub status: &'static str,
}

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    simulator_role: Role,
    pub actions: Vec<ActionOutcome>,
    pub elements: Option<Vec<Element>>,
    pub elements_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<record::Video>,
}

fn too_many(actions: &[UiAction]) -> Outcome {
    if actions.len() > MAX_ACTIONS {
        return Err(Failed::new(
            "too_many_ui_actions",
            "Pass at most 16 UI actions.",
        ));
    }
    Ok(())
}

pub(crate) fn run(args: Args) -> u8 {
    let Args {
        common,
        actions,
        describe,
        wait_timeout,
        record,
        simulator,
    } = args;
    Report::<ResultFields>::perform("ui", &common, |report, deadline| {
        report.result.simulator_role = simulator;
        too_many(&actions)?;
        let host = runtime::system_host()?;
        let rt = Runtime::resolve(
            &host,
            common.project.as_deref(),
            simulator,
            false,
            report,
            deadline,
        )?;
        let idb = Idb::resolve(&rt.root)?;
        execute(&rt, &idb, &actions, describe, wait_timeout, record, report)
    })
}

/// Runs the actions in order, stopping at the first failure, then optionally describes the screen.
/// With `record`, a private video covers the actions and description; an action failure
/// takes precedence over a recording failure.
pub(crate) fn execute(
    rt: &Runtime<'_>,
    idb: &Idb,
    actions: &[UiAction],
    describe: bool,
    wait_timeout: u64,
    record: bool,
    report: &mut Report<ResultFields>,
) -> Outcome {
    report.result.simulator_role = rt.role;
    too_many(actions)?;
    report.result.actions = actions
        .iter()
        .enumerate()
        .map(|(index, action)| ActionOutcome {
            index: index + 1,
            kind: action.kind(),
            status: "not_run",
        })
        .collect();
    report.stage = "ui_session";
    let session = Session::start(rt, idb)?;
    let recorder = if record {
        report.stage = "ui_record";
        Some(Recorder::start(rt)?)
    } else {
        None
    };
    report.stage = "ui_actions";
    let outcome = perform(rt, idb, &session, actions, describe, wait_timeout, report);
    let mut video_error = None;
    if let Some(recorder) = recorder {
        match recorder.finish(rt) {
            Ok((path, video)) => {
                report.artifact("device_video", &path);
                report.result.video = Some(video);
            }
            Err(e) => video_error = Some(e),
        }
    }
    drop(session);
    outcome?;
    if let Some(e) = video_error {
        return Err(e);
    }
    report.stage = "ui_done";
    Ok(())
}

fn perform(
    rt: &Runtime<'_>,
    idb: &Idb,
    session: &Session,
    actions: &[UiAction],
    describe: bool,
    wait_timeout: u64,
    report: &mut Report<ResultFields>,
) -> Outcome {
    for (index, action) in actions.iter().enumerate() {
        let Some((argv, code)) = action.argv(wait_timeout) else {
            if let UiAction::Pause(ms) = action {
                thread::sleep(Duration::from_millis(*ms).min(rt.deadline.left()?));
            }
            report.result.actions[index].status = "done";
            continue;
        };
        let outcome = session.idb(idb, rt, &argv);
        if !outcome.as_ref().is_ok_and(|output| output.status.success()) {
            report.result.actions[index].status = "failed";
            outcome?;
            return Err(Failed::new(
                code,
                format!(
                    "idb could not complete UI action {} ({}); inspect the screen with --describe.",
                    index + 1,
                    action.kind()
                ),
            ));
        }
        report.result.actions[index].status = "done";
    }
    if describe || actions.is_empty() {
        report.stage = "ui_describe";
        let (elements, truncated) = self::describe(session, idb, rt)?;
        report.result.elements = Some(elements);
        report.result.elements_truncated = truncated;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_parse_only_bounded_coordinates_and_printable_text() {
        assert_eq!(parse_action("tap:1,2"), Ok(UiAction::Tap { x: 1, y: 2 }));
        assert_eq!(
            parse_action("swipe:1,2,3,4"),
            Ok(UiAction::Swipe {
                x1: 1,
                y1: 2,
                x2: 3,
                y2: 4
            })
        );
        assert_eq!(
            parse_action("type:a:b"),
            Ok(UiAction::Type("a:b".to_owned()))
        );
        for invalid in [
            "type:",
            "type:a\u{7}b",
            "tap:5000,1",
            "tap:1,2,3",
            "tap:1, 2",
            "tap:+1,2",
            "swipe:1,2,3",
            "bogus:1",
            "tap",
            "pause:0",
            "pause:10001",
            "pause:+5",
            "pause:",
        ] {
            assert!(parse_action(invalid).is_err(), "{invalid}");
        }
        assert!(parse_action(&format!("tap-id:{}", "a".repeat(257))).is_err());
        assert_eq!(parse_action("pause:250"), Ok(UiAction::Pause(250)));
    }

    #[test]
    fn free_text_always_follows_the_option_terminator() {
        let (argv, code) = UiAction::Type("--json".into()).argv(10).unwrap();
        assert_eq!(argv, ["text", "--json", "--", "--json"]);
        assert_eq!(code, "ui_action_failed");
        let (argv, code) = UiAction::WaitLabel("Done".into()).argv(7).unwrap();
        assert!(UiAction::Pause(5).argv(7).is_none());
        assert_eq!(
            argv,
            [
                "wait",
                "--match-key",
                "AXLabel",
                "--timeout",
                "7",
                "--json",
                "--",
                "Done"
            ]
        );
        assert_eq!(code, "ui_element_not_found");
    }
}
