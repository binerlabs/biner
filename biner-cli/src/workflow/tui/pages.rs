mod library;

use super::*;

const PLATFORMS: &[&str] = &["web", "ios", "mixed"];
const TARGETS: &[&str] = &["", "web", "ios"];
const SURFACES: &[&str] = &[
    "app-ui",
    "app-icon",
    "app-store-screenshots",
    "landing-page",
    "illustrations",
    "onboarding",
    "paywall",
];
const TASK_KINDS: &[&str] = &["", "ui", "logic", "export", "bug-fix"];

fn field(label: &'static str, flag: &'static str, value: impl Into<String>) -> Field {
    Field::text(label, flag, value)
}
fn choice(
    label: &'static str,
    flag: &'static str,
    value: &str,
    choices: &'static [&'static str],
) -> Field {
    field(label, flag, value).choice(choices)
}
fn read(args: &[&str]) -> Action {
    Action::Run(Invocation::read(args))
}
fn write(args: &[&str]) -> Action {
    Action::Run(Invocation::write(args))
}
fn prompt(args: &[&str]) -> Action {
    Action::Run(Invocation::read(args).result(ResultView::Prompt))
}
fn go(route: Route) -> Action {
    Action::Open(route)
}
fn item(label: impl Into<String>, detail: impl Into<String>, action: Action) -> Item {
    Item::new(label, detail, action)
}
fn str_at<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}
fn entries<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}
fn confirm(flag: &'static str) -> ResultView {
    ResultView::Confirm { flag, digest: None }
}

impl App {
    pub(super) fn page(&self, route: Route) -> Page {
        let result = match &route {
            Route::Home => Ok(self.home()),
            Route::Map => Ok(self.map()),
            Route::Files => Ok(self.files()),
            Route::Discovery => Ok(self.discovery()),
            Route::Prompts => self.prompts(),
            Route::Setup => Ok(self.setup()),
            Route::Sprints => self.sprints(),
            Route::Sprint(id) => self.sprint(id),
            Route::Task => self.task(),
            Route::Rules(filter) => self.rules(filter),
            Route::Rule(id, enabled) => self.rule(id, *enabled),
            Route::Presets => self.presets(),
            Route::Omp => Ok(self.omp()),
            Route::References(filter) => self.references(filter),
            Route::Reference(reference) => self.reference(reference),
            Route::Standards => self.standards(),
            Route::Standard(surface) => self.standard(surface),
            Route::Design => Ok(self.design()),
        };
        let mut page = result.unwrap_or_else(|error| {
            Page::new(
                "Unavailable",
                error,
                vec![item(
                    "Retry",
                    "Reload from the current workspace and retry.",
                    Action::Refresh,
                )],
            )
        });
        page.route = Some(route);
        page.guard = Some(self.guard());
        page
    }

