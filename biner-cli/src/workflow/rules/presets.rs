use super::library::{Library, MAX_DOCUMENT, Rule, SETTINGS, entries};
use super::{
    Path, PathBuf, Value, fs, json, read, rule_record, safe, save, transaction_with_removals,
    valid_id,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const DIRECTORY: &str = "biner/rules-presets";
type Captures = BTreeMap<String, (Rule, bool)>;

#[derive(clap::Subcommand)]
pub(super) enum Command {
    /// List personal snapshots.
    List,
    /// Inspect a snapshot, including captured Markdown and switches.
    Inspect { name: String },
    /// Save an independent snapshot. An existing name is never overwritten.
    Save { name: String },
    /// Preview changes or apply the exact reviewed diff.
    Apply {
        name: String,
        /// Include removal of optional rules that are absent from the snapshot.
        #[arg(long)]
        prune: bool,
        /// Inspect differences only (the default).
        #[arg(long, conflicts_with = "execute")]
        plan: bool,
        #[arg(long, requires = "approve")]
        execute: bool,
        /// Exact SHA-256 from the matching rule preset plan.
        #[arg(
            long,
            visible_alias = "digest",
            requires = "execute",
            value_name = "SHA256"
        )]
        approve: Option<String>,
    },
    /// Delete a personal snapshot without changing any project.
    Delete {
        name: String,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot<T> {
    schema: u32,
    rules: Vec<CapturedRule<T>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CapturedRule<T> {
    markdown: T,
    enabled: bool,
}

fn config_home(create: bool) -> Result<Option<PathBuf>, String> {
    let path = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or("set XDG_CONFIG_HOME or HOME to use personal rule presets")?;
    if !path.is_absolute() {
        return Err("the personal preset configuration directory must be absolute".into());
    }
    if create {
        fs::create_dir_all(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    match path.canonicalize() {
        Ok(root) if root.is_dir() => Ok(Some(root)),
        Ok(_) => Err(format!(
            "{}: expected a configuration directory",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn preset_path(name: &str) -> Result<String, String> {
    if !valid_id(name) {
        return Err("preset name must be a valid Biner ID".into());
    }
    Ok(format!("{DIRECTORY}/{name}.json"))
}

fn load(root: &Path, path: &str) -> Result<Captures, String> {
    let source = read(root, path)?;
    let snapshot: Snapshot<String> =
        serde_json::from_str(&source).map_err(|error| format!("{path}: {error}"))?;
    if snapshot.schema != 1 {
        return Err(format!(
            "{path}: unsupported snapshot schema {}",
            snapshot.schema
        ));
    }
    super::library::validate_rule_count(snapshot.rules.len())?;
    let mut rules = BTreeMap::new();
    for capture in snapshot.rules {
        let rule = Rule::parse(capture.markdown).map_err(|error| format!("{path}: {error}"))?;
        if rule.metadata.mandatory && !capture.enabled {
            return Err(format!(
                "{path}: mandatory rule {} cannot be disabled",
                rule.metadata.id
            ));
        }
        let id = rule.metadata.id.clone();
        if rules.insert(id.clone(), (rule, capture.enabled)).is_some() {
            return Err(format!("{path}: duplicate rule ID {id}"));
        }
    }
    Ok(rules)
}

fn get(name: &str) -> Result<Captures, String> {
    let path = preset_path(name)?;
    let root = config_home(false)?.ok_or_else(|| format!("unknown preset: {name}"))?;
    load(&root, &path)
}

fn list() -> Result<Value, String> {
    let mut presets = Vec::new();
    let mut text = String::from("Personal rule presets\n");
    if let Some(root) = config_home(false)? {
        let dir = safe(&root, DIRECTORY)?;
        if dir
            .try_exists()
            .map_err(|error| format!("{}: {error}", dir.display()))?
        {
            for (file, ty) in entries(&dir, DIRECTORY)? {
                let Some(name) = file
                    .strip_suffix(".json")
                    .filter(|s| ty.is_file() && valid_id(s))
                else {
                    return Err(format!(
                        "{DIRECTORY}/{file}: expected a named preset JSON file"
                    ));
                };
                let path = preset_path(name)?;
                let count = load(&root, &path)?.len();
                presets.push(json!({"name": name, "rule_count": count}));
                let _ = writeln!(text, "- {name} ({count} rules)");
            }
        }
    }
    if presets.is_empty() {
        text.push_str("No personal presets saved.\n");
    }
    Ok(json!({"presets": presets, "text": text}))
}

fn inspect(name: &str) -> Result<Value, String> {
    let rules = get(name)?;
    let mut records = Vec::with_capacity(rules.len());
    let mut text = format!("Preset {name} ({} rules)\n", rules.len());
    for (rule, enabled) in rules.values() {
        let state = if *enabled { "enabled" } else { "disabled" };
        let _ = writeln!(
            text,
            "\n## {} ({state})\n{}\n{}",
            rule.metadata.name, rule.path, rule.source
        );
        let mut record = rule_record(rule, *enabled);
        record["markdown"] = json!(&rule.source);
        records.push(record);
    }
    Ok(json!({"name": name, "rules": records, "text": text}))
}

fn save_snapshot(root: &Path, name: &str) -> Result<Value, String> {
    let path = preset_path(name)?;
    let library = Library::load(root)?;
    if library.rules.is_empty() {
        return Err("there are no project rules to save".into());
    }
    let snapshot = Snapshot {
        schema: 1,
        rules: library
            .rules
            .values()
            .map(|rule| CapturedRule {
                markdown: rule.source.as_str(),
                enabled: library.enabled(rule),
            })
            .collect(),
    };
    let mut bytes = serde_json::to_vec_pretty(&snapshot).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > MAX_DOCUMENT {
        return Err("the rule snapshot exceeds the 1 MiB limit".into());
    }
    let config = config_home(true)?.ok_or("personal preset configuration directory disappeared")?;
    save(&config, &path, &bytes, false)?;
    let count = snapshot.rules.len();
    Ok(
        json!({"name": name, "rule_count": count, "text": format!("Saved preset {name} ({count} rules).\n")}),
    )
}

fn delete(name: &str, confirm: bool) -> Result<Value, String> {
    let relative = preset_path(name)?;
    if !confirm {
        return Err(format!(
            "confirm deletion with `biner rules preset delete {name} --confirm`"
        ));
    }
    let config = config_home(false)?.ok_or_else(|| format!("unknown preset: {name}"))?;
    let path = safe(&config, &relative)?;
    if !fs::symlink_metadata(&path)
        .map_err(|error| format!("{relative}: {error}"))?
        .is_file()
    {
        return Err(format!("{relative}: expected a regular preset file"));
    }
    fs::remove_file(&path).map_err(|error| format!("{relative}: {error}"))?;
    Ok(
        json!({"name": name, "text": format!("Deleted preset {name}. Project rules are unchanged.\n")}),
    )
}

fn apply(root: &Path, name: &str, prune: bool, approval: Option<&str>) -> Result<Value, String> {
    let snapshot = get(name)?;
    let mut library = Library::load(root)?;
    let mut diff = Vec::new();
    let mut changes = Vec::new();
    let mut removals = Vec::new();
    let mut text = format!("Preset {name} — change preview\n");
    let mut conflict = false;
    let mut switches = library.switches.disabled.clone();
    let mut final_rule_count = library.rules.len();
    let project_revision = library
        .rules
        .values()
        .map(|rule| {
            (
                &rule.path,
                crate::plan::hash(rule.source.as_bytes()),
                library.enabled(rule),
            )
        })
        .collect::<Vec<_>>();
    let snapshot_revision = snapshot
        .values()
        .map(|(rule, enabled)| {
            (
                &rule.path,
                crate::plan::hash(rule.source.as_bytes()),
                enabled,
            )
        })
        .collect::<Vec<_>>();
    let inputs = json!({
        "target": root.to_string_lossy(), "name": name, "prune": prune,
        "project": project_revision, "snapshot": snapshot_revision,
        "settings": library.settings_present, "disabled": library.switches.disabled,
    });
    let digest =
        crate::plan::hash(&serde_json::to_vec(&inputs).map_err(|error| error.to_string())?);
    for (id, (rule, enabled)) in snapshot {
        let previous = library.rules.remove(&id);
        let previous_enabled = previous.as_ref().map(|rule| library.enabled(rule));
        let source_changed = previous
            .as_ref()
            .is_none_or(|old| old.source != rule.source);
        let previous_path = previous.as_ref().map(|old| old.path.as_str());
        if !source_changed && previous_enabled == Some(enabled) {
            continue;
        }
        let operation = if previous.as_ref().is_some_and(|old| old.metadata.mandatory) {
            // A preset may not replace or weaken a mandatory project policy.
            conflict = true;
            "conflict"
        } else if previous.is_some() {
            "update"
        } else {
            final_rule_count += 1;
            "add"
        };
        let previous_source_hash = previous
            .as_ref()
            .map(|old| crate::plan::hash(old.source.as_bytes()));
        let _ = writeln!(
            text,
            "- {operation} {}{}{}",
            rule.path,
            if source_changed && previous.is_some() {
                " (Markdown or scope changed)"
            } else {
                ""
            },
            if operation == "conflict" {
                ": mandatory project rule differs; not replaceable"
            } else if previous_enabled == Some(enabled) {
                ""
            } else if enabled {
                " (enabled)"
            } else {
                " (disabled)"
            }
        );
        diff.push(json!({
            "operation": operation, "id": id, "before_path": previous_path, "after_path": rule.path,
            "before_enabled": previous_enabled, "after_enabled": enabled, "source_changed": source_changed,
            "before_scope": previous.as_ref().map(|old| &old.metadata), "after_scope": rule.metadata,
            "before_source_digest": previous_source_hash, "after_source_digest": crate::plan::hash(rule.source.as_bytes()),
            "reason": (operation == "conflict").then_some("mandatory project rule differs; not replaceable"),
        }));
        if operation == "conflict" {
            continue;
        }
        if source_changed {
            let same_path = previous_path == Some(rule.path.as_str());
            if let Some(old) = previous.filter(|_| !same_path) {
                removals.push(old.path);
            }
            changes.push((rule.path, rule.source.into_bytes(), same_path));
        }
        if enabled {
            switches.remove(&id);
        } else {
            switches.insert(id);
        }
    }
    if prune {
        for (id, rule) in &library.rules {
            if rule.metadata.mandatory {
                let _ = writeln!(text, "- keep {} (mandatory project rule)", rule.path);
                continue;
            }
            diff.push(json!({
                "operation": "remove", "id": id, "before_path": rule.path, "after_path": null,
                "before_enabled": library.enabled(rule), "after_enabled": null,
                "before_scope": rule.metadata, "after_scope": null,
                "before_source_digest": crate::plan::hash(rule.source.as_bytes()), "after_source_digest": null,
            }));
            final_rule_count -= 1;
            let _ = writeln!(text, "- remove {}", rule.path);
            switches.remove(id);
            removals.push(rule.path.clone());
        }
    }
    super::library::validate_rule_count(final_rule_count)?;
    if diff.is_empty() {
        text.push_str("No changes needed.\n");
    } else if conflict {
        text.push_str(
            "No changes may be applied until the mandatory policy conflict is resolved.\n",
        );
    }
    let applied = if let Some(approval) = approval {
        if approval != digest {
            return Err("preset diff has changed; preview again and approve the new digest".into());
        }
        if conflict {
            return Err(
                "preset conflicts with a mandatory project rule; no changes applied".into(),
            );
        }
        if switches != library.switches.disabled {
            library.switches.disabled = switches;
            changes.push((
                SETTINGS.into(),
                library.switches.encode()?,
                library.settings_present,
            ));
        }
        if !changes.is_empty() || !removals.is_empty() {
            transaction_with_removals(root, changes, removals)?;
        }
        text.push_str("Preset applied.\n");
        true
    } else {
        if !diff.is_empty() && !conflict {
            let prune_flag = if prune { " --prune" } else { "" };
            let _ = writeln!(
                text,
                "Apply with `biner rules preset apply {name}{prune_flag} --execute --approve {digest}`."
            );
        }
        false
    };
    Ok(
        json!({"name": name, "diff": diff, "digest": digest, "approval_digest": digest, "applied": applied, "conflict": conflict, "text": text}),
    )
}

pub(super) fn run(root: &Path, command: Command) -> Result<Value, String> {
    match command {
        Command::List => list(),
        Command::Inspect { name } => inspect(&name),
        Command::Save { name } => save_snapshot(root, &name),
        Command::Apply {
            name,
            prune,
            plan,
            execute,
            approve,
        } => apply(
            root,
            &name,
            prune,
            approve.as_deref().filter(|_| execute && !plan),
        ),
        Command::Delete { name, confirm } => delete(&name, confirm),
    }
}
