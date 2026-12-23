# Local workspace quickstart · Biner 1.0.0 / revision 10

Build from `biner-cli/` with `cargo build --release --locked`. Use that exact binary, not an older PATH installation. No background service, cloud account, Xcode or simulator is required for the workspace engine. `biner capabilities --json` describes compiled support, not tool readiness.

```sh
BIN="$PWD/target/release/biner"
EMPTY=$(mktemp -d)
"$BIN" next --project "$EMPTY" --json
"$BIN" discover --project "$EMPTY" --reach 'Local reading groups' --json
```

To try an active, unverified brief, copy the [sample](../examples/workspace) to a disposable workspace. Its build and unit test require npm and Node, with no package installation. Inspect the project scripts before running them. No credential or provider target is included.

```sh
APP=$(mktemp -d)
cp -R examples/workspace/. "$APP/"
cd "$APP"
"$BIN" next --json
"$BIN" task show --json
"$BIN" init --platform web --execute   # add missing entry, rule and requirement files
"$BIN" rules resolve --json
"$BIN" build --json
"$BIN" test --json
"$BIN" next --json
```

Open `dist/index.html` in a browser. Follow the brief; a passing unit test is not runtime or release evidence. Read the [discovery and import guide](discovery.md), [scoped rules and preset schema](rules.md), [references and R2 guide](refs.md), [Figma handoff](design.md), [visual standards](quality.md) and [Web adapter](web.md).

## Start or adopt a workspace

In an unconfigured folder, `next --json` respects recorded decisions first. With no decision or adopted documents, a root `HANDOFF.md` suggests `import HANDOFF.md`, legacy inputs suggest `workspace inspect`, and other supported Markdown suggests `import --existing`. These are previews. Review conflicts and ask the owner before adopting anything. On older builds, inspect the selected folder for these inputs directly.

Run `biner workspace inspect --json` before editing. `--project DIR` selects that exact existing canonical root. Without it, the nearest app `biner.toml` wins, up to and including the current Git/worktree boundary; studio/local declarations stop the search. No sibling selection, last-session pointer, automatic doctor, credential probe or migration. An unmarked folder stays selected. Existing native commands keep their command-specific targeting and reports.

```sh
biner init --platform web --name 'Reading list' --plan
biner init --platform web --name 'Reading list' --execute
biner sprint new 001-import --goal 'Import a list without losing the order' \
  --kind feature --task 'Parse lines' --task 'Export sorted copy' \
  --task-kind logic --task-kind export --depends 02:01 \
  --exclude 'Cloud sync' --acceptance 'Round trip non-ASCII titles'
biner sprint start 001-import
biner next --json
biner task start
biner task show
biner rules resolve --json
```

`init --platform ios` or `mixed` adds the same optional layout. Omit `--platform` for the legacy native initialization contract; native studio declarations, Xcode setup and simulator requirements still apply. Existing documents and identities are preserved. A new standalone marker uses the supported integration-only TOML form. `biner.workflow.json` is a strict separate object: `{"schema":1,"name":"Reading list","platform":"Web"}`; other platform values are `iOS` and `Mixed`. `biner.web.json` holds reviewed Web choices. When adopting existing scripts, Biner detects the manager rather than imposing pnpm. In mixed roots pass `--platform web` or `--platform ios` on sprint creation. For shared operations use `--target web` or `--target ios` after the command; `biner web build --help` shows the Web parser. The native `deploy` route retains the attached Astro site. `archive`, `release` and `ship` are native only. Web release planning is `biner web deploy --plan`.

## Manage tasks

With 0.31.0 or newer, repeat `--task` in delivery order. Optionally add `--task-brief '02=Description'` and repeat `--task-acceptance '02=Expected result'` for that task. A single `--task-kind` applies to all; supply one per task to mix them. Sprint-wide `--acceptance` stays separate.

```sh
biner sprint add-task 001-import --title 'Handle blank lines' --task-kind logic \
  --brief 'Ignore whitespace-only lines' --acceptance 'Other lines keep their order'
biner sprint show 001-import --json
biner sprint edit-task 001-import --task 03 --title 'Ignore blank lines'
biner sprint move-task 001-import --task 03 --to 2
biner sprint delete-task 001-import --task 03
```

`--task` selects the stable number (`n` in `sprint show`); `--to` is a one-based position. New briefs never reuse deleted numbers. Deletion archives the brief under the sprint's `archive/tasks/`. Keep at least one task and put prerequisites first. A title edit keeps the existing Markdown unless `--brief` replaces it. An empty `--brief` regenerates the brief; `--acceptance ''` clears task criteria. Replacing a brief or changing its requirements clears its previous result. Moving the current work out of first unfinished position returns it to the queue.

Manage unfinished work in planned, active, paused or blocked sprints. New work after QA reopens development and requires fresh QA. Accepted tasks and completed sprints retain their evidence; use a new task or follow-up sprint for corrections. Read the current order from `sprint show`, not an older spec or cached task position. Older binaries cannot edit the new state fields: continue using a compatible build once adopted.

## One brief at a time

Use this instruction in a product session:

> Run `biner next --json` in the current project. Inspect the returned action and the current tree. If the next authorized action is implementation, read only its required context, implement the current brief, verify it and record the outcome with Biner. Otherwise handle or explain that action within scope. Stop before the next brief or any separately gated external action.