    fn home(&self) -> Page {
        let state = str_at(&self.state, "project_state");
        let mut items = Vec::new();
        let reason = entries(&self.state, "blockers")
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        let reason = if reason.is_empty() {
            format!(
                "Project state is {state}. Only an eligible active or paused sprint can resume."
            )
        } else {
            reason
        };
        if self.state["can_resume"].as_bool() == Some(true)
            && let Some(id) = self.state["sprint_id"].as_str()
        {
            items.push(item("Resume sprint", format!("Return to {id} at its recorded phase. This opens the sprint; it does not start coding."), go(Route::Sprint(id.into()))));
        } else {
            items.push(Item::disabled("Resume sprint", reason));
        }
        let recommended = if self.state["can_resume"].as_bool() == Some(true)
            && !self.state["sprint_id"].is_null()
        {
            0
        } else {
            1
        };
        if matches!(state, "empty" | "legacy") {
            if state == "legacy" {
                items.push(item(
                    "Adopt existing project",
                    "Preview recognized documents, then apply deliberately. No silent migration.",
                    go(Route::Setup),
                ));
            }
            items.push(item(
                "Discovery",
                "Explore an opportunity without choosing an app or platform.",
                go(Route::Discovery),
            ));
            if state == "empty" {
                items.push(item(
                    "Start or adopt a project",
                    "Preview guided setup or initialize this exact folder.",
                    go(Route::Setup),
                ));
            }
        } else {
            let label = match state {
                "invalid" | "conflict" | "blocked" => "Inspect or recover a sprint",
                "planned" => "Open the planned sprint",
                "completed" => "Plan a new sprint or view history",
                _ => "Plan a sprint",
            };
            items.push(item(label, "View the sprint list and start, pause, resume or close an eligible sprint explicitly.", go(Route::Sprints)));
            items.push(item(
                "Discovery",
                "Revisit research, prompts and owner decisions.",
                go(Route::Discovery),
            ));
        }
        items.extend([
            item(
                "Inspect project files",
                "See what is required, missing or already present without changing any files.",
                go(Route::Files),
            ),
            item(
                "Switch working directory",
                "Resolve a different folder without switching your shell's current directory.",
                self.directory_form(),
            )
            .key('w'),
            item(
                "Reference Library",
                "Browse images, choose storage and pin an intended direction by surface.",
                go(Route::References(Vec::new())),
            ),
            item(
                "Rules Library",
                "Browse scoped instructions and snapshots; review what OMP should read.",
                go(Route::Rules(Vec::new())),
            )
            .key('r'),
            item(
                "OMP context",
                "Review the exact reading order, rules, skipped items and the current handoff.",
                go(Route::Omp),
            )
            .key('o'),
            item(
                "Visual Standards",
                "Review image studies and evidence for the seven visual surfaces.",
                go(Route::Standards),
            )
            .key('q'),
            item(
                "Workflow map",
                "Read the delivery path and gate requirements without changing state.",
                go(Route::Map),
            )
            .key('m'),
        ]);
        let text = self.summary();
        let mut page = Page::new("Home", text, items);
        page.selected = recommended;
        page
    }

    fn summary(&self) -> String {
        let mut text = format!("Workspace state: {}", str_at(&self.state, "project_state"));
        for (key, title) in [("blockers", "Blocker"), ("evidence_gaps", "Evidence gap")] {
            for value in entries(&self.state, key).filter_map(Value::as_str) {
                text.push_str(&format!("\n{title}: {value}"));
            }
        }
        if let Some(invocation) = self.state["invocation"].as_str() {
            text.push_str(&format!("\nNext safe command: {invocation}"));
        }
        text
    }

    fn map(&self) -> Page {
        Page::new(
            "Workflow map",
            "Discovery → owner decision → setup → scope → sprint\nReferences → design and demanding state → prototype → audit\nDevelopment → QA → owner review → release plan → close\n\nOpen a destination to inspect it. A map link never performs a transition.",
            vec![
                item(
                    "Discovery",
                    "Collect dated evidence and decide STOP, TEST or BUILD.",
                    go(Route::Discovery),
                ),
                item(
                    "Project setup",
                    "Inspect requirements and adopt or initialize deliberately.",
                    go(Route::Setup),
                ),
                item(
                    "Sprint planning and progress",
                    "Open a recorded sprint to see its phase and allowed actions.",
                    go(Route::Sprints),
                ),
                item(
                    "References",
                    "Inspect versioned reference selections and pins.",
                    go(Route::References(Vec::new())),
                ),
                item(
                    "Design direction",
                    "Inspect the design handoff and review state.",
                    go(Route::Design),
                ),
                item(
                    "Visual Standards",
                    "Inspect surface-specific checks without issuing an approval.",
                    go(Route::Standards),
                ),
                item(
                    "OMP context",
                    "See read-only context and the authorized handoff.",
                    go(Route::Omp),
                ),
            ],
        )
    }

