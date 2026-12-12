# Using Biner from the iOS workflow

This is a proposed command mapping, not a change to the studio workflow. OMP owns app code, product decisions, evidence review and the approval record. Biner executes the named checks. Use the same canonical `--project "$APP"` everywhere, include `--json`, and retain the process exit status **before** parsing stdout. Never pass an account secret in a flag or launch argument.

| Workflow | Operation and handoff |
| --- | --- |
| 00 | `aso --keywords "$TERMS" --storefront us` for evidence, not product selection. Use separate storefronts explicitly. |
| 01–06 | Product and design decisions stay outside Biner. Approve the name, slug, local identity and intended integrations. |
| 07 | `init --name "$NAME" --slug "$SLUG" --plan`, then `--execute` for missing local paths. Implement the app and add the studio workflow before `doctor`. Declare verified IDs separately. `setup --plan`, then approved scoped discovery and changes. `aso --track --plan --auth` is a different approval. |
| 07 (new app) | Alternatively, review `scaffold --plan` with explicit identity, template, versions and integrations; repeat with `--execute`. Generate Xcode output separately, then implement the product and verify bindings. |
| 07 (configuration) | `config validate` and `config show` inspect without initializing. Review `config migrate --plan` for legacy integration declarations; preserve legacy pins until reconciled. |
| 08 | `build`, `run` with app-specific isolated arguments, `test`, `logs`, `screenshot`. A launch, a PNG and a passing unrelated test do not prove a journey. |
| 09 | `qa --plan`, then `qa`. Review actual captures against exports, resume with `qa --candidate "$CANDIDATE" --visual-report "$VISUAL"`. After authorized signing, `qa --candidate "$CANDIDATE" --bind-archive "$ARCHIVE"`. A bound candidate cannot authorize `release`. |
| 09 (independent) | Use `qa --audit` on declared local production inputs. This static report does not replace simulator QA or archive evidence. |
| 10 | `deploy --plan`, `deploy --build-only` when approved for local execution, then scoped plan, approval and live verification. Use `aso` for updated research. |
| 11 | Creative production and approval stay outside the CLI. Inventory with `metadata --plan`. |
| 12 (preparation) | `version --show`; for changes use explicit `--set VERSION --build NUMBER --plan`, review, then `--execute --approve SHA256` with the same values. Run `localization audit` on native and store inputs. Recollect any evidence invalidated by version or source changes. |
| 12–13 | Check every approved locale, legal link, review input and asset. Use `metadata --plan --auth` before applying a diff. Plan a draft event separately with `--event KEY`. No event submission. |
| 14 | `ship --plan`, scoped plan and authorized execution. Keep the run ID and resume after evidence or processing gates. Alternatively use the individual `archive` and `release` operations, not both delivery routes concurrently. Only a separately approved manual release uses `release --execute --publish-approved`. |
| 15 | `status` for historical local evidence, `status --auth` for fresh reads, `metrics --days 7` for complete requested days, `aso` for storefront research. Processing, approval and public availability are different states. |

For studio review after step 15, use `portfolio --project "$STUDIO" --days 7`. Compare only matching coverage; inspect each unavailable or conflicting app separately.

For a bound app, request `aso --rankings` only when a new provider read is appropriate. Use `aso --history` for local comparisons. `clean --inventory` reports known sizes only. Follow with `clean --plan` only for explicit maintenance; review the exact standalone logs before approving deletion. Never clean as a failure-recovery step.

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
