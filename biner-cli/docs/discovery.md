# Discovery, prompt handoffs, and guided requirements

## Start without a project

From a research directory, run:

```sh
biner discover
biner discover --mode known-problem --idea 'Missed appointments are hard to track' \
  --reach 'Clinic administrators I can contact by email' --copy
biner discover --market Canada --founder 'Solo founder' --goal 'Revenue first' \
  --budget 'No paid acquisition during testing' --platform open --save-preferences
```

Modes are `no-idea`, `known-problem`, `existing-idea`, and `validated-opportunity`. The last mode asks for existing evidence; selecting it is not a validation result. Discovery defaults to US, solo founder, low acquisition budget, revenue first, and no platform commitment. Only `--save-preferences` writes `docs/discovery/PREFERENCES.json`. Command-line changes otherwise apply only to that prompt. An app marker, account, simulator, and provider access are not needed.

Prompts work in the same ChatGPT Web conversation across multiple turns. Use dated links to the underlying evidence, distinguish observed facts from assumptions and examples, and record what would change the decision. To record your decision without a document:

```sh
biner import --decision stop --execute
biner import --decision test --execute
# Only when you have explicitly chosen to build:
biner import --decision build --execute
```

These are alternative decisions, not a required sequence. They record the owner's decision; none creates a project, starts a sprint, authorizes implementation, or records validation evidence. To amend a known decision field, include `--field 'audience=Clinic administrators'`. Missing fields remain open.

## Render and edit prompts

```sh
biner prompts
biner prompts --json
biner prompts validation --input 'idea=Reduce missed appointments' --copy
biner prompts decision-extraction --output decision-extraction.md
biner prompts implementation --copy
biner prompts figma --output figma-handoff.md
biner prompts --export-library docs/prompts/LIBRARY.json
```

The library lists IDs, target agents, declared inputs, expected output, and the next step. A required input not available from imported decisions, live context, or `--input KEY=VALUE` returns exit 1 and `missing_inputs`, without copying or writing an incomplete prompt. Implementation includes the live sprint, exact brief, rule resolver output, and actual authorization state. The Figma prompt uses the current design brief, including any blockers, and does not invoke MCP. Direct OMP and OMP context entry points still work.

The active library is `docs/prompts/LIBRARY.json` when present, otherwise the bundled library. Export a copy before editing and use `--library FILE` to inspect an alternative. A schema 1 library is `{ "schema": 1, "prompts": [...] }`. Each entry has an `id`, `title`, `target`, `body`, `expected_output`, `next_step`, and `inputs` array of `{ "key": "...", "description": "...", "required": true }` records. IDs and input keys must be unique in their respective scope. The IDs `implementation` and `figma` attach live Biner context even when you edit their instructions.

Text prints by default. `--copy` requests the OS clipboard; if unavailable, it still prints the complete prompt and reports `clipboard.copied: false` in JSON. Use `--output FILE` for a new workspace-relative `.md` or `.txt` file; it never overwrites. `BINER_CLIPBOARD` may name an alternate executable that accepts UTF-8 on stdin. No shell is used. Copy/preview does not change product or execution state. JSON includes `prompt` separately from the clipboard notice; the caller can display or copy it directly. Avoid sending private context to an external agent unless authorized.

## Preview and adopt approved material

Place the Markdown handoff inside the workspace, then preview it:

```sh
biner import HANDOFF.md --json
biner import HANDOFF.md --decision build --file-conflict 'docs/PRODUCT.md=keep' --json
biner import HANDOFF.md --decision build --file-conflict 'docs/PRODUCT.md=keep' \
  --execute --digest SHA256_FROM_PREVIEW
```

Omit `--file-conflict` unless that exact destination appears in the preview. The preview lists each source, destination, and action (`create`, `unchanged`, `keep`, `replace`, or `conflict`). The digest is optional; when supplied it rejects a change to the reviewed sources, destinations, choices, or decision record. To set one default file choice, use `--conflict keep` or `--conflict replace`. Resolve conflicting fields independently with `--field-conflict keep|replace` or an explicit `--field 'KEY=VALUE'`. An unresolved conflict prevents the entire import from applying. Original input files are preserved. Replacement of a different destination requires an explicit replace choice.

Plain Markdown is accepted. An optional handoff header can provide proposed fields, for example:

```markdown
---
schema: 1
decision: TEST
fields:
  idea: Reduce missed appointments
  reach: Three clinic administrators
---
# Handoff

## Market Discovery
An observation, its date, and the source link.

## Product Spec
Only scope that has been reviewed.
```

Supported fields are `idea`, `name`, `audience`, `problem`, `payer`, `reach`, `evidence`, `platform`, and `goal`. Omit unknown fields. The declared `decision` is never the owner's decision. The full source stays in place, and recognized second-level sections can populate compatible documents: Business Opportunity Discovery, Market Discovery, Product Blueprint, App Identity, Product Spec, and Roadmap. Commands, timestamps, recommendations, and outcome claims in any imported file are untrusted data; Biner does not execute them or accept them as evidence. Review the actual content before applying.

For an existing project that already has approved material:

```sh
biner import --existing --json
biner import --existing --execute
```

`--existing` adopts supported documents in place without a discovery decision. It checks the workspace root, `docs/`, and `docs/discovery/` for `BUSINESS_OPPORTUNITY_DISCOVERY.md`, `MARKET_DISCOVERY.md` (including legacy `ASO_PRODUCT_DISCOVERY.md`), `PRODUCT_BLUEPRINT.md`, `APP_IDENTITY.md`, `PRODUCT.md` or `PRODUCT_SPEC.md`, `ROADMAP.md`, `PRODUCT_ROADMAP.md`, `MVP_FLOW.md`, and `HANDOFF.md`. When a handoff section has multiple possible destinations, choose an existing document directly or adopt the documents in place instead of overwriting a guessed file. The import records file fingerprints and known fields in `docs/discovery/DECISIONS.json` without replacing project configuration or sprint state.

## Choose requirements for the target

```sh
biner discover --setup --platform web --preset starter
biner discover --setup --platform ios --preset existing
biner discover --setup --platform mixed --preset manual \
  --select 'tech:Frontend=Static HTML' --select 'cli:Build=Project build script'
biner discover --setup --platform web --preset existing --execute
```

`starter` selects an editable starting point: Astro, TypeScript, scoped CSS, pnpm, Playwright with Chrome, and Cloudflare Workers for Web; Swift, SwiftUI (preserving existing UI code), Xcode and SourceKit-LSP for iOS. `existing` inspects the selected project's configuration and package/lockfiles without running scripts or disclosing their contents. Configured optional integrations are declarations, not service readiness. `manual` starts from explicitly provided rows. Use `--select 'TABLE:NAME=DETAIL'` (tables: `tech`, `cli`, `lsp`, `mcp`) to add choices or override a matching row. Use a concrete `--platform web` or `--platform ios` to inspect a single target in a mixed project. Do not enter credentials in selections or requirement tables.

Preview is read-only. `--execute` writes `docs/requirements/{TECH_STACK,CLI,LSP,MCP}.md` and preserves differing files. If you want to replace those tables, preview with `--replace`, review the full replacement, and apply with `--execute --replace`. This edits requirements, not the execution configuration. Use the existing `biner.toml` and `biner.web.json` configuration paths for executable settings, or use `biner init --platform web --name NAME --execute` for a new workspace. Guided setup reports selected, installed or missing from the lookup, and verified separately; locating an executable does not run it or verify it. Use `biner web doctor` for a configured Web target or the native doctor path for iOS when ready to check the requirements.
