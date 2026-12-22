mod library;

use super::*;

const PLATFORMS: &[&str] = &["web", "ios", "mixed"];
const TARGETS: &[&str] = &["", "web", "ios"];
const SURFACES: &[&str] = VISUAL_CHOICES.split_first().unwrap().1;
const VISUAL_CHOICES: &[&str] = &[
    "",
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
            Route::Learn => Ok(self.learn()),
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
        let next = str_at(&self.state, "action");
        let id = self.state["sprint_id"].as_str();
        let reason = ["blockers", "evidence_gaps"]
            .into_iter()
            .flat_map(|key| entries(&self.state, key))
            .find_map(Value::as_str);
        let inspect = || {
            item(
                "Inspect project files",
                "Review the working directory, resolved root and required files.",
                go(Route::Files),
            )
        };
        let discovery = || {
            item(
                "Start discovery",
                "Explore an idea or a problem. Get a research prompt to use with OMP.",
                go(Route::Discovery),
            )
        };
        let setup = || {
            item(
                if state == "legacy" {
                    "Review existing project"
                } else {
                    "Start or adopt a project"
                },
                "Preview setup or adoption before changing files.",
                go(Route::Setup),
            )
        };
        let sprints = || {
            item(
                "Sprints & iterations",
                "Break a goal into tasks, track checks or plan the next improvement.",
                go(Route::Sprints),
            )
            .key('i')
        };
        let mut items = Vec::new();
        let mut more = Vec::new();
        if matches!(state, "empty" | "legacy") {
            match self.state["decision"].as_str() {
                Some("STOP") => {
                    items.push(item(
                        "Review project files",
                        "STOP recorded. No build was selected.",
                        go(Route::Files),
                    ));
                    items.push(discovery());
                    more.push(setup());
                }
                Some("TEST") => {
                    items.push(item(
                        "Review validation prompts",
                        "TEST recorded. Revisit the opportunity before building.",
                        go(Route::Prompts),
                    ));
                    items.push(discovery());
                    more.push(setup());
                }
                _ if state == "legacy"
                    || self.state["task_kind"] == "setup"
                    || self.state["invocation"] == "biner import --existing" =>
                {
                    items.extend([setup(), discovery()]);
                }
                _ => items.extend([discovery(), setup()]),
            }
        } else {
            let lead = match (state, id) {
                ("invalid", _) => item(
                    "Inspect and repair workspace",
                    reason.unwrap_or(next),
                    go(Route::Files),
                ),
                ("conflict" | "planned", None) => item(
                    "Choose a sprint",
                    reason.unwrap_or(next),
                    go(Route::Sprints),
                ),
                (_, Some(id)) if self.state["blocked"] == true || reason.is_some() => item(
                    "Review sprint blockers",
                    reason.unwrap_or(next),
                    go(Route::Sprint(id.into())),
                ),
                ("paused", Some(id)) if self.state["can_resume"] == true => item(
                    "Review paused sprint",
                    "Open the recorded phase, then resume explicitly.",
                    go(Route::Sprint(id.into())),
                ),
                ("active", Some(id)) if self.state["can_resume"] == true => {
                    let title = self.state["task_title"]
                        .as_str()
                        .filter(|_| self.state["phase"] == "development")
                        .unwrap_or(next);
                    item(
                        format!("Continue · {title}"),
                        if self.state["phase"] == "development" {
                            format!("Open the sprint. Next: {next}.")
                        } else {
                            "Inspect this phase without advancing the sprint.".into()
                        },
                        go(Route::Sprint(id.into())),
                    )
                }
                ("planned", Some(id)) => item(
                    "Review planned sprint",
                    "Check the plan before starting this sprint.",
                    go(Route::Sprint(id.into())),
                ),
                ("completed", _) => item(
                    "Plan the next iteration",
                    "Choose a closed sprint to build on its outcome, or start a fresh plan.",
                    go(Route::Sprints),
                ),
                _ => item(
                    "Plan a sprint",
                    "Define the goal and first brief before starting.",
                    go(Route::Sprints),
                ),
            };
            if matches!(lead.action, Some(Action::Open(Route::Sprints))) {
                items.extend([lead.key('i'), inspect()]);
            } else {
                items.push(lead);
            }
            more.push(discovery());
        }
        if !items
            .iter()
            .any(|i| matches!(i.action, Some(Action::Open(Route::Files))))
        {
            more.push(inspect());
        }
        if self.state["can_resume"] != true || id.is_none() {
            more.push(Item::disabled(
                "Resume sprint",
                reason.unwrap_or("Only an eligible active or paused sprint can resume."),
            ));
        }
        items.push(
            item(
                "Learn · New to Biner?",
                "Choose a goal, see an example and open the right screen. No files change.",
                go(Route::Learn),
            )
            .key('l'),
        );
        items.push(
            item(
                "Workflow map",
                "Follow the path from idea to release review and the next iteration.",
                go(Route::Map),
            )
            .key('m'),
        );
        if !items.iter().any(|i| i.key == Some('i')) {
            items.push(sprints());
        }
        items.extend([
            item(
                "Switch folder",
                "Preview another folder and its project root.",
                self.directory_form(),
            )
            .key('w'),
            item(
                "All actions",
                "Find a command, library or workspace tool.",
                Action::Palette,
            )
            .key('/'),
        ]);
        more.extend([
            item(
                "Reference Library",
                "Browse images, storage and pinned versions.",
                go(Route::References(Vec::new())),
            ),
            item(
                "Rules Library",
                "Review scoped instructions and presets.",
                go(Route::Rules(Vec::new())),
            )
            .key('r'),
            item(
                "OMP context",
                "Inspect the reading list and handoff.",
                go(Route::Omp),
            )
            .key('o'),
            item(
                "Visual Standards",
                "Review studies, criteria and quality evidence.",
                go(Route::Standards),
            )
            .key('q'),
            item(
                "Reload workspace",
                "Read the current project state again.",
                Action::Refresh,
            )
            .key('\x12'),
        ]);
        let mut page = Page::new(
            "Home",
            format!(
                "Working directory: {}\nResolved root: {}\n{}",
                self.cwd.display(),
                self.root.display(),
                self.summary()
            ),
            items,
        );
        page.more = more;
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
                    "Enter previews a research prompt. Leave optional fields blank to use saved preferences or Biner's defaults.",
                    vec![
                        field("People and how you can reach them", "--reach", "").optional(),
                        field("Problem, idea or observed evidence", "--idea", "").optional(),
                        field("Market", "--market", "").optional(),
                        field("Founder", "--founder", "").optional(),
                        field("Acquisition budget", "--budget", "").optional(),
                        field("Goal", "--goal", "").optional(),
                        choice(
                            "Platform preference",
                            "--platform",
                            "",
                            &["", "open", "web", "ios", "mixed"],
                        )
                        .optional(),
                    ],
                    Invocation::read(&["discover", "--mode", mode]).result(ResultView::Prompt),
                ),
            ));
        }
        items.extend([
            item("Edit discovery preferences", "Set defaults for future research prompts. This updates docs/discovery/PREFERENCES.json, not product decisions.", Form::command("Discovery preferences", "Blank fields keep the current defaults. Review the entered changes before confirming.", vec![
                field("Who you can reach", "--reach", "").optional(), field("Market", "--market", "").optional(),
                field("Founder", "--founder", "").optional(), field("Acquisition budget", "--budget", "").optional(),
                field("Goal", "--goal", "").optional(), choice("Platform", "--platform", "", &["", "open", "web", "ios", "mixed"]).optional(),
            ], Invocation::write(&["discover", "--save-preferences"]).result(ResultView::Prompt))).key('e'),
            item("Prompt Library", "Preview, copy or save task-relevant prompts.", go(Route::Prompts)).key('l'),
            import_item(),
            item("Preview an owner decision", "Review STOP, TEST or BUILD before recording it. A generated recommendation is not approval.", Form::command("Preview owner decision", "Select the actual owner decision. Enter opens a read-only preview.", vec![choice("Owner decision", "--decision", "", &["", "stop", "test", "build"])], Invocation::read(&["import"]).result(ResultView::Imported))),
            item("Start or adopt a project", "Open guided setup or adopt recognized project documents.", go(Route::Setup)),
        ]);
        Page::new(
            "Discovery",
            "Choose the starting point that matches what you know. Research prompts do not approve work or advance a sprint.",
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
                let mut detail = format!(
                    "Target: {target}\nExpected output: {}\nNext: {}",
                    str_at(entry, "expected_output"),
                    str_at(entry, "next_step")
                );
                let required = entries(entry, "inputs")
                    .filter(|input| input["required"] == true)
                    .filter_map(|input| input["key"].as_str())
                    .collect::<Vec<_>>();
                if !required.is_empty() {
                    detail.push_str(&format!("\nRequired context: {}", required.join(", ")));
                }
                let fields = entries(entry, "inputs")
                    .filter_map(|input| {
                        let key = input["key"].as_str()?;
                        let mut field = Field::text(
                            format!("{key} · {}", str_at(input, "description")),
                            "--input",
                            "",
                        );
                        field.input_key = Some(key.into());
                        // The CLI can satisfy required inputs from recorded decisions or live context.
                        field.required = false;
                        Some(field)
                    })
                    .collect::<Vec<_>>();
                let action = if fields.is_empty() {
                    prompt(&["prompts", id])
                } else {
                    Form::command(
                        title,
                        "Blank fields reuse recorded context where available. Enter previews the prompt or lists any required inputs still missing.",
                        fields,
                        Invocation::read(&["prompts", id]).result(ResultView::Prompt),
                    )
                };
                Some(item(title, detail, action))
            })
            .collect::<Vec<_>>();
        let library = "docs/prompts/LIBRARY.json";
        let editor = if super::super::safe(&self.root, library).is_ok_and(|path| path.is_file()) {
            item(
                "Edit project prompt library",
                format!("Open {library} with $VISUAL or $EDITOR."),
                Action::Edit(library.into()),
            )
        } else {
            item(
                "Export an editable prompt library",
                format!("Create {library} without replacing an existing file."),
                Action::Run(
                    Invocation::write(&["prompts", "--export-library", library])
                        .result(ResultView::PromptLibrary),
                ),
            )
        };
        items.push(editor.key('e'));
        let mut page = Page::new(
            "Prompt Library",
            format!(
                "Source: {}\nPreview a prompt before copying or saving it.",
                str_at(&value, "source"),
            ),
            items,
        );
        page.json = Some(value);
        Ok(page)
    }

    fn setup(&self) -> Page {
        let platform = match str_at(&self.state, "platform") {
            "iOS" => "ios",
            "Mixed" => "mixed",
            _ => "web",
        };
        let mut page = Page::new(
            "Project setup",
            format!(
                "Target: {}\nStart with requirements, initialize workflow files, or review documents already in this project.",
                self.root.display()
            ),
            vec![
                item(
                    "Preview guided requirements",
                    "Choose Web, iOS or Mixed and inspect technology and tool requirements.",
                    Form::command(
                        "Guided setup",
                        "Review requirement tables before writing them. Manual needs at least one override. This does not install tools or check provider access.",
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
                    "Preview project initialization",
                    format!(
                        "Review missing workflow files in {}. Existing documents are preserved.",
                        self.root.display()
                    ),
                    Form::command(
                        "Initialize this project",
                        format!(
                            "Target: {}. Leave the name blank to use the existing project or folder name. Enter previews the files.",
                            self.root.display()
                        ),
                        vec![
                            choice("Platform", "--platform", platform, PLATFORMS),
                            field(
                                "Project name",
                                "--name",
                                str_at(&self.state, "project_name"),
                            )
                            .optional(),
                        ],
                        Invocation::read(&["init", "--plan"]).result(confirm("--execute")),
                    ),
                ),
                item(
                    "Preview adoption of existing documents",
                    "Review the recognized project documents and their destinations without assuming a STOP, TEST or BUILD decision.",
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
                        "Leave the source blank only if it can be detected. Biner infers an ID and target when possible. Review all proposed files before applying.",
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
        );
        if self.state["project_state"] == "legacy"
            || self.state["invocation"] == "biner import --existing"
        {
            page.selected = 2;
        }
        page
    }

    fn plan_sprint(&self, previous: Option<&Value>, suggested_id: &str) -> Result<Item> {
        let mut cmd = Invocation::write(&["sprint", "new"]);
        let (title, kind, help, key) = if let Some(sprint) = previous {
            let id = str_at(sprint, "id");
            cmd.args.extend(["--after".into(), id.into()]);
            (
                "Plan next iteration",
                "improvement",
                format!(
                    "After {id}: {}. Set a new goal and first task. No checks carry over.",
                    str_at(sprint, "outcome")
                ),
                'n',
            )
        } else {
            (
                "Plan a new sprint",
                "feature",
                "Choose a small outcome and one task to start. Example: make signup faster / remove the extra step. Add a visual surface for design work.".into(),
                'a',
            )
        };
        let mut fields = vec![
            field("Goal", "--goal", ""),
            field("First task", "--task", ""),
            field("Sprint ID", "", suggested_id),
        ];
        if super::super::project(&self.root)?
            .is_some_and(|p| p.platform == super::super::Platform::Mixed)
        {
            fields.push(choice("Target", "--platform", "", TARGETS));
        }
        fields.extend([
            choice(
                "Sprint kind",
                "--kind",
                kind,
                &[
                    "mvp",
                    "feature",
                    "bug-fix",
                    "improvement",
                    "redesign",
                    "refactor",
                    "custom",
                ],
            ),
            choice("Visual surface", "--surface", "", VISUAL_CHOICES).optional(),
            choice("Task kind", "--task-kind", "", TASK_KINDS).optional(),
            field("Second task", "--task", "").optional(),
            field("Third task", "--task", "").optional(),
            field("How to tell it worked", "--acceptance", "").optional(),
        ]);
        Ok(item(
            title,
            if let Some(sprint) = previous {
                format!("Outcome: {}\n\nCreate a separate plan linked to this sprint. Its tasks and evidence stay intact.", str_at(sprint, "outcome"))
            } else {
                "A sprint is one goal split into small tasks. Save a plan now and start it separately.".into()
            },
            Form::command(title, help, fields, cmd),
        ).key(key))
    }

    fn sprints(&self) -> Result<Page> {
        match str_at(&self.state, "project_state") {
            "empty" | "legacy" => {
                return Ok(Page::new(
                    "Sprints & iterations",
                    "One goal → small tasks → verify → review → iterate.\n\nAfter setup, return here with I. A new plan never starts work automatically.",
                    vec![
                        item(
                            "Set up a project",
                            "A sprint groups tasks around one goal. Preview project initialization or adopt this folder first.",
                            go(Route::Setup),
                        ),
                        item(
                            "Explore an idea first",
                            "Research the problem before choosing a project.",
                            go(Route::Discovery),
                        ),
                        item(
                            "See the full workflow",
                            "Explore each phase without starting work.",
                            go(Route::Map),
                        ),
                    ],
                ));
            }
            "invalid" => {
                return Ok(Page::new(
                    "Sprints & iterations",
                    self.summary(),
                    vec![item(
                        "Inspect project files",
                        "Resolve the workspace issue before planning a sprint.",
                        go(Route::Files),
                    )],
                ));
            }
            _ => {}
        }
        let value = self.query(&["sprint", "list"])?;
        let picking = self.state["action"] == "select sprint";
        let mut items = entries(&value, "sprints")
            .filter_map(|sprint| {
                let id = sprint["id"].as_str()?;
                let (mut detail, done, total) = sprint_summary(sprint);
                let status = str_at(sprint, "status");
                if status == "completed" {
                    detail.insert_str(0, "Open to plan the next iteration.\n\n");
                }
                Some(item(
                    format!("{done}/{total}  {status} · {id}"),
                    detail,
                    go(Route::Sprint(id.into())),
                ))
            })
            .collect::<Vec<_>>();
        let body = if items.is_empty() {
            "No sprints yet. Plan the next delivery increment.".into()
        } else if picking {
            let mut body = "Several sprints need a choice. Open one to review it; opening never changes its status.".to_owned();
            append_values(&mut body, &self.state, "blockers", "Selection needed");
            body
        } else {
            "Choose a sprint to review its current phase, evidence and briefs.".into()
        };
        let mut number = items.len() + 1;
        let mut id = format!("sprint-{number:03}");
        while value["sprints"].as_array().is_some_and(|sprints| {
            sprints
                .binary_search_by(|sprint| str_at(sprint, "id").cmp(&id))
                .is_ok()
        }) {
            number += 1;
            id = format!("sprint-{number:03}");
        }
        let plan = self.plan_sprint(None, &id)?;
        if picking || self.state["project_state"] == "completed" {
            items.push(plan);
        } else {
            items.insert(0, plan);
        }
        let mut page = Page::new(
            if picking {
                "Choose a sprint"
            } else {
                "Sprints & iterations"
            },
            body,
            items,
        );
        let selected = if picking {
            ["active", "paused", "blocked", "planned"]
                .into_iter()
                .find_map(|status| {
                    entries(&value, "sprints")
                        .find(|sprint| sprint["status"] == status)
                        .and_then(|sprint| sprint["id"].as_str())
                })
        } else {
            self.state["sprint_id"].as_str()
        };
        if let Some(id) = selected
            && let Some(index) = page.items.iter().position(|item| {
                matches!(&item.action, Some(Action::Open(Route::Sprint(candidate))) if candidate == id)
            })
        {
            page.selected = index;
        }
        page.json = Some(value);
        Ok(page)
    }

    fn sprint(&self, id: &str) -> Result<Page> {
        let value = self.query(&["sprint", "show", id])?;
        let sprint = &value["sprint"];
        let status = str_at(sprint, "status");
        let phase = str_at(sprint, "phase");
        let current = self.state["sprint_id"].as_str() == Some(id);
        let active_conflict = status == "active" && self.state["project_state"] == "conflict";
        let mut items = Vec::new();
        if status == "completed" {
            let suggested = format!("{}-next", &id[..id.len().min(75)]);
            items.push(self.plan_sprint(Some(sprint), &suggested)?);
        } else if status == "planned" {
            items.push(item("Start this sprint", "Explicitly select this planned sprint. Current conflicts and prerequisites are still checked.", write(&["sprint", "start", id])));
        } else if status == "paused" {
            items.push(item("Resume selected sprint", "Resume this exact sprint if it is eligible; the CLI checks for an active sprint and missing evidence.", write(&["sprint", "resume", id])));
        } else if status == "blocked" {
            items.push(item("Resolve this sprint's blocker", "Record how the blocker was resolved before resuming. The CLI still checks prerequisites.", Form::command("Resolve sprint blocker", "Only record a resolution after it has happened.", vec![field("Resolution note", "--resolved", "")], Invocation::write(&["sprint", "resume", id]))));
        } else if active_conflict {
            items.push(item("Keep this sprint active", "Explicitly choose this sprint. The competing active sprints will be paused, not discarded.", Action::Form(Form::new("Resolve conflicting active sprints", format!("Type {id} to keep this sprint active and pause the competing active sprints."), vec![field("Sprint ID", "", "")], FormTarget::ConfirmExact { id: id.into(), invocation: Invocation::write(&["sprint", "resume", id, "--resolve"]) }))));
        } else if status == "active" && current {
            match phase {
                "references" => items.push(item("Choose and pin references", "Use real images for each affected surface.", go(Route::References(Vec::new())))),
                "design" | "prototype" | "audit" => items.push(item("Review design handoff", "Inspect the current design state; approval remains a separate owner decision.", go(Route::Design))),
                "development" => items.push(item("Open current brief", "Inspect the selected brief and its evidence.", go(Route::Task))),
                "qa" | "review" | "release" => items.push(item("Review quality evidence", "Inspect preflight, human review and review history. This does not execute delivery.", go(Route::Standards))),
                _ => {}
            }
        }
        if current && status == "active" && matches!(phase, "review" | "release") {
            items.push(item(
                "Return to QA",
                "Record why QA must be repeated. Accepted briefs stay accepted.",
                Form::command(
                    "Reopen QA",
                    "Describe why QA needs to be repeated before confirming the change.",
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
                    format!("Review {phase} outcome"),
                    "Use observed evidence or an explicit owner decision. The workflow checks phase requirements again on confirmation.",
                    fields,
                    invocation,
                )
            };
            let label = match phase {
                "references" => "Complete reference selection",
                "design" => "Record design outcome",
                "prototype" => "Record prototype outcome",
                "audit" => "Record audit outcome",
                "qa" => "Record QA verification",
                _ => "Record release review",
            };
            let detail = if phase == "qa" {
                "Record the check that actually ran. Only passing QA can move the sprint to review."
            } else {
                "Request the next phase. The workflow checks its prerequisites; this does not execute delivery."
            };
            items.push(item(label, detail, action));
        }
        if !active_conflict && status == "active" && matches!(phase, "review" | "release") {
            items.push(item("Close sprint with a recorded outcome", "Record what happened, including closure without publication. No upload, deployment or submission is run.", Form::command("Close sprint", "Review the outcome before confirming. Closure requires passing, current QA evidence.", vec![field("Closure outcome", "--outcome", "")], Invocation::write(&["sprint", "complete", id]))));
        }
        if status == "active" && !active_conflict {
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
                    "Describe what prevents work from continuing before confirming the change.",
                    vec![field("Blocker", "--reason", "")],
                    Invocation::write(&["sprint", "block", id]),
                ),
            ));
        }
        if matches!(status, "active" | "paused" | "planned")
            && !active_conflict
            && let Some((index, task)) = entries(sprint, "tasks")
                .enumerate()
                .find(|(_, task)| task["status"] != "verified")
        {
            let number = format!("{:02}", index + 1);
            items.push(item(
                format!("Revise task {number}"),
                format!("Replace the unfinished brief for “{}”. Its previous check will be cleared. Accepted work stays intact.", str_at(task, "title")),
                Form::command("Revise unfinished task", "Write the full replacement brief. This clears the check for this task only.", vec![
                    field("Task title", "--title", str_at(task, "title")),
                    field("New brief", "--brief", ""),
                ], Invocation::write(&["sprint", "replan", id, "--task", &number])),
            ));
        }
        items.push(item(
            "Read sprint spec",
            "Review the goal, scope, delivery order and acceptance criteria.",
            Action::File(PathBuf::from("docs/sprints").join(id).join("SPEC.md")),
        ));
        for (index, task) in entries(sprint, "tasks").enumerate() {
            if let Some(path) = task["file"].as_str() {
                let path = if path.starts_with("docs/") {
                    PathBuf::from(path)
                } else {
                    PathBuf::from("docs/sprints").join(id).join(path)
                };
                let mut detail = task_details(task);
                detail.push_str(&format!("\nBrief: {}", path.display()));
                items.push(item(
                    format!(
                        "{:02} · {} · {}",
                        index + 1,
                        str_at(task, "title"),
                        task_status(task)
                    ),
                    detail,
                    Action::File(path),
                ));
            }
        }
        if let Some(path) = sprint["qa"]["evidence"].as_str() {
            items.push(item(
                "Read QA evidence",
                format!("Open {path} as text. Reading it does not revalidate the recorded result."),
                Action::File(path.into()),
            ));
        }
        items.push(item(
            "Inspect recorded sprint JSON",
            "Read the sprint record and task history.",
            Action::Json,
        ));
        let mut body = sprint_details(sprint);
        if current {
            append_values(&mut body, &self.state, "blockers", "Blocker");
            append_values(&mut body, &self.state, "evidence_gaps", "Evidence gap");
            append_text(&mut body, &self.state, "action", "Next");
        } else if active_conflict {
            body.push_str("\nResolve the competing active sprints before advancing.");
        }
        append_proof(&mut body, &sprint["qa"], "QA evidence");
        let mut page = Page::new(format!("Sprint {id}"), body, items);
        page.json = Some(value);
        Ok(page)
    }

    fn task(&self) -> Result<Page> {
        let value = self.query(&["task", "show"])?;
        let task = &value["task"];
        let mut items = Vec::new();
        if let Some(path) = value["file"].as_str() {
            items.push(item(
                "Read current brief",
                format!("Open the full Markdown brief: {path}"),
                Action::File(path.into()),
            ));
        }
        let development = self.state["phase"] == "development";
        if development && task["status"] == "todo" {
            items.push(item(
                "Start current brief",
                "Explicitly start only the current brief once its prerequisites pass.",
                write(&["task", "start"]),
            ));
        }
        if development && task["status"] == "doing" {
            items.push(item("Record verification", "Attach the command, evidence file, observed outcome and actual exit code. This does not run the command.", Form::command("Record task verification", "Report the actual exit code, including failures. Use an existing workspace-relative evidence file.", evidence_fields(), Invocation::write(&["task", "verify"]))));
            let accept = "Accept verified work";
            items.push(match task["result"]["exit_code"].as_i64() {
                Some(0) => item(
                    accept,
                    "The recorded check passed. Evidence and dependencies are rechecked before acceptance.",
                    write(&["task", "accept"]),
                ),
                Some(_) => Item::disabled(accept, "The recorded check failed. Fix the problem, rerun the check and record the new result."),
                None => Item::disabled(accept, "Record a passing check and attach its evidence first."),
            });
        }
        if let Some(path) = task["result"]["evidence"].as_str() {
            items.push(item(
                "Read verification evidence",
                format!("Open {path} as text. Reading it does not accept the brief."),
                Action::File(path.into()),
            ));
        }
        items.push(item(
            "OMP context",
            "Review the selected files and handoff for this brief.",
            go(Route::Omp),
        ));
        items.push(item(
            "Inspect task JSON",
            "Read the task record and evidence metadata.",
            Action::Json,
        ));
        let mut body = task_details(task);
        append_values(&mut body, &self.state, "blockers", "Blocker");
        append_values(&mut body, &self.state, "evidence_gaps", "Evidence gap");
        append_text(&mut body, &self.state, "phase", "Sprint phase");
        append_text(&mut body, &self.state, "action", "Next");
        if let Some(brief) = value["brief"].as_str() {
            body.push_str("\n\n");
            body.push_str(brief);
        }
        let title = format!(
            "Brief {} · {}",
            str_at(&self.state, "task_id"),
            str_at(task, "title")
        );
        let mut page = Page::new(title, body, items);
        page.json = Some(value);
        Ok(page)
    }

    pub(super) fn result_page(&self, mut invocation: Invocation, response: Response) -> Page {
        let command = invocation
            .args
            .first()
            .map_or("action", String::as_str)
            .to_owned();
        let (title, text) = result_content(&invocation, &response, &self.root);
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
                    let (label, detail, applicable) = plan_action(&response.value);
                    if entries(&response.value, "tables")
                        .any(|table| table["status"] == "protected")
                    {
                        let mut replace = invocation.clone();
                        replace.args.push("--replace".into());
                        items.push(item(
                            "Preview table replacements",
                            "Review which existing requirement tables would change. This preview does not write files.",
                            Action::Run(replace),
                        ));
                    }
                    if applicable && !matches!(digest, Some(None)) {
                        invocation.args.retain(|arg| arg != "--plan");
                        invocation.args.push(flag.into());
                        if let Some(Some((flag, digest))) = digest {
                            invocation.args.extend([flag.into(), digest.into()]);
                        }
                        invocation.mutation = true;
                        // The workflow init command does not accept --revision. The page guard still checks it.
                        invocation.revision = command != "init";
                        invocation.result = ResultView::Plain;
                        items.push(item(label, detail, Action::Run(invocation)));
                    }
                }
                ResultView::Imported => {
                    let has_decision = has_option(&invocation, "--decision");
                    let has_conflict = has_option(&invocation, "--conflict");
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
                        items.push(item(
                            if existing { "Apply document adoption" } else { "Apply reviewed import" },
                            "Confirm the displayed file and decision changes. Biner rechecks the preview digest before writing.",
                            Action::Run(apply),
                        ));
                    }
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
                    if has_conflicting_file && !has_conflict {
                        fields.push(
                            choice("File conflicts", "--conflict", "", &["", "keep", "replace"])
                                .optional(),
                        );
                    }
                    if !has_option(&invocation, "--field-conflict")
                        && entries(&response.value, "fields")
                            .any(|field| field["status"] == "conflict")
                    {
                        fields.push(
                            choice(
                                "Field conflicts",
                                "--field-conflict",
                                "",
                                &["", "keep", "replace"],
                            )
                            .optional(),
                        );
                    }
                    if !fields.is_empty() {
                        items.push(item(
                            "Review choices and preview again",
                            "Choose the actual owner decision and resolve any conflicting destinations or recorded fields.",
                            Form::command(
                                "Review import choices",
                                "Keep preserves recorded content. Replace uses the incoming content. Enter opens a new preview without writing.",
                                fields,
                                invocation,
                            ),
                        ));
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
        if response.success && command == "init" && response.value["applied"] == true {
            items.push(item(
                "Open sprints & iterations",
                "Review your project and plan a sprint.",
                go(Route::Sprints),
            ));
        }
        if matches!(command.as_str(), "sprint" | "task") {
            let sprint = response.value["sprint"]["id"]
                .as_str()
                .or_else(|| self.state["sprint_id"].as_str());
            if let Some(id) = sprint
                && (response.value["sprint"].is_object() || response.value["task"].is_object())
            {
                items.push(item(
                    if response.value["sprint"]["status"] == "completed" {
                        "Review outcome & plan next iteration"
                    } else {
                        "Open sprint"
                    },
                    "Review the recorded phase and the next available actions.",
                    go(Route::Sprint(id.into())),
                ));
            }
        }
        let mut page = Page::new(title, text, items);
        page.json = Some(response.value);
        page.copy = copy;
        page.guard = Some(self.guard());
        page.compact_details = !(response.success
            && !page.items.is_empty()
            && matches!(command.as_str(), "sprint" | "task"));
        page
    }
}

