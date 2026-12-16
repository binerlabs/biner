use super::*;
use crate::{
    archive::Platform,
    config::{Integration, Selection},
    release_asc::{Response, Transport},
};
use image::{ImageBuffer, Rgb};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    time::{Duration, Instant},
};

fn deadline() -> Deadline {
    Deadline(Instant::now() + Duration::from_secs(60))
}

fn file(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn localized() -> (Value, Value) {
    (
        json!({"name":"Field Notes", "subtitle":"A private notebook", "privacyPolicyUrl":"https://notes.example/privacy/"}),
        json!({"description":"Notes for the field. https://notes.example/eula/", "keywords":"notebook,writing", "marketingUrl":"https://notes.example/", "supportUrl":"https://notes.example/support/", "promotionalText":"Keep notes together."}),
    )
}

fn project(root: &Path, review: &Path) -> AutomationProject {
    let spec = plan::Spec::parse(&format!(
        r#"schema_version=1
scope="app"
[release]
version="1.0"
build_number="1"
[metadata]
eula_url="https://notes.example/eula/"
review_file="{}"
"#,
        review.display()
    ))
    .unwrap();
    AutomationProject {
        root: root.into(), explicit_bundle: None, site: None, site_expected: false, findings: vec![], spec,
        app: toml::from_str("name='Field Notes'\nprimary_locale='en-US'\nbundle_id='com.example.notes'\nasc_app_id='123'\napple_team_override='EXAMPLETEAM'").unwrap(),
        studio: Default::default(), integrations: std::array::from_fn(|_| Integration { selection: Selection::Enabled, binding: None, id: None, conflict: false }),
    }
}

#[test]
fn inventory_decodes_artwork_checks_version_and_rejects_links_and_invalid_privacy() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let root = home.join("project");
    let dir = root.join("app-store");
    let private = home.join("review.json");
    let p = project(&root, &private);
    file(
        &private,
        &json!({"contactFirstName":"PRIVATE_SENTINEL", "contactLastName":"Reviewer", "contactEmail":"review@example.org", "contactPhone":"+1 408 555 0100", "demoAccountRequired":false}),
    );
    fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
    let (info, text) = localized();
    for locale in ["id", "en-US"] {
        file(&dir.join(format!("metadata/app-info/{locale}.json")), &info);
        file(
            &dir.join(format!("metadata/version/1.0/{locale}.json")),
            &text,
        );
    }
    file(
        &dir.join("metadata/categories.json"),
        &json!({"primaryCategory":"PRODUCTIVITY"}),
    );
    let declaration = dir.join("APP_PRIVACY.json");
    let privacy =
        json!({"schemaVersion":1, "dataUsages":[{"dataProtections":["DATA_NOT_COLLECTED"]}]});
    file(&declaration, &privacy);
    let shot = dir.join("screen.png");
    let image = ImageBuffer::from_pixel(1179, 2556, Rgb([17u8, 32, 64]));
    image.save(&shot).unwrap();
    let bytes = fs::read(&shot).unwrap();
    let manifest_path = dir.join("ASSET_MANIFEST.json");
    let mut manifest = json!({"app":"Field Notes", "bundleId":"com.example.notes", "ascAppId":"123", "version":"1.0", "build":1,
        "candidateSource":"a".repeat(40), "locale":"en-US", "design":{"approval":"creative review #42"},
        "screenshots":{"iphone":{"directory":"app-store", "cliDeviceType":"IPHONE_61", "ascDisplayType":"APP_IPHONE_61", "width":1179, "height":2556,
            "files":[{"ordinal":1, "file":"screen.png", "sha256":plan::hash(&bytes)}]}}});
    file(&manifest_path, &manifest);
    let mut r = ResultFields::default();
    input::collect(&p, deadline(), None, &mut r).unwrap();
    assert_eq!(r.inventory.locales, ["en-US", "id"]);
    assert!(r.blockers.is_empty());
    assert!(
        !serde_json::to_string(&r)
            .unwrap()
            .contains("PRIVATE_SENTINEL")
    );
    let collect = || input::collect(&p, deadline(), None, &mut ResultFields::default());
    manifest["build"] = json!(2);
    file(&manifest_path, &manifest);
    assert!(collect().is_err());
    manifest["build"] = json!(1);
    let mut corrupt = bytes.clone();
    corrupt[40] ^= 0xff;
    fs::write(&shot, &corrupt).unwrap();
    manifest["screenshots"]["iphone"]["files"][0]["sha256"] = json!(plan::hash(&corrupt));
    file(&manifest_path, &manifest);
    assert!(collect().is_err());
    fs::remove_file(&shot).unwrap();
    fs::write(home.join("outside.png"), &bytes).unwrap();
    symlink(home.join("outside.png"), &shot).unwrap();
    manifest["screenshots"]["iphone"]["files"][0]["sha256"] = json!(plan::hash(&bytes));
    file(&manifest_path, &manifest);
    assert!(collect().is_err());
    fs::remove_file(&shot).unwrap();
    fs::write(&shot, &bytes).unwrap();
    file(
        &declaration,
        &json!({"schemaVersion":1,"dataUsages":[{"category":"CONTACTS", "dataProtections":["DATA_NOT_COLLECTED"]}]}),
    );
    assert!(collect().is_err());
    file(&declaration, &privacy);
    fs::set_permissions(private, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(collect().is_err());
}

#[test]
fn metadata_reader_refuses_linked_parents_with_the_existing_artifact_error() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let local = root.join("linked");
    fs::write(outside.path().join("approved.json"), b"{}").unwrap();
    symlink(outside.path(), &local).unwrap();

    let error = input::read(&root, Path::new("linked/approved.json"), 10).unwrap_err();
    assert_eq!(error.code, "artifact_io");
    let error = input::read(&root, Path::new("../approved.json"), 10).unwrap_err();
    assert_eq!(error.code, "metadata_invalid");
}

