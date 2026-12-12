use super::*;
use crate::{
    archive::{Identity, Platform},
    config::{Integration, Selection},
    lineage::Lineage,
    logs,
    qa::{Candidate, Capture},
};
use serde_json::json;
use std::time::{Duration, Instant};

fn deadline() -> Deadline {
    Deadline(Instant::now() + Duration::from_secs(10))
}

fn geometry() -> SpecScreen {
    serde_json::from_value(json!({
        "id":"home", "width":10, "height":20, "scale":2, "orientation":"portrait",
        "masks":[{"bounds":{"x":0,"y":0,"width":2,"height":1}, "reason":"System clock"}]
    }))
    .unwrap()
}

#[test]
fn golden_diff_keeps_faint_changes_visible_and_counts_masked_changes() {
    let screen = geometry();
    assert!(valid_masks(&screen));
    let reference = RgbImage::from_pixel(10, 20, Rgb([16, 32, 48]));
    let mut capture = reference.clone();
    let (unchanged, _) = compare(&reference, &capture, &screen.masks, deadline()).unwrap();
    assert_eq!(unchanged.changed_pixels, 0);
    assert_eq!(unchanged.compared_pixels, 198);
    capture.put_pixel(0, 0, Rgb([56, 72, 88]));
    capture.put_pixel(4, 5, Rgb([17, 32, 48]));
    capture.put_pixel(7, 16, Rgb([64, 32, 48]));
    let (metrics, changed) = compare(&reference, &capture, &screen.masks, deadline()).unwrap();
    assert_eq!(
        serde_json::to_value(metrics).unwrap(),
        json!({
            "compared_pixels":198, "changed_pixels":2, "material_changed_pixels":1,
            "masked_pixels":2, "masked_changed_pixels":1, "mean_absolute_channel_delta_milli":82,
            "maximum_channel_delta":48, "regions":[
                {"bounds":{"x":4,"y":5,"width":1,"height":1},"changed_pixels":1},
                {"bounds":{"x":7,"y":16,"width":1,"height":1},"changed_pixels":1}
            ]
        })
    );
    let mut golden = RgbImage::new(10, 20);
    golden.put_pixel(0, 0, Rgb([166, 104, 242]));
    golden.put_pixel(1, 0, Rgb([44, 32, 74]));
    golden.put_pixel(4, 5, Rgb([255, 192, 32]));
    golden.put_pixel(7, 16, Rgb([255, 48, 32]));
    assert_eq!(changed, golden);
}

#[test]
fn broad_overlapping_or_out_of_bounds_masks_are_invalid() {
    let mut spec = geometry();
    spec.masks[0].bounds.width = 10;
    spec.masks[0].bounds.height = 2;
    assert!(!valid_masks(&spec));
    spec.masks[0].bounds.width = 2;
    spec.masks.push(Mask {
        bounds: spec.masks[0].bounds,
        reason: "Duplicate block".into(),
    });
    assert!(!valid_masks(&spec));
    spec.masks.truncate(1);
    spec.masks[0].bounds.x = u32::MAX;
    assert!(!valid_masks(&spec));
}

struct Fixture {
    _temp: tempfile::TempDir,
    host: BuildHost,
    p: AutomationProject,
    path: PathBuf,
    proof: Candidate,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join("app");
        fs::create_dir(&root).unwrap();
        let mut host = plan::host().unwrap();
        host.home = home;
        host.cwd.clone_from(&root);
        let p = AutomationProject {
            root: root.clone(),
            explicit_bundle: None,
            site: None,
            site_expected: false,
            findings: vec![],
            spec: plan::Spec::parse(
                r#"
                schema_version=1
                scope="app"
                [release]
                version="1.0"
                build_number="1"
                [[qa.screens]]
                id="home"
                reference="reference.png"
                required=true
            "#,
            )
            .unwrap(),
            app: toml::from_str("bundle_id='org.example.app'").unwrap(),
            studio: Default::default(),
            integrations: std::array::from_fn(|_| Integration {
                selection: Selection::Enabled,
                binding: None,
                id: None,
                conflict: false,
            }),
        };
        let cache = build::private_cache(&host.home, &root).unwrap();
        let capture_dir = cache.join("screen-fixture");
        fs::create_dir(&capture_dir).unwrap();
        let image = RgbImage::from_pixel(10, 20, Rgb([40, 50, 60]));
        let capture = capture_dir.join("capture.png");
        image.save(&capture).unwrap();
        image.save(root.join("reference.png")).unwrap();
        fs::set_permissions(&capture, fs::Permissions::from_mode(0o600)).unwrap();
        let hash = plan::hash(&fs::read(&capture).unwrap());
        let folder = plan::dir(&host, &root, "qa").unwrap().join("run-test");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        let path = folder.join("candidate.json");
        let proof = Candidate {
            schema_version: 1,
            run_id: "run-test".into(),
            root: root.clone(),
            target: "App".into(),
            scheme: "App".into(),
            configuration: "Debug".into(),
            lineage: Lineage {
                revision: "fixture".into(),
                sha256: plan::hash(b"source"),
            },
            fingerprint: plan::hash(b"configured QA"),
            identity: Identity {
                bundle_id: "org.example.app".into(),
                version: "1.0".into(),
                build_number: "1".into(),
                platform: Platform::Ios,
            },
            product_sha256: plan::hash(b"simulator product"),
            captures: vec![Capture {
                id: "home".into(),
                required: true,
                reference_sha256: Some(hash.clone()),
                capture: Some(capture),
                capture_sha256: Some(hash),
            }],
            results: vec![],
            coverage: logs::Coverage {
                entries: 0,
                crashes: 0,
                unified_log: "verified".into(),
                crash_reports: "checked".into(),
            },
            visual_sha256: None,
        };
        fs::write(root.join("visual.json"), r#"{"schema_version":1,"screens":[{"id":"home","width":10,"height":20,"scale":2,"orientation":"portrait"}]}"#).unwrap();
        Self {
            _temp: temp,
            host,
            p,
            path,
            proof,
        }
    }