fn import_item() -> Item {
    item(
        "Preview a HANDOFF.md import",
        "Review destinations, imported fields and conflicts before recording a STOP, TEST or BUILD decision.",
        Form::command(
            "Preview handoff import",
            "Use a workspace-relative Markdown path. Enter reads and validates it; commands inside the handoff are not run.",
            vec![field("Handoff Markdown path", "", "HANDOFF.md")],
            Invocation::read(&["import"]).result(ResultView::Imported),
        ),
    )
}

fn evidence_fields() -> Vec<Field> {
    vec![
        field("Command that ran", "--command", ""),
        field("Evidence file (workspace-relative)", "--evidence", ""),
        field("Observed outcome", "--outcome", ""),
        field("Actual exit code", "--exit-code", ""),
    ]
}

fn has_option(invocation: &Invocation, flag: &str) -> bool {
    invocation.args.iter().any(|arg| {
        arg == flag
            || arg
                .strip_prefix(flag)
                .is_some_and(|value| value.starts_with('='))
    })
}

fn append_text(body: &mut String, value: &Value, key: &str, label: &str) {
    use std::fmt::Write as _;
    if let Some(text) = value[key].as_str().filter(|text| !text.is_empty()) {
        let _ = write!(body, "\n{label}: {text}");
    }
}

