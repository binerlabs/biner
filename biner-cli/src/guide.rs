//! The files in the selected project are authoritative. Re-index each read, never cache their contents.
use crate::{config, identity, operation, plan};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Exact app or staging directory. Never falls back to a newer master.
    #[arg(long, default_value = ".")]
    project: PathBuf,
    /// Local step: iOS 01–11, iOS Vibing 05–11, older studio layouts up to 00–15.
    #[arg(long,required_unless_present="command",value_parser=clap::value_parser!(u8).range(0..=15))]
    step: Option<u8>,
    /// Look up a command's applicable steps, or narrow a selected step's contract.
    #[arg(long)]
    command: Option<String>,
    #[arg(long)]
    json: bool,
    /// Print only the selected step's exact Markdown after the same validation.
    #[arg(long, requires = "step", conflicts_with_all = ["json", "command"])]
    text: bool,
    /// Append shared contracts cited by the prompt and its checkpoints, once in citation order.
    #[arg(long, requires = "text")]
    with_contracts: bool,
}
const LEGACY_STEPS: [&[&str]; 16] = [
    &[],
    &[],
    &[],
    &[],
    &[],
    &[],
    &[],
    &[
        "init", "scaffold", "config", "setup", "status", "doctor", "build", "run", "aso",
    ],
    &[
        "config",
        "status",
        "build",
        "run",
        "test",
        "logs",
        "screenshot",
        "ui",
        "sim",
        "watch",
        "diagnose",
        "localization",
    ],
    &[
        "qa",
        "test",
        "logs",
        "screenshot",
        "archive",
        "release",
        "ship",
        "diagnose",
    ],
    &["deploy", "aso", "qa"],
    &["assets", "metadata"],
    &["metadata", "version", "localization", "aso", "assets"],
    &["metadata", "assets"],
    &[
        "status", "metadata", "version", "archive", "release", "ship",
    ],
    &["metrics", "portfolio", "status", "aso", "deploy"],
];
const QA_COMMANDS: &[&str] = &["qa", "test", "logs", "screenshot", "archive", "diagnose"];
// v23.11 separates native QA/archive from binary delivery. Keep the legacy
// map for existing project-local v23.0–v23.10 copies; this is navigation,
// not an authorization or a release-readiness check.
fn step_commands(workflow_minor: u16, step: usize) -> &'static [&'static str] {
    if workflow_minor >= 11 {
        if workflow_minor >= 35 {
            match step {
                1 | 3 => return &["research"],
                4..=6 => return &["brief"],
                _ => {}
            }
        }
        match step {
            9 => QA_COMMANDS,
            12 => &[
                "metadata",
                "version",
                "localization",
                "aso",
                "assets",
                "release",
                "status",
            ],
            14 => &["status", "metadata", "version", "release", "ship"],
            _ => LEGACY_STEPS[step],
        }
    } else {
        LEGACY_STEPS[step]
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Studio(u16),
    Vibing,
}

impl Layout {
    fn consolidated(self) -> bool {
        matches!(self, Self::Studio(57..) | Self::Vibing)
    }

    fn includes(self, n: usize) -> bool {
        match self {
            Self::Studio(0..=33) => true,
            Self::Studio(34) => n != 3,
            Self::Studio(35..=56) => n != 0,
            Self::Studio(_) => (1..=11).contains(&n),
            Self::Vibing => (5..=11).contains(&n),
        }
    }

    fn commands(self, n: usize) -> &'static [&'static str] {
        if let Self::Studio(minor) = self
            && (!self.consolidated() || n < 7)
        {
            return step_commands(minor, n);
        }
        match n {
            7 => &[
                "init",
                "scaffold",
                "config",
                "setup",
                "status",
                "doctor",
                "build",
                "run",
                "aso",
                "test",
                "logs",
                "screenshot",
                "ui",
                "sim",
                "watch",
                "diagnose",
                "localization",
            ],
            8 => QA_COMMANDS,
            9 => &["deploy", "aso", "qa", "assets", "metadata"],
            10 => &[
                "metadata",
                "version",
                "localization",
                "aso",
                "assets",
                "release",
                "status",
                "ship",
            ],
            11 => LEGACY_STEPS[15],
            _ => &[], // Vibing design does not use the studio PDF brief.
        }
    }
}