    fn files(&self) -> Page {
        let mut items = vec![item(
            "Inspect workspace",
            "Read project layout and workflow state, including recovery details.",
            read(&["workspace", "inspect"]),
        )];
        if self.state["invocation"].as_str() == Some("biner workspace recover --plan") {
            items.insert(0, item("Preview interrupted change recovery", "Review the journal and approval digest. Recovery never silently discards external edits.", Action::Run(Invocation::read(&["workspace", "recover", "--plan"]).result(ResultView::Confirm { flag: "--execute", digest: Some(("approval_digest", "--approve")) }))));
        }
        let mut paths = vec!["biner.toml", "biner.workflow.json", "AGENTS.md"];
        for path in entries(&self.state, "required_files").filter_map(Value::as_str) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        items.extend(
            paths
                .into_iter()
                .map(|path| match super::super::safe(&self.root, path) {
                    Ok(file) if file.is_file() => item(
                        path,
                        "Read this workspace file in the terminal.",
                        Action::File(path.into()),
                    ),
                    Ok(_) => Item::disabled(path, format!("Missing from {}.", self.root.display())),
                    Err(error) => Item::disabled(path, error),
                }),
        );
        Page::new(
            "Project files",
            format!(
                "Working directory: {}\nResolved root: {}\n{}",
                self.cwd.display(),
                self.root.display(),
                self.summary()
            ),
            items,
        )
    }

    fn discovery(&self) -> Page {
        let mut items = Vec::new();
        for (mode, title, description) in [
            (
                "no-idea",
                "No idea yet",
                "Start from people you can reach and recurring pain.",
            ),
            (
                "known-problem",
                "Known problem",
                "Find examples of the recurring problem, payer and existing workarounds.",
            ),
            (
                "existing-idea",
                "Existing idea",
                "Challenge the idea using dated evidence and a cheap test.",
            ),
            (
                "validated-opportunity",
                "Validated opportunity",
                "Record what has actually been validated and find the cheapest remaining test.",
            ),
        ] {
            items.push(item(
                title,
                description,
                Form::command(
                    title,
                    description,
                    vec![
                        field("Who can you reach?", "--reach", ""),
                        field("Problem, idea or observed evidence", "--idea", "").optional(),
                        field("Market", "--market", "").optional(),
                        field("Founder", "--founder", "").optional(),
                        field("Acquisition budget", "--budget", "").optional(),
                        field("Goal", "--goal", "").optional(),
                        choice(
                            "Platform preference",
                            "--platform",
                            "open",
                            &["open", "web", "ios", "mixed"],
                        )
                        .optional(),
                    ],
                    Invocation::read(&["discover", "--mode", mode]).result(ResultView::Prompt),
                ),
            ));
        }
        items.extend([
            item("Edit discovery preferences", "Save explicit defaults for your research, not a project or sprint transition.", Form::command("Discovery preferences", "Empty entries leave existing defaults in place.", vec![
                field("Who you can reach", "--reach", "").optional(), field("Market", "--market", "").optional(),
                field("Founder", "--founder", "").optional(), field("Acquisition budget", "--budget", "").optional(),
                field("Goal", "--goal", "").optional(), choice("Platform", "--platform", "", &["", "open", "web", "ios", "mixed"]).optional(),
            ], Invocation::write(&["discover", "--save-preferences"]).result(ResultView::Prompt))).key('e'),
            item("Prompt Library", "Preview, copy or save task-relevant prompts.", go(Route::Prompts)).key('l'),
            import_item(),
            item("Record a STOP / TEST / BUILD decision", "Preview an explicit owner decision; a generated recommendation never counts as approval.", Form::command("Preview owner decision", "Enter prepares the preview; applying the decision is a separate action.", vec![choice("Owner decision", "--decision", "test", &["stop", "test", "build"])], Invocation::read(&["import"]).result(ResultView::Imported))),
            item("Start or adopt a project", "Open guided setup or adopt recognized project documents.", go(Route::Setup)),
        ]);
        Page::new(
            "Discovery",
            "Prompts help collect real evidence; they never approve work or advance a sprint.",
            items,
        )
    }

