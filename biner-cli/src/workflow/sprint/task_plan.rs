use super::*;
use std::fmt::Write as _;

const MAX_DOCUMENT: usize = 1024 * 1024;

#[derive(clap::Args)]
pub(super) struct Add {
    #[arg(long)]
    title: String,
    /// Full Markdown brief. If omitted, use a generated brief.
    #[arg(long)]
    brief: Option<String>,
    #[arg(long, value_parser = TASKS.to_vec())]
    task_kind: Option<String>,
    /// Repeat once per acceptance criterion.
    #[arg(long)]
    acceptance: Vec<String>,
}

#[derive(clap::Args)]
pub(super) struct Edit {
    #[arg(long)]
    title: Option<String>,
    /// Replace the full Markdown brief. An empty value restores a generated brief.
    #[arg(long)]
    brief: Option<String>,
    #[arg(long, value_parser = TASKS.to_vec())]
    task_kind: Option<String>,
    /// Replace all acceptance criteria; repeat per criterion or supply an empty value to clear.
    #[arg(long)]
    acceptance: Vec<String>,
}

pub(super) enum Mutation {
    Add(Add),
    Edit(String, Edit),
    Delete(String),
    Move(String, usize),
    Replan(String, String, String),
}

impl Task {
    pub(super) fn new(number: usize, title: String, kind: Option<String>) -> Self {
        let mut slug = String::new();
        for part in title
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|s| !s.is_empty())
            .take(6)
        {
            if !slug.is_empty() {
                slug.push('-');
            }
            slug.push_str(&part[..part.len().min(64 - slug.len())]);
            if slug.len() == 64 {
                break;
            }
        }
        slug.make_ascii_lowercase();
        if slug.is_empty() {
            slug.push_str("brief");
        }
        Self {
            file: format!("tasks/{}-{slug}.md", task_id(number)),
            title,
            status: "todo".into(),
            kind,
            ..Self::default()
        }
    }
}

pub(super) fn index(s: &Sprint, id: &str) -> Result<usize, String> {
    s.tasks
        .iter()
        .position(|t| t.id() == id)
        .ok_or_else(|| format!("Unknown task {id}"))
}

pub(super) fn document(body: &str) -> bool {
    !body.trim().is_empty() && body.len() <= MAX_DOCUMENT
}

pub(super) fn generated_brief(title: &str, goal: Option<&str>) -> String {
    let scope = goal.map_or_else(String::new, |goal| format!("Goal: {goal}\n\n"));
    format!(
        "# {title}\n\n{scope}Limit work to this brief. Check the sprint's current task order, dependencies and any task acceptance criteria with `biner sprint show`. Verify the stated behavior and relevant regressions against SPEC.md; record the actual command, result and evidence.\n"
    )
}

fn acceptance(values: Vec<String>) -> Vec<String> {
    if matches!(values.as_slice(), [value] if value.is_empty()) {
        vec![]
    } else {
        values
    }
}

pub(super) fn sprint_state(s: &Sprint) -> Result<(String, Vec<u8>, bool), String> {
    s.validate()?;
    let state = s.state();
    if state.1.len() > MAX_DOCUMENT {
        return Err("Sprint state exceeds 1 MiB".into());
    }
    Ok(state)
}

pub(super) fn snapshot(s: &Sprint) -> Value {
    let mut snapshot = json!(s);
    for (task, data) in s
        .tasks
        .iter()
        .zip(snapshot["tasks"].as_array_mut().unwrap())
    {
        data["n"] = json!(task.id());
        if task.acceptance.is_empty() {
            data["acceptance"] = json!([]);
        }
    }
    snapshot
}

