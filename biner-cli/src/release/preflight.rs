//! Submission observations only. Do not call the delivery engine: even the
//! local IPA inspector extracts files and reconciliation can persist intents.
use super::*;

#[derive(Default, Serialize)]
struct Fields {
    mode: &'static str,
    identity: Option<Identity>,
    archive_sha256: Option<String>,
    ipa_sha256: Option<String>,
    qa_verified: bool,
    receipt_verified: bool,
    target_verified: bool,
    version_id: Option<String>,
    release_mode: Option<ReleaseType>,
    apple_may_publish_after_approval: Option<bool>,
    upload_id: Option<String>,
    build_id: Option<String>,
    attached: bool,
    submission_id: Option<String>,
    version_item_staged: bool,
    review_item_ids: Vec<String>,
    event_id: Option<String>,
    event_membership: &'static str,
    event_item_id: Option<String>,
    readiness_blockers: Vec<String>,
    readiness_verified: bool,
}

// The bind output contains references, never privacy or release approval.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    schema_version: u8,
    identity: Identity,
    archive_sha256: String,
    tested_configuration: String,
    archive_configuration: String,
    source_lineage: String,
    simulator_tests: String,
    visual_qa: String,
    purchase_qa: Option<String>,
    cloudkit_qa: Option<String>,
}

fn mismatch() -> Failed {
    Failed::blocked(
        "qa_candidate_mismatch",
        "Use the original private bound-candidate.json and attest its exact archive, lineage and applicable Debug-to-Release references.",
    )
}

impl Binding {
    fn verify(&self, qa: &QaEvidence, lineage: &str) -> Outcome {
        let digest = self
            .visual_qa
            .strip_prefix("qa:")
            .and_then(|s| s.strip_suffix(":visual"))
            .filter(|s| sha256(s))
            .ok_or_else(mismatch)?;
        let exact = |reference: Option<&String>, check: Option<&Attestation>, kind: &str| match (
            reference, check,
        ) {
            (None, None) => true,
            (Some(id), Some(a)) => {
                a.status == QaStatus::Pass
                    && &a.evidence == id
                    && *id == format!("qa:{digest}:{kind}")
            }
            _ => false,
        };
        if self.schema_version != 1
            || self.identity != qa.identity
            || self.archive_sha256 != qa.archive_sha256
            || self.tested_configuration != "Debug-iphonesimulator"
            || self.archive_configuration != "Release-iphoneos"
            || !sha256(lineage)
            || self.source_lineage != format!("sha256:{lineage}")
            || self.source_lineage != qa.source_lineage
            || self.simulator_tests
                != format!("qa:{digest}:simulator:Debug-iphonesimulator-to-Release-iphoneos")
            || self.simulator_tests != qa.simulator_tests.evidence
            || self.visual_qa != qa.visual_qa.evidence
            || !exact(
                self.purchase_qa.as_ref(),
                qa.purchase_qa.as_ref(),
                "purchase",
            )
            || !exact(
                self.cloudkit_qa.as_ref(),
                qa.cloudkit_qa.as_ref(),
                "cloudkit",
            )
        {
            return Err(mismatch());
        }
        Ok(())
    }
}

