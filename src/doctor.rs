use crate::{
    config::{self, Project, Scope, Selection, Service},
    process::{self, Error, Output, Probe, Tools},
    report::{Report, State},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Instant,
};

pub fn run(explicit: Option<&Path>, auth: bool) -> Report {
    let start = Instant::now();
    let cwd = env::current_dir().ok();
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .and_then(|p| p.canonicalize().ok());
    let scope = config::scope(
        explicit,
        cwd.as_deref().unwrap_or(Path::new("/")),
        home.as_deref(),
    );
    let root = match &scope {
        Scope::Project { root, .. } => Some(root.as_path()),
        _ => None,
    };
    let mut report = Report::new(!matches!(scope, Scope::Environment), root, auth, start);
    let excluded = if matches!(scope, Scope::Invalid) {
        explicit
            .and_then(|path| path.canonicalize().ok())
            .filter(|path| path.is_dir())
    } else {
        None
    };
    let mut tools = Tools::new(root.or(excluded.as_deref()));
    if matches!(scope, Scope::Invalid) {
        report.add(
            "project.root",
            State::Fail,
            true,
            "Explicit project path is missing, unreadable, or has no supported project markers.",
            start,
        );
    }
    if !cfg!(target_os = "macos") {
        report.add(
            "system.macos",
            State::Fail,
            true,
            "This release supports macOS only.",
            start,
        );
        return report.finish();
    }
    let arch = system(
        &mut tools,
        &mut report,
        root.or(cwd.as_deref()).unwrap_or(Path::new("/")),
    );
    let apple = developer(&mut tools, &mut report);
    let project = match scope {
        Scope::Project {
            ref root,
            ref explicit_bundle,
        } => {
            let tools = RefCell::new(&mut tools);
            let time = Instant::now();
            let mut project = config::inspect(
                root,
                explicit_bundle.as_deref(),
                |path| {
                    if !path
                        .metadata()
                        .is_ok_and(|m| m.is_file() && m.len() <= 4 * 1024 * 1024)
                    {
                        return None;
                    }
                    let out = tools
                        .borrow_mut()
                        .run(
                            "plutil",
                            &[
                                OsStr::new("-convert"),
                                OsStr::new("json"),
                                OsStr::new("-o"),
                                OsStr::new("-"),
                                OsStr::new("--"),
                                path.as_os_str(),
                            ],
                            Probe::AppleLarge,
                            &[],
                        )
                        .ok()?;
                    out.status
                        .success()
                        .then(|| serde_json::from_slice(&out.stdout).ok())
                        .flatten()
                },
                |path| committed(*tools.borrow_mut(), root, path, apple),
            );
            for (id, status, required, message) in std::mem::take(&mut project.findings) {
                report.add(format!("project.{id}"), status, required, message, time);
            }
            Some(project)
        }
        _ => None,
    };
    let inventory = matches!(scope, Scope::Environment);
    dev_extras(&mut tools, &mut report, project.as_ref(), inventory);
    simulators(
        &mut tools,
        &mut report,
        project.as_ref(),
        inventory,
        apple,
        arch.as_deref(),
    );
    integrations(
        &mut tools,
        &mut report,
        project.as_ref(),
        &scope,
        home.as_deref(),
        apple,
        auth,
    );
    report.finish()
}

fn committed(tools: &mut Tools, root: &Path, path: &Path, apple: bool) -> Option<String> {
    if tools
        .resolve("git")
        .is_none_or(|path| path == Path::new("/usr/bin/git") && !apple)
    {
        return None;
    }
    let rel = path
        .strip_prefix(root)
        .ok()?
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))?;
    let object = format!("HEAD:./{rel}");
    let out = tools
        .run(
            "git",
            &[
                OsStr::new("--no-optional-locks"),
                OsStr::new("-C"),
                root.as_os_str(),
                OsStr::new("-c"),
                OsStr::new("core.fsmonitor=false"),
                OsStr::new("cat-file"),
                OsStr::new("blob"),
                OsStr::new(&object),
            ],
            Probe::Local,
            &[("GIT_NO_LAZY_FETCH", OsStr::new("1"))],
        )
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

fn text(output: &Output) -> Option<&str> {
    output
        .status
        .success()
        .then(|| std::str::from_utf8(&output.stdout).ok())
        .flatten()
}

