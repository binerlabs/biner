use super::{
    Common, Path, PathBuf, Value, fs, json, next, read, safe, save, transaction_with_removals,
    valid_id,
};
use clap::ValueEnum;
use library::{
    Library, Metadata, Platform, Rule, SETTINGS, Task, read_external, validate_capabilities,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{IsTerminal, Write as _};

mod library;
mod presets;
mod seeds;

pub(crate) use seeds::seed;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Args, Default)]
struct Selectors {
    /// Override the actual task for this preview only.
    #[arg(long, value_enum)]
    task: Option<Task>,
    /// Override the selected platform for this preview only.
    #[arg(long, value_enum)]
    platform: Option<Platform>,
    /// Capability IDs to use instead of the active context's capabilities.
    #[arg(long = "capability", value_name = "ID")]
    capabilities: Vec<String>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Browse project rules grouped by category.
    List {
        #[arg(long)]
        search: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long, value_enum)]
        task: Option<Task>,
        #[arg(long, value_enum)]
        platform: Option<Platform>,
    },
    /// Preview a rule's Markdown or preview the rules matching a context.
    Preview {
        id: Option<String>,
        #[command(flatten)]
        selectors: Selectors,
    },
    /// Explain the applied rules and print the OMP handoff.
    Resolve {
        #[command(flatten)]
        selectors: Selectors,
    },
    /// Enable a project rule.
    Enable { id: String },
    /// Disable an optional project rule.
    Disable { id: String },
    /// Edit Markdown via a file or the configured interactive editor.
    Edit {
        id: String,
        #[arg(long, value_name = "MARKDOWN")]
        file: Option<PathBuf>,
        #[arg(long)]
        name: Option<String>,
    },
    /// Create a new rule without replacing an existing ID.
    New {
        id: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        category: String,
        #[arg(long = "task", required = true, value_enum)]
        task_kinds: Vec<Task>,
        #[arg(long, value_enum, default_value = "all")]
        platform: Platform,
        #[arg(long = "capability", value_name = "ID")]
        capabilities: Vec<String>,
        /// Make this an enforced project policy rather than an optional switch.
        #[arg(long)]
        mandatory: bool,
        #[arg(long, value_name = "MARKDOWN")]
        file: PathBuf,
    },
    /// Delete an optional project rule after explicit confirmation.
    Delete {
        id: String,
        #[arg(long)]
        confirm: bool,
    },
    /// Manage personal rule snapshots.
    Preset {
        #[command(subcommand)]
        command: presets::Command,
    },
}

struct Scope<'a> {
    task: Option<Task>,
    platform: Option<Platform>,
    capabilities: BTreeSet<&'a str>,
    what_if: bool,
}

impl<'a> Scope<'a> {
    fn from_context(context: &'a Value, selectors: &'a Selectors) -> Result<Self, String> {
        let task = context["task_kind"]
            .as_str()
            .and_then(|s| Task::from_str(s, true).ok())
            .or_else(|| match context["phase"].as_str()? {
                "discovery" => Some(Task::Discovery),
                "setup" => Some(Task::Setup),
                "planning" => Some(Task::Planning),
                "qa" => Some(Task::Qa),
                "release" => Some(Task::Release),
                _ => None,
            })
            .or_else(|| match context["project_state"].as_str()? {
                "empty" => Some(Task::Discovery),
                _ => None,
            });
        let platform = context["platform"]
            .as_str()
            .and_then(|s| Platform::from_str(s, true).ok());
        validate_capabilities(&selectors.capabilities)?;
        let what_if = selectors.task.is_some()
            || selectors.platform.is_some()
            || !selectors.capabilities.is_empty();
        let capabilities = if selectors.capabilities.is_empty() {
            context["capabilities"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| valid_id(id))
                .collect()
        } else {
            selectors.capabilities.iter().map(String::as_str).collect()
        };
        Ok(Self {
            task: selectors.task.or(task),
            platform: selectors.platform.or(platform),
            capabilities,
            what_if,
        })
    }

