use super::*;

const RULE_TASKS: &[&str] = &[
    "",
    "discovery",
    "setup",
    "planning",
    "figma-design",
    "figma-audit",
    "ui",
    "logic",
    "export",
    "bug-fix",
    "qa",
    "release",
];
const RULE_PLATFORMS: &[&str] = &["", "web", "ios", "mixed"];

impl App {
    pub(super) fn rules(&self, filters: &[String]) -> Result<Page> {
        let mut args = vec!["rules", "list"];
        args.extend(filters.iter().map(String::as_str));
        let value = self.query(&args)?;
        let mut items = Vec::new();
        for rule in entries(&value, "rules") {
            let Some(id) = rule["id"].as_str() else {
                continue;
            };
            let enabled = rule["enabled"].as_bool().unwrap_or(true);
            let state = if rule["mandatory"].as_bool() == Some(true) {
                "required"
            } else if enabled {
                "on"
            } else {
                "off"
            };
            items.push(item(
                format!(
                    "{} / {} [{state}]",
                    str_at(rule, "category"),
                    str_at(rule, "name")
                ),
                format!(
                    "ID: {id}\nPath: {}\nScope: {} / {}",
                    str_at(rule, "path"),
                    rule["task_kinds"],
                    rule["platform"]
                ),
                go(Route::Rule(id.into(), enabled)),
            ));
        }
        let empty = items.is_empty();
        items.extend([
            item("Search and filter rules", "Filter by text, category, task or platform. Leave all fields empty to clear filters.", Action::Form(Form::new("Filter rules", "Filters change this view only. They do not change rules or sprint state.", vec![
                field("Search text", "--search", "").optional(), field("Category", "--category", "").optional(),
                choice("Task kind", "--task", "", RULE_TASKS).optional(), choice("Platform", "--platform", "", RULE_PLATFORMS).optional(),
            ], FormTarget::RulesFilter))).key('/'),
            item("Add a rule", "Create a scoped rule from a Markdown file. Existing rule IDs are never overwritten.", Form::command("New custom rule", "Set a stable ID and provide the Markdown body in a file. Use all for an intentional all-task rule.", vec![
                field("Rule ID", "", ""), field("Name", "--name", ""), field("Category", "--category", "General"),
                field("Task kind or all", "--task", "all"), field("Another task kind", "--task", "").optional(),
                choice("Platform", "--platform", "all", &["all", "web", "ios", "mixed"]), field("Markdown body file", "--file", ""),
            ], Invocation::write(&["rules", "new"]))).key('a'),
            item("Save a rule preset", "Capture the current rule bodies, scopes and switches in an independent named snapshot.", Form::command("Save rules preset", "Existing names are preserved. Choose a new name for a different snapshot.", vec![field("Preset name", "", "")], Invocation::write(&["rules", "preset", "save"]))).key('s'),
            item("Browse rule presets", "Inspect or preview applying a named snapshot.", go(Route::Presets)),
            item("Preview rule resolution", "See what OMP should read or skip for the live task or a what-if selection.", Form::command("What-if rule resolution", "Leave the fields empty to use current context. This does not change the sprint.", vec![
                choice("Task kind", "--task", "", RULE_TASKS).optional(), choice("Platform", "--platform", "", RULE_PLATFORMS).optional(),
                field("Capability", "--capability", "").optional(),
            ], Invocation::read(&["rules", "resolve"]).result(ResultView::Prompt))),
        ]);
        Ok(Page::new(
            "Rules Library",
            if empty {
                "No matching rules. Clear filters or add a project rule."
            } else {
                "Open a rule to read its Markdown. Space toggles an optional rule on its detail page."
            },
            items,
        ))
    }