fn system(tools: &mut Tools, report: &mut Report, disk: &Path) -> Option<String> {
    let start = Instant::now();
    let os = tools
        .get("sw_vers", &[], Probe::Local)
        .ok()
        .and_then(|out| {
            let txt = text(&out)?;
            let version = txt
                .lines()
                .find_map(|line| line.strip_prefix("ProductVersion:").map(str::trim))
                .filter(|s| config::version(s).is_some())?;
            let build = txt
                .lines()
                .find_map(|line| line.strip_prefix("BuildVersion:").map(str::trim))
                .filter(|s| {
                    !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_alphanumeric())
                })?;
            Some(format!("macOS {version} ({build})."))
        });
    measured(
        report,
        "system.macos",
        os,
        "macOS version could not be verified.",
        true,
        start,
    );
    let start = Instant::now();
    let arch = tools
        .get("uname", &["-m"], Probe::Local)
        .ok()
        .and_then(|out| {
            let arch = text(&out)?.trim();
            matches!(arch, "arm64" | "x86_64").then(|| arch.to_owned())
        });
    measured(
        report,
        "system.arch",
        arch.as_ref().map(|a| format!("Architecture: {a}.")),
        "Host architecture could not be verified.",
        true,
        start,
    );
    let start = Instant::now();
    let free = tools
        .run(
            "df",
            &[OsStr::new("-kP"), disk.as_os_str()],
            Probe::Local,
            &[],
        )
        .ok()
        .and_then(|o| {
            text(&o)?
                .lines()
                .nth(1)?
                .split_whitespace()
                .nth(3)?
                .parse::<u64>()
                .ok()?
                .checked_mul(1024)
        });
    if free == Some(0) {
        report.add(
            "system.disk",
            State::Fail,
            true,
            "No disk space is available on the scope volume.",
            start,
        );
    } else {
        measured(
            report,
            "system.disk",
            free.map(|bytes| {
                format!(
                    "Available disk: {bytes} bytes ({:.2} GiB).",
                    bytes as f64 / 1073741824.0
                )
            }),
            "Available disk space could not be measured.",
            true,
            start,
        );
    }
    let start = Instant::now();
    let memory = tools
        .get("sysctl", &["-n", "hw.memsize"], Probe::Local)
        .ok()
        .and_then(|o| text(&o)?.trim().parse::<u64>().ok())
        .filter(|n| *n != 0);
    measured(
        report,
        "system.memory",
        memory.map(|bytes| {
            format!(
                "Physical memory: {bytes} bytes ({:.2} GiB).",
                bytes as f64 / 1073741824.0
            )
        }),
        "Physical memory could not be measured.",
        true,
        start,
    );
    let start = Instant::now();
    let pressure = tools
        .get(
            "sysctl",
            &["-n", "kern.memorystatus_vm_pressure_level"],
            Probe::Local,
        )
        .ok()
        .and_then(|o| text(&o)?.trim().parse::<u8>().ok());
    let (state, msg) = match pressure {
        Some(1) => (State::Pass, "Memory pressure: normal."),
        Some(2) => (State::Warn, "Memory pressure: warning."),
        Some(4) => (State::Warn, "Memory pressure: critical."),
        _ => (
            State::Unknown,
            "Memory pressure level could not be verified.",
        ),
    };
    report.add("system.memory_pressure", state, false, msg, start);
    arch
}

fn measured(
    report: &mut Report,
    id: &str,
    value: Option<String>,
    unavailable: &str,
    required: bool,
    start: Instant,
) {
    if let Some(value) = value {
        report.add(id, State::Pass, required, value, start);
    } else {
        report.add(id, State::Unknown, required, unavailable, start);
    }
}

fn developer(tools: &mut Tools, report: &mut Report) -> bool {
    let start = Instant::now();
    let selection = tools
        .get("xcode-select", &["-p"], Probe::Apple)
        .ok()
        .and_then(|out| Some(PathBuf::from(text(&out)?.trim())));
    let selected = env::var_os("DEVELOPER_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(selection)
        .and_then(|mut p| {
            if !p.is_absolute() {
                return None;
            }
            if p.extension().is_some_and(|e| e == "app") {
                p.push("Contents/Developer");
            }
            p.canonicalize().ok()
        })
        .filter(|p| p.is_dir() && !tools.excluded(p));
    let full = selected.as_ref().is_some_and(|path| {
        path.join("usr/bin/xcodebuild")
            .canonicalize()
            .is_ok_and(|exe| !tools.excluded(&exe) && process::executable(&exe))
    });
    let start_clt = Instant::now();
    let receipt = tools
        .get(
            "pkgutil",
            &["--pkg-info", "com.apple.pkg.CLTools_Executables"],
            Probe::Local,
        )
        .ok()
        .and_then(|o| {
            let version = text(&o)?
                .lines()
                .find_map(|line| line.strip_prefix("version: "))?;
            (version.len() <= 48
                && version
                    .split('.')
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
            .then(|| format!("Standalone Command Line Tools receipt: {version}."))
        });
    if let Some(msg) = receipt {
        report.add("development.clt", State::Pass, false, msg, start_clt);
    } else {
        report.add(
            "development.clt",
            State::NotChecked,
            false,
            "No verified standalone Command Line Tools receipt; full Xcode may suffice.",
            start_clt,
        );
    }
    let start_git = Instant::now();
    let usable = selected.as_ref().is_some_and(|path| {
        full || path
            .join("usr/bin/clang")
            .canonicalize()
            .is_ok_and(|p| !tools.excluded(&p) && process::executable(&p))
    });
    if !usable && tools.resolve("git") == Some(Path::new("/usr/bin/git")) {
        report.add(
            "development.git",
            State::Unknown,
            true,
            "System Git stub was not run without a selected toolchain.",
            start_git,
        );
    } else {
        version_check(
            report,
            "development.git",
            "Git",
            true,
            start_git,
            tools.get("git", &["--version"], Probe::Local),
            VersionStyle::Anchor("git version "),
        );
    }
    if let Some(selected) = selected.filter(|_| usable) {
        tools.set_developer(selected);
    }
    if !full {
        report.add(
            "development.xcode",
            State::Fail,
            true,
            "A usable full Xcode Developer directory is not selected.",
            start,
        );
    } else {
        version_check(
            report,
            "development.xcode",
            "Xcode",
            true,
            start,
            tools.get("xcodebuild", &["-version"], Probe::Apple),
            VersionStyle::Anchor("Xcode "),
        );
    }
    let start = Instant::now();
    if usable {
        let swift = tools
            .get("xcrun", &["--find", "swiftc"], Probe::Apple)
            .ok()
            .and_then(|o| {
                let path = Path::new(text(&o)?.trim());
                path.is_absolute()
                    .then(|| path.canonicalize().ok())
                    .flatten()
            })
            .is_some_and(|p| !tools.excluded(&p) && process::executable(&p));
        if swift {
            version_check(
                report,
                "development.swift",
                "Swift",
                true,
                start,
                tools.get("xcrun", &["swift", "--version"], Probe::Apple),
                VersionStyle::Anchor("Swift version "),
            );
        } else {
            report.add(
                "development.swift",
                State::Unknown,
                true,
                "The selected toolchain did not resolve a usable Swift compiler.",
                start,
            );
        }
    } else {
        report.add(
            "development.swift",
            State::Unknown,
            true,
            "Swift was not probed without a selected toolchain.",
            start,
        );
    }
    full
}

#[derive(Clone, Copy)]
enum VersionStyle {
    First,
    Anchor(&'static str),
    Product(&'static [&'static str]),
}

fn version_token(token: &str) -> Option<&str> {
    let token = token.strip_prefix('v').unwrap_or(token);
    let core = token.split_once(['-', '+']).map_or(token, |(core, _)| core);
    let tail = &token[core.len()..];
    (core.split('.').count() >= 2
        && config::version(core).is_some()
        && token.len() <= 48
        && (tail.is_empty()
            || (tail
                .as_bytes()
                .get(1)
                .is_some_and(u8::is_ascii_alphanumeric)
                && tail
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b)))))
    .then_some(token)
}

