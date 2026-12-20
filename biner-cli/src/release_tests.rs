use super::*;
use crate::{archive::Platform, release_asc::Response};
use serde_json::{Value, json};
use std::{ffi::OsStr, fs, time::Instant};

const APP: &str = "123456789";
const VERSION: &str = "version-1";
const UPLOAD: &str = "upload-1";
const BUILD: &str = "build-1";
const TEAM: &str = "TESTTEAM01";
const BUNDLE: &str = "test.example.app";
const DRAFT: &str = "draft-1";
const IAP: &str = "iap-1";
const IAP_VERSION: &str = "iap-version-1";
const IAP_ITEM: &str = "iap-review-item-1";
const RESERVED: &str = "reserved-1";
const SUBSCRIPTION: &str = "subscription-1";
const SUBSCRIPTION_VERSION: &str = "subscription-version-1";
const SUBSCRIPTION_ITEM: &str = "subscription-review-item-1";

fn identity() -> Identity {
    Identity {
        bundle_id: BUNDLE.into(),
        version: "1.2.3".into(),
        build_number: "42".into(),
        platform: Platform::Ios,
    }
}

fn proof(archive_sha256: String) -> QaEvidence {
    let passed = |evidence: &str| Attestation {
        status: QaStatus::Pass,
        evidence: evidence.into(),
    };
    QaEvidence {
        schema_version: 1,
        identity: identity(),
        archive_sha256,
        source_lineage: "fixture source receipt".into(),
        simulator_tests: passed("fixture xcresult"),
        visual_qa: passed("fixture approval"),
        privacy_and_review_requirements: passed("fixture readiness"),
        purchase_qa: None,
        cloudkit_qa: None,
        approved_release_mode: ReleaseType::Manual,
        earliest_release_date: None,
        approved_existing_review_item_ids: BTreeSet::new(),
    }
}

struct StagedIap {
    parent: Option<&'static str>,
    version_state: &'static str,
    item_state: &'static str,
    disappear_after_lookup: bool,
    hidden: bool,
}

struct Fake {
    mutations: Vec<&'static str>,
    mode: &'static str,
    version: &'static str,
    uploaded: bool,
    processing: bool,
    invalid: bool,
    attached: Option<&'static str>,
    draft: bool,
    item: bool,
    wrong_team: bool,
    wrong_build: bool,
    auth_error: Option<u16>,
    missing_metadata: bool,
    iap_status_warning: bool,
    ready_iap_id: Option<&'static str>,
    staged_iap: Option<StagedIap>,
    subscription_warning: bool,
    subscription_state: Option<&'static str>,
    staged_subscription: Option<(&'static str, &'static str)>,
    promotional_image_severity: Option<&'static str>,
    malformed: bool,
    cancel_upload: bool,
    cancel_submit: bool,
    unrelated_review_item: bool,
    extra_upload: Option<&'static str>,
    reservation: Option<(&'static str, usize)>,
    finish_processing_after: Option<usize>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            mutations: Vec::new(),
            mode: "MANUAL",
            version: "PREPARE_FOR_SUBMISSION",
            uploaded: false,
            processing: false,
            invalid: false,
            attached: None,
            draft: false,
            item: false,
            wrong_team: false,
            wrong_build: false,
            auth_error: None,
            missing_metadata: false,
            iap_status_warning: false,
            ready_iap_id: None,
            staged_iap: None,
            subscription_warning: false,
            subscription_state: None,
            staged_subscription: None,
            promotional_image_severity: None,
            malformed: false,
            cancel_upload: false,
            cancel_submit: false,
            unrelated_review_item: false,
            extra_upload: None,
            reservation: None,
            finish_processing_after: None,
        }
    }
}

fn linked(kind: &str, id: &str) -> Value {
    json!({"type":kind,"id":id})
}
fn reply(code: i32, stdout: Value, stderr: Value) -> Response {
    Response {
        code,
        stdout: serde_json::to_vec(&stdout).unwrap(),
        stderr: serde_json::to_vec(&stderr).unwrap(),
    }
}

