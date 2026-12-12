use super::{LocalError, input, local, media, unique_json};
use crate::{
    config::AutomationProject,
    operation::{Deadline, Failed, Outcome},
    plan,
};
use image::{DynamicImage, ImageDecoder, ImageError, error::LimitErrorKind, metadata::Orientation};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

mod preview;

const MAX_FILES: usize = 512;
const MAX_AXIS: u32 = 5244;
const MAX_PACKAGE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u8,
    bundle_id: String,
    version: String,
    build_number: String,
    approval: String,
    source_revision: String,
    source_directory: PathBuf,
    locales: Vec<String>,
    assets: Vec<Asset>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    locale: String,
    kind: String,
    device: Option<String>,
    asc_display_type: Option<String>,
    subject: Option<String>,
    ordinal: u8,
    source: PathBuf,
    width: u32,
    height: u32,
    sha256: String,
    transform: Transform,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Transform {
    Copy,
}

#[derive(Serialize)]
struct Receipt<'a> {
    schema_version: u8,
    bundle_id: &'a str,
    version: &'a str,
    build_number: &'a str,
    approval: &'a str,
    source_revision: &'a str,
    source_directory: &'a Path,
    source_manifest: &'a Path,
    source_manifest_sha256: &'a str,
    locales: &'a BTreeSet<String>,
    files: &'a [Verified],
    disposition: &'static str,
}

#[derive(Serialize)]
struct Finding {
    code: &'static str,
    path: Option<PathBuf>,
    locale: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Verified {
    #[serde(flatten)]
    input: Asset,
    output: String,
    output_sha256: String,
    bytes: u64,
    delivery: &'static str,
}

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    pub(crate) files: Vec<Verified>,
    findings: Vec<Finding>,
    source_manifest_sha256: Option<String>,
    required_locales: BTreeSet<String>,
    creative_review: Option<&'static str>,
    writes: &'static str,
}

impl ResultFields {
    fn issue(&mut self, code: &'static str, path: Option<&Path>, locale: Option<&str>) {
        self.findings.push(Finding {
            code,
            path: path.map(Path::to_owned),
            locale: locale.map(str::to_owned),
        });
    }
    pub(crate) fn text_findings(&self, text: &mut Vec<String>) {
        for finding in self.findings.iter().take(20) {
            let locale = finding.locale.as_deref().unwrap_or("inventory");
            let path = finding.path.as_deref().map(Path::display);
            text.push(path.map_or_else(
                || format!("{locale}: {}", finding.code),
                |path| format!("{locale}: {} ({path})", finding.code),
            ));
        }
        if self.findings.len() > 20 {
            text.push(format!(
                "{} more findings; use --json for the complete inventory.",
                self.findings.len() - 20
            ));
        }
    }
}

fn invalid(message: &'static str) -> Failed {
    Failed::new("asset_manifest_invalid", message)
}

fn checkpoint(d: Deadline) -> Outcome {
    if crate::build_process::cancelled() {
        return Err(Failed::new("cancelled", "Asset packaging was cancelled."));
    }
    d.left().map(|_| ())
}

fn output_invalid() -> Failed {
    Failed::new(
        "asset_output_unsafe",
        "Use an absolute new output directory under a canonical, owned local parent outside all Git worktrees and the selected project. No files were replaced.",
    )
}

fn relative(path: &Path) -> bool {
    let Some(name) = path.to_str() else {
        return false;
    };
    !name.is_empty()
        && name.len() <= 512
        && !name.chars().any(char::is_control)
        && name.split('/').all(|part| !matches!(part, "" | "." | ".."))
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn source_error(error: LocalError) -> &'static str {
    match error {
        LocalError::Missing => "missing_file",
        LocalError::Unsafe => "unsafe_file",
        LocalError::Unavailable => "unreadable_file",
        LocalError::Changed => "source_changed",
        LocalError::Limit => "oversized_file",
        LocalError::Timeout => "timeout",
    }
}