    fn prompts(&self) -> Result<Page> {
        let value = self.query(&["prompts"])?;
        let mut items = entries(&value, "prompts")
            .filter_map(|entry| {
                let id = entry["id"].as_str()?;
                let title = entry["title"].as_str().unwrap_or(id);
                let target = entry["target"].as_str().unwrap_or("agent");
                let help = format!(
                    "Target: {target}. Expected output: {}. Next: {}",
                    str_at(entry, "expected_output"),
                    str_at(entry, "next_step")
                );
                let fields = entries(entry, "inputs")
                    .filter_map(|input| {
                        let key = input["key"].as_str()?;
                        let mut field = Field::text(
                            format!("{key} · {}", str_at(input, "description")),
                            "--input",
                            "",
                        );
                        field.input_key = Some(key.into());
                        // Recorded decisions may already satisfy an input. The shared renderer checks required values.
                        field.required = false;
                        Some(field)
                    })
                    .collect::<Vec<_>>();
                let action = if fields.is_empty() {
                    prompt(&["prompts", id])
                } else {
                    Form::command(
                        title,
                        &help,
                        fields,
                        Invocation::read(&["prompts", id]).result(ResultView::Prompt),
                    )
                };
                Some(item(title, help, action))
            })
            .collect::<Vec<_>>();
        let library = "docs/prompts/LIBRARY.json";
        let (label, action) =
            if super::super::safe(&self.root, library).is_ok_and(|path| path.is_file()) {
                ("Edit project prompt library", Action::Edit(library.into()))
            } else {
                (
                    "Export an editable prompt library",
                    Action::Run(
                        Invocation::write(&["prompts", "--export-library", library])
                            .result(ResultView::PromptLibrary),
                    ),
                )
            };
        items.push(
            item(
                label,
                "Edit the versioned prompt library with $VISUAL or $EDITOR.",
                action,
            )
            .key('e'),
        );
        Ok(Page::new(
            "Prompt Library",
            "Each prompt keeps owner decisions, missing inputs and its next safe step explicit.",
            items,
        ))
    }

    fn setup(&self) -> Page {
        let platform = match str_at(&self.state, "platform") {
            "iOS" => "ios",
            "Mixed" => "mixed",
            _ => "web",
        };
        let mut init = Invocation::write(&["init", "--execute"]);
        init.revision = false;
        Page::new(
            "Project setup",
            "Preview setup without provisioning or accessing accounts. Initialization writes into the resolved root only.",
            vec![
                item(
                    "Preview guided requirements",
                    "Choose Web, iOS or Mixed and inspect technology and tool requirements.",
                    Form::command(
                        "Guided setup",
                        "The preview offers a separate apply action.",
                        vec![
                            choice("Platform", "--platform", platform, PLATFORMS),
                            choice(
                                "Preset",
                                "--preset",
                                "starter",
                                &["starter", "existing", "manual"],
                            ),
                            field("Override (TABLE:NAME=DETAIL)", "--select", "").optional(),
                            field("Another override", "--select", "").optional(),
                        ],
                        Invocation::read(&["discover", "--setup"]).result(confirm("--execute")),
                    ),
                ),
                item(
                    "Initialize here",
                    "Create workflow files in this exact root while preserving existing project files.",
                    Form::command(
                        "Initialize this project",
                        "Enter creates project workflow files. Esc cancels.",
                        vec![
                            choice("Platform", "--platform", platform, PLATFORMS),
                            field(
                                "Project name",
                                "--name",
                                str_at(&self.state, "project_name"),
                            ),
                        ],
                        init,
                    ),
                ),
                item(
                    "Preview adoption of approved documents",
                    "Find recognized existing files; this does not infer owner approval.",
                    Action::Run(
                        Invocation::read(&["import", "--existing"]).result(ResultView::Imported),
                    ),
                ),
                import_item(),
                item(
                    "Preview a legacy migration",
                    "Inspect the file plan and approval digest before applying a migration.",
                    Form::command(
                        "Preview legacy migration",
                        "Defaults are used for empty fields. Execution requires a separate confirmation with the preview digest.",
                        vec![
                            field("Legacy source", "--source", "").optional(),
                            field("Sprint ID", "--id", "").optional(),
                            choice("Platform", "--platform", "", TARGETS).optional(),
                        ],
                        Invocation::read(&["workspace", "migrate", "--plan"]).result(
                            ResultView::Confirm {
                                flag: "--execute",
                                digest: Some(("approval_digest", "--approve")),
                            },
                        ),
                    ),
                ),
            ],
        )
    }