fn first_version(s: &str) -> Option<&str> {
    version_token(s.split_whitespace().next()?)
}

fn read_version(out: &Output, style: VersionStyle) -> Option<&str> {
    let txt = text(out)?;
    match style {
        VersionStyle::First => first_version(txt),
        VersionStyle::Anchor(anchor) => txt
            .lines()
            .find_map(|line| line.split_once(anchor).and_then(|(_, s)| first_version(s))),
        VersionStyle::Product(names) => txt.lines().find_map(|line| {
            let line = line.trim();
            if let Some(v) = first_version(line) {
                return Some(v);
            }
            names.iter().find_map(|name| {
                let prefix = line.get(..name.len())?;
                let suffix = line.get(name.len()..)?;
                if !prefix.eq_ignore_ascii_case(name) || !suffix.starts_with([' ', ':', '\t']) {
                    return None;
                }
                let suffix = suffix.trim_start_matches([' ', ':', '\t']);
                first_version(suffix.strip_prefix("version ").unwrap_or(suffix))
            })
        }),
    }
}

fn version_check(
    report: &mut Report,
    id: &str,
    label: &str,
    required: bool,
    start: Instant,
    output: Result<Output, Error>,
    style: VersionStyle,
) -> Option<String> {
    let (status, msg, version) = match output {
        Err(Error::Missing) => (
            State::Fail,
            format!("{label} executable not found on the trusted PATH."),
            None,
        ),
        Ok(out) => match read_version(&out, style) {
            Some(v) => (State::Pass, format!("{label} {v}."), Some(v.to_owned())),
            None => (
                State::Unknown,
                format!("{label} version could not be verified."),
                None,
            ),
        },
        Err(_) => (
            State::Unknown,
            format!("{label} version probe could not be completed."),
            None,
        ),
    };
    report.add(id, status, required, msg, start);
    version
}

fn dev_extras(tools: &mut Tools, report: &mut Report, project: Option<&Project>, inventory: bool) {
    let xcodegen = project.is_some_and(|p| p.xcodegen);
    let node = project.is_some_and(|p| p.website);
    let npm = project.is_some_and(|p| p.npm);
    for (id, exe, label, required, style) in [
        (
            "development.xcodegen",
            "xcodegen",
            "XcodeGen",
            xcodegen,
            VersionStyle::Product(&["XcodeGen", "Version"]),
        ),
        (
            "development.node",
            "node",
            "Node",
            node,
            VersionStyle::First,
        ),
        ("development.npm", "npm", "npm", npm, VersionStyle::First),
    ] {
        let start = Instant::now();
        if !required && !inventory {
            report.add(
                id,
                State::Skipped,
                false,
                format!("{label} is not required in this scope."),
                start,
            );
            continue;
        }
        let vars = [("npm_config_update_notifier", OsStr::new("false"))];
        let vars = if exe == "npm" { &vars[..] } else { &[] };
        version_check(
            report,
            id,
            label,
            required,
            start,
            tools.run(exe, &[OsStr::new("--version")], Probe::Local, vars),
            style,
        );
    }
}

