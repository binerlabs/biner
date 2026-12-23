# Workspace acceptance

Historical baseline (0.23.0):

`cargo fmt --all -- --check` and `cargo clippy --locked --all-targets -- -D warnings` passed. Full suite with four test threads: **503 passed, 0 failed, 2 ignored**. The ignored entries are the opt-in timing benchmark and the HTTP server helper launched separately by the dev-server test. Both iOS guide variants resolved Steps 05–11 and included the optional Step 07 prompt in their scoped contract output.

Local macOS checks use disposable workspaces, real CLI processes and isolated provider fixtures. Run from `biner-cli/` with `cargo test --locked --test 'flow_*'`. For the entire repository use `RUST_TEST_THREADS=4 cargo test --locked` to limit contention between process-heavy native fixtures. The regular parallel run encountered a 10-second timeout in the existing watch fixture; that case passed when run alone. No test outcome here certifies production access, a storefront release or a human design decision.

| ID | Local result | Reproducible evidence in `tests/` |
| --- | --- | --- |
| A01 | Pass: sibling state ignored, empty folder unchanged, configuration alone cannot resume | `flow_workspace.rs` · `a01_a02` |
| A02 | Pass: nested project, explicit root, studio and nested Git boundaries | `flow_workspace.rs` · `a01_a02` |
| A03 | Pass: malformed JSON, unsupported schema, missing files, invalid dependencies, duplicate and escaping paths rejected; original migration sources preserved | `flow_workspace.rs` · `a03`, `migration_preserves`, `legacy_v1` |
| A04 | Pass: accepted and in-progress work survives an urgent fix in fresh processes | `flow_workspace.rs` · `a04_a13` |
| A05 | Pass: active/paused selection, stale revision, interrupted journal and external-edit conflict | `flow_workspace.rs` · `a04_a13`, `a05_a16` |
| A06 | Pass: owner decisions, untrusted import conflicts, editable prompts and targeted setup | `flow_discovery.rs` |
| A07 | Pass: Web doctor, build, log, screenshot, dev readiness and stop, mixed-target isolation, legacy native help | `flow_web.rs`, `flow_workspace.rs` · `mixed_roots` |
| A08 | Pass: rule edits, switches, snapshot restore, prune and mandatory conflicts | `flow_rules.rs` · `a08`, `preset_conflict` |
| A09 | Pass: task/platform resolution, preview and live handoff match | `flow_rules.rs` · `a09`, `flow_discovery.rs` · `implementation_handoff` |
| A10 | Pass: local formats, corrupt imports, gallery, immutable versions, loopback SigV4 requests, offline cache and ETag conflict | `flow_refs.rs` |
| A11 | Pass: representative review, revision, rejected incomplete recovery, named approval, stale evidence | `flow_design.rs` |
| A12 | Pass: seven independent studies, practice isolation and selective reopening after build or localized export changes | `flow_quality.rs` |
| A13 | Pass: failed QA, rerun, local delivery plan, hold, resume and closure without publishing | `flow_web.rs` · `failed_qa`, `flow_workspace.rs` · `a04_a13` |
| A14 | Agent workflow: preview existing documents and verified gallery originals without adoption or pinning | `flow_discovery.rs`, `flow_refs_gallery.rs` |
| A15 | Pass: non-TTY usage, invalid arguments, version and JSON contracts | `flow_workspace.rs` · `a15`, `acceleration_test.rs` |
| A16 | Pass: changed branch, brief, evidence and rule content detected; separate project and reference state | `flow_workspace.rs` · `a05_a16`, `flow_rules.rs` · `a16`, `flow_refs.rs` |

The Web fixture executes local command contracts and verifies local HTTP readiness. It does not install Chrome, sign into Cloudflare or deploy. R2 traffic is loopback only; gallery automation checks local contact-sheet contents and a viewer handoff, not OS rendering on every machine. Figma inputs are synthetic links and local evidence; no MCP edit, image generation or credit expenditure. Native fixtures do not boot a simulator or upload to Apple. Check real target access, captures, owner decisions and provider read-back separately in an authorized project session.
