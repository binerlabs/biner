use super::{
    input::{self, Inventory},
    invalid,
};
use crate::{
    config::AutomationProject,
    operation::{Deadline, Outcome},
    plan,
    release_asc::identifier,
};
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Cursor,
    path::{Path, PathBuf},
};

pub(crate) const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) fn image_reader<'a>(
    bytes: &'a [u8],
    path: &Path,
    max_axis: u32,
) -> Option<ImageReader<Cursor<&'a [u8]>>> {
    let format = ImageFormat::from_extension(path.extension()?)?;
    let complete = match format {
        ImageFormat::Png => still_png(bytes),
        ImageFormat::Jpeg => bytes.ends_with(b"\xff\xd9"),
        _ => false,
    };
    if !complete || image::guess_format(bytes).ok()? != format {
        return None;
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_axis);
    limits.max_image_height = Some(max_axis);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    Some(reader)
}

pub(super) fn decode_image(bytes: &[u8], path: &Path, max_axis: u32) -> Option<DynamicImage> {
    image_reader(bytes, path, max_axis)?.decode().ok()
}

fn still_png(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let mut chunks = &bytes[8..];
    while let Some(header) = chunks.get(..8) {
        let size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let Some(end) = size.checked_add(12) else {
            return false;
        };
        match &header[4..8] {
            b"acTL" | b"fcTL" | b"fdAT" => return false,
            b"IEND" => return chunks == b"\0\0\0\0IEND\xae\x42\x60\x82",
            _ => (),
        }
        let Some(rest) = chunks.get(end..) else {
            return false;
        };
        chunks = rest;
    }
    false
}

