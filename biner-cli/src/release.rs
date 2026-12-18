use crate::{
    archive::{self, Context, Identity, Receipt},
    archive_fs, build,
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    release_asc::{
        self, Asc, BuildState, Cli, Readiness, ReleaseType, ReviewItem, Transport, Version,
        VersionState,
    },
    runtime,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    thread,
    time::Duration,
};

mod preflight;
pub(crate) use preflight::preflight;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    Plan,
    Attach,
    Submit,
    Publish,
}

impl Mode {
    pub fn from_flags(execute: bool, submit: bool, publish: bool) -> Self {
        if publish {
            Self::Publish
        } else if submit {
            Self::Submit
        } else if execute {
            Self::Attach
        } else {
            Self::Plan
        }
    }
}

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    mode: Mode,
    identity: Option<Identity>,
    archive_sha256: Option<String>,
    pub ipa_sha256: Option<String>,
    qa_verified: bool,
    remote_verified: bool,
    release_mode: Option<ReleaseType>,
    apple_may_publish_after_approval: Option<bool>,
    will_export_if_needed: bool,
    actions: &'static [&'static str],
    readiness_blockers: Vec<String>,
    pub upload_id: Option<String>,
    pub build_id: Option<String>,
    pub submission_id: Option<String>,
    pub discarded_upload_reservation: Option<String>,
    #[serde(skip)]
    pub receipt: Option<PathBuf>,
}

/// Upper bound for waiting on Apple processing inside one invocation; `--timeout` still applies.
const PROCESSING_WAIT: Duration = Duration::from_secs(20 * 60);

// Ship authorizes one version, never an extra review item or a replacement
// upload. Standalone release continues to use its own explicit evidence scope.
pub(crate) struct ShipEvidence<'a> {
    pub bound: &'a crate::qa::Bound,
    pub approval: ShipApproval<'a>,
}

