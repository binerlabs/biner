# Biner Labs CLI 0.8.0

`biner doctor` is a synchronous diagnostic for macOS, native iOS projects, and their attached Astro sites. In project mode, it creates a missing `biner.toml` and makes no other changes to the project. It reports observed readiness without installing dependencies, opening Xcode, booting a simulator, building, or deploying anything.

`biner build` runs one native Xcode Debug build of a trusted, existing iOS project for the project's declared primary simulator.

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

## Build usage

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
- `failure` is `null` on `PASS`; on `FAIL` it contains a `code` and a remediation `message`. Codes: `invalid_project`, `xcode_unavailable`, `destination_unavailable`, `cache_busy`, `spawn_error`, `io_error`, `timeout`, `cancelled`, `xcodebuild_failed`.

## Simulator QA and distribution

All six commands accept `--project <PATH>` (directory, `.xcodeproj`, or `.xcworkspace`), `--json`, and `--timeout <SECONDS>` (1–3600, default 900). Project discovery is the same as `build`. The deadline bounds managed native execution, state polling, and artifact streaming; it cannot interrupt every synchronous filesystem operation or prevent independently detached native processes from continuing. Run only against trusted checkouts: Xcode can execute project build phases, resolve dependencies, and use existing signing state.

```sh
biner run --project /example/App --json
biner run --project /example/App --no-build
biner run --project /example/App --launch-arg=-app-test-fixture --json
biner test --project /example/App --kind unit --only 'UnitTests/SmokeTests/testLaunch' --json
biner logs --project /example/App --since 10m --limit 50 --json
biner screenshot --project /example/App --json
biner archive --project /example/App --export --json
biner release --project /example/App --archive "$ARCHIVE" --json
```

The simulator commands select the exact pinned **primary** iPhone 17 by default. Use `--simulator peer` only for an explicit, sequential CloudKit phase, and only with positive CloudKit evidence and a distinct configured peer. Biner coordinates simulator operations across projects through an owner-private nonblocking lock. It checks the selected Xcode's entire visible inventory before and after state transitions. If that inventory contains multiple booted devices, an unrelated booted device, an unidentified pin, or an unresolved transition, Biner stops; it does not shut down an unrelated simulator. The lock does not coordinate Xcode, other users or third-party processes. Biner never creates, clones, erases or downloads simulators and never selects a physical device.

| Command | What it verifies | What it does not verify |
| --- | --- | --- |
| `run` | Incremental Debug build, target-specific simulator product, installation, exact bundle launch and PID | The process stayed alive or the intended screen appeared |
| `test` | Shared Debug Test action and default test plan, one pinned destination, actual XCResult counts and selected tests, with parallel testing off | Universal purchase assertions, CloudKit convergence, accessibility matrices or physical-device QA |
| `logs` | Recent events attributed to the installed app and matching local crash reports | Complete telemetry, logs purged by the OS, or crash absence |
| `screenshot` | A complete device PNG, pixel dimensions and capture time | Foreground app, feature correctness or visual parity |
| `archive` | Release device target, signed `.xcarchive` identity and, with `--export`, signed App Store IPA identity and SHA-256 | Apple processing, distribution approval or QA |
| `release` | Local plan or explicitly authorized, freshly reconciled ASC delivery stages | Apple review timing or storefront availability from submission alone |

- `run --no-build` revalidates the last product verified by `run` against its private receipt, including the app tree digest, bundle and Mach-O platform. It does not compare source inputs or guarantee the last product matches current source. A Biner build or test that may replace the shared product invalidates the receipt. Running again restarts only the selected app and never uninstalls it. `run` and `test` may initialize a missing app manifest; `run --no-build` does not.
- Use repeated `run --launch-arg=ARG` options only with arguments supported by the selected Debug app, such as an isolated QA fixture. Arguments are appended literally after the bundle identifier, with no shell parsing. Biner does not print their values or read launch arguments from the shared scheme. Limit: 32 arguments, each 1–512 bytes without control characters. Do not pass secrets as launch arguments.
- `test --kind all|unit|ui` defaults to `all`. `--only <TEST-ID>` accepts a configured Xcode target, suite or case identifier and checks the executed identities. Xcode uses the selected shared scheme's Debug Test action and its default plan when configured. An empty suite, skipped-only or expected-failure-only result does not pass. Counts and an XCResult reference can be reported on native failure. The reader supports XCResult test-results schema `0.5.0`. Use the app's own StoreKit Testing or RevenueCat Test Store assertions for purchase QA, and its own primary/peer assertions for CloudKit; generic Biner reports leave those conclusions `NOT_TESTED`.
- `logs` and `screenshot` require the chosen device to be the sole active pinned simulator. Neither boots, switches, launches, initializes configuration, or changes device settings. Logs accept `1m` through `24h` (`m`, `h`, or `d`; default `10m`) and 1–500 entries (default 50). Unified logs use an exact installed executable, or an exact app subsystem and matching executable in a prior installation on the same device. Local `.ips` attribution requires the intended bundle and device container. Source statuses mark unavailable or partial collection separately; zero reports does not prove no crash occurred.
- `screenshot --output <PATH>` publishes a new `.png` in a canonical, owner-controlled directory. It refuses symlinks, traversal and existing names. Without `--output`, it writes to a unique private cache directory. Output is mode `0600`; an explicit location can still expose an image through backups, synchronization or Git. A device capture can contain system overlays or account information. Do not share it by default.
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