pub(crate) fn preflight(
    common: Common,
    archive: PathBuf,
    qa_evidence: PathBuf,
    bound_candidate: PathBuf,
    event_id: Option<String>,
) -> u8 {
    Report::<Fields>::perform("release", &common, |report, d| {
        report.result.mode = "preflight";
        report.result.event_membership = if event_id.is_some() {
            "unverified"
        } else {
            "not_assessed"
        };
        report.text.push("Read-only submission checks, not authorization. No export, upload, staging or submission.".into());
        if event_id
            .as_deref()
            .is_some_and(|id| !release_asc::identifier(id))
        {
            return Err(Failed::new(
                "invalid_event_id",
                "Pass the approved ASC event ID, not a URL or reference name.",
            ));
        }
        report.result.event_id = event_id;
        let host = runtime::system_host()?;
        report.stage = "validating_artifact";
        let project = common.project.as_deref();
        let ctx = Context::resolve(&host, project, false, report, d)?;
        if ctx.selected.asc_disabled {
            return Err(Failed::blocked(
                "asc_disabled",
                "The selected app configuration disables App Store Connect.",
            ));
        }
        let (path, receipt) = archive::reopen(&ctx, &archive)?;
        report.result.identity = Some(receipt.identity.clone());
        report.result.archive_sha256 = Some(receipt.archive_sha256.clone());
        let qa = read_qa(&ctx, &qa_evidence, &receipt)?;
        let bound: Binding = private_input(&ctx, &bound_candidate, mismatch)?;
        bound.verify(
            &qa,
            &receipt.source_lineage.as_ref().ok_or_else(mismatch)?.sha256,
        )?;
        report.result.qa_verified = true;
        let config = crate::config::automation(project, &host)?;
        let app = ctx.selected.asc_app_id.as_deref().ok_or_else(|| {
            Failed::blocked(
                "asc_target_missing",
                "Pin the numeric ASC app ID before checking submission readiness.",
            )
        })?;
        if config.root != ctx.root
            || config.identity()? != receipt.identity
            || config.team() != Some(ctx.selected.team.as_str())
            || config.asc_id().as_deref() != Some(app)
        {
            return Err(Failed::blocked(
                "release_target_conflict",
                "Reconcile the configured app, team, version and build with the exact archive.",
            ));
        }
        let policy = &config.spec.release;
        if policy.mode.as_deref() != Some(qa.release_mode())
            || policy.earliest_release_date != qa.earliest_release_date
        {
            return Err(Failed::blocked(
                "release_mode_conflict",
                "Reconcile the configured release mode and schedule with approved QA evidence.",
            ));
        }
        report.stage = "validating_delivery_receipt";
        let attempt = path.parent().ok_or_else(integrity)?;
        let ipa = receipt.ipa.as_ref().ok_or_else(|| Failed::blocked("ipa_evidence_missing", "The original exported IPA and upload receipt are required. Preflight never exports or uploads."))?;
        if !receipt.matches_upload(&receipt.identity, app) || !sha256(&ipa.sha256) {
            return Err(integrity());
        }
        let file = attempt.join(&ipa.relative_path);
        operation::owned_path(attempt, &file, false)?;
        if archive_fs::digest_file(&file, d)? != ipa.sha256 {
            return Err(integrity());
        }
        report.result.ipa_sha256 = Some(ipa.sha256.clone());
        let base = attempt.parent().ok_or_else(integrity)?;
        let name = key(&[
            app,
            &receipt.identity.version,
            &receipt.identity.build_number,
            &receipt.archive_sha256,
            &ipa.sha256,
        ]);
        let store = base.join("reconcile");
        let missing = || {
            Failed::blocked(
                "upload_receipt_missing",
                "Keep the original private release journal. Do not infer delivery or repeat an upload from a build number.",
            )
        };
        build::checked_directory(&store, 0o077).map_err(|_| missing())?;
        let journal = store.join(format!("{name}.json"));
        let state: State = operation::read_receipt(&journal).map_err(|_| missing())?;
        validate_state(&state)?;
        if state.app != app || state.identity != receipt.identity || state.digest != ipa.sha256 {
            return Err(integrity());
        }
        if state.upload_id.is_none()
            || state.submission_started.is_some()
            || state.publication_started.is_some()
            || (state.draft_started.is_some() && state.draft_id.is_none())
        {
            return Err(uncertain());
        }
        report.result.receipt_verified = true;
        report.artifact("release_receipt", &journal);
        report.stage = "checking_target";
        let mut asc = Asc(Cli::verify(&ctx)?);
        asc.bind_app(&state.identity, Some(app), &ctx.selected.team, d)?;
        observe(&mut asc, &state, &qa, &file, report, d)?;
        report.stage = "PREFLIGHT_READY";
        report.text.push(format!(
            "Launch event membership: {}. Check all other workflow gates independently.",
            report.result.event_membership
        ));
        Ok(())
    })
}