pub(crate) struct ShipApproval<'a> {
    pub app: &'a str,
    pub team: &'a str,
    pub version_id: &'a str,
    pub release_mode: &'a str,
    pub date: Option<&'a str>,
    pub archive_sha256: &'a str,
    pub ipa_sha256: Option<&'a str>,
    pub upload_id: Option<&'a str>,
    pub build_id: Option<&'a str>,
    pub review_id: Option<&'a str>,
    pub receipt: Option<&'a Path>,
    pub attached: bool,
    pub observe_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QaEvidence {
    schema_version: u8,
    identity: Identity,
    archive_sha256: String,
    source_lineage: String,
    simulator_tests: Attestation,
    visual_qa: Attestation,
    privacy_and_review_requirements: Attestation,
    purchase_qa: Option<Attestation>,
    cloudkit_qa: Option<Attestation>,
    approved_release_mode: ReleaseType,
    earliest_release_date: Option<String>,
    #[serde(default)]
    approved_existing_review_item_ids: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attestation {
    status: QaStatus,
    evidence: String,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
enum QaStatus {
    Pass,
    Fail,
    #[serde(rename = "NOT_TESTED")]
    NotTested,
}

impl QaEvidence {
    fn verify(&self, identity: &Identity, digest: &str, purchase: bool, cloudkit: bool) -> Outcome {
        let useful =
            |e: &str| !e.trim().is_empty() && e.len() <= 256 && !e.chars().any(char::is_control);
        if self.schema_version != 1 || &self.identity != identity || self.archive_sha256 != digest {
            return Err(Failed::blocked(
                "qa_lineage_mismatch",
                "QA evidence must bind the exact archived bundle, version, build and archive SHA-256.",
            ));
        }
        let passed =
            |check: &Attestation| check.status == QaStatus::Pass && useful(&check.evidence);
        if !useful(&self.source_lineage)
            || !passed(&self.simulator_tests)
            || !passed(&self.visual_qa)
            || !passed(&self.privacy_and_review_requirements)
            || (purchase && !self.purchase_qa.as_ref().is_some_and(passed))
            || (cloudkit && !self.cloudkit_qa.as_ref().is_some_and(passed))
            || self.approved_existing_review_item_ids.len() > 20
            || self
                .approved_existing_review_item_ids
                .iter()
                .any(|id| !release_asc::identifier(id))
        {
            return Err(Failed::blocked(
                "qa_evidence_incomplete",
                "Record approved source lineage, simulator and visual QA, app-specific assertions when configured, and required privacy/review evidence.",
            ));
        }
        Ok(())
    }
}

pub(crate) fn run(common: Common, archive_path: &Path, mode: Mode, evidence: Option<&Path>) -> u8 {
    Report::<ResultFields>::perform("release", &common, |report, d| {
        let host = runtime::system_host()?;
        execute(
            &host,
            common.project.as_deref(),
            archive_path,
            mode,
            evidence.map(|path| (path, None)),
            report,
            d,
        )
    })
}

pub(crate) fn execute(
    host: &build::BuildHost,
    project: Option<&Path>,
    archive_path: &Path,
    mode: Mode,
    evidence: Option<(&Path, Option<ShipEvidence<'_>>)>,
    report: &mut Report<ResultFields>,
    d: Deadline,
) -> Outcome {
    report.result.mode = mode;
    report.result.actions = match mode {
        Mode::Plan => &[
            "validate exact local artifact",
            "no remote requests or writes",
            "execution may export locally before upload",
            "existing automatic or scheduled modes may publish after approval",
        ],
        Mode::Attach => &[
            "validate and reconcile",
            "upload exact IPA if needed",
            "attach exact build without submitting",
        ],
        Mode::Submit => &[
            "validate and reconcile",
            "upload and attach if needed",
            "submit exact eligible version for review",
            "existing automatic or scheduled modes may publish after approval",
        ],
        Mode::Publish => &[
            "reconcile exact approved manual version and attached build",
            "request publication only",
        ],
    };
    let ctx = Context::resolve(host, project, false, report, d)?;
    report.stage = "validating_artifact";
    let (path, mut receipt) = archive::reopen(&ctx, archive_path)?;
    let attempt = path.parent().unwrap();
    report.artifact("xcarchive", &path);
    report.result.identity = Some(receipt.identity.clone());
    report.result.archive_sha256 = Some(receipt.archive_sha256.clone());
    report.result.will_export_if_needed = receipt.ipa.is_none() && mode != Mode::Publish;
    if mode == Mode::Plan {
        if receipt.ipa.is_some() {
            ready_ipa(&ctx, attempt, &receipt, report)?;
        }
        if let Some((path, _)) = evidence {
            read_qa(&ctx, path, &receipt)?;
            report.result.qa_verified = true;
        }
        report.stage = "PLANNED";
        report
            .text
            .push("Local plan only. No ASC requests or writes.".into());
        return Ok(());
    }
    if ctx.selected.asc_disabled {
        return Err(Failed::blocked(
            "asc_disabled",
            "The selected app configuration disables App Store Connect.",
        ));
    }
    let (path_to_qa, ship) = evidence.ok_or_else(|| {
        Failed::blocked(
            "qa_evidence_missing",
            "Pass --qa-evidence with approved evidence for this exact archive.",
        )
    })?;
    let qa = read_qa(&ctx, path_to_qa, &receipt)?;
    if let Some(ShipEvidence { bound, approval }) = &ship {
        qa.matches_candidate(bound)?;
        let project = crate::config::automation(project, host)?;
        if ctx.selected.team != approval.team
            || ctx.selected.asc_app_id.as_deref() != Some(approval.app)
            || project.spec.release.mode.as_deref() != Some(approval.release_mode)
            || project.spec.release.earliest_release_date.as_deref() != approval.date
            || project.identity()? != receipt.identity
            || receipt.archive_sha256 != approval.archive_sha256
            || approval
                .ipa_sha256
                .is_some_and(|hash| receipt.ipa.as_ref().is_none_or(|ipa| ipa.sha256 != hash))
        {
            return Err(crate::plan::stale());
        }
    }
    report.result.qa_verified = true;
    let mut asc = Asc(Cli::verify(&ctx)?);
    let exact = &receipt.identity;
    let store = attempt.parent().unwrap().join("reconcile");
    build::directory(&store, 0o077)?;
    let version_key = key(&[&ctx.selected.team, &exact.bundle_id, &exact.version]);
    let _lock = build::exclusive_lock(&store.join(format!("{version_key}.lock")))?;
    report.stage = "reconciling";
    let app = asc.bind_app(
        exact,
        ctx.selected.asc_app_id.as_deref(),
        &ctx.selected.team,
        d,
    )?;
    let initial = asc.version(&app, exact, d)?;
    if let Some(ship) = &ship {
        ship.approval.verify(&qa, &app, &initial.id, mode)?;
    }
    version_policy(&initial, &qa, report)?;
    if mode != Mode::Publish && initial.state == VersionState::Ineligible {
        return Err(ineligible());
    }
    if mode == Mode::Publish
        && !matches!(
            initial.state,
            VersionState::Approved | VersionState::Distributing | VersionState::Released
        )
    {
        return Err(Failed::blocked(
            "not_approved",
            "The exact version is not approved for manual release. Wait for Apple review; do not upload or submit again.",
        ));
    }
    // A second invocation may have exported this archive before this version lock was acquired.
    if receipt.ipa.is_none() {
        let fresh: Receipt = operation::read_receipt(&attempt.join(archive::RECEIPT))?;
        if fresh.archive_sha256 != receipt.archive_sha256 || fresh.identity != receipt.identity {
            return Err(integrity());
        }
        receipt.ipa = fresh.ipa;
    }
    let ipa = if receipt.ipa.is_some() {
        ready_ipa(&ctx, attempt, &receipt, report)?
    } else if mode == Mode::Publish
        || initial.state != VersionState::Editable
        || initial.attached.is_some()
    {
        return Err(Failed::blocked(
            "ipa_evidence_missing",
            "An existing App Store build requires the original exported Biner IPA and its provenance; no replacement IPA will be exported for it.",
        ));
    } else {
        report.stage = "exporting";
        let ipa = archive::export_ipa(&ctx, attempt, &path, &mut receipt, report)?;
        report.result.ipa_sha256 = Some(ipa.sha256);
        attempt.join(ipa.relative_path)
    };
    let digest = report.result.ipa_sha256.clone().ok_or_else(integrity)?;
    let journal_key = key(&[
        &app,
        &receipt.identity.version,
        &receipt.identity.build_number,
        &receipt.archive_sha256,
        &digest,
    ]);
    let journal_path = store.join(format!("{journal_key}.json"));
    let journal = Journal::open(journal_path, &app, &initial.id, &receipt.identity, &digest)?;
    let mut engine = Engine {
        asc: &mut asc,
        app: &app,
        identity: &receipt.identity,
        ipa: &ipa,
        qa: &qa,
        journal,
        expected_version: initial.id,
        deadline: d,
        poll_interval: Duration::from_secs(10),
        processing_wait: PROCESSING_WAIT,
    };
    let outcome = engine.deliver(mode, ship.as_ref().map(|s| &s.approval), report);
    if let Some(mode) = report.result.release_mode {
        report.text.push(format!("Existing release mode: {mode:?}"));
    }
    if report.result.apple_may_publish_after_approval == Some(true) {
        report.text.push(
            "Apple may publish this version under its existing release mode after approval.".into(),
        );
    }
    outcome
}

impl ShipApproval<'_> {
    fn verify(&self, qa: &QaEvidence, app: &str, version: &str, mode: Mode) -> Outcome {
        let policy = qa.release_mode();
        if !qa.approved_existing_review_item_ids.is_empty() {
            return Err(review_conflict());
        }
        if self.app != app
            || self.version_id != version
            || self.release_mode != policy
            || self.date != qa.earliest_release_date.as_deref()
            || self.archive_sha256 != qa.archive_sha256
            || !matches!(mode, Mode::Attach | Mode::Submit)
            || (self.observe_only && !self.attached)
            || (mode == Mode::Submit && (!self.attached || self.observe_only))
        {
            return Err(crate::plan::stale());
        }
        Ok(())
    }

    fn check_journal(&self, journal: &Journal) -> Outcome {
        let state = &journal.state;
        if self.ipa_sha256.is_some_and(|hash| hash != state.digest)
            || self
                .receipt
                .is_some_and(|path| path != journal.path || state.upload_started.is_none())
            || self
                .upload_id
                .is_some_and(|id| Some(id) != state.upload_id.as_deref())
            || self
                .build_id
                .is_some_and(|id| Some(id) != state.build_id.as_deref())
            || self
                .review_id
                .is_some_and(|id| Some(id) != state.draft_id.as_deref())
            || (self.attached && (self.upload_id.is_none() || self.build_id.is_none()))
        {
            return Err(uncertain());
        }
        Ok(())
    }
}

impl QaEvidence {
    fn release_mode(&self) -> &'static str {
        match self.approved_release_mode {
            ReleaseType::Manual => "manual",
            ReleaseType::Automatic => "automatic",
            ReleaseType::Scheduled => "scheduled",
        }
    }

    fn matches_candidate(&self, bound: &crate::qa::Bound) -> Outcome {
        let exact = |attestation: Option<&Attestation>, reference: Option<&String>| {
            reference.is_none_or(|id| {
                attestation.is_some_and(|a| a.status == QaStatus::Pass && &a.evidence == id)
            })
        };
        if self.source_lineage != bound.source_lineage
            || self.simulator_tests.evidence != bound.simulator_tests
            || self.visual_qa.evidence != bound.visual_qa
            || !exact(self.purchase_qa.as_ref(), bound.purchase_qa.as_ref())
            || !exact(self.cloudkit_qa.as_ref(), bound.cloudkit_qa.as_ref())
        {
            return Err(Failed::blocked(
                "qa_candidate_mismatch",
                "Attest the exact bound candidate references and source lineage, including the Debug to Release configuration change.",
            ));
        }
        Ok(())
    }
}

fn private_input<T: serde::de::DeserializeOwned>(
    ctx: &Context<'_>,
    evidence: &Path,
    bad: impl Fn() -> Failed,
) -> Outcome<T> {
    let path: PathBuf = ctx.host.cwd.join(evidence).components().collect();
    if evidence.components().any(|c| c == Component::ParentDir)
        || path.canonicalize().ok().as_deref() != Some(&path)
    {
        return Err(bad());
    }
    operation::read_receipt(&path).map_err(|_| bad())
}

fn read_qa(ctx: &Context<'_>, evidence: &Path, archive: &Receipt) -> Outcome<QaEvidence> {
    let qa: QaEvidence = private_input(ctx, evidence, || {
        Failed::blocked(
            "qa_evidence_unavailable",
            "Use a bounded, owner-only JSON QA evidence file at a canonical path without symlinks.",
        )
    })?;
    qa.verify(
        &archive.identity,
        &archive.archive_sha256,
        ctx.selected.purchase_qa,
        ctx.selected.cloudkit_qa,
    )?;
    Ok(qa)
}

fn ready_ipa(
    ctx: &Context<'_>,
    attempt: &Path,
    receipt: &Receipt,
    report: &mut Report<ResultFields>,
) -> Outcome<PathBuf> {
    let ipa = receipt.ipa.as_ref().ok_or_else(integrity)?;
    if !ipa
        .relative_path
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
        || ipa.relative_path.extension().is_none_or(|ext| ext != "ipa")
    {
        return Err(integrity());
    }
    let path = attempt.join(&ipa.relative_path);
    if archive::verify_ipa(ctx, attempt, &path, &receipt.identity)? != ipa.sha256 {
        return Err(integrity());
    }
    report.result.ipa_sha256 = Some(ipa.sha256.clone());
    report.artifact("app_store_ipa", &path);
    Ok(path)
}

pub(crate) fn version_lock(
    host: &build::BuildHost,
    root: &Path,
    app: &str,
    version: &str,
) -> Outcome<build::Lock> {
    let project = crate::config::automation(Some(root), host)?;
    if project.asc_id().is_some_and(|id| id != app) {
        return Err(crate::plan::stale());
    }
    let team = project.team().ok_or_else(crate::plan::stale)?;
    let bundle = project
        .app
        .bundle_id
        .as_deref()
        .ok_or_else(crate::plan::stale)?;
    let base = build::private_cache(&host.home, root)?.join(archive::RELEASE_CACHE);
    build::directory(&base, 0o077)?;
    let store = base.join("reconcile");
    build::directory(&store, 0o077)?;
    let version_key = key(&[team, bundle, version]);
    Ok(build::exclusive_lock(
        &store.join(format!("{version_key}.lock")),
    )?)
}

pub(crate) fn key(parts: &[&str]) -> String {
    let mut sha = Sha256::new();
    for value in parts {
        sha.update(value.as_bytes());
        sha.update([0]);
    }
    archive_fs::hex(&sha.finalize())
}

fn integrity() -> Failed {
    Failed::blocked(
        "artifact_integrity",
        "The exact archive, IPA or receipt could not be linked to verified release evidence. Use the original artifact and receipt.",
    )
}

fn ineligible() -> Failed {
    Failed::blocked(
        "asc_version_ineligible",
        "The exact version is not editable or at a supported completed review state. Inspect the existing App Store version.",
    )
}

fn ambiguous() -> Failed {
    Failed::blocked(
        "upload_provenance_ambiguous",
        "ASC has a matching version/build or a prior upload intent, but Biner cannot link it to this exact IPA. Reconcile in ASC; Biner will not re-upload or attach an ambiguous build.",
    )
}

fn uncertain() -> Failed {
    Failed::blocked(
        "asc_mutation_unconfirmed",
        "A prior write may have reached ASC but fresh reads have not confirmed the outcome. Reconcile the exact resources before resuming; Biner will not replay it.",
    )
}

fn version_policy(
    version: &Version,
    qa: &QaEvidence,
    report: &mut Report<ResultFields>,
) -> Outcome {
    report.result.remote_verified = true;
    report.result.release_mode = Some(version.release);
    report.result.apple_may_publish_after_approval = Some(version.release != ReleaseType::Manual);
    if version.release != qa.approved_release_mode
        || (version.release == ReleaseType::Scheduled
            && (version.earliest_release_date.is_none()
                || version.earliest_release_date != qa.earliest_release_date))
    {
        return Err(Failed::blocked(
            "release_mode_conflict",
            "ASC release mode or schedule differs from approved QA evidence. Biner will not change it.",
        ));
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    schema_version: u8,
    app: String,
    version: String,
    identity: Identity,
    digest: String,
    upload_started: Option<u64>,
    upload_id: Option<String>,
    build_id: Option<String>,
    attachment_started: Option<u64>,
    draft_started: Option<u64>,
    draft_id: Option<String>,
    item_started: Option<u64>,
    submission_started: Option<u64>,
    publication_started: Option<u64>,
}

pub(crate) struct IndexedUpload {
    pub app: String,
    pub identity: Identity,
    pub digest: String,
    pub unresolved: bool,
    upload_unresolved: bool,
}

impl IndexedUpload {
    pub(crate) fn matches_key(&self, filename: &str, archive_sha256: &str) -> bool {
        filename.strip_suffix(".json").is_some_and(|name| {
            name == key(&[
                &self.app,
                &self.identity.version,
                &self.identity.build_number,
                archive_sha256,
                &self.digest,
            ])
        })
    }
}

fn evidence_unverified() -> Failed {
    Failed::blocked(
        "version_release_evidence_unverified",
        "The private release index contains unsafe or unverified records. Inspect the original archive and upload journal before changing local versions.",
    )
}

fn sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn indexed_upload(bytes: &[u8]) -> Outcome<IndexedUpload> {
    let state: State = serde_json::from_slice(bytes).map_err(|_| evidence_unverified())?;
    validate_state(&state)?;
    let upload_unresolved = state.build_id.is_none();
    Ok(IndexedUpload {
        app: state.app,
        identity: state.identity,
        digest: state.digest,
        unresolved: upload_unresolved || state.draft_started.is_some() && state.draft_id.is_none(),
        upload_unresolved,
    })
}

fn validate_state(state: &State) -> Outcome {
    let number = |s: &str| archive::valid_number(s) && crate::config::version(s).is_some();
    if state.schema_version != 1
        || !release_asc::identifier(&state.app)
        || !state.app.bytes().all(|b| b.is_ascii_digit())
        || !release_asc::identifier(&state.version)
        || !release_asc::identifier(&state.identity.bundle_id)
        || !number(&state.identity.version)
        || !number(&state.identity.build_number)
        || !sha256(&state.digest)
        || state.upload_started.is_none()
        || [
            state.upload_started,
            state.attachment_started,
            state.draft_started,
            state.item_started,
            state.submission_started,
            state.publication_started,
        ]
        .contains(&Some(0))
        || [&state.upload_id, &state.build_id, &state.draft_id]
            .into_iter()
            .flatten()
            .any(|id| !release_asc::identifier(id))
        || state.build_id.is_some() && state.upload_id.is_none()
        || state.draft_id.is_none()
            && (state.item_started.is_some() || state.submission_started.is_some())
        || state.build_id.is_none()
            && (state.attachment_started.is_some()
                || state.draft_started.is_some()
                || state.draft_id.is_some()
                || state.item_started.is_some()
                || state.submission_started.is_some()
                || state.publication_started.is_some())
    {
        return Err(evidence_unverified());
    }
    Ok(())
}

#[derive(PartialEq, Eq, Serialize)]
pub(crate) struct LocalVersionEvidence {
    index_sha256: String,
}

impl LocalVersionEvidence {
    fn from_entries(entries: &BTreeMap<String, String>) -> Outcome<Self> {
        Ok(Self {
            index_sha256: crate::plan::digest(entries)?,
        })
    }
}

fn evidence_dir(path: &Path, device: u64) -> Outcome<Option<fs::Metadata>> {
    match build::checked_directory(path, 0o077) {
        Ok(m) if m.dev() == device => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(evidence_unverified()),
    }
}

fn evidence_stamp(m: &fs::Metadata) -> (u64, u64, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}

/// Observe only private, local receipts. Absence of local evidence never
/// proves the requested build is unused on the server.
pub(crate) fn local_version_evidence(
    host: &build::BuildHost,
    root: &Path,
    asc: Option<&str>,
    identity: &Identity,
    d: Deadline,
) -> Outcome<LocalVersionEvidence> {
    let unverified = evidence_unverified;
    let Some(cache) = build::existing_cache(&host.home, root).map_err(|_| unverified())? else {
        return LocalVersionEvidence::from_entries(&BTreeMap::new());
    };
    let device = cache.symlink_metadata().map_err(|_| unverified())?.dev();
    let base = cache.join(archive::RELEASE_CACHE);
    let store = base.join("reconcile");
    let Some(base_meta) = evidence_dir(&base, device)? else {
        return LocalVersionEvidence::from_entries(&BTreeMap::new());
    };
    let Some(store_meta) = evidence_dir(&store, device)? else {
        return LocalVersionEvidence::from_entries(&BTreeMap::new());
    };
    let version = crate::config::version(&identity.version);
    let build = crate::config::version(&identity.build_number);
    let mut entries = BTreeMap::new();
    let mut hashes = BTreeMap::new();
    for (i, item) in fs::read_dir(&store).map_err(|_| unverified())?.enumerate() {
        d.left()?;
        if i == 10_000 {
            return Err(unverified());
        }
        let item = item.map_err(|_| unverified())?;
        let filename = item.file_name().into_string().map_err(|_| unverified())?;
        let Some((stem, extension)) = filename.rsplit_once('.') else {
            // A concurrent atomic journal replacement may have a temporary
            // unindexed file. Do not base approval on that incomplete store.
            return Err(unverified());
        };
        if !sha256(stem) || !matches!(extension, "json" | "lock") {
            return Err(unverified());
        }
        let m = operation::owned_path(&store, &item.path(), false).map_err(|_| unverified())?;
        if m.dev() != device || m.mode() & 0o077 != 0 {
            return Err(unverified());
        }
        if extension == "lock" {
            continue;
        }
        let bytes = build::read_label(&item.path(), 64 * 1024).map_err(|_| unverified())?;
        if evidence_stamp(&m)
            != evidence_stamp(&item.path().symlink_metadata().map_err(|_| unverified())?)
        {
            return Err(unverified());
        }
        let upload = indexed_upload(&bytes)?;
        hashes.insert(format!("reconcile/{filename}"), crate::plan::hash(&bytes));
        entries.insert(filename, (m, upload));
    }
    if evidence_dir(&store, device)?
        .is_none_or(|m| evidence_stamp(&m) != evidence_stamp(&store_meta))
    {
        return Err(unverified());
    }
    if entries.is_empty() {
        return LocalVersionEvidence::from_entries(&BTreeMap::new());
    }

    // Reconstruct all keys from private archive receipts. Filtering unverified
    // journal identities could hide a matching upload whose journal was edited.
    let wanted: BTreeSet<_> = entries
        .values()
        .map(|(_, upload)| upload.digest.as_str())
        .collect();
    let mut receipts = BTreeMap::<String, Vec<_>>::new();
    for (i, item) in fs::read_dir(&base).map_err(|_| unverified())?.enumerate() {
        d.left()?;
        if i == 10_000 {
            return Err(unverified());
        }
        let item = item.map_err(|_| unverified())?;
        if !item.file_name().as_encoded_bytes().starts_with(b"attempt-") {
            continue;
        }
        let attempt = item.path();
        evidence_dir(&attempt, device)?.ok_or_else(unverified)?;
        let path = attempt.join(archive::RECEIPT);
        let m = match operation::owned_path(&attempt, &path, false) {
            Ok(m) if m.dev() == device && m.mode() & 0o077 == 0 => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => return Err(unverified()),
        };
        let bytes = build::read_label(&path, 64 * 1024).map_err(|_| unverified())?;
        let receipt: Receipt = serde_json::from_slice(&bytes).map_err(|_| unverified())?;
        if evidence_stamp(&m) != evidence_stamp(&path.symlink_metadata().map_err(|_| unverified())?)
        {
            return Err(unverified());
        }
        let Some(ipa) = &receipt.ipa else {
            continue;
        };
        if wanted.contains(ipa.sha256.as_str()) {
            receipts.entry(ipa.sha256.clone()).or_default().push((
                receipt,
                path,
                m,
                crate::plan::hash(&bytes),
            ));
        }
    }
    let mut reused = false;
    let mut unresolved = false;
    let mut comparisons = 0;
    for (filename, (journal_meta, upload)) in &entries {
        d.left()?;
        let mut binding = None;
        for (receipt, path, meta, hash) in receipts.get(&upload.digest).into_iter().flatten() {
            comparisons += 1;
            if comparisons > 10_000 {
                return Err(unverified());
            }
            if !upload.matches_key(filename, &receipt.archive_sha256) {
                continue;
            }
            if !sha256(&receipt.archive_sha256)
                || !receipt.matches_upload(&upload.identity, &upload.app)
                || binding.is_some_and(|old| old != &receipt.binding)
                || evidence_stamp(meta)
                    != evidence_stamp(&path.symlink_metadata().map_err(|_| unverified())?)
            {
                return Err(unverified());
            }
            binding = Some(&receipt.binding);
            let name = path
                .strip_prefix(&base)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(unverified)?;
            hashes.insert(name.to_owned(), hash.clone());
        }
        if binding.is_none()
            || evidence_stamp(journal_meta)
                != evidence_stamp(
                    &store
                        .join(filename)
                        .symlink_metadata()
                        .map_err(|_| unverified())?,
                )
        {
            return Err(unverified());
        }
        let same_bundle = upload
            .identity
            .bundle_id
            .eq_ignore_ascii_case(&identity.bundle_id);
        let same_exact_pair = crate::config::version(&upload.identity.version) == version
            && crate::config::version(&upload.identity.build_number) == build;
        if asc.is_some_and(|id| id == upload.app) && upload.identity.bundle_id != identity.bundle_id
            || same_bundle
                && same_exact_pair
                && (upload.identity.bundle_id != identity.bundle_id
                    || asc.is_some_and(|id| id != upload.app))
        {
            return Err(unverified());
        }
        if same_bundle && same_exact_pair {
            reused = true;
            unresolved |= upload.upload_unresolved;
        }
    }
    if evidence_dir(&base, device)?.is_none_or(|m| evidence_stamp(&m) != evidence_stamp(&base_meta))
        || evidence_dir(&store, device)?
            .is_none_or(|m| evidence_stamp(&m) != evidence_stamp(&store_meta))
    {
        return Err(unverified());
    }
    if !reused {
        return LocalVersionEvidence::from_entries(&hashes);
    }
    Err(if unresolved {
        Failed::blocked(
            "version_upload_unresolved",
            "An exact local upload intent has no verified ASC build. Reconcile the original upload before reusing this version and build.",
        )
    } else {
        Failed::blocked(
            "version_build_reused",
            "The exact version and build already have verified local delivery evidence. Choose a different build.",
        )
    })
}

struct Journal {
    path: PathBuf,
    state: State,
}

impl Journal {
    fn open(
        path: PathBuf,
        app: &str,
        version: &str,
        identity: &Identity,
        digest: &str,
    ) -> Outcome<Self> {
        let state: State = match operation::read_receipt(&path) {
            Ok(state) => state,
            Err(e) if e.kind() == io::ErrorKind::NotFound => State {
                schema_version: 1,
                app: app.into(),
                version: version.into(),
                identity: identity.clone(),
                digest: digest.into(),
                upload_started: None,
                upload_id: None,
                build_id: None,
                attachment_started: None,
                draft_started: None,
                draft_id: None,
                item_started: None,
                submission_started: None,
                publication_started: None,
            },
            Err(_) => return Err(integrity()),
        };
        if state.schema_version != 1
            || state.app != app
            || state.version != version
            || &state.identity != identity
            || state.digest != digest
            || [&state.upload_id, &state.build_id, &state.draft_id]
                .into_iter()
                .flatten()
                .any(|id| !release_asc::identifier(id))
        {
            return Err(integrity());
        }
        Ok(Self { path, state })
    }

    fn persist(&self) -> Outcome {
        Ok(operation::save_receipt(&self.path, &self.state)?)
    }
}

struct Engine<'a, T> {
    asc: &'a mut Asc<T>,
    app: &'a str,
    identity: &'a Identity,
    ipa: &'a Path,
    qa: &'a QaEvidence,
    journal: Journal,
    expected_version: String,
    deadline: Deadline,
    poll_interval: Duration,
    processing_wait: Duration,
}

impl<T: Transport> Engine<'_, T> {
    fn fresh_version(&mut self, report: &mut Report<ResultFields>) -> Outcome<Version> {
        let version = self.asc.version(self.app, self.identity, self.deadline)?;
        if version.id != self.expected_version {
            return Err(ineligible());
        }
        version_policy(&version, self.qa, report)?;
        Ok(version)
    }

    fn local_integrity(&self) -> Outcome {
        if archive_fs::digest_file(self.ipa, self.deadline)? != self.journal.state.digest {
            return Err(integrity());
        }
        Ok(())
    }

    fn readiness(
        &mut self,
        version: &Version,
        scope: Readiness<'_>,
        report: &mut Report<ResultFields>,
    ) -> Outcome {
        report.result.readiness_blockers = self.asc.readiness(
            self.app,
            version,
            self.identity,
            self.ipa,
            scope,
            self.deadline,
        )?;
        if !report.result.readiness_blockers.is_empty() {
            return Err(Failed::blocked(
                "asc_readiness_blocked",
                "Resolve the listed ASC readiness checks. Biner does not change metadata, reviews, privacy, pricing or compliance.",
            ));
        }
        Ok(())
    }

    fn deliver(
        &mut self,
        mode: Mode,
        approval: Option<&ShipApproval<'_>>,
        report: &mut Report<ResultFields>,
    ) -> Outcome {
        if let Some(approval) = approval {
            approval.check_journal(&self.journal)?;
        }
        let result = self.reconcile(mode, approval, report);
        let state = &self.journal.state;
        report.result.upload_id.clone_from(&state.upload_id);
        report.result.build_id.clone_from(&state.build_id);
        report.result.submission_id.clone_from(&state.draft_id);
        if self.journal.path.is_file() {
            report.artifact("release_receipt", &self.journal.path);
            report.result.receipt = Some(self.journal.path.clone());
        }
        result
    }

    fn reconcile(
        &mut self,
        mode: Mode,
        approval: Option<&ShipApproval<'_>>,
        report: &mut Report<ResultFields>,
    ) -> Outcome {
        if mode == Mode::Plan {
            return Ok(());
        }
        let mut version = self.fresh_version(report)?;
        if version.state == VersionState::Ineligible {
            return Err(ineligible());
        }
        if mode == Mode::Publish
            && (version.release != ReleaseType::Manual
                || !matches!(
                    version.state,
                    VersionState::Approved | VersionState::Distributing | VersionState::Released
                ))
        {
            return Err(Failed::blocked(
                "manual_release_not_ready",
                "Publication requires the exact version in the approved manual release flow; automatic and scheduled modes are left to Apple.",
            ));
        }
        let d = self.deadline;
        let delivery_readiness = if mode == Mode::Attach {
            Readiness::AttachOnly
        } else {
            Readiness::Submit(&[])
        };
        let uploads = self.asc.uploads(self.app, self.identity, d)?;
        let builds = self.asc.builds(self.app, self.identity, d)?;
        let upload_id = if let Some(id) = self.journal.state.upload_id.clone() {
            if uploads.as_deref().is_some_and(|actual| actual != id) {
                return Err(ambiguous());
            }
            id
        } else {
            let unclaimed = builds.is_none()
                && self.journal.state.upload_started.is_none()
                && version.attached.is_none();
            // An empty slot (for example from xcodebuild's export symbols step) is not a delivery.
            let reservation = if uploads.is_some()
                && unclaimed
                && mode != Mode::Publish
                && version.state == VersionState::Editable
            {
                self.asc.empty_reservation(self.app, self.identity, d)?
            } else {
                None
            };
            if !unclaimed || (uploads.is_some() && reservation.is_none()) {
                return Err(ambiguous());
            }
            if mode == Mode::Publish || version.state != VersionState::Editable {
                return Err(ineligible());
            }
            self.readiness(&version, delivery_readiness, report)?;
            if let Some(id) = reservation {
                self.discard_reservation(&id, report)?;
            }
            // Reconcile both server resources again immediately before upload, after validation and export.
            version = self.fresh_version(report)?;
            if version.state != VersionState::Editable
                || version.attached.is_some()
                || self.asc.uploads(self.app, self.identity, d)?.is_some()
                || self.asc.builds(self.app, self.identity, d)?.is_some()
            {
                return Err(ambiguous());
            }
            self.local_integrity()?;
            self.journal.state.upload_started = Some(operation::now());
            self.journal.persist()?;
            report.stage = "upload_requested";
            let id = self.asc.upload(self.app, self.identity, self.ipa, d)?;
            self.journal.state.upload_id = Some(id.clone());
            self.journal.persist()?;
            report.stage = "UPLOADED";
            id
        };
        let build = self.processed(&upload_id, report)?;
        version = self.fresh_version(report)?;
        if version.attached.as_deref().is_some_and(|id| id != build) {
            return Err(attach_conflict());
        }
        if mode == Mode::Publish {
            if version.attached.as_deref() != Some(&build) {
                return Err(attach_conflict());
            }
            return self.publish(&version, report);
        }
        if version.attached.is_none() {
            if approval.is_some_and(|a| a.attached || a.observe_only) {
                return Err(attach_conflict());
            }
            if version.state != VersionState::Editable {
                return Err(ineligible());
            }
            if self.journal.state.attachment_started.is_some() {
                return Err(uncertain());
            }
            self.readiness(&version, delivery_readiness, report)?;
            version = self.fresh_version(report)?;
            if version.state != VersionState::Editable || version.attached.is_some() {
                return Err(attach_conflict());
            }
            self.local_integrity()?;
            self.journal.state.attachment_started = Some(operation::now());
            self.journal.persist()?;
            report.stage = "attachment_requested";
            self.asc.attach(&version.id, &build, d)?;
            version = self.fresh_version(report)?;
            if version.attached.as_deref() != Some(&build) {
                return Err(uncertain());
            }
        }
        report.stage = observed_stage(version.state).unwrap_or("BUILD_ATTACHED");
        if approval.is_some_and(|a| a.observe_only) && version.state == VersionState::Editable {
            return Err(uncertain());
        }
        if mode == Mode::Submit && version.state == VersionState::Editable {
            self.submit(&version, &build, report)?;
        } else if version.state == VersionState::Ineligible {
            return Err(ineligible());
        }
        Ok(())
    }

    // Recheck the slot once after a pause so an upload that is just starting is never deleted.
    fn discard_reservation(&mut self, id: &str, report: &mut Report<ResultFields>) -> Outcome {
        let d = self.deadline;
        thread::sleep(self.poll_interval.min(d.left()?));
        if self
            .asc
            .empty_reservation(self.app, self.identity, d)?
            .as_deref()
            != Some(id)
        {
            return Err(ambiguous());
        }
        report.stage = "reservation_discard_requested";
        let sent = self.asc.discard_reservation(id, d);
        if self.asc.uploads(self.app, self.identity, d)?.is_some() {
            return Err(sent.err().unwrap_or_else(uncertain));
        }
        report.result.discarded_upload_reservation = Some(id.to_owned());
        Ok(())
    }

    fn processed(&mut self, upload_id: &str, report: &mut Report<ResultFields>) -> Outcome<String> {
        let wait = self.deadline.capped(self.processing_wait);
        let d = self.deadline;
        loop {
            let upload = self.asc.upload_state(upload_id, self.identity, d)?;
            if upload.id != upload_id || upload.state == BuildState::Invalid {
                return Err(Failed::blocked(
                    "asc_build_invalid",
                    "ASC rejected the selected upload. Inspect processing errors; Biner does not re-upload a conflicting build number.",
                ));
            }
            if let Some(build_id) = upload.build_id {
                if self
                    .journal
                    .state
                    .build_id
                    .as_deref()
                    .is_some_and(|stored| stored != build_id)
                {
                    return Err(ambiguous());
                }
                if let Some(build) = self.asc.builds(self.app, self.identity, d)? {
                    if build.id != build_id {
                        return Err(ambiguous());
                    }
                    match build.state {
                        BuildState::Invalid => {
                            return Err(Failed::blocked(
                                "asc_build_invalid",
                                "The exact build is invalid or expired in ASC.",
                            ));
                        }
                        BuildState::Ready if upload.state == BuildState::Ready => {
                            if self.journal.state.build_id.is_none() {
                                self.journal.state.build_id = Some(build_id.clone());
                                self.journal.persist()?;
                            }
                            return Ok(build_id);
                        }
                        _ => (),
                    }
                }
            }
            report.stage = "PROCESSING";
            let Ok(left) = wait.left() else {
                break;
            };
            thread::sleep(self.poll_interval.min(left));
        }
        Err(Failed::blocked(
            "asc_processing",
            "The upload has not produced a verified eligible build. Rerun the same authorized command to reconcile; do not upload again.",
        ))
    }

    fn require_version(
        &mut self,
        build: &str,
        report: &mut Report<ResultFields>,
    ) -> Outcome<Version> {
        let version = self.fresh_version(report)?;
        if version.state != VersionState::Editable || version.attached.as_deref() != Some(build) {
            return Err(attach_conflict());
        }
        Ok(version)
    }

    fn submit(
        &mut self,
        version: &Version,
        build: &str,
        report: &mut Report<ResultFields>,
    ) -> Outcome {
        let d = self.deadline;
        if self.journal.state.submission_started.is_some() {
            let id = self
                .journal
                .state
                .draft_id
                .as_deref()
                .ok_or_else(uncertain)?;
            let state = self.asc.submission_state(self.app, id, &version.id, d)?;
            report.stage = observed_stage(state).ok_or_else(uncertain)?;
            return Ok(());
        }
        let drafts = self.asc.drafts(self.app, d)?;
        let draft = if let Some(stored) = self.journal.state.draft_id.as_deref() {
            let matches: Vec<_> = drafts.iter().filter(|draft| draft.id == stored).collect();
            let [draft] = matches.as_slice() else {
                return Err(uncertain());
            };
            if draft.version.as_deref().is_some_and(|id| id != version.id) {
                return Err(review_conflict());
            }
            Some(draft.id.clone())
        } else {
            if self.journal.state.draft_started.is_some() {
                return Err(uncertain());
            }
            match drafts.as_slice() {
                [draft] if draft.version.as_deref().is_none_or(|id| id == version.id) => {
                    Some(draft.id.clone())
                }
                [] if self.qa.approved_existing_review_item_ids.is_empty() => None,
                _ => return Err(review_conflict()),
            }
        };
        let permitted = &self.qa.approved_existing_review_item_ids;
        let items = draft
            .as_deref()
            .map(|id| self.asc.items(id, d))
            .transpose()?
            .unwrap_or_default();
        let selected = approved_items(&items, &version.id, permitted)?;
        if !selected {
            self.readiness(version, Readiness::Submit(&[]), report)?;
        }
        let draft = if let Some(id) = draft {
            id
        } else {
            self.require_version(build, report)?;
            self.local_integrity()?;
            self.journal.state.draft_started = Some(operation::now());
            self.journal.persist()?;
            let id = self.asc.create_draft(self.app, d)?;
            self.journal.state.draft_id = Some(id.clone());
            self.journal.persist()?;
            if !self.asc.items(&id, d)?.is_empty() {
                return Err(review_conflict());
            }
            id
        };
        if self.journal.state.draft_id.is_none() {
            self.journal.state.draft_id = Some(draft.clone());
            self.journal.persist()?;
        }
        if !selected {
            if self.journal.state.item_started.is_some() {
                return Err(uncertain());
            }
            self.require_version(build, report)?;
            self.local_integrity()?;
            self.journal.state.item_started = Some(operation::now());
            self.journal.persist()?;
            self.asc.add_version_item(&draft, &version.id, d)?;
        }
        let current = self.require_version(build, report)?;
        let items = if selected {
            items
        } else {
            self.asc.items(&draft, d)?
        };
        if !approved_items(
            &items,
            &version.id,
            &self.qa.approved_existing_review_item_ids,
        )? {
            return Err(review_conflict());
        }
        self.readiness(&current, Readiness::Submit(&items), report)?;
        if self.asc.items(&draft, d)? != items {
            return Err(review_conflict());
        }
        self.require_version(build, report)?;
        self.local_integrity()?;
        self.journal.state.submission_started = Some(operation::now());
        self.journal.persist()?;
        report.stage = "submission_requested";
        self.asc.submit(&draft, d)?;
        let current = self.fresh_version(report)?;
        if current.attached.as_deref() != Some(build) {
            return Err(attach_conflict());
        }
        let state = if let Some(stage) = observed_stage(current.state) {
            stage
        } else {
            observed_stage(
                self.asc
                    .submission_state(self.app, &draft, &version.id, d)?,
            )
            .ok_or_else(uncertain)?
        };
        report.stage = state;
        Ok(())
    }

    fn publish(&mut self, version: &Version, report: &mut Report<ResultFields>) -> Outcome {
        report.stage = observed_stage(version.state).ok_or_else(ineligible)?;
        if version.state == VersionState::Released {
            return Ok(());
        }
        if version.state == VersionState::Distributing {
            return Err(distribution_pending());
        }
        if version.state != VersionState::Approved || version.release != ReleaseType::Manual {
            return Err(ineligible());
        }
        if self.journal.state.publication_started.is_some() {
            return Err(uncertain());
        }
        let current = self.fresh_version(report)?;
        if current.state != VersionState::Approved
            || current.release != ReleaseType::Manual
            || current.attached != version.attached
        {
            return Err(ineligible());
        }
        self.local_integrity()?;
        self.journal.state.publication_started = Some(operation::now());
        self.journal.persist()?;
        report.stage = "publication_requested";
        self.asc.publish(&version.id, self.deadline)?;
        let current = self.fresh_version(report)?;
        if current.attached != version.attached || current.release != ReleaseType::Manual {
            return Err(ineligible());
        }
        match current.state {
            VersionState::Released => {
                report.stage = "RELEASED";
                Ok(())
            }
            VersionState::Distributing => {
                report.stage = "DISTRIBUTING";
                Err(distribution_pending())
            }
            _ => Err(uncertain()),
        }
    }
}

