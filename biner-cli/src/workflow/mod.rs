//! Opt-in project workflow. No last-workspace state and no implicit project creation.
mod design;
mod discovery;
mod quality;
mod refs;
mod rules;
mod sprint;
mod store;
mod tui;
mod web;
mod workspace;

// Anonymous reads only. This public bucket is dedicated to redistributable artwork.
const DEFAULT_GALLERY_URL: &str = "https://biner.binerlabs.com/biner-gallery/v1";

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
};
use store::{read, safe, save, transaction, transaction_with_removals};
use workspace::{next, project, revision};

#[derive(Clone, clap::Args)]
pub(crate) struct Common {
    /// Exact workspace directory. Otherwise search from the physical working directory.
    #[arg(long, global = true, value_name = "DIR")]
    pub project: Option<PathBuf>,
    /// Emit one schema-versioned object on stdout.
    #[arg(long, global = true)]
    pub json: bool,
    /// Refuse changes if the current workspace no longer matches this next revision.
    #[arg(long, global = true, value_name = "SHA256")]
    pub revision: Option<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
pub(crate) enum Platform {
    Web,
    #[serde(rename = "iOS")]
    #[value(name = "ios")]
    Ios,
    Mixed,
}
impl Platform {
    fn label(self) -> &'static str {
        match self {
            Self::Web => "Web",
            Self::Ios => "iOS",
            Self::Mixed => "Mixed",
        }
    }
}

#[derive(clap::Subcommand)]
pub(crate) enum Commands {
    /// Open the guided Indonesian terminal interface. Choose a starting point or resume from recorded progress. Click a choice or press Enter; / opens all tools.
    Tui {
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Inspect the next safe action without starting it.
    Next(Common),
    /// Inspect, map historical briefs or recover interrupted writes.
    Workspace(workspace::Args),
    /// Plan a sprint, manage its tasks and design direction, resume or close it.
    Sprint(sprint::Args),
    /// Read a brief, begin it, record a result or accept verified work.
    Task(sprint::TaskArgs),
    /// Research a problem or choose scoped project requirements.
    Discover(discovery::DiscoverArgs),
    /// Inspect and copy scoped discussion and OMP prompts.
    Prompts(discovery::PromptsArgs),
    /// Preview or adopt untrusted product documents.
    Import(discovery::ImportArgs),
    /// Manage scoped Markdown rules and personal preset snapshots.
    Rules(rules::Args),
    /// Browse the shared gallery, collect inspiration or manage private references.
    Refs(refs::Args),
    /// Prepare a Figma handoff or review a specific design revision.
    Design(design::Args),
    /// Inspect visual standards, preflight inputs and record human judgments.
    Quality(quality::Args),
    /// Run standalone Web operations. For mixed roots choose this or --target web.
    Web(web::Args),
}
fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
fn locate(cwd: &Path) -> Result<PathBuf, String> {
    let cwd = cwd.canonicalize().map_err(store::io)?;
    if !cwd.is_dir() {
        return Err("Choose a directory".into());
    }
    for root in cwd.ancestors() {
        match crate::config::workflow_marker(root) {
            Some(true) => return Ok(root.to_owned()),
            Some(false) => break,
            None => {}
        }
        if root.join(".git").symlink_metadata().is_ok() {
            break;
        }
    }
    Ok(cwd)
}
fn resolve(project: Option<&Path>) -> Result<PathBuf, String> {
    match project {
        Some(path) => path
            .canonicalize()
            .ok()
            .filter(|p| p.is_dir())
            .ok_or_else(|| "--project must name an existing directory".into()),
        None => locate(&std::env::current_dir().map_err(store::io)?),
    }
}
fn output(result: Result<Value, String>, json: bool) -> u8 {
    let (mut value, code) = match result {
        Ok(v) => {
            let code = if v["failed"] == true {
                1
            } else if v["blocked"] == true {
                3
            } else {
                0
            };
            (v, code)
        }
        Err(e) => {
            eprintln!("{e}");
            (
                json!({"blocked":true,"blockers":[e],"can_resume":false,"implementation_authorized":false}),
                3,
            )
        }
    };
    if !value.is_object() {
        value = json!({"result":value})
    }
    if value.get("schema").is_none() {
        value["schema"] = json!(1)
    }
    if !json && let Some(s) = value["text"].as_str() {
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{s}").and_then(|_| out.flush()).is_err() {
            return 1;
        }
    } else if crate::identity::emit(&value, json) != 0 {
        return 1;
    }
    code
}
fn execute(
    common: Common,
    lock: bool,
    recovery: bool,
    operation: impl FnOnce(&Path) -> Result<Value, String>,
) -> u8 {
    output(
        (|| {
            let root = resolve(common.project.as_deref())?;
            let _guard = if lock {
                let f = fs::File::open(&root).map_err(store::io)?;
                f.try_lock()
                    .map_err(|_| "Workspace busy; retry after the other Biner action finishes")?;
                Some(f)
            } else {
                None
            };
            if !recovery && root.join(store::JOURNAL).symlink_metadata().is_ok() {
                return Err("Pending workspace change: run biner workspace recover --plan".into());
            }
            if let Some(expected) = common.revision
                && expected != revision(&root)?
            {
                return Err(
                    "Stale workspace revision. Read biner next --json again before retrying".into(),
                );
            }
            operation(&root)
        })(),
        common.json,
    )
}
pub(crate) fn init(
    common: crate::operation::Common,
    platform: Platform,
    name: Option<String>,
    apply: bool,
) -> u8 {
    execute(
        Common {
            project: common.project,
            json: common.json,
            revision: None,
        },
        true,
        false,
        |r| workspace::initialize(r, platform, name, apply),
    )
}
pub(crate) fn run(command: Commands) -> u8 {
    use Commands::*;
    match command {
        Tui { project } => tui::run(project),
        Next(c) => execute(c, true, true, |r| Ok(next(r))),
        Workspace(a) => execute(a.common.clone(), true, true, |r| workspace::run(r, a)),
        Sprint(a) => execute(a.common.clone(), true, false, |r| sprint::run(r, a)),
        Task(a) => execute(a.common.clone(), true, false, |r| sprint::task(r, a)),
        Discover(a) => execute(a.common.clone(), true, false, |r| discovery::discover(r, a)),
        Prompts(a) => execute(a.common.clone(), true, false, |r| discovery::prompts(r, a)),
        Import(a) => execute(a.common.clone(), true, false, |r| discovery::import(r, a)),
        Rules(a) => execute(a.common.clone(), true, false, |r| rules::run(r, a)),
        Refs(a) => execute(a.common.clone(), true, false, |r| refs::run(r, a)),
        Design(a) => execute(a.common.clone(), true, false, |r| design::run(r, a)),
        Quality(a) => execute(a.common.clone(), true, false, |r| quality::run(r, a)),
        Web(a) => execute(a.common.clone(), a.owns_lock(), false, |r| {
            if !matches!(
                project(r)?.map(|p| p.platform),
                Some(Platform::Web | Platform::Mixed)
            ) {
                return Err("Select an adopted Web or mixed workspace".into());
            }
            web::run(r, a)
        }),
    }
}
fn delivery_ready(root: &Path) -> Result<(), String> {
    let ctx = next(root);
    if matches!(
        ctx["project_state"].as_str(),
        Some("configured" | "empty" | "legacy")
    ) {
        return Ok(());
    }
    if ctx["project_state"] != "active" || ctx["phase"] != "release" || ctx["blocked"] == true {
        return Err("Resolve the active sprint, QA and review before delivery".into());
    }
    quality::approved(root, &ctx)
}