fn observe<T: Transport>(
    asc: &mut Asc<T>,
    state: &State,
    qa: &QaEvidence,
    ipa: &Path,
    report: &mut Report<Fields>,
    d: Deadline,
) -> Outcome {
    let app = &state.app;
    let identity = &state.identity;
    let version = asc.version(app, identity, d)?;
    let out = &mut report.result;
    if version.id != state.version {
        return Err(integrity());
    }
    out.target_verified = true;
    out.version_id = Some(version.id.clone());
    out.release_mode = Some(version.release);
    out.apple_may_publish_after_approval = Some(version.release != ReleaseType::Manual);
    if version.release != qa.approved_release_mode
        || version.earliest_release_date != qa.earliest_release_date
    {
        return Err(Failed::blocked(
            "release_mode_conflict",
            "The ASC mode or schedule differs from the approved release policy.",
        ));
    }
    if version.state != VersionState::Editable {
        report.stage = observed_stage(version.state).unwrap_or("version_ineligible");
        return Err(ineligible());
    }
    report.stage = "checking_upload";
    let id = state.upload_id.as_deref().ok_or_else(uncertain)?;
    if asc.uploads(app, identity, d)?.as_deref() != Some(id) {
        return Err(ambiguous());
    }
    let upload = asc.upload_state(id, identity, d)?;
    out.upload_id = Some(upload.id);
    let build = asc.builds(app, identity, d)?;
    if upload.state == BuildState::Invalid
        || build
            .as_ref()
            .is_some_and(|b| b.state == BuildState::Invalid)
    {
        return Err(Failed::blocked(
            "asc_build_invalid",
            "ASC rejected the upload or the exact build is invalid or expired.",
        ));
    }
    let ids = [
        state.build_id.as_deref(),
        upload.build_id.as_deref(),
        build.as_ref().map(|b| b.id.as_str()),
    ];
    if let Some(first) = ids.into_iter().flatten().next() {
        if ids.into_iter().flatten().any(|other| other != first) {
            return Err(ambiguous());
        }
        if version
            .attached
            .as_deref()
            .is_some_and(|attached| attached != first)
        {
            return Err(attach_conflict());
        }
    }
    if upload.state != BuildState::Ready
        || upload.build_id.is_none()
        || build.as_ref().is_none_or(|b| b.state != BuildState::Ready)
    {
        report.stage = "PENDING_EXTERNAL";
        return Err(Failed::blocked(
            "asc_processing",
            "The exact upload has no verified eligible build yet. Recheck the original delivery; do not re-upload.",
        ));
    }
    out.build_id = upload.build_id;
    if version.attached.is_none() {
        if state.attachment_started.is_some() {
            return Err(uncertain());
        }
        report.stage = "attachment_pending";
        return Err(Failed::blocked(
            "asc_attachment_pending",
            "Reconcile the original authorized attach-only delivery before submission.",
        ));
    }
    out.attached = true;
    report.stage = "checking_review_items";
    let drafts = asc.drafts(app, d)?;
    let (items, event_item) = match drafts.as_slice() {
        [] if state.draft_id.is_none() => (Vec::new(), None),
        [draft]
            if state.draft_id.as_ref().is_none_or(|id| id == &draft.id)
                && draft.version.as_ref().is_none_or(|id| id == &version.id) =>
        {
            out.submission_id = Some(draft.id.clone());
            asc.preflight_items(&draft.id, out.event_id.as_deref(), d)?
        }
        _ => return Err(review_conflict()),
    };
    out.review_item_ids = items.iter().map(|i| i.id.clone()).collect();
    out.version_item_staged =
        approved_items(&items, &version.id, &qa.approved_existing_review_item_ids)?;
    if !out.version_item_staged && state.item_started.is_some() {
        return Err(uncertain());
    }
    if out.event_id.is_some() {
        if !out.version_item_staged || event_item.is_none() {
            return Err(Failed::blocked(
                "asc_event_membership_unverified",
                "Verify the exact event and version as ready items in the same draft in App Store Connect. An event draft alone is insufficient.",
            ));
        }
        out.event_item_id = event_item;
        out.event_membership = "verified";
    }
    if !out.version_item_staged && !items.is_empty() {
        return Err(review_conflict());
    }
    report.stage = "checking_readiness";
    out.readiness_blockers =
        asc.readiness(app, &version, identity, ipa, Readiness::Submit(&items), d)?;
    if !out.readiness_blockers.is_empty() {
        return Err(Failed::blocked(
            "asc_readiness_blocked",
            "Resolve the listed ASC submission checks without changing the tested build.",
        ));
    }
    out.readiness_verified = true;
    Ok(())
}

#[cfg(test)]
mod tests;