    fn skip(&self, rule: &Rule, library: &Library) -> Option<String> {
        if !library.enabled(rule) {
            return Some("disabled in project settings".into());
        }
        let metadata = &rule.metadata;
        if !metadata.matches_task(self.task) {
            return Some(match self.task {
                Some(task) => format!("task kind {} does not match", selector_name(task)),
                None => "no task kind selected".into(),
            });
        }
        if !metadata.matches_platform(self.platform) {
            return Some(match self.platform {
                Some(platform) => format!("platform {} does not match", selector_name(platform)),
                None => "no platform selected".into(),
            });
        }
        let missing = metadata
            .capabilities
            .iter()
            .filter(|id| !self.capabilities.contains(id.as_str()))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if missing.is_empty() {
            None
        } else {
            Some(format!("requires capabilities: {}", missing.join(", ")))
        }
    }
}

fn selector_name<T: ValueEnum>(value: T) -> String {
    value
        .to_possible_value()
        .expect("every rule selector is a CLI value")
        .get_name()
        .into()
}

fn rule_record(rule: &Rule, enabled: bool) -> Value {
    let metadata = &rule.metadata;
    json!({
        "id": metadata.id, "name": metadata.name, "category": metadata.category,
        "task_kinds": metadata.task_kinds, "platform": metadata.platform,
        "capabilities": metadata.capabilities, "mandatory": metadata.mandatory,
        "path": rule.path, "enabled": enabled,
    })
}

fn list(
    root: &Path,
    search: Option<&str>,
    category: Option<&str>,
    task: Option<Task>,
    platform: Option<Platform>,
) -> Result<Value, String> {
    let library = Library::load(root)?;
    let mut groups: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    let search = search.map(str::to_lowercase);
    for rule in library.rules.values() {
        let metadata = &rule.metadata;
        if category.is_some_and(|category| !metadata.category.eq_ignore_ascii_case(category))
            || (task.is_some() && !metadata.matches_task(task))
            || (platform.is_some() && !metadata.matches_platform(platform))
            || search.as_ref().is_some_and(|search| {
                ![&metadata.id, &metadata.name, &metadata.category]
                    .iter()
                    .any(|part| part.to_lowercase().contains(search))
                    && !rule.body().to_lowercase().contains(search)
            })
        {
            continue;
        }
        groups
            .entry(&metadata.category)
            .or_default()
            .push(rule_record(rule, library.enabled(rule)));
    }
    let mut text = String::from("Project rules\n");
    if groups.is_empty() {
        text.push_str("No matching rules.\n");
    }
    let mut all = Vec::new();
    let group_values = groups
        .into_iter()
        .map(|(category, entries)| {
            let _ = writeln!(text, "\n{category}");
            for entry in &entries {
                let status = if entry["mandatory"] == true {
                    "mandatory"
                } else if entry["enabled"] == true {
                    "enabled"
                } else {
                    "disabled"
                };
                let id = entry["id"].as_str().unwrap_or_default();
                let name = entry["name"].as_str().unwrap_or_default();
                let _ = writeln!(text, "- {id}: {name} [{status}]");
            }
            all.extend(entries.iter().cloned());
            json!({"category": category, "rules": entries})
        })
        .collect::<Vec<_>>();
    Ok(json!({"groups": group_values, "rules": all, "text": text}))
}

