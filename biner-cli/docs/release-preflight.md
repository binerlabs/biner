# Read-only release preflight

Use this optional check after Step 12 delivery and before Step 14 submission, with Biner 0.21.0 or later advertising the flags. Include the Step 13 launch event when applicable:

```sh
biner release --project "$APP" --preflight --auth --archive "$ARCHIVE" \
  --qa-evidence "$ATTESTATION" --bound-candidate "$BOUND" --event-id "$EVENT_ID" --json

# Update without a launch event in scope
biner release --project "$APP" --preflight --auth --archive "$ARCHIVE" \
  --qa-evidence "$ATTESTATION" --bound-candidate "$BOUND" --json
```

This is not a submission approval, a delivery attempt or a replacement for the workflow's final checks. Never combine with execution, submission or publication. Use the original project and private Biner cache, a trusted Xcode, the project's owner-only `.asc/config.json` and ASC CLI 7.16.0. Pin the numeric app ID and team, and declare the exact `[release]` version, build number, mode and applicable schedule in `biner.automation.toml`.

- `--archive`: the exact Biner `.xcarchive`. Keep the archive receipt, exported IPA and reconciliation journal in place. Preflight reopens the signed archive, hashes the IPA against the receipt and checks the matching journal. It does not unpack or re-sign the IPA, export, create a lock, write receipts, poll, upload, attach, stage items, submit or publish. Normal execution still performs its own checks.
- `--bound-candidate`: unedited schema 1 `bound-candidate.json` from QA binding. `identity`, `archive_sha256`, `source_lineage`, the Debug simulator and Release device configuration labels, and the shared candidate fingerprint in the references must agree. This checks the binding, not the underlying tests or a fresh checkout.
- `--qa-evidence`: the separate [release attestation](../README.md) (schema 1). Both JSON files must be canonical owner-only regular files, at most 64 KiB each. Use the bound `source_lineage`, `simulator_tests`, `visual_qa` and applicable `purchase_qa`/`cloudkit_qa` references exactly, with each check represented as `{"status":"PASS","evidence":"<exact reference>"}` only when justified. Include independent `privacy_and_review_requirements`, `approved_release_mode` and scheduled `earliest_release_date` if applicable. `approved_existing_review_item_ids` lists all separately authorized non-version **item IDs**, not product or event IDs.
- `--event-id`: approved ASC **event ID**. Verification requires that exact event and version as ready items in one unambiguous iOS review draft; the event's item ID must be approved. Without it `result.event_membership` is `not_assessed`, never an exception or proof. `verified` concerns membership only, not event dates, artwork, deep links, eligibility or publication.

`PASS` / `PREFLIGHT_READY` (exit 0) covers only the requested checks: exact editable target and release policy, unique upload, processed non-expired build and attachment, review scope and strict submission validation. With no additional items a version may still need staging (`version_item_staged: false`). Verify applicable IAP and subscription group membership, compliance, creative, website and other workflow requirements independently. A preflight is a snapshot; avoid concurrent edits.

`BLOCKED` (3) or `FAIL` (1) is not ready. Inspect `stage`, `failure.code` and `result.readiness_blockers`. For `PENDING_EXTERNAL` or `attachment_pending`, reconcile the original authorized attach-only attempt; never upload a replacement. Resolve conflicts or uncertain writes by inspecting the exact resources first. On older binaries use the local release plan and authenticated status plus scoped ASC reads and strict validation. If the adapter cannot prove review relationships, check actual same-draft membership in App Store Connect. Retain the original approvals, evidence and release gates in every route.
