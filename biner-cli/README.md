# Biner Labs CLI 1.0.0

Biner is an agent-first CLI. Discuss decisions in the agent session, then use explicit commands to inspect state, perform authorized work and record evidence.

```sh
biner capabilities --json
biner next --project "$APP" --json
biner capabilities --command sprint --details --json
```

Check installed capabilities once per binary. `next` is read-only. Verify the root, action, blockers and authorization before acting. Do not execute `invocation` blindly. After a change, read `next` again. A recommendation, passing check or local sprint closure never grants delivery approval.

**Migrating from the terminal interface:** `biner tui` is removed. Bare `biner` prints usage to stderr and exits 2 with or without a terminal. Use `biner --help` for help, `next --json` for progress, `sprint list --json` to choose among sprints and `sprint show ID --json` to inspect [tasks](docs/workspace.md#manage-tasks). For visual work, review the [shared gallery](docs/refs.md#shared-gallery) before choosing a [design direction](docs/design.md). Existing workspaces need no conversion.

Start with the [workspace quickstart](docs/workspace.md) for Web, iOS and mixed sprint projects. The [workflow guide](docs/workflow-integration.md) maps existing OMP steps to the CLI. Review [plans and approvals](#plans-and-approvals) before automation. The examples use fictional identifiers. The [acceptance matrix](docs/acceptance.md) distinguishes fixture evidence from live checks.

`biner doctor` is a synchronous diagnostic for macOS, native iOS projects, and their attached Astro sites. In project mode, it creates a missing `biner.toml` and makes no other changes to the project. It reports observed readiness without installing dependencies, opening Xcode, booting a simulator, building, or deploying anything.

`biner build` runs one native Xcode Debug build of a trusted, existing iOS project for the project's declared primary simulator.

## Capability revision 10

`--version` identifies the package, not a published release. Check root help on older installations: some development builds reported 0.9.0 before the version bump. If `capabilities` is unavailable, use the installed command's help. The manifest identifies the compiled target, Git revision, CLI input dirtiness, build type, schema and capability revisions. A clean release-profile build is **not** proof of publication. Unknown Git provenance is never a verified release. No dependencies or accounts are probed by capability discovery.

```sh
BIN="$PWD/target/release/biner"  # from biner-cli after the local build
"$BIN" guide --project "$APP" --step 07 --compact --json
"$BIN" guide --project "$APP" --command setup --json
"$BIN" guide --project "$APP" --step 08 --text
"$BIN" config validate --project "$APP" --json --compact --profile
"$BIN" profile --last --json
"$BIN" profile --command setup --days 7 --json
"$BIN" profile --compare "$FIRST_ID" "$SECOND_ID" --json
```

From 0.22.0, `guide` recognizes consolidated iOS v23.57+ (01–11) and iOS Vibing v2.x (05–11) from matching local headers. `guide --project "$APP" --step 10 --text --with-contracts` appends the prompt and checkpoint rules once in first-citation order. The provenance line indexes the step, not the appended sections. Use `--with-contracts` only on prompts with citations. On an older binary or missing or ambiguous citations, read those local sections directly. Never renumber a project to fit the binary. The universal sprint playbook retains a compatible native index. Use the project’s selected entry and platform policy with the indexed prompt; the index does not require a PDF for direct-to-design work. Use `next` for sprint progress on all platforms, not `guide`.

Guide reads only the selected root's policy and playbook at the applicable studio-relative names (default `AGENTS.md`, `indiehacker.md`). It reindexes local versioned sections on each request. Without `--compact`, a selected step includes its full text. From 0.20.0, `--step NN --text` prints only that step's exact Markdown after the same validation, preceded by one `<!-- file version · section · lines · sha256 -->` provenance line; use it to read a step in one call instead of line ranges of the playbook. A folder without the rules or playbook copy reports that explicitly; never point `--project` at another app instead. Command lookup and compact mode show dependencies, gates, section ranges and content hashes. Read all applicable shared sections and the complete step. Missing, ambiguous or incompatible markers block extraction: read the indicated local sources directly. No master fallback, template sync or project-context dump. The compiled command map is not authority to change a project's policy. Earlier studio layouts retain their numbering: v23.34 omits 03 and v23.35–v23.56 uses 01–15. For v23.11–v23.56, the dependency-ordered map uses Step 09 QA/archive, Step 12 metadata and binary delivery, Step 14 final processed attachment, submission and publication. Existing v23.0–v23.10 files retain the legacy map. Older binaries may show the legacy command map for v23.11; read the actual project-local instructions directly. No release readiness, approval, receipt or provider validation has been relaxed.

Use `--json --compact` only for commands in `compact_commands`. The v1 `format: compact` projection includes an execution ID, actual exit code, status, blocking decisions and service/stage outcomes, not full evidence or approval digests. With `--full-report "$PRIVATE_DIR/new.json"` the same invocation also retains the ordinary JSON in a new 0600 file under an existing canonical, owner-only local directory. Keep it outside repositories and delete it when no longer needed. Check `full_report_error`; never replay a write to recover output. For exact changes, diagnostics, approvals and release evidence use full JSON.

`--profile` opts into local counters only. The effective account's `~/Library/Caches/biner/profiles-v1/` keeps up to 128 atomic 0600 records, 64 KiB and 192 timed spans each. No telemetry, command lines, launch arguments, provider payloads, paths or full reports. Elapsed time is monotonic wall time, not the sum of nested or parallel spans. Counts cover observed Biner subprocesses, explicit responses, retries and instrumented cache decisions. Network totals inside tools are unknown (`total_requests: null`). A partial-profile warning does not alter the operation exit. Compare IDs from the same command and separately confirm equivalent inputs. Execution IDs are not setup, ship or authorization IDs.

## Workflow shortcuts (0.21.0+, capability revision 7)

Use `capabilities --json` to select a supported route. The first three work without an app, credentials or configuration. Pass a regular JSON file or `-` for stdin (4 MiB maximum) to `--input`. Keep private evidence out of Git.

| Need | Command | Evidence boundary |
| --- | --- | --- |
| Compare demand and acquisition projections | [`research evaluate --input - --as-of YYYY-MM-DD --json`](docs/research.md) | Supplied observations, not live research or a product decision |
| Review a candidate PDF | [`brief render --source "$SOURCE" --output "$NEW" --json`](docs/brief-pdf.md) or `brief validate --pdf "$PDF" --output "$NEW" --json` | Add `--baseline "$PRIOR"` for changes. Inspect the rendered pages yourself. |
| Reconcile a brief with design observations | [`brief coverage --scope all --input - --json`](docs/brief-coverage.md) | Structural comparison only, not a design approval or a remote read |
| Prioritize setup work | [`setup --project "$APP" --plan --auth --readiness --json`](docs/setup-readiness.md) | One scoped discovery; omit `--auth` for local planning. Review full evidence before approving a change. |
| Check a delivered build before review | [`release --project "$APP" --archive "$ARCHIVE" --qa-evidence "$QA" --bound-candidate "$BOUND" --preflight --auth --json`](docs/release-preflight.md) | Add `--event-id "$EVENT_ID"` for a launch event. No export, upload, attachment, submission or publication. |

## Biner repository only: Git, releases and manual installs

`git status`, `check`, `pr` and `release` target `github.com/binerlabs/biner`, not application repositories, app tags or App Store delivery. Use the actual repository root, a reviewed clean commit and trusted local tools. `git land` (below) works in any GitHub repository.

```sh
"$BIN" git status --project "$ROOT" --json
"$BIN" git check --project "$ROOT" --trust-reviewed-commit "$SHA" --json
"$BIN" git pr --project "$ROOT" --title "$TITLE" --body-file "$BODY" --plan --json
"$BIN" git release --project "$ROOT" --version "$VERSION" --notes-file "$NOTES" --plan --json
```

`check` executes reviewed code locally in an isolated snapshot with cached dependencies. Optional `--reuse` verifies exact proof, toolchain and artifacts, never GitHub required checks. Use a feature branch for a PR, exact remote `main` for CLI release. A merge is not authorization to release. Prepare the matching package version and approved notes separately. Local plans do not push. For scoped GitHub discovery add `--auth --actor "$LOGIN"` to a plan. Only after reviewing actor, remote, commit, diff and action replace `--plan --auth` with `--execute --approve "$DIGEST"` retaining actor and inputs. PR creation can push the approved branch without force; it never merges or deletes it. Release uses `gh release create` targeting the exact SHA, with a native ZIP, `SHA256SUMS`, provenance and `biner-manifest.json`. Check tag commit and asset digests. On lost replies reconcile the same authorized attempt; never move a tag, overwrite an asset or assume success. `.github/workflows/biner-local-checks.yml` is optional manual dispatch only on main (Linux formatting and locked metadata, no publishing); dispatch can consume minutes. Native checks stay local.

From 0.19.0, `git land` lands a reviewed branch in any repository whose `origin` is a github.com repository the trusted `gh` login can push to (the Biner repository or an app). Without `--execute` it only plans: it reads the repository, the base and branch refs and matching PRs, and lists `result.actions` (`push_branch`, `create_pr` or `reuse_pr`, `merge_pr`, `sync_local_base`). With `--execute` it pushes the current branch without force, fetches the base, opens a PR (title from `--title` or the HEAD subject, body from `--body-file` or the list of commit subjects) or reuses the single open one, merges it with a merge commit pinned to the local HEAD (`sha`), then fetches and fast-forwards the local base (`--base`, default `main`) and switches to it. `result.pull_request` reports `number`, `url`, `state` and `disposition` (`created`, `reused` or `already_merged`); `merge_commit` and `local_base_head` are verified read-backs. A rerun after a partial failure resumes: an already merged PR only syncs the base. It needs a clean tracked tree on a branch other than the base; untracked files stay in place. It never runs Git hooks, force-pushes, deletes branches or creates tags. Blocked codes: `git_repository_unverified`, `git_land_config_unsupported`, `git_land_remote_unsupported`, `git_land_filters_unsupported`, `git_detached`, `git_dirty`, `git_land_on_base`, `git_land_title_invalid`, `git_land_repository_unavailable`, `git_land_permission_denied`, `git_land_base_missing`, `git_land_pr_conflict`, `git_land_pr_draft`, `git_land_remote_diverged`, `git_land_push_unverified`, `git_land_fetch_failed`, `git_land_no_changes`, `git_land_pr_rejected`, `git_land_head_moved`, `git_land_merge_refused` (required checks, reviews or conflicts; the PR stays open), `git_land_sync_failed` and `git_land_local_base_diverged` (both after the merge).

```sh
biner git land --project "$APP" --json
biner git land --project "$APP" --execute --json
```

```sh
"$BIN" update --check --tag "$TAG" --manifest-sha256 "$PIN" --json
"$BIN" update --plan --tag "$TAG" --manifest-sha256 "$PIN" --json
"$BIN" update --rollback --plan --json
```

Only a supported clean native release already running from the trusted manual `~/.local/bin/biner` installation can update itself. Bootstrap older builds manually using the verified procedure below. `v0.9.0` has no update assets. Supply an exact stable tag and the SHA-256 of the approved manifest **from an independent trusted reference**; a hash downloaded beside an archive is insufficient. Check and plan do not replace the binary. Include `--allow-downgrade` on both forward plan and execution for an explicitly approved downgrade. Rollback is local, separately planned and approved. After confirming all other app, installer and CLI sessions are idle, replace `--plan` with `--execute --confirm-idle --approve "$DIGEST"` on the identical plan. Never remove locks, use a package-managed destination or reuse a conflicting backup. Staging verifies native architecture, digest and capabilities before atomic exchange; post-exchange verification failure restores only when safe. Preserve recovery directories and `receipt.json` on interruption. Check both digests before manual recovery.

## Build and install

Use a stable Rust toolchain with Cargo and edition 2024 support. Install `rustfmt` and Clippy for development checks. From the repository root:

```sh
cd biner-cli
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

Use `./target/release/biner` directly from `biner-cli/`. To install manually, first make sure `$HOME/.local/bin` exists and is on your `PATH`. Do not overwrite an existing binary or symlink:

```sh
test ! -e "$HOME/.local/bin/biner" && test ! -L "$HOME/.local/bin/biner" && install -m 0755 target/release/biner "$HOME/.local/bin/biner"
command -v biner
biner --version
```

### Compatibility and later owner-approved updates

Observed locally: macOS 26.6.1 (arm64), rustc/Cargo 1.100.1, Xcode 27.2, XcodeGen 2.46.0, Node 24.14.0, npm 11.9.0. Project generation was exercised, not simulator launch or Astro execution. The supported local target remains a pinned iPhone 17 on an installed runtime, one booted simulator at a time. Provider versions in the setup, observation and research sections are adapter contracts, not live validation. In particular, session `cf` 1.0.0-beta.26 and deployment `cf` 1.1.0 are distinct.

For a **separately approved replacement** only, stop competing writers and use a trusted, canonical, owner-controlled directory. Set `DEST` to the absolute existing binary, `CANDIDATE` to the approved absolute executable, `EXPECTED` to its independently verified SHA-256 and `VERSION` to its approved package version. Run this in a fresh Bash shell on macOS. A successful update keeps a distinct `.previous` backup. Never overwrite an existing backup. For later manual recovery verify the saved old digest and use that backup as the candidate with a fresh backup location.

```bash
# Local replacement rehearsal
set -eu
umask 077
dir=${DEST%/*}
backup=$DEST.previous
test "$dir" = "$(cd -P "$dir" && pwd -P)"
test -O "$dir" && test -d "$dir" || exit 1
(( (8#$(stat -f %Lp "$dir") & 0022) == 0 )) || exit 1
owned() {
  [[ -f $1 && ! -L $1 && -O $1 && -x $1 ]] &&
    [[ $(stat -f %l "$1") = 1 ]] &&
    (( (8#$(stat -f %Lp "$1") & 0022) == 0 ))
}
sha() { shasum -a 256 < "$1" | awk '{print $1}'; }
verify() { owned "$1" && [[ $(sha "$1") = "$EXPECTED" && $("$1" --version) = "biner $VERSION" ]]; }
owned "$DEST" || exit 1
owned "$CANDIDATE" || exit 1
[[ ! -e $backup && ! -L $backup ]] || exit 1
old=$(sha "$DEST")
printf 'Keep old SHA-256: %s\n' "$old"
stage=$(mktemp -d "$dir/.biner-update.XXXXXXXX")
install -m 0700 "$CANDIDATE" "$stage/new"
verify "$stage/new" || exit 1
cp -p "$DEST" "$stage/old"
[[ $(sha "$stage/old") = "$old" ]] || exit 1
ln "$stage/old" "$backup"
unlink "$stage/old"
owned "$backup" && [[ $(sha "$backup") = "$old" ]] || exit 1
owned "$DEST" && [[ $(sha "$DEST") = "$old" ]] || exit 1
mv -f "$stage/new" "$DEST"
if ! verify "$DEST"; then
  owned "$DEST" && [[ $(sha "$DEST") = "$EXPECTED" ]] || exit 1
  cp -p "$backup" "$stage/restore"
  [[ $(sha "$stage/restore") = "$old" ]] || exit 1
  mv -f "$stage/restore" "$DEST"
  [[ $(sha "$DEST") = "$old" ]] || exit 1
  echo 'Verification failed; restored the previous binary.' >&2
  exit 1
fi
rmdir "$stage"
```

If the destination changed independently, stop and inspect the private backup and staging files instead of overwriting it. Never use this process to infer release authority. A merge is not a release: only after separate approval read `Cargo.toml` at the exact approved commit and run `gh release create v<version> --target <commit-sha> --notes-file <approved-notes>` with that package version. No app tags or delivery are involved.

## Plans and approvals

Automation commands share `--project PATH`, `--timeout SECONDS` (1–3600, default 900) and `--json`. Select an app explicitly or run inside its checkout unless the command requires an explicit root or a studio. A runtime JSON response is one v1 object followed by LF. Inspect `status`, `stage`, `result`, `artifacts` and `failure`. Exit 0 means the requested operation completed, including a `PLANNED` report with blockers. It does not mean every item passed. Exit 1 indicates invalid input data, execution or verification failure; 2 is command syntax (stderr only); 3 means a required prerequisite, approval or observation is missing. Stop dependent work on pending, failed, blocked or untested required checks. See the separate doctor and build formats below.

- `init`, `setup`, `metadata`, `deploy`, `ship`, `clean` and `aso --track` default to planning. `qa` runs local tests unless `--plan` is specified. `status` defaults to local observations. `metrics` and ordinary `aso` research explicitly request reads.
- Local plans do not bootstrap manifests, sign, run app or site code, or contact accounts. For a remote diff, use `--plan --auth`. Scoped reads may persist private approval plans and acquire local locks. Never derive consent from a plan, a project file or context. Inspect targets, changes and release mode before selecting a digest. Keep the same flags, project and inputs when switching to `--execute --approve SHA256`. An unchanged resource needs no change authorization. `init --execute` authorizes missing local paths only. `ship` always needs its own approved digest.
- The effective user's `~/Library/Caches/biner/automation-v1/<root-hash>/` holds plans, bindings, intents, QA, runs and research. Keep it private. Don't delete an intent or edit a checkpoint to bypass a gate. If a write times out, check the exact remote resource before retrying. Biner requires read-back; a changed target, new parent ID or different action may require a fresh plan. Resolve conflicts outside Biner instead of forcing a replacement.
- Keep app identity in `biner.toml`. Optional app-root `biner.automation.toml` contains only operational goals. Start with `schema_version = 1` and `scope = "app"`; merge the relevant tables below once, without duplicate headers. Unknown fields are rejected. Use regular owned files, no symlinks, and app-relative input paths unless a private external file is explicitly required. Never store management secrets in these manifests or pass secrets on the command line. `PROJECT_CONTEXT.yaml` records evidence, not approval.

### `init` and `setup`

```sh
APP="$PWD/Orchard"
biner init --project "$APP" --name Orchard --slug orchard --integration asc --plan --json
biner init --project "$APP" --name Orchard --slug orchard --integration asc --execute --json
biner setup --project "$APP" --plan --json
biner setup --project "$APP" --service asc --plan --auth --json
biner setup --project "$APP" --service asc --execute --approve "$SETUP_DIGEST" --json
```

Create one directory under an existing trusted v1 studio, or adopt an existing app. For a new app use a lowercase ASCII slug with internal hyphens, and either `--bundle-id org.example.orchard` or the studio prefix. Repeat `--integration` to declare additional services. Init creates only missing `biner.toml`, `PROJECT_CONTEXT.yaml`, `docs/aso`, `docs/qa`, `app-store/metadata` and `app-store/promotions`. Resolve conflicting declarations yourself; rerunning does not overwrite them. The identity is planned, not registered. Supply the native project, scheme, workflow, approved inputs and design exports separately.

Setup covers enabled integrations, or one `--service` from the table below except OpenASO. Dependencies may be read but are not selected for writes. Inspect `result.services` even on partial failure. A project, SDK binding, verified live behavior and approved delivery are separate claims.

`setup` and `status` accept `--jobs 1..3` (default 2) for independent reads. Full ASC, CloudKit and RevenueCat setup share an Apple lane. The wall deadline includes independent provider budgets; writes and exact read-back remain serialized. Use 1 for serial discovery. After `setup --project "$APP" --plan --auth --json`, retain `result.run_id`, not the profiling ID. `setup --project "$APP" --resume "$RUN_ID" --plan --auth --json` rechecks unresolved, pending or stale services. Since 0.13.0 a service with status `PENDING` has no current blocker or approval need but lists `deferred` checks (`check`, `reason`, `consuming_step`) that a later workflow step consumes, with `failure_category: "later_gate"`. PENDING is never PASS, is never reused as evidence, exits 0, and `--only-blocked` rechecks it. `--only-blocked` hides unchanged historical successes; `--refresh` forces all reads. These switches require authenticated resume and are mutually exclusive. Historical observations (at most 24 hours for reuse) are not current PASS, permission, runtime proof or write authorization. Reconcile pending intents on the exact target; start a new reviewed plan after drift. `ship` does not consume historical setup success as fresh discovery.


| Service / contract | Fixture-backed scope | Boundary or next step |
|---|---|---|
| `asc` 7.16.0 | Registration, existing app, version, incremental catalog, metadata, analytics, delivery | Create the ASC app record separately. Confirm legal declarations, access, prices and existing review items. |
| `cloudkit` via ASC 7.16.0 | iCloud capability, team/container, profile, schema validation and comparison | No schema promotion or container creation. Sync needs native QA. |
| `revenuecat` rc 1.0.1 | Apple app, catalog links, SDK configuration, filtered charts | Supply a verified project and configure Apple credentials separately. |
| `sentry` 4.7.0 | Scoped project creation, SDK binding, Explore counts | Supply an existing team. No events or default rules. |
| `posthog` Cloud API US/EU | Project discovery/creation, SDK binding, aggregate queries | Existing org capacity only. No billing changes, other hosts or captures. |
| `cloudflare` v4, cf 1.1.0 | Routing verification, static assets Worker via deploy, HTTPS checks | No shared Worker, arbitrary bindings, domain takeover or DNS repair. |
| `openaso` MCP 0.7.0 | Research and separately approved additions to existing tracking | No automatic tracking, app creation, linking or forced refresh. |

### `scaffold` — new local infrastructure only

```sh
biner scaffold --project "$APP" --name Orchard --slug orchard --bundle-id org.example.orchard \
  --template-version 1 --deployment-target 18.0 --marketing-version 1.1.0 --build 41 \
  --no-integrations --workflow-source "$RULES" --astro --plan --json
```

Review paths, hashes and identity, then replace `--plan` (default) with `--execute`. Instead of `--no-integrations`, repeat `--integration SERVICE` for the approved set. Use a new destination or a matching `init` root under a v1 studio. Approved rules and workflow files come from the studio or optional `--workflow-source` at the policy-relative paths. The app folder may already hold workflow documents: declare each root file, such as `APP_RESEARCH_RESULT.md` or `PRODUCT_VISUAL_DESIGN_BRIEF.pdf`, with a repeated `--workflow-input NAME` (0.13.0+) using the identical set for plan and execute. Each must be an owned regular file at the project root. Declared inputs are never hashed, created, modified or recorded in `biner.scaffold.json`; `result.workflow_inputs` lists them. A `manual.md` identical to the studio master beside the policy files and an existing `.git` directory are accepted without declaring. Undeclared files, symlinks and names that match Biner paths still fail with `scaffold_conflict`; invalid names fail with `scaffold_workflow_input`. Keep them outside generated source, test, configuration, website and Xcode bundle directories. The first file, `biner.scaffold.json`, binds the exact template for interrupted runs. Rerun **before** adding or editing files or generating Xcode output. Existing content is never replaced.

Without `--generate`, run `xcodegen generate` separately. With it, plan and execute using the same approved inputs and a trusted installed XcodeGen. Verify `result.xcode` and rerun with identical inputs before editing outputs. Creation is not compilation, provider setup or runtime proof. Template 1 retains the empty app, unconnected protocols and optional Astro 7.5.0 skeleton. No installer, live account or deployment is invoked.

Template 2 (`--template-version 2`) adds lifecycle and test seams. `--preset ios-freemium` or `--preset ios-hard-paywall` records a previously approved model with RevenueCat, not a decision or paywall. For explicitly enabled integrations supply `--sdk-spec FILE` (JSON `schema_version: 1`, optional exact `revenuecat: "5.43.0"`, `sentry: "8.57.0"`, `posthog: "3.88.0"`, `cloudkit_container` with the approved iCloud identifier). `--swift-lock FILE` supplies the approved SwiftPM v2/v3 resolved graph for SDK generation. No keys in the spec. Review the generated adapters, inject verified public settings separately and connect the app's approved consent, entitlement, private sync, restore and diagnostic workflows. Generated, bound, compiled and runtime-tested are separate states.

For template 2 `--astro`, supply `--astro-content FILE` (JSON v1: `schema_version`, HTTPS `origin`, `contact_email`, `landing`, `privacy`, `support`, `not_found`; each page has `heading`, `description`, `paragraphs` array). Supply approved `terms` or external `eula_url` as applicable, and `cloudflare: {name, compatibility_date}` only for the approved Worker. Use `--astro-lock FILE` for the matching npm v3 lock. Missing inputs are not production readiness. Prepare dependencies separately before `deploy --build-only`; do not publish or substitute generic legal copy.


## Build usage

For a development loop use `run --if-changed --project "$APP" --json` instead of `--no-build`. Reuse requires a verified prior product, the same pinned target and toolchain, and unchanged on-disk inputs across checks. Dirty and untracked files count. Unproven graphs (including external inputs, dynamic build phases, workspaces and unsupported dependencies) rebuild normally. Installation still runs. Inspect `source_reuse`, `build_disposition`, `installation_disposition`, `launched` and `process_status`: a launch PID is not a liveness guarantee. From 0.14.0, `source_reuse_detail` names the first input that prevented a proof and why, for example a folder that is group- or world-writable (Xcode can recreate shared workspace folders this way; remove the bits with `chmod -R go-w` on that folder) or a symbolic link. From 0.17.0, before proof and lineage checks (`run --if-changed`, `test`, `watch`, `qa`, `archive`), Biner removes group and other write bits from real directories and regular files owned by you inside each `xcshareddata` folder of an Xcode project or workspace at the project root or one level below. Symbolic links, entries owned by another user and every other writable input are left unchanged and still block the proof.

From 0.20.0 the native graph proof behind `run --if-changed` and `test` product reuse accepts what XcodeGen and Xcode generate for typical apps: the project-level default compiler switches (`CLANG_CXX_LANGUAGE_STANDARD`, `CLANG_CXX_LIBRARY`, `ENABLE_STRICT_OBJC_MSGSEND`, `GCC_NO_COMMON_BLOCKS`, `GCC_DYNAMIC_NO_PIC`, the two default `CLANG_ANALYZER_*` keys, `GCC_PREPROCESSOR_DEFINITIONS` of plain `NAME[=VALUE]` tokens), `SUPPORTS_MACCATALYST`-style platform switches, `SWIFT_APPROACHABLE_CONCURRENCY`, `SWIFT_UPCOMING_FEATURE_*` and remote Swift packages when the project's `Package.resolved` pins every package to a remote source-control revision (the lock is a hashed input; local package references and package plugins still rebuild). Earlier releases reported `development_graph_unsupported` for every XcodeGen project, so reuse never engaged. `source_reuse_detail` and `build_reuse_detail` now name the first unsupported construct, for example `Debug build setting PUSH_ENVIRONMENT` or `a PBXShellScriptBuildPhase in target App`. Custom user-defined settings stay unsupported because the proof cannot tell them from tool or search-path settings. A fresh `scaffold` declares `SUPPORTED_PLATFORMS = iphoneos iphonesimulator` for the app target, and a missing simulator platform now fails preflight with that exact remedy instead of the generic Debug-platform message.

From 0.17.0, repeated `test` runs reuse built test products. After a run that verified at least one test, Biner saves a private receipt of the development-input proof, toolchain, test plan and built test targets. The next `--only` or `--affected` run (or a plain run) on unchanged inputs uses `test-without-building` when its targets were built; any build, run that compiles, or input change invalidates the receipt. `result.build_reuse` reports `reused_current`, `no_test_receipt`, `inputs_changed`, `selection_not_built`, `reuse_failed_rebuilt` (reused products produced no result bundle, so Biner rebuilt once with the same selection) or the proof failure code with `build_reuse_detail`. QA batches never reuse.

```sh
biner test --project /example/App --only 'UnitTests/SmokeTests' --json
```

From 0.19.0, `test --attachments` exports every XCResult attachment, not only failures, into a private `attachments` directory next to the result bundle (artifact `test_attachments`). `result.attachments[]` lists up to 200 files in manifest order with `test`, `name`, `path`, `failure` and `preview`: for a PNG or JPEG, a downscaled PNG whose long edge is at most 960 px (the original itself when already small; `null` for other files or when it cannot be decoded). Failure mapping in `result.failures[].attachment_files` is unchanged. It cannot combine with `--affected`.

```sh
biner test --project /example/App --only 'UITests/OnboardingTests' --attachments --json
```

From 0.18.0, a `test` run with failures exports the failure-associated XCResult attachments (for example screenshots and UI hierarchies) into a private `failure-attachments` directory next to the result bundle (artifact `failure_attachments`). Each `result.failures[]` entry whose test is uniquely identified lists up to 8 files in `attachment_files` (`name`, `path`). `result.attachments_status` is `exported`, `none` (no failure attachment), or the export failure code such as `attachments_unavailable`; an export problem never hides the test failure. QA batches are unchanged.

`run --observe` (0.17.0+) follows a successful launch with one observation in `result.observation`: a settled screenshot path (`screenshot_status`, artifact `device_screenshot`), interactable accessibility elements from trusted idb (`accessibility_status`, `ui_tool_unavailable` when idb is missing) and app logs since launch (`logs`, `logs_status`). Each part records `captured` or its own failure code without failing the run; an attributed crash fails with `app_crashed`.

```sh
biner run --project /example/App --if-changed --observe --json
```

From 0.19.0, `result.observation.screenshot_preview` is a copy of the observed screenshot whose long edge is at most 960 px (the screenshot itself when already small; `null` if no preview could be written), and `screenshot --preview` writes the same kind of copy beside the capture (`<name>.preview.png`, `result.preview` with `path`, `width`, `height`); the full-size capture is unchanged. View previews instead of resizing captures by hand.

`run --fresh` (0.19.0+) uninstalls the app from the pinned simulator before installing, so it launches with an empty data container for first-launch and onboarding checks. `result.fresh_disposition` is `uninstalled` or `not_installed`; `uninstall_unverified` fails the run if simctl still reports the app. Keychain items and privacy decisions may persist across reinstalls.

```sh
biner run --project /example/App --fresh --observe --json
```

`ui` (0.17.0+) drives the active pinned simulator through trusted `idb` and `idb_companion` executables on `PATH` outside the project; Biner never installs them. Each call starts a private companion on a socket in a new `0700` temporary directory and stops it afterwards. Repeat `--action` up to 16 times: `tap:X,Y`, `tap-id:ID`, `tap-label:LABEL`, `type:TEXT`, `swipe:X1,Y1,X2,Y2`, `wait-id:ID`, `wait-label:LABEL` (coordinates 0–4096 points, text 1–256 bytes), and from 0.18.0 `pause:MS` (1–10000 ms, local wait, no idb call). Actions run in order and stop at the first failure; `result.actions` reports each as `done`, `failed` or `not_run` and never echoes text values. With `--describe`, or without actions, `result.elements` lists up to 200 interactable elements (label, id, value, role, frame). `--wait-timeout` bounds waits (1–60 s, default 10). Failure codes: `ui_tool_unavailable`, `ui_companion_failed`, `ui_action_failed`, `ui_element_not_found`, `ui_describe_unverified`. It never boots or switches simulators.

```sh
biner ui --project /example/App --action tap-id:onboarding.continue --action type:Ada --action wait-label:Home --json
biner ui --project /example/App --describe --json
```

From 0.18.0, `ui --record` and `test --record` capture the active pinned simulator with `simctl io recordVideo --codec=h264` around the actions (and description) or the whole test run. Recording starts only after simctl reports the first frame and stops with SIGINT so simctl finalizes the file; the MP4 is validated, made `0600` and kept in a new `0700` directory in the private Biner cache. `result.video` reports `path`, `duration_ms` and `bytes` (artifact `device_video`). Failure codes: `recording_failed` and `recording_unfinalized` (the partial video is discarded). An action or test failure takes precedence over a recording failure. `test --record` cannot combine with `--affected`. Use it as motion evidence, for example with `pause:MS` between steps.

```sh
biner ui --project /example/App --record --action tap-id:onboarding.continue --action pause:800 --json
biner test --project /example/App --only 'UITests/OnboardingTests' --record --json
```

`sim` (0.17.0+) changes settings on the active pinned simulator in a fixed order: `--appearance light|dark`, `--content-size` (simctl Dynamic Type sizes, such as `large` or `accessibility-extra-large`), `--increase-contrast enabled|disabled`, from 0.18.0 `--reduce-motion enabled|disabled`, repeated `--privacy grant|revoke|reset:SERVICE` (at most 8, always scoped to the app's bundle identifier), `--status-bar clean|clear`, `--location LAT,LON|clear` and `--open-url URL`. Appearance, content size, contrast and Reduce Motion are read back (`sim_read_back_mismatch` otherwise); other settings report `read_back: not_available`. Reduce Motion writes the simulator's `com.apple.Accessibility` `ReduceMotionEnabled` default and applies to apps launched afterwards: relaunch with `run --no-build`. Reports show only the scheme of an opened URL. It never boots or switches simulators.

```sh
biner sim --project /example/App --appearance dark --content-size accessibility-large --privacy grant:photos --json
```

`test --affected` seeds a private baseline after a successful full requested suite. Only unambiguous exclusive test-target changes narrow selection; see `result.affected` for rationale and exclusions. Do not combine with `--only` or use as release evidence. `watch --project "$APP" --once --json` requires the active authorized simulator. For repeated serialized launches omit `--once`; bound with `--max-builds 5 --debounce-ms 400 --timeout 300`. Ctrl-C cancels. No background service or takeover.

`logs --project "$APP" --follow --limit 50 --timeout 30` emits attributed, redacted NDJSON event records and a terminal `end` record, not a normal report. Do not combine with `--json`, `--since` or `--compact`. Treat partial streams as diagnostics only. `diagnose --json` reads a single full build/run/test/logs/QA/watch JSON report from stdin or `--input FILE` (8 MiB maximum). It never executes remediation or echoes raw external messages. Unknown failures stay unknown.


For an approved Debug build **and** launch use `biner run --project "$APP" --json` once, not `build` then `run --no-build`. `result.build` records the scheme, configuration, `passed`, Xcode exit code and diagnostic counts independently of installation and launch. It is null when no compile was attempted. Check the overall status, `stage`, `installed` and `launched` separately. If incremental output omits the product path, the settings lookup uses the same DerivedData without updating packages or resolving different versions. Compilation itself retains Xcode's normal resolution. Use `build` alone for compile-only work.

```sh
biner build --help
biner build
biner build --project "/path/to/My Project"
biner build --project "/path/to/My Project/My App.xcworkspace" --timeout 900 --json
```

Without `--project`, build uses the project discovery rules below; it does not fall back to environment mode. An explicit path can select a directory, `.xcodeproj`, or `.xcworkspace`. Build requires an existing, valid `project.pbxproj` and an unambiguous shared scheme whose running entries identify exactly one iOS application. The app must have a Debug configuration and verifiable iOS Simulator support and deployment minimum. Build does not generate XcodeGen output or check that it is up to date. It validates `biner.toml`, creating it only if missing and never overwriting it.

Use a full Xcode installation selected by `DEVELOPER_DIR` or `xcode-select`. In versioned configuration, set `machine.primary_simulator_udid` in the studio's private `biner.local.toml`. The pin must identify an available iPhone 17 on an installed iOS runtime compatible with Debug and the Mac. At most one simulator may be booted across the host. The primary can be shut down, and a sole unrelated booted device is allowed. Build does not create, boot, shut down, or otherwise change simulators. Build does not require remote IDs or authentication.

`--timeout` takes 1–3600 seconds (default 900). It covers native Xcode execution and draining both output streams, not preflight. The command terminates the build process group on timeout or cancellation, but cannot contain independently detached processes or clean up after Biner itself is killed with `SIGKILL`.

The cache lives under the effective account's `~/Library/Caches/biner/build-v1/`. Builds of the same project/bundle/scheme share one incremental DerivedData slot; contention fails immediately. Each attempt keeps its own private `xcodebuild.log`, capped at 32 MiB, even on failure. Biner does not delete these artifacts automatically. Logs are raw and can contain secrets, as can Xcode caches. Keep them local; do not upload or commit them. Diagnostic summaries try to redact likely credentials but are not guaranteed secret-free.

Run build only on a checkout you trust. Native Xcode can run project build phases, resolve Swift packages over the network, use normal signing configuration and account state, and write to the checkout and Xcode-managed caches. Biner does not add signing or provisioning options, generate the project, or run unrelated tasks. A successful build does not establish runtime behavior or release readiness.

### Build report

Text starts with `BUILD PASS` or `BUILD FAIL` and shows up to eight diagnostics. `--json` writes one compact v1 object plus LF to stdout, including on runtime failure. Usage and report write errors go to stderr.

| Result | Status | Exit |
| --- | --- | ---: |
| Native Xcode exits zero after complete output drain and cleanup | `PASS` | 0 |
| Preflight or execution fails | `FAIL` | 1 |
| Report write/flush fails | No complete report guaranteed | 1 |
| Invalid CLI usage | No report | 2 |

- `schema_version: 1`, `cli_version`, `command: "build"`, `status`, `configuration: "Debug"`, and `duration_ms` (including preflight).
- `project_path`, `scheme`, `destination_udid`, `xcodebuild_exit_code`, `derived_data_path`, `app_path`, and `log_path` are `null` until known. With versioned config, `destination_udid` remains `null` and the primary pin is redacted from structured native diagnostics. Raw native logs remain private. Paths are absolute, lossy UTF-8 strings. The native exit code is `null` if no numeric exit was observed.
- `app_path` is only reported on success when current Xcode validation output identifies exactly one verified `.app` under `DerivedData/Build/Products/Debug-iphonesimulator`. An incremental run with no new validation record, a custom location, missing or invalid products, or ambiguous evidence can leave it `null`.
- `diagnostics` contains `{severity, file, line, column, message}`, errors first and then warnings, in observation order within each severity. Missing file and coordinates are `null`. `error_count` and `warning_count` count retained unique diagnostics only (up to 50 per severity). `diagnostics_truncated` marks dropped or abbreviated evidence or incomplete output drain. `log_truncated` marks bytes omitted by the log cap.
- `failure` is `null` on `PASS`; on `FAIL` it contains a `code` and a remediation `message`. Codes: `invalid_project`, `xcode_unavailable`, `destination_unavailable`, `cache_busy`, `spawn_error`, `io_error`, `timeout`, `cancelled`, `xcodebuild_failed`. Since 0.13.0 `invalid_project` messages (and `config validate` as `Cause:`) name the YAML/TOML file and line/column of a parse failure, and for identity conflicts the `biner.toml` field and the `PROJECT_CONTEXT.yaml` path. Values are shown only for name, slug, bundle ID, ASC app ID and CloudKit container; other bindings report presence only.

## Simulator QA and distribution

All six commands accept `--project <PATH>` (directory, `.xcodeproj`, or `.xcworkspace`), `--json`, and `--timeout <SECONDS>` (1–3600, default 900). Project discovery is the same as `build`. The deadline bounds managed native execution, state polling, and artifact streaming; it cannot interrupt every synchronous filesystem operation or prevent independently detached native processes from continuing. Run only against trusted checkouts: Xcode can execute project build phases, resolve dependencies, and use existing signing state.

```sh
biner run --project /example/App --json
biner run --project /example/App --no-build
biner run --project /example/App --launch-arg=-app-test-fixture --json
biner test --project /example/App --kind unit --only 'UnitTests/SmokeTests/testLaunch' --json
biner test --project /example/App --kind ui --only 'UITests/Edit/testSave' --only 'UITests/Edit/testUndo' --json
biner logs --project /example/App --since 10m --limit 50 --json
biner screenshot --project /example/App --json
biner archive --project /example/App --export --json
biner release --project /example/App --archive "$ARCHIVE" --json
```

The simulator commands select the exact pinned **primary** iPhone 17 by default. Use `--simulator peer` only for an explicit, sequential CloudKit phase, and only with positive CloudKit evidence and a distinct configured peer. Biner coordinates simulator operations across projects through an owner-private nonblocking lock. It checks the selected Xcode's entire visible inventory before and after state transitions. If that inventory contains multiple booted devices, an unrelated booted device, an unidentified pin, or an unresolved transition, Biner stops; it does not shut down an unrelated simulator. The lock does not coordinate Xcode, other users or third-party processes. Biner never creates, clones, erases or downloads simulators and never selects a physical device.

| Command | What it verifies | What it does not verify |
| --- | --- | --- |
| `run` | Incremental Debug build, target-specific simulator product, installation, exact bundle launch and PID | The process stayed alive or the intended screen appeared |
| `test` | Shared Debug Test action and default test plan, one pinned destination, actual XCResult counts and selected tests, with parallel testing off; exported failure attachments (`failure_attachments`) and, with `--record`, a finalized private video (`result.video`, `device_video`) | Universal purchase assertions, CloudKit convergence, accessibility matrices or physical-device QA |
| `logs` | Recent events attributed to the installed app and matching local crash reports | Complete telemetry, logs purged by the OS, or crash absence |
| `screenshot` | A complete device PNG, pixel dimensions and capture time | Foreground app, feature correctness or visual parity |
| `ui` | Ordered idb actions completed on the active pin and the reported interactable elements; with `--record`, a finalized private H.264 video (`result.video` with `path`, `duration_ms`, `bytes`; artifact `device_video`) | Visual correctness, animation quality or that an action had the intended app effect |
| `sim` | simctl accepted each setting; appearance, content size, contrast and Reduce Motion read back | The app's handling of the setting |
| `archive` | Release device target, signed `.xcarchive` identity and, with `--export`, signed App Store IPA identity and SHA-256 | Apple processing, distribution approval or QA |
| `release` | Local plan or explicitly authorized, freshly reconciled ASC delivery stages | Apple review timing or storefront availability from submission alone |

Version 0.12.1 fixes an archive verification error that could reject a valid signature after Xcode successfully archived. If 0.12.0 exited with `signing_unverified` and produced no receipt, rerun `archive` with the fixed binary. Do not change valid signing credentials or use the unreceipted archive for delivery.

- `run --no-build` revalidates the last product verified by `run` against its private receipt, including the app tree digest, bundle and Mach-O platform. It does not compare source inputs or guarantee the last product matches current source. A Biner build or test that may replace the shared product invalidates the receipt. Running again restarts only the selected app and never uninstalls it. `run` and `test` may initialize a missing app manifest; `run --no-build` does not.
- Use repeated `run --launch-arg=ARG` options only with arguments supported by the selected Debug app, such as an isolated QA fixture. Arguments are appended literally after the bundle identifier, with no shell parsing. Biner does not print their values or read launch arguments from the shared scheme. Limit: 32 arguments, each 1–512 bytes without control characters. Do not pass secrets as launch arguments.
- `test --kind all|unit|ui` defaults to `all`. `--only <TEST-ID>` accepts a configured Xcode target, suite or case identifier and checks the executed identities. Xcode uses the selected shared scheme's Debug Test action and its default plan when configured. An empty suite, skipped-only or expected-failure-only result does not pass. Counts and an XCResult reference can be reported on native failure. The reader supports XCResult test-results schema `0.5.0`. Use the app's own StoreKit Testing or RevenueCat Test Store assertions for purchase QA, and its own primary/peer assertions for CloudKit; generic Biner reports leave those conclusions `NOT_TESTED`. From 0.14.0 a selection that makes Xcode run no test fails with `selected_tests_not_found` and lists the selectors; for a new test file in a generated project (for example XcodeGen), regenerate the project first.
- From 0.14.0, `test --test-env NAME=VALUE` (repeatable, at most 8 distinct names) forwards a non-secret value to the test process as `TEST_RUNNER_NAME`, for an explicitly gated test such as a CloudKit Development schema initialization. Names use `A–Z`, `0–9` and `_`, start with a letter and cannot start with `BINER_` (reserved for `qa`); values are at most 256 bytes without control characters. Reports list `result.test_env` names only, never values. Never pass credentials. `qa` does not accept it.
- From 0.11.0, repeat `--only` for up to 32 independent, non-overlapping literal `Target[/Suite[/Test]]` selections on the same inputs and pin. One serial Xcode invocation shares the timeout and XCResult; order is not guaranteed. Each selection must appear, every observed case must pass and totals must agree. A missing or unexpected selection fails verification; skipped or expected-failure cases without failures block the group (`test_selection_incomplete`). Inspect full JSON counts, cases and the private bundle for incomplete results. Do not combine with `--affected`. Keep stateful or ordered checks, CloudKit phases and release QA separate. On older binaries run one selector per invocation.
- `logs` and `screenshot` require the chosen device to be the sole active pinned simulator. Neither boots, switches, launches, initializes configuration, or changes device settings. Logs accept `1m` through `24h` (`m`, `h`, or `d`; default `10m`) and 1–500 entries (default 50). Unified logs use an exact installed executable, or an exact app subsystem and matching executable in a prior installation on the same device. Local `.ips` attribution requires the intended bundle and device container. Source statuses mark unavailable or partial collection separately; zero reports does not prove no crash occurred.
- `screenshot --output <PATH>` publishes a new `.png` in a canonical, owner-controlled directory. It refuses symlinks, traversal and existing names. From 0.14.0, a parent that resolves through a symbolic link (macOS `$TMPDIR` is under `/var`) is still refused, and the error names the canonical directory to use, for example `$(realpath "$TMPDIR")`. Without `--output`, it writes to a unique private cache directory. Output is mode `0600`; an explicit location can still expose an image through backups, synchronization or Git. A device capture can contain system overlays or account information. Do not share it by default.
- `archive` resolves the scheme's Release Archive action without any simulator inventory or peer requirement. It uses `generic/platform=iOS`, existing signing assets, and no provisioning updates. `--export` uses local `app-store-connect` export, does not change build numbers or upload, and requires a matching, unexpired App Store provisioning profile and distribution signature. A verified development-signed archive is not a distribution-signed IPA. Export failure leaves verified archive evidence intact. Unsupported or ambiguous signing, paths, archive payloads, SDKs or export formats fail closed.

### New operation reports

The six commands above emit one compact JSON object and LF on stdout with `--json`, including operational failures. Usage and report-write errors go to stderr. The v1 envelope is:

- `schema_version`, `cli_version`, `command`, `status`, `duration_ms`, `project_path`, and `stage`.
- `result`: a command-specific object. Unknown or unobserved fields are `null`. Simulator roles are symbolic; no machine pins are shown.
- `diagnostics`: bounded build-style `{severity, file, line, column, message}` rows. `diagnostics_truncated` marks clipped, dropped or incomplete diagnostic evidence; `logs_truncated` marks clipped native log bytes.
- `artifacts`: `{kind, path}` references to existing local artifacts. Logs, images, XCResults, archives and receipts are private; the report never embeds binaries. Keep raw artifacts local. Redaction of structured messages is best-effort.
- `failure`: `null` on success, otherwise `{code, message}` with remediation.

| Operation result | Status | Exit |
| --- | --- | ---: |
| Requested action verified, including a local-only release plan | `PASS` | 0 |
| Runtime, policy, artifact or report-write failure | `FAIL` | 1 |
| Invalid usage, including conflicting release flags | — | 2 |
| Missing required evidence, native prerequisite, or pending remote processing/distribution | `BLOCKED` | 3 |

`run` returns build disposition, role, product path, bundle, install/launch observations and PID. `test` returns kind, plan, native exit, counts (`passed`, `failed`, `skipped`, `expected_failures`), cases, failure snippets, source locations and attachment identifiers when available. `logs` returns timestamps, severity, category, messages, source coverage and attributed crash summaries. `screenshot` returns path, width, height, Unix capture time and `foreground_verified: false`. `archive` returns iOS identity, signing class and archive/IPA digests. `release` returns intended/observed actions, verified artifact identity/digests, QA and remote evidence flags, existing release mode, and bounded ASC readiness check IDs.

Private artifacts are under the effective account's `~/Library/Caches/biner/`: `build-v1/` for Debug DerivedData, product receipts, raw build/test logs and XCResults; `screen-*` for default screenshots; `release-v1/attempt-*` for distribution logs, archives, export options, IPAs and the archive receipt; `release-v1/reconcile/` for release locks and receipts. Do not copy raw receipts or artifacts into shared reports. Biner does not purge them automatically.

### `version` — local app versions, not the CLI version

```sh
biner version --project "$APP" --show --json
biner version --project "$APP" --set 1.2.0 --build 42 --plan --json
biner version --project "$APP" --set 1.2.0 --build 42 --execute --approve "$DIGEST" --json
```

`--show` inspects the selected generated project, generator, XCConfig and `[release]` without checking out, generating or building anything. `write_eligible` is a static source check only. For changes, use one shared literal `MARKETING_VERSION` / `CURRENT_PROJECT_VERSION` pair included by both Debug and Release, with matching literal strings in `biner.automation.toml`. Both numbers are explicit (one to three numeric components). Direct PBX or YAML settings, dynamic inputs and conflicts are not editable. Generation alone does not verify effective archive settings.

Plan by default. Keep a clean committed app checkout with both files tracked. Review the exact file changes and approve only that digest. A matching configured local app tag, unsafe delivery evidence or known build reuse blocks preparation. Absence of local evidence does not prove a build unused remotely. An unchanged request needs no digest. On `version_recovery_required`, stop writers and keep the private `automation-v1/<root-hash>/version` originals and `pending.json`; compare hashes before manual recovery and verify both declarations before clearing a resolved marker. Never force recovery over an intervening edit. There is no upload, tagging or CLI upgrade; `biner --version` still prints the package version.

### Release authorization and evidence

`ARCHIVE` must be the exact `xcarchive` path returned by `biner archive`; keep it with its private archive receipt at that path. Biner does not scan for an archive or accept arbitrary IPAs. The default command validates local artifacts and prints `PLANNED`; it performs no ASC requests or mutations, and does not export. The plan says when execution would first export an IPA locally.

Only run the following for an owner-authorized action. These flags do not grant permission to create an app or version, change metadata/configuration, change pricing or IAP state, or sign in to any account.

```sh
# Upload and attach only; does not submit or publish.
biner release --project /example/App --archive "$ARCHIVE" --qa-evidence "$QA" --execute --json

# Upload/attach if needed and submit this version for App Review.
biner release --project /example/App --archive "$ARCHIVE" --qa-evidence "$QA" --execute --submit --json

# Request publication only for an already approved manual-release version.
biner release --project /example/App --archive "$ARCHIVE" --qa-evidence "$QA" --execute --publish-approved --json
```

Since 0.16.0, an execute run waits for Apple processing within `--timeout` (at most 20 minutes, polling every 10 seconds) and attaches in the same invocation; `asc_processing` means that window elapsed, so rerun the same command later. Before the first upload of a version and build, if the only matching ASC upload is an empty reservation (`AWAITING_UPLOAD`, no build, no upload files) and no local upload intent exists, Biner rechecks it after one polling interval, deletes it only after readiness validation passes, reads back its absence and reports the ID in `result.discarded_upload_reservation`. `xcodebuild -exportArchive` (used by `biner archive --export`) creates such a slot during its App Store symbols step. Any other existing upload or build remains `upload_provenance_ambiguous`.

Write actions require the app's owner-only scoped `.asc/config.json` and ASC CLI **7.16.0** from a trusted absolute path outside the project. There is no Keychain, inherited token, or global account fallback. Biner checks the exact iOS version, app and bundle registration under one credential. Apple can omit the app relationship on bundle registrations. In that case, pin `app.asc_app_id`: the numeric ID must match a unique app with the exact bundle ID and a unique iOS-compatible registration on the declared team prefix. Conflicting links and legacy prefixes that differ from the team ID block delivery. Scoped reads use ASC's `--read-only` guard. Raw credentials and ASC responses are not included in reports. No real delivery is required to test this adapter.

`--qa-evidence` refers to an owner-approved, mode-`0600` JSON file at a canonical path. It is an attestation from the existing app workflow, not evidence Biner generates or a replacement for `PROJECT_CONTEXT.yaml`. Use the archive report's exact identity and digest; record references to actual source lineage, tests, visual evidence and the approved declarations/review readiness, including any required IAP readiness. A Debug run with only the same version number is not sufficient. For example, this is the shape, not a completed attestation:

```json
{
  "schema_version": 1,
  "identity": {"bundle_id": "example.app", "version": "1.2.3", "build_number": "42", "platform": "IOS"},
  "archive_sha256": "<digest from the verified archive>",
  "source_lineage": "<record identifying the source used for this archive>",
  "simulator_tests": {"status": "PASS", "evidence": "<app workflow test evidence reference>"},
  "visual_qa": {"status": "PASS", "evidence": "<app workflow visual evidence reference>"},
  "privacy_and_review_requirements": {"status": "PASS", "evidence": "<approved declaration and review evidence reference>"},
  "approved_release_mode": "manual"
}
```

`purchase_qa` and `cloudkit_qa` use the same attestation shape and must be `PASS` when the corresponding app configuration declares applicability. Omit nonapplicable checks; `NOT_TESTED` does not substitute for an applicable check. No physical-device, TestFlight or Apple Sandbox Account requirement is introduced. Automatic and scheduled modes are `automatic` and `scheduled`. For scheduled mode, include `earliest_release_date` exactly as already approved and returned by ASC. `approved_existing_review_item_ids` can list separately approved items already staged in the exact draft. Biner never creates those items or submits an unapproved item. Keep the evidence and credentials outside Git (for example `biner-release-qa.local.json`, `.asc/config.json`, and the API key).

The version-level lock serializes Biner writes. Local intent records and fresh remote reads prevent blind retries and prevent accepting a same-number build without upload provenance. Check ASC before recovery from an uncertain mutation; Biner will not clear an ambiguous intent or submit a different build. A normal resume uses the same archive, QA evidence and authorization flags. `PROCESSING` is not an attached build, `SUBMITTED`/`IN_REVIEW` is not approval, and `DISTRIBUTING` is not public availability. Apple can publish an automatic or scheduled version according to its existing settings after approval; Biner does not change those settings. An independently running ASC client or the web UI is outside Biner's lock, so avoid concurrent edits to the same version.

With a distribution-signed archive, export uses the archived signing certificate and bundled App Store provisioning profile UUIDs. Keep those profiles and the matching signing identity installed locally. Biner does not create or update provisioning during export and still verifies the exported IPA before upload.

A `READY_TO_SUBMIT` IAP or subscription state warning is non-blocking for upload and attachment only when a fresh read confirms that exact product under the selected app. Submission also requires the exact app version in the selected draft and a separately approved review item for that same product version; both the review item and its product version must be `READY_FOR_REVIEW`. Biner rechecks draft membership before submitting. A warning recommending optional subscription promotional images does not block delivery or submission; missing review screenshots and other readiness findings still block.

For app workflow integration: use `run`, `test`, `logs` and `screenshot` for local QA; record only observed results. Use `archive` and a local `release` plan for a proposed delivery, then add only the flags authorized for that artifact and version.

Native contract references: [Apple `.ips` crash report format](https://developer.apple.com/documentation/xcode/interpreting-the-json-format-of-a-crash-report) and the [pinned ASC CLI source and command reference](https://github.com/rorkai/App-Store-Connect-CLI/tree/7.16.0).

## Doctor usage

```text
biner --help
biner --version
biner doctor --help
biner doctor [--json] [--auth] [--project <PATH>]
```

The three doctor flags are independent. For an environment report, run outside any recognized project. Without `--project`, doctor walks from the current directory to the nearest `PROJECT_CONTEXT.yaml`, `project.yml`, app `biner.toml`, or directory containing an immediate Xcode bundle. It does not cross the nearest Git marker, home directory, filesystem root, or the 16-ancestor limit. `AGENTS.md`, a studio manifest, and a machine manifest cannot select an app. `--project` takes a directory, `.xcodeproj`, or `.xcworkspace`; a bad explicit path produces a project failure, even in JSON mode.

Project scope checks app identity, the Xcode bundle and shared scheme, canonical workflow, declared service bindings, committed base XCConfig includes, and an attached Astro site. The canonical workflow is `indiehacker.md` unless a root-relative `studio.workflow_file` overrides it. Dated exports are not substitutes. For a website, declare a root-relative `website.path` in `PROJECT_CONTEXT.yaml`, or use an unambiguous app-local `website/` or `web/` Astro package. Doctor checks the build declaration and npm layout; the declared Node range is informational. It does not run site configuration, install dependencies, or validate a deployed domain.

The Mac-wide simulator boot limit is **one**, including devices outside the app's pinned pair. Project pins are matched by literal UDID, not device name. The primary must be a usable iPhone 17 on an installed compatible iOS runtime. CloudKit requires a distinct usable peer. This does not check physical devices, Apple accounts, CloudKit convergence, or purchases.

### Configuration ownership (schema v1)

Each manifest has `schema_version = 1` and a root `scope`. Select the app first; a versioned app uses the nearest ancestor with `scope = "studio"` (up to 16 ancestors, stopping at home or before the filesystem root). This separate lookup can cross the app's Git boundary. There is no sibling scan or global app default.

| File | Scope / tables | Ownership |
| --- | --- | --- |
| Studio `biner.toml` | `studio` / `[studio]` | Shared defaults and binding studio policy |
| Studio `biner.local.toml` | `local` / `[machine]` | Machine-private simulator pair, advisory values and private path references |
| App `biner.toml` | `app` / `[app]`, `[integrations]` | App identity, intended targets and verified service bindings; integration intent |

Unknown keys, mixed scopes, unsupported versions, unsafe files, and material conflicts fail configuration checks. There is no deep merge. Rules and workflow paths are confined to the app root and default to `AGENTS.md` and `indiehacker.md`. Machine-relative paths resolve under the studio root; `~/` resolves under the account home. Absolute private paths are allowed for existing secure storage. No shell expansion, environment sourcing, or credential values are supported. Keep the machine file owner-only (`0600`), ignored where relevant, and outside app/website bundles, reports and examples. Keep real app bindings in approved private storage; use a sanitized example only where needed.

The studio root is derived, not configured. Shared defaults retain `rules_file`, `workflow_file`, `domain`, `bundle_id_prefix`, `apple_development_team`, `primary_research_storefront`, `sentry_org`, `posthog_host`, `cloudflare_zone`, `preferred_release_branch`, and `preferred_release_tag_prefix`. These are not proof of access. The required v1 policy invariants are:

```toml
schema_version = 1
scope = "studio"

[studio]
physical_device_policy = "simulator_only"
manual_owner_app_testing = false
purchase_qa_mode = "account_free_simulator"
apple_sandbox_purchase_testing = "opt_in_only"
sandbox_apple_account_required = false
mandatory_testflight_distribution = false
simulator_limitations_policy = "standing_owner_accepted_not_tested"
local_target_mode = "simulator"
routine_max_booted_simulators = 1
icloud_pair_max_booted_simulators = 1
allowed_local_simulators = "pinned_pair_only"
simulator_runtime_policy = "existing_installed_runtimes_only"
routine_mobile_text_size = "default"
routine_accessibility_size_matrix = false
xcode_parallel_testing = false
```

`[machine]` retains `cloudflare_account_label`, `shared_env_file`, `app_secrets_backup_root`, `asc_private_key_path`, `apple_iap_key_path`, `primary_simulator_name`, `primary_simulator_udid`, `icloud_peer_simulator_name`, `icloud_peer_simulator_udid`, `icloud_pair_account`, and `development_memory_budget_gb` (a positive integer). The label, same-account expectation and memory baseline are advisory. The two UDIDs must be distinct when both are present. Historical ASC CLI versions are not config; doctor measures the installed version.

`[app]` keeps these optional fields. Store identifiers and deployment versions as exact strings, and omit unresolved or inapplicable keys. Record status and verification evidence in `PROJECT_CONTEXT.yaml`; it is not a second editable manifest.

| Group | Fields |
| --- | --- |
| App and Xcode | `name`, `slug`, `bundle_id`, `sku`, `xcode_project_or_workspace`, `scheme`, `app_target`, `deployment_target`, `supported_platforms` (array), `primary_locale`, `apple_team_override` |
| Apple | `asc_app_id`, `cloudkit_container_id`, `internal_testflight_group_id`, `asc_subscription_group_ids` (array), `asc_store_product_ids` (array), `asc_iap_resource_ids` (array) |
| RevenueCat | `revenuecat_project_id`, `revenuecat_apple_app_id`, `revenuecat_entitlement_ids` (array), `revenuecat_offering_ids` (array), `revenuecat_product_ids` (array), `revenuecat_package_ids` (array) |
| Observability | `sentry_project_slug`, `sentry_project_id`, `posthog_org_id`, `posthog_project_id`, `posthog_host_override` |
| Website and source | `cloudflare_account_id`, `cloudflare_zone_id`, `cloudflare_worker_name`, `website_url`, `public_contact_email`, `github_repo` |

`[integrations]` accepts `app_store_connect`, `revenuecat`, `sentry`, `posthog`, `cloudflare`, `cloudkit`, and `openaso`. Omitted keys defer to canonical evidence; `true` enables checks but supplies no binding, and `false` conflicts with positive evidence. `project.yml` and Xcode remain authoritative for the actual build. Website production config remains authoritative for deployment inputs. A declaration checked against local evidence is not a fresh authenticated read. Authorization and fresh ownership verification are still required before external writes, including when using an app team or host override.

Doctor and build enforce config ownership, typed v1 policy, Xcode target and available destination checks, and the one-boot limit without changing simulator state. Doctor also checks the peer if CloudKit applies. The simulator commands enforce their own selected-role policy without running doctor. Archive and release do not require a usable simulator or optional service checks. Biner does not create release branches or tags or distribute to TestFlight.

### Migration and initialization

```sh
biner config validate --project "$APP" --json
biner config show --project "$APP" --json
biner config migrate --project "$APP" --plan --json
```

These commands never initialize files or contact providers. Select an app or the studio directory, never a private machine file. `show` reports identity, selected settings and binding or prerequisite presence, not credential values or account identifiers. Missing app identity blocks validation; provider readiness warnings are separate from schema errors. For a legacy integration-only file, `migrate --plan` proposes just the v1 header after testing it against the studio policy and existing pins. A v1 plan has no changes. There is no migration execution flag.

Doctor and build can atomically create only a missing **app** `biner.toml` without overwriting an existing entry: versioned under a marked studio, integration-only otherwise. Environment doctor creates nothing. The CLI never generates studio or machine config.

An unversioned `[integrations]`-only app keeps the bounded legacy fenced-YAML reader. A versioned app never falls back to YAML. For a staged migration, it accepts only temporarily identical populated legacy fields; unknown populated fields or conflicting declarations fail. Record `studio_directory` as derived and `historical_asc_cli_version` as historical; neither is a runtime setting. Keep a private rollback copy, validate both commands against the new config with legacy declarations still in place, then remove the entire block and revalidate. To roll back, restore the backed-up app manifest and rules/workflow as a set. Remove the legacy reader and integration-only initialization once remaining projects have migrated.

### Byteform OpenASO

With `openaso = true`, doctor verifies that the [Byteform OpenASO](https://openaso.byteform.co/mcp) desktop app answers an MCP initialization request on `127.0.0.1`. Keep the app open with its MCP server enabled. Doctor uses the port saved in OpenASO's settings, or `2776` by default, and requires `curl` on `PATH`. This check does not need `--auth` or an OMP registration and does not call MCP tools.

### Authentication

For `project.local_config: UNKNOWN`, distinguish a missing or unsafe base path, a base file unavailable from Git `HEAD`, and unsupported include syntax. Doctor inspects the committed base, not an uncommitted working copy. Check Git access and the reviewed non-secret base before changing syntax. Never commit a private override to make this check pass.

Without `--auth`, doctor does not perform service API reads or open credential files. Project credential checks inspect only presence, ownership and permissions; no files are sourced and no ignored XCConfig values are read. `--auth` adds the following guarded reads only for the exact supported CLI versions:

| CLI | Accepted input | Evidence |
| --- | --- | --- |
| App Store Connect `asc` 7.16.0 | The scope's owner-only regular ASC config. Project scope never falls back to the global file or Keychain. | An app-list read proves authentication, even if empty. Scope the read by bundle ID in project mode; access requires a matching app record and any declared app ID. |
| RevenueCat `rc` 1.0.1 | Inherited `RC_API_KEY`; project mode uses the local binding, and an inherited `RC_PROJECT_ID` must match it when set. | Project mode reads the exact project. Environment mode reads the projects list without proving app access. |
| Sentry `sentry` 4.7.0 | Inherited `SENTRY_AUTH_TOKEN`, with `SENTRY_ORG` and `SENTRY_PROJECT` matching the local selector. Project mode only. | A fresh typed project read must match the slug and organization or known exact ID, with no explicit access denial. This proves read access only. |

Doctor does not authenticate PostHog, Cloudflare, CloudKit or OpenASO. Use `status --auth` for the scoped reads described below. Doctor requests no login, OAuth refresh, profile switching, provisioning, telemetry, or credential mutation. Guarded probes use a cleared environment, neutral home and working directory, bounded output and deadlines. If a guard fails, doctor does not retry without it. Only a typed success response proves authentication; unstructured failures and cached identity never do. The versioned ASC error envelope can distinguish a remote 401 from a scoped 403/404. See the [ASC error contract](https://github.com/rorkai/App-Store-Connect-CLI/blob/7.16.0/cmd/json_errors.go), [RevenueCat command reference](https://www.revenuecat.com/docs/tools/cli/commands), and [Sentry project command reference](https://cli.sentry.dev/commands/project).

An enabled integration can be locally configured while `--auth` remains unresolved. Missing scoped evidence, an unsupported CLI contract, or an unavailable read adapter does not imply a broken app or require changing any files. Neither a binding nor an authenticated read verifies live SDK events, a Worker deployment, a CloudKit schema, or sandbox purchases.

## Reports and exit codes

Text is the default. `--json` writes one compact JSON object and a newline to stdout, including on diagnostic failure. Errors writing the report and usage diagnostics go to stderr. The v1 object contains:

- `schema_version`, `cli_version`, `scope` (`kind`, nullable `project_path`, `auth_requested`), `overall_status`, and wall-clock `duration_ms`.
- `checks`, sorted by `system`, `development`, `project`, `integrations`, `simulators`, then check ID. Each check has `id`, `category`, `status`, `required`, `message`, nullable `remediation`, and `duration_ms`.
- `summary` with counts for `pass`, `warn`, `fail`, `skipped`, `unknown`, and `not_checked`.

| Condition, in precedence order | Overall | Exit |
| --- | --- | ---: |
| Any required `FAIL` | `FAIL` | 1 |
| Any required `WARN`, `UNKNOWN`, or `NOT_CHECKED` | `UNKNOWN` | 3 |
| Any optional `WARN`, `FAIL`, or `UNKNOWN` | `WARN` | 0 |
| None of the above | `PASS` | 0 |

Usage errors (including bare `biner`) exit 2. Report write failure exits 1. `SKIPPED` means out of scope; `NOT_CHECKED` means no verification was attempted or supported. Optional `NOT_CHECKED` does not lower the overall status.

Doctor does not generate or load an Xcode project, evaluate build settings, follow private includes, scan dependencies recursively, or build the app. Unresolved variables, ambiguous layouts, unsupported platforms, and unavailable evidence are reported rather than guessed. Install and run only trusted tool executables; absolute PATH locations outside the selected project are used to look up tools.

## Provider setup reference

Local plans check configured Sentry and PostHog selectors before account access. Keep management credentials out of SDK configuration files: these files are for public app bindings only. A create response with a resource ID must agree with the fresh scoped read-back. If they differ, reconcile the existing resource before planning another write.

#### Apple and CloudKit setup

Use `biner setup --service asc --plan --auth --json` or `--service cloudkit`. For an actionable diff, review the target and intended effect, then use the same selection with `--execute --approve <SHA256> --json`. Each approval covers one Apple change per service. A successful write can still leave a blocked prerequisite (exit 3); re-plan after resolving it. Never replay an unknown result without checking the scoped resource first.

Both adapters require trusted ASC CLI **7.16.0**, the project's owner-only `.asc/config.json`, a declared team and `app.bundle_id`. Local plans never require account access. Supported operations are fixture-backed, not production-tested. Contracts: [pinned ASC source](https://github.com/rorkai/App-Store-Connect-CLI/tree/4ec961f/internal/cli), [Apple provisioning profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles).

```toml
# biner.automation.toml (optional sections; include only approved goals)
schema_version = 1
scope = "app"

[release]
version = "2.0"
build_number = "42"
mode = "manual"

[setup]
register_bundle = true
catalog = "app-store/catalog.json"
catalog_currency = "USD"
enable_icloud = true
cloudkit_environment = "development"
cloudkit_schema = "CloudKit/approved.ckdb"
```

- **ASC:** registration requires an absent bundle, an explicit name and an existing linked iOS registration on the same team prefix. Otherwise register that bundle in Apple Developer. ASC app creation requires a separate web session; verify or create a single app on the intended team with the approved bundle, SKU and locale, and bind `app.asc_app_id`. Setup checks the registration, app and declared SKU/locale before acting. It can create a missing iOS version with `manual`, `automatic` or `scheduled` (the latter requires UTC `earliest_release_date`, e.g. `2031-07-01T12:00:00Z`). Since 0.13.0 `[release].mode` is not required for early setup: without a mode (and date), setup records an existing ASC version in evidence or defers its creation (`asc_version_create`, reason `release_mode_not_declared`, consuming step 12), still plans bundle, app and catalog work, and reports the service `PENDING` when nothing else is outstanding. Declare the mode before step 12. A date without a mode or an invalid mode remains `asc_release_mode`. Automatic and scheduled modes let Apple publish after approval. Setup never changes an existing release mode, attaches a build or submits review.
- **Products:** use the native JSON format in `asc catalog plan --help`. The optional pins `asc_store_product_ids`, `asc_iap_resource_ids` and `asc_subscription_group_ids` are verified against this app. Include an existing group's exact `id` or bind it in the app manifest before reuse. Plans bind source bytes, scoped ASC plan and remote-state hashes. For several changes, Biner prepares one resolved operation at a time; re-plan for newly resolved parents, localizations, initial pricing and availability. For localization, first ensure the product/group has an editable ASC version. For pricing, set `catalog_currency`, `baseTerritory`, decimal-string `customerPrice` and an explicit equalization or territory policy. All explicitly priced territories must use that currency. No price replacement, offers, availability removal or subscription term changes. Product readiness is distinct from review evidence.
- **CloudKit:** declare `app.cloudkit_container_id`, use a literal Release target entitlement file with CloudKit and that container, and provide `CLOUDKIT_MANAGEMENT_TOKEN` only for management reads. The only write is adding `ICLOUD` to the verified registration when explicitly enabled. The selected team must own the container. An active iOS development or App Store profile for the chosen environment must explicitly allow this app and container; setup inspects its entitlement allowlist, not the signed app. The approved `.ckdb` is validated against **development** and compared byte-for-byte to an export from `development` or `production`. A mismatch requires reconciling that environment separately. No schema import, reset, deployment, container creation or sync test; use `qa` for actual synchronization.


If `CLOUDKIT_MANAGEMENT_TOKEN` is missing, `setup --service cloudkit --plan --auth` and `status --service cloudkit --auth` still report `entitlements`, `registration` and `icloud_enabled` after successful scoped ASC checks. Since 0.13.0 setup can still plan the `enable_icloud` registration change, and container access (plus a declared schema) is deferred with reason `cloudkit_credentials_missing` to step 09, so the service is `PENDING` rather than `BLOCKED` when nothing else fails. Profile linkage is still checked through ASC. `icloud_enabled` only describes the App ID capability. Container access, schema and sync remain `NOT_TESTED`; verify container association separately in Apple Developer. This partial result never authorizes a change.

For the association alone, `biner status --project "$APP" --auth --cli-session --check cloudkit-association --json` checks Release entitlements, scoped `.asc/config.json` registration and the [ASC 7.16.0 Developer Portal reads](https://github.com/rorkai/App-Store-Connect-CLI/blob/4ec961f/internal/cli/web/web_bundle_ids.go). Set `ASC_WEB_APPLE_ID` privately to the authorized account for the sole existing owner-private file session under `~/.asc/web` (0700 directory, 0600 session). ASC can refresh this local cache on reads. No password, login, Keychain fallback, provider switch, management token or schema input. With multiple sessions, use an authorized scoped Portal read instead; do not delete sessions.

This check matches the configured identifier to a unique visible container on the same team, then requires exactly its resource ID in the selected App ID's enabled CloudKit relationship. A zero relationship total alone is inconclusive. Extra links, incomplete inventory or an unverified target block the check. A to-one relationship returned with links but no `data` (as the Portal does for `bundleId`) is not a mismatch. Since 0.13.0 a failed association reports per-check booleans, container counts and `failed_check` in evidence instead of `evidence: null`. `container_association: "PASS"` does not verify profile linkage, management access, schema or sync. If association is required and missing, review profile impact, obtain approval for that exact change in Apple Developer and read back. Do not retry generic capability enablement as a linking operation.

#### RevenueCat setup (partial, fixture coverage)

Use the native [RevenueCat CLI 1.0.1](https://github.com/RevenueCat/cli/tree/v1.0.1) and the project bound in `[app].revenuecat_project_id`, passed explicitly as `--project-id` on every call (`RC_PROJECT_ID` is optional and must match when set). Since 0.13.0 setup uses a scoped v2 `RC_API_KEY` when present; when `RC_API_KEY` is absent it uses the owner's existing `rc auth login` session. With a session, setup first reads the bound project back and stops with `revenuecat_session_project_mismatch` if the session cannot see it; approved writes use the same plan digest, typed commands and read-back, limited to the exact catalog and app write shapes. A present but unusable `RC_API_KEY` never falls back to the session. Evidence reports `credential_source` (`api_key` or `cli_session`). Give the key read access to the selected project, apps, public SDK keys and catalog, plus write access only for approved changes. `rc` cannot prove the account owner of an environment key for `projects create`; select or create the intended project first. No global login, profile switch or key upload is performed.

```toml
# biner.automation.toml
[setup]
revenuecat_project_name = "Example iOS"
revenuecat_catalog = "app-store/revenuecat.json"
sdk_config = "Config/Production.xcconfig"
```

The app-relative catalog is a regular JSON file up to 64 KiB. All arrays are explicit. Use `subscription`, `non_renewing_subscription`, `non_consumable` or `consumable`; each must match the actual product on this app in ASC. A package selects one Apple product. For example:

```json
{
  "products": [{"store_id":"com.example.pro","type":"non_consumable","display_name":"Lifetime"}],
  "entitlements": [{"lookup_key":"pro","display_name":"Pro","store_ids":["com.example.pro"]}],
  "offerings": [{"lookup_key":"default","display_name":"Standard","packages":[{"lookup_key":"$rc_lifetime","display_name":"Lifetime","store_ids":["com.example.pro"]}]}]
}
```

Run `biner setup --service revenuecat --plan --auth --json`. An absent Apple app can be created from `app.name` and `app.bundle_id` only with both setup catalog and matching project name, after ASC verification. Verify the returned `apple_app_id` and pin `app.revenuecat_apple_app_id` before catalog writes. Review each new digest, then run `biner setup --service revenuecat --execute --approve "$DIGEST" --json`. Repeat planning after parent IDs become known. Biner creates missing products, entitlements, offerings and packages, attaches missing products, and updates display names only for resources pinned by the corresponding `app.revenuecat_*_ids` array. It never switches the current offering, detaches products, changes prices, or writes Test Store resources. Conflicts and incomplete reads block changes; reconcile ambiguous writes before retrying.

Apple key configuration flags and a linked RevenueCat Release SDK with a matching literal `REVENUECAT_API_KEY` in `setup.sdk_config` are separate readiness gates. Missing SDK or Apple credentials can leave setup blocked after a successful catalog write. Configure those bindings separately; key values are never reported. These checks do not prove a purchase, receipt validation or restore.

For a read-only comparison with an existing `rc` session and pinned project and Apple app, run `biner status --project "$APP" --auth --cli-session --check revenuecat-catalog --json`. This checks the declared graph and labels without requiring `RC_API_KEY` or enumerating accounts. It does not verify ASC, SDK configuration, prices, eligibility for a trial or transactions. Plain session status still checks identity only.

Optional catalog fields for both setup and the targeted check: `current_offering` is the approved offering lookup key. `test_store_app_id` pins a distinct Test Store app in the same project and requires a unique `test_store_id` on every product. For example:

```json
{
  "current_offering": "default",
  "test_store_app_id": "appTest",
  "products": [{"store_id":"com.example.pro","test_store_id":"test_lifetime","type":"non_consumable","display_name":"Lifetime"}],
  "entitlements": [{"lookup_key":"pro","display_name":"Pro","store_ids":["com.example.pro"]}],
  "offerings": [{"lookup_key":"default","display_name":"Standard","packages":[{"lookup_key":"$rc_lifetime","display_name":"Lifetime","store_ids":["com.example.pro"]}]}]
}
```

Biner checks active Test Store products, types and corresponding entitlement and package links, not Test Store prices or display names. Package links require `eligibility_criteria: "all"`. Inspect `current_offering_verified` and `test_store_mappings_verified`: null means not checked; false blocks readiness. These checks never plan Test Store writes or change the current offering. Omit Test Store fields for local StoreKit-only QA. Use the original catalog format on binaries without `--check`.


#### Sentry and PostHog setup

Use `setup --service sentry --plan --auth` or `setup --service posthog --plan --auth` for scoped discovery. Review the exact target and create action before repeating with `--execute --approve <SHA256>`. A matching slug or name without a pinned ID is not a verified binding: review the observed project in that organization, add its quoted numeric ID to `[app]` in `biner.toml`, then repeat discovery. An ambiguous write requires read-back, not another create. No SDK test events, team creation, plan upgrades, account switching or application edits are requested.

- [Sentry CLI](https://cli.sentry.dev/commands/project/) **4.7.0** (standalone `sentry`, not `sentry-cli`): set studio `sentry_org`, app `sentry_project_slug`, and `sentry_project_id` for an existing project. Provide `SENTRY_AUTH_TOKEN` with read access to the org, project and client keys, and to the team if specified. Inherited `SENTRY_ORG` and `SENTRY_PROJECT` must agree. Biner uses a private CLI home, forces the environment credential, and disables telemetry and update checks. Creation requires owner/manager inventory access, permission to create, and explicit `[setup] sentry_team` and `sentry_platform = "apple-ios"` in `biner.automation.toml`. No default alert rules are requested. The [pinned CLI](https://github.com/getsentry/toolkit/tree/cli%404.7.0/packages/cli) handles transient backoff internally, including rate-limit responses before a write is accepted.
- [PostHog Cloud Projects API](https://posthog.com/docs/api/projects): use `https://us.posthog.com` or `https://eu.posthog.com` in studio `posthog_host` or app `posthog_host_override` (the corresponding `.i.posthog.com` SDK origin is also recognized). Set `app.posthog_org_id` to the organization UUID. For an existing project, pin the verified numeric `app.posthog_project_id`. If supplied, `[setup] posthog_project_name` must match exactly, including case.

For a pinned project, use `POSTHOG_PERSONAL_API_KEY` with `project:read` for that project, plus `query:read` for metrics. Since 0.13.0, without `POSTHOG_PERSONAL_API_KEY`, setup for a pinned project reads it through an existing `posthog-cli login` session (`credential_source: "cli_session"`; failure `posthog_session_project_mismatch`). Discovery and creation without a pinned ID remain key-only. Choose one check:

```sh
# Project identity and Release SDK configuration
biner setup --project "$APP" --service posthog --plan --auth --json
# Identity only, using an existing trusted CLI session instead of an API key
biner status --project "$APP" --service posthog --auth --cli-session --json
```

`status --auth` without `--cli-session`, and `setup --plan --auth` when the key is present, use the [explicit project ID](https://posthog.com/docs/api/state-dependent-requests) for the [project detail read](https://github.com/PostHog/posthog/blob/master/posthog/api/project.py#L2410). `read_scope: "project"` checks the returned organization, project IDs, region and project flags, not organization health, membership or capacity. `bound: true` with `sdk_verified: false` means the project matched but Release SDK configuration remains blocked. Neither check verifies event delivery. A denial never triggers an inventory read or a replacement project.

Without a project ID, discovery still needs `organization:read` and `project:read` with organization visibility. Creation also requires `project:write`, `[setup] posthog_project_name`, an administrator/owner inventory, approval and existing [plan capacity](https://github.com/PostHog/posthog/blob/master/posthog/project_creation_limits.py). Only the name is sent. Plan changes and demo projects are unsupported.

**SDK evidence:** `[setup] sdk_config = "Config/Private.xcconfig"` selects a private app-relative 0600 regular file. The iOS app's Release target selected by its shared archive scheme must link the official Swift package product (`Sentry`, `PostHog` or `RevenueCat`) and use this file as its base XCConfig or include it directly from that base with one relative quoted `#include` or `#include?`. Use literal `SENTRY_DSN`, `POSTHOG_API_KEY` (project token), `POSTHOG_HOST` (regional ingestion URL), and `REVENUECAT_API_KEY` (public Apple SDK key) as applicable. In XCConfig use `https:/$()/us.i.posthog.com` or `https:/$()/eu.i.posthog.com`, and the same `https:/$()/` prefix for a DSN; raw `//` starts a comment. Do not put management credentials here. Conditional overrides, arbitrary macros, nested includes, symlinks or unverified links cannot prove readiness. Comparison is in memory; `bound` and `sdk_verified` distinguish project identity from matching static configuration. This does not prove runtime initialization or ingestion. Missing required evidence blocks readiness (exit 3); operational failures exit 1. Integration coverage uses sanitized CLI/API fixtures, not live accounts.


## Independent local audits

```sh
biner localization audit --project "$APP" --json
biner qa --audit --project "$APP" --json
```

Opt into each check independently in `biner.automation.toml`:

```toml
[localization]
catalogs = ["Sources/Localizable.xcstrings"]
locales = ["en", "fr", "fr-CA"]
fallbacks = { "fr-CA" = "fr" }

[qa.audit]
files = []
privacy_manifests = ["Sources/PrivacyInfo.xcprivacy"]
```

Catalogs use explicit owned relative paths, reviewed translations and declared fallback chains only. The audit checks plural, substitution and format arguments. It reports hashed keys rather than text and never translates. Storefront coverage is separate: use `metadata.locales` or supply local storefront metadata for one unambiguous release version. Check paired app info and version files, primary locale and license. Neither policy implies the other.

An empty `[qa.audit]` opts into baseline production checks. Declare extra text files and required bundled privacy manifests only when applicable. Inspect the selected Release inputs for secret patterns, debug settings, version and bundle inconsistencies, privacy plist structure, entitlements and dependency locks. Static evidence cannot prove effective signing, privacy completeness, legal compliance or dependency security. No vulnerability network lookups, package installation, simulator session, QA candidate or release approval. Neither audit is a `ship` or `release` gate. Treat unavailable or truncated checks as incomplete. From 0.14.1 the Release settings reader follows `#include?` like Xcode: a missing optional file contributes nothing, an existing one is read and verified like `#include`; an unsafe optional path (parent-relative, absolute or variable) still leaves the settings unverified. Earlier versions reported `release_settings_unverified` and an unavailable audit for any `#include?`.

## QA: collect, compare and bind

`qa --project "$APP" --candidate "$CANDIDATE" --visual-diff design/comparison.json --json` compares retained captures with approved exports. `--screen ID` is repeatable for development only. The project-relative v1 spec has `schema_version: 1` and `screens` with declared `id`, `width`, `height`, `scale`, `orientation` (`portrait`/`landscape`), optional `masks` (`bounds` with pixel `x,y,width,height` and `reason`) and `custom_assets` (`id,reference,application,sha256`). Use at most eight disjoint masks covering at most 5%. Review private diff and comparison artifacts; exact differences are not hidden by resizing or thresholds. Optional required-primary UI test attachment `biner-qa.json` can supply `accessibility` rows with `screen,check,element,detected` for observed clipping or overflow. Absence is unavailable, not compliance. Even identical pixels require review (exit 3); this does not attest checkout freshness or replace `--visual-report`.

### Approved local asset packages

`assets audit --project "$APP" --manifest app-store/package.json --json` is read-only. `assets export` takes the same flags and `--output "$PRIVATE_DIR/new-package"` outside Git and the project. The output directory must not exist. Use a dedicated source directory and a JSON manifest with `schema_version: 1`, exact `bundle_id`, `version`, `build_number`, `approval`, `source_revision` (40/64 hex), project-relative `source_directory`, `locales` and `assets`. Each row: `locale`, `kind`, `ordinal`, relative `source`, `width`, `height`, `sha256`, `transform: "copy"`. Include `device` and `asc_display_type` for `SCREENSHOT` and `APP_PREVIEW`; `subject` for `EVENT_CARD_ASSET`, `EVENT_DETAILS_PAGE_ASSET` and `PROMOTED_PURCHASE_IMAGE`. App previews require a trusted compatible ffprobe. Check all locale/device sets and event pairs. No crop, stretch or re-encoding. The output `manifest.json` links source and output digests. Review creative and capture authenticity separately. Studio mockups, headers, icons and search creatives are not automatically independent ASC uploads. No upload or event submission occurs.


### Candidate collection and binding

```sh
biner qa --project "$APP" --plan --json
biner qa --project "$APP" --timeout 900 --progress --json
biner qa --project "$APP" --candidate "$CANDIDATE" --visual-report "$VISUAL" --json
biner qa --project "$APP" --candidate "$CANDIDATE" --bind-archive "$ARCHIVE" --json
```

If `qa --help` lists `--progress` (0.12.0+), add it to see elapsed time and stage changes on stderr. During long stages, Biner repeats the current stage every 30 seconds with its elapsed time. A heartbeat means Biner is waiting; it cannot tell whether Xcode or iCloud is making progress. Keep stderr separate from the final JSON on stdout. Omit the flag for the previous quiet behavior.

Biner names a single selected test when it has a short, plain `test…` method name. For a batch, it shows the batch size, not a guess about which test Xcode is running. The required count advances only after the batch and its evidence pass. Optional tests do not count toward that total. Use the final report and exit code for decisions, including pending visual review.

Use a trusted, committed Git checkout with a matching shared scheme for Debug Run/Test and Release Archive (from 0.14.0 a `source_lineage_unverified` blocker names the first offending input and reason, such as a group-writable shared workspace folder, a symbolic link, a script build phase or a missing `Package.resolved`), a configured team, literal bundle/version/build, an isolated launch fixture, and the pinned simulator(s). In `biner.automation.toml`:

```toml
schema_version = 1
scope = "app"

[qa]
test_plan = "AppTests" # omit for a scheme without an explicit default plan
journey = ["AppUITests/Editor/testSave"]
optional = ["AppTests/Cache/testEviction"]
# For a paid app:
# purchase_mode = "storekit_testing" # or "revenuecat_test_store"
# purchase = ["AppTests/Access/testActivation", "AppTests/Access/testRestore"]
# For an app with CloudKit:
# cloudkit_primary = ["AppTests/Sync/testExport"]
# cloudkit_peer = ["AppTests/Sync/testImportAndEdit"]
# cloudkit_return = ["AppTests/Sync/testConvergenceAndDeletion"]

[[qa.screens]]
id = "saved"
launch_args = ["-fixture", "saved"]
reference = "docs/qa/design/saved.png"
required = true
```

Use real project-specific case IDs and supported non-secret arguments. Select at least one case per enabled test target, one journey and one required screen. Use distinct `Target/Suite/Method` IDs across phases (512 cases and 24 KiB total, up to 32 screens). The plan only resolves declarations; inspect `result.blockers` even when exit is 0. Normal execution acquires the simulator and build locks once, builds incrementally for the primary, revalidates that same product for each subsequent fixture, captures the device, checks attributed logs/crashes, then runs the explicit cases with parallel testing disabled. Native test actions can rebuild. Captures do not prove foreground or parity. Log summaries describe limited local coverage, not crash absence. Optional tests run in a separate final batch. Only managed CloudKit transitions may shut down the current pin. If another pin is already booted, resolve it before starting. Unknown states or foreign devices stop the operation.

Starting in 0.11.1, QA samples up to eight frames per launch within the command deadline. It waits past uniform launch surfaces and compares the interior of successive frames three seconds apart, tolerating small animations. If content keeps moving, the last nonblank frame at the limit still requires review. A blank final frame fails with `capture_failed`. Only the selected original PNG is published. This is a timing heuristic, not a foreground, loading-state, accessibility or visual check. Inspect the actual content before approval. Standalone `screenshot` remains immediate.

If the journey or screen list is missing, `qa --plan` still lists known purchase and CloudKit prerequisites from the app configuration. A false requirement flag in a blocked plan is not an exemption: native targets and entitlements may add requirements once they resolve. Keep the candidate in its original run directory. Candidates without a matching run ID must be recollected.

### App-side assertion contract

Biner uses `xcodebuild` (`TEST_RUNNER_` environment forwarding) and `xcresulttool` test-results and attachment schema **0.5.0**. Use one configuration without repetition or parameterization. Every required case must pass exactly once and retain one JSON `XCTAttachment` named `biner-qa.json` with lifetime `keepAlways`. Biner matches the XCResult test identifier URL, case, device and configuration. Emit the following Biner-defined object from actual app assertions, never static success data:

- `schema_version: 1`, `run_id` and `phase` from the test process environment `BINER_QA_RUN_ID` and `BINER_QA_PHASE`, `test_id` (full case ID without `()`), `identity: {bundle_id, version, build_number, platform: "IOS"}` from the app and `observation` as below. No credentials, account identifiers or customer data.
- Journey: `kind: "journey"`, `property`, `expected`, `observed` (nonempty strings). Observe a real app-specific outcome, not just process launch.
- Purchase: `kind: "purchase"`, `product_id`, `entitlement_id`, `action: "activate"` or `"restore"`, Boolean `before` and `after` from actual inactive-to-active transitions, and `store` from the running session. Activation and restore must match for the same product, entitlement and configuration. For [StoreKit Testing](https://developer.apple.com/documentation/storekittest/sktestsession) provide `store: {mode: "storekit_testing", configuration_file, configuration_sha256, session_active}` with the project-relative `.storekit` file and its exact digest. For [RevenueCat Test Store](https://www.revenuecat.com/docs/test-and-launch/sandbox/test-store) use `store: {mode: "revenuecat_test_store", project_id, test_store_key_active, sandbox_transaction, sdk_version}` with a bound project, observed test-key and sandbox flags, and iOS SDK ≥5.43.0. Never include a key. Test Store activity may reach RevenueCat. No Apple sandbox account or real purchase is required.
- CloudKit: `kind: "cloudkit"`, `environment: "Development"`, Boolean `account_available`, bound `container`, `record_id` equal to the run ID, `imported`/`exported` (strings or null), Boolean `deleted`. Require matching Debug and Release entitlement declarations. Phase `primary` exports a unique test value. `cloudkit_peer` must import that value and export a distinct value. `cloudkit_return` must observe the peer value and confirm deletion. These app tests can access Development CloudKit. Biner itself does not simulate transactions, sync data or change accounts.

For StoreKit Testing, the local JSON catalog must be at most 4 MiB and contain the observed `productID` exactly once across products, non-renewing subscriptions and subscription groups. A matching file hash alone cannot prove that the tested product was configured. Include a `settings` object with `_storefront` and `_locale` (for example `"USA"` and `"en_US"`); `rc apps storekit-config` exports omit it, and without it `SKTestSession` returns no products.

RevenueCat Test Store does not support restore: `restorePurchases` and `syncPurchases` return only the current customer, so a restore case cannot observe an inactive-to-active transition there. For a RevenueCat app use `purchase_mode = "storekit_testing"`: run both purchase cases as hosted unit tests with `SKTestSession` and the real RevenueCat Apple public key supplied only to the Debug simulator test bundle. Activate on a new anonymous customer; for restore, one customer buys, then a new anonymous customer (fresh SDK cache) on the same session restores. Keep Test Store UI cases, if any, in `optional`.

### Review and attestation

Successful native collection without visual evidence exits **3** with a private `result.candidate`. Keep `candidate.json`, its `screen-*` captures and XCResults in place. An authorized OMP reviewer or a real visual test must compare the actual outputs, including motion and edge states using separate observations where needed. Supply a canonical owner-only `0600` JSON file, at most 64 KiB, with `schema_version: 1`, `source_lineage` copied from `result.source_lineage` (`sha256:<hex>`) and `screens`. Each required screen needs exactly one `{id, reference_sha256, capture_sha256, status, evidence}`. Copy the hashes from `candidate.json` → `captures`. `status` is `PASS` or `FAIL`. `evidence` contains `source` (`authorized_omp` or `visual_test`) and distinct concrete notes on `components`, `icons`, `typography`, `shadows`, `motion`, `edge_states` (12–512 bytes each). A score alone cannot pass. Biner validates structure and digests; the reviewer remains responsible for the assessment. Revalidation does not boot or rebuild. Changed source, policy, assets, tests or product identity require fresh QA.

After creating an archive, bind it using the exact `xcarchive` path. `bound-candidate.json` records the Debug-simulator versus Release-device distinction, source lineage and exact attestation references. Neither candidate is a release approval. For `ship`, independently approve that configuration difference and use the bound `source_lineage` plus the exact `simulator_tests`, `visual_qa` and applicable `purchase_qa`/`cloudkit_qa` strings as each corresponding **evidence** value in the private release attestation, with `PASS` only when justified. Privacy/review, release mode and existing review items require separate evidence/authorization. A missing or legacy archive lineage cannot be bound. Exit 1 means execution failure or observed mismatch, 2 invalid flags, 3 missing required evidence; inspect `failure.code` and the retained artifacts before retrying.


### `metadata`: prepare a storefront or one draft event

```sh
biner metadata --project "$APP" --plan --json
biner metadata --project "$APP" --plan --auth --json
biner metadata --project "$APP" --execute --approve "$METADATA_DIGEST" --json
biner metadata --project "$APP" --event spring-challenge --plan --auth --json
```

The default is local inventory. No global Apple session, review submission, scheduling, deletion, replacement, or clearing of fields. App Privacy is published only with the opt-in below. The scoped `.asc/config.json`, approved app/team/bundle binding and `[release]` version/build are required for an authenticated diff. `--event KEY` selects only the matching unscheduled in-app event draft, with a separate plan and approval. Omit it to inventory event art without changing events. Reuse the exact selectors when executing.

Optional `biner.automation.toml` section (paths relative to the app except the private review file):

```toml
[metadata]
locales = ["en-US", "id"]
eula_url = "https://www.apple.com/legal/internet-services/itunes/dev/stdeula/"
review_file = "/absolute/private/review.json"
asset_manifests = ["app-store/ASSET_MANIFEST.json"]
event_file = "app-store/events/spring-challenge/draft.json"
publish_app_privacy = false
```

- Under `app-store/metadata/`, pair `app-info/<locale>.json` (`name`, `subtitle`, `privacyPolicyUrl`, optional `privacyChoicesUrl`) and `version/<version>/<locale>.json` (`description`, `keywords`, `marketingUrl`, `supportUrl`, `promotionalText`, and `whatsNew` only for updates). Omit `locales` to inspect the union and report missing partners. Include `app.primary_locale`. Use canonical ASC codes, HTTPS links and the exact approved EULA URL in the description (Apple standard by default). Keywords are limited to 100 UTF-8 bytes. Supply `metadata/categories.json` with `primaryCategory` and optional `secondaryCategory`. No unselected locale is removed.
- `app-store/APP_PRIVACY.json` uses `schemaVersion: 1` and nonempty `dataUsages` containing `category`, `purposes` and `dataProtections`, or a single `{"dataProtections":["DATA_NOT_COLLECTED"]}` when actually approved. Without `publish_app_privacy` this is structural validation only; verify declarations and applicable IAP/review evidence separately. The absolute canonical review file must be 0600, outside the project and all Git worktrees. Set `contactFirstName`, `contactLastName`, `contactEmail`, international `contactPhone`, `demoAccountRequired` and optional `notes`. When `demoAccountRequired` is true, supply the matching `demoAccountName` and configure credentials directly in ASC first. Biner passes a private file to `asc review details set` rather than putting review content in argv. It never provisions passwords.
- Default `app-store/ASSET_MANIFEST.json` or one referenced manifest per asset locale: `app`, `ascAppId` (string), `bundleId`, `version`, `build`, `candidateSource` (40- or 64-hex revision), `locale`, `design.approval` reference and `screenshots` map. Each set has `directory`, `cliDeviceType`, `ascDisplayType`, `width`, `height`, `files` in order (`ordinal` starting at 1, `file`, `sha256`). Example: `IPHONE_69`, `APP_IPHONE_67`, 1320 × 2868. Use opaque PNG/JPEG, ≤32 MiB per file, 1–10 per set. Provide the primary locale's Dynamic Island medium or large set. A medium `APPROVED_EXCEPTION` with `note` and no files records scaling from the large set, not generated images. Optional `placements[]` contain `type`, `path`, `width`, `height`, `sha256`: `PRODUCT_PAGE_HEADER_ASSET` (3840 × 1646) and `APP_STORE_SEARCH_RESULTS_ASSET` (3840 × 2560) require a compatible live specification. `SEARCH_RESULTS_MOCKUP`, `PROMOTION_MOCKUP` and files in `app-store/promotions/` are inventory only.
- From 0.18.0, optional `app-store/SUBMISSION.json` declares approved Step 12 submission fields; `metadata` diffs only the sections present and writes them after the same approval digest. Omit the file to leave these fields untouched. Example:

  ```json
  {
    "schemaVersion": 1,
    "copyright": "2026 Example Studio",
    "contentRights": "DOES_NOT_USE_THIRD_PARTY_CONTENT",
    "ageRating": {"advertising": false, "violenceCartoonOrFantasy": "NONE"},
    "price": {"baseTerritory": "USA", "customerPrice": "0"},
    "availability": {"allTerritories": false, "territories": ["USA", "IDN"], "availableInNewTerritories": false},
    "iapReviews": [{"iapId": "6740000000", "reviewNote": "Open Settings > Plus.", "screenshot": {"file": "app-store/review/plus.png", "sha256": "<hex>"}}]
  }
  ```

  The `ageRating` object above is abbreviated; a real file answers every required attribute below. `copyright` (one line, ≤200 characters) updates the editable version; `contentRights` is `DOES_NOT_USE_THIRD_PARTY_CONTENT` or `USES_THIRD_PARTY_CONTENT`. `ageRating` uses ASC declaration attribute names and must answer every frequency attribute (`NONE`, `INFREQUENT` or `FREQUENT`: `alcoholTobaccoOrDrugUseOrReferences`, `contests`, `gamblingSimulated`, `gunsOrOtherWeapons`, `horrorOrFearThemes`, `matureOrSuggestiveThemes`, `medicalOrTreatmentInformation`, `profanityOrCrudeHumor`, `sexualContentGraphicAndNudity`, `sexualContentOrNudity`, `violenceCartoonOrFantasy`, `violenceRealistic`, `violenceRealisticProlongedGraphicOrSadistic`) and every boolean (`advertising`, `ageAssurance`, `datingAndRelationships`, `gambling`, `healthOrWellnessTopics`, `lootBox`, `messagingAndChat`, `parentalControls`, `sharedLocation`, `socialMedia`, `socialMediaAgeRestricted`, `unrestrictedWebAccess`, `userGeneratedContent`); optional `kidsAgeBand`, `ageRatingOverrideV2`, `koreaAgeRatingOverride`, `developerAgeRatingInfoUrl` (HTTPS) and `gracRatingClassificationNumber`. `socialMedia` requires `userGeneratedContent`; `socialMediaAgeRestricted` requires `ageAssurance` and `socialMedia`. The deprecated `ageRatingOverride` is rejected. `price` is a 3-letter base territory and a customer price with at most two decimals (`0` sets the app free); a change replaces the whole schedule (`operation: replace`). `availability` is `allTerritories: true` or 1–200 unique 3-letter `territories`, plus `availableInNewTerritories`; Biner creates a missing record, or enables and disables territories in separate changes. ASC cannot change `availableInNewTerritories` after creation (`availability_policy_conflict`). `iapReviews` (≤20) set the review note and upload a missing review screenshot (opaque PNG/JPEG with the declared SHA-256) for each in-app purchase pinned in `app.asc_iap_resource_ids` (`iap_unpinned` otherwise); an existing screenshot with another checksum is a conflict and is never replaced.
- From 0.18.0, `publish_app_privacy = true` publishes `APP_PRIVACY.json` on `--execute` through the owner's existing Apple web session (`ASC_WEB_APPLE_ID` with its sole `~/.asc/web` file session; no login). Discovery runs `asc web privacy pull` and `plan` with `--public-provider-id` set to the app's Apple team. The plan blocks on unrepresentable entries (`app_privacy_unrepresentable`), stale catalog tokens (`app_privacy_stale_tokens`) and any tuple ASC has but the file omits (`app_privacy_deletes`; Biner never deletes). The `app-privacy` change runs after every ASC change: `apply` when tuples are missing, then `publish --confirm` when unpublished, then one read-back; a lost reply is never replayed (`mutation_unresolved`). Run `asc web auth login` yourself before planning when the session has expired.
- Optional manifest `event` has `key`, `deepLink`, and `files[]` in the same image format with `EVENT_CARD_ASSET` and `EVENT_DETAILS_PAGE_ASSET`. The selected `event_file` JSON supplies `key`, `referenceName`, `badge`, matching `deepLink`, `primaryLocale`, and a `localizations` object keyed by locale with `name`, `shortDescription`, `longDescription`. Existing ASC IDs in manifests are constraints, not authority. Artwork is not runtime QA. ASC checksums verify screenshot order; where ASC exposes no source checksum, event/library evidence uses explicit IDs or content-derived upload names, dimensions and processing state, not a claim of remote byte equality or public rendering.

`metadata` does not write the following. Use ASC 7.16.0 directly within the same approval, then read back as shown:

| Field | Write | Read-back |
| --- | --- | --- |
| DSA trader status | Owner declaration in App Store Connect | `asc web business dsa status` |
| Subscription review screenshot | `asc subscriptions review screenshots create --subscription-id "$SUB_ID" --file "<png>"` | `asc subscriptions review app-store-screenshot view --subscription-id "$SUB_ID"` |

With a binary older than 0.18.0, or for a field missing from `SUBMISSION.json`, set the Step 12 fields directly:

| Field | Write | Read-back |
| --- | --- | --- |
| Copyright | `asc versions update --app "$APP_ID" --version-id "$VERSION_ID" --copyright "<text>"` | `asc versions view --version-id "$VERSION_ID"` (the update reply omits attributes) |
| Content rights | `asc apps update --id "$APP_ID" --content-rights DOES_NOT_USE_THIRD_PARTY_CONTENT` | The reply's `contentRightsDeclaration` |
| Age rating | `asc age-rating edit --app "$APP_ID" --all-none`, plus explicit answers that apply | The reply's attributes; no null answers |
| Price | `asc pricing schedule create --app "$APP_ID" --free --base-territory USA` (or a price point) | `asc pricing current --app "$APP_ID"`; `schedule view` returns links only |
| Availability | `asc pricing availability create --app "$APP_ID" --territory "<ISO alpha-3 list>" --available true --available-in-new-territories false` | `asc pricing availability territory-availabilities --availability "$AVAILABILITY_ID" --paginate`; `availability view` returns only `availableInNewTerritories` |
| IAP review | `asc iap review-screenshots create --iap-id "$IAP_ID" --file "<png>"` and `asc iap update --id "$IAP_ID" --review-note "<text>"` | `asc iap view --id "$IAP_ID"` reports `READY_TO_SUBMIT` |
| App Privacy (web session) | `asc web privacy catalog`, `plan`, `apply` (never `--allow-deletes` without approval), `publish --confirm` with `--app "$APP_ID" --file app-store/APP_PRIVACY.json` | `plan` reports 0 adds and 0 deletes; `pull` reports `published: true`. `pull` lists one row per purpose, so compare tuples, not files |

[ASC 7.16.0](https://github.com/rorkai/App-Store-Connect-CLI/tree/4ec961f) adapter: fixture-tested, not production-verified. A plan returning 0 is not delivery. Check `blockers`, `changes`, `approval_digest`, `verified` and `delivery`. Exit 1 indicates an invalid input or operation failure; 3 on execution indicates missing authorization, a conflict, pending processing, unresolved intent or a required fresh plan. New parents (locale, asset-library image, event or event localization) may need another authorized plan after read-back. Existing screenshot sets must be exact prefixes; resolve conflicts in ASC rather than replacing content. For uncertain writes inspect the exact target and re-plan, never retry blindly. References: [Apple metadata](https://developer.apple.com/help/app-store-connect/reference/app-information/platform-version-information), [screenshots](https://developer.apple.com/help/app-store-connect/reference/app-information/screenshot-specifications), [event media](https://developer.apple.com/help/app-store-connect/reference/in-app-events/in-app-event-media-and-audio-specifications).


### `deploy` — static Astro and Cloudflare Workers

```sh
biner setup --service cloudflare --plan --auth --project "$APP" --json
biner deploy --project "$APP" --plan --json
biner deploy --project "$APP" --build-only --json
biner deploy --project "$APP" --plan --auth --json
biner deploy --project "$APP" --execute --approve "$DEPLOY_DIGEST" --json
biner status --project "$APP" --service cloudflare --auth --json
# Read-back on the existing cf OAuth session instead of a token (0.15.0+):
biner status --project "$APP" --service cloudflare --auth --cli-session --json
```

Declare `[deploy] environment = "production"` in `biner.automation.toml` (a table with `environment` on the next line). Select one Astro project via the existing website path or unambiguous `website/` or `web/`. Enable Cloudflare; match app `name`, `website_url` (HTTPS origin), `public_contact_email`, `cloudflare_account_id`, `cloudflare_zone_id`, `cloudflare_worker_name` to studio `domain` and `cloudflare_zone` (DNS names). Declare `[metadata] eula_url` for an approved license link. Use a literal `cloudflare.config.ts`, for example:

```ts
import { defineConfig } from "cf/config";
export default defineConfig({
  worker: {
    name: "orchard-web", compatibilityDate: "2026-10-11",
    domains: ["orchard.example.org"], workersDev: false,
    assets: { htmlHandling: "force-trailing-slash", notFoundHandling: "404-page" },
  },
});
```

- Local builds require npm >=9.6.5, one v3 `package-lock.json`, `scripts.build` exactly `astro build` (no pre/post hooks), `dependencies.astro` pinned to 7.5.0 and Node >=22.23.4 satisfying the app. Run `npm ci` yourself in the website if dependencies are absent. `--build-only` needs the site's approved HTTPS origin, branding and contact, but no deployment environment, Cloudflare binding or cf installation.
- For deployment also pin `devDependencies.cf` to 1.1.0 and select a Node satisfying `^22.23.0 || ^24.22.0 || ^26.12.0`. Node 24.14.0 does not meet that cf engine. To use a compatible installation without replacing the global one, prefix the command with `PATH="/path/to/node-22.23.5/bin:$PATH"`. Biner ignores global cf. The isolated deployment runtime pins public npm package bytes for cf 1.1.0, @cloudflare/config 1.1.1 with nested zod 4.6.6, and @cloudflare/build-output-utils 1.0.2. Other runtime trees, dynamic or mixed config, Wrangler, Pages, SSR, extra bindings, split traffic, shared Workers and DNS takeover are not supported.
- A local plan never runs npm, project code or cf. `--build-only` is exclusive: it runs the build in temporary private staging, offline, without provider credentials, prior output, app account files or `.env`. It validates the new static tree, branded titles, headings, production canonicals, landing links to `/privacy/` and `/support/`, support `mailto:`, local anchor destinations, the configured EULA link and `404.html`. Use directory-index pages with trailing slashes, static quoted links and no redirects. The report retains the digest, not a reusable public dist directory.
- Authenticated discovery requires scoped `CLOUDFLARE_API_TOKEN` access to account, active zone, DNS records, routes and Workers. Setup reads only; an unclaimed target is `AWAITING_DEPLOY`, not provisioned. A successful plan exits 0 even with blockers. Only an actionable authenticated plan gives a deployment digest. Execution also needs Worker and domain deployment permissions. It checks the exact approved source, dependency tree, routing and previous deployment again under locks, then runs the pinned [cf static directory deployment](https://developers.cloudflare.com/cf/projects/#deploy-a-static-assets-directory) first with `--dry-run` and no token, then with `--no-provision` and a version message binding the approval and output hashes. Only isolated literal config and validated assets accompany the pinned CLI.
- Cloudflare v4 [deployments](https://developers.cloudflare.com/api/resources/workers/subresources/scripts/subresources/deployments/methods/list/) and [version details](https://docs.cf-api-docs.workers.dev/api/workers/versions/methods/get/index.md) verify the active deployment, version, annotation and assets settings. `BUILT` and `UPLOADED` are not live proof. `LIVE_VERIFIED` requires the exact domain plus direct HTTPS status, HTML type and matching page bytes, including the 404 response. `status --auth` separately checks current public content and routing, not equality to an approved build. Exit 3 for `PENDING_DOMAIN`: check DNS/TLS or content transformations and retry unchanged to recheck without uploading. Since 0.15.0, when the Mac's resolver cannot resolve the hostname (for example a negative answer cached before the custom domain existed), the HTTPS check retries once through Cloudflare's public DNS-over-HTTPS resolver; TLS still verifies the same hostname. A changed target or input requires a fresh plan. For `mutation_unresolved`, reconcile the exact Worker version and message first; the private intent prevents blind replay. Exit 1 indicates an operational failure; exit 2 indicates invalid flags. Provider contracts and offline fixtures are not evidence of production deployment.


## `ship`: one gated delivery attempt

For example, take fictional `org.example.orchard`, ASC app `1234567890`, version `2.0`, build `42`. Finish initial provisioning first, including the editable version. In the app manifest bind the exact team, app, scheme, target and services. In the automation manifest set `[release]`, `[qa]`, `[metadata]` and the applicable setup and deployment inputs. The release mode must agree with ASC. **Automatic or scheduled modes let Apple publish after approval.** `ship` never asks Apple for manual publication.

```sh
biner ship --project "$APP" --plan --json
# Owner-authorized discovery; inspect every diff, target, release mode and blocker.
biner ship --project "$APP" --plan --auth --json
# Choose result.approval_digest for upload and attachment only.
biner ship --project "$APP" --execute --approve "$ATTACH_DIGEST" --json
# Use result.run_id from that attempt, not a private path. Fictional example:
RUN=run-0123456789abcdefghij
# After reviewing the actual QA captures, continue to archive and binding.
biner ship --project "$APP" --execute --approve "$ATTACH_DIGEST" --resume "$RUN" --visual-report "$VISUAL" --json
# Only after independent approval of this bound archive and release settings:
biner ship --project "$APP" --execute --approve "$ATTACH_DIGEST" --resume "$RUN" --qa-evidence "$ATTESTATION" --json
```

For an independently approved **submission instead of the attach-only example**, use `--execute --submit --approve "$SUBMIT_DIGEST"` from the start, with `result.submit_approval_digest`. Repeat that exact authorization on every resume. Do not upgrade an attach-only checkpoint. If already attached, use `release` with the original artifact, evidence and separately approved submission flags. A digest selects exact planned actions, not an account, signature or QA approval.

`result.stages` is ordered: `resolve` → `preflight` → `setup` → `build` → `qa` → `deploy` for a site → `metadata` → `archive` → `bind_qa` → `release` (export, upload, process, attach) → optional `submit` → `delivery_state`. A local plan does not perform these actions. Execution stops at a required failure; stages can already have changed remote resources. There is no rollback. A deployment must pass HTTPS verification before storefront delivery. Visual review can stop QA with a partial candidate. The separate release attestation gate follows binding, not the other way around.

Each approval digest starts one attempt. If interrupted, use `--resume` with its run ID rather than starting another execution with that digest. Private `runs/<run-id>/run.json` records the scope, stage status, timestamps and artifact references. Keep the original checkout, plans, candidate, archive, release receipts and journals. Changed actions or inputs require a new plan, not an edited checkpoint. Ship rejects unrelated review items. After an uncertain submission, resume to reconcile the exact submission before considering another action. A confirmed submission can leave `delivery_state` pending. Use scoped `status` to observe provider processing and public availability separately.

## Observation, research and maintenance

### `status` — read-only observations

```sh
biner status --project "$APP" --json
biner status --project "$APP" --service asc --auth --json
biner status --project "$APP" --service cloudflare --auth --json
biner status --project "$APP" --service sentry --auth --cli-session --json
biner status --project "$APP" --auth --cli-session --check revenuecat-catalog --json
biner status --project "$APP" --auth --cli-session --check cloudkit-association --json
```

Select an enabled service from the matrix or omit the filter. The local view reports configuration and matching historical evidence, not current credentials or a live release. `--auth` refreshes scoped observations, including local MCP discovery for OpenASO. Inspect `result.observations` by `origin`, `observed_at`, `freshness`, `status` and `reason`, even on a nonzero exit. There is no mutation, background polling or review submission. App Store status uses the declared release identity, version state, build and upload relationships. A released ASC state alone is insufficient: the public view must also match app ID, bundle, version and selected storefront. Missing or contradictory observations are not a public release. Cloudflare reports routing and HTTPS separately.

Since 0.15.0, Cloudflare `status --auth` (token or `--cli-session`) also reports `evidence.mailbox` for the app's `public_contact_email` when its domain is in the bound zone. It reads Email Routing rules (and, for forwarded mail, the account's destination addresses) in pages of 50, at most 10 pages, and reports counts only, never destination addresses. `PASS` means an enabled literal rule forwards the address to verified destinations. `DISABLED` and `UNVERIFIED_DESTINATION` add a blocker. `NOT_ROUTED` (no literal rule; catch-all rules and other mail providers are not checked), `OTHER_ACTION` (a Worker or drop action), `NOT_VERIFIED` (the read was refused) and `N/A` (no contact in the zone) are reported without a blocker. A pass proves routing configuration, not that a message arrived; confirm receipt with a real test message.

`upload_attempt_count` includes unused ASC upload slots. When multiple attempts exist, status can identify one completed upload linked to the exact valid build if every other slot is still awaiting upload. Release execution still rejects ambiguous attempts.

**Targeted checks:** Only where `status --help` lists the requested `--check`, use it instead of `--service` with both `--auth` and `--cli-session`. It returns one fresh observation or an error and identifies the narrow scope in `result.check`. A pass applies only to that check, not the entire service. Only `cloudkit-association` opts into Apple web session access. Setup, delivery and ordinary status never use this path.

**Existing CLI sessions (opt-in):** `status --auth --cli-session` and `metrics --cli-session` use the current local CLI sessions for `rc` 1.0.1, standalone `sentry` 4.7.0, `posthog-cli` 0.20.2 and, for status only, `cf` 1.1.0 (the version deploy pins) or 1.0.0-beta.26. Before 0.15.0 only 1.0.0-beta.26 was accepted. They check the declared IDs against live resources. A session status pass verifies that binding, not SDK configuration, purchase readiness or permission to deploy. Apple and OpenASO behavior is unchanged. Session mode never falls back to API tokens, requests login, switches profiles, or authorizes writes, except that since 0.13.0 `setup` uses the existing `rc` session for the exact approved RevenueCat catalog and app writes behind the setup approval digest when `RC_API_KEY` is absent, and the existing `posthog-cli` session for the pinned project read when `POSTHOG_PERSONAL_API_KEY` is absent. Without this flag the credential requirements below still apply.

Use verified executables outside the project on `PATH`, including Node for PostHog and Cloudflare. Each executable and every parent directory must belong to the user or root and deny writes by others; the executable must also deny group writes. Since 0.13.0 a parent directory may be group-writable only when its group is `admin` and you are a member, as in a standard Homebrew prefix (`/opt/homebrew/Cellar`). Repository, configuration, provider state and install directories keep the stricter rule (no group or other writes). For other group-writable package stores, point `PATH` to verified standalone binaries in an owner-only directory instead. Sessions run with a cleared environment and a private working directory. The sandbox permits local writes there and to the current provider's existing state directory: `~/.config/sentry` for the session database, `~/.posthog/api-cli` for the bundled client, or `~/Library/Preferences/cloudflare/config` so `cf` can persist automatic OAuth renewals. Raw replies are not printed. Look for `origin: "cli_session"` in JSON.

When a provider tool is blocked, read `next_action` before changing credentials. A missing eligible executable, an untrusted resolved path (including a writable parent), and a version mismatch require different fixes. Session checks name the rejected executable, including `node` when required. Do not relax shared directory permissions or switch accounts to fix a tool selection error.

### `metrics` — scoped aggregate reads

```sh
biner metrics --project ./Reader --days 7 --json
biner metrics --project ./Reader --service revenuecat --days 30 --json
biner metrics --project ./Reader --days 7 --cli-session --json
```

This command requests authenticated reads for enabled `asc`, `revenuecat`, `sentry` and `posthog` bindings, or only the selected service. It does not send events, create report requests, or retain customer data. It uses the last 1–90 complete UTC days (default 7). For PostHog, list the approved event names in `biner.automation.toml`:

```toml
[metrics]
posthog_events = ["onboarding_completed", "document_saved"]
```

`result.sources` labels each observation and any failure. Each metric reports its definition, unit, currency when applicable, timezone, available dates, freshness and provider computation time when known. Counts cover those dates only. A reported zero is different from `null` (missing, incompatible, delayed or denied). A snapshot uses the last available day, not a sum of daily balances. Exit 0 means at least one usable aggregate; check `result.partial`, source status and dates before comparing. If none are available, inspect the failures: 3 for missing prerequisites or evidence, 1 for execution or parsing failures. Invalid options exit 2.

Apple may name its standard report `App Downloads Standard`. `downloads_not_reported` means the report exists but has no daily instances. PostHog session queries do not prove cache freshness; a namespace warning blocks the count instead of reporting zero.

| Read adapter | Scope, permissions and limits |
|---|---|
| ASC 7.16.0 | Verify the team, bundle and app under the project credential. Requires access to an existing analytics request and [App Store Downloads Standard](https://developer.apple.com/documentation/analytics-reports/app-download). Counts first-time downloads, redownloads, updates and restores separately on iOS devices. Newer processing batches replace older data for the same date. The last two days may change. A one-time snapshot is historical. With `ASC_VENDOR_NUMBER` and Sales and Trends access, read [daily Summary Sales](https://developer.apple.com/help/app-store-connect/reference/reporting/summary-sales-report/) net app units for the verified SKU and Apple ID, excluding bundles, IAP and redownloads. The same calendar labels represent Pacific days, not UTC instants. Files are temporary and private; parsing is capped at 128 MiB per report family. Reduce `--days` for larger exports. |
| RevenueCat `rc` 1.0.1 | Requires bound project and Apple app IDs (an inherited `RC_PROJECT_ID` must match when set), scoped `RC_API_KEY` and [Charts read access](https://www.revenuecat.com/docs/api-v2/charts-and-metrics), or the explicit session mode above. Uses exact App filters for activity and First App for conversion cohorts. First App attributes customers by their initial app, not exclusively by where they converted. Separates active trials, trial starts, active paid subscriptions, paid starts by type, product changes and revenue after refunds before taxes/commission. Sums CLI decimal values per currency, not proceeds. Trial conversions use the same trial-start cohorts; paying conversion uses mature new-customer cohorts and a 7-day timeframe. Missing selectors, incompatible measures and empty denominators are unavailable. Expiration is not cancellation or payment. |
| Sentry 4.7.0 | Requires scoped [Explore](https://docs.sentry.io/api/explore/query-explore-events-in-table-format/) access to the exact org/project. Error count includes only [Apple SDK releases](https://docs.sentry.io/platforms/apple/guides/ios/configuration/releases/) named `<bundle>@…`, across environments. Custom release names outside that convention are excluded. |
| PostHog US/EU | Requires the configured organization/project and [Query Read](https://posthog.com/docs/api/queries). Counts exact event names with the iOS SDK `$app_namespace` matching the bundle. Events without that property are excluded. Use 1–20 distinct names, up to 100 ASCII letters, digits, spaces or `_$.:-` each. No raw events, user queries or free-form SQL. |


### `portfolio` — studio observations

```sh
biner portfolio --project "$STUDIO" --days 7 --json
biner portfolio --days 30 --service revenuecat --cli-session
```

Use the studio directory or run from its root. Reads cover direct v1 app directories only (10,000 entries, 100 candidates). Days: 1–90 complete UTC days, default 7. Filter to `asc`, `revenuecat`, `sentry` or `posthog`; omit to read enabled sources serially with provider pacing. Existing CLI sessions are opt-in for the three non-Apple services. No profile switching, report creation or write approval. Conflicting identities are excluded together.

Check `partial`, errors and coverage before comparing. Only matching definitions, events, units, currencies, dates and freshness contribute to a total. Values with unknown freshness stay separate. Portfolio skips account-wide Sales and Trends and unrelated RevenueCat charts. Active trials and paid subscriptions are snapshots. Errors are not crash counts. Missing data and unknown delivery states are not zero or evidence of public availability. Some usable data can return 0 despite missing observations.

### Aggregate history and decisions

Both `metrics` and `portfolio` accept `--daily`, `--lag-days 2`, `--compare` (preceding equal window) and `--opportunities` (includes comparison; defaults `--min-sample 30 --min-change-percent 20`). Only comparable observations qualify. An explicit comparison may require a second paced window. No provisional day, unknown freshness, missing type or suppressed value is a measured zero. Sentry and PostHog are range-only. No intraday data is inferred. `--snapshot` opts into bounded private aggregates (`metrics-v1`, 365 days, at most 30,000 rows and 32 MiB per ledger); `--history` is offline and needs the matching scope, session mode and periods. History older than seven days is stale. Review delayed corrections before relying on deltas. `--export "$PRIVATE_DIR/new.csv"` also supports `.json` and `.md`; use a private directory outside the selected project.

### `aso` — research and optional keyword tracking

```sh
biner aso --project "$APP" --keywords 'meal plan,grocery list' --storefront us --json
biner aso --project "$APP" --storefront id --rankings --export ./research-id.json --json
biner aso --project "$APP" --storefront gb --json
biner aso --project "$APP" --track --plan --json
biner aso --project "$APP" --track --plan --auth --json
biner aso --project "$APP" --track --execute --approve "$ASO_DIGEST" --json
```

Optional section in `biner.automation.toml`:

```toml
[aso]
keywords = ["meal plan", "grocery list"]
# Until the app is released: exact ID or unique name of an unreleased OpenASO placeholder.
# It takes precedence over app.asc_app_id; remove it after release.
# tracked_app = "tmp_example"
```

Use [OpenASO 0.7.0](https://openaso.byteform.co/mcp), running locally with Settings → MCP Server enabled. Biner uses the saved loopback port (default 2776), `/usr/bin/curl` without redirects or proxies, protocol `2025-06-18`, and the discovered tool schemas and safety hints. An explicitly disabled `openaso` integration blocks access. The [tool contract](https://github.com/iam-rohid/openaso/tree/v0.7.0/src/main/mcp) is version-pinned. Only initialization and tool discovery were inspected on the installed server; tool calls are covered by isolated fixtures, not live account operations.

Research is an explicit read, not a tracking plan. `--keywords` replaces the configured list. Use 1–100 terms of at most 100 UTF-16 units each; normalized duplicates are combined. The studio's primary research storefront defaults to US. Override with any [supported code](https://github.com/iam-rohid/openaso/blob/v0.7.0/src/shared/countries.ts); this does not set distribution locales. `explore_keywords` uses batches of 50, no forced refresh. OpenASO may query Apple and update its own search cache. Results include up to five leading apps per term. `--rankings` adds `get_keyword_ranking` (up to 25 ordered apps per term). Popularity and difficulty are estimates. `snapshot_position` is historical, not a live rank; null means no app ID or no observed position in the returned results. Unavailable scores stay null. `observed_at` and per-term `data_at` are UTC Unix seconds. Failed terms or stale/undated data return 3 with partial evidence. Retry after any provider rate limit clears.

A matching complete snapshot is reused only while both observation and provider data are under 24 hours old. Snapshots and indices are private under `automation-v1/<project-hash>/aso/`. `--export` creates a new 0600 JSON file in an existing user-owned directory without following symlinks or replacing files. Review exports before sharing.

`--track` changes the operation. Local planning is the default and never contacts OpenASO. `--auth` allows `list_apps` and `get_app_keywords` for one exact tracked ASC app or explicitly configured unreleased placeholder and its default storefront. Since 0.13.0 a set `[aso].tracked_app` selects the unreleased placeholder even when `app.asc_app_id` exists; when OpenASO also lists the released ASC app, `result.warnings` advises removing `tracked_app`. Target blockers include the candidate count and the candidate's unreleased flag and storefront. Inspect `result.additions` and `result.approval_digest`; a plan with blockers can return 0 without authorizing anything. Repeat with the same inputs and the digest for an approved addition. Execution rechecks the complete set, calls `add_keywords` at most once and verifies the exact set afterward. An unchanged set needs no approval. Replan a stale diff. If interrupted, repeat the same execution for read-back; `mutation_unresolved` blocks another write until the expected state is verified. Sets above 1,000 cannot be verified with this MCP version. No placeholder creation, linking, forced refresh or removal is supported. Research flags `--export` and `--rankings` cannot accompany tracking.


### ASO intelligence

Use `aso --opportunities --storefront US`, `aso --competitors "$ASC_IDS" --storefront GB` (up to ten explicit comma-separated IDs), or `aso --compare-storefronts US,ID,GB` with approved keywords and `--project "$APP" --json`. Add `--rankings` only for detailed results. Research supports private create-only `.json` or `.md` exports. `aso --metadata-audit en-US --storefront US` checks local approved metadata only. Each `exact_phrase_fit` row reports `exact_phrase_present`, `review_redundancy`, `tokens_across_fields` (no exact phrase, but every word appears across name, subtitle and keywords; `fields` lists where), or `potential_keyword_fit_gap` (at least one word appears nowhere). None changes tracking.

In `biner.automation.toml`, `[aso.relevance.US]` maps quoted normalized terms to approved relevance (0–100); `[aso.non_brand_keywords]` maps storefronts to explicit term arrays. `[aso.scoring]` defaults: `popularity_weight = 40`, `ease_weight = 25`, `relevance_weight = 35`, `momentum_points = 10`, `minimum_non_brand_terms = 3`, `entrant_days = 90`. Rank by the weighted mean of estimated popularity, `100 − difficulty` and relevance, rounded down; missing or stale input has no score. The optional momentum adjustment uses comparable observed ranks, not a forecast. Popularity is not search volume. Top-20 visibility is not commercial viability. Missing review velocity, reach, revenue, subscription terms or brand dependence stay unknown.

### `aso --history` — local rank changes

```sh
biner aso --rankings --project "$APP" --keywords 'meal plan,grocery list' --storefront us --json
biner aso --history --project "$APP" --keywords 'meal plan,grocery list' --storefront us --json
```

Fresh ranking reads for a declared bundle and numeric ASC app ID retain private immutable references. Reuse does not create another observation or backfill old unbound snapshots. History uses the same keyword/storefront defaults and never contacts MCP, creates a cache, exports data or changes tracking. Compare the last two distinct provider observations per term. Positive delta means improvement; entering or leaving the measured window has no numeric delta. Stale, failed or incomplete evidence is unavailable, not rank zero. Check `partial`; no usable pair exits 3.

### `clean` — review and remove old local build logs

Use `biner clean --project "$APP" --inventory --json` or `biner clean --studio-cache --inventory --json` from the studio to inspect known logical cache bytes by artifact class. This mode creates no cache, takes no locks, and removes nothing. Incomplete classes report only known bytes, not reclaimable space. Global screenshots have no project attribution. Do not combine inventory with retention or approval flags. Pending local version recovery and unverifiable evidence protect affected logs. Ranking history is never a cleanup target.

```sh
biner clean --project /path/to/App --plan --older-than-days 30 --json
# Review result.candidates, exclusions and approval_digest first.
biner clean --project /path/to/App --older-than-days 30 --execute --approve "$DIGEST" --json
# Independent scope: run from the validated studio root, without --project.
biner clean --studio-cache --plan --json
```

The default plan is read-only. It uses the effective account's private local cache, not `$HOME`, and never creates missing cache directories. `--older-than-days` accepts 1–3650 (default 30). Only a private `build-v1/<slot>/attempt-*/xcodebuild.log` older than that window and alone in its attempt directory can qualify. Studio scope includes only projects whose nearest studio is this one. Unknown identities, unsafe files, links, retained evidence references, unresolved intents and unreadable indexes are excluded. DerivedData, test results, screenshots, release and automation artifacts, product receipts, identities and lock files are never cleanup targets.

A standalone log does not record a verified build outcome. A failed build's log can qualify under the same rules as a successful build's log. Keep the plan unapproved if any candidate is still needed for diagnosis.

A plan is not a deletion. `approval_digest` is null when there is nothing to remove. For a nonempty selection, repeat the same scope and retention with `--execute --approve` using the reviewed digest. Biner locks the existing slots and checks the full batch again before unlinking; it removes an attempt directory only if empty. `candidate_bytes` and `removed_bytes` are logical log bytes, not estimated disk savings. `skipped_bytes` counts known retained standalone log bytes plus unremoved candidates during execution; protected trees and unknown sizes are not summed. If blocked (3), replan and review. For a busy slot or local I/O failure (1), check per-candidate `removed`, wait for any active build, resolve the reported problem and replan. Invalid flags exit 2. There is no remote or automatic cleanup.


