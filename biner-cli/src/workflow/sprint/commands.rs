use super::*;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    action: Action,
}
#[derive(clap::Args)]
struct New {
    id: String,
    #[arg(long)]
    goal: String,
    /// Link this iteration's spec to a completed sprint without copying work or evidence.
    #[arg(long, value_name = "SPRINT_ID")]
    after: Option<String>,
    /// Repeat in delivery order, once per brief.
    #[arg(long, required = true)]
    task: Vec<String>,
    #[arg(long,default_value="feature",value_parser=KINDS.to_vec())]
    kind: String,
    /// Scope in delivery order: ui, logic, export or bug-fix. One applies to all; empty uses the sprint default.
    #[arg(long, value_name = "KIND")]
    task_kind: Vec<String>,
    /// Supply full Markdown for one task, e.g. --task-brief '02=Verify export bounds'.
    #[arg(long, value_name = "TASK=MARKDOWN")]
    task_brief: Vec<String>,
    /// Attach a criterion to a task. Repeat for more criteria.
    #[arg(long, value_name = "TASK=CRITERION")]
    task_acceptance: Vec<String>,
    #[arg(long, value_enum)]
    platform: Option<Platform>,
    /// Visual work starts with references, not coding.
    #[arg(long,value_parser=SURFACES.to_vec())]
    surface: Vec<String>,
    #[arg(long)]
    capability: Vec<String>,
    /// Record an explicit prerequisite, e.g. 03:01.
    #[arg(long, value_name = "TASK:EARLIER_TASK")]
    depends: Vec<String>,
    #[arg(long)]
    exclude: Vec<String>,
    #[arg(long)]
    acceptance: Vec<String>,
}
#[derive(clap::Subcommand)]
enum Action {
    /// Create a planned increment. Does not make it active.
    New(Box<New>),
    List,
    Show {
        id: Option<String>,
    },
    Start {
        id: Option<String>,
    },
    #[command(visible_alias = "hold")]
    Pause {
        id: Option<String>,
    },
    Block {
        id: Option<String>,
        #[arg(long)]
        reason: String,
    },
    /// Resume a paused sprint or explicitly choose between conflicting active sprints.
    Resume {
        id: Option<String>,
        #[arg(long)]
        resolve: bool,
        #[arg(long)]
        resolved: Option<String>,
    },
    /// Append a new brief without resetting accepted tasks.
    AddTask {
        id: String,
        #[command(flatten)]
        fields: task_plan::Add,
    },
    /// Update an unfinished task and invalidate its recorded check.
    EditTask {
        id: String,
        #[arg(long, value_name = "NN")]
        task: String,
        #[command(flatten)]
        fields: task_plan::Edit,
    },
    /// Remove an unfinished task and archive its brief.
    DeleteTask {
        id: String,
        #[arg(long, value_name = "NN")]
        task: String,
    },
    /// Move an unfinished task to a one-based delivery position.
    MoveTask {
        id: String,
        #[arg(long, value_name = "NN")]
        task: String,
        #[arg(long, value_name = "POSITION")]
        to: usize,
    },
    /// Edit an unfinished brief without resetting unrelated completed tasks.
    Replan {
        id: Option<String>,
        #[arg(long)]
        task: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        brief: String,
    },
    /// Return from review or release to QA without resetting accepted briefs.
    ReopenQa {
        id: Option<String>,
        #[arg(long)]
        reason: String,
    },
    /// Choose the visual scope before design or development starts.
    Surfaces {
        id: Option<String>,
        #[arg(long, value_parser=SURFACES.to_vec(), required_unless_present="none", conflicts_with="none")]
        surface: Vec<String>,
        /// No design work in this sprint. Start directly with development.
        #[arg(long)]
        none: bool,
    },
    /// Record a phase decision. QA also requires command, exit status and evidence.
    Advance {
        id: Option<String>,
        /// Leave the references phase using pinned images (default), a new direction or an existing file.
        #[arg(long, value_parser=["references","scratch","existing"])]
        design_source: Option<String>,
        /// Existing HTTPS Figma design file URL, only for --design-source existing.
        #[arg(long, requires = "design_source")]
        figma: Option<String>,
        #[command(flatten)]
        record: Record,
    },
    /// Close with an outcome after QA. Never executes delivery.
    Complete {
        id: Option<String>,
        #[arg(long)]
        outcome: String,
    },
}
#[derive(clap::Args)]
pub(crate) struct TaskArgs {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    action: TaskAction,
}
#[derive(clap::Subcommand)]
enum TaskAction {
    Show,
    Start,
    /// Record a completed check. No shell command is evaluated.
    Verify {
        #[arg(long)]
        id: Option<String>,
        #[command(flatten)]
        record: Record,
    },
    /// Accept the current successful, still matching check. Stops before the next brief.
    Accept,
}
#[derive(clap::Args)]
struct Record {
    #[arg(long)]
    command: Option<String>,
    /// Existing project-relative evidence file, not the brief or sprint state.
    #[arg(long)]
    evidence: Option<String>,
    #[arg(long)]
    outcome: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    exit_code: Option<i32>,
}
impl Record {
    fn proof(self, root: &Path, s: &Sprint, index: Option<usize>) -> Result<Proof, String> {
        let (Some(command), Some(evidence), Some(outcome), Some(exit_code)) =
            (self.command, self.evidence, self.outcome, self.exit_code)
        else {
            return Err("Supply --command, --evidence, --outcome and --exit-code".into());
        };
        if !text(&command)
            || !text(&outcome)
            || evidence.starts_with("docs/sprints/")
            || evidence.starts_with(".biner-")
        {
            return Err("Record a nonempty check and outcome with separate evidence outside sprint documents".into());
        }
        let sha256 = fingerprint(root, &evidence)?
            .filter(|sha| *sha != crate::plan::hash(&[]))
            .ok_or_else(|| format!("Missing or empty evidence file: {evidence}"))?;
        Ok(Proof {
            command,
            evidence,
            outcome,
            exit_code,
            sha256,
            inputs: s.inputs(root, index)?,
        })
    }
}
fn planned(id: &str, platform: Platform) -> Sprint {
    Sprint {
        schema: 1,
        id: id.into(),
        platform,
        phase: "development".into(),
        status: "planned".into(),
        tasks: vec![],
        surfaces: vec![],
        design_source: None,
        existing_design: None,
        task_sequence: None,
        blocker: None,
        capabilities: vec![],
        kind: None,
        qa: None,
        history: vec![],
        outcome: None,
    }
}
fn creation(s: &Sprint, spec: String, briefs: Vec<String>) -> Result<Changes, String> {
    if !task_plan::document(&spec) || briefs.iter().any(|body| !task_plan::document(body)) {
        return Err("Supply nonempty specs and briefs up to 1 MiB each".into());
    }
    let mut out = vec![(s.path("SPEC.md"), spec.into_bytes(), false)];
    for (task, body) in s.tasks.iter().zip(briefs) {
        out.push((s.path(&task.file), body.into_bytes(), false))
    }
    let (path, b, _) = task_plan::sprint_state(s)?;
    out.push((path, b, false));
    Ok(out)
}
pub(crate) fn mapped(
    id: &str,
    platform: Platform,
    spec: String,
    briefs: Vec<(String, String)>,
) -> Result<Changes, String> {
    let mut s = planned(id, platform);
    let mut bodies = vec![];
    for (i, (title, body)) in briefs.into_iter().enumerate() {
        s.tasks.push(Task::new(i + 1, title, None));
        bodies.push(body)
    }
    creation(&s, spec, bodies)
}
fn new(root: &Path, platform: Platform, n: New) -> Result<Value, String> {
    let target = n.platform.unwrap_or(platform);
    if target == Platform::Mixed || platform != Platform::Mixed && platform != target {
        return Err("Choose one configured --platform web or ios".into());
    }
    if !text(&n.goal)
        || n.task_kind.len() > 1 && n.task_kind.len() != n.task.len()
        || n.task_kind
            .iter()
            .any(|kind| !kind.is_empty() && !TASKS.contains(&kind.as_str()))
        || !valid_id(&n.id)
    {
        return Err("Provide a valid ID, goal and one task kind or one per brief (ui, logic, export, bug-fix or empty for the default)".into());
    }
    if safe(root, &format!("docs/sprints/{}", n.id))?.exists() {
        return Err("Sprint directory already exists; inspect it or choose another ID".into());
    }
    let mut s = planned(&n.id, target);
    s.kind = Some(n.kind.clone());
    s.surfaces = n.surface;
    s.capabilities = n.capability;
    if !s.surfaces.is_empty() {
        s.phase = "references".into()
    }
    let default = s.default_task_kind().to_owned();
    for (i, title) in n.task.into_iter().enumerate() {
        let kind = n
            .task_kind
            .get(i)
            .or(n.task_kind.first())
            .filter(|k| !k.is_empty());
        s.tasks.push(Task::new(
            i + 1,
            title,
            Some(kind.unwrap_or(&default).clone()),
        ));
    }
    for edge in n.depends {
        let (to, from) = edge.split_once(':').ok_or("Use --depends 02:01")?;
        let i = task_plan::index(&s, to)?;
        s.tasks[i].depends_on.push(from.into());
    }
    for criterion in n.task_acceptance {
        let (id, criterion) = criterion
            .split_once('=')
            .ok_or("Use --task-acceptance 02=CRITERION")?;
        let i = task_plan::index(&s, id)?;
        s.tasks[i].acceptance.push(criterion.into());
    }
    let mut overrides = vec![None; s.tasks.len()];
    for body in n.task_brief {
        let (id, body) = body.split_once('=').ok_or("Use --task-brief 02=MARKDOWN")?;
        let i = task_plan::index(&s, id)?;
        if overrides[i].is_some() {
            return Err(format!("Supply only one --task-brief for task {id}"));
        }
        overrides[i] = Some(body.to_owned());
    }
    let mut spec = format!("# {} · {}\n\n", s.id, n.kind);
    if let Some(id) = n.after {
        spec.push_str(&format!("Iteration of [{id}](../{id}/SPEC.md)\n\n"));
    }
    spec.push_str(&format!(
        "## Goal\n{}\n\n## Exclusions\nOnly the listed briefs are in scope.\n",
        n.goal
    ));
    for exclusion in n.exclude {
        spec.push_str(&format!("- {exclusion}\n"))
    }
    spec.push_str("\n## Delivery order and dependencies\nSee `biner sprint show` or [STATE.json](STATE.json) for the current task order, dependencies and task-level acceptance criteria.\n");
    let bodies = s
        .tasks
        .iter()
        .zip(overrides)
        .map(|(task, body)| {
            body.unwrap_or_else(|| task_plan::generated_brief(&task.title, Some(&n.goal)))
        })
        .collect();
    spec.push_str("\n## Acceptance\nDemonstrate each listed behavior, record passing checks and review regression evidence.\n");
    for criterion in n.acceptance {
        spec.push_str(&format!("- {criterion}\n"))
    }
    transaction(root, creation(&s, spec, bodies)?)?;
    Ok(summary(&s))
}
fn summary_text(s: &Sprint) -> String {
    format!(
        "{} · {} · {} · {}/{} verified",
        s.id,
        s.status,
        s.phase,
        s.current(),
        s.tasks.len()
    )
}
fn summary(s: &Sprint) -> Value {
    json!({"sprint":task_plan::snapshot(s),"text":summary_text(s)})
}
fn platform(root: &Path) -> Result<Platform, String> {
    project(root)?
        .map(|p| p.platform)
        .ok_or_else(|| "Initialize or explicitly adopt this project first".into())
}
fn choose(items: &[Sprint], id: Option<&str>, states: &[&str]) -> Result<usize, String> {
    let mut found = items.iter().enumerate().filter(|(_, s)| {
        id.is_none_or(|id| s.id == id) && (states.is_empty() || states.contains(&s.status.as_str()))
    });
    let (i, _) = found
        .next()
        .ok_or("No eligible sprint; check sprint list and the requested transition")?;
    if found.next().is_some() {
        return Err(
            "Multiple eligible sprints; select an ID or resolve the active conflict".into(),
        );
    }
    Ok(i)
}
fn write_state(root: &Path, s: &Sprint) -> Result<(), String> {
    let (path, b, _) = task_plan::sprint_state(s)?;
    save(root, &path, &b, true)
}
pub(crate) fn run(root: &Path, args: Args) -> Result<Value, String> {
    let platform = platform(root)?;
    let mut items = load(root, platform)?;
    let a = args.action;
    let active = items.iter().filter(|s| s.status == "active").count();
    let i = match &a {
        Action::New(_) => {
            let Action::New(n) = a else { unreachable!() };
            if let Some(id) = n.after.as_deref() {
                choose(&items, Some(id), &["completed"])
                    .map_err(|_| "Choose a completed sprint from sprint list for --after")?;
                require(root, &format!("docs/sprints/{id}/SPEC.md"))?;
            }
            return new(root, platform, *n);
        }
        Action::List => {
            return Ok(
                json!({"sprints":items.iter().map(task_plan::snapshot).collect::<Vec<_>>(),"text":items.iter().map(summary_text).collect::<Vec<_>>().join("\n")}),
            );
        }
        Action::Show { id } => {
            let i = choose(
                &items,
                id.as_deref(),
                if id.is_none() && active > 0 {
                    &["active"]
                } else {
                    &[]
                },
            )?;
            let s = &items[i];
            let mut result = summary(s);
            let spec = require(root, &s.path("SPEC.md"))?;
            task_plan::include_details(root, s, &mut result, spec)?;
            return Ok(result);
        }
        Action::Start { id } => {
            if active > 0 {
                return Err("Pause the current sprint first".into());
            }
            choose(&items, id.as_deref(), &["planned"])?
        }
        Action::Resume {
            id,
            resolve,
            resolved,
        } => {
            if *resolve {
                if active < 2 || id.is_none() {
                    return Err("Use resume ID --resolve only for multiple active sprints".into());
                }
                let i = choose(&items, id.as_deref(), &["active"])?;
                items[i].gaps(root)?;
                let mut changes = vec![];
                for (j, s) in items.iter_mut().enumerate() {
                    if j != i && s.status == "active" {
                        s.status = "paused".into();
                        changes.push(s.state())
                    }
                }
                transaction(root, changes)?;
                return Ok(summary(&items[i]));
            }
            if active > 0 {
                return Err("Pause the current sprint or choose resume ID --resolve for competing active sprints".into());
            }
            choose(
                &items,
                id.as_deref(),
                if resolved.is_some() {
                    &["blocked"]
                } else {
                    &["paused"]
                },
            )?
        }
        Action::AddTask { id, .. }
        | Action::EditTask { id, .. }
        | Action::DeleteTask { id, .. }
        | Action::MoveTask { id, .. } => choose(&items, Some(id), &[])?,
        Action::Replan { id, .. } => choose(
            &items,
            id.as_deref(),
            if id.is_none() {
                &["planned", "paused", "active"]
            } else {
                &[]
            },
        )?,
        Action::Pause { id }
        | Action::Block { id, .. }
        | Action::ReopenQa { id, .. }
        | Action::Surfaces { id, .. }
        | Action::Advance { id, .. }
        | Action::Complete { id, .. } => {
            if active > 1 {
                return Err("Choose sprint resume ID --resolve first".into());
            }
            choose(&items, id.as_deref(), &["active"])?
        }
    };
    let s = &mut items[i];
    let mut failed = false;
    match a {
        Action::Start { .. } | Action::Resume { resolved: None, .. } => {
            s.gaps(root)?;
            s.status = "active".into();
        }
        Action::Resume { resolved: Some(reason), .. } if text(&reason) => {
            s.gaps(root)?;
            s.status = "active".into();
            s.blocker = None;
            s.history.push(format!("Resolved: {reason}"));
        }
        Action::Pause { .. } => s.status = "paused".into(),
        Action::Block { reason, .. } if text(&reason) => {
            s.status = "blocked".into();
            s.blocker = Some(reason.clone());
            s.history.push(reason);
        }
        Action::ReopenQa { reason, .. } if text(&reason) && matches!(s.phase.as_str(), "review" | "release") => {
            s.history.push(format!("Reopened QA: {reason}"));
            s.phase = "qa".into();
            s.qa = None;
        }
        Action::AddTask { fields, .. } => {
            task_plan::apply(root, s, task_plan::Mutation::Add(fields))?;
            return Ok(summary(s));
        }
        Action::EditTask { task, fields, .. } => {
            task_plan::apply(root, s, task_plan::Mutation::Edit(task, fields))?;
            return Ok(summary(s));
        }
        Action::DeleteTask { task, .. } => {
            task_plan::apply(root, s, task_plan::Mutation::Delete(task))?;
            return Ok(summary(s));
        }
        Action::MoveTask { task, to, .. } => {
            task_plan::apply(root, s, task_plan::Mutation::Move(task, to))?;
            return Ok(summary(s));
        }
        Action::Replan { task, title, brief, .. } => {
            task_plan::apply(root, s, task_plan::Mutation::Replan(task, title, brief))?;
            return Ok(summary(s));
        }
        Action::Surfaces { surface, .. } => {
            if s.phase != "references" && !(s.phase == "development" && s.surfaces.is_empty()
                && s.tasks.iter().all(|t| t.status == "todo")) {
                return Err("Choose surfaces before design or the first task starts".into());
            }
            s.surfaces = surface;
            s.phase = if s.surfaces.is_empty() { "development" } else { "references" }.into();
            s.history.push(format!("Visual scope: {}", if s.surfaces.is_empty() { "none".into() } else { s.surfaces.join(", ") }));
        }
        Action::Advance { record, design_source, figma, .. } => {
            if s.phase == "references" {
                if !design::valid_source(design_source.as_deref(), figma.as_deref()) {
                    return Err("Only --design-source existing requires --figma with an HTTPS Figma design file link".into());
                }
                s.design_source = Some(design_source.unwrap_or_else(|| "references".into()));
                s.existing_design = figma;
            } else if design_source.is_some() || figma.is_some() {
                return Err("Choose a design source only during the references phase".into());
            }
            failed = advance(root, s, record)?;
        }
        Action::Complete { outcome, .. } if text(&outcome) && matches!(s.phase.as_str(), "review" | "release") => {
            if !s.gaps(root)?.is_empty() {
                return Err("Resolve task evidence first".into());
            }
            s.proof(root, s.qa.as_ref().ok_or("Record QA first")?, None)?;
            s.status = "completed".into();
            s.phase = "complete".into();
            s.outcome = Some(outcome);
        }
        _ => return Err("Check required content and phase. Complete only after passing QA, with an explicit --outcome".into()),
    }
    write_state(root, s)?;
    let mut out = summary(s);
    out["failed"] = json!(failed);
    Ok(out)
}
fn advance(root: &Path, s: &mut Sprint, record: Record) -> Result<bool, String> {
    let gaps = s.gaps(root)?;
    let context = next(root);
    match s.phase.as_str() {
        "references" => {
            if s.design_source.as_deref() == Some("references")
                && refs::pinned(root, &s.surfaces)?.as_array().is_none_or(Vec::is_empty) {
                return Err("Collect references for a sprint surface, or choose --design-source scratch or existing".into());
            }
            s.history.push(format!("Design source: {}", s.design_source.as_deref().unwrap_or("references")));
            s.phase = "design".into();
        }
        "design" | "prototype" | "audit" => {
            let note = record.outcome.filter(|s|text(s)).ok_or("Record the reviewed phase outcome with --outcome")?;
            if s.phase == "audit" {
                design::approved(root, &context)?;
            } else {
                design::sample_ready(root, &context)?;
            }
            s.history.push(format!("{}: {note}",s.phase));
            s.phase = match s.phase.as_str() {
                "design" => "prototype",
                "prototype" => "audit",
                _ => "development",
            }.into();
        }
        "qa" => {
            if !gaps.is_empty() {return Err(gaps.join("; "))}
            if context["blocked"] == true {return Err("Repair design or task evidence before QA".into())}
            let proof = record.proof(root,s,None)?;
            let failed = proof.exit_code != 0;
            if !failed {s.phase = "review".into()}
            s.qa = Some(proof);
            return Ok(failed);
        }
        "review" => {
            let note = record.outcome.filter(|s|text(s)).ok_or("Record the release review with --outcome")?;
            if context["blocked"] == true || !gaps.is_empty() {return Err("Resolve evidence gaps; rerun QA before release review".into())}
            quality::approved(root,&context)?;
            s.history.push(format!("Review: {note}"));
            s.phase = "release".into();
        }
        _ => return Err("Finish development via task accept, or hold/close after review. No delivery is implicit".into()),
    }
    Ok(false)
}