#[test]
fn keywords_use_bytes_and_eula_must_match_exactly() {
    let (info, copy) = localized();
    let info = serde_json::from_value(info).unwrap();
    let mut copy: input::Fields = serde_json::from_value(copy).unwrap();
    let eula = "https://notes.example/eula/";
    copy.insert("keywords".into(), json!("字".repeat(34)));
    assert!(input::localization(&info, &copy, eula).is_err());
    copy.insert("keywords".into(), json!("字".repeat(33)));
    input::localization(&info, &copy, eula).unwrap();
    copy.insert(
        "description".into(),
        json!("Notes https://notes.example/eula/other"),
    );
    assert_eq!(
        input::localization(&info, &copy, eula).unwrap_err().code,
        "metadata_eula_missing"
    );
}

#[test]
fn display_alias_orientation_and_wrong_dimensions() {
    assert!(media::device_size("IPHONE_69", "APP_IPHONE_67", 2868, 1320));
    assert!(!media::device_size(
        "IPHONE_69",
        "APP_IPHONE_67",
        2868,
        1321
    ));
    assert!(!media::device_size(
        "IPHONE_61",
        "APP_IPHONE_67",
        1179,
        2556
    ));
}

// Sanitized JSON:API envelopes, ASC 7.16.0 internal/cli/{localizations,
// apps,app_events} and internal/asc/{app_info_resolution,review_details}.go.
#[derive(Default)]
struct Store {
    updated: bool,
    writes: usize,
    ambiguous: bool,
    conflict: bool,
    event: bool,
    reversed: bool,
    screenshots: Option<Value>,
    submission: Option<SubmissionState>,
}

