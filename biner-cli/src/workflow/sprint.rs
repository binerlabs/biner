use super::*;
use std::collections::BTreeSet;
use store::{Changes, fingerprint, io};
mod commands;
pub(crate) use commands::{Args, TaskArgs, mapped, run, task};

const KINDS: &[&str] = &[
    "mvp",
    "feature",
    "bug-fix",
    "improvement",
    "redesign",
    "refactor",
    "custom",
];
const TASKS: &[&str] = &["ui", "logic", "export", "bug-fix"];
const SURFACES: &[&str] = &[
    "app-ui",
    "app-icon",
    "app-store-screenshots",
    "landing-page",
    "illustrations",
    "onboarding",
    "paywall",
];
const PHASES: &[&str] = &[
    "references",
    "design",
    "prototype",
    "audit",
    "development",
    "qa",
    "review",
    "release",
    "complete",
];
#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Task {
    file: String,
    title: String,
    status: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    evidence: Option<String>,
    #[serde(default)]
    result: Option<Proof>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    command: String,
    evidence: String,
    outcome: String,
    exit_code: i32,
    sha256: String,
    inputs: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sprint {
    schema: u8,
    id: String,
    platform: Platform,
    status: String,
    phase: String,
    tasks: Vec<Task>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    surfaces: Vec<String>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    qa: Option<Proof>,
    #[serde(default)]
    history: Vec<String>,
    #[serde(default)]
    outcome: Option<String>,
}
fn text(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)
}
fn task_id(index: usize) -> String {
    format!("{:02}", index + 1)
}
fn valid_list(list: &[String], check: impl Fn(&str) -> bool) -> bool {
    let mut seen = BTreeSet::new();
    list.iter().all(|s| check(s) && seen.insert(s))
}
fn require(root: &Path, path: &str) -> Result<String, String> {
    let s = read(root, path)?;
    if s.trim().is_empty() {
        return Err(format!("Restore nonempty {path}"));
    }
    Ok(s)
}
impl Sprint {
    fn path(&self, file: &str) -> String {
        format!("docs/sprints/{}/{file}", self.id)
    }
    fn state(&self) -> (String, Vec<u8>, bool) {
        (
            self.path("STATE.json"),
            serde_json::to_vec_pretty(self).unwrap(),
            true,
        )
    }
    fn current(&self) -> usize {
        self.tasks
            .iter()
            .position(|t| t.status != "verified")
            .unwrap_or(self.tasks.len())
    }
    fn kind(&self) -> &str {
        match self.phase.as_str() {
            "references" | "design" | "prototype" => "figma-design",
            "audit" => "figma-audit",
            "qa" | "review" => "qa",
            "release" => "release",
            "development" => self
                .tasks
                .get(self.current())
                .and_then(|t| t.kind.as_deref())
                .unwrap_or("logic"),
            _ => "planning",
        }
    }
    fn inputs(&self, root: &Path, index: Option<usize>) -> Result<String, String> {
        let spec = require(root, &self.path("SPEC.md"))?;
        let mut files = vec![spec];
        for (i, t) in self.tasks.iter().enumerate() {
            if index.is_none_or(|n| i == n) {
                files.push(require(root, &self.path(&t.file))?)
            }
        }
        crate::plan::digest(&(&self.id, self.platform, files)).map_err(|e| e.message)
    }
    fn validate(&self) -> Result<(), String> {
        if self.schema != 1
            || !valid_id(&self.id)
            || self.platform == Platform::Mixed
            || self.tasks.is_empty()
            || self.tasks.len() > 99
            || !matches!(
                self.status.as_str(),
                "planned" | "active" | "paused" | "blocked" | "completed"
            )
            || !PHASES.contains(&self.phase.as_str())
            || self
                .kind
                .as_ref()
                .is_some_and(|s| !KINDS.contains(&s.as_str()))
            || !valid_list(&self.surfaces, |s| SURFACES.contains(&s))
            || !valid_list(&self.capabilities, valid_id)
        {
            return Err(
                "Check schema 1, id, platform, status, phase, surfaces and 1–99 tasks".into(),
            );
        }
        let first = self.current();
        if (self.status == "completed") != (self.phase == "complete")
            || self.status == "completed" && !self.outcome.as_deref().is_some_and(text)
            || matches!(
                self.phase.as_str(),
                "qa" | "review" | "release" | "complete"
            ) && first != self.tasks.len()
            || matches!(
                self.phase.as_str(),
                "references" | "design" | "prototype" | "audit"
            ) && first != 0
            || self.status == "planned" && first != 0
        {
            return Err("Contradictory phase, outcome or verification order".into());
        }
        for (i, t) in self.tasks.iter().enumerate() {
            let id = task_id(i);
            let slug = t
                .file
                .strip_prefix(&format!("tasks/{id}-"))
                .and_then(|v| v.strip_suffix(".md"));
            if !slug.is_some_and(valid_id)
                || !text(&t.title)
                || !valid_list(&t.depends_on, |d| (0..i).any(|n| task_id(n) == d))
                || t.kind.as_deref().is_some_and(|k| !TASKS.contains(&k))
            {
                return Err(format!(
                    "Check tasks/{id}-short-name.md, title, kind and earlier dependencies"
                ));
            }
            match t.status.as_str() {
                "verified"
                    if i < first
                        && t.evidence.as_deref().is_some_and(text)
                        && t.result.as_ref().is_none_or(|r| r.exit_code == 0) => {}
                "doing"
                    if i == first
                        && self.phase == "development"
                        && self.status != "planned"
                        && t.evidence.is_none() => {}
                "todo" if t.result.is_none() && t.evidence.is_none() => {}
                _ => {
                    return Err(format!(
                        "Check task {id} status, verification order and evidence"
                    ));
                }
            }
        }
        Ok(())
    }
    fn proof(&self, root: &Path, p: &Proof, index: Option<usize>) -> Result<(), String> {
        if !text(&p.command)
            || !text(&p.outcome)
            || p.exit_code != 0
            || fingerprint(root, &p.evidence)?.as_ref() != Some(&p.sha256)
            || p.inputs != self.inputs(root, index)?
        {
            return Err(format!(
                "Missing, failed or stale evidence: {}; rerun verification",
                p.evidence
            ));
        }
        Ok(())
    }
    fn gaps(&self, root: &Path) -> Result<Vec<String>, String> {
        require(root, &self.path("SPEC.md"))?;
        let mut gaps = vec![];
        for (i, t) in self.tasks.iter().enumerate() {
            require(root, &self.path(&t.file))?;
            if t.status == "verified" {
                match &t.result {
                    Some(p) => self.proof(root, p, Some(i))?,
                    None => gaps.push(format!(
                        "Task {}: legacy narrative only; attach command evidence with task verify --id {}",
                        task_id(i), task_id(i)
                    )),
                }
            }
        }
        Ok(gaps)
    }
    fn context(&self, root: &Path, c: &mut Value) -> Result<(), String> {
        let index = self.current();
        let id = &self.id;
        let phase = &self.phase;
        c["sprint_id"] = json!(id);
        c["platform"] = json!(self.platform);
        c["project_state"] = json!(self.status);
        c["phase"] = json!(phase);
        c["task_kind"] = json!(self.kind());
        c["surfaces"] = json!(self.surfaces);
        c["capabilities"] = json!(self.capabilities);
        c["progress"] = json!({"verified":index,"total":self.tasks.len()});
        let gaps = self.gaps(root)?;
        c["evidence_gaps"] = json!(gaps);
        if let Some(t) = self.tasks.get(index) {
            c["task_id"] = json!(task_id(index));
            c["task_title"] = json!(t.title);
            c["task_status"] = json!(t.status)
        }
        let mut files = vec![];
        if safe(root, "AGENTS.md")?.exists() {
            require(root, "AGENTS.md")?;
            files.push("AGENTS.md".into())
        }
        files.push(self.path("SPEC.md"));
        if let Some(t) = self.tasks.get(index) {
            files.push(self.path(&t.file))
        }
        let mut blocker = None;
        if !self.surfaces.is_empty()
            && matches!(
                self.kind(),
                "figma-design" | "figma-audit" | "ui" | "qa" | "release"
            )
        {
            match refs::pinned(root, &self.surfaces) {
                Ok(pins) => {
                    if let Some(list) = pins.as_array().filter(|a| !a.is_empty()) {
                        files.push("docs/design/REFERENCES.json".into());
                        for pin in list {
                            if let Some(path) = pin["path"].as_str() {
                                files.push(path.into())
                            }
                        }
                    }
                }
                Err(e) => blocker = Some(e),
            }
            for doc in [
                "docs/design/DESIGN_DIRECTION.md",
                "docs/design/DESIGN_SYSTEM.md",
                "docs/design/HANDOFF.json",
            ] {
                if safe(root, doc)?.is_file() {
                    files.push(doc.into())
                }
            }
        }
        if !self.surfaces.is_empty()
            && matches!(phase.as_str(), "development" | "qa" | "review" | "release")
            && let Err(e) = design::approved(root, c)
        {
            blocker = Some(e)
        }
        if matches!(phase.as_str(), "review" | "release") {
            if let Err(e) = self
                .qa
                .as_ref()
                .ok_or_else(|| "Record QA evidence".to_owned())
                .and_then(|p| self.proof(root, p, None))
            {
                blocker = Some(e)
            }
            if phase == "release"
                && let Err(e) = quality::approved(root, c)
            {
                blocker = Some(e)
            }
        }
        let (action, cmd) = match self.status.as_str() {
            "planned" => ("start planned sprint", format!("biner sprint start {id}")),
            "paused" => ("resume paused sprint", format!("biner sprint resume {id}")),
            "blocked" => {
                blocker = Some(
                    self.history
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "Resolve blockers before resuming".into()),
                );
                ("resolve blocker", "biner sprint resume --help".into())
            }
            _ => match phase.as_str() {
                "references" => ("select references", "biner refs list".into()),
                "design" | "prototype" | "audit" => {
                    ("review design handoff", "biner design brief".into())
                }
                "development" => {
                    let task = &self.tasks[index];
                    if task.status == "todo" {
                        ("begin brief", "biner task start".into())
                    } else if task
                        .result
                        .as_ref()
                        .is_some_and(|p| self.proof(root, p, Some(index)).is_ok())
                    {
                        ("accept evidence", "biner task accept".into())
                    } else {
                        ("implement current brief", "biner task show".into())
                    }
                }
                "qa" => (
                    "verify runtime and regression checks",
                    "biner sprint advance --help".into(),
                ),
                "review" => (
                    "review evidence or close without publishing",
                    if self.surfaces.is_empty() {
                        "biner sprint show".into()
                    } else {
                        "biner quality preflight".into()
                    },
                ),
                "release" => (
                    "review release plan or hold",
                    if self.platform == Platform::Web {
                        "biner web deploy --plan".into()
                    } else {
                        "biner ship --help".into()
                    },
                ),
                _ => ("inspect history", format!("biner sprint show {id}")),
            },
        };
        c["required_files"] = json!(files);
        c["action"] = json!(action);
        c["invocation"] = json!(cmd);
        c["prerequisites"] = json!(match phase.as_str() {
            "development" => vec![
                "Read project instructions, current spec, brief and matching rules",
                "Record command, exit status, outcome and evidence before accepting"
            ],
            "qa" => vec!["Verify all briefs and collect passing regression evidence"],
            "release" => vec![
                "Fresh QA and scoped reviews",
                "Separate delivery plan, approval and read-back"
            ],
            _ => vec!["Inspect scope and existing decisions before advancing"],
        });
        if let Some(e) = blocker {
            c["blocked"] = json!(true);
            c["blockers"] = json!([e]);
            if self.status != "blocked" {
                c["action"] = json!("resolve evidence gap");
                c["invocation"] = json!("biner sprint show")
            }
        } else {
            c["can_resume"] = json!(matches!(self.status.as_str(), "active" | "paused"));
            c["implementation_authorized"] =
                json!(self.status == "active" && action == "implement current brief")
        }
        Ok(())
    }
}
fn load(root: &Path, platform: Platform) -> Result<Vec<Sprint>, String> {
    let dir = safe(root, "docs/sprints")?;
    let mut items = vec![];
    if !dir.exists() {
        return Ok(items);
    }
    for entry in fs::read_dir(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if id.starts_with('.') || entry.file_type().map_err(io)?.is_file() && id.ends_with(".md") {
            continue;
        }
        if !valid_id(&id) {
            return Err(format!("Invalid sprint directory docs/sprints/{id}"));
        }
        let file = format!("docs/sprints/{id}/STATE.json");
        let mut s: Sprint = serde_json::from_str(&read(root, &file)?)
            .map_err(|e| format!("Repair {file} at line {}, column {}", e.line(), e.column()))?;
        if id != s.id || platform != Platform::Mixed && platform != s.platform {
            return Err(format!("Reconcile id and platform in {file}"));
        }
        s.validate().map_err(|e| format!("{file}: {e}"))?;
        if s.phase == "development" && s.current() == s.tasks.len() {
            s.phase = "qa".into()
        }
        items.push(s)
    }
    items.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(items)
}
pub(super) fn context(root: &Path, platform: Platform, c: &mut Value) -> Result<(), String> {
    let items = load(root, platform)?;
    c["task_kind"] = json!("planning");
    for status in ["active", "paused", "blocked", "planned"] {
        let selected: Vec<_> = items.iter().filter(|s| s.status == status).collect();
        match selected.as_slice() {
            [] => continue,
            [s] => return s.context(root, c),
            _ => {
                let ids = selected
                    .iter()
                    .map(|s| s.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let hint = match status {
                    "active" => "sprint resume ID --resolve",
                    "paused" => "sprint resume ID",
                    "planned" => "sprint start ID",
                    _ => "sprint show ID",
                };
                c["project_state"] = json!(if status == "planned" {
                    "planned"
                } else {
                    "conflict"
                });
                c["blocked"] = json!(status != "planned");
                c["action"] = json!("select sprint");
                c["blockers"] = json!([format!(
                    "Multiple {status} sprints: {ids}. Choose with biner {hint}"
                )]);
                c["invocation"] = json!("biner sprint list");
                return Ok(());
            }
        }
    }
    if !items.is_empty() {
        c["project_state"] = json!("completed");
        c["action"] = json!("inspect history or plan sprint");
        c["invocation"] = json!("biner sprint list")
    }
    Ok(())
}