pub(crate) fn task(root: &Path, args: TaskArgs) -> Result<Value, String> {
    let mut items = load(root, platform(root)?)?;
    let selected = choose(&items, None, &["active"])?;
    let s = &mut items[selected];
    let action = args.action;
    let current = s.current();
    let mut failed = false;
    let idx = match &action {
        TaskAction::Verify { id: Some(id), .. } => task_plan::index(s, id)?,
        _ => current,
    };
    let Some(t) = s.tasks.get(idx) else {
        return Err("No unfinished brief; inspect the recorded phase with biner next".into());
    };
    let body = require(root, &s.path(&t.file))?;
    if matches!(action, TaskAction::Show) {
        let mut text = body.clone();
        if !t.depends_on.is_empty() {
            text.push_str(&format!("\nRequires: {}\n", t.depends_on.join(", ")));
        }
        if !t.acceptance.is_empty() {
            text.push_str("\nAcceptance:\n- ");
            text.push_str(&t.acceptance.join("\n- "));
        }
        return Ok(json!({"task":t,"brief":body,"text":text,"file":s.path(&t.file)}));
    }
    let previous = idx < current;
    if !previous {
        if idx != current || s.phase != "development" {
            return Err("Only the current development brief can be edited".into());
        }
        let ctx = next(root);
        if ctx["blocked"] == true {
            return Err(format!("Resolve workspace blockers: {}", ctx["blockers"]));
        }
    }
    match action {
        TaskAction::Start if t.status == "todo" => s.tasks[idx].status = "doing".into(),
        TaskAction::Verify { record, .. } if previous || t.status == "doing" => {
            let p = record.proof(root, s, Some(idx))?;
            failed = p.exit_code != 0;
            if previous {
                if failed {
                    let reason = format!(
                        "Regression in {}: {} ({}; exit {})",
                        s.tasks[idx].id(),
                        p.outcome,
                        p.evidence,
                        p.exit_code
                    );
                    s.blocker = Some(reason.clone());
                    s.history.push(reason);
                    s.status = "blocked".into();
                    s.qa = None;
                    if matches!(s.phase.as_str(), "review" | "release") {
                        s.phase = "qa".into();
                    }
                    write_state(root, s)?;
                    return Ok(
                        json!({"failed":true,"blocked":true,"result":p,"text":"Regression recorded. Resolve the scoped fix and rerun QA before delivery."}),
                    );
                }
                s.tasks[idx].evidence = Some(p.outcome.clone());
                s.qa = None;
                if matches!(s.phase.as_str(), "review" | "release") {
                    s.phase = "qa".into()
                }
            }
            s.tasks[idx].result = Some(p)
        }
        TaskAction::Accept if t.status == "doing" => {
            let p = t
                .result
                .as_ref()
                .ok_or("Record a passing task verify result first")?;
            s.proof(root, p, Some(idx))?;
            s.tasks[idx].evidence = Some(p.outcome.clone());
            s.tasks[idx].status = "verified".into();
            if s.current() == s.tasks.len() {
                s.phase = "qa".into()
            }
        }
        _ => {
            return Err(
                "No transition: begin with task start, then verify and explicitly accept".into(),
            );
        }
    }
    write_state(root, s)?;
    let t = &s.tasks[idx];
    Ok(
        json!({"task":t,"phase":s.phase,"failed":failed,"text":format!("{} · {} · {}",t.title,t.status,if failed{"failed check; retry"}else{&s.phase})}),
    )
}