fn append_values(body: &mut String, value: &Value, key: &str, label: &str) {
    use std::fmt::Write as _;
    for text in entries(value, key).filter_map(Value::as_str) {
        let _ = write!(body, "\n{label}: {text}");
    }
}

fn append_proof(body: &mut String, proof: &Value, label: &str) {
    use std::fmt::Write as _;
    if let Some(code) = proof["exit_code"].as_i64() {
        let status = if code == 0 {
            "Passed when recorded"
        } else {
            "Failed"
        };
        let _ = write!(body, "\n{label}: {status} (exit {code})");
        append_text(body, proof, "command", "Command");
        append_text(body, proof, "evidence", "Evidence file");
        append_text(body, proof, "outcome", "Observed outcome");
    }
}

fn sprint_details(sprint: &Value) -> String {
    sprint_summary(sprint).0
}

fn sprint_summary(sprint: &Value) -> (String, usize, usize) {
    use std::fmt::Write as _;
    let tasks = entries(sprint, "tasks");
    let mut total = 0;
    let mut accepted = 0;
    let mut next = None;
    for task in tasks {
        total += 1;
        if task["status"] == "verified" {
            accepted += 1;
        } else if next.is_none() {
            next = Some((total, str_at(task, "title")));
        }
    }
    let mut body = format!(
        "Status: {} · Phase: {}\nTarget: {} · {accepted}/{total} briefs accepted",
        str_at(sprint, "status"),
        str_at(sprint, "phase"),
        str_at(sprint, "platform")
    );
    append_text(&mut body, sprint, "kind", "Sprint kind");
    if let Some((index, title)) = next {
        let _ = write!(body, "\nNext unfinished brief: {index:02} · {title}");
    }
    if sprint["status"] == "blocked"
        && let Some(reason) = entries(sprint, "history").last().and_then(Value::as_str)
    {
        let _ = write!(body, "\nRecorded blocker: {reason}");
    }
    append_text(&mut body, sprint, "outcome", "Closure outcome");
    if sprint["status"] == "completed" {
        body.push_str("\nClosure does not confirm publication.");
    }
    (body, accepted, total)
}

