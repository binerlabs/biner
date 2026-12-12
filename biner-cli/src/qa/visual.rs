use super::{
    Batch, Candidate, ResultFields as QaFields, Screen, capture_path, digest, read_candidate,
    stale, verified_batch,
};
use crate::{
    build::{self, BuildHost},
    config::AutomationProject,
    metadata::{
        LocalError,
        media::{MAX_IMAGE_BYTES, image_reader},
        read_identified,
    },
    operation::{self, Deadline, Failed, Outcome, Report},
    plan,
};
use image::{
    DynamicImage, GenericImage, GenericImageView, ImageDecoder, ImageFormat, Rgb, RgbImage,
    metadata::Orientation,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufWriter, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const MAX_AXIS: u32 = 4096;
const MAX_SPEC: u64 = 64 * 1024;
const MAX_ASSET_CHECKS: usize = 16;
const REGION_GRID: u32 = 16;
// Exact changes are always reported. This second metric separates larger sample differences
// from the small per-channel variations common near rasterized borders.
const MATERIAL_DELTA: u8 = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    schema_version: u8,
    screens: Vec<SpecScreen>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecScreen {
    id: String,
    width: u32,
    height: u32,
    scale: u8,
    orientation: DeviceOrientation,
    #[serde(default)]
    masks: Vec<Mask>,
    #[serde(default)]
    custom_assets: Vec<DeclaredAsset>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DeviceOrientation {
    Portrait,
    Landscape,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Rect {
    fn includes(self, x: u32, y: u32) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }

    fn intersects(self, other: Self) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mask {
    bounds: Rect,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeclaredAsset {
    id: String,
    reference: PathBuf,
    application: PathBuf,
    sha256: String,
}

fn valid_geometry(screen: &SpecScreen) -> bool {
    screen.width <= MAX_AXIS
        && screen.height <= MAX_AXIS
        && screen.width > 0
        && screen.height > 0
        && (1..=3).contains(&screen.scale)
        && match screen.orientation {
            DeviceOrientation::Portrait => screen.height > screen.width,
            DeviceOrientation::Landscape => screen.width > screen.height,
        }
}

fn valid_masks(screen: &SpecScreen) -> bool {
    if screen.masks.len() > 8 {
        return false;
    }
    let mut area = 0;
    for (index, mask) in screen.masks.iter().enumerate() {
        let r = mask.bounds;
        if !super::useful(&mask.reason)
            || mask.reason.len() > 120
            || r.width == 0
            || r.height == 0
            || r.x
                .checked_add(r.width)
                .is_none_or(|end| end > screen.width)
            || r.y
                .checked_add(r.height)
                .is_none_or(|end| end > screen.height)
            || screen.masks[..index].iter().any(|m| m.bounds.intersects(r))
        {
            return false;
        }
        area += r.width * r.height;
    }
    area * 20 <= screen.width * screen.height
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AccessibilityCheck {
    Clipping,
    Overflow,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    screen: String,
    check: AccessibilityCheck,
    element: String,
    detected: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CaseObservation {
    pub(super) test_id: String,
    pub(super) observations: Vec<Observation>,
}

pub(super) fn observations_valid(rows: &[Observation], screens: &[Screen]) -> bool {
    let mut unique = BTreeSet::new();
    rows.iter().all(|row| {
        super::token(&row.element)
            && screens.iter().any(|s| s.id == row.screen)
            && unique.insert((&row.screen, row.check, &row.element))
    })
}

#[derive(Serialize)]
pub(super) struct ResultFields {
    schema_version: u8,
    disposition: &'static str,
    candidate_lineage: String,
    selected_screens_only: bool,
    comparison_space: &'static str,
    material_channel_delta: u8,
    screens: Vec<ScreenResult>,
}

#[derive(Serialize)]
struct ScreenResult {
    id: String,
    required: bool,
    expected: Option<Geometry>,
    reference: ImageEvidence,
    capture: ImageEvidence,
    issues: Vec<&'static str>,
    comparison: &'static str,
    masks: Vec<Mask>,
    metrics: Option<Metrics>,
    artifacts: Vec<String>,
    accessibility: &'static str,
    ui_tests: Vec<CaseObservation>,
    custom_assets: Vec<AssetEvidence>,
}

#[derive(Serialize)]
struct Geometry {
    width: u32,
    height: u32,
    declared_scale: u8,
    orientation: DeviceOrientation,
}

#[derive(Default, Serialize)]
struct ImageEvidence {
    width: Option<u32>,
    height: Option<u32>,
    sha256: Option<String>,
    icc_sha256: Option<String>,
}

#[derive(Serialize)]
struct AssetEvidence {
    id: String,
    status: &'static str,
}

#[derive(Serialize)]
struct Metrics {
    compared_pixels: u32,
    changed_pixels: u32,
    material_changed_pixels: u32,
    masked_pixels: u32,
    masked_changed_pixels: u32,
    mean_absolute_channel_delta_milli: u32,
    maximum_channel_delta: u8,
    regions: Vec<Region>,
}

#[derive(Serialize)]
struct Region {
    bounds: Rect,
    changed_pixels: u32,
}

impl Region {
    fn grow(&mut self, x: u32, y: u32) {
        let r = &mut self.bounds;
        let end_x = (r.x + r.width).max(x + 1);
        let end_y = (r.y + r.height).max(y + 1);
        r.x = r.x.min(x);
        r.y = r.y.min(y);
        r.width = end_x - r.x;
        r.height = end_y - r.y;
        self.changed_pixels += 1;
    }
}

#[derive(Clone, Copy)]
enum InputKind {
    Reference,
    Capture,
}

impl InputKind {
    fn unavailable(self) -> &'static str {
        match self {
            Self::Reference => "reference_missing",
            Self::Capture => "capture_missing",
        }
    }
    fn invalid(self) -> &'static str {
        match self {
            Self::Reference => "reference_invalid",
            Self::Capture => "capture_invalid",
        }
    }
    fn changed(self) -> &'static str {
        match self {
            Self::Reference => "reference_not_bound_to_candidate",
            Self::Capture => "capture_digest_mismatch",
        }
    }
}

fn image_input(
    root: &Path,
    path: &Path,
    expected: Option<&str>,
    kind: InputKind,
    evidence: &mut ImageEvidence,
) -> Result<RgbImage, &'static str> {
    let _phase = crate::profile::phase("qa_visual_decode");
    let (bytes, _) = read_identified(root, path, MAX_IMAGE_BYTES).map_err(|e| match e {
        LocalError::Missing => kind.unavailable(),
        _ => kind.invalid(),
    })?;
    let sha = plan::hash(&bytes);
    let matches = expected == Some(sha.as_str());
    evidence.sha256 = Some(sha);
    if !matches {
        return Err(kind.changed());
    }
    let mut decoder = image_reader(&bytes, path, MAX_AXIS)
        .and_then(|reader| reader.into_decoder().ok())
        .ok_or_else(|| kind.invalid())?;
    let (width, height) = decoder.dimensions();
    evidence.width = Some(width);
    evidence.height = Some(height);
    if decoder.orientation().ok() != Some(Orientation::NoTransforms) {
        return Err(kind.invalid());
    }
    evidence.icc_sha256 = decoder
        .icc_profile()
        .map_err(|_| kind.invalid())?
        .map(|bytes| plan::hash(&bytes));
    let decoded = DynamicImage::from_decoder(decoder).map_err(|_| kind.invalid())?;
    if decoded.color().bytes_per_pixel() != decoded.color().channel_count() {
        return Err(kind.invalid());
    }
    if decoded.color().has_alpha() && decoded.pixels().any(|(_, _, p)| p.0[3] != u8::MAX) {
        return Err(kind.invalid());
    }
    Ok(decoded.into_rgb8())
}

fn checkpoint(d: Deadline) -> Outcome {
    if crate::build_process::cancelled() {
        return Err(Failed::new(
            "cancelled",
            "The visual diagnostic was cancelled.",
        ));
    }
    d.left().map(|_| ())
}

fn compare(
    reference: &RgbImage,
    capture: &RgbImage,
    masks: &[Mask],
    d: Deadline,
) -> Outcome<(Metrics, RgbImage)> {
    let _phase = crate::profile::phase("qa_visual_pixels");
    let (width, height) = reference.dimensions();
    let mut diff = RgbImage::new(width, height);
    let mut tiles: [Option<Region>; (REGION_GRID * REGION_GRID) as usize] =
        std::array::from_fn(|_| None);
    let mut m = Metrics {
        compared_pixels: 0,
        changed_pixels: 0,
        material_changed_pixels: 0,
        masked_pixels: 0,
        masked_changed_pixels: 0,
        mean_absolute_channel_delta_milli: 0,
        maximum_channel_delta: 0,
        regions: Vec::new(),
    };
    let mut sum = 0u64;
    for (y, ((reference, capture), out)) in reference
        .rows()
        .zip(capture.rows())
        .zip(diff.rows_mut())
        .enumerate()
    {
        if y % 32 == 0 {
            checkpoint(d)?;
        }
        let y = y as u32;
        for (x, ((a, b), pixel)) in reference.zip(capture).zip(out).enumerate() {
            let x = x as u32;
            if masks.iter().any(|m| m.bounds.includes(x, y)) {
                m.masked_pixels += 1;
                m.masked_changed_pixels += u32::from(a != b);
                *pixel = if a == b {
                    Rgb([44, 32, 74])
                } else {
                    Rgb([166, 104, 242])
                };
            } else {
                m.compared_pixels += 1;
                let deltas = std::array::from_fn::<_, 3, _>(|i| a.0[i].abs_diff(b.0[i]));
                let peak = deltas[0].max(deltas[1]).max(deltas[2]);
                if peak == 0 {
                    continue;
                }
                m.changed_pixels += 1;
                m.material_changed_pixels += u32::from(peak >= MATERIAL_DELTA);
                m.maximum_channel_delta = m.maximum_channel_delta.max(peak);
                sum += deltas.into_iter().map(u64::from).sum::<u64>();
                let tile =
                    (y * REGION_GRID / height * REGION_GRID + x * REGION_GRID / width) as usize;
                match &mut tiles[tile] {
                    Some(region) => region.grow(x, y),
                    slot => {
                        *slot = Some(Region {
                            bounds: Rect {
                                x,
                                y,
                                width: 1,
                                height: 1,
                            },
                            changed_pixels: 1,
                        })
                    }
                }
                *pixel = Rgb([255, if peak < MATERIAL_DELTA { 192 } else { 48 }, 32]);
            }
        }
    }
    m.mean_absolute_channel_delta_milli = (sum * 1000 / (u64::from(m.compared_pixels) * 3)) as u32;
    m.regions.extend(tiles.into_iter().flatten());
    Ok((m, diff))
}

fn write_png(folder: &Path, name: &str, img: RgbImage) -> Outcome {
    let _phase = crate::profile::phase("qa_visual_artifact");
    let file = tempfile::NamedTempFile::new_in(folder)?;
    let mut writer = BufWriter::new(file.as_file());
    DynamicImage::ImageRgb8(img)
        .write_to(&mut writer, ImageFormat::Png)
        .map_err(|_| {
            Failed::new(
                "visual_artifact_io",
                "Could not encode a private visual artifact.",
            )
        })?;
    writer.flush()?;
    drop(writer);
    file.persist_noclobber(folder.join(name))
        .map_err(|e| e.error)?;
    Ok(())
}

fn asset(root: &Path, declared: &DeclaredAsset) -> AssetEvidence {
    let check = |path: &Path| match read_identified(root, path, MAX_IMAGE_BYTES) {
        Ok((bytes, _)) if plan::hash(&bytes) == declared.sha256 => None,
        Ok(_) => Some("digest_mismatch"),
        Err(LocalError::Missing) => Some("missing"),
        Err(_) => Some("invalid"),
    };
    let status = match (check(&declared.reference), check(&declared.application)) {
        (None, None) => "bytes_match",
        (Some("missing"), _) => "asset_reference_missing",
        (_, Some("missing")) => "app_asset_missing",
        (Some("invalid"), _) => "asset_reference_invalid",
        (_, Some("invalid")) => "app_asset_invalid",
        (Some(_), _) => "asset_reference_digest_mismatch",
        (_, Some(_)) => "app_asset_digest_mismatch",
    };
    AssetEvidence {
        id: declared.id.clone(),
        status,
    }
}

fn accessibility<'a>(
    cache: &Path,
    proof: &'a Candidate,
    screens: &[Screen],
    d: Deadline,
) -> Outcome<Option<&'a Batch>> {
    let Some(batch) = proof
        .results
        .iter()
        .find(|b| b.required && b.phase == "primary" && !b.accessibility.is_empty())
    else {
        return Ok(None);
    };
    let Some(slot) = batch
        .xcresult
        .as_deref()
        .and_then(Path::parent)
        .and_then(Path::parent)
    else {
        return Ok(None);
    };
    let build_cache = cache.join("build-v1");
    if slot.parent() != Some(build_cache.as_path())
        || operation::owned_path(cache, slot, true).is_err()
        || !batch.accessibility.iter().all(|c| {
            batch
                .cases
                .iter()
                .any(|id| super::testing::case_id(id) == c.test_id)
                && observations_valid(&c.observations, screens)
        })
    {
        return Ok(None);
    }
    match verified_batch(slot, batch, d) {
        Ok(()) => Ok(Some(batch)),
        Err(error) if error.code == "timeout" || error.code == "cancelled" => Err(error),
        Err(_) => Ok(None),
    }
}

