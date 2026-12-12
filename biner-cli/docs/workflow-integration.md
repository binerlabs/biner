# Using Biner from the iOS workflow

This is a proposed command mapping, not a change to the studio workflow. OMP owns app code, product decisions, evidence review and the approval record. Biner executes the named checks. Use the same canonical `--project "$APP"` everywhere, include `--json`, and retain the process exit status **before** parsing stdout. Never pass an account secret in a flag or launch argument.

| Workflow | Operation and handoff |
| --- | --- |
| 00 | Use direct OpenASO MCP in an unconfigured research folder. Do not create an app just to run Biner. For later scoped research on an approved app use `aso --keywords "$TERMS" --storefront us`. Keep estimates separate from commercial evidence. |
| 01–06 | Product and design decisions stay outside Biner. Approve the name, slug, local identity and intended integrations. |
| 07 | `init --name "$NAME" --slug "$SLUG" --plan`, then `--execute` for missing local paths. Implement the app and add the studio workflow before `doctor`. Declare verified IDs separately. `setup --plan`, then approved scoped discovery and changes. `aso --track --plan --auth` is a different approval. |
| 07 (new app) | Alternatively, review `scaffold --plan` with explicit identity, template, versions and integrations; repeat with `--execute`. Use trusted `--generate` in both calls when supported or generate Xcode output separately. Template 2 SDK/website inputs require independent approval. Never overwrite existing staging work. Implement the product and verify bindings. |
| 07 (configuration) | `config validate` and `config show` inspect without initializing. Review `config migrate --plan` for legacy integration declarations; preserve legacy pins until reconciled. |
| 08 | Use `run` once for an approved Debug build and launch with app-specific isolated arguments, `build` alone for compilation only. Inspect `result.build` where present and check `installed` and `launched` separately. Keep `test`, `logs`, `screenshot` and real journey checks. A standalone build does not produce a `run --no-build` receipt. |
| 09 | `qa --plan`, then `qa`. If `qa --help` lists `--progress`, use `qa --progress --json` for live stages and verified batch counts on stderr. Keep stdout separate for the final report. Review actual captures against exports, resume with `qa --candidate "$CANDIDATE" --visual-report "$VISUAL"`. After authorized signing, `qa --candidate "$CANDIDATE" --bind-archive "$ARCHIVE"`. A bound candidate cannot authorize `release`. |
| 09 (independent) | Use `qa --audit` on declared local production inputs. This static report does not replace simulator QA or archive evidence. |
| 10 | `deploy --plan`, `deploy --build-only` when approved for local execution, then scoped plan, approval and live verification. Use `aso` for updated research. |
| 11 | Creative production and approval stay outside the CLI. Inventory with `metadata --plan`. Where supported, `assets audit --manifest FILE` and `assets export --manifest FILE --output NEW_DIR` validate or package approved files only. |
| 12 (preparation) | `version --show`; for changes use explicit `--set VERSION --build NUMBER --plan`, review, then `--execute --approve SHA256` with the same values. Run `localization audit` on native and store inputs. Recollect any evidence invalidated by version or source changes. |
| 12–13 | Check every approved locale, legal link, review input and asset. Use `metadata --plan --auth` before applying a diff. Plan a draft event separately with `--event KEY`. No event submission. |
| 14 | `ship --plan`, scoped plan and authorized execution. Keep the run ID and resume after evidence or processing gates. Alternatively use the individual `archive` and `release` operations, not both delivery routes concurrently. Only a separately approved manual release uses `release --execute --publish-approved`. |
| 15 | `status` for historical local evidence, `status --auth` for fresh reads, `metrics --days 7` for complete requested days, `aso` for storefront research. Processing, approval and public availability are different states. |

For Step 07 with a verified PostHog organization and project ID, pin both in `[app]` and run `setup --project "$APP" --service posthog --plan --auth --json` with project-scoped `project:read`. Inspect `result.services[].evidence.bound` and `sdk_verified` separately. Do not request organization inventory access just to verify an existing project. If only identity is needed and a trusted session exists, use `status --project "$APP" --service posthog --auth --cli-session --json` instead. Neither result proves runtime ingestion.

For Steps 07–09, resolve only missing proof. Where advertised by installed help, `status --project "$APP" --auth --cli-session --check revenuecat-catalog --json` compares a pinned RevenueCat graph, including explicitly declared current offering and Test Store mappings. `status --project "$APP" --auth --cli-session --check cloudkit-association --json` requires scoped ASC credentials and one authorized private file session selected by `ASC_WEB_APPLE_ID`. It verifies the actual App ID link, not just ICLOUD enablement. See the README for prerequisites. If unsupported, use authorized exact-target reads. Neither check grants approval, replaces full setup, resolves an uncertain write or proves SDK behavior.