fn openaso_mcp(tools: &mut Tools, home: Option<&Path>) -> (State, &'static str) {
    const PROTOCOL: &str = "2025-06-18";
    const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"biner-doctor","version":"1"}}}"#;
    let Ok(port) = config::openaso_port(home) else {
        return (State::Unknown, "Could not read the saved OpenASO MCP port.");
    };
    let url = format!("http://127.0.0.1:{port}/mcp");
    let out = tools.get(
        "curl",
        &[
            "--disable",
            "--silent",
            "--fail",
            "--noproxy",
            "*",
            "--connect-timeout",
            "1",
            "--max-time",
            "2",
            "--header",
            "Content-Type: application/json",
            "--header",
            "Accept: application/json, text/event-stream",
            "--write-out",
            "\n%{http_code}",
            "--data-binary",
            INIT,
            &url,
        ],
        Probe::Remote,
    );
    match out {
        Ok(o) if o.status.code() == Some(7) => (
            State::Fail,
            "Could not connect to the local OpenASO MCP port.",
        ),
        Ok(o)
            if o.status.success()
                && o.stdout.strip_suffix(b"\n200").is_some_and(|body| {
                    serde_json::from_slice::<Value>(body).is_ok_and(|response| {
                        let result = &response["result"];
                        let server = &result["serverInfo"];
                        response["jsonrpc"] == "2.0"
                            && response["id"] == 1
                            && response.get("error").is_none()
                            && result["protocolVersion"] == PROTOCOL
                            && server["name"] == "openaso"
                            && server["title"] == "OpenASO"
                            && server["version"].as_str().is_some_and(|v| !v.is_empty())
                            && result["capabilities"]["tools"].is_object()
                    })
                }) =>
        {
            (State::Pass, "Local OpenASO MCP handshake verified.")
        }
        Err(Error::Missing) => (
            State::Unknown,
            "curl is unavailable for the local OpenASO MCP check.",
        ),
        _ => (
            State::Unknown,
            "The local endpoint did not return a verified OpenASO MCP handshake.",
        ),
    }
}

fn integrations(
    tools: &mut Tools,
    report: &mut Report,
    project: Option<&Project>,
    scope: &Scope,
    home: Option<&Path>,
    apple: bool,
    auth: bool,
) {
    let inventory = matches!(scope, Scope::Environment);
    let root = match scope {
        Scope::Project { root, .. } => Some(root.as_path()),
        _ => None,
    };
    if project.is_none() && !inventory {
        return;
    }
    for service in Service::ALL {
        let start = Instant::now();
        let local = project.map(|p| p.service(service));
        let required = !inventory;
        let id = |suffix| format!("integrations.{}.{suffix}", service.slug());
        if let Some(checked) = local
            && checked.selection != Selection::Enabled
        {
            let (status, msg) = if checked.selection == Selection::Disabled {
                (State::Skipped, "Integration is explicitly disabled.")
            } else {
                (State::Unknown, "Integration activation is undeclared.")
            };
            report.add(id("selection"), status, false, msg, start);
            continue;
        }
        if matches!(service, Service::OpenAso) {
            let (status, message) = openaso_mcp(tools, home);
            report.add(id("mcp"), status, required, message, start);
            continue;
        }

        let (exe, label, patterns): (_, _, &[_]) = match service {
            Service::Asc => ("asc", "App Store Connect CLI", &["asc"]),
            Service::RevenueCat => ("rc", "RevenueCat CLI", &["rc", "revenuecat-cli"]),
            Service::Sentry => ("sentry", "Sentry CLI", &["sentry", "sentry-cli"]),
            Service::PostHog => ("posthog-cli", "PostHog CLI", &["posthog-cli", "posthog"]),
            Service::Cloudflare => ("cf", "Cloudflare CLI", &["cf", "cloudflare"]),
            Service::CloudKit => ("xcrun", "CloudKit tool", &["cktool"]),
            Service::OpenAso => unreachable!(),
        };
        let version = if matches!(service, Service::CloudKit) && !apple {
            report.add(
                id("tool"),
                State::Unknown,
                required,
                "CloudKit tool was not probed without full Xcode.",
                start,
            );
            None
        } else {
            let out = if matches!(service, Service::CloudKit) {
                tools.get(exe, &["cktool", "--version"], Probe::Apple)
            } else {
                tools.get(exe, &["--version"], Probe::Service)
            };
            version_check(
                report,
                &id("tool"),
                label,
                required,
                start,
                out,
                VersionStyle::Product(patterns),
            )
        };
        if let Some(local) = local {
            let bound = local.binding.is_some()
                && (!matches!(service, Service::Asc)
                    || project.is_some_and(|p| p.bundle_id.is_some()));
            let (status, msg) = if local.conflict {
                (
                    State::Fail,
                    "Integration binding conflicts with project declarations.",
                )
            } else if bound {
                (State::Pass, "Local integration binding verified.")
            } else {
                (
                    State::Unknown,
                    "Local integration target could not be resolved.",
                )
            };
            report.add(id("binding"), status, true, msg, start);
        }
        report.add(
            id("runtime"),
            State::NotChecked,
            false,
            "Live runtime behavior was not checked.",
            Instant::now(),
        );
        let started = Instant::now();
        let (auth_result, access_result) = if auth {
            authenticate(tools, service, version.as_deref(), project, root, home)
        } else {
            (
                Outcome::not_checked("Authentication was not requested."),
                Outcome::not_checked("Remote access was not requested."),
            )
        };
        report.add(
            id("auth"),
            auth_result.status,
            required && auth,
            auth_result.message,
            started,
        );
        report.add(
            id("access"),
            access_result.status,
            required && auth,
            access_result.message,
            started,
        );
    }
}