impl Transport for Fake {
    fn call(&mut self, write: bool, argv: &[&OsStr], _: Deadline) -> Outcome<Response> {
        let args = argv.iter().map(|s| s.to_str().unwrap()).collect::<Vec<_>>();
        let app_link = json!({"data":linked("apps", APP)});
        let attrs_upload =
            json!({"cfBundleShortVersionString":"1.2.3","cfBundleVersion":"42","platform":"IOS"});
        assert_eq!(
            write,
            matches!(
                &args[..],
                ["builds", "upload", ..]
                    | ["builds", "uploads", "delete", ..]
                    | ["versions", "attach-build" | "release", ..]
                    | ["review", "submissions-create" | "submissions-submit", ..]
                    | ["review", "items", "add", ..]
            )
        );
        assert!(!args.iter().any(|arg| {
            [
                "--dry-run",
                "--reserve-only",
                "--include-sensitive",
                "--latest",
            ]
            .contains(arg)
        }));
        let body = match args.as_slice() {
            ["apps", "list", "--bundle-id", BUNDLE, "--paginate"] => {
                if let Some(http) = self.auth_error {
                    return Ok(reply(
                        1,
                        Value::Null,
                        json!({"schema_version":1,"error":{"exit_code":1,"http_status":http,"message":"Bearer fake-secret-never-reported"}}),
                    ));
                }
                json!({"data":[{"type":"apps","id":APP,"attributes":{"bundleId":BUNDLE}}]})
            }
            ["bundle-ids", "list", "--identifier", BUNDLE, "--paginate"] => {
                json!({"data":[{"type":"bundleIds","id":"bundle-1","attributes":{"identifier":BUNDLE,"platform":"IOS","seedId":if self.wrong_team {"OTHERTEAM1"} else {TEAM}},"relationships":{"app":app_link}}]})
            }
            ["versions", "list", "--app", APP, ..] => {
                if self.malformed {
                    return Ok(Response {
                        code: 0,
                        stdout: b"{".to_vec(),
                        stderr: Vec::new(),
                    });
                }
                json!({"data":[{"type":"appStoreVersions","id":VERSION,"attributes":{"versionString":"1.2.3","platform":"IOS","appVersionState":self.version,"releaseType":self.mode},"relationships":{"app":app_link}}]})
            }
            [
                "api",
                "GET",
                "/v1/appStoreVersions/version-1/relationships/build",
            ] => json!({"data":self.attached.map(|id| linked("builds", id))}),
            ["builds", "uploads", "list", "--app", APP, ..] => {
                if let Some((state, _)) = self.reservation {
                    let mut attributes = attrs_upload;
                    attributes["state"] = json!({"state":state});
                    json!({"data":[{"type":"buildUploads","id":RESERVED,"attributes":attributes}]})
                } else if let Some(state) = self.extra_upload {
                    let mut complete = attrs_upload.clone();
                    complete["state"] = json!({"state":"COMPLETE"});
                    let mut other = attrs_upload;
                    other["state"] = json!({"state":state});
                    json!({"data":[
                        {"type":"buildUploads","id":"other","attributes":other},
                        {"type":"buildUploads","id":UPLOAD,"attributes":complete}
                    ]})
                } else if self.uploaded {
                    json!({"data":[{"type":"buildUploads","id":UPLOAD,"attributes":attrs_upload}]})
                } else {
                    json!({"data":[]})
                }
            }
            ["builds", "list", "--app", APP, ..] => {
                if self.uploaded && !self.processing {
                    json!({"data":[{"type":"builds","id":if self.wrong_build {"other-build"} else {BUILD},"attributes":{"version":"42","processingState":"VALID","expired":false}}]})
                } else {
                    json!({"data":[]})
                }
            }
            [
                "api",
                "GET",
                "/v1/buildUploads/reserved-1",
                "--query",
                "include=build",
            ] => {
                let (state, _) = self.reservation.expect("reservation");
                let mut attributes = attrs_upload;
                attributes["state"] = json!({"state":state});
                json!({"data":{"type":"buildUploads","id":RESERVED,"attributes":attributes,"relationships":{"build":{"data":null}}}})
            }
            ["api", "GET", "/v1/buildUploads/reserved-1/buildUploadFiles"] => {
                let (_, files) = self.reservation.expect("reservation");
                let data = (0..files)
                    .map(|n| linked("buildUploadFiles", &format!("file-{n}")))
                    .collect::<Vec<_>>();
                json!({"data":data,"meta":{"paging":{"total":files,"limit":50}}})
            }
            ["builds", "uploads", "delete", "--id", RESERVED, "--confirm"] => {
                assert!(self.reservation.is_some() && !self.uploaded);
                self.mutations.push("discard_reservation");
                self.reservation = None;
                json!({"id":RESERVED,"deleted":true})
            }
            [
                "api",
                "GET",
                "/v1/buildUploads/upload-1",
                "--query",
                "include=build",
            ] => {
                assert!(self.uploaded);
                if let Some(left) = self.finish_processing_after.as_mut() {
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        self.processing = false;
                    }
                }
                let mut attributes = attrs_upload;
                attributes["state"] = json!({"state":if self.invalid {"FAILED"} else if self.processing {"PROCESSING"} else {"COMPLETE"}});
                json!({"data":{"type":"buildUploads","id":UPLOAD,"attributes":attributes,"relationships":{"build":{"data":(!self.processing && !self.invalid).then(|| linked("builds",BUILD))}}}})
            }
            [
                "validate",
                "--app",
                APP,
                "--version-id",
                VERSION,
                "--platform",
                "IOS",
                "--strict",
                "--ipa",
                _,
            ] => {
                let mut checks = Vec::new();
                if self.attached.is_none() {
                    checks.push(json!({"id":"build.required.missing","severity":"error"}));
                }
                if self.missing_metadata {
                    checks.push(json!({"id":"metadata.privacy_policy.missing","severity":"error"}));
                }
                if let Some(severity) = self.promotional_image_severity {
                    checks.push(
                        json!({"id":"subscriptions.images.recommended","severity":severity,
                        "resourceType":"subscription","resourceId":SUBSCRIPTION,"field":"images"}),
                    );
                }
                let errors = checks
                    .iter()
                    .filter(|check| check["severity"] == "error")
                    .count();
                if self.subscription_warning {
                    checks.push(json!({"id":"subscriptions.review_readiness.needs_attention","severity":"warning",
                        "resourceType":"subscription","resourceId":SUBSCRIPTION,"field":"state"}));
                }
                if self.iap_status_warning {
                    checks.push(json!({
                        "id":"iap.review_readiness.needs_attention",
                        "severity":"warning",
                        "resourceType":"inAppPurchaseV2",
                        "resourceId":IAP,
                        "field":"state",
                    }));
                }
                return Ok(reply(
                    i32::from(!checks.is_empty()),
                    json!({"appId":APP,"versionId":VERSION,"versionString":"1.2.3","platform":"IOS","strict":true,"summary":{"errors":errors,"warnings":checks.len()-errors,"blocking":checks.len()},"checks":checks}),
                    Value::Null,
                ));
            }
            [
                "iap",
                "list",
                "--app",
                APP,
                "--state",
                "READY_TO_SUBMIT",
                "--paginate",
            ] => {
                json!({"data":self.ready_iap_id.iter().map(|id| {
                    json!({"type":"inAppPurchases","id":id,"attributes":{"state":"READY_TO_SUBMIT"}})
                }).collect::<Vec<_>>()})
            }
            ["subscriptions", "list", "--app", APP, "--paginate"] => {
                json!({"data":self.subscription_state.iter().map(|state| {
                    json!({"type":"subscriptions","id":SUBSCRIPTION,"attributes":{"state":state}})
                }).collect::<Vec<_>>()})
            }
            [
                "subscriptions",
                "versions",
                "view",
                "--id",
                SUBSCRIPTION_VERSION,
                "--include",
                "subscription",
            ] => {
                let (parent, state) = self.staged_subscription.expect("staged subscription");
                json!({"data":{"type":"subscriptionVersions","id":SUBSCRIPTION_VERSION,
                    "attributes":{"state":state},"relationships":{"subscription":{"data":linked("subscriptions",parent)}}}})
            }
            [
                "iap",
                "versions",
                "view",
                "--version-id",
                IAP_VERSION,
                "--include",
                "inAppPurchase",
            ] => {
                let iap = self.staged_iap.as_mut().expect("staged version");
                iap.hidden = iap.disappear_after_lookup;
                json!({"data":{
                    "type":"inAppPurchaseVersions","id":IAP_VERSION,
                    "attributes":{"state":iap.version_state},
                    "relationships":{"inAppPurchase":{"data":iap.parent.map(|id| linked("inAppPurchases",id))}}
                }})
            }
            [
                "builds",
                "upload",
                "--app",
                APP,
                "--version",
                "1.2.3",
                "--build-number",
                "42",
                "--platform",
                "IOS",
                "--if-exists",
                "fail",
                "--ipa",
                _,
            ] => {
                assert!(!self.uploaded);
                self.mutations.push("upload");
                self.uploaded = true;
                if self.cancel_upload {
                    return Err(Failed::new(
                        "cancelled",
                        "Fixture cancellation after request transmission.",
                    ));
                }
                json!({"uploadId":UPLOAD})
            }
            [
                "versions",
                "attach-build",
                "--version-id",
                VERSION,
                "--build-id",
                BUILD,
            ] => {
                assert!(self.uploaded && !self.processing && self.attached.is_none());
                self.mutations.push("attach");
                self.attached = Some(BUILD);
                json!({})
            }
            ["review", "submissions-list", "--app", APP, ..] => {
                if self.draft {
                    let version = if self.item {
                        linked("appStoreVersions", VERSION)
                    } else {
                        linked("", "")
                    };
                    json!({"data":[{"type":"reviewSubmissions","id":DRAFT,"attributes":{"platform":"IOS","state":"READY_FOR_REVIEW"},"relationships":{"app":app_link,"appStoreVersionForReview":{"data":version}}}]})
                } else {
                    json!({"data":[]})
                }
            }
            [
                "review",
                "submissions-create",
                "--app",
                APP,
                "--platform",
                "IOS",
            ] => {
                assert!(!self.draft);
                self.mutations.push("create_draft");
                self.draft = true;
                json!({"data":linked("reviewSubmissions",DRAFT)})
            }
            [
                "review",
                "items",
                "list",
                "--submission",
                DRAFT,
                "--include",
                "appStoreVersion,inAppPurchaseVersion,subscriptionVersion",
                "--paginate",
            ] => {
                let mut data = Vec::new();
                if self.item {
                    data.push(
                        json!({"type":"reviewSubmissionItems","id":"item-1","relationships":{
                            "appStoreVersion":{"data":linked("appStoreVersions",VERSION)},
                            "inAppPurchaseVersion":{"data":linked("","")}
                        }}),
                    );
                }
                if let Some(iap) = self.staged_iap.as_ref().filter(|iap| !iap.hidden) {
                    data.push(json!({"type":"reviewSubmissionItems","id":IAP_ITEM,
                        "attributes":{"state":iap.item_state},
                        "relationships":{
                            "appStoreVersion":{"data":linked("","")},
                            "inAppPurchaseVersion":{"data":linked("inAppPurchaseVersions",IAP_VERSION)}
                        }
                    }));
                }
                if self.staged_subscription.is_some() {
                    data.push(json!({"type":"reviewSubmissionItems","id":SUBSCRIPTION_ITEM,
                        "attributes":{"state":"READY_FOR_REVIEW"},
                        "relationships":{"subscriptionVersion":{"data":linked("subscriptionVersions",SUBSCRIPTION_VERSION)}}}));
                }
                if self.unrelated_review_item {
                    data.push(linked("reviewSubmissionItems", "foreign-item"));
                }
                json!({"data":data})
            }
            [
                "review",
                "items",
                "add",
                "--submission",
                DRAFT,
                "--item-type",
                "appStoreVersions",
                "--item-id",
                VERSION,
            ] => {
                assert!(self.draft && !self.item);
                self.mutations.push("add_item");
                self.item = true;
                json!({})
            }
            ["review", "submissions-submit", "--id", DRAFT, "--confirm"] => {
                assert!(self.draft && self.item && self.attached == Some(BUILD));
                self.mutations.push("submit");
                self.version = "WAITING_FOR_REVIEW";
                if self.cancel_submit {
                    return Err(Failed::new("cancelled", "Submission reply was lost."));
                }
                json!({})
            }
            ["versions", "release", "--version-id", VERSION, "--confirm"] => {
                assert!(
                    self.version == "PENDING_DEVELOPER_RELEASE"
                        && self.mode == "MANUAL"
                        && self.attached == Some(BUILD)
                );
                self.mutations.push("publish");
                self.version = "READY_FOR_DISTRIBUTION";
                json!({})
            }
            _ => panic!("unexpected ASC invocation: {args:?}"),
        };
        Ok(reply(0, body, Value::Null))
    }
}

