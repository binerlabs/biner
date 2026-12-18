# Setup readiness (0.21.0)

Check `biner setup --help` for `--readiness`. For authorized Step 07 discovery, request the summary on the plan you already need. Do not repeat a provider read just to get a summary.

```sh
biner setup --project "$APP" --plan --auth --readiness --json
# Alternatives: local inputs only, or one fresh scoped gap
biner setup --project "$APP" --plan --readiness --json
biner setup --project "$APP" --service cloudkit --plan --auth --readiness --json
```

`--readiness` requires `--json` and conflicts with `--execute`. Planning is the default. Input is the normal project or Xcode bundle and its existing setup configuration, not a second manifest. Scope is the enabled setup services, or one `--service` (`asc`, `cloudkit`, `revenuecat`, `sentry`, `posthog`, `cloudflare`). OpenASO tracking is separate. `--jobs 1..3` controls independent read lanes (default 2). No extra discovery, provider writes or approval are performed. Normal authenticated plan receipts, private checkpoints and exact resume reconciliation still apply.

## Reading `result.readiness`

- `mode`: `local`, `history`, `authenticated` or `authenticated_resume`. Read each integration's own `status` and `freshness`; the mode describes the request, not success.
- `action_groups[]`: `action` and `services` in priority order. Reconcile an uncertain write (`reconcile_write`) before retrying. Resolve current setup issues (`resolve_prerequisites`), then inspect the existing full diff (`review_changes`) or obtain a fresh scoped plan when no digest is available (`replan_changes`). `discover` and `refresh_history` are unverified. `deferred` is for later checks; `observed` is fresh setup PASS only. Empty groups are omitted. A service can appear in multiple groups.
- `integrations[]`: service, status, freshness, change count (`changes`), optional `failure_category`, `blocker` and additional `prerequisite` guidance. Read `deferred[]` for the exact check, reason and consuming step. `later_checks` lists separate evidence still needed beyond setup. A deferred-only result is PENDING, neither PASS nor a current blocker. An approval alone is not a missing prerequisite. `--only-blocked` still includes reused integrations here as historical NOT_TESTED, not fresh PASS.
- Commands are argument arrays, not shell text. Append **one** suffix to `project` (the `biner setup --project PATH` prefix): `next` for one authorized discovery after a local plan, `integrations[].recheck` for a single gap after its prerequisite is resolved or its check is due, or `resume.only_blocked` / `resume.refresh` for the saved scope. Do not run every alternative. In compact output or if the path is not UTF-8, supply the original exact project or bundle prefix yourself.

```sh
biner setup --project "$APP" --resume "$SETUP_ID" --readiness --json
biner setup --project "$APP" --resume "$SETUP_ID" --plan --auth --only-blocked --readiness --json
```

Use the returned `result.run_id` for unchanged scope. Without `--auth` resume is historical inspection. Substitute `--refresh` for `--only-blocked` if all observations must be fresh. After drift, replan the affected scope; never replay an uncertain write. Check the exit code, top-level failure and original `result.services` for evidence, partial reads and exact changes. Early scope or validation failures can prevent a summary. Only the full matching plan's `approval_digest` can be reviewed for a separate authorized execution. Neither an empty list nor setup PASS proves Step 07 completion, runtime behavior or release eligibility.

On older binaries omit `--readiness`, use the existing plan and inspect each service's status, evidence, changes, freshness, next action and later checks directly. Use resume flags only when advertised; otherwise make a fresh scoped read.