#[derive(Deserialize)]
struct SimulatorInventory {
    devices: BTreeMap<String, Vec<Simulator>>,
    runtimes: Vec<Runtime>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Simulator {
    udid: Option<String>,
    name: Option<String>,
    state: Option<String>,
    device_type_identifier: Option<String>,
    is_available: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    identifier: String,
    version: Option<String>,
    platform: Option<String>,
    is_available: Option<bool>,
    supported_architectures: Option<Vec<String>>,
}

fn udid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn boot_policy(data: &SimulatorInventory) -> (State, String, Option<&str>) {
    let mut booted = 0;
    let mut unknown = false;
    let mut last = None;
    for dev in data.devices.values().flatten() {
        match dev.state.as_deref() {
            Some("Booted") => {
                booted += 1;
                last = dev.udid.as_deref();
            }
            Some("Shutdown") => (),
            _ => unknown = true,
        }
    }
    if booted > 1 {
        (
            State::Fail,
            format!("{booted} simulators booted; the host-wide limit is one."),
            None,
        )
    } else if unknown {
        (
            State::Unknown,
            format!("{booted} simulators confirmed booted; other device states are unresolved."),
            None,
        )
    } else {
        (
            State::Pass,
            format!("{booted} simulators booted; the host-wide limit is one."),
            last,
        )
    }
}

fn pinned(
    data: &SimulatorInventory,
    pin: Option<&str>,
    display: Option<&str>,
    minimum: Option<&[u32]>,
    support: Option<bool>,
    arch: Option<&str>,
) -> (State, &'static str, bool) {
    let Some(pin) = pin.filter(|s| udid(s)) else {
        return (
            State::Unknown,
            "A literal simulator UDID was not declared.",
            false,
        );
    };
    let mut matches = data
        .devices
        .iter()
        .flat_map(|(id, devs)| devs.iter().map(move |d| (id, d)))
        .filter(|(_, dev)| {
            dev.udid
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case(pin))
        });
    let Some((runtime_id, dev)) = matches.next() else {
        return (State::Fail, "The pinned simulator was not found.", false);
    };
    if matches.next().is_some() {
        return (
            State::Unknown,
            "The simulator inventory contains an ambiguous pinned device.",
            false,
        );
    }
    if dev.is_available == Some(false) {
        return (State::Fail, "The pinned simulator is unavailable.", false);
    }
    if dev
        .device_type_identifier
        .as_deref()
        .is_some_and(|s| s != "com.apple.CoreSimulator.SimDeviceType.iPhone-17")
    {
        return (
            State::Fail,
            "The pinned simulator is not an iPhone 17.",
            false,
        );
    }
    if support == Some(false) {
        return (
            State::Fail,
            "The project does not support the iOS Simulator platform.",
            false,
        );
    }
    let mut runtimes = data.runtimes.iter().filter(|r| r.identifier == *runtime_id);
    let Some(runtime) = runtimes.next() else {
        return (
            State::Fail,
            "The pinned simulator runtime is not installed.",
            false,
        );
    };
    if runtimes.next().is_some() {
        return (
            State::Unknown,
            "The pinned simulator runtime is ambiguous.",
            false,
        );
    }
    if runtime.is_available == Some(false)
        || runtime.platform.as_deref().is_some_and(|p| p != "iOS")
    {
        return (
            State::Fail,
            "The pinned simulator does not have an available iOS runtime.",
            false,
        );
    }
    if let (Some(arches), Some(arch)) = (&runtime.supported_architectures, arch)
        && !arches.iter().any(|a| a == arch)
    {
        return (
            State::Fail,
            "The pinned simulator runtime does not support the host architecture.",
            false,
        );
    }
    let version = runtime.version.as_deref().and_then(config::version);
    if version
        .as_deref()
        .zip(minimum)
        .is_some_and(|(actual, required)| actual < required)
    {
        return (
            State::Fail,
            "The pinned simulator runtime is older than the deployment target.",
            false,
        );
    }
    if dev.is_available.is_none()
        || dev.device_type_identifier.is_none()
        || !matches!(dev.state.as_deref(), Some("Booted" | "Shutdown"))
        || runtime.is_available.is_none()
        || runtime.platform.is_none()
        || (runtime.supported_architectures.is_some() && arch.is_none())
        || version.is_none()
        || minimum.is_none()
    {
        return (
            State::Unknown,
            "Pinned simulator compatibility could not be established.",
            false,
        );
    }
    let mismatch = display
        .filter(|s| !s.trim().is_empty())
        .is_some_and(|name| dev.name.as_deref() != Some(name));
    (
        State::Pass,
        "Pinned iPhone 17 and installed iOS runtime verified.",
        mismatch,
    )
}

