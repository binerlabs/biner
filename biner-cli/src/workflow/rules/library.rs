use super::{Path, fs, read, safe, valid_id};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::{io::Read, os::unix::fs::OpenOptionsExt};

pub(super) const DIRECTORY: &str = "docs/rules";
pub(super) const SETTINGS: &str = "docs/rules/SETTINGS.json";
pub(super) const MAX_DOCUMENT: usize = 1024 * 1024;
const MAX_RULES: usize = 256;

pub(super) fn validate_rule_count(count: usize) -> Result<(), String> {
    if count > MAX_RULES {
        return Err(format!(
            "{DIRECTORY}: at most {MAX_RULES} rules are supported"
        ));
    }
    Ok(())
}

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize, clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Task {
    All,
    Discovery,
    Setup,
    Planning,
    FigmaDesign,
    FigmaAudit,
    Ui,
    Logic,
    Export,
    BugFix,
    Qa,
    Release,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Platform {
    All,
    Web,
    Ios,
    Mixed,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Metadata {
    pub id: String,
    pub name: String,
    pub category: String,
    pub task_kinds: Vec<Task>,
    pub platform: Platform,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mandatory: bool,
}

impl Metadata {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.id) || !valid_id(&self.category) {
            return Err("rule ID and category must be valid Biner IDs".into());
        }
        if self.name.trim().is_empty()
            || self.name.chars().any(char::is_control)
            || self.name.len() > 160
        {
            return Err("rule name must be nonempty, single-line, and at most 160 bytes".into());
        }
        let unique: BTreeSet<_> = self.task_kinds.iter().collect();
        if unique.is_empty()
            || unique.len() != self.task_kinds.len()
            || (unique.contains(&Task::All) && unique.len() != 1)
        {
            return Err("task_kinds must contain distinct task kinds, or just [all]".into());
        }
        validate_capabilities(&self.capabilities)
    }

    pub fn path(&self) -> String {
        format!("{DIRECTORY}/{}/{}.md", self.category, self.id)
    }

    pub fn matches_task(&self, task: Option<Task>) -> bool {
        self.task_kinds.contains(&Task::All)
            || task.is_some_and(|task| self.task_kinds.contains(&task))
    }

    pub fn matches_platform(&self, platform: Option<Platform>) -> bool {
        self.platform == Platform::All || Some(self.platform) == platform
    }
}

pub(super) fn validate_capabilities(capabilities: &[String]) -> Result<(), String> {
    let mut unique = BTreeSet::new();
    if capabilities
        .iter()
        .any(|id| !valid_id(id) || !unique.insert(id))
    {
        return Err("capabilities must contain distinct valid Biner IDs".into());
    }
    Ok(())
}

pub(super) struct Rule {
    pub metadata: Metadata,
    pub path: String,
    pub source: String,
    body_start: usize,
}

impl Rule {
    pub fn parse(source: String) -> Result<Self, String> {
        if source.len() > MAX_DOCUMENT {
            return Err("rule exceeds the 1 MiB limit".into());
        }
        let mut lines = source.split_inclusive('\n');
        let Some(open) = lines
            .next()
            .filter(|line| line.trim_end_matches(['\r', '\n']) == "---")
        else {
            return Err("expected YAML frontmatter delimited by ---".into());
        };
        let mut offset = open.len();
        let mut boundary = None;
        for line in lines {
            if line.trim_end_matches(['\r', '\n']) == "---" {
                boundary = Some((offset, offset + line.len()));
                break;
            }
            offset += line.len();
        }
        let (end, body_start) = boundary.ok_or("YAML frontmatter is not closed with ---")?;
        let metadata: Metadata = serde_yaml_ng::from_str(&source[open.len()..end])
            .map_err(|error| format!("invalid YAML frontmatter: {error}"))?;
        metadata.validate()?;
        if source[body_start..].trim().is_empty() {
            return Err("Markdown body must not be empty".into());
        }
        Ok(Self {
            path: metadata.path(),
            metadata,
            source,
            body_start,
        })
    }

    pub fn body(&self) -> &str {
        &self.source[self.body_start..]
    }

    pub fn create(metadata: &Metadata, body: &str) -> Result<Self, String> {
        let yaml = serde_yaml_ng::to_string(metadata).map_err(|error| error.to_string())?;
        Self::parse(format!("---\n{yaml}---\n{body}"))
    }
}

