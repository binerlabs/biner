use super::*;
use std::{collections::BTreeMap, fmt::Write as _};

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
        let rules = value["rules"].as_array().map_or(&[][..], Vec::as_slice);
        let mut items = Vec::with_capacity(rules.len() + 5);
        let resolution = if !rules.is_empty() {
            self.query(&["rules", "resolve"])
        } else {
            Ok(Value::Null)
        };
        let mut decisions = BTreeMap::new();
        if let Ok(resolved) = &resolution {
            for (key, status) in [("read_by_omp", "Applicable"), ("skipped", "Skipped")] {
                for rule in entries(resolved, key) {
                    decisions.insert(str_at(rule, "id"), (status, str_at(rule, "reason")));
                }
            }
        }
        for rule in rules {
            let id = str_at(rule, "id");
            let enabled = rule["enabled"] == true;
            let applicability = match decisions.get(id) {
                Some((status, reason)) => format!("{status} · {reason}"),
                None => "Applicability unavailable; preview rule resolution for details".into(),
            };
            items.push(item(
                format!(
                    "{:<9}  {} / {}",
                    rule_switch(rule),
                    str_at(rule, "category"),
                    str_at(rule, "name")
                ),
                format!(
                    "{applicability}\n{}\n{}",
                    rule_scope(rule),
                    str_at(rule, "path")
                ),
                go(Route::Rule(id.into(), enabled)),
            ));
        }
        let count = items.len();
        let filter = item(
            "Search and filter rules",
            "Filter by text, category, task or platform. Clear the fields to see all rules.",
            Action::Form(Form::new(
                "Filter rules",
                "Only this list changes. Applicability still reflects the current task.",
                vec![
                    field("Search text", "--search", filter_value(filters, "--search")).optional(),
                    field(
                        "Category",
                        "--category",
                        filter_value(filters, "--category"),
                    )
                    .optional(),
                    choice(
                        "Task kind",
                        "--task",
                        filter_value(filters, "--task"),
                        RULE_TASKS,
                    )
                    .optional(),
                    choice(
                        "Platform",
                        "--platform",
                        filter_value(filters, "--platform"),
                        RULE_PLATFORMS,
                    )
                    .optional(),
                ],
                FormTarget::RulesFilter,
            )),
        )
        .key('/');
        items.push(filter);
        items.extend([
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
        let mut body = if count == 0 {
            "No matching rules. Clear the filters or add a project rule.".into()
        } else {
            format!("{count} rules by category · Open a rule to read its Markdown.")
        };
        body.push_str(&filter_summary(
            filters,
            &[
                ("Search", "--search"),
                ("Category", "--category"),
                ("Task", "--task"),
                ("Platform", "--platform"),
            ],
        ));
        if let Err(error) = resolution {
            let _ = write!(
                body,
                "\n\nCurrent applicability could not be resolved: {error}"
            );
        }
        Ok(Page::new("Rules Library", body, items))
    }

    pub(super) fn rule(&self, id: &str, previous_enabled: bool) -> Result<Page> {
        let value = self.query(&["rules", "preview", id])?;
        let enabled = value["enabled"].as_bool().unwrap_or(previous_enabled);
        let name = value["name"].as_str().unwrap_or(id);
        let markdown = str_at(&value, "markdown");
        let applicability = if value["matches"] == true {
            "Applicable to the current task · planned reading only".into()
        } else {
            format!(
                "Skipped for the current task · {}",
                str_at(&value, "reason")
            )
        };
        let body = format!(
            "{} · {applicability}\n{}\n{}\n\n{markdown}",
            rule_switch(&value),
            rule_scope(&value),
            str_at(&value, "path")
        );
        let mut items = vec![
            item("Edit a temporary draft", "Save the draft and exit your editor to submit changes. Unsaved changes are not applied; Biner preserves a rejected draft and prints its path.", Action::Run(Invocation::write(&["rules", "edit", id]).external(External::Editor))).key('e'),
        ];
        if value["mandatory"] == true {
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
                    "Changes enablement for this project only. Task and platform scope stay the same.",
                    write(&["rules", if enabled { "disable" } else { "enable" }, id]),
                )
                .key(' '),
            );
        }
        if value["mandatory"] != true {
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
        }
        let mut page = Page::new(format!("Rule · {name}"), body, items);
        page.copy = Some(markdown.into());
        page.compact_details = true;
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
                    format!("{name} · Inspect snapshot"),
                    format!("{} saved rules, including Markdown, scopes and switches. This snapshot is personal; opening it does not change project rules.", entry["rule_count"]),
                    read(&["rules", "preset", "inspect", name]),
                ),
                item(
                    format!("{name} · Preview project changes"),
                    "Review adds, updates and conflicts before apply. This preview does not remove rules absent from the snapshot.",
                    Action::Run(
                        Invocation::read(&["rules", "preset", "apply", name]).result(
                            ResultView::Confirm {
                                flag: "--execute",
                                digest: Some(("approval_digest", "--approve")),
                            },
                        ),
                    ),
                ),
                item(
                    format!("{name} · Delete snapshot…"),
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
                "Personal snapshots · Inspect saved rules or preview the diff against this project. Neither action writes."
            },
            items,
        ))
    }

    pub(super) fn omp(&self) -> Page {
        let rules = self.query(&["rules", "resolve"]);
        let mut body: String = if self.state["blocked"] == true {
            "Blocked handoff · Resolve the current blocker before following the reading plan.\n"
                .into()
        } else if self.state["implementation_authorized"] == true {
            "Implementation context · Use the live brief for the exact authorized scope.\n".into()
        } else {
            "Context only · Implementation has not been authorized.\n".into()
        };
        for key in ["blockers", "evidence_gaps"] {
            for reason in entries(&self.state, key).filter_map(Value::as_str) {
                let _ = writeln!(body, "- {reason}");
            }
        }
        body.push_str("\nProposed reading order · not evidence that any file was read");
        let value = match rules {
            Ok(value) => {
                append_paths(
                    &mut body,
                    "1. Entry instructions, spec and brief",
                    &value,
                    "entry_files",
                );
                append_paths(
                    &mut body,
                    "2. Applicable reference files",
                    &value,
                    "reference_files",
                );
                for (key, label) in [
                    ("read_by_omp", "3. Included rules"),
                    ("skipped", "Skipped rules"),
                ] {
                    let _ = write!(body, "\n\n{label} ({})", entries(&value, key).count());
                    for row in entries(&value, key) {
                        let _ = write!(
                            body,
                            "\n- {} · {}\n  {}",
                            str_at(row, "name"),
                            str_at(row, "reason"),
                            str_at(row, "path")
                        );
                    }
                }
                value
            }
            Err(error) => {
                let _ = write!(
                    body,
                    "\n\nRule resolution unavailable: {error}\nReturn to this view or refresh after resolving the error."
                );
                append_paths(
                    &mut body,
                    "Files reported by the workspace",
                    &self.state,
                    "required_files",
                );
                Value::Null
            }
        };
        let mut items = vec![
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
            item(
                "Inspect required project files",
                "Read the current spec and brief at their resolved paths.",
                go(Route::Files),
            ),
        ];
        if value["text"].is_string() {
            items.extend([
                item(
                    "Preview the full reading plan",
                    "Read or copy the exact resolver output, including its task-specific instructions.",
                    prompt(&["rules", "resolve"]),
                ),
                item(
                    "Copy proposed reading plan",
                    "Copies the resolver output, not a receipt or evidence of reading.",
                    Action::Copy,
                )
                .key('c'),
            ]);
        } else {
            items.push(item(
                "Retry rule resolution",
                "Reloads the OMP context without advancing the workflow.",
                Action::Refresh,
            ));
        }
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
        let storage = str_at(&value, "storage");
        let prefix = str_at(&value, "prefix");
        let mut by_version = BTreeMap::new();
        let mut by_surface = BTreeMap::new();
        for (key, label) in [("selections", "Selected"), ("pins", "Pinned")] {
            for row in entries(&value, key) {
                by_version
                    .entry(reference_key(row))
                    .or_insert_with(Vec::new)
                    .push((label, row));
                by_surface
                    .entry(str_at(row, "surface"))
                    .or_insert_with(Vec::new)
                    .push((label, row));
            }
        }
        let mut surfaces = String::new();
        for (surface, choices) in &by_surface {
            let _ = write!(surfaces, "\n\n{surface}");
            for (label, row) in choices {
                let _ = write!(surfaces, "\n{}", reference_choice(label, row, true));
            }
        }
        let filter = item(
            "Search and filter references",
            "Filter by text, collection, category, tag or surface.",
            Action::Form(Form::new(
                "Filter references",
                "Only the results change. Clear the fields to show the full library.",
                vec![
                    field("Search text", "--search", filter_value(filters, "--search")).optional(),
                    field(
                        "Collection",
                        "--collection",
                        filter_value(filters, "--collection"),
                    )
                    .optional(),
                    field(
                        "Category",
                        "--category",
                        filter_value(filters, "--category"),
                    )
                    .optional(),
                    field("Tag", "--tag", filter_value(filters, "--tag")).optional(),
                    field(
                        "Surface ID",
                        "--surface",
                        filter_value(filters, "--surface"),
                    )
                    .optional(),
                ],
                FormTarget::ReferenceFilter,
            )),
        )
        .key('/');
        let mut references = entries(&value, "references").collect::<Vec<_>>();
        references.sort_unstable_by_key(|&row| {
            (
                str_at(row, "collection"),
                str_at(row, "category"),
                reference_key(row),
            )
        });
        let count = references.len();
        let mut items = Vec::with_capacity(count + 6);
        for reference in references {
            let (id, version) = reference_key(reference);
            let matches = by_version
                .get(&(id, version))
                .map_or(&[][..], Vec::as_slice);
            let status = if matches
                .iter()
                .any(|(label, row)| *label == "Pinned" && row["unavailable"].is_string())
            {
                " · Pin unavailable"
            } else if reference["availability"] == "not-cached" {
                " · Not cached"
            } else if matches.iter().any(|(label, _)| *label == "Pinned") {
                " · Pinned"
            } else if !matches.is_empty() {
                " · Selected"
            } else {
                ""
            };
            let title = format!(
                "{} · {id}@{version}{status}",
                str_at(reference, "collection")
            );
            let mut detail = format!(
                "{id}@{version} · {}\n{}",
                str_at(reference, "category"),
                reference_availability(reference),
            );
            for (label, row) in matches {
                let _ = write!(detail, "\n{}", reference_choice(label, row, false));
            }
            let characteristics = str_at(reference, "characteristics");
            if !characteristics.is_empty() {
                let _ = write!(detail, "\n\n{characteristics}");
            }
            items.push(item(
                title,
                detail,
                go(Route::Reference(
                    serde_json::json!({ "id": id, "version": version }),
                )),
            ));
        }
        let selection_count = entries(&value, "selections").count();
        let pin_count = entries(&value, "pins").count();
        items.push(filter);
        items.extend([
            item("Preview surface images offline", format!("Uses current-scope selections, falling back to pins for surfaces without a selection. The filter above does not change preview targets.{surfaces}"), Action::Run(Invocation::read(&["refs", "preview", "--open"]).external(External::Viewer))).key('p'),
            item("Choose reference storage", format!("Current storage: {} · Configured R2 prefix: {prefix}\nOriginals, pins and cache stay in place. This does not transfer files.", storage_label(storage)), Form::command("Preview reference storage switch", "Leave the prefix empty to keep the configured value. Only R2 accepts a different prefix.", vec![
                choice("Storage", "", storage, &["local", "r2"]), field("R2 prefix", "--prefix", "").optional(),
            ], Invocation::read(&["refs", "storage"]).result(confirm("--execute")))).key('d'),
            item("Add local images", "Import an image or directory from the filesystem, with no automatic upload.", Form::command("Import references", "PNG, JPEG and WebP are supported. Repeats are deduplicated. Review the import before writing.", vec![
                field("Image or directory", "", ""), field("Category ID", "--category", ""), field("Collection", "--collection", "Personal").optional(),
                field("Tag", "--tag", "").optional(), field("Source", "--source", "").optional(), field("Capture date (YYYY-MM-DD)", "--captured", "").optional(),
                field("Provenance", "--provenance", "").optional(), field("Visual characteristics", "--characteristics", "").optional(), field("Adaptation note", "--adaptation", "").optional(),
            ], Invocation::write(&["refs", "add"]))).key('a'),
            item("Pin selected versions by surface", "Pin verified versions once a primary reference is selected. Existing pins are not replaced.", Form::command("Pin references", "Choose a surface after selecting its reference direction. For explicit replacement, use the CLI.", vec![
                choice("Surface", "", "app-ui", SURFACES),
            ], Invocation::write(&["refs", "pin"]))),
            item("Sync selected and pinned versions", "Restore or verify content for the current scope. This does not upload originals.", write(&["refs", "sync"])),
        ]);
        let mut body =
            format!("{count} matching versions · {selection_count} selections · {pin_count} pins");
        body.push_str(&filter_summary(
            filters,
            &[
                ("Search", "--search"),
                ("Collection", "--collection"),
                ("Category", "--category"),
                ("Tag", "--tag"),
                ("Surface", "--surface"),
            ],
        ));
        if count == 0 {
            body.push_str("\n\nClear filters or import local images (A).");
        }
        Ok(Page::new("Reference Library", body, items))
    }

    pub(super) fn reference(&self, reference: &Value) -> Result<Page> {
        let (id, version) = reference_key(reference);
        let selector = format!("{id}@{version}");
        let catalog = self.query(&["refs", "list", "--search", id])?;
        let reference = entries(&catalog, "references")
            .find(|row| reference_key(row) == (id, version))
            .ok_or_else(|| format!("{selector} is no longer in the catalog. Return to the library and refresh or sync it."))?;
        let select = Invocation::write(&["refs", "select"]);
        let mut page = Page::new(format!("Reference · {selector}"), reference_text(reference, &catalog), vec![
            item("Preview image", "Open this immutable version in the local gallery; show valid paths if a viewer is unavailable.", Action::Run(Invocation::read(&["refs", "preview", &selector, "--open"]).external(External::Viewer))).key('p'),
            item("Verify and show local path", "Check the exact version offline. If it is missing or invalid, restore it to cache and retry.", read(&["refs", "preview", &selector])),
            item("Choose this reference for a surface", "Set a primary direction or an optional reference for the selected surface.", Form::command("Select reference version", "Add the intended use. Pinning into the sprint context is a separate action.", vec![
                choice("Surface", "", "app-ui", SURFACES), choice("Version", "", &selector, &[]),
                choice("Role", "--role", "primary", &["primary", "optional"]), field("Intended use", "--use", "").optional(),
            ], select)),
            item("Restore this version to cache", "Fetch or verify this exact version, then retry its preview. This does not upload originals.", write(&["refs", "sync", &selector])),
        ]);
        page.json = Some(reference.clone());
        Ok(page)
    }

    pub(super) fn standards(&self) -> Result<Page> {
        let value = self.query(&["quality", "standards"])?;
        let reviews = self.query(&["quality", "show"]);
        let active =
            |id: &str| entries(&self.state, "surfaces").any(|surface| surface.as_str() == Some(id));
        let mut surfaces = entries(&value, "surfaces").collect::<Vec<_>>();
        surfaces.sort_by_key(|surface| !active(str_at(surface, "id")));
        let mut items = surfaces.into_iter().map(|surface| {
            let id = str_at(surface, "id");
            let name = str_at(surface, "title");
            let review = reviews.as_ref().ok().and_then(|review| {
                entries(review, "surfaces").find(|surface| surface["id"] == id)
            });
            let (status, detail) = match review {
                Some(review) => (review_status(review), visual_review_summary(review)),
                None if reviews.is_err() => ("Unavailable", "Review status could not be loaded. Open the standard to inspect its criteria.".into()),
                None => ("Out of scope", "Not in the current review scope. The criteria and practice study are still available.".into()),
            };
            item(
                if active(id) { format!("{name} · Current scope · {status}") } else { format!("{name} · {status}") },
                detail,
                go(Route::Standard(id.into())),
            )
        }).collect::<Vec<_>>();
        items.extend([
            item(
                "Check current inputs and evidence",
                "Run deterministic preflight against the configured surfaces. A pass is not a visual verdict or release approval.",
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
        let mut body = String::from("Practice, product review and release approval are separate.");
        if entries(&self.state, "surfaces").next().is_some() {
            body.insert_str(0, "Current-scope surfaces appear first. ");
        }
        if let Err(error) = reviews {
            let _ = write!(body, "\n\nReview status unavailable: {error}");
        }
        Ok(Page::new("Visual Standards", body, items))
    }

    pub(super) fn standard(&self, id: &str) -> Result<Page> {
        let value = self.query(&["quality", "standards", id])?;
        let study = &value["study"];
        let review = self.query(&["quality", "show", id]);
        let mut body = match &review {
            Ok(value) => visual_review_summary(&value["surfaces"][0]),
            Err(error) => format!("Review status unavailable: {error}"),
        };
        let markdown = str_at(&value, "standard");
        let _ = write!(
            body,
            "\n\n{}",
            markdown
                .strip_prefix("<!-- biner-standard:1 -->\n")
                .unwrap_or(markdown)
                .trim_end(),
        );
        append_reviews(
            &mut body,
            &value,
            "Latest recorded reviews · not current verdicts",
        );
        let _ = write!(
            body,
            "\n\nPractice study · {} × {} px\nBefore: {}\nAfter: {}",
            study["width"],
            study["height"],
            str_at(study, "failure"),
            str_at(study, "correction"),
        );
        let items = vec![
            item("Inspect preflight for this surface", "Check configured product inputs without issuing a visual verdict.", read(&["quality", "preflight", id])),
            item("Record a product visual review", "Record a human decision about the prepared product inputs, not a practice study.", Form::command("Record visual review", "Use recorded evidence from the actual product surface. The CLI rejects missing or stale inputs.", vec![
                choice("Decision", "--decision", "pending", &["pending", "fail", "pass", "exclude"]), field("Reviewer", "--reviewer", ""),
                field("Evidence file", "--evidence", ""), field("Review note", "--note", ""), field("Variant ID", "--variant", "").optional(),
            ], Invocation::write(&["quality", "review", id]))),
            item("View review history for this surface", "Inspect current checks and prior product and practice decisions.", read(&["quality", "show", id])),
            item("Export before/after practice previews", "Create local SVGs for this study. The next view shows paths and can open the files.", Action::Run(Invocation::write(&["quality", "study", id, "--export"]).result(ResultView::Study))).key('p'),
            item("Record a practice review", "Review the study with actual evidence. Practice never satisfies a product or release gate.", Form::command("Practice review", "Record a decision only after reviewing the study at the target size.", vec![
                choice("Decision", "--decision", "pending", &["pending", "fail", "pass"]), field("Reviewer", "--reviewer", ""),
                field("Evidence file", "--evidence", ""), field("Review note", "--note", ""),
            ], Invocation::write(&["quality", "review", id, "--practice"]))),
        ];
        let mut page = Page::new(
            format!("Visual Standard · {}", str_at(&value, "title")),
            body,
            items,
        );
        page.compact_details = true;
        page.json = Some(value);
        Ok(page)
    }

    pub(super) fn design(&self) -> Page {
        let design = self.query(&["design", "show"]);
        let body = match &design {
            Ok(value) => design_summary(value),
            Err(error) => format!(
                "Design status unavailable\n{error}\n\nReview the current sprint scope before preparing a handoff."
            ),
        };
        let mut page = Page::new(
            "Design handoff",
            body,
            vec![
                item(
                    "Inspect persisted handoff",
                    "Read the current status and reason. JSON (J) includes the full submission history and evidence.",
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
        );
        page.json = design.ok();
        page
    }
}

fn filter_value<'a>(filters: &'a [String], flag: &str) -> &'a str {
    filters
        .iter()
        .filter_map(|arg| arg.split_once('='))
        .find_map(|(key, value)| (key == flag).then_some(value))
        .unwrap_or("")
}

fn filter_summary(filters: &[String], fields: &[(&str, &str)]) -> String {
    let values = fields
        .iter()
        .filter_map(|(label, flag)| {
            let value = filter_value(filters, flag);
            (!value.is_empty()).then(|| format!("{label}: {value}"))
        })
        .collect::<Vec<_>>();
    if values.is_empty() {
        "\nFilters: none".into()
    } else {
        format!("\nFilters: {}", values.join(" · "))
    }
}

fn string_list(value: &Value, key: &str) -> String {
    entries(value, key)
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn append_paths(body: &mut String, title: &str, value: &Value, key: &str) {
    let _ = write!(body, "\n\n{title}");
    let mut paths = entries(value, key).filter_map(Value::as_str).peekable();
    if paths.peek().is_none() {
        body.push_str("\n- None listed");
    }
    for path in paths {
        let _ = write!(body, "\n- {path}");
    }
}

fn rule_switch(rule: &Value) -> &'static str {
    if rule["mandatory"] == true {
        "Mandatory"
    } else if rule["enabled"] == true {
        "Enabled"
    } else {
        "Disabled"
    }
}

fn rule_scope(rule: &Value) -> String {
    let mut scope = format!(
        "Tasks: {} · Platform: {}",
        string_list(rule, "task_kinds"),
        str_at(rule, "platform")
    );
    let capabilities = string_list(rule, "capabilities");
    if !capabilities.is_empty() {
        let _ = write!(scope, "\nRequires: {capabilities}");
    }
    scope
}

fn reference_key(reference: &Value) -> (&str, u64) {
    (
        str_at(reference, "id"),
        reference["version"].as_u64().unwrap_or_default(),
    )
}

fn storage_label(storage: &str) -> &str {
    match storage {
        "r2" => "Cloudflare R2",
        "local" => "Local",
        _ => storage,
    }
}

fn reference_availability(reference: &Value) -> &'static str {
    if reference["availability"] == "unchecked-local" {
        "Local file found · Verify it with Preview"
    } else {
        "Not cached · Restore this version, then retry Preview"
    }
}

fn reference_choice(label: &str, row: &Value, show_version: bool) -> String {
    let mut text = if show_version {
        let (id, version) = reference_key(row);
        format!("{label} · {} · {id}@{version}", str_at(row, "role"))
    } else {
        format!(
            "{label} · {} · {}",
            str_at(row, "surface"),
            str_at(row, "role")
        )
    };
    let intended = str_at(row, "use");
    if !intended.is_empty() {
        let _ = write!(text, " · {intended}");
    }
    if let Some(reason) = row["unavailable"].as_str() {
        let _ = write!(text, "\n  Unavailable: {reason}");
    }
    text
}

fn reference_text(reference: &Value, catalog: &Value) -> String {
    let mut body = format!(
        "{} / {} · {} × {} px · {}\n{}",
        str_at(reference, "collection"),
        str_at(reference, "category"),
        reference["width"],
        reference["height"],
        str_at(reference, "format"),
        reference_availability(reference),
    );
    if let Some(path) = reference["path"].as_str() {
        let _ = write!(body, "\nUnverified path: {path}");
    }
    body.push_str("\n\nSurface use");
    let start = body.len();
    let key = reference_key(reference);
    for (group, label) in [("selections", "Selected"), ("pins", "Pinned")] {
        for row in entries(catalog, group).filter(|row| reference_key(row) == key) {
            let _ = write!(body, "\n{}", reference_choice(label, row, false));
        }
    }
    if body.len() == start {
        body.push_str("\nNot selected or pinned.");
    }
    body.push_str("\n\nProvenance");
    for (label, key) in [
        ("Source", "source"),
        ("Provenance", "provenance"),
        ("Captured", "captured"),
        ("Characteristics", "characteristics"),
        ("Adaptation", "adaptation"),
    ] {
        let text = str_at(reference, key);
        if !text.is_empty() {
            let _ = write!(body, "\n{label}: {text}");
        }
    }
    let tags = string_list(reference, "tags");
    if !tags.is_empty() {
        let _ = write!(body, "\nTags: {tags}");
    }
    body
}

fn review_status(value: &Value) -> &str {
    match str_at(value, "status") {
        "pending" => "Pending",
        "fail" => "Failed",
        "pass" => "Passed",
        "excluded" => "Excluded",
        _ => "Unknown",
    }
}

fn visual_review_summary(review: &Value) -> String {
    let mut body = format!(
        "Product review · {}\n{}",
        review_status(review),
        str_at(review, "reason")
    );
    for variant in entries(review, "variants").filter(|variant| variant["id"].is_string()) {
        let _ = write!(
            body,
            "\n\n{} · {}\n{}",
            str_at(variant, "id"),
            review_status(variant),
            str_at(variant, "reason"),
        );
    }
    body
}

fn append_reviews(body: &mut String, value: &Value, title: &str) {
    let history = value["history"].as_array().map_or(&[][..], Vec::as_slice);
    let _ = write!(body, "\n\n{title} ({} total)", history.len());
    // Show the most recent evidence for each kind without burying the criteria in history.
    for (practice, mode) in [(false, "Product"), (true, "Practice")] {
        if let Some(record) = history
            .iter()
            .rev()
            .find(|record| record["practice"] == practice)
        {
            let _ = write!(
                body,
                "\n{mode} · {} · {}",
                str_at(record, "decision"),
                str_at(record, "reviewer")
            );
            if let Some(sprint) = record["sprint"].as_str() {
                let _ = write!(body, " · Sprint {sprint}");
            }
            if let Some(variant) = record["variant"].as_str() {
                let _ = write!(body, " · {variant}");
            }
            let _ = write!(
                body,
                "\nEvidence: {}\n{}",
                str_at(&record["evidence"], "path"),
                str_at(record, "note"),
            );
        }
    }
}

fn design_summary(value: &Value) -> String {
    let status = match str_at(value, "status") {
        "revision-requested" => "Revision requested",
        "sample-approved" => "Sample approved",
        "approved" => "Approved",
        "stale" => "Stale",
        _ => "Pending",
    };
    let mut body = format!("{status}\n{}", str_at(value, "reason"));
    if let Some(latest) = value["history"]
        .as_array()
        .and_then(|history| history.last())
    {
        let handoff = &latest["handoff"];
        let _ = write!(
            body,
            "\n\nCurrent submission · {} · {}\nFigma file: {}\nRepresentative screen: {}\nDemanding state: {}",
            str_at(handoff, "version"),
            str_at(handoff, "stage"),
            str_at(handoff, "file"),
            str_at(handoff, "representative"),
            str_at(handoff, "demanding_state"),
        );
        append_paths(&mut body, "Submitted evidence", handoff, "evidence");
        if let Some(reviewer) = latest["review"]["reviewer"].as_str() {
            let review = &latest["review"];
            let _ = write!(
                body,
                "\n\nRecorded owner decision · {} · {reviewer}\nEvidence: {}\n{}",
                str_at(review, "decision"),
                str_at(&review["evidence"], "path"),
                str_at(review, "note"),
            );
        }
    }
    body.push_str("\n\nDesign approval does not start implementation.");
    body
}