fn simulators(
    tools: &mut Tools,
    report: &mut Report,
    project: Option<&Project>,
    inventory: bool,
    apple: bool,
    arch: Option<&str>,
) {
    let start = Instant::now();
    let data = if apple {
        tools
            .get("xcrun", &["simctl", "list", "--json"], Probe::AppleLarge)
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| serde_json::from_slice::<SimulatorInventory>(&o.stdout).ok())
    } else {
        None
    };
    let (status, message, booted) = data.as_ref().map(boot_policy).unwrap_or_else(|| {
        (
            State::Unknown,
            "Simulator boot inventory could not be verified.".into(),
            None,
        )
    });
    report.add("simulators.single_boot", status, true, message, start);
    let Some(project) = project.filter(|p| p.native) else {
        let (status, msg) = if inventory {
            (
                State::NotChecked,
                "App simulator pins are not selected in environment scope.",
            )
        } else {
            (
                State::Skipped,
                "No supported project simulator targets in this scope.",
            )
        };
        for id in ["simulators.primary", "simulators.icloud_peer"] {
            report.add(id, status, false, msg, start);
        }
        return;
    };
    let studio = &project.studio;
    let primary = studio.primary_simulator_udid.as_deref();
    let cloudkit = project.service(Service::CloudKit).selection;
    let peer = if cloudkit == Selection::Enabled {
        studio.icloud_peer_simulator_udid.as_deref()
    } else {
        None
    };
    if let Some(booted) = booted
        && ![primary, peer]
            .into_iter()
            .flatten()
            .any(|p| udid(p) && p.eq_ignore_ascii_case(booted))
    {
        report.add(
            "simulators.boot_target",
            State::Warn,
            false,
            "The sole booted simulator is not a pinned project target.",
            start,
        );
    }
    let pins = [
        (
            "simulators.primary",
            "simulators.primary_name",
            primary,
            studio.primary_simulator_name.as_deref(),
        ),
        (
            "simulators.icloud_peer",
            "simulators.icloud_peer_name",
            peer,
            studio.icloud_peer_simulator_name.as_deref(),
        ),
    ];
    for (index, (id, name_id, pin, name)) in pins.into_iter().enumerate() {
        if index == 1 && cloudkit != Selection::Enabled {
            let (status, msg) = if cloudkit == Selection::Disabled {
                (State::Skipped, "CloudKit peer is disabled.")
            } else {
                (
                    State::Unknown,
                    "CloudKit activation is undeclared; peer not checked.",
                )
            };
            report.add(id, status, false, msg, start);
            continue;
        }
        let duplicate = index == 1
            && primary
                .zip(peer)
                .is_some_and(|(a, b)| udid(a) && a.eq_ignore_ascii_case(b));
        let (status, msg, mismatch) = if duplicate {
            (
                State::Fail,
                "Primary and iCloud peer pins must be distinct.",
                false,
            )
        } else if let Some(data) = &data {
            pinned(
                data,
                pin,
                name,
                project.minimum.as_deref(),
                project.simulator_supported,
                arch,
            )
        } else {
            (
                State::Unknown,
                "Pinned simulator could not be verified without inventory.",
                false,
            )
        };
        report.add(id, status, true, msg, start);
        if mismatch {
            report.add(
                name_id,
                State::Warn,
                false,
                "Pinned simulator display name differs; selection is by UDID.",
                start,
            );
        }
    }
}

struct Outcome {
    status: State,
    message: &'static str,
}
type AuthResult = (Outcome, Outcome);

impl Outcome {
    const fn new(status: State, message: &'static str) -> Self {
        Self { status, message }
    }
    const fn not_checked(message: &'static str) -> Self {
        Self::new(State::NotChecked, message)
    }
}

fn not_attempted(reason: &'static str, scoped: bool) -> AuthResult {
    (
        Outcome::not_checked(reason),
        Outcome::not_checked(if scoped {
            "Project access was not attempted."
        } else {
            "No project access in environment scope."
        }),
    )
}

fn unresolved(scoped: bool) -> AuthResult {
    (
        Outcome::new(
            State::Unknown,
            "The guarded authentication read could not be verified.",
        ),
        if scoped {
            Outcome::new(
                State::Unknown,
                "The remote project response did not verify access.",
            )
        } else {
            Outcome::not_checked("No project access in environment scope.")
        },
    )
}

fn verified(access: Option<bool>) -> AuthResult {
    (
        Outcome::new(
            State::Pass,
            "A typed remote read verified the supplied credential.",
        ),
        match access {
            Some(true) => Outcome::new(
                State::Pass,
                "The remote read confirmed access to the exact project.",
            ),
            Some(false) => Outcome::new(
                State::Fail,
                "The remote read did not confirm access to the exact project.",
            ),
            None => Outcome::not_checked("No project access in environment scope."),
        },
    )
}