fn task_status(task: &Value) -> &str {
    match str_at(task, "status") {
        "todo" => "Not started",
        "doing" => "In progress",
        "verified" => "Accepted",
        other => other,
    }
}

fn task_details(task: &Value) -> String {
    use std::fmt::Write as _;
    let mut body = format!("Status: {}", task_status(task));
    append_text(&mut body, task, "kind", "Brief kind");
    let dependencies = entries(task, "depends_on")
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    if !dependencies.is_empty() {
        let _ = write!(body, "\nRequires briefs: {}", dependencies.join(", "));
    }
    if task["result"].is_object() {
        append_proof(&mut body, &task["result"], "Recorded verification");
    } else if task["evidence"].is_string() {
        append_text(
            &mut body,
            task,
            "evidence",
            "Narrative evidence (no recorded command)",
        );
    } else {
        body.push_str("\nNo verification recorded.");
    }
    body
}

fn plan_action(value: &Value) -> (&'static str, &'static str, bool) {
    if value["diff"].is_array() {
        (
            "Apply preset changes",
            "Confirm the rule changes against the preview digest. Mandatory project rules remain protected.",
            value["conflict"] != true && entries(value, "diff").next().is_some(),
        )
    } else if value["tables"].is_array() {
        (
            "Write reviewed requirement tables",
            "Create or replace only the listed tables. This does not install tools or change project execution settings.",
            entries(value, "tables")
                .any(|table| matches!(str_at(table, "status"), "create" | "replace")),
        )
    } else if value["previous"].is_string() && value["target"].is_string() {
        (
            "Change reference storage setting",
            "Update the workspace setting. Originals, pins and cache stay in place; nothing is transferred.",
            value["changed"] == true,
        )
    } else if value["changes"].is_array() && value["source"].is_string() {
        (
            "Apply legacy migration",
            "Create the listed files from the selected source. Biner rechecks the preview digest and destination conflicts.",
            value["blocked"] != true,
        )
    } else if value["root"].is_string() && value["files"].is_array() {
        (
            "Create project workflow files",
            "Create only the listed missing files in this workspace. Existing documents will not be replaced.",
            entries(value, "files").next().is_some(),
        )
    } else if value["entries"].is_array() {
        (
            "Recover interrupted changes",
            "Resume the listed pending changes after rechecking the preview digest and any external edits.",
            true,
        )
    } else {
        (
            "Apply reviewed plan",
            "Confirm the displayed changes. Back leaves the plan unapplied.",
            true,
        )
    }
}