/// Remote Step 12 submission state; `availability` is `None` before ASC has a record.
#[derive(Default)]
struct SubmissionState {
    synced: bool,
    availability: Option<(bool, Vec<(&'static str, bool)>)>,
    md5: String,
    bytes: usize,
}

const NOTE: &str = "Open Settings > Plus.";

fn age_rating() -> Value {
    let mut fields = serde_json::Map::new();
    for name in [
        "alcoholTobaccoOrDrugUseOrReferences",
        "contests",
        "gamblingSimulated",
        "gunsOrOtherWeapons",
        "horrorOrFearThemes",
        "matureOrSuggestiveThemes",
        "medicalOrTreatmentInformation",
        "profanityOrCrudeHumor",
        "sexualContentGraphicAndNudity",
        "sexualContentOrNudity",
        "violenceCartoonOrFantasy",
        "violenceRealistic",
        "violenceRealisticProlongedGraphicOrSadistic",
    ] {
        fields.insert(name.into(), json!("NONE"));
    }
    for name in [
        "advertising",
        "ageAssurance",
        "datingAndRelationships",
        "gambling",
        "healthOrWellnessTopics",
        "lootBox",
        "messagingAndChat",
        "parentalControls",
        "sharedLocation",
        "socialMedia",
        "socialMediaAgeRestricted",
        "unrestrictedWebAccess",
        "userGeneratedContent",
    ] {
        fields.insert(name.into(), json!(false));
    }
    Value::Object(fields)
}

/// A complete SUBMISSION.json with an opaque review screenshot written under `root`.
fn submission_document(root: &Path) -> (Value, Vec<u8>) {
    let shot = root.join("app-store/review/plus.png");
    fs::create_dir_all(shot.parent().unwrap()).unwrap();
    ImageBuffer::from_pixel(640, 920, Rgb([9u8, 18, 27]))
        .save(&shot)
        .unwrap();
    let bytes = fs::read(&shot).unwrap();
    let document = json!({
        "schemaVersion": 1,
        "copyright": "2026 Example Studio",
        "contentRights": "DOES_NOT_USE_THIRD_PARTY_CONTENT",
        "ageRating": age_rating(),
        "price": {"baseTerritory": "USA", "customerPrice": "0"},
        "availability": {"allTerritories": false, "territories": ["USA", "IDN"], "availableInNewTerritories": false},
        "iapReviews": [{"iapId": "IAP1", "reviewNote": NOTE,
            "screenshot": {"file": "app-store/review/plus.png", "sha256": plan::hash(&bytes)}}]
    });
    (document, bytes)
}

fn pinned_project(root: &Path, review: &Path) -> AutomationProject {
    let mut p = project(root, review);
    p.app.asc_iap_resource_ids = Some(vec!["IAP1".into()]);
    p
}

fn validated(p: &AutomationProject, document: Value) -> Outcome<submission::Submission> {
    serde_json::from_value::<submission::Document>(document)
        .unwrap()
        .validate(p, &mut input::Inventory::default(), deadline())
}

impl Store {
    fn submission_reply(&self, words: &[&str]) -> Option<Response> {
        let s = self.submission.as_ref()?;
        let ok = |reply: Value| {
            Some(Response {
                code: 0,
                stdout: serde_json::to_vec(&reply).unwrap(),
                stderr: vec![],
            })
        };
        let failed = |stderr: &[u8]| {
            Some(Response {
                code: 1,
                stdout: vec![],
                stderr: stderr.to_vec(),
            })
        };
        match words {
            ["age-rating", "view", "--app-info-id", "I1"] => ok(json!({"data":{
                "type":"ageRatingDeclarations", "id":"AR1",
                "attributes": if s.synced { age_rating() } else { json!({"advertising":null,"violenceCartoonOrFantasy":null}) }
            }})),
            ["pricing", "current", "--app", "123"] if s.synced => {
                ok(json!({"appId":"123","baseTerritory":"USA","customerPrice":"0.00"}))
            }
            ["pricing", "current", "--app", "123"] => {
                failed(br#"{"schema_version":1,"error":{"exit_code":1,"http_status":404}}"#)
            }
            ["pricing", "availability", "view", "--app", "123"] => match &s.availability {
                None => failed(
                    b"Error: App 123 has no availability configured yet; create it with: asc pricing availability create\n",
                ),
                Some((new_territories, _)) => ok(json!({"data":{
                    "type":"appAvailabilities", "id":"AV1",
                    "attributes":{"availableInNewTerritories":new_territories}
                }})),
            },
            [
                "pricing",
                "availability",
                "territory-availabilities",
                "--app",
                "123",
                "--paginate",
            ] => {
                let rows: Vec<_> = s.availability.as_ref().unwrap().1.iter().map(|(code, available)| json!({
                    "type":"territoryAvailabilities", "id":format!("TA-{code}"),
                    "attributes":{"available":available},
                    "relationships":{"territory":link("territories", code)}
                })).collect();
                ok(json!({"data":rows}))
            }
            ["iap", "list", "--app", "123", "--paginate"] => {
                ok(json!({"data":[{"type":"inAppPurchases","id":"IAP1"}]}))
            }
            [
                "iap",
                "view",
                "--id",
                "IAP1",
                "--include",
                "appStoreReviewScreenshot",
            ] => ok(json!({"data":{
                "type":"inAppPurchases", "id":"IAP1",
                "attributes":{"reviewNote": if s.synced { json!(NOTE) } else { Value::Null }},
                "relationships":{"appStoreReviewScreenshot": if s.synced {
                    link("inAppPurchaseAppStoreReviewScreenshots", "SHOT1")
                } else { json!({"data":null}) }}
            }})),
            [
                "iap",
                "review-screenshots",
                "view",
                "--screenshot-id",
                "SHOT1",
            ] => ok(json!({"data":{
                "type":"inAppPurchaseAppStoreReviewScreenshots", "id":"SHOT1",
                "attributes":{"sourceFileChecksum":s.md5, "fileSize":s.bytes,
                    "assetDeliveryState":{"state":"COMPLETE"}, "imageAsset":{"width":640,"height":920}}
            }})),
            _ => None,
        }
    }
}

fn link(kind: &str, id: &str) -> Value {
    json!({"data":{"type":kind, "id":id}})
}

impl Transport for Store {
    fn call(&mut self, mutate: bool, args: &[&OsStr], _: Deadline) -> Outcome<Response> {
        let words = args.iter().map(|s| s.to_str().unwrap()).collect::<Vec<_>>();
        assert!(!words.iter().any(|s| matches!(
            *s,
            "submit" | "delete" | "--confirm" | "--replace" | "--publish-start"
        )));
        if !mutate && let Some(response) = self.submission_reply(&words) {
            return Ok(response);
        }
        let synced = self.submission.as_ref().is_some_and(|s| s.synced);
        if mutate {
            assert_eq!(
                words,
                [
                    "localizations",
                    "update",
                    "--app",
                    "123",
                    "--id",
                    "L1",
                    "--keywords",
                    "notebook,writing"
                ]
            );
            self.writes += 1;
            self.updated = !self.ambiguous;
            return Err(Failed::new("timeout", "Lost response"));
        }
        let app = link("apps", "123");
        let mut version = json!({"type":"appStoreVersions", "id":"V1", "attributes":{"platform":"IOS", "versionString":if self.conflict {"1.1"} else {"1.0"}, "releaseType":"MANUAL", "appVersionState":"PREPARE_FOR_SUBMISSION"}, "relationships":{"app":app,"appStoreReviewDetail":link("appStoreReviewDetails", "R1")}});
        if synced {
            version["attributes"]["copyright"] = json!("2026 Example Studio");
        }
        let (mut name, mut copy) = localized();
        name["locale"] = json!("en-US");
        copy["locale"] = json!("en-US");
        if !self.updated {
            copy["keywords"] = json!("notebook");
        }
        let reply = match words.as_slice() {
            ["apps", "list", ..] => {
                json!({"data":[{"type":"apps","id":"123","attributes":{"bundleId":"com.example.notes"}}]})
            }
            ["bundle-ids", "list", ..] => {
                json!({"data":[{"type":"bundleIds","id":"B","attributes":{"identifier":"com.example.notes","platform":"IOS","seedId":"EXAMPLETEAM"},"relationships":{"app":app}}]})
            }
            ["versions", "list", ..] => json!({"data":[version]}),
            ["api", "GET", "/v1/appStoreVersions/V1/relationships/build"] => json!({"data":null}),
            ["versions", "view", ..] => json!({"data":version}),
            ["localizations", "supported-locales", "--version", "V1"] => {
                json!({"versionId":"V1","locales":[{"locale":"en-US"}]})
            }
            ["apps", "view", ..] => {
                let rights = if synced {
                    json!("DOES_NOT_USE_THIRD_PARTY_CONTENT")
                } else {
                    Value::Null
                };
                json!({"data":{"type":"apps","id":"123","attributes":{"bundleId":"com.example.notes","primaryLocale":"en-US","contentRightsDeclaration":rights}}})
            }
            ["apps", "info", "list", ..] => {
                json!({"data":[{"type":"appInfos","id":"I1","attributes":{"state":"PREPARE_FOR_SUBMISSION"},"relationships":{"app":app,"primaryCategory":link("appCategories", "PRODUCTIVITY")}}]})
            }
            ["categories", "list", ..] => {
                json!({"data":[{"type":"appCategories","id":"PRODUCTIVITY"}]})
            }
            ["localizations", "list", "--app", ..] => {
                json!({"data":[{"type":"appInfoLocalizations","id":"N1","attributes":name}]})
            }
            ["localizations", "list", "--version", ..] => {
                let mut items = vec![
                    json!({"type":"appStoreVersionLocalizations","id":"L1","attributes":copy,"relationships":{"appStoreVersion":link("appStoreVersions","V1")}}),
                    json!({"type":"appStoreVersionLocalizations","id":"L2","attributes":{"locale":"es-ES"},"relationships":{"appStoreVersion":link("appStoreVersions","V1")}}),
                ];
                if self.reversed {
                    items.reverse();
                }
                json!({"data":items})
            }
            ["review", "details-for-version", "--version-id", "V1"] => {
                json!({"data":{"type":"appStoreReviewDetails","id":"R1","attributes":{"demoAccountRequired":false,"notes":"PRIVATE_SENTINEL"}}})
            }
            [
                "localizations",
                "screenshot-sets",
                "list",
                "--localization-id",
                "L1",
                "--paginate",
            ] => {
                json!({"data":[{"type":"appScreenshotSets", "id":"S", "attributes":{"screenshotDisplayType":"APP_IPHONE_61"}}]})
            }
            ["screenshots", "list", "--set-id", "S", "--paginate"] => {
                self.screenshots.clone().unwrap()
            }
            ["app-events", "list", "--app", "123", "--paginate"] if self.event => {
                json!({"data":[]})
            }
            other => panic!("Unexpected ASC call {other:?}"),
        };
        Ok(Response {
            code: 0,
            stdout: serde_json::to_vec(&reply).unwrap(),
            stderr: vec![],
        })
    }
}

fn target() -> Target {
    Target {
        app: "123".into(),
        team: "EXAMPLETEAM".into(),
        identity: Identity {
            bundle_id: "com.example.notes".into(),
            version: "1.0".into(),
            build_number: "1".into(),
            platform: Platform::Ios,
        },
    }
}

fn content() -> input::Inputs {
    let (name, text) = localized();
    input::Inputs {
        primary: "en-US".into(),
        categories: BTreeMap::from([("primaryCategory".into(), json!("PRODUCTIVITY"))]),
        review: BTreeMap::from([("notes".into(), json!("PRIVATE_SENTINEL"))]),
        locales: BTreeMap::from([(
            "en-US".into(),
            (
                serde_json::from_value(name).unwrap(),
                serde_json::from_value(text).unwrap(),
            ),
        )]),
        ..Default::default()
    }
}

#[test]
fn diff_is_stable_and_only_scoped_updates_are_reconciled_after_lost_responses() {
    let target = target();
    let input = content();
    for ambiguous in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let mut host = plan::host().unwrap();
        host.home = tmp.path().canonicalize().unwrap();
        let root = host.home.join("app");
        fs::create_dir(&root).unwrap();
        let mut asc = Asc(Store {
            ambiguous,
            ..Default::default()
        });
        let session = remote::Session {
            host: &host,
            root: &root,
            target: &target,
            input: &input,
            deadline: deadline(),
        };
        let scan = remote::inspect(&mut asc, &target, &input, deadline()).unwrap();
        let digest = plan::digest(&scan.changes).unwrap();
        assert!(
            !serde_json::to_string(&scan.changes)
                .unwrap()
                .contains("PRIVATE_SENTINEL")
        );
        asc.0.reversed = true;
        let again = remote::inspect(&mut asc, &target, &input, deadline()).unwrap();
        assert_eq!(digest, plan::digest(&again.changes).unwrap());
        assert_eq!(asc.0.writes, 0);
        let mut r = ResultFields {
            changes: scan.changes,
            ..Default::default()
        };
        let outcome = session.reconcile(&mut asc, &scan.version, &mut r, None);
        if ambiguous {
            assert_eq!(outcome.unwrap_err().code, "mutation_unresolved");
            assert!(
                session
                    .reconcile(&mut asc, &scan.version, &mut r, None)
                    .is_err()
            );
        } else {
            outcome.unwrap();
            assert!(
                remote::inspect(&mut asc, &target, &input, deadline())
                    .unwrap()
                    .changes
                    .is_empty()
            );
        }
        assert_eq!(asc.0.writes, 1);
        asc.0.conflict = true;
        assert!(remote::inspect(&mut asc, &target, &input, deadline()).is_err());
    }
}

#[test]
fn only_a_verified_screenshot_prefix_allows_an_append() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let p = project(&root, &root.join("unused"));
    let mut files = vec![];
    let mut shots = vec![];
    for n in 1..=2u8 {
        let path = root.join(format!("{n}.png"));
        ImageBuffer::from_pixel(1179, 2556, Rgb([n, 24, 48]))
            .save(&path)
            .unwrap();
        let bytes = fs::read(&path).unwrap();
        files.push(json!({"file":format!("{n}.png"),"sha256":plan::hash(&bytes),"ordinal":n}));
        use md5::{Digest, Md5};
        shots.push(json!({"type":"appScreenshots", "id":n.to_string(), "attributes":{"sourceFileChecksum":crate::archive_fs::hex(&Md5::digest(&bytes)), "fileSize":bytes.len(), "assetDeliveryState":{"state":"COMPLETE"}, "imageAsset":{"width":1179,"height":2556}}}));
    }
    fs::create_dir(root.join("screens")).unwrap();
    for n in 1..=2 {
        fs::rename(
            root.join(format!("{n}.png")),
            root.join(format!("screens/{n}.png")),
        )
        .unwrap();
    }
    let manifest: media::Manifest = serde_json::from_value(json!({"app":"Field Notes", "bundleId":"com.example.notes", "ascAppId":"123", "version":"1.0", "build":1,
        "candidateSource":"a".repeat(40), "locale":"en-US", "design":{"approval":"artwork reference"},
        "screenshots":{"phone":{"directory":"screens", "cliDeviceType":"IPHONE_61", "ascDisplayType":"APP_IPHONE_61", "width":1179, "height":2556, "files":files}}})).unwrap();
    let mut input = content();
    input.assets.insert(
        "en-US".into(),
        manifest
            .validate(&p, &mut input::Inventory::default(), deadline())
            .unwrap(),
    );
    let mut asc = Asc(Store {
        updated: true,
        screenshots: Some(json!({"data":[shots[0]]})),
        ..Default::default()
    });
    let scan = remote::inspect(&mut asc, &target(), &input, deadline()).unwrap();
    let actions = serde_json::to_value(scan.changes).unwrap();
    assert_eq!(actions[0]["operation"], "append");
    assert_eq!(actions[0]["fields"], json!([files[1]["sha256"]]));
    asc.0.screenshots = Some(json!({"data":shots}));
    assert!(
        remote::inspect(&mut asc, &target(), &input, deadline())
            .unwrap()
            .changes
            .is_empty()
    );
    shots.reverse();
    asc.0.screenshots = Some(json!({"data":shots}));
    assert!(remote::inspect(&mut asc, &target(), &input, deadline()).is_err());
    assert_eq!(asc.0.writes, 0);
}

#[test]
fn submission_fields_plan_exact_writes_then_verify() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let p = pinned_project(&root, &root.join("unused"));
    let (document, bytes) = submission_document(&root);
    let mut inventory = input::Inventory::default();
    let mut input = content();
    input.submission = Some(
        serde_json::from_value::<submission::Document>(document)
            .unwrap()
            .validate(&p, &mut inventory, deadline())
            .unwrap(),
    );
    assert_eq!(
        inventory.submission,
        [
            "copyright",
            "contentRights",
            "ageRating",
            "price",
            "availability",
            "iapReviews"
        ]
    );
    use md5::{Digest, Md5};
    let mut asc = Asc(Store {
        updated: true,
        submission: Some(SubmissionState {
            md5: crate::archive_fs::hex(&Md5::digest(&bytes)),
            bytes: bytes.len(),
            ..Default::default()
        }),
        ..Default::default()
    });
    let scan = remote::inspect(&mut asc, &target(), &input, deadline()).unwrap();
    let diff = serde_json::to_value(&scan.changes).unwrap();
    let selectors: Vec<_> = diff
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["selector"].as_str().unwrap())
        .collect();
    assert_eq!(
        selectors,
        [
            "copyright",
            "content-rights",
            "age-rating",
            "price",
            "availability",
            "iap-review-note:IAP1",
            "iap-review-screenshot:IAP1"
        ]
    );
    let args: Vec<_> = scan.changes.iter().map(remote::Change::args).collect();
    assert_eq!(
        args[0],
        [
            "versions",
            "update",
            "--app",
            "123",
            "--version-id",
            "V1",
            "--copyright",
            "2026 Example Studio"
        ]
    );
    assert_eq!(
        args[1],
        [
            "apps",
            "update",
            "--id",
            "123",
            "--content-rights",
            "DOES_NOT_USE_THIRD_PARTY_CONTENT"
        ]
    );
    assert_eq!(
        args[2][..6],
        ["age-rating", "edit", "--app", "123", "--app-info-id", "I1"]
    );
    assert_eq!(args[2].len(), 6 + 26 * 2, "every required rating is set");
    for pair in [
        ["--advertising", "false"],
        ["--violence-cartoon", "NONE"],
        ["--violence-realistic-graphic", "NONE"],
        ["--user-generated-content", "false"],
    ] {
        assert!(args[2].windows(2).any(|w| w == pair), "{pair:?}");
    }
    assert_eq!(
        args[3],
        [
            "pricing",
            "schedule",
            "create",
            "--app",
            "123",
            "--base-territory",
            "USA",
            "--free"
        ]
    );
    assert_eq!(
        args[4],
        [
            "pricing",
            "availability",
            "create",
            "--app",
            "123",
            "--territory",
            "IDN,USA",
            "--available",
            "true",
            "--available-in-new-territories",
            "false"
        ]
    );
    assert_eq!(
        args[5],
        ["iap", "update", "--id", "IAP1", "--review-note", NOTE]
    );
    assert_eq!(
        args[6],
        [
            "iap",
            "review-screenshots",
            "create",
            "--iap-id",
            "IAP1",
            "--file"
        ]
    );
    assert_eq!(diff[3]["operation"], "replace");
    assert_eq!(diff[6]["operation"], "upload");
    let state = asc.0.submission.as_mut().unwrap();
    state.synced = true;
    state.availability = Some((false, vec![("USA", true), ("IDN", true), ("GBR", false)]));
    let scan = remote::inspect(&mut asc, &target(), &input, deadline()).unwrap();
    assert!(scan.changes.is_empty());
    for selector in [
        "copyright",
        "content-rights",
        "age-rating",
        "price",
        "availability",
        "availability:enable",
        "availability:disable",
        "iap-review-note:IAP1",
        "iap-review-screenshot:IAP1",
    ] {
        assert!(scan.verified.contains_key(selector), "{selector}");
    }
    assert_eq!(scan.verified["iap-review-screenshot:IAP1"], ["SHOT1"]);
    asc.0.submission.as_mut().unwrap().md5 = "other".into();
    assert_eq!(
        remote::inspect(&mut asc, &target(), &input, deadline())
            .err()
            .unwrap()
            .code,
        "metadata_asset_conflict",
        "an existing review screenshot is never replaced"
    );
    assert_eq!(asc.0.writes, 0);
}