fn authenticate(
    tools: &mut Tools,
    service: Service,
    version: Option<&str>,
    project: Option<&Project>,
    root: Option<&Path>,
    home: Option<&Path>,
) -> AuthResult {
    let scoped = project.is_some();
    let (supported, unsupported) = match service {
        Service::Asc => ("7.16.0", ""),
        Service::RevenueCat => ("1.0.1", ""),
        Service::Sentry => ("4.7.0", ""),
        Service::PostHog => (
            "",
            "A token-free, isolated PostHog project read was not verified.",
        ),
        Service::Cloudflare => (
            "",
            "The installed Cloudflare identity command cannot verify Worker access in typed output.",
        ),
        Service::CloudKit => (
            "",
            "No isolated, read-only CloudKit container authentication contract was verified.",
        ),
        Service::OpenAso => unreachable!(),
    };
    if !unsupported.is_empty() {
        return not_attempted(unsupported, scoped);
    }
    if version != Some(supported) {
        return not_attempted(
            "Installed authentication command contract is unverified.",
            scoped,
        );
    }
    let local = project.map(|p| p.service(service));
    if local.is_some_and(|s| s.conflict) || project.is_some_and(|p| !p.auth_config_valid) {
        return not_attempted(
            "Project configuration does not establish a safe scoped authentication read.",
            scoped,
        );
    }
    match service {
        Service::Asc => {
            let bundle = project.and_then(|p| p.bundle_id.as_deref());
            if scoped && bundle.is_none() {
                return not_attempted("The App Store Connect bundle filter is unresolved.", true);
            }
            let Some(path) = root.or(home).map(config::asc_config) else {
                return not_attempted(
                    "No safe scoped App Store Connect configuration was found.",
                    scoped,
                );
            };
            if config::secret(&path) != config::Secret::Safe {
                return not_attempted(
                    "No safe scoped App Store Connect configuration was found.",
                    scoped,
                );
            }
            let mut args = vec![
                "--read-only",
                "--strict-auth",
                "--no-telemetry",
                "--error-format",
                "json",
                "apps",
                "list",
            ];
            if let Some(bundle) = bundle {
                args.extend(["--bundle-id", bundle]);
            }
            args.extend(["--limit", "1", "--output", "json"]);
            let vars = [
                ("ASC_CONFIG_PATH", path.as_os_str()),
                ("ASC_BYPASS_KEYCHAIN", OsStr::new("1")),
            ];
            let output = remote(tools, "asc", &args, &vars);
            asc_evidence(output, bundle, local.and_then(|s| s.binding.as_deref()))
        }
        Service::RevenueCat => {
            let target = local.and_then(|s| s.binding.as_deref());
            if scoped {
                let Some(target) = target else {
                    return not_attempted("The RevenueCat project selector is unresolved.", true);
                };
                if env::var_os("RC_PROJECT_ID").as_deref() != Some(OsStr::new(target)) {
                    return not_attempted(
                        "The inherited RevenueCat project selector is missing or does not match the project.",
                        true,
                    );
                }
            }
            let Some(key) = credential("RC_API_KEY") else {
                return not_attempted(
                    "No scoped RevenueCat management credential was inherited.",
                    scoped,
                );
            };
            let args = if let Some(id) = target {
                vec![
                    "projects",
                    "show",
                    id,
                    "--project-id",
                    id,
                    "--json",
                    "--no-input",
                    "--no-color",
                ]
            } else {
                vec!["projects", "list", "--json", "--no-input", "--no-color"]
            };
            rc_evidence(remote(tools, "rc", &args, &[("RC_API_KEY", &key)]), target)
        }
        Service::Sentry => {
            if !scoped {
                return not_attempted(
                    "Sentry authentication requires a project selector in project scope.",
                    false,
                );
            }
            let Some(local) = local else {
                return not_attempted("The Sentry selector is unresolved.", true);
            };
            let Some((org, slug)) = local.binding.as_deref().and_then(|s| s.split_once('/')) else {
                return not_attempted("The Sentry selector is unresolved.", true);
            };
            if env::var_os("SENTRY_ORG").as_deref() != Some(OsStr::new(org))
                || env::var_os("SENTRY_PROJECT").as_deref() != Some(OsStr::new(slug))
            {
                return not_attempted(
                    "The inherited Sentry selectors are missing or do not match the project.",
                    true,
                );
            }
            let Some(token) = credential("SENTRY_AUTH_TOKEN") else {
                return not_attempted(
                    "No scoped Sentry management credential was inherited.",
                    true,
                );
            };
            let selector = local.binding.as_deref().expect("verified org and slug");
            let args = [
                "project",
                "view",
                selector,
                "--fresh",
                "--json",
                "--fields",
                "id,slug,hasAccess,organization",
            ];
            let vars = [
                ("SENTRY_AUTH_TOKEN", token.as_os_str()),
                ("SENTRY_NO_TELEMETRY", OsStr::new("1")),
                ("SENTRY_URL", OsStr::new("https://sentry.io")),
            ];
            sentry_evidence(
                remote(tools, "sentry", &args, &vars),
                org,
                slug,
                local.id.as_deref(),
            )
        }
        _ => unreachable!(),
    }
}

