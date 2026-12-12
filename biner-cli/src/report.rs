use serde::Serialize;
use std::{
    borrow::Cow,
    fmt,
    io::{self, Write},
    path::Path,
    time::Instant,
};

const CLI_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum State {
    Pass,
    Warn,
    Fail,
    Skipped,
    Unknown,
    NotChecked,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
            Self::Skipped => "SKIPPED",
            Self::Unknown => "UNKNOWN",
            Self::NotChecked => "NOT_CHECKED",
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Category {
    System,
    Development,
    Project,
    Integrations,
    Simulators,
}
impl Category {
    fn from_id(id: &str) -> Self {
        match id.split_once('.').map(|(category, _)| category) {
            Some("system") => Self::System,
            Some("development") => Self::Development,
            Some("project") => Self::Project,
            Some("integrations") => Self::Integrations,
            Some("simulators") => Self::Simulators,
            _ => unreachable!("check has a known category"),
        }
    }
    fn heading(self) -> &'static str {
        match self {
            Self::System => "SYSTEM",
            Self::Development => "DEVELOPMENT",
            Self::Project => "PROJECT",
            Self::Integrations => "INTEGRATIONS",
            Self::Simulators => "SIMULATORS",
        }
    }
}

#[derive(Serialize)]
struct Scope {
    kind: &'static str,
    project_path: Option<String>,
    auth_requested: bool,
}

#[derive(Serialize)]
struct Check {
    id: String,
    category: Category,
    status: State,
    required: bool,
    message: String,
    remediation: Option<&'static str>,
    duration_ms: u128,
}

#[derive(Default, Serialize)]
struct Summary {
    pass: usize,
    warn: usize,
    fail: usize,
    skipped: usize,
    unknown: usize,
    not_checked: usize,
}

#[derive(Serialize)]
pub struct Report {
    schema_version: u8,
    cli_version: &'static str,
    scope: Scope,
    overall_status: State,
    duration_ms: u128,
    checks: Vec<Check>,
    summary: Summary,
    #[serde(skip)]
    start: Instant,
}

impl Report {
    pub fn new(project: bool, root: Option<&Path>, auth_requested: bool, start: Instant) -> Self {
        Self {
            schema_version: 1,
            cli_version: CLI_VERSION,
            scope: Scope {
                kind: if project { "project" } else { "environment" },
                project_path: root.map(|p| visible(&p.to_string_lossy()).into_owned()),
                auth_requested,
            },
            overall_status: State::Pass,
            duration_ms: 0,
            checks: Vec::new(),
            summary: Summary::default(),
            start,
        }
    }

    pub fn add(
        &mut self,
        id: impl Into<String>,
        status: State,
        required: bool,
        message: impl Into<String>,
        start: Instant,
    ) {
        let id = id.into();
        let category = Category::from_id(&id);
        let remediation = if matches!(status, State::Fail | State::Unknown | State::Warn) {
            remediation(&id)
        } else {
            None
        };
        self.checks.push(Check {
            id,
            category,
            status,
            required,
            message: message.into(),
            remediation,
            duration_ms: start.elapsed().as_millis(),
        });
    }

    pub fn finish(mut self) -> Self {
        self.checks
            .sort_unstable_by(|a, b| a.category.cmp(&b.category).then_with(|| a.id.cmp(&b.id)));
        let mut precedence = 0;
        for check in &self.checks {
            *match check.status {
                State::Pass => &mut self.summary.pass,
                State::Warn => &mut self.summary.warn,
                State::Fail => &mut self.summary.fail,
                State::Skipped => &mut self.summary.skipped,
                State::Unknown => &mut self.summary.unknown,
                State::NotChecked => &mut self.summary.not_checked,
            } += 1;
            precedence = precedence.max(match (check.required, check.status) {
                (true, State::Fail) => 3,
                (true, State::Warn | State::Unknown | State::NotChecked) => 2,
                (false, State::Fail | State::Warn | State::Unknown) => 1,
                _ => 0,
            });
        }
        self.overall_status = [State::Pass, State::Warn, State::Unknown, State::Fail][precedence];
        self.duration_ms = self.start.elapsed().as_millis();
        self
    }

    pub fn exit_code(&self) -> u8 {
        match self.overall_status {
            State::Fail => 1,
            State::Unknown => 3,
            _ => 0,
        }
    }

    pub fn write(&self, writer: impl Write, json: bool) -> io::Result<()> {
        if crate::profile::enabled() {
            crate::profile::outcome(&self.overall_status.to_string(), None);
        }
        let mut writer = io::BufWriter::new(writer);
        if json {
            if crate::profile::compact() {
                crate::compact::write(&mut writer, self, self.exit_code())?;
            } else {
                serde_json::to_writer(&mut writer, self)?;
            }
            writeln!(writer)?;
        } else {
            writeln!(writer, "Biner Labs CLI v{CLI_VERSION}")?;
            write!(writer, "Scope: {}", self.scope.kind)?;
            if let Some(path) = &self.scope.project_path {
                write!(writer, " ({path})")?;
            }
            writeln!(
                writer,
                "; authentication {}.",
                if self.scope.auth_requested {
                    "requested"
                } else {
                    "not requested"
                }
            )?;
            let mut category = None;
            for check in &self.checks {
                if category != Some(check.category) {
                    writeln!(writer, "\n{}", check.category.heading())?;
                    category = Some(check.category);
                }
                writeln!(
                    writer,
                    "[{}] {} ({})",
                    check.status, check.message, check.id
                )?;
                if let Some(remediation) = check.remediation {
                    writeln!(writer, "  {remediation}")?;
                }
            }
            let Summary {
                pass,
                warn,
                fail,
                skipped,
                unknown,
                not_checked,
            } = self.summary;
            writeln!(
                writer,
                "\nSUMMARY\nPASS {pass}  WARN {warn}  FAIL {fail}  SKIPPED {skipped}  UNKNOWN {unknown}  NOT_CHECKED {not_checked}\nElapsed: {} ms\nOverall: {}",
                self.duration_ms, self.overall_status
            )?;
        }
        writer.flush()
    }
}

fn remediation(id: &str) -> Option<&'static str> {
    Some(match id {
        "project.root" => "Select an existing app directory or Xcode bundle.",
        "project.config" => {
            "Review the root project declarations for invalid or conflicting values."
        }
        "project.workflow" => "Check the declared workflow path in the project root.",
        "project.schemes" => "Verify that the intended scheme is shared in the selected bundle.",
        "integrations.openaso.mcp" => {
            "Keep Byteform OpenASO open and enable its MCP server in Settings."
        }
        "simulators.primary" | "simulators.icloud_peer" => {
            "Compare the declared pin with the installed simulator inventory."
        }
        _ => return None,
    })
}

pub(crate) fn visible(s: &str) -> Cow<'_, str> {
    let escape = |c: char| {
        c.is_control()
            || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    if !s.chars().any(escape) {
        return Cow::Borrowed(s);
    }
    use fmt::Write as _;
    let mut output = String::with_capacity(s.len());
    for c in s.chars() {
        if escape(c) {
            let _ = write!(output, "{}", c.escape_unicode());
        } else {
            output.push(c);
        }
    }
    Cow::Owned(output)
}