#[test]
fn availability_edit_splits_enable_and_disable_and_rejects_policy_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let p = pinned_project(&root, &root.join("unused"));
    let mut input = content();
    input.submission = Some(
        validated(
            &p,
            json!({"schemaVersion":1, "availability":{"allTerritories":false, "territories":["USA","IDN"], "availableInNewTerritories":false}}),
        )
        .unwrap(),
    );
    let mut asc = Asc(Store {
        updated: true,
        submission: Some(SubmissionState {
            availability: Some((
                false,
                vec![("USA", false), ("IDN", true), ("JPN", true), ("GBR", true)],
            )),
            ..Default::default()
        }),
        ..Default::default()
    });
    let scan = remote::inspect(&mut asc, &target(), &input, deadline()).unwrap();
    let diff = serde_json::to_value(&scan.changes).unwrap();
    assert_eq!(diff[0]["selector"], "availability:enable");
    assert_eq!(diff[1]["selector"], "availability:disable");
    assert_eq!(scan.changes.len(), 2);
    let edit = |territories: &str, available: &str| {
        [
            "pricing",
            "availability",
            "edit",
            "--app",
            "123",
            "--territory",
            territories,
            "--available",
            available,
        ]
        .map(String::from)
    };
    assert_eq!(scan.changes[0].args(), edit("USA", "true"));
    assert_eq!(scan.changes[1].args(), edit("GBR,JPN", "false"));
    assert_eq!(diff[0]["resource_id"], "AV1");
    asc.0.submission.as_mut().unwrap().availability = Some((true, vec![("USA", true)]));
    assert_eq!(
        remote::inspect(&mut asc, &target(), &input, deadline())
            .err()
            .unwrap()
            .code,
        "availability_policy_conflict"
    );
    asc.0.submission.as_mut().unwrap().availability = Some((false, vec![("USA", true)]));
    assert_eq!(
        remote::inspect(&mut asc, &target(), &input, deadline())
            .err()
            .unwrap()
            .code,
        "metadata_invalid",
        "a territory ASC does not list is rejected"
    );
}