pub(super) fn placeholder_filename(path: &Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|name| {
            let words = name.to_ascii_lowercase().replace(['_', '-', '.'], " ");
            let words = words.split_ascii_whitespace().collect::<Vec<_>>();
            words.contains(&"placeholder")
                || words
                    .windows(3)
                    .any(|w| w == ["awaiting", "real", "capture"])
                || words.windows(3).any(|w| w == ["not", "for", "upload"])
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Manifest {
    app: String,
    asc_app_id: String,
    bundle_id: String,
    pub version: String,
    build: Value,
    candidate_source: String,
    pub locale: String,
    design: Design,
    screenshots: BTreeMap<String, Group>,
    #[serde(default)]
    placements: Vec<Creative>,
    event: Option<EventArt>,
}

#[derive(Deserialize)]
struct Design {
    approval: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Group {
    directory: Option<PathBuf>,
    cli_device_type: String,
    asc_display_type: String,
    asc_set_id: Option<String>,
    width: u32,
    height: u32,
    status: Option<String>,
    note: Option<String>,
    #[serde(default)]
    files: Vec<Shot>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shot {
    ordinal: usize,
    file: String,
    sha256: String,
    asc_asset_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Creative {
    #[serde(rename = "type")]
    kind: String,
    path: PathBuf,
    sha256: String,
    width: u32,
    height: u32,
    asc_image_id: Option<String>,
    asc_placement_id: Option<String>,
    asc_asset_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventArt {
    key: String,
    deep_link: String,
    asc_event_id: Option<String>,
    asc_localization_id: Option<String>,
    files: Vec<Creative>,
}

#[derive(Default)]
pub(super) struct Assets {
    pub groups: BTreeMap<String, Screenshots>,
    pub placements: BTreeMap<String, Image>,
    pub event: Option<EventAssets>,
}

pub(super) struct Screenshots {
    pub device: String,
    pub id: Option<String>,
    pub images: Vec<Image>,
}

pub(super) struct EventAssets {
    pub key: String,
    pub deep_link: String,
    pub id: Option<String>,
    pub localization_id: Option<String>,
    pub images: BTreeMap<String, Image>,
}

#[derive(Clone, Serialize)]
pub(super) struct Image {
    locale: String,
    pub kind: String,
    pub width: u32,
    pub height: u32,
    pub sha256: String,
    pub bytes: u64,
    #[serde(skip)]
    pub path: PathBuf,
    #[serde(skip)]
    pub md5: String,
    #[serde(skip)]
    pub id: Option<String>,
    #[serde(skip)]
    pub placement_id: Option<String>,
}

impl Image {
    pub fn extension(&self) -> &str {
        self.path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
    }

    pub fn contents(&self, root: &Path) -> Outcome<Vec<u8>> {
        let bytes = input::read(root, &self.path, MAX_IMAGE_BYTES)?;
        if plan::hash(&bytes) != self.sha256 {
            return Err(super::stale());
        }
        Ok(bytes)
    }

    fn validate(self, root: &Path, inventory: &mut Inventory, d: Deadline) -> Outcome<Self> {
        d.left()?;
        let bytes = input::read(root, &self.path, MAX_IMAGE_BYTES)?;
        self.checked(&bytes, inventory, d)
    }

    fn checked(mut self, bytes: &[u8], inventory: &mut Inventory, d: Deadline) -> Outcome<Self> {
        let bad = || {
            invalid(
                "Use an opaque, intact PNG or JPEG with the exact manifest dimensions, extension and SHA-256.",
            )
        };
        if plan::hash(bytes) != self.sha256
            || self.id.as_deref().is_some_and(|s| !identifier(s))
            || self.placement_id.as_deref().is_some_and(|s| !identifier(s))
        {
            return Err(bad());
        }
        if placeholder_filename(&self.path) {
            return Err(invalid(
                "Remove placeholder or not-for-upload creative from production inputs.",
            ));
        }
        let decoded = decode_image(bytes, &self.path, 4096).ok_or_else(bad)?;
        if decoded.width() != self.width
            || decoded.height() != self.height
            || decoded.color().has_alpha()
        {
            return Err(bad());
        }
        self.bytes = bytes.len() as u64;
        // Only for comparison with Apple's sourceFileChecksum. Authorization uses SHA-256.
        self.md5 = crate::archive_fs::hex(&Md5::digest(bytes));
        inventory.images.push(self.clone());
        d.left()?;
        Ok(self)
    }
}

/// An in-app purchase App Review screenshot declared in SUBMISSION.json.
pub(super) fn review_image(
    root: &Path,
    path: PathBuf,
    sha256: String,
    inventory: &mut Inventory,
    d: Deadline,
) -> Outcome<Image> {
    d.left()?;
    let bytes = input::read(root, &path, MAX_IMAGE_BYTES)?;
    let (width, height) = image_reader(&bytes, &path, 4096)
        .and_then(|reader| reader.into_dimensions().ok())
        .ok_or_else(|| invalid("Use an opaque, intact PNG or JPEG with the declared SHA-256."))?;
    Image {
        locale: String::new(),
        kind: "IAP_REVIEW".into(),
        width,
        height,
        sha256,
        bytes: 0,
        path,
        md5: String::new(),
        id: None,
        placement_id: None,
    }
    .checked(&bytes, inventory, d)
}

// Pinned to `asc screenshots sizes --all` and internal/screenshotcatalog/catalog.go
// at ASC 7.16.0. Apple uses APP_IPHONE_67 on the wire for the 6.9-inch alias.
pub(super) fn device_size(device: &str, display: &str, width: u32, height: u32) -> bool {
    let wire = if device == "IPHONE_69" {
        "IPHONE_67"
    } else {
        device
    };
    if display.strip_prefix("APP_") != Some(wire) {
        return false;
    }
    let size = (width.min(height), width.max(height));
    match device {
        "IPHONE_35" => size == (640, 960),
        "IPHONE_40" => size == (640, 1136),
        "IPHONE_47" => size == (750, 1334),
        "IPHONE_55" => size == (1242, 2208),
        "IPHONE_58" => matches!(size, (1080, 2340) | (1125, 2436) | (1170, 2532)),
        "IPHONE_61" => matches!(size, (1179, 2556) | (1206, 2622)),
        "IPHONE_65" => matches!(size, (1242, 2688) | (1284, 2778)),
        "IPHONE_67" | "IPHONE_69" => matches!(size, (1260, 2736) | (1290, 2796) | (1320, 2868)),
        "IPHONE_DUO" => matches!(size, (1398, 2034) | (2007, 2853)),
        "IPAD_97" => size == (1536, 2048),
        "IPAD_105" => size == (1668, 2224),
        "IPAD_PRO_129" => size == (2048, 2732),
        "IPAD_PRO_3GEN_129" => matches!(size, (2048, 2732) | (2064, 2752)),
        "IPAD_PRO_3GEN_11" => matches!(
            size,
            (1488, 2266) | (1640, 2360) | (1668, 2388) | (1668, 2420)
        ),
        _ => false,
    }
}

impl Manifest {
    pub fn validate(
        self,
        p: &AutomationProject,
        inventory: &mut Inventory,
        d: Deadline,
    ) -> Outcome<Assets> {
        let build = match self.build {
            Value::String(s) => s,
            Value::Number(n) if n.is_u64() => n.to_string(),
            _ => return Err(invalid("Invalid asset build number.")),
        };
        if p.app.name.as_ref().is_some_and(|s| s != &self.app)
            || p.app
                .bundle_id
                .as_ref()
                .is_some_and(|s| s != &self.bundle_id)
            || p.asc_id().is_some_and(|s| s != self.asc_app_id)
            || p.spec
                .release
                .build_number
                .as_ref()
                .is_some_and(|s| s != &build)
            || self.app.trim().is_empty()
            || self.bundle_id.is_empty()
            || !identifier(&build)
            || self.asc_app_id.is_empty()
            || !self.asc_app_id.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(invalid(
                "Asset manifest app, ASC app ID, bundle ID or build differs from the selected target.",
            ));
        }
        if !matches!(self.candidate_source.len(), 40 | 64)
            || !self.candidate_source.bytes().all(|b| b.is_ascii_hexdigit())
            || self.design.approval.trim().is_empty()
        {
            return Err(invalid(
                "Supply the creative candidateSource revision and design.approval reference.",
            ));
        }
        let mut assets = Assets::default();
        let mut displays = BTreeSet::new();
        for group in self.screenshots.into_values() {
            if !device_size(
                &group.cli_device_type,
                &group.asc_display_type,
                group.width,
                group.height,
            ) || !displays.insert(group.asc_display_type.clone())
                || group.asc_set_id.as_deref().is_some_and(|s| !identifier(s))
            {
                return Err(invalid(
                    "Check the unique screenshot device, ASC display type, set ID and pixel dimensions.",
                ));
            }
            if group.status.as_deref() == Some("APPROVED_EXCEPTION")
                && group.files.is_empty()
                && group.asc_set_id.is_none()
                && group.cli_device_type == "IPHONE_61"
                && group.note.as_deref().is_some_and(|s| !s.trim().is_empty())
            {
                inventory
                    .scaling_exceptions
                    .push(format!("{}:{}", self.locale, group.cli_device_type));
                continue;
            }
            let dir = group
                .directory
                .ok_or_else(|| invalid("Provide a screenshot directory."))?;
            if !(1..=10).contains(&group.files.len()) {
                return Err(invalid("Use 1–10 screenshots per device and locale."));
            }
            let mut images = Vec::new();
            let mut hashes = BTreeSet::new();
            for (index, shot) in group.files.into_iter().enumerate() {
                if shot.ordinal != index + 1
                    || Path::new(&shot.file).file_name().and_then(|s| s.to_str())
                        != Some(shot.file.as_str())
                    || !hashes.insert(shot.sha256.clone())
                {
                    return Err(invalid(
                        "Use unique screenshots in contiguous ordinal order, with one filename per slot.",
                    ));
                }
                let image = Image {
                    locale: self.locale.clone(),
                    kind: group.asc_display_type.clone(),
                    width: group.width,
                    height: group.height,
                    path: dir.join(shot.file),
                    id: shot.asc_asset_id,
                    placement_id: None,
                    sha256: shot.sha256,
                    md5: String::new(),
                    bytes: 0,
                };
                images.push(image.validate(&p.root, inventory, d)?);
            }
            assets.groups.insert(
                group.asc_display_type,
                Screenshots {
                    device: group.cli_device_type,
                    id: group.asc_set_id,
                    images,
                },
            );
        }
        if !assets.groups.contains_key("APP_IPHONE_61")
            && !assets.groups.contains_key("APP_IPHONE_67")
        {
            return Err(invalid(
                "Provide an approved Dynamic Island medium or large screenshot set.",
            ));
        }
        if assets.groups.keys().any(|key| key.starts_with("APP_IPAD"))
            && !assets.groups.contains_key("APP_IPAD_PRO_3GEN_129")
        {
            return Err(invalid("Provide the required iPad 13-inch screenshot set."));
        }
        for creative in self.placements {
            let image = creative
                .image(&self.locale, false)?
                .validate(&p.root, inventory, d)?;
            if matches!(
                image.kind.as_str(),
                "PRODUCT_PAGE_HEADER_ASSET" | "APP_STORE_SEARCH_RESULTS_ASSET"
            ) && assets
                .placements
                .insert(image.kind.clone(), image)
                .is_some()
            {
                return Err(invalid("Duplicate placement type for a locale."));
            }
        }
        if let Some(event) = self.event {
            if !identifier(&event.key)
                || event.deep_link.len() > 2048
                || event.deep_link.contains(char::is_whitespace)
                || event
                    .deep_link
                    .split_once("://")
                    .is_none_or(|(scheme, route)| {
                        !identifier(scheme)
                            || route.is_empty()
                            || matches!(
                                scheme.to_ascii_lowercase().as_str(),
                                "file" | "javascript" | "http" | "data"
                            )
                    })
                || event
                    .asc_event_id
                    .as_deref()
                    .is_some_and(|s| !identifier(s))
                || event
                    .asc_localization_id
                    .as_deref()
                    .is_some_and(|s| !identifier(s))
            {
                return Err(invalid(
                    "Check the in-app event key, deep link and ASC identity.",
                ));
            }
            let mut images = BTreeMap::new();
            for file in event.files {
                let image = file
                    .image(&self.locale, true)?
                    .validate(&p.root, inventory, d)?;
                if images.insert(image.kind.clone(), image).is_some() {
                    return Err(invalid("Duplicate event image type."));
                }
            }
            if images.len() != 2 {
                return Err(invalid("Supply event card and details images."));
            }
            inventory.event_keys.insert(event.key.clone());
            assets.event = Some(EventAssets {
                key: event.key,
                deep_link: event.deep_link,
                id: event.asc_event_id,
                localization_id: event.asc_localization_id,
                images,
            });
        }
        Ok(assets)
    }
}

pub(super) fn creative_size(kind: &str, w: u32, h: u32) -> bool {
    match kind {
        "EVENT_CARD_ASSET" => {
            (1920..=3840).contains(&w) && (1080..=2160).contains(&h) && 9 * w == 16 * h
        }
        "EVENT_DETAILS_PAGE_ASSET" => {
            (1920..=3840).contains(&h) && (1080..=2160).contains(&w) && 9 * h == 16 * w
        }
        "PRODUCT_PAGE_HEADER_ASSET" => (w, h) == (3840, 1646),
        "APP_STORE_SEARCH_RESULTS_ASSET" => (w, h) == (3840, 2560),
        "SEARCH_RESULTS_MOCKUP" | "PROMOTION_MOCKUP" => w > 0 && h > 0,
        _ => false,
    }
}

impl Creative {
    fn image(self, locale: &str, event: bool) -> Outcome<Image> {
        let (w, h) = (self.width, self.height);
        if event != self.kind.starts_with("EVENT_") || !creative_size(&self.kind, w, h) {
            return Err(invalid(
                "Unsupported creative type or dimensions for this placement or event.",
            ));
        }
        Ok(Image {
            locale: locale.into(),
            kind: self.kind,
            width: w,
            height: h,
            path: self.path,
            sha256: self.sha256,
            id: if event {
                self.asc_asset_id
            } else {
                self.asc_image_id
            },
            placement_id: self.asc_placement_id,
            md5: String::new(),
            bytes: 0,
        })
    }
}