fn approved_items(
    items: &[ReviewItem],
    version: &str,
    permitted: &BTreeSet<String>,
) -> Outcome<bool> {
    let mut observed = BTreeSet::new();
    let mut selected = false;
    for item in items {
        match item.version.as_deref() {
            Some(id) if id == version && !selected => selected = true,
            Some(_) => return Err(review_conflict()),
            None if permitted.contains(&item.id) && observed.insert(item.id.as_str()) => (),
            None => return Err(review_conflict()),
        }
    }
    if !observed
        .into_iter()
        .eq(permitted.iter().map(String::as_str))
    {
        return Err(review_conflict());
    }
    Ok(selected)
}

fn attach_conflict() -> Failed {
    Failed::blocked(
        "asc_build_attachment_conflict",
        "The version has a different or unresolved build association. Biner will not replace an attached build.",
    )
}

fn review_conflict() -> Failed {
    Failed::blocked(
        "asc_review_items_conflict",
        "The existing draft or its review items cannot be matched to the exact version and approved item IDs. No unrelated item will be submitted.",
    )
}

fn distribution_pending() -> Failed {
    Failed::blocked(
        "asc_distribution_pending",
        "ASC reports that distribution is pending. No additional publication request is needed; check the exact version later.",
    )
}

#[cfg(test)]
#[path = "release_tests.rs"]
pub(crate) mod tests;

fn observed_stage(state: VersionState) -> Option<&'static str> {
    match state {
        VersionState::Submitted => Some("SUBMITTED"),
        VersionState::InReview => Some("IN_REVIEW"),
        VersionState::Approved => Some("APPROVED"),
        VersionState::Distributing => Some("DISTRIBUTING"),
        VersionState::Released => Some("RELEASED"),
        _ => None,
    }
}