    pub(super) fn rule(&self, id: &str, previous_enabled: bool) -> Result<Page> {
        let value = self.query(&["rules", "preview", id])?;
        let rule = if value["rule"].is_object() {
            &value["rule"]
        } else {
            &value
        };
        let enabled = rule["enabled"].as_bool().unwrap_or(previous_enabled);
        let name = rule["name"].as_str().unwrap_or(id);
        let body = value["markdown"]
            .as_str()
            .or_else(|| value["text"].as_str())
            .unwrap_or("No Markdown returned.");
        let mut items = vec![
            item("Edit in your editor", "Opens $VISUAL or $EDITOR outside raw mode. Invalid edits are rejected by the rule command.", Action::Run(Invocation::write(&["rules", "edit", id]).external(External::Editor))).key('e'),
        ];
        if rule["mandatory"].as_bool() == Some(true) {
            items.push(Item::disabled(
                "Toggle rule",
                "Mandatory workspace policy cannot be switched off.",
            ));
        } else {
            items.insert(
                0,
                item(
                    if enabled {
                        "Disable rule"
                    } else {
                        "Enable rule"
                    },
                    "Space or Enter changes enablement for this project only.",
                    write(&["rules", if enabled { "disable" } else { "enable" }, id]),
                )
                .key(' '),
            );
        }
        items.push(item(
            "Delete this rule…",
            "Requires entering the exact rule ID. Esc cancels without removing anything.",
            Action::Form(Form::new(
                "Confirm rule deletion",
                format!("Type {id} exactly to delete this rule from this workspace."),
                vec![field("Rule ID", "", "")],
                FormTarget::ConfirmExact {
                    id: id.into(),
                    invocation: Invocation::write(&["rules", "delete", id, "--confirm"]),
                },
            )),
        ));
        let mut page = Page::new(format!("Rule · {name}"), body, items);
        page.copy = Some(body.into());
        page.json = Some(value);
        Ok(page)
    }

    pub(super) fn presets(&self) -> Result<Page> {
        let value = self.query(&["rules", "preset", "list"])?;
        let mut items = Vec::new();
        for entry in entries(&value, "presets") {
            let Some(name) = entry["name"].as_str() else {
                continue;
            };
            items.extend([
                item(
                    format!("Inspect {name}"),
                    format!("Snapshot rule count: {}", entry["rule_count"]),
                    read(&["rules", "preset", "inspect", name]),
                ),
                item(
                    format!("Preview applying {name}"),
                    "Review the exact diff and approval digest before applying the snapshot.",
                    Action::Run(
                        Invocation::read(&["rules", "preset", "apply", name]).result(
                            ResultView::Confirm {
                                flag: "--execute",
                                digest: Some(("digest", "--digest")),
                            },
                        ),
                    ),
                ),
                item(
                    format!("Delete preset {name}…"),
                    "Confirm the exact snapshot name. This never deletes project rules.",
                    Action::Form(Form::new(
                        "Confirm preset deletion",
                        format!("Type {name} exactly to delete this saved snapshot."),
                        vec![field("Preset name", "", "")],
                        FormTarget::ConfirmExact {
                            id: name.into(),
                            invocation: Invocation::write(&[
                                "rules",
                                "preset",
                                "delete",
                                name,
                                "--confirm",
                            ]),
                        },
                    )),
                ),
            ]);
        }
        Ok(Page::new(
            "Rule presets",
            if items.is_empty() {
                "No saved presets. Return to the Rules Library and press S to save a snapshot."
            } else {
                "Applying a preset is separate from preview, and project rules remain project-scoped."
            },
            items,
        ))
    }