fn applicable_context(
    root: &Path,
    context: &Value,
    what_if: bool,
    include_visuals: bool,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut files = Vec::new();
    let mut visuals = Vec::new();
    if safe(root, "AGENTS.md")?.is_file() {
        files.push("AGENTS.md".into());
    }
    if what_if {
        return Ok((files, visuals));
    }
    let pin_paths = context["pins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pin| pin["path"].as_str())
        .collect::<BTreeSet<_>>();
    for field in ["required_files", "reference_files"] {
        for path in context[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if path == "AGENTS.md" || path.starts_with("docs/rules/") {
                continue;
            }
            let visual = field == "reference_files"
                || pin_paths.contains(path)
                || path == "docs/design/REFERENCES.json"
                || path.starts_with("docs/design/references/");
            if (visual && !include_visuals) || !safe(root, path)?.is_file() {
                continue;
            }
            let target = if visual { &mut visuals } else { &mut files };
            if !target.iter().any(|file| file == path) {
                target.push(path.into());
            }
        }
    }
    files.sort_by_key(|p| {
        if p == "AGENTS.md" {
            0
        } else if p.ends_with("/SPEC.md") {
            1
        } else if p.contains("/tasks/") {
            2
        } else {
            3
        }
    });
    Ok((files, visuals))
}

fn instruction(task: Option<Task>, authorized: bool) -> (&'static str, &'static str) {
    match task {
        Some(Task::FigmaDesign) => (
            "OMP Figma design brief",
            "Use approved product decisions, the active surface brief and pinned visual direction. In Figma, propose the in-scope screens and their required states, reusable components and interaction notes. Identify unanswered decisions, list Figma node links and describe what needs owner review. Do not approve a design or start implementation.",
        ),
        Some(Task::FigmaAudit) => (
            "OMP Figma audit brief",
            "Inspect the named Figma version and approved standards. Compare each in-scope state with the brief and design system, record node links and identify gaps with actionable revisions. Do not apply revisions or approve the design without authorization.",
        ),
        Some(Task::Ui | Task::Logic | Task::Export | Task::BugFix) if !authorized => (
            "OMP implementation context",
            "Implementation is not authorized in this context. Inspect the current action and explain the remaining prerequisite; do not edit files, run deployment actions or begin another brief.",
        ),
        Some(Task::Ui) => (
            "OMP UI implementation prompt",
            "Implement the current UI brief using approved visual decisions and existing components. Check relevant states, accessibility and visual fidelity. Verify the change, record its evidence with Biner and stop before the next brief.",
        ),
        Some(Task::Logic) => (
            "OMP logic implementation prompt",
            "Implement only the current behavior and its edge cases. Verify the relevant observable behavior, record the command and evidence with Biner and stop before the next brief.",
        ),
        Some(Task::Export) => (
            "OMP file export prompt",
            "Implement only the requested export. Verify output fidelity and format against its approved sources, record evidence with Biner and stop before the next brief. Do not upload or publish the result.",
        ),
        Some(Task::BugFix) => (
            "OMP bug-fix implementation prompt",
            "Identify the root cause, fix only the current bug and verify the regression and affected callers. Record the command and evidence with Biner, then stop without resuming or starting another brief automatically.",
        ),
        Some(Task::Qa) => (
            "OMP QA prompt",
            "Check only the target's applicable acceptance criteria. Record the actual commands, outcomes, evidence paths and remaining gaps. Do not claim a manual check ran without evidence, authorize a release or start implementation.",
        ),
        Some(Task::Release) => (
            "OMP release review prompt",
            "Review the current release prerequisites and evidence. Report outstanding checks and decisions. Do not deploy, upload, submit or publish without separate explicit approval.",
        ),
        Some(Task::Discovery) => (
            "OMP discovery context",
            "Inspect the current discovery inputs. Distinguish evidence from assumptions, identify the cheapest credible next test and preserve the owner's STOP, TEST or BUILD decision.",
        ),
        Some(Task::Setup) => (
            "OMP setup context",
            "Read the applicable target and requirements. Distinguish selected, installed and verified tools. Explain blockers and do not install or configure external accounts without authorization.",
        ),
        Some(Task::Planning) => (
            "OMP planning context",
            "Use approved inputs to identify the smallest sprint and its acceptance criteria. List unresolved decisions before implementation; do not start or advance a task.",
        ),
        _ => (
            "OMP workflow context",
            "Inspect the current action. Do not implement or advance the workflow without an authorized brief.",
        ),
    }
}

fn resolve_scope(
    root: &Path,
    context: &Value,
    selectors: &Selectors,
    library: &Library,
) -> Result<Value, String> {
    let scope = Scope::from_context(context, selectors)?;
    let include_visuals = matches!(
        scope.task,
        Some(Task::FigmaDesign | Task::FigmaAudit | Task::Ui | Task::Qa)
    );
    let (entry_files, visual_files) =
        applicable_context(root, context, scope.what_if, include_visuals)?;
    let authorized = !scope.what_if && context["implementation_authorized"] == true;
    let (heading, prompt) = instruction(scope.task, authorized);
    let mut text = format!("# {heading}\n\n");
    if scope.what_if {
        text.push_str("What-if preview only. This does not select a task or authorize work.\n\n");
    } else if let Some(action) = context["action"].as_str() {
        let _ = writeln!(text, "Current Biner action: {action}\n");
        if context["blocked"] == true {
            text.push_str(
                "This context is blocked. Explain the blocker before taking any action below.\n\n",
            );
        }
    }
    if let Some(task) = scope.task {
        let _ = writeln!(text, "Task kind: {}", selector_name(task));
    }
    if let Some(platform) = scope.platform {
        let _ = writeln!(text, "Platform: {}", selector_name(platform));
    }
    text.push_str("\n1. Read the project entry instructions first, then the exact sprint spec and brief if listed.\n");
    for path in &entry_files {
        let _ = writeln!(text, "   - `{path}`");
    }
    if scope.what_if {
        text.push_str("2. These rules are a what-if preview, not evidence of a read. Resolve again without overrides before acting on a live task.\n");
    } else {
        text.push_str("2. Resolve the rules from the current tree (`biner rules resolve --json`). Use this list as a preview, not evidence of a read.\n");
    }
    text.push_str("3. Inspect only applicable pinned references for the selected surface.\n");
    for path in &visual_files {
        let _ = writeln!(text, "   - `{path}`");
    }
    text.push_str("4. Load only the matching Markdown listed under Read by OMP. Existing mandatory project instructions still apply.\n\n");
    let mut required_files = Vec::new();
    let mut matched = Vec::new();
    let mut skipped = Vec::new();
    let mut skip_text = String::new();
    text.push_str("Read by OMP (to load; not yet read):\n");
    for rule in library.rules.values() {
        let mut record = rule_record(rule, library.enabled(rule));
        if let Some(reason) = scope.skip(rule, library) {
            let _ = writeln!(skip_text, "- `{}` — {reason}", rule.path);
            record["reason"] = json!(reason);
            skipped.push(record);
        } else {
            let _ = writeln!(text, "- `{}` — {}", rule.path, rule.metadata.name);
            record["reason"] = json!("enabled and matches task, platform and capabilities");
            required_files.push(rule.path.as_str());
            matched.push(record);
        }
    }
    if matched.is_empty() {
        text.push_str("- No matching rule files.\n");
    }
    text.push_str("\nSkipped:\n");
    if skipped.is_empty() {
        text.push_str("- No skipped rule files.\n");
    } else {
        text.push_str(&skip_text);
    }
    let _ = writeln!(text, "\n{prompt}");
    Ok(json!({
        "task_kind": scope.task, "platform": scope.platform, "capabilities": scope.capabilities,
        "what_if": scope.what_if, "implementation_authorized": authorized,
        "required_files": required_files, "entry_files": entry_files, "reference_files": visual_files,
        "read_by_omp": matched, "skipped": skipped, "text": text,
    }))
}

pub(crate) fn resolve(root: &Path, context: &Value) -> Result<Value, String> {
    resolve_scope(root, context, &Selectors::default(), &Library::load(root)?)
}

fn toggle(root: &Path, id: &str, enabled: bool) -> Result<Value, String> {
    let mut library = Library::load(root)?;
    let rule = library.get(id)?;
    if rule.metadata.mandatory && !enabled {
        return Err(format!("{id} is mandatory and cannot be disabled"));
    }
    let changed = if enabled {
        library.switches.disabled.remove(id)
    } else {
        library.switches.disabled.insert(id.into())
    };
    if changed {
        save(
            root,
            SETTINGS,
            &library.switches.encode()?,
            library.settings_present,
        )?;
    }
    let status = if enabled { "enabled" } else { "disabled" };
    Ok(
        json!({"id": id, "enabled": enabled, "changed": changed, "text": format!("Rule {id}: {status}.\n")}),
    )
}

struct Draft {
    directory: tempfile::TempDir,
    path: PathBuf,
}

impl Draft {
    fn preserve(self, error: String) -> String {
        let path = self
            .directory
            .keep()
            .join(self.path.file_name().expect("draft has a filename"));
        format!(
            "{error}\nDraft preserved at {}. Retry with --file after correcting it.",
            path.display()
        )
    }
}

fn edit_in_terminal(rule: &Rule) -> Result<Option<Draft>, String> {
    if !(std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal())
    {
        return Err(
            "interactive editing needs a terminal; use --file MARKDOWN or --name NAME".into(),
        );
    }
    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .ok_or("set VISUAL or EDITOR, or use --file MARKDOWN")?;
    let work =
        tempfile::tempdir().map_err(|error| format!("temporary editor directory: {error}"))?;
    let path = work.path().join(format!("{}.md", rule.metadata.id));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| format!("temporary editor file: {error}"))?;
    file.write_all(rule.source.as_bytes())
        .map_err(|error| format!("temporary editor file: {error}"))?;
    drop(file);
    // The editor is chosen by the user; pass the temporary filename as data.
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("exec {editor} \"$1\""))
        .arg("biner-rules-editor")
        .arg(&path)
        .status()
        .map_err(|error| format!("could not start editor: {error}"))?;
    if !status.success() {
        return Ok(None);
    }
    Ok(Some(Draft {
        directory: work,
        path,
    }))
}

