use super::*;
use crate::config::{Integration, Selection};
use image::{Rgb, RgbImage};
use serde_json::{Value, json};
use std::{
    os::unix::fs::symlink,
    time::{Duration, Instant},
};

fn deadline() -> Deadline {
    Deadline(Instant::now() + Duration::from_secs(10))
}

struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    p: AutomationProject,
    plan: Value,
    source: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join("app");
        fs::create_dir_all(root.join("creative")).unwrap();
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
                build_number="42"
            "#,
            )
            .unwrap(),
            app: toml::from_str("bundle_id='org.example.orchard'\nprimary_locale='en-US'").unwrap(),
            studio: Default::default(),
            integrations: std::array::from_fn(|_| Integration {
                selection: Selection::Enabled,
                binding: None,
                id: None,
                conflict: false,
            }),
        };
        let source = root.join("creative/home.png");
        RgbImage::from_pixel(1179, 2556, Rgb([162, 72, 40]))
            .save(&source)
            .unwrap();
        let mut plan: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/assets-approved.json"))
                .unwrap();
        plan["assets"][0]["sha256"] = json!(plan::hash(&fs::read(&source).unwrap()));
        Self {
            _temp: temp,
            home,
            p,
            plan,
            source,
        }
    }

    fn run(&self, output: Option<&Path>) -> (Outcome<Option<PathBuf>>, ResultFields) {
        let plan = Path::new("approved.json");
        fs::write(
            self.p.root.join(plan),
            serde_json::to_vec(&self.plan).unwrap(),
        )
        .unwrap();
        let mut result = ResultFields::default();
        let paths = run(&self.p, plan, output, deadline(), &mut result);
        (paths, result)
    }
}

#[test]
fn audit_is_read_only_and_exports_identical_bytes_with_a_reproducible_receipt() {
    let fixture = Fixture::new();
    let original = fs::read(&fixture.source).unwrap();
    let original_metadata = fixture.source.metadata().unwrap();
    let (checked, audited) = fixture.run(None);
    assert_eq!(checked.unwrap(), None);
    assert_eq!(audited.writes, "none_persisted");
    assert_eq!(fs::read_dir(&fixture.home).unwrap().count(), 1);
    assert_eq!(
        fixture.source.metadata().unwrap().ino(),
        original_metadata.ino()
    );
    assert_eq!(
        fixture.source.metadata().unwrap().mtime(),
        original_metadata.mtime()
    );
    let target = fixture.home.join("package");
    let (export, result) = fixture.run(Some(&target));
    let manifest = export.unwrap().unwrap();
    assert_eq!(manifest, target.join("manifest.json"));
    assert_eq!(result.writes, "new_private_package_only");
    assert_eq!(target.metadata().unwrap().mode() & 0o777, 0o700);
    let png = target.join("en-US-screenshot-iphone-61-01.png");
    assert_eq!(png.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::read(&png).unwrap(), original);
    assert_eq!(fs::read(&fixture.source).unwrap(), original);
    let receipt_bytes = fs::read(&manifest).unwrap();
    let receipt: Value = serde_json::from_slice(&receipt_bytes).unwrap();
    assert_eq!(
        receipt,
        json!({
            "schema_version":1,"bundle_id":"org.example.orchard","version":"1.0","build_number":"42",
            "approval":"Fixture design review 014","source_revision":"abcdef0123456789abcdef0123456789abcdef01",
            "source_directory":"creative","source_manifest":"approved.json",
            "source_manifest_sha256":plan::hash(&fs::read(fixture.p.root.join("approved.json")).unwrap()),
            "locales":["en-US"],"disposition":"creative_review_required",
            "files":[{"locale":"en-US","kind":"SCREENSHOT","device":"IPHONE_61","asc_display_type":"APP_IPHONE_61","subject":null,
                "ordinal":1,"source":"home.png","width":1179,"height":2556,"sha256":plan::hash(&original),"transform":"copy",
                "output":"en-US-screenshot-iphone-61-01.png","output_sha256":plan::hash(&original),"bytes":original.len(),"delivery":"asc_screenshot"}]
        })
    );
    let duplicate = fixture.home.join("different-output");
    let second_receipt = fixture.run(Some(&duplicate)).0.unwrap().unwrap();
    assert_eq!(fs::read(second_receipt).unwrap(), receipt_bytes);
    assert_eq!(
        fixture.run(Some(&target)).0.unwrap_err().code,
        "asset_output_unsafe"
    );
    assert_eq!(fs::read(&manifest).unwrap(), receipt_bytes);
    assert_eq!(fs::read(&png).unwrap(), original);
}