fn validate_target(p: &AutomationProject, m: &Manifest) -> Outcome {
    if m.schema_version != 1
        || p.app.bundle_id.as_deref() != Some(m.bundle_id.as_str())
        || p.spec.release.version.as_deref() != Some(m.version.as_str())
        || p.spec.release.build_number.as_deref() != Some(m.build_number.as_str())
        || m.approval.trim().is_empty()
        || m.approval.len() > 256
        || m.approval.chars().any(char::is_control)
        || media::placeholder_filename(Path::new(&m.approval))
        || !matches!(m.source_revision.len(), 40 | 64)
        || !m.source_revision.bytes().all(|b| b.is_ascii_hexdigit())
        || !relative(&m.source_directory)
        || m.assets.len() > MAX_FILES
        || m.locales.is_empty()
        || m.locales.len() > 50
        || m.locales
            .iter()
            .any(|locale| input::check_locale(locale).is_err())
        || m.locales.iter().collect::<BTreeSet<_>>().len() != m.locales.len()
    {
        return Err(invalid(
            "Supply version 1, the exact configured bundle/release version/build, an approved revision and reference, canonical locales, a source directory, and at most 512 asset slots.",
        ));
    }
    Ok(())
}

fn delivery(asset: &Asset) -> Option<&'static str> {
    let (w, h) = (asset.width, asset.height);
    let plain = asset.device.is_none() && asset.asc_display_type.is_none();
    let mapping = asset
        .device
        .as_deref()
        .zip(asset.asc_display_type.as_deref());
    match asset.kind.as_str() {
        "SCREENSHOT"
            if mapping.is_some_and(|(dev, display)| media::device_size(dev, display, w, h)) =>
        {
            Some("asc_screenshot")
        }
        "APP_PREVIEW"
            if mapping.is_some_and(|(dev, display)| preview::display_size(dev, display, w, h)) =>
        {
            Some("asc_preview_manual")
        }
        "PRODUCT_PAGE_HEADER_ASSET" | "APP_STORE_SEARCH_RESULTS_ASSET"
            if plain && media::creative_size(&asset.kind, w, h) =>
        {
            Some("asc_asset_library")
        }
        "EVENT_CARD_ASSET" | "EVENT_DETAILS_PAGE_ASSET"
            if plain && media::creative_size(&asset.kind, w, h) =>
        {
            Some("asc_event_draft_artwork")
        }
        "PROMOTED_PURCHASE_IMAGE" if plain && (w, h) == (1024, 1024) => {
            Some("asc_promoted_purchase_manual")
        }
        "APP_ICON_MASTER" if plain && (w, h) == (1024, 1024) => Some("xcode_app_icon_master"),
        "UNIVERSAL_CREATIVE" if plain && (w, h) == (5244, 2950) => Some("studio_creative"),
        "SEARCH_RESULTS_MOCKUP" | "PROMOTION_MOCKUP"
            if plain
                && media::creative_size(&asset.kind, w, h)
                && w <= MAX_AXIS
                && h <= MAX_AXIS =>
        {
            Some("studio_creative")
        }
        _ => None,
    }
}

fn known_kind(kind: &str) -> bool {
    matches!(
        kind,
        "SCREENSHOT"
            | "APP_PREVIEW"
            | "PRODUCT_PAGE_HEADER_ASSET"
            | "APP_STORE_SEARCH_RESULTS_ASSET"
            | "EVENT_CARD_ASSET"
            | "EVENT_DETAILS_PAGE_ASSET"
            | "PROMOTED_PURCHASE_IMAGE"
            | "APP_ICON_MASTER"
            | "UNIVERSAL_CREATIVE"
            | "SEARCH_RESULTS_MOCKUP"
            | "PROMOTION_MOCKUP"
    )
}

fn extension(asset: &Asset) -> Option<&'static str> {
    let ext = asset.source.extension()?.to_str()?.to_ascii_lowercase();
    match (asset.kind.as_str(), ext.as_str()) {
        ("APP_PREVIEW", "mov") => Some("mov"),
        ("APP_PREVIEW", "mp4") => Some("mp4"),
        ("APP_PREVIEW", "m4v") => Some("m4v"),
        ("APP_PREVIEW", _) => None,
        (_, "png") => Some("png"),
        ("APP_ICON_MASTER" | "UNIVERSAL_CREATIVE" | "PRODUCT_PAGE_HEADER_ASSET", _) => None,
        (_, "jpg" | "jpeg") => Some("jpg"),
        _ => None,
    }
}