#[test]
fn submission_input_rejects_unsafe_declarations() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let root = home.join("project");
    let private = home.join("review.json");
    file(
        &private,
        &json!({"contactFirstName":"Ada", "contactLastName":"Reviewer", "contactEmail":"review@example.org", "contactPhone":"+1 408 555 0100", "demoAccountRequired":false}),
    );
    fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
    let p = pinned_project(&root, &private);
    let (valid, _) = submission_document(&root);
    let path = root.join(submission::PATH);
    let collect = |document: &Value| {
        file(&path, document);
        let mut r = ResultFields::default();
        input::collect(&p, deadline(), None, &mut r)
            .map(|inputs| (inputs.submission.is_some(), r.inventory.submission.len()))
            .map_err(|e| e.code)
    };
    assert_eq!(collect(&valid), Ok((true, 6)));
    let mut cases: Vec<(Value, &str)> = Vec::new();
    let mut with = |pointer: &str, value: Value, code| {
        let mut document = valid.clone();
        *document.pointer_mut(pointer).unwrap() = value;
        cases.push((document, code));
    };
    with("/ageRating/advertising", json!("NONE"), "metadata_invalid");
    with("/ageRating/socialMedia", json!(true), "metadata_invalid");
    with("/price/customerPrice", json!("1.999"), "metadata_invalid");
    with("/price/baseTerritory", json!("US"), "metadata_invalid");
    with(
        "/availability/allTerritories",
        json!(true),
        "metadata_invalid",
    );
    with("/contentRights", json!("UNKNOWN"), "metadata_invalid");
    with("/iapReviews/0/iapId", json!("IAP2"), "iap_unpinned");
    with(
        "/iapReviews/0/screenshot/sha256",
        json!("0".repeat(64)),
        "metadata_invalid",
    );
    with(
        "/iapReviews/0/screenshot/file",
        json!("../plus.png"),
        "metadata_invalid",
    );
    let mut unknown = valid.clone();
    unknown["ageRating"]["ageRatingOverride"] = json!("NONE");
    cases.push((unknown, "metadata_invalid"));
    let mut missing = valid.clone();
    missing["ageRating"]
        .as_object_mut()
        .unwrap()
        .remove("lootBox");
    cases.push((missing, "metadata_invalid"));
    let mut extra = valid.clone();
    extra["publish"] = json!(true);
    cases.push((extra, "metadata_invalid"));
    for (document, code) in &cases {
        assert_eq!(collect(document), Err(*code), "{document}");
    }
    fs::remove_file(&path).unwrap();
    let mut r = ResultFields::default();
    assert!(
        input::collect(&p, deadline(), None, &mut r)
            .unwrap()
            .submission
            .is_none(),
        "SUBMISSION.json is optional"
    );
}