fn edit(
    root: &Path,
    id: &str,
    file: Option<&Path>,
    name: Option<String>,
    json_mode: bool,
) -> Result<Value, String> {
    let library = Library::load(root)?;
    let rule = library.get(id)?;
    if let Some(file) = file {
        return apply_edit(root, rule, read_external(file)?, name);
    }
    if name.is_some() {
        return apply_edit(root, rule, rule.source.clone(), name);
    }
    if json_mode {
        return Err("--json editing requires --file MARKDOWN or --name NAME".into());
    }
    let Some(draft) = edit_in_terminal(rule)? else {
        return Ok(
            json!({"id": id, "changed": false, "cancelled": true, "text": "Editor cancelled; no project files changed.\n"}),
        );
    };
    let result = read_external(&draft.path).and_then(|source| apply_edit(root, rule, source, None));
    result.map_err(|error| draft.preserve(error))
}

fn apply_edit(
    root: &Path,
    rule: &Rule,
    source: String,
    name: Option<String>,
) -> Result<Value, String> {
    let id = &rule.metadata.id;
    let mut edited = if source.starts_with("---\n") || source.starts_with("---\r\n") {
        Rule::parse(source)?
    } else {
        Rule::create(&rule.metadata, &source)?
    };
    if edited.metadata.id != rule.metadata.id {
        return Err("rule IDs are stable; edit the display name instead".into());
    }
    if rule.metadata.mandatory != edited.metadata.mandatory {
        return Err("editing cannot change a rule's mandatory status".into());
    }
    if let Some(name) = name
        && name != edited.metadata.name
    {
        edited.metadata.name = name;
        edited = Rule::create(&edited.metadata, edited.body())?;
    }
    let changed = edited.source != rule.source;
    if changed {
        if read(root, &rule.path)? != rule.source {
            return Err(format!(
                "{} changed during the edit; no changes applied",
                rule.path
            ));
        }
        if edited.path == rule.path {
            save(root, &rule.path, edited.source.as_bytes(), true)?;
        } else {
            transaction_with_removals(
                root,
                vec![(edited.path.clone(), edited.source.into_bytes(), false)],
                vec![rule.path.clone()],
            )?;
        }
    }
    let message = if changed { "Updated" } else { "Unchanged" };
    Ok(
        json!({"id": id, "path": edited.path, "changed": changed, "text": format!("{message} rule {id}.\n")}),
    )
}