fn result_content(invocation: &Invocation, response: &Response, root: &Path) -> (String, String) {
    use std::fmt::Write as _;
    let value = &response.value;
    let mut args = invocation.args.iter().map(String::as_str);
    let command = args.next().unwrap_or("action");
    let subcommand = args.next().unwrap_or("");
    let target = root.display();
    match (command, subcommand) {
        ("discover", "--setup") if value["tables"].is_array() => {
            let applied = value["applied"] == true;
            let mut body = format!(
                "Target: {target}\nPlatform: {} · Preset: {}\n\nRequirement tables",
                str_at(value, "platform"),
                str_at(value, "preset"),
            );
            for table in entries(value, "tables") {
                let status = match str_at(table, "status") {
                    "protected" => "Keep existing",
                    "create" if applied => "Created",
                    "replace" if applied => "Replaced",
                    "create" => "Create",
                    "replace" => "Replace",
                    _ => "Unchanged",
                };
                let _ = write!(body, "\n{status} · {}", str_at(table, "path"));
            }
            if entries(value, "requirements").next().is_some() {
                body.push_str("\n\nSelected requirements");
            }
            for row in entries(value, "requirements") {
                let _ = write!(
                    body,
                    "\n{} · {} · {} — {}\n  Lookup: {}. {}",
                    str_at(row, "table"),
                    str_at(row, "target"),
                    str_at(row, "name"),
                    str_at(row, "detail"),
                    str_at(row, "installed"),
                    str_at(row, "check"),
                );
            }
            body.push_str("\n\nNo tools installed or provider access checked.");
            append_text(&mut body, value, "next", "Next");
            (
                if applied {
                    "Requirements confirmed"
                } else {
                    "Preview · Requirements"
                }
                .into(),
                body,
            )
        }
        ("import", _) if value["files"].is_array() => import_result(value, root),
        ("workspace", "migrate") if value["changes"].is_array() => {
            let applied = value["applied"] == true;
            let blocked = value["blocked"] == true;
            let mut body = format!("Target: {target}\nLegacy spec: {}", str_at(value, "source"));
            append_values(&mut body, value, "conflicts", "Existing destination");
            append_values(&mut body, value, "briefs", "Source brief");
            for change in entries(value, "changes") {
                append_text(
                    &mut body,
                    change,
                    "file",
                    if applied && !blocked {
                        "Created"
                    } else {
                        "Proposed file"
                    },
                );
            }
            append_text(&mut body, value, "approval_digest", "Approval digest");
            let title = if blocked {
                body.push_str("\n\nGo back and choose a different sprint ID or resolve the existing paths before previewing again.");
                "Migration blocked"
            } else if applied {
                "Migration applied"
            } else {
                "Preview · Legacy migration"
            };
            (title.into(), body)
        }
        ("workspace", "recover") if value["entries"].is_array() => {
            let applied = value["applied"] == true;
            let mut body = format!("Target: {target}\nInterrupted changes");
            for entry in entries(value, "entries") {
                let label = if entry["after"].is_null() {
                    "Remove"
                } else if entry["before"].is_null() {
                    "Create"
                } else {
                    "Replace"
                };
                let _ = write!(body, "\n{label} · {}", str_at(entry, "path"));
            }
            append_text(&mut body, value, "approval_digest", "Approval digest");
            (
                if applied {
                    "Recovery completed"
                } else {
                    "Preview · Recovery"
                }
                .into(),
                body,
            )
        }
        ("rules", "preset") if value["diff"].is_array() => preset_result(value, root),
        ("refs", "storage") if value["changed"].is_boolean() => {
            let mut body = format!(
                "Target: {target}\n{} → {}",
                str_at(value, "previous"),
                str_at(value, "target")
            );
            append_text(&mut body, value, "prefix", "R2 prefix");
            body.push_str("\nOriginals, pins and cache stay in place. No data transfer.");
            let title = if value["changed"] == false {
                "Storage unchanged"
            } else if value["executed"] == true {
                "Storage setting changed"
            } else {
                "Preview · Reference storage"
            };
            (title.into(), body)
        }
        ("refs", "preview") if value["images"].is_array() => reference_result(value),
        ("quality", "show" | "preflight") if value["surfaces"].is_array() => {
            let preflight = subcommand == "preflight";
            let title = match (preflight, response.success) {
                (true, true) => "Quality preflight",
                (true, false) => "Quality preflight needs attention",
                _ => "Quality review status",
            };
            (title.into(), quality_result(value, preflight))
        }
        ("sprint", _) if value["sprint"].is_object() => {
            let sprint = &value["sprint"];
            let mut body = sprint_details(sprint);
            append_proof(&mut body, &sprint["qa"], "QA evidence");
            let id = str_at(sprint, "id");
            let title = if value["failed"] == true {
                body.push_str("\n\nQA evidence was recorded, but the check failed. Fix the issue, rerun the check and record the new result.");
                format!("QA check failed · {id}")
            } else {
                match subcommand {
                    "new" => {
                        body.push_str(
                            "\n\nThe plan is saved. Starting the sprint is a separate action.",
                        );
                        format!("Sprint planned · {id}")
                    }
                    "complete" => format!("Sprint closed · {id}"),
                    _ => format!("Sprint {id} · {}", str_at(sprint, "phase")),
                }
            };
            (title, body)
        }
        ("task", _) if value["task"].is_object() => {
            let task = &value["task"];
            let mut body = task_details(task);
            append_text(&mut body, value, "phase", "Sprint phase");
            let title = if value["failed"] == true {
                body.push_str("\n\nVerification was recorded but did not pass. Fix the issue, rerun the check and record the new result before accepting.");
                "Task check failed"
            } else {
                match subcommand {
                    "start" => "Brief started",
                    "verify" => {
                        body.push_str("\n\nAccepting this brief is a separate action.");
                        "Verification recorded"
                    }
                    "accept" => "Brief accepted",
                    _ => "Task result",
                }
            };
            (format!("{title} · {}", str_at(task, "title")), body)
        }
        ("init", _) if value["files"].is_array() => {
            let applied = value["applied"] == true;
            let mut body = format!("Target: {target}");
            append_text(&mut body, value, "platform", "Platform");
            if entries(value, "files").next().is_none() {
                body.push_str("\nNo workflow files are missing.");
            } else {
                append_values(
                    &mut body,
                    value,
                    "files",
                    if applied { "Created" } else { "Create" },
                );
            }
            body.push_str("\nExisting documents are preserved.");
            (
                if applied {
                    "Project initialized"
                } else {
                    "Preview · Project initialization"
                }
                .into(),
                body,
            )
        }
        _ if response.success => {
            let mut body = if value["preferences_saved"] == true {
                "Discovery defaults saved to docs/discovery/PREFERENCES.json.\n\n".to_owned()
            } else if value["prompt"].is_string() {
                "Prompt ready. Copy the text or save it to a new workspace file.\n\n".to_owned()
            } else {
                String::new()
            };
            append_text(&mut body, value, "output", "Output file");
            if !body.is_empty() && !body.ends_with("\n\n") {
                body.push_str("\n\n");
            }
            body.push_str(&response.message());
            (format!("Result · {command}"), body)
        }
        _ => {
            let mut body = response.message();
            if value["text"].as_str().is_none() {
                for blocker in entries(value, "blockers").filter_map(Value::as_str) {
                    if !body.contains(blocker) {
                        let _ = write!(body, "\nBlocker: {blocker}");
                    }
                }
            }
            if entries(value, "missing_inputs").next().is_some() {
                body.push_str("\n\nGo back to supply missing inputs or restore the required workspace context.");
                (
                    format!("Prompt unavailable · {}", str_at(value, "id")),
                    body,
                )
            } else {
                let _ = write!(
                    body,
                    "\n\nWorkspace: {target}\nGo back to review the inputs or workspace state before retrying."
                );
                (
                    format!("Action failed · {command} ({})", response.status),
                    body,
                )
            }
        }
    }
}