Write actions require the app's owner-only scoped `.asc/config.json` and ASC CLI **7.16.0** from a trusted absolute path outside the project. There is no Keychain, inherited token, or global account fallback. Biner reconciles the exact bundle, app ID when declared, iOS version, and authenticated bundle registration's team prefix and app relationship. If ASC does not expose both relationships or a legacy application identifier prefix differs from the team ID, it blocks rather than assuming ownership. Scoped reads use ASC's `--read-only` guard. Raw credential and ASC responses are not included in reports. No real delivery is required to test this adapter.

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

Doctor and build can atomically create only a missing **app** `biner.toml` without overwriting an existing entry: versioned under a marked studio, integration-only otherwise. Environment doctor creates nothing. The CLI never generates studio or machine config.

An unversioned `[integrations]`-only app keeps the bounded legacy fenced-YAML reader. A versioned app never falls back to YAML. For a staged migration, it accepts only temporarily identical populated legacy fields; unknown populated fields or conflicting declarations fail. Record `studio_directory` as derived and `historical_asc_cli_version` as historical; neither is a runtime setting. Keep a private rollback copy, validate both commands against the new config with legacy declarations still in place, then remove the entire block and revalidate. To roll back, restore the backed-up app manifest and rules/workflow as a set. Remove the legacy reader and integration-only initialization once remaining projects have migrated.

### Byteform OpenASO

With `openaso = true`, doctor verifies that the [Byteform OpenASO](https://openaso.byteform.co/mcp) desktop app answers an MCP initialization request on `127.0.0.1`. Keep the app open with its MCP server enabled. Doctor uses the port saved in OpenASO's settings, or `2776` by default, and requires `curl` on `PATH`. This check does not need `--auth` or an OMP registration and does not call MCP tools.

### Authentication

Without `--auth`, doctor does not perform service API reads or open credential files. Project credential checks inspect only presence, ownership and permissions; no files are sourced and no ignored XCConfig values are read. `--auth` adds the following guarded reads only for the exact supported CLI versions:

| CLI | Accepted input | Evidence |
| --- | --- | --- |
| App Store Connect `asc` 7.16.0 | The scope's owner-only regular ASC config. Project scope never falls back to the global file or Keychain. | An app-list read proves authentication, even if empty. Scope the read by bundle ID in project mode; access requires a matching app record and any declared app ID. |
| RevenueCat `rc` 1.0.1 | Inherited `RC_API_KEY`; project mode also requires `RC_PROJECT_ID` matching the local binding. | Project mode reads the exact project. Environment mode reads the projects list without proving app access. |
| Sentry `sentry` 4.7.0 | Inherited `SENTRY_AUTH_TOKEN`, with `SENTRY_ORG` and `SENTRY_PROJECT` matching the local selector. Project mode only. | A fresh typed project read must match the slug and organization or known exact ID, with no explicit access denial. This proves read access only. |

PostHog, Cloudflare, CloudKit and OpenASO have no remote adapter in this release. No login, OAuth refresh, profile switching, provisioning, telemetry, or credential mutation is requested. Guarded probes use a cleared environment, neutral home and working directory, bounded output and deadlines. If a guard fails, doctor does not retry without it. Only a typed success response proves authentication; unstructured failures and cached identity never do. The versioned ASC error envelope can distinguish a remote 401 from a scoped 403/404. See the [ASC error contract](https://github.com/rorkai/App-Store-Connect-CLI/blob/7.16.0/cmd/json_errors.go), [RevenueCat command reference](https://www.revenuecat.com/docs/tools/cli/commands), and [Sentry project command reference](https://cli.sentry.dev/commands/project).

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