fn create(root: &Path, metadata: &Metadata, file: &Path) -> Result<Value, String> {
    let library = Library::load(root)?;
    if library.rules.contains_key(&metadata.id) {
        return Err(format!(
            "rule {} already exists; use rules edit",
            metadata.id
        ));
    }
    library::validate_rule_count(library.rules.len() + 1)?;
    let rule = Rule::create(metadata, &read_external(file)?)?;
    save(root, &rule.path, rule.source.as_bytes(), false)?;
    Ok(
        json!({"id": metadata.id, "path": rule.path, "text": format!("Created rule {}.\n", metadata.id)}),
    )
}

fn delete(root: &Path, id: &str, confirm: bool) -> Result<Value, String> {
    let mut library = Library::load(root)?;
    let rule = library
        .rules
        .remove(id)
        .ok_or_else(|| format!("unknown rule: {id}"))?;
    if rule.metadata.mandatory {
        return Err(format!("{id} is mandatory and cannot be deleted"));
    }
    if !confirm {
        return Err(format!(
            "deletion of {} was not confirmed; use `biner rules delete {id} --confirm`",
            rule.path
        ));
    }
    let changes = if library.switches.disabled.remove(id) {
        vec![(SETTINGS.into(), library.switches.encode()?, true)]
    } else {
        Vec::new()
    };
    transaction_with_removals(root, changes, vec![rule.path])?;
    Ok(json!({"id": id, "text": format!("Deleted rule {id}.\n")}))
}

