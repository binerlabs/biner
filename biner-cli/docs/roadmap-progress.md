# Local roadmap evidence

Scope: local CLI 0.9.0, baseline `5debdb5853addb628e95a714a4d85bf562e23c4c` on clean `feat/9`. Milestone numbers below are planning labels, not published versions. No authorized real app observations were supplied. Use only owner-approved redacted evidence to reproduce app-specific blockers. Never acquire an active app's simulator or mutate an account for validation.

All Cargo commands use `CARGO_NET_OFFLINE=true` from the CLI crate. Focused checks use isolated source checkpoints while independent modules are in progress; final gates use the integrated checkout. Test filters in the table expand to `cargo test --locked <filter>` individually. The private temporary ledger contains only redacted local observations.

| Milestone / status | Modules and checks | Result, limits and next evidence |
|---|---|---|
| 0.9.x PARTIAL | `providers/sentry.rs`; baseline `cargo test --locked`; `providers::posthog`, `ship::`, `release::`, `timeout`, `providers::sentry` | Baseline stopped at 161 passed, 1 failed: second local Sentry process hit shared 5-second deadline instead of returning denial. Independent fixture deadlines, no live timeout change. Focused passes: 8, 4, 6, 3, 7. Exact binding, ambiguous results and lost-reply resume are fixture evidence only. First priority: obtain approved redacted failure cases; separately verify actual simulator behavior and scoped reads. Approved writes, submission, approval and public availability each require independent evidence. |
| 0.10 IMPLEMENTED (local) | `init`, `scaffold`, `config*`, `archive`, `main`, `automation_test`; `scaffold`, `--test automation_test`, `build::tests` | 2, 11, 20 passed. Synthetic `scaffold --plan`, then `--execute` twice (README flags): absent root preserved, 32 then 0 paths created. `xcodegen generate` 2.46.0 produced a shared scheme with both test targets, Release archive and XCConfig references. No known-free pinned simulator or installed site dependencies. Run build/run/unit/UI and offline Astro build only when provisioned. |
| 0.12 config IMPLEMENTED | `config_command`, `config*`, `main`, `automation_test`; `config`, `--test doctor_test`, `--test automation_test` | 10, 13, 13 passed. Corrected nested command order in the fixture harness. Typed no-op and legacy header plans are read-only; private paths, identifiers and contacts stay out of output. Reconcile populated legacy pins manually. |
| 0.11 IMPLEMENTED | `metrics/portfolio`, `metrics`, `metrics/charts`, `status`, `metrics_test`; `metrics::`, `status::`, `--test metrics_test` | 20, 1, 3 passed after fixture corrections. Typed fixture observations only. Obtain separate permission before scoped live reads; review failed rows and split coverage. |
| 0.12 version IMPLEMENTED | `version`, `release_selection*`, `build_selection`, `lineage`, `release`, `archive`; `version::`, `release_selection`, `lineage::`, `release::` | 6, 7, 1, 6 passed including disposable Git and recovery. `config validate` passed; `version --show` on generated fixture: source, generated settings and automation all 1.1.0 / 41, no issues. Static eligibility only. Verify archive and remote build reuse separately. |
| 0.13 localization IMPLEMENTED | `localization`, `metadata`, `plan`; `localization`, `metadata::` | 8, 6 passed. Synthetic catalogs and storefront pairs only. Declare native locales separately and resolve missing evidence; no app catalog translated. |
| 0.13 production audit IMPLEMENTED | `qa`, `qa/audit`, `deploy`, `qa_test`; `qa::`, `--test qa_test`, `deploy::`, `ship::` | 13, 4, 10, 4 passed after adding the required schema header to the new fingerprint fixture. Generated site without a lock correctly blocked with `astro_lock_missing`, no build. No network vulnerability lookup or legal claim. |
| 0.14 ASO IMPLEMENTED | `aso`, `aso/history`, `aso/research`, evidence helpers; `aso::` | 19 passed. Private local comparison, no history refresh or tracking. Collect distinct, bound observations separately for live evidence. |
| 0.14 inventory IMPLEMENTED | `clean`, `clean/access`, `clean/evidence`, `clean/inventory`, `clean/references`; `clean::`, `--test automation_test` | 13, 15 passed. Counts are scoped logical bytes, not recoverable space. Unscoped screenshots excluded; only approved old standalone build logs remain eligible. Never clean pending recovery. |
| Stabilization PARTIAL | `README.md`, `docs/workflow-integration.md`; `cargo fmt --all -- --check`; `cargo clippy --locked --all-targets -- -D warnings`; `RUST_TEST_THREADS=2 cargo test --locked`; `cargo build --locked --release` | All four passed, 256 tests. Overlapping the focused build and full test runners caused process-fixture deadline failures (7 in each run); run without overlap. `RUST_TEST_THREADS=2 cargo test --locked build::tests`: 20 passed. Integrated rechecks: `config` 18, `scaffold` 3, `release_selection` 8; counts above are earlier checkpoints. Release CLI `--version` = 0.9.0, `--help` retains 18 commands plus 5 new commands. Disposable SHA-256 update rehearsal passed: bad checksum, symlink and backup collision refused; manual and failed-verification rollback restored original. No installed binary changed. Simulator, offline Astro build and approved live evidence remain pending; no certification. |

Release smoke (synthetic v1 studio and approved synthetic workflow inputs; BIN is the absolute local release binary):

```bash
for mode in --plan --execute --execute; do
  "$BIN" scaffold --project "$APP" --name ExampleApp --slug example-app \
    --bundle-id org.example.binerfixture --template-version 1 --deployment-target 17.0 \
    --marketing-version 1.1.0 --build 41 --no-integrations --astro \
    --workflow-source "$RULES" "$mode" --json
done
(cd "$APP" && xcodegen generate)
"$BIN" config validate --project "$APP" --json
"$BIN" version --project "$APP" --show --json
```

Plan left the destination absent, execution created 32 paths then zero. All three version sources agreed. In this disposable fixture only, adding `[qa.audit]` and running `"$BIN" qa --project "$APP" --audit --json` blocked on the missing Astro lock (3); with the site detached, the native audit passed (0), both with `built: false`. `"$BIN" localization audit --project "$APP" --json` passed (0) for the synthetic reviewed two-locale catalog. No app, account or developer machine files were used as sample inputs.

Final default-concurrency verification: after a standalone run identified a shared 15-second CloudKit fixture deadline, extended only the multi-process fixture budget and required actual policy errors rather than any failure. Isolated the RevenueCat denial and rate-limit fixture deadlines too (`build_fixtures.rs`, `providers/revenuecat.rs`). No production deadline changes. `cargo test --locked runtime_switches_cloudkit` (1) and `cargo test --locked providers::revenuecat` (9) passed. Final `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked` (256 passed, default threads) and `cargo build --locked --release` all exited 0.