fn import_result(value: &Value, root: &Path) -> (String, String) {
    use std::fmt::Write as _;
    let mut body = format!("Target: {}", root.display());
    append_text(
        &mut body,
        value,
        "declared_decision",
        "Handoff recommendation (unapproved)",
    );
    append_text(&mut body, value, "decision", "Effective owner decision");
    append_values(&mut body, value, "blockers", "Resolve before applying");
    let applied = value["applied"] == true;
    if entries(value, "files").next().is_some() {
        body.push_str("\n\nFiles");
    }
    for file in entries(value, "files") {
        let destination = str_at(file, "destination");
        let source = str_at(file, "source");
        let _ = write!(body, "\n{} · {destination}", str_at(file, "status"));
        if source != destination {
            let _ = write!(body, " ← {source}");
        }
    }
    if entries(value, "fields").next().is_some() {
        body.push_str("\n\nDecision fields");
    }
    for field in entries(value, "fields") {
        let _ = write!(
            body,
            "\n{} · {}",
            str_at(field, "status"),
            str_at(field, "field")
        );
        append_text(&mut body, &field["values"], "recorded", "  Recorded");
        append_text(&mut body, &field["values"], "incoming", "  Incoming");
    }
    if !applied {
        body.push_str(
            "\n\nApplying can update docs/discovery/DECISIONS.json and the listed destinations.",
        );
    }
    append_text(&mut body, value, "next", "Next");
    append_values(&mut body, value, "open_fields", "Open decision");
    append_text(&mut body, value, "digest", "Preview digest");
    (
        if applied {
            "Import confirmed"
        } else {
            "Preview · Document import"
        }
        .into(),
        body,
    )
}