`next` returns one schema-1 object: `root`, `project_name`, `platform`, `project_state`, `sprint_id`, `phase`, `task_id`, `task_kind`, `task_title`, `progress.{verified,total}`, `can_resume`, `implementation_authorized`, `action`, `invocation`, `prerequisites`, `required_files`, `blockers`, `evidence_gaps`, `surfaces`, `revision` and a short `text` summary. Inapplicable IDs are null. An empty folder is not an invalid project. A planned or paused sprint never authorizes edits. `task start` changes only the first eligible todo to doing. Inspect `next` again after each mutation. Pass `--revision SHA256` from a fresh `next` to fence a workflow operation against changes to workspace documents and branch. The revision is not a deployment digest. `--json` writes one newline-terminated object; check the exit status before reading it: 0 success or inspection, 1 failed check/output, 2 usage, 3 blocked. Command help and provider reports retain their own semantics.

```sh
# After running the real command, capture its exit code and retain non-secret evidence.
biner task verify --command 'npm test' --exit-code "$STATUS" \
  --evidence evidence/import.log --outcome "$OBSERVED_RESULT"
biner task accept
```

`verify` records a result, never evaluates the command string. Use an existing nonempty project-relative evidence file, not the brief, outside sprint documents. Do not store credentials, raw private provider responses or personal data. The command, exit status, outcome, SHA-256 and input binding must still match at acceptance. Failed checks leave work open. Verification is an explicit evidence record, not independent proof that an agent ran a command. After acceptance stop; the next brief is not started. To refresh a legacy or stale verified record rerun the actual check and supply `task verify --id 01` with the evidence flags. This reopens downstream QA when applicable.

`docs/sprints/<id>/STATE.json` schema 1 is authoritative. IDs use 1–80 ASCII letters, digits, `_` or `-`. A sprint has `schema`, `id` matching its directory, `platform` (`Web` or `iOS`), `status` (`planned`, `active`, `paused`, `blocked`, `completed`), `phase` and an ordered `tasks` array. Supply a nonempty `SPEC.md` and at least one `tasks/NN-slug.md` brief. Numbers start at 01 and continue past 99; the 1 MiB document limit still applies. Each task has `file`, `title`, `status` (`todo`, `doing`, `verified`), optional `kind` (`ui`, `logic`, `export`, `bug-fix`), `acceptance`, `depends_on` (IDs earlier in the current order), narrative `evidence` for verified work and a `result` for new checks. Legacy narrative-only evidence cannot satisfy QA. Only a contiguous prefix may be verified. Optional sprint fields include `kind`, `surfaces`, `design_source`, `existing_design`, `task_sequence`, `blocker`, `capabilities`, `qa`, `history`, `outcome`. Milestones may span many sprints; use `docs/ROADMAP.md` for later scope. Kinds: `mvp`, `feature`, `bug-fix`, `improvement`, `redesign`, `refactor`, `custom`. Repeat `--capability ID` for explicitly selected rule scopes, not a claim of installation.

Visual work starts in `references`. [Choose a design direction](design.md), then record `--outcome` at design, prototype and audit. A current reviewed handoff is required to leave audit. Approval alone never starts development. Nonvisual tasks start directly in development. All briefs verified means QA, never delivery. Record QA with `sprint advance` and the same four verification flags. Only a passing result reaches review. Review scoped real visual checks before `sprint advance --outcome 'Reviewed the candidate'` to enter release planning. `sprint reopen-qa --reason 'Build changed'` invalidates the QA decision. `sprint hold` pauses; `sprint complete --outcome 'Closed locally without publication'` closes after passed QA without any external action. Use separate provider plans, specific approvals, read-back and status checks. An upload is not processing, submission, review or availability.

## Plan a follow-up

Use `biner sprint list --json` to find a completed sprint. For example, after `001-import` is closed:

```sh
biner sprint new 002-import --after 001-import --kind improvement \
  --goal 'Make large imports faster' --task 'Batch the reads' \
  --acceptance 'Import 1000 lines without changing their order'
```

`--after` requires a completed sprint with a readable, nonempty spec in this project. It adds a relative link to the new `SPEC.md`. It does not copy tasks, scope, approvals or evidence. The new sprint stays planned and does not interrupt active work. Choose visual surfaces and the target for a mixed project explicitly. On builds without `--after`, create a separate plan with `sprint new` and mention the prior ID in the goal.

## Migration and recovery

- `biner workspace migrate --plan --platform web --source docs/mvp-1/SPEC.md --id 001-adopt` previews a copy of the spec, `docs/MVP_FLOW.md` if present, and ordered sibling `features/NN-*.md`. A lone Markdown spec becomes one lightweight brief. Review every source and destination. Repeat with `--execute --approve SHA256` in place of `--plan` only after approving the exact digest. No originals are removed. Choose a new ID on collision. `biner config migrate --plan` remains a separate TOML operation.
- `sprint list` and `sprint show ID` inspect history. `sprint pause` retains the phase and exact doing brief. Start an urgent `sprint new fix --kind bug-fix --goal 'Restore input' --task 'Handle blank rows'` separately, collect regression evidence, close it, then `sprint resume 001-import` when ready. A unique active sprint wins. Choose among paused IDs explicitly; `sprint resume ID --resolve` pauses other competing active sprints atomically. `sprint block --reason TEXT` requires `sprint resume ID --resolved TEXT` after resolution. Use `sprint replan ID --task 02 --title TITLE --brief TEXT` for an unfinished brief. Do not silently rewrite accepted work.
- Restore missing documents or correct the specific schema, ID, order or evidence diagnostic. No read performs repairs. Writes use a per-root lock and atomic file publication. After an interrupted multi-file change, inspect `.biner-pending` and `workspace recover --plan`; verify staged bytes, paths and hashes against trusted inputs, then `workspace recover --execute --approve SHA256`. Unknown journals are untrusted. External edits that match neither side block recovery; preserve the edits separately and reconcile before retrying. Do not delete another session's files.
- On older binaries use existing approved local workflows, inspect the spec and current brief directly, and leave unrecognized state untouched. No automatic update, template sync or installation.
