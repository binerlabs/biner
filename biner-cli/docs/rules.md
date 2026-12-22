# Rules and personal presets

The rules library is part of the opt-in Biner workflow (CLI 0.23.0, capability revision 9). A new workspace created with `biner init --platform web|ios|mixed --execute` receives an English starter library. Existing rules, entry instructions and project files are not replaced. With an older binary, consult the project's `AGENTS.md`, current sprint spec and brief directly; do not infer authorization or change workflow state.

## Browse and resolve

```sh
biner rules list
biner rules list --category testing --search regression --task bug-fix
biner rules preview regression-testing
biner rules resolve --json
biner rules preview --task qa --platform ios
biner rules resolve --task qa --platform web --capability browser --json
```

Use `--project DIR` to choose an exact workspace instead of resolving from the current directory. `list` groups rules by category and searches display names, IDs, categories and Markdown. Optional task and platform filters include rules that apply to that selection. `preview ID` prints the selected rule body and its decision; `preview` without an ID and `resolve` use the same resolver.

With no overrides, `resolve` uses the current sprint's task kind, target platform and selected capabilities. For a mixed workspace the active sprint selects a single target. Web QA can include Playwright; iOS QA does not select it. Overrides are only what-if previews. Passing one or more `--capability ID` flags replaces the preview's capability set. Set real capability IDs for a sprint with repeated `biner sprint new ... --capability ID` options. These IDs describe scope, not proof of a tool installation. A capability rule is read only when its required IDs are present.

The handoff shows which files to read in order: `AGENTS.md`, the exact sprint spec and brief, the rule resolution, and relevant visual pins and rule Markdown. Copy its `text` to OMP. A Figma brief describes what to review or design; a coding prompt permits work only if the live context authorizes implementation. Copying or previewing changes no sprint state. **Read by OMP** lists files to load, not evidence that OMP opened them. **Skipped** gives the reason a rule does not apply.

`biner rules resolve --json` returns one `schema: 1` object. `required_files` lists only matching rule paths. `entry_files` and `reference_files` are separate. `read_by_omp` and `skipped` contain rule ID, path, scope, enablement and reason. The output does not copy rule bodies or referenced private documents into the handoff. Explicit Markdown and preset inspection commands do show their contents; do not redirect those into shared logs.

## Make a project rule

```sh
biner rules new api-regression --name 'API regression checks' --category testing \
  --task bug-fix --task qa --platform web --file ./regression.md
biner rules disable api-regression
biner rules enable api-regression
biner rules edit api-regression --name 'API regression evidence'
biner rules edit api-regression --file ./revised-regression.md
biner rules edit api-regression     # Opens $VISUAL or $EDITOR in a terminal.
biner rules delete api-regression --confirm
```

A rule is a Markdown file at `docs/rules/<category>/<id>.md`. ID and category use ASCII letters, digits, hyphens or underscores (1–80 bytes). IDs are unique across the library. YAML frontmatter contains `id`, `name`, `category`, `task_kinds`, and `platform`, plus optional `capabilities` and `mandatory`:

```yaml
---
id: api-regression
name: API regression evidence
category: testing
task_kinds: [bug-fix, qa]
platform: web
capabilities: [browser]
---
```

Add nonempty Markdown after the closing delimiter. `task_kinds` may be `[all]` or a distinct set from `discovery`, `setup`, `planning`, `figma-design`, `figma-audit`, `ui`, `logic`, `export`, `bug-fix`, `qa`, `release`. `platform` is `all`, `web`, `ios`, or `mixed`; `mixed` is not an alias for both single-platform targets. Capabilities, if specified, must all match. Enablement is stored only in the project's versioned `docs/rules/SETTINGS.json`, where unlisted rules are enabled. Mandatory rules (created with `--mandatory`) cannot be disabled, deleted or replaced by a preset. This does not replace policies in `AGENTS.md`.

`new --file` reads a Markdown body. `edit --file` accepts a body or a full rule with frontmatter, allowing changes to its scope or category while preserving its ID and mandatory status. Editor mode opens a temporary copy, not the project file. Exit the editor without changes or cancel it to leave the project untouched. If validation or a concurrent change prevents saving, Biner prints the draft path so you can recover with `--file`. In automation, use `--file` or `--name`. A malformed rule or switch is diagnosed without deleting or repairing it; fix the named file before retrying. Deletion requires `--confirm`. Save a preset first if you need to restore an optional rule after deletion.

## Save, inspect and restore a snapshot

```sh
biner rules preset save my-web-rules
biner rules preset list
biner rules preset inspect my-web-rules
biner rules preset apply my-web-rules --json
biner rules preset apply my-web-rules --execute --approve REVIEWED_SHA256
biner rules preset delete my-web-rules --confirm
```

Personal presets live under `$XDG_CONFIG_HOME/biner/rules-presets/` (or `$HOME/.config/biner/rules-presets/`). They capture independent copies of rule Markdown, scopes and switches. Saving does not overwrite an existing name; choose a new name or explicitly delete the old preset. Later project edits do not change a saved snapshot. Applying changes only the selected project. Deleting a preset does not change any project.

`apply` previews added, updated and removed rules and shows content/scope changes and before/after switches. The digest binds the snapshot, target workspace and target rule state. Review `approval_digest` and pass it back with `--execute --approve`. A stale digest makes no changes; preview again. Rules absent from the snapshot stay in place unless you use `--prune` on both preview and apply, which removes project-only optional rules. An existing mandatory rule that differs from the snapshot is an explicit conflict; the apply is refused. Mandatory rules absent from a snapshot are never pruned. To recover an interrupted filesystem operation, inspect `biner workspace recover --plan` before following its recovery instructions.