fn output_name(asset: &Asset, ext: &str) -> String {
    let kind = asset.kind.to_ascii_lowercase().replace('_', "-");
    let locale = &asset.locale;
    let ordinal = asset.ordinal;
    if let Some(display) = &asset.asc_display_type {
        format!(
            "{locale}-{kind}-{}-{ordinal:02}.{ext}",
            display
                .trim_start_matches("APP_")
                .to_ascii_lowercase()
                .replace('_', "-")
        )
    } else if let Some(subject) = &asset.subject {
        format!("{locale}-{kind}-{subject}-{ordinal:02}.{ext}")
    } else {
        format!("{locale}-{kind}-{ordinal:02}.{ext}")
    }
}

fn scan(
    root: &Path,
    dir: &Path,
    depth: usize,
    d: Deadline,
    expected: &BTreeSet<PathBuf>,
    result: &mut ResultFields,
    count: &mut usize,
) -> Outcome {
    if depth > 4 {
        result.issue("inventory_depth_limit", Some(dir), None);
        return Ok(());
    }
    let found = match local::entries(root, dir, d) {
        Ok(found) => found,
        Err(LocalError::Timeout) => return d.left().map(|_| ()),
        Err(error) => {
            result.issue(source_error(error), Some(dir), None);
            return Ok(());
        }
    };
    for item in found {
        checkpoint(d)?;
        *count += 1;
        if *count > 2048 {
            return Err(invalid(
                "Keep the selected inventory within 2,048 directory entries.",
            ));
        }
        let path = dir.join(item.name);
        if !relative(&path) || item.link {
            result.issue("unsafe_file", Some(dir), None);
        } else if item.directory {
            scan(root, &path, depth + 1, d, expected, result, count)?;
        } else if !expected.contains(&path) {
            let code = if media::placeholder_filename(&path) {
                "placeholder_filename"
            } else {
                "unexpected_file"
            };
            result.issue(code, Some(&path), None);
        }
    }
    Ok(())
}

struct Stage<'a> {
    tmp: tempfile::TempDir,
    parent: File,
    output: &'a Path,
}

impl<'a> Stage<'a> {
    fn new(root: &Path, output: &'a Path) -> Outcome<Self> {
        let parent = output
            .parent()
            .filter(|path| path.is_absolute())
            .ok_or_else(output_invalid)?;
        let base = output.file_name().ok_or_else(output_invalid)?;
        if base == ".git"
            || parent.join(base).as_os_str() != output.as_os_str()
            || path_in_git(parent)
            || parent.starts_with(root)
            || parent.canonicalize().ok().as_deref() != Some(parent)
            || !matches!(output.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            return Err(output_invalid());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(parent)?;
        let metadata = file.metadata()?;
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
            return Err(output_invalid());
        }
        let tmp = tempfile::Builder::new()
            .prefix(".biner-assets-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(parent)?;
        Ok(Self {
            tmp,
            parent: file,
            output,
        })
    }

    fn file(&self, name: &str) -> Outcome<File> {
        Ok(OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.tmp.path().join(name))?)
    }

    fn finish(self, receipt: &Receipt<'_>) -> Outcome<PathBuf> {
        let name = "manifest.json";
        let mut file = self.file(name)?;
        serde_json::to_writer(&mut file, receipt).map_err(io::Error::other)?;
        file.sync_all()?;
        let dir = File::open(self.tmp.path())?;
        dir.sync_all()?;
        let from = CString::new(
            self.tmp
                .path()
                .file_name()
                .ok_or_else(output_invalid)?
                .as_bytes(),
        )
        .map_err(|_| output_invalid())?;
        let to = CString::new(
            self.output
                .file_name()
                .ok_or_else(output_invalid)?
                .as_bytes(),
        )
        .map_err(|_| output_invalid())?;
        rename_new(&self.parent, &from, &to).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists
                || error.raw_os_error() == Some(libc::ENOTEMPTY)
            {
                output_invalid()
            } else {
                Failed::from(error)
            }
        })?;
        let _ = self.tmp.keep();
        self.parent.sync_all()?;
        Ok(self.output.join(name))
    }
}