fn invalid_spec() -> Failed {
    Failed::new(
        "visual_spec_invalid",
        "Use a version-1 project-relative visual spec with unique declared QA screen IDs, pixel dimensions, orientation and scale. Use at most eight disjoint masks with reasons covering at most 5% of a screen.",
    )
}

pub(super) fn run(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    report: &mut Report<QaFields>,
    candidate: &Path,
    spec_path: &Path,
    requested: &[String],
) -> Outcome {
    let _phase = crate::profile::phase("qa_visual_diagnostic");
    report.stage = "visual_diagnostic";
    let (path, proof) = read_candidate(host, p, candidate)?;
    if p.app
        .bundle_id
        .as_ref()
        .is_some_and(|id| id != &proof.identity.bundle_id)
    {
        return Err(stale());
    }
    let screens = &p.spec.qa.screens;
    let actual: BTreeMap<_, _> = proof
        .captures
        .iter()
        .map(|row| (row.id.as_str(), row))
        .collect();
    if actual.len() != proof.captures.len() || actual.keys().any(|id| !super::token(id)) {
        return Err(stale());
    }
    let (bytes, _) = read_identified(&p.root, spec_path, MAX_SPEC).map_err(|_| invalid_spec())?;
    let spec: Spec = serde_json::from_slice(&bytes).map_err(|_| invalid_spec())?;
    let requested_ids: BTreeSet<_> = requested.iter().map(String::as_str).collect();
    let mut spec_by_id = BTreeMap::new();
    if spec.schema_version != 1
        || spec.screens.is_empty()
        || spec.screens.len() > 32
        || requested_ids.len() != requested.len()
        || requested_ids
            .iter()
            .any(|id| !screens.iter().any(|s| s.id == *id))
    {
        return Err(invalid_spec());
    }
    for row in spec.screens {
        let mut assets = BTreeSet::new();
        if !screens.iter().any(|s| s.id == row.id)
            || !valid_geometry(&row)
            || !valid_masks(&row)
            || row.custom_assets.len() > MAX_ASSET_CHECKS
            || row.custom_assets.iter().any(|a| {
                !super::token(&a.id)
                    || !digest(&a.sha256)
                    || a.application == a.reference
                    || !assets.insert(a.id.clone())
            })
            || spec_by_id.insert(row.id.clone(), row).is_some()
        {
            return Err(invalid_spec());
        }
    }
    let cache = build::private_cache(&host.home, &p.root)?;
    let tests = accessibility(&cache, &proof, screens, d)?;
    let parent = path.parent().ok_or_else(stale)?;
    let folder = tempfile::Builder::new()
        .prefix("visual-diff-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let mut results = Vec::new();
    for screen in screens
        .iter()
        .filter(|s| requested_ids.is_empty() || requested_ids.contains(s.id.as_str()))
    {
        checkpoint(d)?;
        let mut row = ScreenResult {
            id: screen.id.clone(),
            required: screen.required,
            expected: None,
            reference: ImageEvidence::default(),
            capture: ImageEvidence::default(),
            issues: Vec::new(),
            comparison: "not_compared",
            masks: Vec::new(),
            metrics: None,
            artifacts: Vec::new(),
            accessibility: "unavailable",
            ui_tests: Vec::new(),
            custom_assets: Vec::new(),
        };
        if let Some(batch) = tests {
            for case in &batch.accessibility {
                let observations: Vec<_> = case
                    .observations
                    .iter()
                    .filter(|o| o.screen == screen.id)
                    .cloned()
                    .collect();
                if !observations.is_empty() {
                    row.ui_tests.push(CaseObservation {
                        test_id: case.test_id.clone(),
                        observations,
                    });
                }
            }
            if row
                .ui_tests
                .iter()
                .flat_map(|c| &c.observations)
                .any(|o| o.detected)
            {
                row.accessibility = "finding_reported_by_ui_test";
                row.issues.push("test_reported_clipping_or_overflow");
            } else if !row.ui_tests.is_empty() {
                row.accessibility = "no_issue_in_recorded_checks";
            }
        }
        let capture = actual.get(screen.id.as_str());
        let reference = image_input(
            &p.root,
            &screen.reference,
            capture.and_then(|r| r.reference_sha256.as_deref()),
            InputKind::Reference,
            &mut row.reference,
        )
        .inspect_err(|e| row.issues.push(*e))
        .ok();
        let capture = match capture
            .and_then(|r| Some((r.capture.as_deref()?, r.capture_sha256.as_deref()?)))
        {
            Some((file, sha)) => match capture_path(&cache, file) {
                Ok(relative) => image_input(
                    &cache,
                    &relative,
                    Some(sha),
                    InputKind::Capture,
                    &mut row.capture,
                )
                .inspect_err(|e| row.issues.push(*e))
                .ok(),
                Err(error) => {
                    row.issues.push(if error.code == "qa_capture_missing" {
                        "capture_missing"
                    } else {
                        "capture_invalid"
                    });
                    None
                }
            },
            None => {
                row.issues.push("capture_missing");
                None
            }
        };
        if let Some(spec) = spec_by_id.remove(&screen.id) {
            let dimensions = (spec.width, spec.height);
            row.expected = Some(Geometry {
                width: spec.width,
                height: spec.height,
                declared_scale: spec.scale,
                orientation: spec.orientation,
            });
            row.masks = spec.masks;
            for declared in &spec.custom_assets {
                checkpoint(d)?;
                let check = asset(&p.root, declared);
                if check.status != "bytes_match" && !row.issues.contains(&check.status) {
                    row.issues.push(check.status);
                }
                row.custom_assets.push(check);
            }
            if let Some(reference) = &reference
                && reference.dimensions() != dimensions
            {
                row.issues.push("reference_dimensions_mismatch");
            }
            if let Some(capture) = &capture
                && capture.dimensions() != dimensions
            {
                row.issues.push("capture_dimensions_mismatch");
            }
            if let (Some(reference), Some(capture)) = (reference, capture)
                && reference.dimensions() == dimensions
                && capture.dimensions() == dimensions
            {
                if row.reference.icc_sha256 != row.capture.icc_sha256 {
                    row.issues.push("color_profiles_differ");
                }
                let (metrics, diff) = compare(&reference, &capture, &row.masks, d)?;
                if metrics.changed_pixels != 0 {
                    row.issues.push("unmasked_pixel_difference");
                }
                if metrics.masked_changed_pixels != 0 {
                    row.issues.push("masked_pixel_difference");
                }
                row.comparison = if metrics.changed_pixels != 0 {
                    "unmasked_changes"
                } else if metrics.masked_changed_pixels != 0 {
                    "masked_changes_only"
                } else {
                    "unchanged_samples"
                };
                let mut pair = RgbImage::new(spec.width * 2, spec.height);
                pair.copy_from(&reference, 0, 0)
                    .map_err(|_| invalid_spec())?;
                pair.copy_from(&capture, spec.width, 0)
                    .map_err(|_| invalid_spec())?;
                drop((reference, capture));
                let pair_name = format!("{}-side-by-side.png", screen.id);
                let diff_name = format!("{}-diff.png", screen.id);
                write_png(folder.path(), &pair_name, pair)?;
                write_png(folder.path(), &diff_name, diff)?;
                row.artifacts.extend([pair_name, diff_name]);
                row.metrics = Some(metrics);
            }
        } else {
            row.issues.push("screen_spec_missing");
        }
        results.push(row);
    }
    checkpoint(d)?;
    let keep = results.iter().any(|row| !row.artifacts.is_empty());
    if keep {
        let output = folder.keep();
        for name in results.iter().flat_map(|row| &row.artifacts) {
            report.artifact("visual_diagnostic_image", &output.join(name));
        }
    }
    report.artifact("qa_candidate", &path);
    report.result.candidate = Some(path);
    for row in &results {
        let pixels = row
            .metrics
            .as_ref()
            .map(|m| format!("{} unmasked changed pixels", m.changed_pixels));
        let detail = pixels
            .iter()
            .map(String::as_str)
            .chain(row.issues.iter().copied())
            .collect::<Vec<_>>()
            .join(", ");
        report.text.push(format!("{}: {detail}", row.id));
    }
    report.result.visual_diagnostic = Some(ResultFields {
        schema_version: 1,
        disposition: "review_required",
        candidate_lineage: format!("sha256:{}", proof.lineage.sha256),
        selected_screens_only: !requested_ids.is_empty(),
        comparison_space: "raw_8bit_rgb_samples_no_color_conversion_or_resizing",
        material_channel_delta: MATERIAL_DELTA,
        screens: results,
    });
    Err(Failed::blocked(
        "visual_review_required",
        "Review the retained images and objective findings. This is not visual approval, layout or accessibility compliance, checkout freshness, or release evidence.",
    ))
}

#[cfg(test)]
mod tests;
