mod handoff;
mod library;
mod setup;

use super::{Common, next, read, safe, save};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Seek, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) use handoff::has_documents;
pub(crate) use handoff::{ImportArgs, import, recommendation};
pub(crate) use library::{PromptsArgs, prompts};
pub(crate) use setup::requirements;

const PREFERENCES: &str = "docs/discovery/PREFERENCES.json";

#[derive(Args)]
pub(crate) struct DiscoverArgs {
    #[command(flatten)]
    pub common: Common,
    /// Start from what is actually known about the opportunity
    #[arg(long, value_enum, conflicts_with = "setup")]
    mode: Option<Mode>,
    /// Who the founder can actually reach, and through which channel
    #[arg(long, value_name = "TEXT", conflicts_with = "setup")]
    reach: Option<String>,
    /// The known problem, idea, or opportunity, in the owner's words
    #[arg(long, value_name = "TEXT", conflicts_with = "setup")]
    idea: Option<String>,
    #[arg(long, conflicts_with = "setup")]
    market: Option<String>,
    #[arg(long, conflicts_with = "setup")]
    founder: Option<String>,
    #[arg(long, conflicts_with = "setup")]
    budget: Option<String>,
    #[arg(long, conflicts_with = "setup")]
    goal: Option<String>,
    #[arg(long, value_enum)]
    platform: Option<Platform>,
    /// Store workspace discovery preferences separately from product decisions
    #[arg(long, conflicts_with = "setup")]
    save_preferences: bool,
    /// Copy the rendered prompt; leave it printable if unavailable
    #[arg(long, conflicts_with = "setup")]
    copy: bool,
    /// Write rendered text to a new workspace-relative Markdown or text file
    #[arg(long, value_name = "FILE")]
    output: Option<String>,
    /// Preview selected technology and CLI, LSP, MCP requirements
    #[arg(long)]
    setup: bool,
    #[arg(long, value_enum, requires = "setup")]
    preset: Option<setup::Preset>,
    /// Select a technology or tool; repeat for each row
    #[arg(long, value_name = "TABLE:NAME=DETAIL", requires = "setup")]
    select: Vec<String>,
    /// Write guided requirement tables (does not configure project execution)
    #[arg(long, requires = "setup", conflicts_with = "output")]
    execute: bool,
    /// Replace only the differing requirement tables shown in preview
    #[arg(long, requires = "setup")]
    replace: bool,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    #[default]
    NoIdea,
    KnownProblem,
    ExistingIdea,
    ValidatedOpportunity,
}