// Select the parser before parsing target-specific options. Preserve native argv verbatim
// when no workflow extension exists, including legacy Xcode bundle targets.
pub(crate) fn route() -> Result<Vec<OsString>, u8> {
    let mut argv: Vec<_> = std::env::args_os().collect();
    if argv.len() == 1 && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        argv.push("tui".into())
    }
    let mut i = 1;
    while let Some(arg) = argv.get(i) {
        match arg.to_str() {
            Some("--compact" | "--profile") => i += 1,
            Some("--full-report") => i += 2,
            Some(a) if a.starts_with("--full-report=") => i += 1,
            _ => break,
        }
    }
    let Some(op) = argv.get(i).and_then(|s| s.to_str()).map(str::to_owned) else {
        return Ok(argv);
    };
    let shared = matches!(
        op.as_str(),
        "doctor" | "build" | "run" | "test" | "qa" | "screenshot" | "logs" | "deploy"
    );
    let native = matches!(
        op.as_str(),
        "archive" | "release" | "ship" | "sim" | "ui" | "watch"
    );
    if !shared && !native {
        return Ok(argv);
    }
    let mut project_path = None;
    let mut target = None;
    let mut index = i + 1;
    while index < argv.len() {
        let arg = argv[index].to_str().unwrap_or("");
        if arg == "--" {
            break;
        }
        if arg == "--project" {
            index += 1;
            project_path = argv.get(index).map(PathBuf::from)
        } else if let Some(p) = arg.strip_prefix("--project=") {
            project_path = Some(p.into())
        } else if arg == "--target" || arg.starts_with("--target=") {
            let n = if arg == "--target" { 2 } else { 1 };
            let choice = arg
                .strip_prefix("--target=")
                .or_else(|| argv.get(index + 1)?.to_str());
            if target.is_some() || !matches!(choice, Some("web" | "ios")) {
                eprintln!("Use --target web or --target ios once");
                return Err(2);
            }
            target = Some(choice == Some("web"));
            argv.drain(index..index + n);
            continue;
        }
        index += 1;
    }
    let help = argv.iter().any(|a| a == "--help" || a == "-h");
    let Ok(root) = resolve(project_path.as_deref()) else {
        if target == Some(true) {
            argv.insert(i, "web".into());
        }
        return Ok(argv);
    };
    if root.join(workspace::MANIFEST).symlink_metadata().is_err() && target.is_none() {
        return Ok(argv);
    }
    let json = argv.iter().any(|a| a == "--json");
    let fail = |message: &str| output(Err(message.to_owned()), json);
    let platform = project(&root).map_err(|e| fail(&e))?.map(|p| p.platform);
    if platform == Some(Platform::Mixed) && shared && target.is_none() && !help {
        return Err(fail(
            "Mixed workspace: specify --target web or --target ios",
        ));
    }
    let web = target.unwrap_or(platform == Some(Platform::Web));
    if !help
        && ((platform == Some(Platform::Web) && !web)
            || (web && platform == Some(Platform::Ios))
            || web && native)
    {
        return Err(fail("Operation unavailable for the selected platform"));
    }
    if web && shared {
        argv.insert(i, "web".into());
    } else if !help
        && matches!(op.as_str(), "deploy" | "release" | "ship")
        && argv.iter().any(|a| a == "--execute")
    {
        if platform == Some(Platform::Mixed) && next(&root)["platform"] == "Web" {
            return Err(fail("A Web sprint cannot authorize iOS delivery"));
        }
        delivery_ready(&root).map_err(|e| fail(&e))?;
    }
    Ok(argv)
}