fn preset_result(value: &Value, root: &Path) -> (String, String) {
    use std::fmt::Write as _;
    let name = str_at(value, "name");
    let mut body = format!("Target: {}\nPreset: {name}", root.display());
    if value["conflict"] == true {
        body.push_str("\nMandatory rule conflict. Nothing can be applied from this preview.");
    } else if entries(value, "diff").next().is_none() {
        body.push_str("\nNo changes needed.");
    }
    for change in entries(value, "diff") {
        let _ = write!(
            body,
            "\n\n{} · {}",
            str_at(change, "operation"),
            str_at(change, "id")
        );
        append_text(&mut body, change, "reason", "Reason");
        for (label, path, state, scope) in [
            ("Before", "before_path", "before_enabled", "before_scope"),
            ("After", "after_path", "after_enabled", "after_scope"),
        ] {
            if let Some(path) = change[path].as_str() {
                let enabled = if change[state] == true {
                    "enabled"
                } else {
                    "disabled"
                };
                let scope = &change[scope];
                let tasks = entries(scope, "task_kinds")
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                let _ = write!(
                    body,
                    "\n{label}: {path} · {enabled} · {} · {}",
                    str_at(scope, "platform"),
                    tasks.join(", ")
                );
                if scope["mandatory"] == true {
                    body.push_str(" · mandatory");
                }
                append_values(&mut body, scope, "capabilities", "  Capability");
            } else {
                let _ = write!(body, "\n{label}: not present");
            }
        }
        if change["source_changed"] == true && change["before_path"].is_string() {
            body.push_str("\nMarkdown or scope differs.");
        }
    }
    append_text(&mut body, value, "approval_digest", "Approval digest");
    let title = if value["applied"] == true {
        "Preset applied"
    } else {
        "Preview · Preset diff"
    };
    (title.into(), body)
}