fn source(root: &Path, name: &str) -> Result<String, String> {
    let error = || {
        format!(
            "Read the selected project's {name}; expected one safe, nonempty UTF-8 Markdown file (up to 2 MiB)."
        )
    };
    let path = root.join(name);
    if !name.ends_with(".md") || name.chars().any(char::is_control) {
        return Err(error());
    }
    if path
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Err(format!(
            "The selected folder has no {name}. Place the matching approved policy and workflow copies at the project root. Never substitute another app's copy or the Biner master."
        ));
    }
    if operation::owned_path(root, &path, false).is_err() {
        return Err(error());
    }
    let mut data = String::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| error())?
        .take(2 * 1024 * 1024 + 1)
        .read_to_string(&mut data)
        .map_err(|_| error())?;
    if data.trim().is_empty() || data.len() > 2 * 1024 * 1024 {
        return Err(error());
    }
    Ok(data)
}
struct Index<'a> {
    lines: Vec<&'a str>,
    headings: Vec<(usize, &'a str)>,
    version: &'a str,
    layout: Layout,
}
impl<'a> Index<'a> {
    fn new(input: &'a str, name: &str, marker: &str) -> Result<Self, String> {
        let lines = input.lines().collect::<Vec<_>>();
        let mut fenced = false;
        let mut headings = Vec::new();
        let mut version = None;
        for (n, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with("```") {
                fenced = !fenced;
                continue;
            }
            if fenced {
                continue;
            }
            let vibing = line.strip_prefix("_iOS Vibing v");
            if let Some(raw) = line.strip_prefix(marker).or(vibing) {
                let v = raw.split_whitespace().next().unwrap_or_default();
                let invalid = || format!("Read {name}: ambiguous or unsupported version header.");
                let layout = if v.starts_with("2.") {
                    let mut parts = v.split('.');
                    if parts.clone().count() != 3 || parts.any(|p| p.parse::<u16>().is_err()) {
                        return Err(invalid());
                    }
                    Layout::Vibing
                } else {
                    Layout::Studio(
                        v.strip_prefix("23.")
                            .and_then(|minor| minor.parse().ok())
                            .ok_or_else(invalid)?,
                    )
                };
                if vibing.is_some() != (marker == "_Studio policy v" && layout == Layout::Vibing)
                    || version.replace((v, layout)).is_some()
                {
                    return Err(invalid());
                }
            }
            if let Some(title) = line.strip_prefix("## ") {
                headings.push((n, title));
            }
        }
        if fenced || headings.is_empty() {
            return Err(format!("Read {name}: incomplete section or code fence."));
        }
        let (version, layout) =
            version.ok_or_else(|| format!("Read {name}: missing version header."))?;
        Ok(Self {
            lines,
            headings,
            version,
            layout,
        })
    }
    fn range(&self, i: usize) -> std::ops::Range<usize> {
        self.headings[i].0..self.headings.get(i + 1).map_or(self.lines.len(), |h| h.0)
    }
    fn reference(&self, i: usize) -> Value {
        let r = self.range(i);
        json!({"section":self.headings[i].1,"lines":[r.start+1,r.end]})
    }
}
fn append_contracts(text: &mut String, shared: &[&str], step: &[&str]) -> Result<(), String> {
    let invalid = || {
        "Missing or ambiguous shared prompt contracts; read the local step and cited sections directly.".to_owned()
    };
    let mut citations = step.iter().filter(|s| s.starts_with("Shared contracts ("));
    let (_, list) = citations
        .next()
        .and_then(|s| s.split_once("): "))
        .ok_or_else(invalid)?;
    if citations.next().is_some() {
        return Err(invalid());
    }
    let mut sections = std::collections::BTreeMap::new();
    let mut in_group = false;
    let mut fenced = false;
    let mut active: Option<(&str, usize)> = None;
    // A final boundary closes the last section without including the workflow map.
    for (i, line) in shared.iter().copied().chain(["### "]).enumerate() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        if fenced || !(line.starts_with("### ") || line.starts_with("#### ")) {
            continue;
        }
        if let Some((id, start)) = active.take()
            && (shared[start + 1..i].iter().all(|s| s.trim().is_empty())
                || sections.insert(id, start..i).is_some())
        {
            return Err(invalid());
        }
        if line.starts_with("### ") {
            in_group = line.starts_with("### Shared OMP prompt contracts");
        } else if in_group {
            let (id, _) = line
                .trim_start_matches("#### ")
                .split_once(" — ")
                .ok_or_else(invalid)?;
            active = Some((id, i));
        }
    }
    let mut ids = Vec::new();
    if let Some(common) = list.strip_prefix("read and apply ") {
        let (common, _) = common.split_once(" in full under ").ok_or_else(invalid)?;
        ids.extend(common.split(", "));
        for line in step.iter().filter(|l| l.starts_with("CHECKPOINT — ")) {
            if let Some((_, extra)) = line.split_once(" (also apply ") {
                for id in extra.strip_suffix(')').ok_or_else(invalid)?.split(", ") {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
    } else {
        for item in list.split(';') {
            let (id, _) = item.trim().split_once(' ').ok_or_else(invalid)?;
            ids.push(id);
        }
    }
    for id in ids {
        let range = sections.remove(id).ok_or_else(invalid)?;
        text.push('\n');
        for line in &shared[range] {
            text.push('\n');
            text.push_str(line);
        }
    }
    Ok(())
}

fn guide(args: &Args, compact: bool) -> Result<Value, String> {
    let host = crate::runtime::system_host().map_err(|e| e.message)?;
    config::check_project_input(Some(&args.project), &host).map_err(|e| e.message)?;
    let root = args
        .project
        .canonicalize()
        .map_err(|_| "Select an existing project directory.")?;
    if !root.is_dir() {
        return Err("Select a project directory, not a bundle file.".into());
    }
    let policy = if config::studio_for(&root, &host.home).is_some() {
        Some(config::studio_policy(&root, &host.home).map_err(|e| e.message)?)
    } else {
        None
    };
    let rules = policy
        .as_ref()
        .and_then(|p| p.rules_file.as_deref())
        .unwrap_or("AGENTS.md");
    let workflow = policy
        .as_ref()
        .and_then(|p| p.workflow_file.as_deref())
        .unwrap_or("indiehacker.md");
    let policy_text = source(&root, rules)?;
    let book_text = source(&root, workflow)?;
    let a = Index::new(&policy_text, rules, "_Studio policy v")?;
    let w = Index::new(&book_text, workflow, "_Workflow v")?;
    if a.version != w.version {
        return Err(format!(
            "Reconcile the version headers in {rules} and {workflow}; do not substitute master copies."
        ));
    }
    for title in [
        "How to use this file",
        "Pinned Environment & Target Discovery",
        "Language policy",
        "Working agreement",
        "Automation-First Execution",
        "Completion-First, Automation-First Execution",
        "Continuous execution",
        "Unhappy paths",
        "Risk-Based QA",
        "Command-line tools",
        "Release and post-launch",
    ] {
        if a.headings.iter().filter(|h| h.1.starts_with(title)).count() != 1 {
            return Err(format!(
                "Read {rules}: missing or ambiguous section {title}."
            ));
        }
    }
    let numbers = (0..LEGACY_STEPS.len()).filter(|&n| w.layout.includes(n));
    if w.headings.len() != 3 + numbers.clone().count()
        || !w.headings[0].1.starts_with("Start Here")
        || w.headings[1].1 != "Workflow Map"
        || w.headings[2].1 != "Manual File Handoffs"
    {
        return Err(format!(
            "Read {workflow}: expected Start Here, Workflow Map, Manual File Handoffs and unique steps for v{}.",
            w.version
        ));
    }
    let contracts = identity::commands(args.command.as_deref(), false);
    if contracts.is_empty() {
        return Err("Unknown compiled command; inspect capabilities.".into());
    }
    let mut steps = Vec::new();
    for (offset, n) in numbers.enumerate() {
        let commands = w.layout.commands(n);
        let i = offset + 3;
        let invalid = || {
            format!(
                "Read {workflow} Step {n:02}: check its heading, Workflow Map row, manual inputs, prompt and expected output."
            )
        };
        if !w.headings[i].1.starts_with(&format!("{n:02} — ")) {
            return Err(invalid());
        }
        if args.step.is_some_and(|s| s as usize != n)
            || args
                .command
                .as_deref()
                .is_some_and(|c| !commands.contains(&c))
        {
            continue;
        }
        let lines = &w.lines[w.range(i)];
        let count = if matches!(w.layout, Layout::Studio(0..=33)) && n == 1 {
            2
        } else {
            1
        };
        let checkpoints = match (w.layout.consolidated(), n) {
            (true, 7 | 9) => 2,
            (true, 10) => 3,
            _ => 0,
        };
        let inputs = if checkpoints > 0 {
            "**Inputs by checkpoint**"
        } else if w.layout == Layout::Vibing && n == 5 {
            "**Start here with an idea.**"
        } else {
            "**Manual inputs"
        };
        for prefix in [inputs, "**Prompt —", "**Expected output:"] {
            if lines.iter().filter(|l| l.starts_with(prefix)).count() != count {
                return Err(invalid());
            }
        }
        let mut checkpoint_gates = Vec::new();
        if checkpoints > 0 {
            let mut outputs = lines
                .iter()
                .skip_while(|l| !l.starts_with("**Expected output:"));
            for title in lines.iter().filter_map(|l| l.strip_prefix("CHECKPOINT — ")) {
                let title = title
                    .split_once(" (also apply ")
                    .map_or(title, |(name, _)| name);
                let prefix = format!("**{title}:**");
                let gate = outputs
                    .find(|l| l.starts_with(&prefix))
                    .ok_or_else(invalid)?;
                checkpoint_gates.push(*gate);
            }
            if checkpoint_gates.len() != checkpoints {
                return Err(invalid());
            }
        }
        let prefix = format!("| {n:02} |");
        let mut rows = w.lines[w.range(1)]
            .iter()
            .filter(|l| l.starts_with(&prefix));
        let row = rows.next().ok_or_else(invalid)?;
        if rows.next().is_some() {
            return Err(invalid());
        }
        let mut step = w.reference(i);
        step["dependency"] = json!(row);
        step["commands"] = json!(commands);
        if !compact && args.step.is_some() {
            let mut text = lines.join("\n");
            if args.with_contracts {
                append_contracts(&mut text, &w.lines[w.range(0)], lines)?;
            }
            step["text"] = Value::String(text);
        } else {
            step["gates"] = json!(
                lines
                    .iter()
                    .filter(
                        |l| l.starts_with("**Expected output:") || l.starts_with("**Owner handoff")
                    )
                    .copied()
                    .chain(checkpoint_gates)
                    .collect::<Vec<_>>()
            );
        }
        steps.push(step);
    }
    if steps.is_empty() {
        return Err("No validated workflow mapping for this selection. Read the applicable local step and capabilities separately.".into());
    }
    let relevant = contracts
        .into_iter()
        .filter(|c| {
            steps
                .iter()
                .any(|s| s["commands"].as_array().unwrap().contains(&c["name"]))
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"schema_version":1,"workflow_version":a.version,"scope":"project-local navigation only; read applicable referenced rules and the complete step before execution; no approvals inferred", "project_context":"PROJECT_CONTEXT.yaml if present; approved design, product and scoped TOML remain required where applicable",
        "policy":{"source":rules,"sha256":plan::hash(policy_text.as_bytes()),"sections":(0..a.headings.len()).map(|i|a.reference(i)).collect::<Vec<_>>()},
        "workflow":{"source":workflow,"sha256":plan::hash(book_text.as_bytes()),"shared":(0..3).map(|i|w.reference(i)).collect::<Vec<_>>(),"steps":steps},"compiled_contracts":relevant,"identity":identity::value()}),
    )
}
pub(crate) fn run(args: Args, compact: bool) -> u8 {
    if args.text && compact {
        eprintln!("error: --text prints the complete step; omit --compact.");
        return 2;
    }
    match guide(&args, compact) {
        Ok(v) if args.text => {
            let workflow = &v["workflow"];
            let step = &workflow["steps"][0];
            let header = format!(
                "<!-- {} v{} · {} · lines {}–{} · sha256 {} -->",
                workflow["source"].as_str().unwrap_or_default(),
                v["workflow_version"].as_str().unwrap_or_default(),
                step["section"].as_str().unwrap_or_default(),
                step["lines"][0],
                step["lines"][1],
                workflow["sha256"].as_str().unwrap_or_default(),
            );
            let mut out = std::io::stdout().lock();
            u8::from(
                writeln!(
                    out,
                    "{header}\n{}",
                    step["text"].as_str().unwrap_or_default()
                )
                .is_err(),
            )
        }
        Ok(v) => identity::emit(&v, args.json),
        Err(message) => {
            identity::emit(
                &json!({"schema_version":1,"status":"BLOCKED","failure":{"code":"guide_incomplete","message":message}}),
                args.json,
            );
            3
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dependency_ordered_mapping_preserves_legacy_projects() {
        for minor in [0, 7, 10] {
            assert!(step_commands(minor, 9).contains(&"release"));
            assert!(step_commands(minor, 9).contains(&"ship"));
            assert!(!step_commands(minor, 12).contains(&"release"));
        }
        for minor in [11, 12] {
            let qa = step_commands(minor, 9);
            assert!(qa.contains(&"qa"));
            assert!(qa.contains(&"archive"));
            assert!(!qa.contains(&"release"));
            assert!(!qa.contains(&"ship"));
            assert!(step_commands(minor, 12).contains(&"metadata"));
            assert!(step_commands(minor, 12).contains(&"release"));
            assert!(step_commands(minor, 12).contains(&"status"));
            assert!(step_commands(minor, 14).contains(&"release"));
            assert!(step_commands(minor, 14).contains(&"ship"));
            assert!(!step_commands(minor, 14).contains(&"archive"));
            for step in (0..16).filter(|step| !matches!(*step, 9 | 12 | 14)) {
                assert_eq!(step_commands(minor, step), step_commands(10, step));
            }
        }
    }
    #[test]
    fn contracts_follow_local_citations_and_fail_closed_on_drift() {
        let group = [
            "### Shared OMP prompt contracts",
            "#### S01 — One",
            "First rule",
            "#### S02 — Two",
            "Unrelated rule",
            "#### S03 — Three",
            "Last rule",
        ];
        let refs = ["Shared contracts (required): S03 Three; S01 One."];
        let mut text = "Step".to_owned();
        append_contracts(&mut text, &group, &refs).unwrap();
        assert_eq!(
            text,
            "Step\n\n#### S03 — Three\nLast rule\n\n#### S01 — One\nFirst rule"
        );
        assert!(append_contracts(&mut text, &group[..5], &refs).is_err());
        assert!(append_contracts(&mut text, &group, &[]).is_err());
        let mut duplicate = group;
        duplicate[3] = duplicate[1];
        assert!(append_contracts(&mut text, &duplicate, &refs).is_err());
    }

    #[test]
    fn exact_project_file_freshness_and_ambiguity() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("local.md");
        std::fs::write(
            &p,
            "_Workflow v23.7 ·\n## Workflow Map\n```\n## not a heading\n```\n",
        )
        .unwrap();
        let original = source(d.path(), "local.md").unwrap();
        let index = Index::new(&original, "local.md", "_Workflow v").unwrap();
        assert_eq!(index.headings, vec![(1, "Workflow Map")]);
        assert_eq!(index.version, "23.7");
        std::fs::write(&p, "_Workflow v23.8 ·\n## New\n").unwrap();
        let fresh = source(d.path(), "local.md").unwrap();
        assert_eq!(
            Index::new(&fresh, "local.md", "_Workflow v")
                .unwrap()
                .version,
            "23.8"
        );
        assert!(Index::new(&(original + &fresh), "local.md", "_Workflow v").is_err());
        std::os::unix::fs::symlink(&p, d.path().join("link.md")).unwrap();
        assert!(source(d.path(), "link.md").is_err());
    }
}