    fn sprints(&self) -> Result<Page> {
        let value = self.query(&["sprint", "list"])?;
        let mut items = entries(&value, "sprints").filter_map(|sprint| {
            let id = sprint["id"].as_str()?;
            let status = str_at(sprint, "status");
            let phase = str_at(sprint, "phase");
            Some(item(format!("{id} · {status}"), format!("Phase: {phase}. Open this specific sprint to review its state and available actions."), go(Route::Sprint(id.into()))))
        }).collect::<Vec<_>>();
        let body = if items.is_empty() {
            "No sprints recorded. Plan a sprint to define this delivery increment.".into()
        } else {
            self.summary()
        };
        items.insert(0, item("Plan a new sprint", "Create a plan with ordered task briefs; starting it is a separate decision.", Form::command("New sprint", "A sprint is a delivery increment. First brief required; add more in order or use repeated --task in the CLI.", vec![
            field("Sprint ID", "", ""), field("Goal", "--goal", ""),
            choice("Sprint kind", "--kind", "feature", &["mvp", "feature", "bug-fix", "improvement", "redesign", "refactor", "custom"]),
            choice("Target for mixed projects", "--platform", "", TARGETS).optional(),
            choice("Task kind", "--task-kind", "", TASK_KINDS).optional(), field("Surface ID", "--surface", "").optional(),
            field("Brief 01 title", "--task", ""), field("Brief 02 title", "--task", "").optional(), field("Brief 03 title", "--task", "").optional(),
        ], Invocation::write(&["sprint", "new"]))).key('a'));
        let mut page = Page::new("Sprints", body, items);
        if let Some(id) = self.state["sprint_id"].as_str()
            && let Some(index) = page
                .items
                .iter()
                .position(|item| item.label.starts_with(&format!("{id} ·")))
        {
            page.selected = index;
        }
        Ok(page)
    }