impl Mode {
    fn instruction(self) -> &'static str {
        match self {
            Self::NoIdea => {
                "Start with reachable groups and investigate repeated problems before proposing solutions."
            }
            Self::KnownProblem => {
                "Start with the reported problem. Check who encounters it, what they do today, and whether it recurs before proposing a solution."
            }
            Self::ExistingIdea => {
                "Start with the idea but test its problem, alternatives, and acquisition independently. Consider dropping it if the evidence is weak."
            }
            Self::ValidatedOpportunity => {
                "Start with the existing evidence; verify its dates, sources, scope, and contrary observations before treating the opportunity as validated."
            }
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
enum Platform {
    Open,
    Web,
    Ios,
    Mixed,
}

impl Platform {
    fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "open" => Some(Self::Open),
            "web" => Some(Self::Web),
            "ios" => Some(Self::Ios),
            "mixed" => Some(Self::Mixed),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Web => "Web",
            Self::Ios => "iOS",
            Self::Mixed => "Mixed",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Preferences {
    schema: u8,
    market: String,
    founder: String,
    budget: String,
    goal: String,
    platform: Platform,
    reach: Option<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            schema: 1,
            market: "US".into(),
            founder: "Solo founder".into(),
            budget: "Low acquisition budget".into(),
            goal: "Revenue first".into(),
            platform: Platform::Open,
            reach: None,
        }
    }
}

fn optional(root: &Path, path: &str) -> Result<Option<String>, String> {
    let file = safe(root, path)?;
    match file.symlink_metadata() {
        Ok(_) => read(root, path).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

fn validate_text(label: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty()
        || value.len() > 8_192
        || value
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(format!(
            "{label} must be nonempty text of at most 8192 bytes without control characters"
        ));
    }
    Ok(())
}

fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > 1024 * 1024 {
        return Err("The document exceeds the 1 MiB workflow document limit".into());
    }
    Ok(bytes)
}

pub(crate) fn discover(root: &Path, args: DiscoverArgs) -> Result<Value, String> {
    if args.setup {
        return setup::guided(root, args);
    }
    let old = optional(root, PREFERENCES)?;
    let mut prefs: Preferences = match &old {
        Some(raw) => serde_json::from_str(raw).map_err(|e| format!("{PREFERENCES}: {e}"))?,
        None => Preferences::default(),
    };
    if prefs.schema != 1 {
        return Err(format!(
            "{PREFERENCES}: unsupported schema {}",
            prefs.schema
        ));
    }
    for (field, saved, given) in [
        ("market", &mut prefs.market, args.market),
        ("founder", &mut prefs.founder, args.founder),
        ("budget", &mut prefs.budget, args.budget),
        ("goal", &mut prefs.goal, args.goal),
    ] {
        if let Some(value) = given {
            *saved = value;
        }
        validate_text(field, saved)?;
    }
    if let Some(platform) = args.platform {
        prefs.platform = platform;
    }
    if args.reach.is_some() {
        prefs.reach = args.reach;
    }
    if let Some(reach) = &prefs.reach {
        validate_text("reach", reach)?;
    }
    if let Some(idea) = &args.idea {
        validate_text("idea", idea)?;
    }
    let mode = args.mode.unwrap_or_default();
    let prompt = format!(
        "Help me investigate a product opportunity in this conversation. {}\n\nMarket: {}\nFounder context: {}\nAcquisition constraints: {}\nGoal: {}\nPlatform preference: {}\nReach: {}\nStarting point: {}\n\n{}",
        mode.instruction(),
        prefs.market,
        prefs.founder,
        prefs.budget,
        prefs.goal,
        prefs.platform.label(),
        prefs.reach.as_deref().unwrap_or("Unknown. Ask which people I can actually contact, how, and what access I already have."),
        args.idea.as_deref().unwrap_or("Not supplied. If my starting mode requires one, ask for the problem, idea, or existing evidence before evaluating it."),
        library::discovery_body(root)?,
    );
    let mut result =
        json!({"mode":mode,"preferences":prefs,"preferences_saved":args.save_preferences});
    let mut changes = Vec::new();
    if args.save_preferences {
        let bytes = json_bytes(&prefs)?;
        if old.as_ref().is_none_or(|data| data.as_bytes() != bytes) {
            changes.push((PREFERENCES.into(), bytes, old.is_some()));
        }
    }
    if let Some(path) = args.output {
        require_text_path(&path)?;
        changes.push((path.clone(), prompt.as_bytes().to_vec(), false));
        result["output"] = json!(path);
    }
    if !changes.is_empty() {
        super::transaction(root, changes)?;
    }
    Ok(with_prompt(result, prompt, args.copy))
}

fn require_text_path(path: &str) -> Result<(), String> {
    if !matches!(
        Path::new(path).extension().and_then(|e| e.to_str()),
        Some("md" | "txt")
    ) {
        return Err("Output must be a workspace-relative .md or .txt file".into());
    }
    Ok(())
}

fn write_prompt(root: &Path, path: &str, text: &str) -> Result<(), String> {
    require_text_path(path)?;
    save(root, path, text.as_bytes(), false)
}

fn with_prompt(mut result: Value, prompt: String, copy: bool) -> Value {
    if copy {
        match copy_to_clipboard(&prompt) {
            Ok(()) => result["clipboard"] = json!({"copied":true}),
            Err(reason) => {
                result["clipboard"] = json!({"copied":false,"reason":reason});
                result["text"] = json!(format!(
                    "Clipboard unavailable: {reason}. Copy the printed prompt or use --output FILE.\n\n{prompt}"
                ));
            }
        }
    }
    if result.get("text").is_none() {
        result["text"] = json!(prompt);
    }
    result["prompt"] = json!(prompt);
    result
}

pub(crate) fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let program = std::env::var_os("BINER_CLIPBOARD");
    let providers: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("/usr/bin/pbcopy", &[])]
    } else if cfg!(target_os = "windows") {
        &[("clip.exe", &[])]
    } else {
        &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    };
    if let Some(program) = program {
        return copy_with(Command::new(program), text);
    }
    let mut error = "No clipboard provider found".into();
    for (program, args) in providers {
        let mut child = Command::new(program);
        child.args(*args);
        match copy_with(child, text) {
            Ok(()) => return Ok(()),
            Err(e) => error = e,
        }
    }
    Err(error)
}

fn copy_with(mut command: Command, text: &str) -> Result<(), String> {
    let mut file =
        tempfile::tempfile().map_err(|e| format!("Cannot stage clipboard input: {e}"))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.rewind())
        .map_err(|e| format!("Cannot stage clipboard input: {e}"))?;
    let mut child = command
        .stdin(Stdio::from(file))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Cannot launch clipboard provider: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("Clipboard provider returned {status}")),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            status => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match status {
                    Err(e) => format!("Could not read clipboard provider status: {e}"),
                    _ => "Clipboard provider timed out".into(),
                });
            }
        }
    }
}