#[test]
fn incomplete_or_mislabeled_inputs_leave_no_package() {
    let mut fixture = Fixture::new();
    fixture.plan["locales"] = json!(["en-US", "id"]);
    let assets = fixture.plan["assets"].as_array_mut().unwrap();
    let mut id = assets[0].clone();
    id["locale"] = json!("id");
    id["source"] = json!("id.png");
    assets.push(id);
    let mut malformed = assets[0].clone();
    malformed["source"] = json!("malformed.png");
    malformed["ordinal"] = json!(2);
    malformed["sha256"] = json!(plan::hash(b"not encoded PNG bytes"));
    assets.push(malformed);
    let mut undersized = assets[0].clone();
    undersized["source"] = json!("small.png");
    undersized["ordinal"] = json!(3);
    undersized["sha256"] = json!(plan::hash(b"different from the fixture image"));
    assets.push(undersized);
    let mut mislabeled = assets[0].clone();
    mislabeled["source"] = json!("device.png");
    mislabeled["asc_display_type"] = json!("APP_IPHONE_67");
    assets.push(mislabeled);
    let mut duplicate = assets[0].clone();
    duplicate["source"] = json!("repeat.png");
    duplicate["ordinal"] = json!(4);
    assets.push(duplicate);
    let folder = fixture.source.parent().unwrap();
    fs::write(folder.join("malformed.png"), b"not encoded PNG bytes").unwrap();
    RgbImage::from_pixel(10, 12, Rgb([3, 5, 8]))
        .save(folder.join("small.png"))
        .unwrap();
    fs::copy(&fixture.source, folder.join("device.png")).unwrap();
    fs::copy(&fixture.source, folder.join("repeat.png")).unwrap();
    fs::write(folder.join("awaiting-real-capture.png"), b"scratch").unwrap();
    fs::write(folder.join("not-on-plan.png"), b"extra").unwrap();
    symlink(&fixture.source, folder.join("link.png")).unwrap();
    let dest = fixture.home.join("untouched");
    let (export, result) = fixture.run(Some(&dest));
    assert_eq!(export.unwrap_err().code, "asset_findings");
    assert!(!dest.exists());
    assert_eq!(fs::read_dir(&fixture.home).unwrap().count(), 1);
    let codes: BTreeSet<_> = result.findings.iter().map(|finding| finding.code).collect();
    assert_eq!(
        codes,
        BTreeSet::from([
            "missing_file",
            "invalid_image_encoding",
            "undersized_image",
            "unsupported_dimensions_or_device_mapping",
            "duplicate_content_in_set",
            "missing_dynamic_island_screenshot_set",
            "placeholder_filename",
            "unexpected_file",
            "unsafe_file"
        ])
    );
}

#[test]
fn a_destination_created_during_staging_is_never_replaced() {
    let fixture = Fixture::new();
    let out = fixture.home.join("result");
    let stage = Stage::new(&fixture.p.root, &out).unwrap();
    let competing = fixture.home.join("competing");
    fs::create_dir(&competing).unwrap();
    fs::write(competing.join("keep"), b"untouched").unwrap();
    symlink(&competing, &out).unwrap();
    let receipt = Receipt {
        schema_version: 1,
        bundle_id: "org.example.orchard",
        version: "1.0",
        build_number: "42",
        approval: "fixture",
        source_revision: "fixture",
        source_directory: Path::new("creative"),
        source_manifest: Path::new("approved.json"),
        source_manifest_sha256: "fixture",
        locales: &BTreeSet::new(),
        files: &[],
        disposition: "creative_review_required",
    };
    assert_eq!(
        stage.finish(&receipt).unwrap_err().code,
        "asset_output_unsafe"
    );
    assert!(out.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(fs::read(competing.join("keep")).unwrap(), b"untouched");
    assert!(!competing.join("manifest.json").exists());
}