    fn sprint(&self, id: &str) -> Result<Page> {
        let value = self.query(&["sprint", "show", id])?;
        let sprint = &value["sprint"];
        let status = str_at(sprint, "status");
        let phase = str_at(sprint, "phase");
        let current = self.state["sprint_id"].as_str() == Some(id);
        let mut items = Vec::new();
        if status == "planned" {
            items.push(item("Start this sprint", "Explicitly select this planned sprint. Current conflicts and prerequisites are still checked.", write(&["sprint", "start", id])));
        } else if status == "paused" {
            items.push(item("Resume selected sprint", "Resume this exact sprint if it is eligible; the CLI checks for an active sprint and missing evidence.", write(&["sprint", "resume", id])));
        } else if status == "blocked" {
            items.push(item("Resolve this sprint's blocker", "Record how the blocker was resolved before resuming. The CLI still checks prerequisites.", Form::command("Resolve sprint blocker", "Only record a resolution after it has happened.", vec![field("Resolution note", "--resolved", "")], Invocation::write(&["sprint", "resume", id]))));
        } else if status == "active" {
            if self.state["project_state"].as_str() == Some("conflict") {
                items.push(item("Resolve conflict in favor of this sprint…", "The other active sprints are paused, not discarded.", Action::Form(Form::new("Resolve conflicting active sprints", format!("Type {id} to keep this sprint active and pause the competing active sprints."), vec![field("Sprint ID", "", "")], FormTarget::ConfirmExact { id: id.into(), invocation: Invocation::write(&["sprint", "resume", id, "--resolve"]) }))));
            }
            if current {
                match phase {
                    "references" => items.push(item("Choose and pin references", "Use real images for each affected surface.", go(Route::References(Vec::new())))),
                    "design" | "prototype" | "audit" => items.push(item("Review design handoff", "Inspect the current design state; approval remains a separate owner decision.", go(Route::Design))),
                    "development" => items.push(item("Open current brief", "Inspect the selected brief and its evidence.", go(Route::Task))),
                    "qa" | "review" => items.push(item("Review quality evidence", "Inspect preflight, human review and review history.", go(Route::Standards))),
                    _ => {}
                }
            }
            items.push(item(
                "Pause this sprint",
                "Preserve the recorded phase and brief without changing its evidence.",
                write(&["sprint", "pause", id]),
            ));
            items.push(item(
                "Record a blocker",
                "Record why work cannot proceed. This does not discard any work.",
                Form::command(
                    "Block this sprint",
                    "Enter records the reason and stops the current work.",
                    vec![field("Blocker", "--reason", "")],
                    Invocation::write(&["sprint", "block", id]),
                ),
            ));
        }
        if current && status == "active" && matches!(phase, "review" | "release") {
            items.push(item(
                "Return to QA",
                "Record why QA must be repeated. Accepted briefs stay accepted.",
                Form::command(
                    "Reopen QA",
                    "Enter returns this sprint to QA with the recorded reason.",
                    vec![field("Reason", "--reason", "")],
                    Invocation::write(&["sprint", "reopen-qa", id]),
                ),
            ));
        }
        if current
            && status == "active"
            && matches!(
                phase,
                "references" | "design" | "prototype" | "audit" | "qa" | "review"
            )
        {
            let fields = match phase {
                "qa" => evidence_fields(),
                "design" | "prototype" | "audit" | "review" => {
                    vec![field("Outcome", "--outcome", "")]
                }
                _ => Vec::new(),
            };
            let invocation = Invocation::write(&["sprint", "advance", id]);
            let action = if fields.is_empty() {
                Action::Run(invocation)
            } else {
                Form::command(
                    format!("Record {phase} outcome"),
                    "Only record actual evidence or an explicit owner decision. Gating runs again before transition.",
                    fields,
                    invocation,
                )
            };
            items.push(item(
                format!("Advance from {phase}"),
                "Requests only this phase transition; does not publish or start implementation.",
                action,
            ));
        }
        if status == "active" && matches!(phase, "review" | "release") {
            items.push(item("Close sprint with a recorded outcome", "Record what happened or close without publication. No upload, deployment or submission is run.", Form::command("Close sprint", "Enter requests closure with this outcome. Use Esc to keep the sprint open.", vec![field("Closure outcome", "--outcome", "")], Invocation::write(&["sprint", "complete", id]))));
        }
        for task in entries(sprint, "tasks") {
            if let Some(path) = task["file"].as_str() {
                let path = if path.starts_with("docs/") {
                    PathBuf::from(path)
                } else {
                    PathBuf::from("docs/sprints").join(id).join(path)
                };
                items.push(item(
                    format!("{} · {}", str_at(task, "title"), str_at(task, "status")),
                    format!("Read brief: {}", path.display()),
                    Action::File(path),
                ));
            }
        }
        items.push(item(
            "Inspect recorded sprint JSON",
            "Read the sprint record and task history.",
            Action::Json,
        ));
        let mut page = Page::new(
            format!("Sprint {id}"),
            format!(
                "Status: {status}\nPhase: {phase}\n{}\n\n{}",
                str_at(&value, "text"),
                self.summary()
            ),
            items,
        );
        page.json = Some(value);
        Ok(page)
    }