fn reference_result(value: &Value) -> (String, String) {
    use std::fmt::Write as _;
    let mut body = if value["opened"] == true {
        "Offline gallery opened. Local paths:".to_owned()
    } else if entries(value, "images").next().is_some() {
        "Verified local paths:".to_owned()
    } else if entries(value, "unavailable").next().is_some() {
        "No requested images are available offline.".to_owned()
    } else {
        "No references selected. Choose a reference or a direction for the current surface."
            .to_owned()
    };
    for image in entries(value, "images") {
        let _ = write!(
            body,
            "\n{} v{} · {}",
            str_at(image, "id"),
            image["version"],
            str_at(image, "path")
        );
    }
    for image in entries(value, "unavailable") {
        let id = str_at(image, "id");
        let version = image["version"]
            .as_u64()
            .map_or_else(String::new, |v| format!(" v{v}"));
        let _ = write!(
            body,
            "\nUnavailable · {id}{version}: {}",
            str_at(image, "reason")
        );
    }
    if entries(value, "unavailable").next().is_some() {
        body.push_str(
            "\nRestore the original to cache or explicitly sync the affected version, then retry.",
        );
    }
    append_text(
        &mut body,
        value,
        "viewer_error",
        "Cannot open gallery; use the local paths above",
    );
    let title = if value["failed"] == true {
        "Reference preview needs attention"
    } else {
        "Reference preview"
    };
    (title.into(), body)
}

fn quality_result(value: &Value, preflight: bool) -> String {
    use std::fmt::Write as _;
    let mut body = if preflight {
        "Checks evidence readiness only. No owner review was recorded.".to_owned()
    } else {
        "Current assessment and recorded review history.".to_owned()
    };
    for surface in entries(value, "surfaces") {
        let _ = write!(
            body,
            "\n\n{} · {}\n{}",
            str_at(surface, "title"),
            str_at(surface, "status"),
            str_at(surface, "reason")
        );
        for variant in entries(surface, "variants") {
            if let Some(id) = variant["id"].as_str() {
                let _ = write!(
                    body,
                    "\n  {id} · {}: {}",
                    str_at(variant, "status"),
                    str_at(variant, "reason")
                );
            }
            let target = &variant["target"]["input"];
            append_text(&mut body, target, "source", "  Target");
            if let [width, height] = target["size"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                let _ = write!(body, "\n  Size: {width} × {height}");
            }
            append_text(&mut body, target, "locale", "  Locale");
            append_text(&mut body, target, "figma_revision", "  Figma revision");
            append_text(&mut body, &target["build"], "id", "  Build");
            append_text(&mut body, &target["apple"], "device", "  Device");
            for file in entries(&variant["target"], "files") {
                append_text(&mut body, file, "path", "  Evidence");
            }
        }
        if !preflight {
            if entries(surface, "history").next().is_none() {
                body.push_str("\n  No reviews recorded.");
            }
            for review in surface["history"].as_array().into_iter().flatten().rev() {
                let kind = if review["practice"] == true {
                    "Practice"
                } else {
                    "Owner review"
                };
                let _ = write!(
                    body,
                    "\n  {kind} · {} · {}",
                    str_at(review, "decision"),
                    str_at(review, "reviewer")
                );
                append_text(&mut body, review, "variant", "  Variant");
                append_text(&mut body, &review["evidence"], "path", "  Evidence");
                append_text(&mut body, review, "note", "  Note");
            }
        }
    }
    body
}