Keep mandatory current signing, identity or association conflicts open. A missing later-only management credential or production observation does not by itself require immediate owner intervention. Preserve verified partial evidence, record the missing check at first use and verify it there. Resume only affected checks after access or configuration changes.

For studio review after step 15, use `portfolio --project "$STUDIO" --days 7`. Compare only matching coverage; inspect each unavailable or conflicting app separately.

For a bound app, request `aso --rankings` only when a new provider read is appropriate. Use `aso --history` for local comparisons. `clean --inventory` reports known sizes only. Follow with `clean --plan` only for explicit maintenance; review the exact standalone logs before approving deletion. Never clean as a failure-recovery step.

## Optional capability revision 2 paths

Unreleased at introduction. Check `--version` and top-level help once per binary; when advertised, `capabilities --json` lists compiled flags. Fall back to the supported commands above if absent. Use `guide --project "$APP" --step 07 --compact --json` with the actual step to locate local prerequisites and gates, not to replace the referenced instructions. Read app-specific decisions separately. Do not auto-install, update or sync. `git` PR/release commands target the CLI repository only and never stand in for app publication or version tags.

- 07: `setup --plan --auth --jobs 2` permits scoped independent reads. For serial discovery use 1. After partial results, use `--resume "$RUN_ID" --only-blocked --plan --auth` with the same app and service scope. Use `--refresh` instead of `--only-blocked` when current evidence is required. Historical rows are not PASS. Reconcile uncertain writes before retrying. Never translate a setup run ID into ship authority.
- 08: use `run --if-changed` for an approved Debug loop, or `watch --once` on an already active pin. For known checks use `test --only`. If `test --help` advertises repetition (0.11.0+), group up to 32 independent, disjoint selectors on unchanged inputs and one pin; otherwise run separately. Inspect all results. Do not combine ordered checks or CloudKit phases. For change-based selection use `test --affected` instead. `diagnose --input FILE` accepts full reports; `logs --follow` streams bounded NDJSON, not a report. Keep the same simulator limits and release tests.
- 09: `qa --candidate "$CANDIDATE" --visual-diff SPEC` can help review retained captures. Exit 3 requires inspection even for an exact match. No automatic parity, accessibility or release decision.
- 10–14: verify offline dependencies and actual site content before `deploy --build-only`. `aso --metadata-audit LOCALE --storefront CC` is a local fit check. Asset and metadata audits never authorize edits, event submission or release.
- 15: `metrics` or `portfolio --compare --snapshot` retains comparable period observations. Use `--history --compare` with the identical scope and dates for offline inspection. `aso --opportunities`, `--competitors ID` and `--compare-storefronts US,ID` are research only; use approved storefronts and relevance. Unavailable data is not zero.

`--profile` is opt-in and private. `profile --last --json` shows recorded counters, not complete third-party network activity. For supported commands `--json --compact` preserves decisions; select full output for detailed review. To keep both in one invocation add `--full-report "$PRIVATE_DIR/new.json"` under a private existing directory. Never repeat a mutation just for better diagnostics.

## Report handling

```sh
code=0
report=$("$BIN" ship --project "$APP" --plan --json) || code=$?
case $code in
  0) printf '%s\n' "$report" | jq -e '.schema_version == 1 and .command == "ship"' ;;
  3) printf '%s\n' "$report" | jq '{stage, failure, next: .result.next_action}' ;;
  1) printf '%s\n' "$report" | jq '{stage, failure}' ;;
  *) printf '%s\n' 'Invalid invocation or report failure; stop.' >&2 ;;
esac
```

Check the stage outcomes as well as the exit code. A plan can list blockers and still exit 0. Exit 3 means stop dependent work, inspect the missing evidence or pending state, and resume only the same authorized target. Doctor uses `overall_status` and `checks` instead; build uses its own report. Record only safe evidence references, status, version/build and observation time in `PROJECT_CONTEXT.yaml`. Do not copy the raw report, credential paths, customer data, launch arguments, review details, simulator pins, screenshots or raw logs there. Never select an approval digest automatically from JSON. Confirm scope, exact actions and release mode against the existing approval record. Re-plan when inputs or targets change.