    fn task(&self) -> Result<Page> {
        let value = self.query(&["task", "show"])?;
        let task = &value["task"];
        let mut items = vec![item(
            "Read current brief",
            "Read the full Markdown brief without changing progress.",
            Action::Json,
        )];
        if let Some(path) = value["file"].as_str().or_else(|| {
            entries(&self.state, "required_files")
                .filter_map(Value::as_str)
                .find(|path| path.contains("/tasks/"))
        }) {
            items[0].action = Some(Action::File(path.into()));
        } else {
            items[0] = item(
                "Inspect task JSON",
                "View the recorded task fields and verify/accept state.",
                Action::Json,
            );
        }
        if str_at(task, "status") == "todo" {
            items.push(item(
                "Start current brief",
                "Explicitly start only the current brief once its prerequisites pass.",
                write(&["task", "start"]),
            ));
        }
        if str_at(task, "status") == "doing" {
            items.push(item("Record verification", "Record the actual command, evidence file, outcome and exit code. A failed run cannot be accepted.", Form::command("Record task verification", "Use observed evidence; this only records the result and does not run the entered command.", evidence_fields(), Invocation::write(&["task", "verify"]))));
            items.push(item(
                "Accept verified work",
                "Accept current work only if the recorded verification passes all gates.",
                write(&["task", "accept"]),
            ));
        }
        items.push(item(
            "OMP context",
            "Review the selected files and handoff for this brief.",
            go(Route::Omp),
        ));
        let mut page = Page::new(
            format!("Task {}", str_at(task, "title")),
            format!("{}\n{}", str_at(&value, "text"), self.summary()),
            items,
        );
        page.json = Some(value);
        Ok(page)
    }