#[derive(Default)]
pub(super) struct Library {
    pub rules: BTreeMap<String, Rule>,
    pub switches: Switches,
    pub settings_present: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Switches {
    schema: u32,
    pub disabled: BTreeSet<String>,
}

impl Default for Switches {
    fn default() -> Self {
        Self {
            schema: 1,
            disabled: BTreeSet::new(),
        }
    }
}

impl Switches {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let mut bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

impl Library {
    pub fn get(&self, id: &str) -> Result<&Rule, String> {
        self.rules
            .get(id)
            .ok_or_else(|| format!("unknown rule: {id}"))
    }

    pub fn enabled(&self, rule: &Rule) -> bool {
        rule.metadata.mandatory || !self.switches.disabled.contains(&rule.metadata.id)
    }

    pub fn load(root: &Path) -> Result<Self, String> {
        let dir = safe(root, DIRECTORY)?;
        match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(format!("{DIRECTORY} must be a directory")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(format!("{DIRECTORY}: {error}")),
        }
        let mut library = Self::default();
        for (category, ty) in entries(&dir, DIRECTORY)? {
            if category == "SETTINGS.json" && ty.is_file() {
                let source = read(root, SETTINGS)?;
                library.switches = serde_json::from_str(&source)
                    .map_err(|error| format!("{SETTINGS}: {error}"))?;
                library.settings_present = true;
                if library.switches.schema != 1 {
                    return Err(format!(
                        "{SETTINGS}: unsupported schema {}",
                        library.switches.schema
                    ));
                }
                if library.switches.disabled.iter().any(|id| !valid_id(id)) {
                    return Err(format!("{SETTINGS}: invalid disabled rule ID"));
                }
                continue;
            }
            let location = format!("{DIRECTORY}/{category}");
            if !ty.is_dir() || !valid_id(&category) {
                return Err(format!(
                    "{location}: expected a rule category directory or {SETTINGS}"
                ));
            }
            for (file, ty) in entries(&dir.join(&category), &location)? {
                let path = format!("{location}/{file}");
                if !ty.is_file() || !file.strip_suffix(".md").is_some_and(valid_id) {
                    return Err(format!("{path}: expected a regular <rule-id>.md file"));
                }
                validate_rule_count(library.rules.len() + 1)?;
                let rule =
                    Rule::parse(read(root, &path)?).map_err(|error| format!("{path}: {error}"))?;
                if rule.path != path {
                    return Err(format!("{path}: frontmatter expects {}", rule.path));
                }
                let id = rule.metadata.id.clone();
                if let Some(previous) = library.rules.get(&id) {
                    return Err(format!(
                        "duplicate rule ID {id}: {} and {path}",
                        previous.path
                    ));
                }
                library.rules.insert(id, rule);
            }
        }
        for id in &library.switches.disabled {
            let rule = library.rules.get(id)
                .ok_or_else(|| format!("{SETTINGS}: disabled rule {id} is missing; restore its file or remove its switch"))?;
            if rule.metadata.mandatory {
                return Err(format!(
                    "{SETTINGS}: mandatory rule {id} cannot be disabled"
                ));
            }
        }
        Ok(library)
    }
}

pub(super) fn entries(dir: &Path, label: &str) -> Result<Vec<(String, fs::FileType)>, String> {
    let iter = fs::read_dir(dir).map_err(|error| format!("{label}: {error}"))?;
    let mut entries = Vec::new();
    for entry in iter {
        let entry = entry.map_err(|error| format!("{label}: {error}"))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("{label}: non-UTF-8 filename"))?;
        let ty = entry
            .file_type()
            .map_err(|error| format!("{label}/{name}: {error}"))?;
        entries.push((name, ty));
    }
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

pub(super) fn read_external(path: &Path) -> Result<String, String> {
    let label = path.display();
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("{label}: {error}"))?;
    let meta = file
        .metadata()
        .map_err(|error| format!("{label}: {error}"))?;
    if !meta.is_file() || meta.len() > MAX_DOCUMENT as u64 {
        return Err(format!(
            "{label}: expected a regular Markdown file no larger than 1 MiB"
        ));
    }
    let mut source = String::new();
    file.take((MAX_DOCUMENT + 1) as u64)
        .read_to_string(&mut source)
        .map_err(|error| format!("{label}: {error}"))?;
    if source.len() > MAX_DOCUMENT {
        return Err(format!("{label}: file exceeds the 1 MiB limit"));
    }
    Ok(source)
}
