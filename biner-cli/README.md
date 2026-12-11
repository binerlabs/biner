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

Use a full Xcode installation selected by `DEVELOPER_DIR` or `xcode-select`. Declare `studio.primary_simulator_udid` in canonical project metadata. The pin must identify an available iPhone 17 on an installed iOS runtime compatible with Debug and the Mac. At most one simulator may be booted across the host. The primary can be shut down, and a sole unrelated booted device is allowed. Build does not create, boot, shut down, or otherwise change simulators.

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
- `project_path`, `scheme`, `destination_udid`, `xcodebuild_exit_code`, `derived_data_path`, `app_path`, and `log_path` are `null` until known. Paths are absolute, lossy UTF-8 strings. The native exit code is `null` if no numeric exit was observed.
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

The three doctor flags are independent. For an environment report, run outside any recognized project. Without `--project`, doctor walks from the current directory to the nearest `PROJECT_CONTEXT.yaml`, `project.yml`, `biner.toml`, or directory containing an immediate Xcode bundle. It does not cross the nearest Git marker, home directory, filesystem root, or the 16-ancestor limit. `AGENTS.md` alone does not select a project. `--project` takes a directory, `.xcodeproj`, or `.xcworkspace`; a bad explicit path produces a project failure, even in JSON mode.

Project scope checks app identity, the Xcode bundle and shared scheme, canonical workflow, declared service bindings, committed base XCConfig includes, and an attached Astro site. The canonical workflow is `indiehacker.md` unless a root-relative `studio.workflow_file` overrides it. Dated exports are not substitutes. For a website, declare a root-relative `website.path` in `PROJECT_CONTEXT.yaml`, or use an unambiguous app-local `website/` or `web/` Astro package. Doctor checks the build declaration and npm layout; the declared Node range is informational. It does not run site configuration, install dependencies, or validate a deployed domain.

The Mac-wide simulator boot limit is **one**, including devices outside the app's pinned pair. Project pins are matched by literal UDID, not device name. The primary must be a usable iPhone 17 on an installed compatible iOS runtime. CloudKit requires a distinct usable peer. This does not check physical devices, Apple accounts, CloudKit convergence, or purchases.

### Required project config

`biner.toml` is required at the project root. On the first project invocation, `biner doctor` or `biner build` creates it with an empty `[integrations]` table if it is missing. Neither overwrites an existing entry. If the file cannot be created, is not a readable regular file, or contains invalid TOML or unsupported options, doctor reports a failed `project.config` check and build fails preflight. Doctor's environment mode never creates the file.

Use `[integrations]` only for missing enablement defaults. Supported keys are `app_store_connect`, `revenuecat`, `sentry`, `posthog`, `cloudflare`, `cloudkit`, and `openaso`.

```toml
[integrations]
openaso = false
```

An omitted key leaves canonical evidence in control. `true` enables local checks without supplying a binding. `false` skips the integration only if it does not conflict with positive project evidence. Keep project targets in their canonical declarations; the TOML does not accept IDs, credentials, simulator pins, or profiles.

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