    pub(super) fn result_page(&self, mut invocation: Invocation, response: Response) -> Page {
        let command = invocation
            .args
            .first()
            .map_or("action", String::as_str)
            .to_owned();
        let text = response.message();
        let mut items = Vec::new();
        let mut copy = None;
        if response.success {
            match invocation.result {
                ResultView::Plain => {}
                ResultView::Prompt => {
                    copy = response.value["prompt"]
                        .as_str()
                        .or_else(|| response.value["text"].as_str())
                        .map(str::to_owned);
                    if copy.is_some() && matches!(command.as_str(), "discover" | "prompts") {
                        invocation.mutation = true;
                        invocation.revision = true;
                        invocation.result = ResultView::Plain;
                        invocation.args.retain(|arg| arg != "--save-preferences");
                        items.push(item("Save the prompt to a file", "Write a new workspace-relative file without replacing existing files.", Form::command("Save prompt", "The prompt library validates the output path and never overwrites an existing file.", vec![field("Output path", "--output", "")], invocation)).key('s'));
                    }
                }
                ResultView::Confirm { flag, digest } => {
                    let digest = digest.map(|(key, flag)| {
                        response.value[key].as_str().map(|digest| (flag, digest))
                    });
                    if !matches!(digest, Some(None)) {
                        if entries(&response.value, "tables")
                            .any(|table| str_at(table, "status") == "protected")
                        {
                            let mut replace = invocation.clone();
                            replace.args.push("--replace".into());
                            items.push(item("Preview replacing differing tables", "Inspect exactly which requirements would be replaced. Nothing is written by the preview.", Action::Run(replace)));
                        }
                        invocation.args.retain(|arg| arg != "--plan");
                        invocation.args.push(flag.into());
                        if let Some(Some((flag, digest))) = digest {
                            invocation.args.extend([flag.into(), digest.into()]);
                        }
                        invocation.mutation = true;
                        invocation.revision = true;
                        invocation.result = ResultView::Plain;
                        items.push(item("Apply the displayed plan", "Enter applies this exact preview. Use Tab to read all details first; Esc leaves files untouched.", Action::Run(invocation)));
                    }
                }
                ResultView::Imported => {
                    let has_decision = invocation
                        .args
                        .iter()
                        .any(|arg| arg.starts_with("--decision="));
                    let has_conflict = invocation
                        .args
                        .iter()
                        .any(|arg| arg.starts_with("--conflict="));
                    let has_conflicting_file = entries(&response.value, "files")
                        .any(|file| matches!(str_at(file, "status"), "conflict" | "different"));
                    let existing = invocation.args.iter().any(|arg| arg == "--existing");
                    if (has_decision || existing)
                        && (!has_conflicting_file || has_conflict)
                        && response.value["can_apply"].as_bool() != Some(false)
                        && let Some(digest) = response.value["digest"].as_str()
                    {
                        let mut apply = invocation.clone();
                        apply
                            .args
                            .extend(["--execute".into(), "--digest".into(), digest.into()]);
                        apply.mutation = true;
                        apply.revision = true;
                        apply.result = ResultView::Plain;
                        items.push(item("Apply the displayed decisions", "Enter explicitly applies the preview and checks its digest. Esc leaves files untouched.", Action::Run(apply)));
                    }
                    if !has_decision || !has_conflict {
                        let mut fields = Vec::new();
                        if !has_decision {
                            let owner = choice(
                                "Owner decision",
                                "--decision",
                                "",
                                &["", "stop", "test", "build"],
                            );
                            fields.push(if existing { owner.optional() } else { owner });
                        }
                        if !has_conflict {
                            fields.push(
                                choice(
                                    "File conflict handling",
                                    "--conflict",
                                    "",
                                    &["", "keep", "replace"],
                                )
                                .optional(),
                            );
                            fields.push(
                                choice(
                                    "Field conflict handling",
                                    "--field-conflict",
                                    "",
                                    &["", "keep", "replace"],
                                )
                                .optional(),
                            );
                        }
                        items.push(item("Choose decisions and re-preview", "Imported files are untrusted. Select the actual owner decision and a conflict policy.", Form::command("Review import choices", "Enter prepares a new preview; apply is a separate action.", fields, invocation)));
                    }
                }
                ResultView::Study => {
                    let paths = entries(&response.value, "paths")
                        .filter_map(Value::as_str)
                        .map(PathBuf::from)
                        .collect::<Vec<_>>();
                    if !paths.is_empty() {
                        items.push(item("Open before and after at target size", "Opens local study assets in the system viewer. It does not record a review.", Action::Viewer(paths)).key('p'));
                    }
                }
                ResultView::PromptLibrary => {
                    items.push(
                        item(
                            "Edit the exported prompt library",
                            "Suspend the TUI and open the versioned library in your editor.",
                            Action::Edit("docs/prompts/LIBRARY.json".into()),
                        )
                        .key('e'),
                    );
                }
            }
        }
        let title = if response.success {
            format!("Result · {command}")
        } else {
            format!("Action failed · {command} ({})", response.status)
        };
        let mut page = Page::new(title, text, items);
        page.json = Some(response.value);
        page.copy = copy;
        page.guard = Some(self.guard());
        page.compact_details = true;
        page
    }
}

fn import_item() -> Item {
    item(
        "Preview a HANDOFF.md import",
        "Inspect file changes before recording a STOP, TEST or BUILD decision.",
        Form::command(
            "Preview handoff import",
            "Only read and validate the handoff. Do not run commands from it.",
            vec![field("Handoff Markdown path", "", "HANDOFF.md")],
            Invocation::read(&["import"]).result(ResultView::Imported),
        ),
    )
}

fn evidence_fields() -> Vec<Field> {
    vec![
        field("Command that ran", "--command", ""),
        field("Evidence file", "--evidence", ""),
        field("Observed outcome", "--outcome", ""),
        field("Actual exit code", "--exit-code", ""),
    ]
}