pub(super) fn include_details(
    root: &Path,
    s: &Sprint,
    result: &mut Value,
    spec: String,
) -> Result<(), String> {
    let mut output = format!(
        "{}\n{spec}\n## Current tasks",
        result["text"].as_str().unwrap()
    );
    let tasks = result["sprint"]["tasks"].as_array_mut().unwrap();
    for (task, data) in s.tasks.iter().zip(tasks) {
        let id = task.id();
        let path = s.path(&task.file);
        let body = if safe(root, &path)?.try_exists().map_err(io)? {
            Some(require(root, &path)?)
        } else {
            None
        };
        let kind = task.kind.as_deref().unwrap_or("logic");
        write!(
            output,
            "\n\n{id} · {} · {kind} · {}",
            task.title, task.status
        )
        .unwrap();
        if !task.depends_on.is_empty() {
            write!(output, " · requires {}", task.depends_on.join(", ")).unwrap();
        }
        write!(output, "\n{}", body.as_deref().unwrap_or("(missing brief)")).unwrap();
        if !task.acceptance.is_empty() {
            output.push_str("\nAcceptance:");
            for criterion in &task.acceptance {
                write!(output, "\n- {criterion}").unwrap();
            }
        }
        data["brief"] = body.map_or(Value::Null, Value::String);
    }
    result["spec"] = Value::String(spec);
    result["text"] = Value::String(output);
    Ok(())
}

fn unfinished(s: &Sprint, id: &str) -> Result<usize, String> {
    let i = index(s, id)?;
    if s.tasks[i].status == "verified" {
        return Err("Verified work is immutable; scope a new brief or sprint".into());
    }
    Ok(i)
}

fn last_id(s: &Sprint) -> usize {
    s.task_sequence.unwrap_or_else(|| {
        s.tasks
            .iter()
            .map(|task| task.id().parse().unwrap())
            .max()
            .unwrap()
    })
}