/// The owner's Apple web session for App Privacy; `adds` are tuples ASC still lacks.
#[derive(Default)]
struct FakePrivacy {
    adds: Vec<Value>,
    deletes: Vec<Value>,
    published: bool,
    lose_apply: bool,
    staged: Vec<u8>,
    calls: Vec<&'static str>,
}

const STAGED: &str = "/private/tmp/fixture/app-privacy.json";

impl PrivacyWeb for FakePrivacy {
    fn read(&mut self, args: &[&str]) -> Outcome<Value> {
        match args {
            [
                "web",
                "privacy",
                "pull",
                "--app",
                "123",
                "--public-provider-id",
                "EXAMPLETEAM",
                "--output",
                "json",
            ] => {
                self.calls.push("pull");
                Ok(json!({"appId":"123", "unrepresentableCount":0,
                    "publishState":{"published":self.published, "publishedKnown":true},
                    "declaration":{"schemaVersion":1, "dataUsages":[]}}))
            }
            [
                "web",
                "privacy",
                "plan",
                "--app",
                "123",
                "--file",
                STAGED,
                "--public-provider-id",
                "EXAMPLETEAM",
                "--output",
                "json",
            ] => {
                self.calls.push("plan");
                Ok(json!({"appId":"123", "adds":self.adds, "deletes":self.deletes}))
            }
            other => panic!("Unexpected App Privacy read {other:?}"),
        }
    }