    pub(super) fn omp(&self) -> Page {
        let rules = self.query(&["rules", "resolve"]);
        let mut body = String::from(
            "Read in this order for the current task:\n1. Read AGENTS.md (entry instructions).\n2. Read the current product spec and brief from the exact paths listed below.\n3. Resolve only rules that apply to this platform and task.\n4. Inspect applicable pinned references and their provenance.\n5. Open only the matched rule Markdown.\n\nRequired files\n",
        );
        let state_files = entries(&self.state, "required_files").filter_map(Value::as_str);
        for path in state_files {
            body.push_str(&format!("- {path}\n"));
        }
        body.push_str(&format!("\n{}", self.summary()));
        let value = match rules {
            Ok(value) => {
                for (key, label) in [
                    ("read_by_omp", "Read by OMP (planned context)"),
                    ("skipped", "Skipped"),
                ] {
                    body.push_str(&format!("\n\n{label}\n"));
                    for row in entries(&value, key) {
                        body.push_str(&format!(
                            "- {}: {} ({})\n",
                            str_at(row, "id"),
                            str_at(row, "path"),
                            str_at(row, "reason")
                        ));
                    }
                }
                value
            }
            Err(error) => {
                body.push_str(&format!("\n\nRule resolution unavailable: {error}"));
                Value::Null
            }
        };
        let mut items = vec![
            item(
                "Inspect required project files",
                "Read the current spec and brief at their resolved paths.",
                go(Route::Files),
            ),
            item(
                "Preview and copy the implementation prompt",
                "Generated only from live context; missing authorization or inputs are reported by the prompt engine.",
                prompt(&["prompts", "implementation"]),
            ),
            item(
                "Preview and copy the Figma brief",
                "Uses current Figma scope and approved inputs without launching OMP or Figma.",
                prompt(&["design", "brief"]),
            ),
        ];
        if entries(&self.state, "required_files")
            .any(|file| file.as_str() == Some("docs/design/REFERENCES.json"))
        {
            let surfaces = entries(&self.state, "surfaces")
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            match crate::workflow::refs::pinned(&self.root, &surfaces) {
                Ok(pins) => {
                    let mut invocation =
                        Invocation::read(&["refs", "preview", "--open"]).external(External::Viewer);
                    for pin in pins.as_array().into_iter().flatten() {
                        if let (Some(id), Some(version)) =
                            (pin["id"].as_str(), pin["version"].as_u64())
                        {
                            invocation.args.push(format!("{id}@{version}"));
                        }
                    }
                    if invocation.args.len() > 3 {
                        items.push(item("Preview applicable pinned versions", "Inspect only the exact pins required for this task, not other library selections.", Action::Run(invocation)).key('p'));
                    }
                }
                Err(error) => {
                    items.push(Item::disabled("Preview applicable pinned versions", error))
                }
            }
        }
        items.push(
            item(
                "Show JSON context",
                "See the exact next-action and rules resolver response.",
                Action::Json,
            )
            .key('j'),
        );
        let mut page = Page::new("OMP context", body, items);
        page.copy = value["text"].as_str().map(str::to_owned);
        page.json = Some(serde_json::json!({ "schema": 1, "next": self.state, "rules": value }));
        page.compact_details = true;
        page
    }