fn path_in_git(parent: &Path) -> bool {
    parent.ancestors().any(|p| !matches!(p.join(".git").symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound))
}

fn rename_new(parent: &File, from: &std::ffi::CStr, to: &std::ffi::CStr) -> io::Result<()> {
    let fd = parent.as_raw_fd();
    #[cfg(target_os = "macos")]
    let code = unsafe { libc::renameatx_np(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    let code =
        unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_NOREPLACE) };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let code = {
        let _ = (fd, from, to);
        return Err(io::ErrorKind::Unsupported.into());
    };
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn inspect_image(
    root: &Path,
    path: &Path,
    asset: &Asset,
    output: Option<File>,
) -> Outcome<Result<u64, &'static str>> {
    let (bytes, _) = match local::read_identified(root, path, media::MAX_IMAGE_BYTES) {
        Ok(out) => out,
        Err(error) => return Ok(Err(source_error(error))),
    };
    let _phase = crate::profile::phase("assets_still_validate");
    let Some(reader) = media::image_reader(&bytes, path, MAX_AXIS) else {
        return Ok(Err("invalid_image_encoding"));
    };
    let mut decoder = match reader.into_decoder() {
        Ok(decoder) => decoder,
        Err(ImageError::Limits(e)) if e.kind() == LimitErrorKind::DimensionError => {
            return Ok(Err("oversized_image"));
        }
        Err(_) => return Ok(Err("invalid_image_encoding")),
    };
    let (width, height) = decoder.dimensions();
    match (width.cmp(&asset.width), height.cmp(&asset.height)) {
        (std::cmp::Ordering::Equal, std::cmp::Ordering::Equal) => {}
        (std::cmp::Ordering::Less, std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
        | (std::cmp::Ordering::Equal, std::cmp::Ordering::Less) => {
            return Ok(Err("undersized_image"));
        }
        (std::cmp::Ordering::Greater, std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)
        | (std::cmp::Ordering::Equal, std::cmp::Ordering::Greater) => {
            return Ok(Err("oversized_image"));
        }
        _ => return Ok(Err("image_dimensions_mismatch")),
    }
    if decoder.color_type().has_alpha() {
        return Ok(Err("image_alpha_not_supported"));
    }
    if decoder.orientation().ok() != Some(Orientation::NoTransforms)
        || DynamicImage::from_decoder(decoder).is_err()
    {
        return Ok(Err("invalid_image_encoding"));
    }
    if plan::hash(&bytes) != asset.sha256 {
        return Ok(Err("checksum_mismatch"));
    }
    if let Some(mut file) = output {
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    Ok(Ok(bytes.len() as u64))
}

pub(crate) fn run(
    p: &AutomationProject,
    manifest_path: &Path,
    output: Option<&Path>,
    d: Deadline,
    result: &mut ResultFields,
) -> Outcome<Option<PathBuf>> {
    let _phase = crate::profile::phase("assets_inventory");
    result.writes = "none_persisted";
    checkpoint(d)?;
    if !relative(manifest_path) {
        return Err(invalid(
            "Use a project-relative path for the approved asset manifest.",
        ));
    }
    let (bytes, _) = local::read_identified(&p.root, manifest_path, input::DOCUMENT_LIMIT)
        .map_err(|_| invalid("Read one owned project-relative asset manifest within 1 MiB."))?;
    let manifest_hash = plan::hash(&bytes);
    let mut m: Manifest = unique_json(&bytes).and_then(serde_json::from_value)
        .map_err(|_| invalid("Check the versioned asset manifest JSON, slot fields and explicit copy transformation."))?;
    validate_target(p, &m)?;
    if manifest_path.starts_with(&m.source_directory) {
        return Err(invalid(
            "Keep the manifest outside the selected asset source directory.",
        ));
    }
    result.source_manifest_sha256 = Some(manifest_hash.clone());
    result.creative_review = Some("required");
    let manifest_locales: BTreeSet<_> = m.locales.iter().cloned().collect();
    result.required_locales.clone_from(&manifest_locales);
    result
        .required_locales
        .extend(p.spec.metadata.locales.iter().cloned());
    let primary = p
        .app
        .primary_locale
        .as_deref()
        .ok_or_else(|| invalid("Bind the app's primary locale."))?;
    input::check_locale(primary)?;
    result.required_locales.insert(primary.to_owned());

    let stage = output.map(|out| Stage::new(&p.root, out)).transpose()?;
    let mut assets = std::mem::take(&mut m.assets);
    assets.sort_by(|a, b| {
        (
            &a.locale,
            &a.kind,
            &a.asc_display_type,
            a.ordinal,
            &a.source,
        )
            .cmp(&(
                &b.locale,
                &b.kind,
                &b.asc_display_type,
                b.ordinal,
                &b.source,
            ))
    });
    let mut counts = BTreeMap::new();
    let mut sets: BTreeMap<_, (u32, u32)> = BTreeMap::new();
    let mut sources = BTreeSet::new();
    let mut hashes = BTreeSet::new();
    let mut outcomes = BTreeSet::new();
    let mut locale_screens = BTreeSet::new();
    let mut ipad_locales = BTreeSet::new();
    let mut events = BTreeMap::new();
    let mut total_bytes = 0;
    let mut probes = preview::Probe::default();
    for asset in assets {
        checkpoint(d)?;
        let locale = Some(asset.locale.as_str());
        if !relative(&asset.source) {
            result.issue("unsafe_file", None, locale);
            continue;
        }
        let path = m.source_directory.join(&asset.source);
        if !sources.insert(path.clone()) {
            result.issue("duplicate_source_path", Some(&path), locale);
            continue;
        }
        if !manifest_locales.contains(&asset.locale) {
            result.issue("unexpected_locale", Some(&path), locale);
            continue;
        }
        if !known_kind(&asset.kind) {
            result.issue("unsupported_asset_type", Some(&path), locale);
            continue;
        }
        let needs_subject = matches!(
            asset.kind.as_str(),
            "EVENT_CARD_ASSET" | "EVENT_DETAILS_PAGE_ASSET" | "PROMOTED_PURCHASE_IMAGE"
        );
        if needs_subject != asset.subject.is_some()
            || asset.subject.as_deref().is_some_and(|key| {
                key.len() > 100
                    || !key
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    || !key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                    || asset.kind == "PROMOTED_PURCHASE_IMAGE"
                        && p.app
                            .asc_store_product_ids
                            .as_ref()
                            .is_some_and(|ids| !ids.iter().any(|id| id == key))
            })
        {
            result.issue("invalid_event_key_or_product_id", Some(&path), locale);
            continue;
        }
        if media::placeholder_filename(&asset.source) {
            result.issue("placeholder_filename", Some(&path), locale);
            continue;
        }
        let Some(ext) = extension(&asset) else {
            result.issue("unsupported_file_extension", Some(&path), locale);
            continue;
        };
        let Some(delivery) = delivery(&asset) else {
            result.issue(
                "unsupported_dimensions_or_device_mapping",
                Some(&path),
                locale,
            );
            continue;
        };
        if asset
            .asc_display_type
            .as_deref()
            .is_some_and(|display| display.starts_with("APP_IPAD"))
        {
            ipad_locales.insert(asset.locale.clone());
        }
        if !sha256(&asset.sha256) {
            result.issue("invalid_sha256", Some(&path), locale);
            continue;
        }
        let group = (
            asset.locale.clone(),
            asset.kind.clone(),
            asset.asc_display_type.clone(),
            asset.subject.clone(),
        );
        let count = counts.entry(group.clone()).or_insert(0u8);
        let limit = match asset.kind.as_str() {
            "SCREENSHOT" => 10,
            "APP_PREVIEW" => 3,
            _ => 1,
        };
        if *count >= limit || asset.ordinal != *count + 1 {
            result.issue("duplicate_or_noncontiguous_ordinal", Some(&path), locale);
            continue;
        }
        *count += 1;
        if *sets
            .entry(group.clone())
            .or_insert((asset.width, asset.height))
            != (asset.width, asset.height)
        {
            result.issue("mixed_dimensions_in_set", Some(&path), locale);
            continue;
        }
        if !hashes.insert((group, asset.sha256.clone())) {
            result.issue("duplicate_content_in_set", Some(&path), locale);
            continue;
        }
        let name = output_name(&asset, ext);
        if !outcomes.insert(name.to_ascii_lowercase()) {
            result.issue("duplicate_output_name", Some(&path), locale);
            continue;
        }
        let file = stage.as_ref().map(|s| s.file(&name)).transpose()?;
        let bytes = if asset.kind == "APP_PREVIEW" {
            probes.inspect(&p.root, &path, &asset, ext, file, d)?
        } else {
            inspect_image(&p.root, &path, &asset, file)?
        };
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(code) => {
                result.issue(code, Some(&path), locale);
                continue;
            }
        };
        total_bytes += bytes;
        if total_bytes > MAX_PACKAGE_BYTES {
            return Err(invalid("Split asset inventories larger than 4 GiB."));
        }
        if asset.kind == "SCREENSHOT" {
            locale_screens.insert((
                asset.locale.clone(),
                asset.asc_display_type.clone().unwrap_or_default(),
            ));
        }
        if matches!(
            asset.kind.as_str(),
            "EVENT_CARD_ASSET" | "EVENT_DETAILS_PAGE_ASSET"
        ) {
            *events
                .entry((asset.locale.clone(), asset.subject.clone()))
                .or_insert(0) += 1;
        }
        result.files.push(Verified {
            output: name,
            output_sha256: asset.sha256.clone(),
            input: asset,
            bytes,
            delivery,
        });
    }
    let locales = result.required_locales.clone();
    for locale in locales {
        if !manifest_locales.contains(&locale) {
            result.issue("missing_declared_locale", None, Some(&locale));
        }
        if !locale_screens.iter().any(|(code, display)| {
            code == &locale && matches!(display.as_str(), "APP_IPHONE_61" | "APP_IPHONE_67")
        }) {
            result.issue("missing_dynamic_island_screenshot_set", None, Some(&locale));
        }
        if ipad_locales.contains(&locale)
            && !locale_screens.contains(&(locale.clone(), "APP_IPAD_PRO_3GEN_129".into()))
        {
            result.issue("missing_ipad_13_inch_screenshot_set", None, Some(&locale));
        }
    }
    for ((locale, _), count) in events {
        if count != 2 {
            result.issue("missing_event_card_or_detail", None, Some(&locale));
        }
    }
    scan(&p.root, &m.source_directory, 0, d, &sources, result, &mut 0)?;
    if !result.findings.is_empty() {
        if result
            .findings
            .iter()
            .all(|f| f.code == "preview_probe_unavailable")
        {
            return Err(Failed::blocked(
                "preview_probe_unavailable",
                "App previews require a trusted recent ffprobe outside the project; no package was installed or published.",
            ));
        }
        return Err(Failed::new(
            "asset_findings",
            "Resolve the local asset inventory findings; no package was installed or published.",
        ));
    }
    checkpoint(d)?;
    if let Some(stage) = stage {
        let _phase = crate::profile::phase("assets_publish_local");
        let path = stage.finish(&Receipt {
            schema_version: 1,
            bundle_id: &m.bundle_id,
            version: &m.version,
            build_number: &m.build_number,
            approval: &m.approval,
            source_revision: &m.source_revision,
            source_directory: &m.source_directory,
            source_manifest: manifest_path,
            source_manifest_sha256: &manifest_hash,
            locales: &manifest_locales,
            files: &result.files,
            disposition: "creative_review_required",
        })?;
        result.writes = "new_private_package_only";
        return Ok(Some(path));
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