    fn run(&self) -> ResultFields {
        operation::save_receipt(&self.path, &self.proof).unwrap();
        let retained = fs::read(&self.path).unwrap();
        let mut report = Report::new("qa");
        let failure = run(
            &self.host,
            &self.p,
            deadline(),
            &mut report,
            &self.path,
            Path::new("visual.json"),
            &["home".into()],
        )
        .unwrap_err();
        assert!(failure.blocked);
        assert_eq!(failure.code, "visual_review_required");
        assert_eq!(fs::read(&self.path).unwrap(), retained);
        assert!(!self.path.with_file_name("visual-report.json").exists());
        report.result.visual_diagnostic.unwrap()
    }
}

#[test]
fn identical_bound_candidate_creates_private_images_without_approving() {
    let fixture = Fixture::new();
    let diagnostic = fixture.run();
    let [screen] = diagnostic.screens.as_slice() else {
        panic!("expected one selected screen")
    };
    assert_eq!(diagnostic.disposition, "review_required");
    assert_eq!(screen.accessibility, "unavailable");
    assert!(screen.issues.is_empty());
    assert_eq!(screen.metrics.as_ref().unwrap().changed_pixels, 0);
    let folder = fs::read_dir(fixture.path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap();
    assert_eq!(
        folder.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    for path in &screen.artifacts {
        assert_eq!(
            folder.join(path).metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let side = image::open(folder.join("home-side-by-side.png"))
        .unwrap()
        .into_rgb8();
    assert_eq!(side, RgbImage::from_pixel(20, 20, Rgb([40, 50, 60])));
}

#[test]
fn wrong_dimensions_missing_capture_and_malformed_reference_never_compare() {
    let mut fixture = Fixture::new();
    fs::write(fixture.p.root.join("visual.json"), r#"{"schema_version":1,"screens":[{"id":"home","width":8,"height":20,"scale":2,"orientation":"portrait"}]}"#).unwrap();
    let diagnostic = fixture.run();
    let screen = &diagnostic.screens[0];
    assert_eq!(
        screen.issues,
        [
            "reference_dimensions_mismatch",
            "capture_dimensions_mismatch"
        ]
    );
    assert!(screen.metrics.is_none());
    fs::remove_file(fixture.proof.captures[0].capture.as_ref().unwrap()).unwrap();
    fs::write(fixture.p.root.join("reference.png"), b"broken PNG").unwrap();
    fixture.proof.captures[0].reference_sha256 = Some(plan::hash(b"broken PNG"));
    let diagnostic = fixture.run();
    assert_eq!(
        diagnostic.screens[0].issues,
        ["reference_invalid", "capture_missing"]
    );
    assert!(diagnostic.screens[0].artifacts.is_empty());
}

#[test]
fn test_reported_clipping_is_separate_from_pixels_and_requires_retained_xcresult() {
    let mut fixture = Fixture::new();
    let result_dir = build::private_cache(&fixture.host.home, &fixture.p.root)
        .unwrap()
        .join("build-v1/fixture-slot/test-fixture/tests.xcresult");
    fs::create_dir_all(&result_dir).unwrap();
    let result_file = result_dir.join("Info.plist");
    fs::write(&result_file, b"immutable simulator result").unwrap();
    fixture.proof.results.push(Batch {
        phase: "primary".into(),
        required: true,
        status: "PASS".into(),
        cases: vec!["AppUITests/HomeTests/testLargerText".into()],
        xcresult: Some(result_dir.clone()),
        sha256: Some(crate::archive_fs::digest_tree(&result_dir, deadline()).unwrap()),
        assertions_sha256: Some(plan::hash(b"validated attached assertions")),
        accessibility: vec![CaseObservation {
            test_id: "AppUITests/HomeTests/testLargerText".into(),
            observations: vec![Observation {
                screen: "home".into(),
                check: AccessibilityCheck::Clipping,
                element: "title".into(),
                detected: true,
            }],
        }],
    });
    fs::write(fixture.p.root.join("approved-icon.svg"), b"approved").unwrap();
    fs::write(fixture.p.root.join("actual-icon.svg"), b"changed").unwrap();
    fs::write(
        fixture.p.root.join("visual.json"),
        serde_json::to_vec(&json!({
            "schema_version":1,"screens":[{"id":"home","width":10,"height":20,"scale":2,
            "orientation":"portrait","custom_assets":[{"id":"icon","reference":"approved-icon.svg",
            "application":"actual-icon.svg","sha256":plan::hash(b"approved")}]}]
        }))
        .unwrap(),
    )
    .unwrap();
    let result = fixture.run();
    let screen = &result.screens[0];
    assert_eq!(screen.comparison, "unchanged_samples");
    assert_eq!(screen.accessibility, "finding_reported_by_ui_test");
    assert!(screen.issues.contains(&"app_asset_digest_mismatch"));
    assert!(
        screen
            .issues
            .contains(&"test_reported_clipping_or_overflow")
    );
    fs::write(result_file, b"changed result tree").unwrap();
    let result = fixture.run();
    assert_eq!(result.screens[0].accessibility, "unavailable");
    assert!(result.screens[0].ui_tests.is_empty());
}
