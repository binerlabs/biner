use super::*;
use crate::release_asc::Response;
use serde_json::{Value, json};
use std::{ffi::OsStr, time::Instant};

fn state() -> State {
    serde_json::from_value(json!({
        "schema_version":1, "app":"42", "version":"v1", "digest":"a".repeat(64),
        "identity":{"bundle_id":"test.example.app", "version":"1.0", "build_number":"3", "platform":"IOS"},
        "upload_started":1, "upload_id":"up", "build_id":"build"
    })).unwrap()
}

fn evidence() -> (QaEvidence, Binding) {
    let hash = "b".repeat(64);
    let binding: Binding = serde_json::from_value(json!({
        "schema_version":1, "identity":state().identity, "archive_sha256":"c".repeat(64),
        "tested_configuration":"Debug-iphonesimulator", "archive_configuration":"Release-iphoneos",
        "source_lineage":format!("sha256:{}", "d".repeat(64)),
        "simulator_tests":format!("qa:{hash}:simulator:Debug-iphonesimulator-to-Release-iphoneos"),
        "visual_qa":format!("qa:{hash}:visual"), "purchase_qa":format!("qa:{hash}:purchase")
    }))
    .unwrap();
    let pass = |id: &str| json!({"status":"PASS", "evidence":id});
    let qa = serde_json::from_value(json!({
        "schema_version":1, "identity":binding.identity, "archive_sha256":binding.archive_sha256,
        "source_lineage":binding.source_lineage, "simulator_tests":pass(&binding.simulator_tests),
        "visual_qa":pass(&binding.visual_qa), "purchase_qa":pass(binding.purchase_qa.as_ref().unwrap()),
        "privacy_and_review_requirements":pass("approved"), "approved_release_mode":"manual",
        "approved_existing_review_item_ids":["event-item"]
    })).unwrap();
    (qa, binding)
}

#[test]
fn refuses_cross_candidate_references_even_if_both_inputs_agree() {
    let (mut qa, mut bound) = evidence();
    let lineage = "d".repeat(64);
    bound.verify(&qa, &lineage).unwrap();
    assert!(bound.verify(&qa, &"e".repeat(64)).is_err());
    qa.purchase_qa.as_mut().unwrap().evidence = format!("qa:{}:purchase", "e".repeat(64));
    assert!(bound.verify(&qa, &lineage).is_err());
    bound.purchase_qa = Some(qa.purchase_qa.as_ref().unwrap().evidence.clone());
    assert!(bound.verify(&qa, &lineage).is_err());
}

#[derive(Default)]
struct Replay {
    other_event: bool,
    missing_version: bool,
    processing: bool,
    other_attachment: bool,
    blockers: bool,
    no_draft: bool,
}