pub(crate) fn run(root: &Path, args: Args) -> Result<Value, String> {
    match args.command {
        Command::List {
            search,
            category,
            task,
            platform,
        } => list(root, search.as_deref(), category.as_deref(), task, platform),
        Command::Preview {
            id: Some(id),
            selectors,
        } => {
            let library = Library::load(root)?;
            let rule = library.get(&id)?;
            let context = next(root);
            let scope = Scope::from_context(&context, &selectors)?;
            let reason = scope.skip(rule, &library);
            let decision = match &reason {
                Some(reason) => format!("Skipped: {reason}"),
                None => "Read by OMP (to load; not yet read)".into(),
            };
            let mut record = rule_record(rule, library.enabled(rule));
            record["reason"] = json!(reason);
            record["matches"] = json!(reason.is_none());
            record["markdown"] = json!(rule.body());
            record["text"] = json!(format!(
                "{} — {decision}\n{}\n\n{}",
                rule.metadata.name,
                rule.path,
                rule.body()
            ));
            Ok(record)
        }
        Command::Preview {
            id: None,
            selectors,
        }
        | Command::Resolve { selectors } => {
            let context = next(root);
            if selectors.task.is_none()
                && selectors.platform.is_none()
                && selectors.capabilities.is_empty()
            {
                resolve(root, &context)
            } else {
                resolve_scope(root, &context, &selectors, &Library::load(root)?)
            }
        }
        Command::Enable { id } => toggle(root, &id, true),
        Command::Disable { id } => toggle(root, &id, false),
        Command::Edit { id, file, name } => {
            edit(root, &id, file.as_deref(), name, args.common.json)
        }
        Command::New {
            id,
            name,
            category,
            task_kinds,
            platform,
            capabilities,
            mandatory,
            file,
        } => create(
            root,
            &Metadata {
                id,
                name,
                category,
                task_kinds,
                platform,
                capabilities,
                mandatory,
            },
            &file,
        ),
        Command::Delete { id, confirm } => delete(root, &id, confirm),
        Command::Preset { command } => presets::run(root, command),
    }
}