fn ensure_new_number(root: &Path, s: &Sprint, number: usize) -> Result<(), String> {
    let path = safe(root, &s.path("tasks"))?;
    match fs::read_dir(path) {
        Ok(entries) => {
            let id = task_id(number);
            for entry in entries {
                let entry = entry.map_err(io)?;
                if entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.split_once('-'))
                    .is_some_and(|(prefix, _)| prefix == id)
                {
                    return Err(format!(
                        "Task {id} collides with an existing brief; reconcile the stray file first"
                    ));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(e)),
    }
    Ok(())
}

fn update(
    root: &Path,
    s: &mut Sprint,
    id: &str,
    fields: Edit,
    replan: bool,
    changes: &mut Changes,
) -> Result<Option<String>, String> {
    let i = unfinished(s, id)?;
    if fields.title.is_none()
        && fields.brief.is_none()
        && fields.task_kind.is_none()
        && fields.acceptance.is_empty()
    {
        return Err("Supply at least one of --title, --brief, --task-kind or --acceptance".into());
    }
    let t = &s.tasks[i];
    let path = s.path(&t.file);
    let body = fields.brief.map(|body| {
        if body.is_empty() && !replan {
            generated_brief(fields.title.as_deref().unwrap_or(&t.title), None)
        } else {
            body
        }
    });
    let mut changed = false;
    if let Some(body) = body {
        if !document(&body) {
            return Err("Supply a nonempty brief up to 1 MiB".into());
        }
        if !safe(root, &path)?.try_exists().map_err(io)? || body != read(root, &path)? {
            changes.push((path, body.into_bytes(), true));
            changed = true;
        }
    }
    let t = &mut s.tasks[i];
    let old_title = fields.title.filter(|title| *title != t.title).map(|title| {
        changed = true;
        std::mem::replace(&mut t.title, title)
    });
    if let Some(kind) = fields
        .task_kind
        .filter(|kind| Some(kind) != t.kind.as_ref())
    {
        t.kind = Some(kind);
        changed = true;
    }
    if !fields.acceptance.is_empty() {
        let acceptance = acceptance(fields.acceptance);
        if acceptance != t.acceptance {
            t.acceptance = acceptance;
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    t.result = None;
    let verb = if replan { "Replanned" } else { "Edited" };
    Ok(Some(if let Some(old_title) = old_title {
        format!("{verb} {id}: {old_title} → {}", t.title)
    } else {
        format!("{verb} {id}: {}", t.title)
    }))
}

pub(super) fn apply(root: &Path, s: &mut Sprint, action: Mutation) -> Result<(), String> {
    if s.status == "completed" {
        return Err("Completed sprints are immutable; plan a new sprint with --after".into());
    }
    let mut changes = Vec::new();
    let mut removals = Vec::new();
    let entry = match action {
        Mutation::Add(fields) => {
            let number = last_id(s).checked_add(1).ok_or("Task IDs exhausted")?;
            ensure_new_number(root, s, number)?;
            let mut task = Task::new(
                number,
                fields.title,
                Some(
                    fields
                        .task_kind
                        .unwrap_or_else(|| s.default_task_kind().into()),
                ),
            );
            task.acceptance = acceptance(fields.acceptance);
            let body = fields
                .brief
                .filter(|body| !body.is_empty())
                .unwrap_or_else(|| generated_brief(&task.title, None));
            if !document(&body) {
                return Err("Supply a nonempty brief up to 1 MiB".into());
            }
            changes.push((s.path(&task.file), body.into_bytes(), false));
            let entry = format!("Added {}: {}", task.id(), task.title);
            s.task_sequence = Some(number);
            s.tasks.push(task);
            Some(entry)
        }
        Mutation::Edit(id, fields) => update(root, s, &id, fields, false, &mut changes)?,
        Mutation::Replan(id, title, brief) => update(
            root,
            s,
            &id,
            Edit {
                title: Some(title),
                brief: Some(brief),
                task_kind: None,
                acceptance: Vec::new(),
            },
            true,
            &mut changes,
        )?,
        Mutation::Delete(id) => {
            let i = unfinished(s, &id)?;
            if s.tasks.len() == 1 {
                return Err("A sprint must retain at least one task".into());
            }
            if let Some(dependent) = s.tasks.iter().find(|task| task.depends_on.contains(&id)) {
                return Err(format!(
                    "Task {} depends on {id}; remove dependent work first",
                    dependent.id()
                ));
            }
            s.task_sequence = Some(last_id(s));
            let task = s.tasks.remove(i);
            let from = s.path(&task.file);
            let body = read(root, &from)?;
            let archive = s.path(&format!("archive/{}", task.file));
            if safe(root, &archive)?.try_exists().map_err(io)? {
                return Err(format!("Archive already exists: {archive}"));
            }
            changes.push((archive.clone(), body.into_bytes(), false));
            removals.push(from);
            Some(format!(
                "Deleted {id}: {}; brief archived at {archive}",
                task.title
            ))
        }
        Mutation::Move(id, position) => {
            let from = unfinished(s, &id)?;
            let first = s.current();
            let to = position
                .checked_sub(1)
                .filter(|i| *i < s.tasks.len())
                .ok_or_else(|| format!("Use a position from 1 to {}", s.tasks.len()))?;
            if to < first {
                return Err("Unfinished briefs cannot move ahead of accepted work".into());
            }
            if from == to {
                return Ok(());
            }
            if to == first || from == first {
                let task = &mut s.tasks[first];
                if task.status == "doing" {
                    task.status = "todo".into();
                    task.result = None;
                }
            }
            if from < to {
                s.tasks[from..=to].rotate_left(1);
            } else {
                s.tasks[to..=from].rotate_right(1);
            }
            Some(format!(
                "Moved {id} from position {} to {position}",
                from + 1
            ))
        }
    };
    let Some(entry) = entry else { return Ok(()) };
    if s.status == "blocked" && s.blocker.is_none() {
        s.blocker = Some(
            s.history
                .last()
                .cloned()
                .unwrap_or_else(|| "Resolve blockers before resuming".into()),
        );
    }
    s.history.push(entry);
    if let Some(qa) = s.qa.take() {
        s.history.push(format!(
            "Invalidated sprint QA ({}; exit {}): {}",
            qa.evidence, qa.exit_code, qa.outcome
        ));
    }
    if matches!(
        s.phase.as_str(),
        "development" | "qa" | "review" | "release"
    ) {
        s.phase = if s.current() == s.tasks.len() {
            "qa"
        } else {
            "development"
        }
        .into();
    }
    changes.push(sprint_state(s)?);
    store::transaction_with_removals(root, changes, removals)
}