    fn write(&mut self, args: &[&str]) -> Outcome<Value> {
        match args {
            [
                "web",
                "privacy",
                "apply",
                "--app",
                "123",
                "--file",
                STAGED,
                "--public-provider-id",
                "EXAMPLETEAM",
                "--output",
                "json",
            ] => {
                self.calls.push("apply");
                if !self.lose_apply {
                    self.adds.clear();
                }
                Err(Failed::new("timeout", "Lost write response"))
            }
            [
                "web",
                "privacy",
                "publish",
                "--app",
                "123",
                "--confirm",
                "--public-provider-id",
                "EXAMPLETEAM",
                "--output",
                "json",
            ] => {
                self.calls.push("publish");
                self.published = true;
                Ok(json!({"published":true}))
            }
            other => panic!("Unexpected App Privacy write {other:?}"),
        }
    }

    fn stage(&mut self, bytes: &[u8]) -> Outcome<String> {
        self.staged = bytes.to_vec();
        Ok(STAGED.into())
    }
}

#[test]
fn app_privacy_publishes_once_and_refuses_deletes() {
    let declaration =
        br#"{"schemaVersion":1,"dataUsages":[{"category":"EMAIL_ADDRESS","purposes":["APP_FUNCTIONALITY"],"dataProtections":["DATA_LINKED_TO_YOU"]}]}"#;
    let tuple = json!({"category":"EMAIL_ADDRESS","purpose":"APP_FUNCTIONALITY","dataProtection":"DATA_LINKED_TO_YOU"});
    let target = target();
    let input = input::Inputs {
        privacy: Some(declaration.to_vec()),
        ..Default::default()
    };
    let run = |web: &mut FakePrivacy| {
        let tmp = tempfile::tempdir().unwrap();
        let mut host = plan::host().unwrap();
        host.home = tmp.path().canonicalize().unwrap();
        let root = host.home.join("app");
        fs::create_dir(&root).unwrap();
        let change = remote::privacy::discover(web, &target, declaration)
            .unwrap()
            .unwrap();
        let args = change.args().to_vec();
        let fields = serde_json::to_value(&change).unwrap()["fields"].clone();
        web.calls.clear();
        let session = remote::Session {
            host: &host,
            root: &root,
            target: &target,
            input: &input,
            deadline: deadline(),
        };
        let mut result = ResultFields {
            changes: vec![change],
            ..Default::default()
        };
        let outcome = session
            .reconcile(&mut Asc(Store::default()), "V1", &mut result, Some(web))
            .map_err(|e| e.code);
        (args, fields, outcome, result.verified)
    };
    let mut web = FakePrivacy {
        adds: vec![tuple.clone()],
        ..Default::default()
    };
    let (args, fields, outcome, verified) = run(&mut web);
    assert_eq!(args, ["apply"]);
    assert_eq!(fields, json!(["dataUsages", "published"]));
    assert_eq!(outcome, Ok(()));
    assert_eq!(verified[remote::privacy::SELECTOR], ["123"]);
    assert_eq!(
        web.calls,
        ["pull", "plan", "apply", "pull", "publish", "pull", "plan"],
        "one write each, then one read-back"
    );
    assert_eq!(web.staged, declaration);
    assert!(
        remote::privacy::discover(&mut web, &target, declaration)
            .unwrap()
            .is_none()
    );
    let mut lost = FakePrivacy {
        adds: vec![tuple.clone()],
        lose_apply: true,
        ..Default::default()
    };
    let (_, _, outcome, _) = run(&mut lost);
    assert_eq!(outcome, Err("mutation_unresolved"));
    assert_eq!(
        lost.calls.iter().filter(|c| **c == "apply").count(),
        1,
        "a lost apply is never replayed"
    );
    let mut deletes = FakePrivacy {
        deletes: vec![tuple],
        published: true,
        ..Default::default()
    };
    assert_eq!(
        remote::privacy::discover(&mut deletes, &target, declaration)
            .err()
            .unwrap()
            .code,
        "app_privacy_deletes"
    );
    let mut unpublished = FakePrivacy::default();
    let change = remote::privacy::discover(&mut unpublished, &target, declaration)
        .unwrap()
        .unwrap();
    assert_eq!(change.args(), ["publish"]);
}