pub(crate) struct Fixture {
    _tmp: tempfile::TempDir,
    ipa: PathBuf,
    journal: PathBuf,
    digest: String,
    qa: QaEvidence,
    asc: Asc<Fake>,
    processing_wait: Duration,
}

fn deadline() -> Deadline {
    Deadline(Instant::now() + Duration::from_secs(5))
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("App.xcarchive");
        let payload = archive.join("Products/Applications/Fixture.app");
        fs::create_dir_all(&payload).unwrap();
        fs::write(payload.join("Info.plist"), b"fixture app metadata").unwrap();
        let metadata = json!({"ApplicationProperties":{"CFBundleIdentifier":BUNDLE,
            "CFBundleShortVersionString":"1.2.3","CFBundleVersion":"42","Team":TEAM,
            "ApplicationPath":"Applications/Fixture.app","SigningIdentity":"Apple Distribution: Fixture"}});
        fs::write(
            archive.join("Info.plist"),
            serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();
        let properties = &metadata["ApplicationProperties"];
        let (app, _) = archive::archive_payload(&archive, properties, &identity(), TEAM).unwrap();
        assert_eq!(app, payload);
        assert!(archive::archive_payload(&archive, properties, &identity(), "WRONGTEAM1").is_err());
        let digest = archive_fs::digest_tree(&archive, deadline()).unwrap();
        let qa = proof(digest.clone());
        qa.verify(&identity(), &digest, false, false).unwrap();
        let ipa = tmp.path().join("App.ipa");
        {
            use std::io::Write;
            let mut zip = zip::ZipWriter::new(fs::File::create(&ipa).unwrap());
            zip.start_file(
                "Payload/Fixture.app/Info.plist",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(b"fixture app metadata").unwrap();
            zip.finish().unwrap();
        }
        let stage = tmp.path().join("inspected");
        fs::create_dir(&stage).unwrap();
        let decoded = archive_fs::unpack_app(&ipa, &stage, deadline()).unwrap();
        assert_eq!(
            fs::read(decoded.join("Info.plist")).unwrap(),
            fs::read(app.join("Info.plist")).unwrap()
        );
        let digest = archive_fs::digest_file(&ipa, deadline()).unwrap();
        let journal = tmp.path().join("journal.json");
        Self {
            _tmp: tmp,
            ipa,
            journal,
            digest,
            qa,
            asc: Asc(Fake::default()),
            processing_wait: Duration::ZERO,
        }
    }

    pub(crate) fn mutations(&self) -> &[&'static str] {
        &self.asc.0.mutations
    }

    pub(crate) fn processing(&mut self, processing: bool) {
        self.asc.0.processing = processing;
    }

    pub(crate) fn lose_upload_visibility(&mut self) {
        self.asc.0.uploaded = false;
    }

    pub(crate) fn interrupt_submit(&mut self) {
        self.asc.0.cancel_submit = true;
    }

    pub(crate) fn archive_sha256(&self) -> &str {
        &self.qa.archive_sha256
    }

    pub(crate) fn ship(
        &mut self,
        mode: Mode,
        evidence: &Path,
        approval: ShipApproval<'_>,
        report: &mut Report<ResultFields>,
    ) -> Outcome {
        let proof: QaEvidence = operation::read_receipt(evidence)?;
        proof.verify(&identity(), self.archive_sha256(), false, false)?;
        approval.verify(&proof, APP, VERSION, mode)?;
        self.qa = proof;
        report.result.ipa_sha256 = Some(self.digest.clone());
        self.deliver(mode, Some(&approval), report)
    }

    fn with_staged_iap() -> Self {
        let mut f = Self::new();
        f.drive(Mode::Attach).0.unwrap();
        f.asc.0.draft = true;
        f.asc.0.item = true;
        f.asc.0.iap_status_warning = true;
        f.asc.0.ready_iap_id = Some(IAP);
        f.asc.0.staged_iap = Some(StagedIap {
            parent: Some(IAP),
            version_state: "READY_FOR_REVIEW",
            item_state: "READY_FOR_REVIEW",
            disappear_after_lookup: false,
            hidden: false,
        });
        f.qa.approved_existing_review_item_ids
            .insert(IAP_ITEM.into());
        f
    }

    fn drive(&mut self, mode: Mode) -> (Outcome, &'static str) {
        let mut report = Report::new("release");
        let outcome = self.deliver(mode, None, &mut report);
        (outcome, report.stage)
    }

    fn deliver(
        &mut self,
        mode: Mode,
        approval: Option<&ShipApproval<'_>>,
        report: &mut Report<ResultFields>,
    ) -> Outcome {
        let id = identity();
        let journal = Journal::open(self.journal.clone(), APP, VERSION, &id, &self.digest).unwrap();
        let mut engine = Engine {
            asc: &mut self.asc,
            app: APP,
            identity: &id,
            ipa: &self.ipa,
            qa: &self.qa,
            journal,
            expected_version: VERSION.into(),
            deadline: deadline(),
            poll_interval: Duration::ZERO,
            processing_wait: self.processing_wait,
        };
        engine.deliver(mode, approval, report)
    }
}

fn code(result: Outcome) -> String {
    serde_json::to_value(result.unwrap_err()).unwrap()["code"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn delivery_resumes_without_replaying_upload_attach_submit_or_publish() {
    let mut f = Fixture::new();
    assert!(f.drive(Mode::Plan).0.is_ok());
    assert!(!f.journal.exists() && f.asc.0.mutations.is_empty());
    assert_eq!(
        f.asc
            .bind_app(&identity(), Some(APP), TEAM, deadline())
            .unwrap(),
        APP
    );
    f.asc.0.processing = true;
    let (result, stage) = f.drive(Mode::Attach);
    assert_eq!(stage, "PROCESSING");
    assert_eq!(code(result), "asc_processing");
    assert_eq!(f.asc.0.mutations, ["upload"]);
    f.asc.0.processing = false;
    let (result, stage) = f.drive(Mode::Attach);
    result.unwrap();
    assert_eq!(stage, "BUILD_ATTACHED");
    assert_eq!(f.asc.0.mutations, ["upload", "attach"]);
    let (result, stage) = f.drive(Mode::Submit);
    result.unwrap();
    assert_eq!(stage, "SUBMITTED");
    assert!(f.drive(Mode::Submit).0.is_ok());
    assert_eq!(
        f.asc.0.mutations,
        ["upload", "attach", "create_draft", "add_item", "submit"]
    );
    assert_eq!(code(f.drive(Mode::Publish).0), "manual_release_not_ready");
    f.asc.0.version = "PENDING_DEVELOPER_RELEASE";
    let (result, stage) = f.drive(Mode::Publish);
    result.unwrap();
    assert_eq!(stage, "RELEASED");
    assert!(f.drive(Mode::Publish).0.is_ok());
    assert_eq!(
        f.asc.0.mutations,
        [
            "upload",
            "attach",
            "create_draft",
            "add_item",
            "submit",
            "publish"
        ]
    );
}

#[test]
fn subscription_readiness_blocks_real_errors_and_requires_exact_staged_version() {
    let mut f = Fixture::new();
    f.asc.0.subscription_warning = true;
    f.asc.0.promotional_image_severity = Some("warning");
    f.asc.0.subscription_state = Some("MISSING_METADATA");
    assert_eq!(code(f.drive(Mode::Attach).0), "asc_readiness_blocked");

    f.asc.0.subscription_state = Some("READY_TO_SUBMIT");
    f.asc.0.promotional_image_severity = Some("error");
    assert_eq!(code(f.drive(Mode::Attach).0), "asc_readiness_blocked");
    assert!(f.asc.0.mutations.is_empty());

    f.asc.0.promotional_image_severity = Some("warning");
    f.drive(Mode::Attach).0.unwrap();
    assert_eq!(f.asc.0.mutations, ["upload", "attach"]);

    f.asc.0.draft = true;
    f.asc.0.item = true;
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_readiness_blocked");
    f.qa.approved_existing_review_item_ids
        .insert(SUBSCRIPTION_ITEM.into());
    f.asc.0.staged_subscription = Some(("other-subscription", "READY_FOR_REVIEW"));
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_readiness_blocked");
    f.asc.0.staged_subscription = Some((SUBSCRIPTION, "PREPARE_FOR_SUBMISSION"));
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_readiness_blocked");
    assert_eq!(f.asc.0.mutations, ["upload", "attach"]);

    f.asc.0.staged_subscription = Some((SUBSCRIPTION, "READY_FOR_REVIEW"));
    f.drive(Mode::Submit).0.unwrap();
    assert_eq!(f.asc.0.mutations, ["upload", "attach", "submit"]);
}

#[test]
fn ready_iap_waits_for_submission_without_blocking_attach_only() {
    let mut f = Fixture::new();
    f.asc.0.iap_status_warning = true;

    // A ready purchase for some other item is not enough.
    f.asc.0.ready_iap_id = Some("other-iap");
    assert_eq!(code(f.drive(Mode::Attach).0), "asc_readiness_blocked");
    assert!(f.asc.0.mutations.is_empty());

    f.asc.0.ready_iap_id = Some(IAP);
    f.asc.0.missing_metadata = true;
    assert_eq!(code(f.drive(Mode::Attach).0), "asc_readiness_blocked");
    assert!(f.asc.0.mutations.is_empty());

    f.asc.0.missing_metadata = false;
    let (result, stage) = f.drive(Mode::Attach);
    result.unwrap();
    assert_eq!(stage, "BUILD_ATTACHED");
    assert_eq!(f.asc.0.mutations, ["upload", "attach"]);

    assert_eq!(code(f.drive(Mode::Submit).0), "asc_readiness_blocked");
    assert_eq!(f.asc.0.mutations, ["upload", "attach"]);
}

#[test]
fn submits_the_approved_draft_when_the_ready_iap_warning_matches_its_staged_version() {
    let mut f = Fixture::with_staged_iap();
    let (result, stage) = f.drive(Mode::Submit);
    result.unwrap();
    assert_eq!(stage, "SUBMITTED");
    assert!(f.drive(Mode::Submit).0.is_ok());
    assert_eq!(f.asc.0.mutations, ["upload", "attach", "submit"]);
}

#[test]
fn staged_iap_does_not_relax_approval_membership_or_other_readiness_checks() {
    let mut f = Fixture::with_staged_iap();
    f.qa.approved_existing_review_item_ids.clear();
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_review_items_conflict");
    f.qa.approved_existing_review_item_ids
        .insert(IAP_ITEM.into());

    f.asc.0.item = false;
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_readiness_blocked");
    f.asc.0.item = true;
    f.asc.0.ready_iap_id = Some("other-app-purchase");
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_readiness_blocked");
    f.asc.0.ready_iap_id = Some(IAP);

    for (parent, version_state, item_state) in [
        (None, "READY_FOR_REVIEW", "READY_FOR_REVIEW"),
        (
            Some("different-purchase"),
            "READY_FOR_REVIEW",
            "READY_FOR_REVIEW",
        ),
        (Some(IAP), "PREPARE_FOR_SUBMISSION", "READY_FOR_REVIEW"),
        (Some(IAP), "READY_FOR_REVIEW", "REJECTED"),
    ] {
        let iap = f.asc.0.staged_iap.as_mut().unwrap();
        iap.parent = parent;
        iap.version_state = version_state;
        iap.item_state = item_state;
        assert_eq!(code(f.drive(Mode::Submit).0), "asc_readiness_blocked");
    }
    f.asc.0.staged_iap.as_mut().unwrap().item_state = "READY_FOR_REVIEW";
    f.asc.0.missing_metadata = true;
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_readiness_blocked");
    assert_eq!(f.asc.0.mutations, ["upload", "attach"]);
}

#[test]
fn review_membership_drift_after_iap_validation_blocks_submission() {
    let mut f = Fixture::with_staged_iap();
    f.asc.0.staged_iap.as_mut().unwrap().disappear_after_lookup = true;
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_review_items_conflict");
    assert_eq!(f.asc.0.mutations, ["upload", "attach"]);
}

#[test]
fn rejections_and_uncertain_uploads_never_schedule_another_write() {
    let mut f = Fixture::new();
    f.asc.0.missing_metadata = true;
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_readiness_blocked");
    assert!(f.asc.0.mutations.is_empty());
    f.asc.0.missing_metadata = false;
    f.asc.0.malformed = true;
    assert_eq!(code(f.drive(Mode::Attach).0), "asc_evidence_unverified");
    f.asc.0.malformed = false;
    f.asc.0.cancel_upload = true;
    assert_eq!(code(f.drive(Mode::Attach).0), "cancelled");
    assert_eq!(code(f.drive(Mode::Attach).0), "upload_provenance_ambiguous");
    assert_eq!(f.asc.0.mutations, ["upload"]);
}

#[test]
fn provenance_mode_and_review_items_must_match_before_writes() {
    let mut f = Fixture::new();
    f.asc.0.mode = "AFTER_APPROVAL";
    assert_eq!(code(f.drive(Mode::Submit).0), "release_mode_conflict");
    f.asc.0.mode = "MANUAL";
    f.asc.0.uploaded = true;
    assert_eq!(code(f.drive(Mode::Submit).0), "upload_provenance_ambiguous");
    f.asc.0.uploaded = false;
    fs::write(&f.ipa, "substitute").unwrap();
    assert_eq!(code(f.drive(Mode::Submit).0), "artifact_integrity");
    assert!(f.asc.0.mutations.is_empty());
    f.digest = archive_fs::digest_file(&f.ipa, deadline()).unwrap();
    f.asc.0.processing = true;
    assert_eq!(code(f.drive(Mode::Attach).0), "asc_processing");
    f.asc.0.processing = false;
    f.asc.0.invalid = true;
    assert_eq!(code(f.drive(Mode::Attach).0), "asc_build_invalid");
    f.asc.0.invalid = false;
    f.asc.0.wrong_build = true;
    assert_eq!(code(f.drive(Mode::Attach).0), "upload_provenance_ambiguous");
    f.asc.0.wrong_build = false;
    f.asc.0.attached = Some("different-build");
    assert_eq!(
        code(f.drive(Mode::Attach).0),
        "asc_build_attachment_conflict"
    );
    f.asc.0.attached = Some(BUILD);
    f.asc.0.draft = true;
    f.asc.0.unrelated_review_item = true;
    assert_eq!(code(f.drive(Mode::Submit).0), "asc_review_items_conflict");
    assert_eq!(f.asc.0.mutations, ["upload"]);
    assert!(
        f.qa.verify(&identity(), "wrong-digest", false, false)
            .is_err()
    );
    f.qa.visual_qa.status = QaStatus::Fail;
    assert!(
        f.qa.verify(&identity(), &f.qa.archive_sha256, false, false)
            .is_err()
    );
    f.qa.visual_qa.status = QaStatus::Pass;
    assert!(
        f.qa.verify(&identity(), &f.qa.archive_sha256, true, true)
            .is_err()
    );
}

#[test]
fn read_auth_failures_never_expose_raw_error_bodies_or_authorize_writes() {
    let mut f = Fixture::new();
    for (http, expected) in [
        (401, "asc_authentication_failed"),
        (403, "asc_access_denied"),
        (429, "asc_rate_limited"),
    ] {
        f.asc.0.auth_error = Some(http);
        let result = f
            .asc
            .bind_app(&identity(), Some(APP), TEAM, deadline())
            .unwrap_err();
        let rendered = serde_json::to_string(&result).unwrap();
        assert!(rendered.contains(expected));
        assert!(!rendered.contains("fake-secret"));
    }
    f.asc.0.auth_error = None;
    assert!(
        f.asc
            .bind_app(&identity(), Some("987654321"), TEAM, deadline())
            .is_err()
    );
    f.asc.0.wrong_team = true;
    assert!(
        f.asc
            .bind_app(&identity(), Some(APP), TEAM, deadline())
            .is_err()
    );
    assert!(f.asc.0.mutations.is_empty());
}

#[test]
fn abandoned_slot_does_not_hide_verified_status_or_authorize_delivery() {
    let mut asc = Asc(Fake {
        uploaded: true,
        extra_upload: Some("AWAITING_UPLOAD"),
        ..Default::default()
    });
    let exact = asc.builds(APP, &identity(), deadline()).unwrap().unwrap();
    let (upload, count) = asc
        .observed_upload(APP, &identity(), Some(&exact), deadline())
        .unwrap();
    assert_eq!(upload.unwrap().id, UPLOAD);
    assert_eq!(count, 2);
    assert!(asc.uploads(APP, &identity(), deadline()).is_err());
    assert!(
        asc.observed_upload(APP, &identity(), None, deadline())
            .is_err()
    );
    asc.0.wrong_build = true;
    let wrong = asc.builds(APP, &identity(), deadline()).unwrap();
    assert!(
        asc.observed_upload(APP, &identity(), wrong.as_ref(), deadline())
            .is_err()
    );
    for state in ["COMPLETE", "PROCESSING", "UNKNOWN"] {
        asc.0.extra_upload = Some(state);
        assert!(
            asc.observed_upload(APP, &identity(), Some(&exact), deadline())
                .is_err()
        );
    }
    assert!(asc.0.mutations.is_empty());
}

#[test]
fn empty_export_reservation_is_discarded_only_after_readiness_then_uploaded() {
    let mut f = Fixture::new();
    f.asc.0.reservation = Some(("AWAITING_UPLOAD", 0));
    f.asc.0.missing_metadata = true;
    assert_eq!(code(f.drive(Mode::Attach).0), "asc_readiness_blocked");
    assert!(f.asc.0.mutations.is_empty());
    f.asc.0.missing_metadata = false;
    let mut report = Report::new("release");
    f.deliver(Mode::Attach, None, &mut report).unwrap();
    assert_eq!(report.stage, "BUILD_ATTACHED");
    assert_eq!(
        report.result.discarded_upload_reservation.as_deref(),
        Some(RESERVED)
    );
    assert_eq!(
        f.asc.0.mutations,
        ["discard_reservation", "upload", "attach"]
    );
}

#[test]
fn reservations_with_files_or_progress_stay_ambiguous_without_writes() {
    for (state, files) in [("AWAITING_UPLOAD", 1), ("PROCESSING", 0), ("COMPLETE", 0)] {
        let mut f = Fixture::new();
        f.asc.0.reservation = Some((state, files));
        assert_eq!(code(f.drive(Mode::Attach).0), "upload_provenance_ambiguous");
        assert!(f.asc.0.mutations.is_empty());
    }
}

#[test]
fn processing_wait_attaches_when_apple_finishes_within_the_deadline() {
    let mut f = Fixture::new();
    f.asc.0.processing = true;
    f.asc.0.finish_processing_after = Some(3);
    f.processing_wait = Duration::from_secs(2);
    let (result, stage) = f.drive(Mode::Attach);
    result.unwrap();
    assert_eq!(stage, "BUILD_ATTACHED");
    assert_eq!(f.asc.0.mutations, ["upload", "attach"]);
}

#[test]
fn same_version_lock_refuses_an_independent_writer() {
    let f = Fixture::new();
    let lock = f.journal.with_extension("lock");
    let first = build::exclusive_lock(&lock).unwrap_or_else(|_| panic!("fixture lock"));
    assert!(matches!(
        build::exclusive_lock(&lock),
        Err(build::CacheError::Busy)
    ));
    drop(first);
    assert!(build::exclusive_lock(&lock).is_ok());
}