    pub(super) fn references(&self, filters: &[String]) -> Result<Page> {
        let mut args = vec!["refs", "list"];
        args.extend(filters.iter().map(String::as_str));
        let value = self.query(&args)?;
        let storage = value["storage"].as_str().unwrap_or("local");
        let mut items = vec![
            item("Choose reference storage", format!("Current storage: {storage}. Switching never copies or uploads originals by itself."), Form::command("Preview reference storage switch", "Review the storage change before applying. Local import does not require a cloud account.", vec![
                choice("Storage", "", if storage == "r2" { "r2" } else { "local" }, &["local", "r2"]), field("R2 prefix", "--prefix", "").optional(),
            ], Invocation::read(&["refs", "storage"]).result(confirm("--execute")))).key('d'),
            item("Preview selected and pinned images", "Open the actual local contact sheet. Missing content and fallback paths remain visible.", Action::Run(Invocation::read(&["refs", "preview", "--open"]).external(External::Viewer))).key('p'),
            item("Add local images", "Import an image or directory from the filesystem, with no automatic upload.", Form::command("Import references", "PNG, JPEG and WebP are supported. Enter imports files; repeats are deduplicated.", vec![
                field("Image or directory", "", ""), field("Category ID", "--category", ""), field("Collection", "--collection", "").optional(),
                field("Tag", "--tag", "").optional(), field("Source", "--source", "").optional(), field("Capture date (YYYY-MM-DD)", "--captured", "").optional(),
                field("Provenance", "--provenance", "").optional(), field("Visual characteristics", "--characteristics", "").optional(), field("Adaptation note", "--adaptation", "").optional(),
            ], Invocation::write(&["refs", "add"]))).key('a'),
            item("Search and filter references", "Filter the current storage by text, collection, category, tag or surface.", Action::Form(Form::new("Filter references", "Leave fields empty to clear filters.", vec![
                field("Search text", "--search", "").optional(), field("Collection", "--collection", "").optional(), field("Category", "--category", "").optional(),
                field("Tag", "--tag", "").optional(), field("Surface ID", "--surface", "").optional(),
            ], FormTarget::ReferenceFilter))).key('/'),
            item("Pin chosen references by surface", "Pin immutable versions. Existing pins are not replaced by this action.", Form::command("Pin references", "Choose a surface after selecting its reference direction. For explicit replacement, use the CLI.", vec![
                choice("Surface", "", "app-ui", SURFACES),
            ], Invocation::write(&["refs", "pin"]))),
            item("Sync selected references to cache", "Explicitly restore or verify selected content. This does not upload originals.", write(&["refs", "sync"])),
        ];
        let mut count = 0;
        for reference in entries(&value, "references") {
            count += 1;
            let title = format!(
                "{} / {} · {}",
                str_at(reference, "category"),
                str_at(reference, "collection"),
                str_at(reference, "id")
            );
            items.push(item(
                title,
                reference_text(reference),
                go(Route::Reference(reference.clone())),
            ));
        }
        let selection = entries(&value, "selections")
            .map(|selection| {
                format!(
                    "{}: {} ({})",
                    str_at(selection, "surface"),
                    str_at(selection, "id"),
                    str_at(selection, "role")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let body = format!(
            "Storage: {storage}\n{}\n\nSelections\n{selection}",
            if count == 0 {
                "No matching references. Try clearing filters or importing locally."
            } else {
                "Open an item for its provenance, actual preview and surface selection."
            }
        );
        Ok(Page::new("Reference Library", body, items))
    }

    pub(super) fn reference(&self, reference: &Value) -> Result<Page> {
        let id = reference["id"]
            .as_str()
            .ok_or("This reference has no ID.")?;
        let version = reference["version"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| reference["version"].to_string());
        let selector = format!("{id}@{version}");
        let select = Invocation::write(&["refs", "select"]);
        let mut page = Page::new(format!("Reference · {id}"), reference_text(reference), vec![
            item("Preview image", "Open this immutable version in the local gallery; show valid paths if a viewer is unavailable.", Action::Run(Invocation::read(&["refs", "preview", &selector, "--open"]).external(External::Viewer))).key('p'),
            item("Inspect available local paths", "Check the locally verified path and any missing content.", read(&["refs", "preview", &selector])),
            item("Choose this reference for a surface", "Set a primary direction or an optional reference for the selected surface.", Form::command("Select reference version", "Add the intended use. Pinning into the sprint context is a separate action.", vec![
                choice("Surface", "", "app-ui", SURFACES), choice("Version", "", &selector, &[]),
                choice("Role", "--role", "primary", &["primary", "optional"]), field("Intended use", "--use", "").optional(),
            ], select)),
            item("Restore this version to cache", "Explicitly fetch or verify the selected version. No upload is requested.", write(&["refs", "sync", &selector])),
        ]);
        page.json = Some(reference.clone());
        Ok(page)
    }

    pub(super) fn standards(&self) -> Result<Page> {
        let value = self.query(&["quality", "standards"])?;
        let mut items = entries(&value, "surfaces")
            .filter_map(|surface| {
                let id = surface["id"].as_str()?;
                Some(item(
                    surface["title"].as_str().unwrap_or(id),
                    "Read the standard, before/after study, target size and required evidence.",
                    go(Route::Standard(id.into())),
                ))
            })
            .collect::<Vec<_>>();
        items.extend([
            item(
                "Run current deterministic preflight",
                "Runs only the quality checks supported by the active surface and evidence.",
                read(&["quality", "preflight"]),
            ),
            item(
                "See runtime review history",
                "Inspect current statuses, evidence, stale checks and practice-only records.",
                read(&["quality", "show"]),
            ),
            item(
                "Open design handoff",
                "Read the actual review status and preview the OMP design brief.",
                go(Route::Design),
            ),
        ]);
        Ok(Page::new(
            "Visual Standards",
            "Practice never approves release. Human review and deterministic preflight remain separate.",
            items,
        ))
    }

    pub(super) fn standard(&self, id: &str) -> Result<Page> {
        let value = self.query(&["quality", "standards", id])?;
        let study = &value["study"];
        let body = format!(
            "{}\n\nTarget size: {} × {}\nFailure: {}\nCorrection: {}\nRequired evidence: {}\n\nReview history entries: {}",
            str_at(&value, "standard"),
            study["width"],
            study["height"],
            str_at(study, "failure"),
            str_at(study, "correction"),
            study["evidence"],
            entries(&value, "history").count()
        );
        let items = vec![
            item("Export before/after preview files", "Create project-local SVGs for this study. The next view shows paths and can open the actual files.", Action::Run(Invocation::write(&["quality", "study", id, "--export"]).result(ResultView::Study))).key('p'),
            item("Record a practice review", "Review the study with actual evidence. Practice never satisfies a product or release gate.", Form::command("Practice review", "Record a decision only after reviewing the study at the target size.", vec![
                choice("Decision", "--decision", "pending", &["pending", "fail", "pass"]), field("Reviewer", "--reviewer", ""),
                field("Evidence file", "--evidence", ""), field("Review note", "--note", ""),
            ], Invocation::write(&["quality", "review", id, "--practice"]))),
            item("Inspect preflight for this surface", "Show missing, stale or passing checks without issuing a visual verdict.", read(&["quality", "preflight", id])),
            item("Record a product visual review", "Record a human decision about the prepared product inputs, not a practice study.", Form::command("Record visual review", "Use recorded evidence from the actual product surface. The CLI rejects missing or stale inputs.", vec![
                choice("Decision", "--decision", "pending", &["pending", "fail", "pass", "exclude"]), field("Reviewer", "--reviewer", ""),
                field("Evidence file", "--evidence", ""), field("Review note", "--note", ""), field("Variant ID", "--variant", "").optional(),
            ], Invocation::write(&["quality", "review", id]))),
            item("View review history for this surface", "Inspect current evidence and owner decisions.", read(&["quality", "show", id])),
        ];
        let mut page = Page::new(format!("Visual Standard · {id}"), body, items);
        page.json = Some(value);
        Ok(page)
    }

    pub(super) fn design(&self) -> Page {
        Page::new(
            "Design handoff",
            "References → direction → representative screen and demanding state → owner review → system → flows → audit. Approval never starts implementation by itself.",
            vec![
                item(
                    "Inspect design state",
                    "Read persisted Figma links, revision, review status and blockers.",
                    read(&["design", "show"]),
                ),
                item(
                    "Preview and copy the Figma brief",
                    "Prepare a handoff for OMP; no model or MCP is started.",
                    prompt(&["design", "brief"]),
                )
                .key('p'),
                item(
                    "Import a named design result",
                    "Validate the actual Figma result and evidence before owner review.",
                    Form::command(
                        "Import Figma handoff",
                        "Supply a project-relative JSON handoff. Existing results are not overwritten by this action.",
                        vec![field("Handoff JSON file", "", "")],
                        Invocation::write(&["design", "import"]),
                    ),
                ),
                item(
                    "Record owner design review",
                    "Request a revision or approve the actual current named version. Neither choice starts implementation.",
                    Form::command(
                        "Review current design",
                        "Base the decision on the supplied evidence and current named version.",
                        vec![
                            choice("Decision", "--decision", "revise", &["revise", "approve"]),
                            field("Reviewer", "--reviewer", ""),
                            field("Evidence file", "--evidence", ""),
                            field("Review note", "--note", ""),
                        ],
                        Invocation::write(&["design", "review"]),
                    ),
                ),
                item(
                    "Inspect the pinned references",
                    "Preview the actual selections for affected surfaces.",
                    go(Route::References(Vec::new())),
                ),
                item(
                    "Open Visual Standards",
                    "Review checks for each affected surface.",
                    go(Route::Standards),
                )
                .key('q'),
            ],
        )
    }
}

fn reference_text(reference: &Value) -> String {
    format!(
        "ID: {}\nVersion: {}\nCategory: {}\nCollection: {}\nTags: {}\nSource: {}\nCaptured: {}\nProvenance: {}\nCharacteristics: {}\nAdaptation: {}\nLocal path: {}",
        str_at(reference, "id"),
        reference["version"],
        str_at(reference, "category"),
        str_at(reference, "collection"),
        reference["tags"],
        str_at(reference, "source"),
        str_at(reference, "captured"),
        str_at(reference, "provenance"),
        str_at(reference, "characteristics"),
        str_at(reference, "adaptation"),
        str_at(reference, "path")
    )
}
