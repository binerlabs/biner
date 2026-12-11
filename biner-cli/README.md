# Biner Labs CLI 0.2.0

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

Doctor and build enforce config ownership, typed v1 policy, Xcode target and available destination checks, and the one-boot limit without changing simulator state. Doctor also checks the peer if CloudKit applies. Target mutation and sequential CloudKit QA belong to future simulator automation; purchase QA, text size and parallel testing belong to test execution; TestFlight, release branches/tags and submission belong to release workflows. The present commands do not execute those workflows.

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