fn credential(key: &str) -> Option<std::ffi::OsString> {
    env::var_os(key).filter(|s| !s.is_empty() && s.to_str().is_some_and(|s| !s.trim().is_empty()))
}

fn remote(
    tools: &mut Tools,
    name: &'static str,
    args: &[&str],
    vars: &[(&str, &OsStr)],
) -> Result<Output, Error> {
    tools.run(name, args, Probe::Remote, vars)
}

#[derive(Deserialize)]
struct Data<T> {
    data: T,
}
#[derive(Deserialize)]
struct AscApp {
    id: String,
    attributes: AscAttributes,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AscAttributes {
    bundle_id: String,
}

// ASC 7.16.0 cmd/json_errors.go emits this versioned schema to stderr.
#[derive(Deserialize)]
struct AscError {
    schema_version: u8,
    error: AscErrorBody,
}
#[derive(Deserialize)]
struct AscErrorBody {
    exit_code: i32,
    http_status: Option<u16>,
}

fn asc_evidence(
    output: Result<Output, Error>,
    bundle: Option<&str>,
    id: Option<&str>,
) -> AuthResult {
    let scoped = bundle.is_some();
    let Ok(out) = output else {
        return unresolved(scoped);
    };
    if !out.status.success() {
        let status = std::str::from_utf8(&out.stderr)
            .ok()
            .and_then(|s| {
                serde_json::from_str::<AscError>(s.lines().rev().find(|l| !l.trim().is_empty())?)
                    .ok()
            })
            .filter(|e| e.schema_version == 1 && Some(e.error.exit_code) == out.status.code())
            .and_then(|e| e.error.http_status);
        let (auth, access) = unresolved(scoped);
        return match status {
            Some(401) => (
                Outcome::new(State::Fail, "The service rejected the credential."),
                Outcome::not_checked("Project access was not verified without authentication."),
            ),
            Some(403 | 404) if scoped => (
                auth,
                Outcome::new(
                    State::Fail,
                    "The service denied or could not find the scoped project.",
                ),
            ),
            _ => (auth, access),
        };
    }
    let Ok(parsed) = serde_json::from_slice::<Data<Vec<AscApp>>>(&out.stdout) else {
        return unresolved(scoped);
    };
    if parsed.data.len() > 1
        || parsed
            .data
            .iter()
            .any(|a| a.id.is_empty() || a.attributes.bundle_id.is_empty())
    {
        return unresolved(scoped);
    }
    verified(bundle.map(|bundle| {
        parsed.data.iter().any(|app| {
            app.attributes.bundle_id == bundle && id.is_none_or(|expected| expected == app.id)
        })
    }))
}

#[derive(Deserialize)]
struct RcProject {
    id: String,
}
#[derive(Deserialize)]
struct RcList {
    #[serde(rename = "items")]
    _items: Vec<serde::de::IgnoredAny>,
}

fn rc_evidence(output: Result<Output, Error>, target: Option<&str>) -> AuthResult {
    let scoped = target.is_some();
    let Ok(out) = output else {
        return unresolved(scoped);
    };
    if !out.status.success() {
        return unresolved(scoped);
    }
    if let Some(target) = target {
        let Ok(parsed) = serde_json::from_slice::<Data<RcProject>>(&out.stdout) else {
            return unresolved(true);
        };
        if parsed.data.id == target {
            verified(Some(true))
        } else if !parsed.data.id.is_empty() {
            (
                unresolved(true).0,
                Outcome::new(
                    State::Fail,
                    "The remote response did not match the pinned RevenueCat project.",
                ),
            )
        } else {
            unresolved(true)
        }
    } else if serde_json::from_slice::<Data<RcList>>(&out.stdout).is_ok() {
        verified(None)
    } else {
        unresolved(false)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SentryProject {
    id: String,
    slug: String,
    has_access: Option<bool>,
    organization: Option<SentryOrg>,
}
#[derive(Deserialize)]
struct SentryOrg {
    slug: String,
}

fn sentry_evidence(
    output: Result<Output, Error>,
    org: &str,
    slug: &str,
    id: Option<&str>,
) -> AuthResult {
    let Ok(out) = output else {
        return unresolved(true);
    };
    if !out.status.success() {
        return unresolved(true);
    }
    let Ok(project) = serde_json::from_slice::<SentryProject>(&out.stdout) else {
        return unresolved(true);
    };
    if project.id.is_empty() || project.slug.is_empty() {
        return unresolved(true);
    }
    let exact_id = id == Some(project.id.as_str());
    let matching_org = project.organization.is_some_and(|o| o.slug == org);
    if project.slug != slug || (id.is_some() && !exact_id) || (!matching_org && !exact_id) {
        return (
            unresolved(true).0,
            Outcome::new(
                State::Fail,
                "The remote response did not match the pinned Sentry project.",
            ),
        );
    }
    verified(Some(project.has_access != Some(false)))
}