struct DraftTransport {
    store: Store,
    created: bool,
}

impl Transport for DraftTransport {
    fn call(&mut self, mutate: bool, args: &[&OsStr], d: Deadline) -> Outcome<Response> {
        let words: Vec<_> = args.iter().map(|s| s.to_str().unwrap()).collect();
        let reply = match words.as_slice() {
            [
                "app-events",
                "create",
                "--app",
                "123",
                "--event-type",
                "CHALLENGE",
                "--deep-link",
                "notes://launch",
                "--primary-locale",
                "en-US",
                "--name",
                "Spring",
            ] => {
                assert!(mutate && !self.created);
                self.created = true;
                return Err(Failed::new("timeout", "Lost write response"));
            }
            ["app-events", "list", "--app", "123", "--paginate"] if self.created => {
                assert!(!mutate);
                json!({"data":[{"type":"appEvents","id":"E1","attributes":{"referenceName":"Spring","badge":"CHALLENGE","eventState":"DRAFT","deepLink":"notes://launch","primaryLocale":"en-US"}}]})
            }
            [
                "app-events",
                "localizations",
                "list",
                "--event-id",
                "E1",
                "--include",
                "appEvent",
                "--paginate",
            ] => {
                assert!(!mutate);
                json!({"data":[]})
            }
            _ => return self.store.call(mutate, args, d),
        };
        Ok(Response {
            code: 0,
            stdout: serde_json::to_vec(&reply).unwrap(),
            stderr: vec![],
        })
    }
}

#[test]
fn draft_selector_is_separate_from_storefront_changes() {
    let mut asc = Asc(Store {
        event: true,
        ..Default::default()
    });
    let mut input = input::Inputs::default();
    let event = input::Event {
        key: "launch".into(),
        reference_name: "Spring".into(),
        badge: "CHALLENGE".into(),
        deep_link: "notes://launch".into(),
        primary_locale: "en-US".into(),
        localizations: BTreeMap::from([("en-US".into(), BTreeMap::new())]),
    };
    let art = media::EventAssets {
        key: event.key.clone(),
        deep_link: event.deep_link.clone(),
        id: None,
        localization_id: None,
        images: Default::default(),
    };
    input.assets.insert(
        "en-US".into(),
        media::Assets {
            event: Some(art),
            ..Default::default()
        },
    );
    input.event = Some(event);
    input
        .event
        .as_mut()
        .unwrap()
        .localizations
        .get_mut("en-US")
        .unwrap()
        .insert("name".into(), json!("Spring Notes"));
    let plan = remote::inspect(&mut asc, &target(), &input, deadline()).unwrap();
    let diff = serde_json::to_value(&plan.changes).unwrap();
    // A newly observed parent must not authorize writing its children.
    let tmp = tempfile::tempdir().unwrap();
    let mut host = plan::host().unwrap();
    host.home = tmp.path().canonicalize().unwrap();
    let root = host.home.join("app");
    fs::create_dir(&root).unwrap();
    let target = target();
    let session = remote::Session {
        host: &host,
        root: &root,
        target: &target,
        input: &input,
        deadline: deadline(),
    };
    let mut transport = Asc(DraftTransport {
        store: Store {
            event: true,
            ..Default::default()
        },
        created: false,
    });
    let mut result = ResultFields {
        changes: plan.changes,
        ..Default::default()
    };
    assert_eq!(
        session
            .reconcile(&mut transport, &plan.version, &mut result, None)
            .unwrap_err()
            .code,
        "metadata_replan"
    );
    assert_eq!(result.verified["event:launch"], ["E1"]);
    assert_eq!(diff[0]["selector"], "event:launch");
    assert_eq!(
        diff[0]["fields"],
        json!(["badge", "deepLink", "primaryLocale", "referenceName"])
    );
    assert_eq!(asc.0.writes, 0);
}