impl Transport for Replay {
    fn call(&mut self, mutate: bool, args: &[&OsStr], _: Deadline) -> Outcome<Response> {
        assert!(!mutate, "preflight must not mutate ASC");
        let args = args.iter().map(|s| s.to_str().unwrap()).collect::<Vec<_>>();
        let upload = json!({"type":"buildUploads","id":"up","attributes":{"platform":"IOS","cfBundleShortVersionString":"1.0","cfBundleVersion":"3","state":{"state":if self.processing {"PROCESSING"} else {"COMPLETE"}}},"relationships":{"build":{"data":{"type":"builds","id":"build"}}}});
        let mut code = 0;
        let body = match args.as_slice() {
            ["versions", "list", "--app", "42", ..] => {
                json!({"data":[{"type":"appStoreVersions","id":"v1","attributes":{"platform":"IOS","versionString":"1.0","appVersionState":"PREPARE_FOR_SUBMISSION","releaseType":"MANUAL"},"relationships":{"app":{"data":{"type":"apps","id":"42"}}}}]})
            }
            ["api", "GET", "/v1/appStoreVersions/v1/relationships/build"] => {
                json!({"data":{"type":"builds","id":if self.other_attachment {"other"} else {"build"}}})
            }
            ["builds", "uploads", "list", ..] => json!({"data":[upload]}),
            [
                "api",
                "GET",
                "/v1/buildUploads/up",
                "--query",
                "include=build",
            ] => json!({"data":upload}),
            ["builds", "list", ..] => {
                json!({"data":[{"type":"builds","id":"build","attributes":{"version":"3","processingState":"VALID","expired":false}}]})
            }
            ["review", "submissions-list", ..] if self.no_draft => json!({"data":[]}),
            ["review", "submissions-list", ..] => {
                json!({"data":[{"type":"reviewSubmissions","id":"draft","attributes":{"state":"READY_FOR_REVIEW","platform":"IOS"},"relationships":{"app":{"data":{"type":"apps","id":"42"}},"appStoreVersionForReview":{"data":{"type":"appStoreVersions","id":"v1"}}}}]})
            }
            [
                "review",
                "items",
                "list",
                "--submission",
                "draft",
                "--include",
                "appStoreVersion,inAppPurchaseVersion,subscriptionVersion,appEvent",
                "--paginate",
            ] => {
                let mut items = vec![
                    json!({"type":"reviewSubmissionItems","id":"event-item","attributes":{"state":"READY_FOR_REVIEW"},"relationships":{"appEvent":{"data":{"type":"appEvents","id":if self.other_event {"other"} else {"launch"}}}}}),
                ];
                if !self.missing_version {
                    items.push(json!({"type":"reviewSubmissionItems","id":"version-item","attributes":{"state":"READY_FOR_REVIEW"},"relationships":{"appStoreVersion":{"data":{"type":"appStoreVersions","id":"v1"}}}}));
                }
                json!({"data":items})
            }
            [
                "validate",
                "--app",
                "42",
                "--version-id",
                "v1",
                "--platform",
                "IOS",
                "--strict",
                "--ipa",
                "original.ipa",
            ] => {
                code = i32::from(self.blockers);
                let checks = if self.blockers {
                    json!([{"severity":"error","id":"metadata.missing"}])
                } else {
                    Value::Null
                };
                json!({"appId":"42","versionId":"v1","versionString":"1.0","platform":"IOS","strict":true,"summary":{"errors":code,"warnings":0,"blocking":code},"checks":checks})
            }
            _ => panic!("unexpected operation {args:?}"),
        };
        Ok(Response {
            code,
            stdout: serde_json::to_vec(&body).unwrap(),
            stderr: vec![],
        })
    }
}

fn run(replay: Replay, state: &State, qa: &QaEvidence) -> (Report<Fields>, Outcome) {
    let mut report = Report::<Fields>::new("release");
    let mut asc = Asc(replay);
    let event = !asc.0.no_draft;
    let fields = &mut report.result;
    fields.event_id = event.then(|| "launch".into());
    fields.event_membership = if event { "unverified" } else { "not_assessed" };
    let outcome = observe(
        &mut asc,
        state,
        qa,
        Path::new("original.ipa"),
        &mut report,
        Deadline(Instant::now() + Duration::from_secs(5)),
    );
    (report, outcome)
}

#[test]
fn requires_both_approved_event_and_exact_version_in_one_draft() {
    let (mut qa, _) = evidence();
    let state = state();
    let (report, result) = run(Replay::default(), &state, &qa);
    result.unwrap();
    assert!(report.result.attached && report.result.readiness_verified);
    assert_eq!(report.result.event_item_id.as_deref(), Some("event-item"));
    for replay in [
        Replay {
            other_event: true,
            ..Default::default()
        },
        Replay {
            missing_version: true,
            ..Default::default()
        },
    ] {
        let (report, result) = run(replay, &state, &qa);
        assert_eq!(result.unwrap_err().code, "asc_event_membership_unverified");
        assert_ne!(report.result.event_membership, "verified");
    }
    qa.approved_existing_review_item_ids.clear();
    assert_eq!(
        run(Replay::default(), &state, &qa).1.unwrap_err().code,
        "asc_review_items_conflict"
    );
    let (report, result) = run(
        Replay {
            no_draft: true,
            ..Default::default()
        },
        &state,
        &qa,
    );
    result.unwrap();
    assert!(!report.result.version_item_staged);
    assert_eq!(report.result.event_membership, "not_assessed");
}

#[test]
fn does_not_convert_processing_conflicts_or_validation_errors_to_ready() {
    let (qa, _) = evidence();
    let mut state = state();
    for (replay, code) in [
        (
            Replay {
                processing: true,
                ..Default::default()
            },
            "asc_processing",
        ),
        (
            Replay {
                other_attachment: true,
                ..Default::default()
            },
            "asc_build_attachment_conflict",
        ),
        (
            Replay {
                blockers: true,
                ..Default::default()
            },
            "asc_readiness_blocked",
        ),
    ] {
        let (report, result) = run(replay, &state, &qa);
        assert_eq!(result.unwrap_err().code, code);
        assert!(!report.result.readiness_verified);
    }
    state.upload_id = Some("foreign".into());
    assert_eq!(
        run(Replay::default(), &state, &qa).1.unwrap_err().code,
        "upload_provenance_ambiguous"
    );
}
