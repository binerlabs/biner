use crate::{
    plan::hash,
    workflow::{read, safe, save, valid_id},
};
use clap::ValueEnum;
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Cursor, Read},
    path::Path,
};

pub(super) const LIB: &str = "docs/design/references";
pub(super) const STATE: &str = "docs/design/references/library.json";
pub(super) const CATALOG: &str = "docs/design/references/catalog.json";
pub(super) const PINS: &str = "docs/design/REFERENCES.json";
pub(super) const MAX_JSON: usize = 1024 * 1024;
pub(super) const MAX_IMAGE: usize = 20 * 1024 * 1024;
const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 24_000_000;
const IGNORE: &str = "docs/design/references/.gitignore";
const IGNORE_RULE: &str = "# Biner private reference collections and cache\n*\n!.gitignore\n";

pub(super) const CATEGORIES: &[&str] = &[
    "mobile-ui",
    "desktop-ui",
    "web-app",
    "landing-page",
    "onboarding",
    "paywall",
    "app-icon",
    "app-store-screenshots",
    "illustrations",
    "3d-artwork",
    "marketing-creative",
    "email",
];

#[derive(Clone, Copy, Default, Deserialize, Serialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Storage {
    #[default]
    Local,
    R2,
}

impl Storage {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::R2 => "r2",
        }
    }
}

#[derive(
    Clone, Copy, Default, Deserialize, Serialize, ValueEnum, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "lowercase")]
pub(super) enum Role {
    #[default]
    Primary,
    Optional,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Selection {
    pub id: String,
    pub version: u32,
    pub surface: String,
    pub role: Role,
    #[serde(rename = "use")]
    pub intended_use: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub schema: u32,
    pub storage: Storage,
    pub prefix: String,
    pub selections: Vec<Selection>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema: 1,
            storage: Storage::Local,
            prefix: "biner-references/v1".into(),
            selections: Vec::new(),
        }
    }
}

pub(super) fn state(root: &Path) -> Result<State, String> {
    let state = optional::<State>(root, STATE)?.unwrap_or_default();
    schema(state.schema, STATE)?;
    if !valid_prefix(&state.prefix) {
        return Err(format!("Invalid R2 prefix in {STATE}."));
    }
    let mut surfaces = BTreeSet::new();
    let mut keys = BTreeSet::new();
    for selection in &state.selections {
        selection.validate()?;
        if !keys.insert((&selection.surface, &selection.id))
            || (selection.role == Role::Primary && !surfaces.insert(&selection.surface))
        {
            return Err(format!("Conflicting selections in {STATE}."));
        }
    }
    Ok(state)
}

impl Selection {
    fn validate(&self) -> Result<(), String> {
        validate_identity(&self.id, self.version)?;
        check_id(&self.surface, "surface")?;
        metadata(&self.intended_use, "intended use", false)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Format {
    Png,
    Jpeg,
    Webp,
}

impl Format {
    pub(super) fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }
    fn image(self) -> ImageFormat {
        match self {
            Self::Png => ImageFormat::Png,
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Webp => ImageFormat::WebP,
        }
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub id: String,
    pub version: u32,
    pub collection: String,
    pub category: String,
    pub tags: Vec<String>,
    pub source: String,
    pub captured: Option<String>,
    pub provenance: String,
    pub characteristics: String,
    pub adaptation: String,
    pub fingerprint: String,
    pub format: Format,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

impl Entry {
    fn validate(&self) -> Result<(), String> {
        validate_identity(&self.id, self.version)?;
        check_category(&self.category)?;
        check_fingerprint(&self.fingerprint)?;
        metadata(&self.collection, "collection", true)?;
        metadata(&self.source, "source", true)?;
        metadata(&self.provenance, "provenance", true)?;
        metadata(&self.characteristics, "characteristics", false)?;
        metadata(&self.adaptation, "adaptation note", false)?;
        check_date(self.captured.as_deref())?;
        check_tags(&self.tags)?;
        if self.bytes == 0 || self.bytes > MAX_IMAGE {
            return Err("Invalid reference byte count.".into());
        }
        check_dimensions(self.width, self.height)
    }

    pub(super) fn original(&self) -> String {
        original(&self.category, &self.fingerprint, self.format)
    }

    pub(super) fn cache(&self) -> String {
        cache(&self.fingerprint, self.format)
    }

    pub(super) fn thumbnail(&self) -> String {
        format!("{LIB}/thumbnails/{}.png", self.fingerprint)
    }

    pub(super) fn object_key(&self) -> String {
        object_key(&self.fingerprint, self.format)
    }

    pub(super) fn spec(&self) -> String {
        format!("{}@{}", self.id, self.version)
    }

    pub(super) fn available(&self, root: &Path) -> Result<String, String> {
        available(root, self.original(), self.cache(), &self.fingerprint)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalog {
    pub schema: u32,
    pub entries: Vec<Entry>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            schema: 1,
            entries: Vec::new(),
        }
    }
}

impl Catalog {
    pub(super) fn validate(&self) -> Result<(), String> {
        schema(self.schema, "reference catalog")?;
        let mut versions = BTreeSet::new();
        for entry in &self.entries {
            entry.validate()?;
            if !versions.insert((&entry.id, entry.version)) {
                return Err(format!("Duplicate reference version {}.", entry.spec()));
            }
        }
        Ok(())
    }

    pub(super) fn load(root: &Path) -> Result<Self, String> {
        let catalog = optional::<Self>(root, CATALOG)?.unwrap_or_default();
        catalog.validate().map_err(|e| format!("{CATALOG}: {e}"))?;
        Ok(catalog)
    }

    pub(super) fn find(&self, target: &Target) -> Option<&Entry> {
        self.entries
            .iter()
            .filter(|entry| target.matches(entry))
            .max_by_key(|entry| entry.version)
    }

    pub(super) fn exact(&self, id: &str, version: u32) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.id == id && entry.version == version)
    }

    pub(super) fn merge(&mut self, incoming: &Self) -> Result<bool, String> {
        let mut changed = false;
        for entry in &incoming.entries {
            match self.exact(&entry.id, entry.version) {
                Some(existing) if existing != entry => {
                    return Err(format!(
                        "Conflicting immutable reference {}. Keep both sources, then publish the intended content as a new version or use a different R2 prefix.",
                        entry.spec()
                    ));
                }
                Some(_) => (),
                None => {
                    self.entries.push(entry.clone());
                    changed = true;
                }
            }
        }
        if changed {
            self.entries.sort_unstable_by(|left, right| {
                (&left.id, left.version).cmp(&(&right.id, right.version))
            });
        }
        Ok(changed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Target {
    pub id: String,
    pub version: Option<u32>,
}

impl Target {
    pub(super) fn parse(input: &str) -> Result<Self, String> {
        let (id, version) = match input.split_once('@') {
            Some((id, number)) => (
                id,
                Some(
                    number
                        .parse::<u32>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("Expected ID or ID@positive-version.")?,
                ),
            ),
            None => (input, None),
        };
        check_id(id, "reference ID")?;
        Ok(Self {
            id: id.to_owned(),
            version,
        })
    }

    pub(super) fn matches(&self, entry: &Entry) -> bool {
        entry.id == self.id && self.version.is_none_or(|version| entry.version == version)
    }

    pub(super) fn spec(&self) -> String {
        if let Some(version) = self.version {
            format!("{}@{version}", self.id)
        } else {
            self.id.clone()
        }
    }

    pub(super) fn exact(id: &str, version: u32) -> Self {
        Self {
            id: id.to_owned(),
            version: Some(version),
        }
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Pin {
    #[serde(flatten)]
    pub selection: Selection,
    pub category: String,
    pub format: Format,
    pub path: String,
    pub object_key: Option<String>,
    pub fingerprint: String,
    pub source: String,
    pub provenance: String,
    pub captured: Option<String>,
    pub unavailable: Option<String>,
}

impl Pin {
    pub(super) fn from_entry(
        selection: Selection,
        entry: &Entry,
        path: String,
        storage: Storage,
    ) -> Self {
        Self {
            selection,
            category: entry.category.clone(),
            format: entry.format,
            path,
            object_key: (storage == Storage::R2).then(|| entry.object_key()),
            fingerprint: entry.fingerprint.clone(),
            source: entry.source.clone(),
            provenance: entry.provenance.clone(),
            captured: entry.captured.clone(),
            unavailable: None,
        }
    }

    fn paths(&self) -> (String, String) {
        (
            original(&self.category, &self.fingerprint, self.format),
            cache(&self.fingerprint, self.format),
        )
    }

    pub(super) fn resolve(&self, root: &Path) -> Result<String, String> {
        let target = Target::exact(&self.selection.id, self.selection.version).spec();
        if let Some(reason) = &self.unavailable {
            return Err(format!(
                "Pinned reference {target} for {} was recorded unavailable: {reason}. Restore it and re-pin, or explicitly replace it.",
                self.selection.surface
            ));
        }
        let (original, cache) = self.paths();
        let (first, fallback) = if self.path == original {
            (original, cache)
        } else {
            (cache, original)
        };
        available(root, first, fallback, &self.fingerprint).map_err(|error| format!(
            "Pinned reference {target} for {}: {error} Restore the exact original, run `biner refs sync {target}` in R2 mode, or explicitly replace the pin.", self.selection.surface
        ))
    }

    fn validate(&self) -> Result<(), String> {
        self.selection.validate()?;
        check_category(&self.category)?;
        check_fingerprint(&self.fingerprint)?;
        metadata(&self.source, "source", true)?;
        metadata(&self.provenance, "provenance", true)?;
        check_date(self.captured.as_deref())?;
        if let Some(reason) = &self.unavailable {
            metadata(reason, "unavailable reason", true)?;
        }
        let (original, cache) = self.paths();
        if self.path != original && self.path != cache {
            return Err(
                "Reference pin has an invalid path for its fingerprint and category.".into(),
            );
        }
        if self
            .object_key
            .as_ref()
            .is_some_and(|key| key != &object_key(&self.fingerprint, self.format))
        {
            return Err("Reference pin has an invalid R2 object key.".into());
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pins {
    pub schema: u32,
    pub pins: Vec<Pin>,
}

impl Pins {
    pub(super) fn load(root: &Path) -> Result<Self, String> {
        Self::load_for(root, None)
    }

    pub(super) fn load_for(root: &Path, surfaces: Option<&[String]>) -> Result<Self, String> {
        let mut pins = optional::<Self>(root, PINS)?.unwrap_or_else(|| Self {
            schema: 1,
            pins: Vec::new(),
        });
        schema(pins.schema, PINS)?;
        if let Some(surfaces) = surfaces {
            pins.pins
                .retain(|pin| surfaces.contains(&pin.selection.surface));
        }
        let mut primaries = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for pin in &pins.pins {
            pin.validate().map_err(|e| format!("{PINS}: {e}"))?;
            let selection = &pin.selection;
            if !keys.insert((&selection.surface, &selection.id))
                || (selection.role == Role::Primary && !primaries.insert(&selection.surface))
            {
                return Err(format!("Conflicting pins in {PINS}."));
            }
        }
        for pin in &pins.pins {
            if !primaries.contains(&pin.selection.surface) {
                return Err(format!(
                    "Surface {} has no primary reference in {PINS}.",
                    pin.selection.surface
                ));
            }
        }
        Ok(pins)
    }
}

fn original(category: &str, fingerprint: &str, format: Format) -> String {
    format!("{LIB}/{category}/{fingerprint}.{}", format.ext())
}

fn cache(fingerprint: &str, format: Format) -> String {
    format!("{LIB}/cache/{fingerprint}.{}", format.ext())
}

fn object_key(fingerprint: &str, format: Format) -> String {
    format!("objects/{fingerprint}.{}", format.ext())
}

fn available(
    root: &Path,
    original: String,
    cache: String,
    fingerprint: &str,
) -> Result<String, String> {
    match verify(root, &original, fingerprint) {
        Ok(()) => Ok(original),
        Err(first) => verify(root, &cache, fingerprint)
            .map(|()| cache)
            .map_err(|second| format!("{first} {second}")),
    }
}

fn optional<T: DeserializeOwned>(root: &Path, relative: &str) -> Result<Option<T>, String> {
    if exists(root, relative)? {
        serde_json::from_str(&read(root, relative)?)
            .map(Some)
            .map_err(|e| format!("Invalid JSON in {relative}: {e}"))
    } else {
        Ok(None)
    }
}

pub(super) fn exists(root: &Path, relative: &str) -> Result<bool, String> {
    safe(root, relative)?
        .try_exists()
        .map_err(|e| format!("Cannot inspect {relative}: {e}"))
}

pub(super) fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > MAX_JSON {
        return Err("Reference JSON exceeds the 1 MiB limit; split this catalog into separate projects or prefixes.".into());
    }
    Ok(bytes)
}

pub(super) fn protect(root: &Path) -> Result<(), String> {
    if let Some((path, rules, overwrite)) = protection_change(root)? {
        save(root, &path, &rules, overwrite)?;
    }
    Ok(())
}

pub(super) fn protection_change(root: &Path) -> Result<Option<(String, Vec<u8>, bool)>, String> {
    let old = exists(root, IGNORE)?;
    let mut rules = if old {
        read(root, IGNORE)?
    } else {
        String::new()
    };
    if rules.ends_with(IGNORE_RULE) {
        return Ok(None);
    }
    if !rules.is_empty() && !rules.ends_with('\n') {
        rules.push('\n');
    }
    rules.push_str(IGNORE_RULE);
    Ok(Some((IGNORE.into(), rules.into_bytes(), old)))
}

pub(super) fn save_json(root: &Path, relative: &str, value: &impl Serialize) -> Result<(), String> {
    save(root, relative, &json_bytes(value)?, exists(root, relative)?)
}

pub(super) fn read_image(path: &Path) -> Result<Vec<u8>, String> {
    let info = fs::symlink_metadata(path).map_err(|e| format!("Cannot read image: {e}"))?;
    if !info.is_file() || info.file_type().is_symlink() {
        return Err("Expected a regular image file, not a directory or link.".into());
    }
    if info.len() > MAX_IMAGE as u64 {
        return Err("Image exceeds the 20 MiB input limit.".into());
    }
    let mut bytes = Vec::with_capacity(info.len() as usize);
    File::open(path)
        .map_err(|e| format!("Cannot open image: {e}"))?
        .take(MAX_IMAGE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Cannot read image: {e}"))?;
    if bytes.len() > MAX_IMAGE {
        return Err("Image exceeds the 20 MiB input limit.".into());
    }
    Ok(bytes)
}

pub(super) fn verify(root: &Path, relative: &str, fingerprint: &str) -> Result<(), String> {
    if !exists(root, relative)? {
        return Err(format!("Missing image at {relative}."));
    }
    let bytes = read_image(&safe(root, relative)?).map_err(|e| format!("{relative}: {e}"))?;
    if hash(&bytes) != fingerprint {
        return Err(format!("Image at {relative} has a different fingerprint."));
    }
    Ok(())
}

pub(super) fn decode(bytes: &[u8]) -> Result<(Format, DynamicImage), String> {
    let format = match image::guess_format(bytes) {
        Ok(ImageFormat::Png) => Format::Png,
        Ok(ImageFormat::Jpeg) => Format::Jpeg,
        Ok(ImageFormat::WebP) => Format::Webp,
        _ => return Err("Unsupported image format; use PNG, JPEG or WebP.".into()),
    };
    let reader = || ImageReader::with_format(Cursor::new(bytes), format.image());
    let (width, height) = reader()
        .into_dimensions()
        .map_err(|e| format!("Invalid image header: {e}"))?;
    check_dimensions(width, height)?;
    let mut limited = reader();
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(256 * 1024 * 1024);
    limited.limits(limits);
    let image = limited
        .decode()
        .map_err(|e| format!("Cannot decode image: {e}"))?;
    Ok((format, image))
}

pub(super) fn save_thumbnail(
    root: &Path,
    entry: &Entry,
    image: &DynamicImage,
) -> Result<(), String> {
    let path = entry.thumbnail();
    save(root, &path, &thumbnail_png(image)?, exists(root, &path)?)
}

pub(super) const THUMBNAIL_SIDE: u32 = 320;

pub(super) fn thumbnail_png(image: &DynamicImage) -> Result<Vec<u8>, String> {
    let (width, height) = (image.width(), image.height());
    let resized = (width > THUMBNAIL_SIDE || height > THUMBNAIL_SIDE)
        .then(|| image.thumbnail(width.min(THUMBNAIL_SIDE), height.min(THUMBNAIL_SIDE)));
    let image = resized.as_ref().unwrap_or(image);
    let mut thumbnail = Cursor::new(Vec::new());
    if image.color().bytes_per_pixel() > 4 {
        image.to_rgba8().write_to(&mut thumbnail, ImageFormat::Png)
    } else {
        image.write_to(&mut thumbnail, ImageFormat::Png)
    }
    .map_err(|e| format!("Cannot encode thumbnail: {e}"))?;
    Ok(thumbnail.into_inner())
}

pub(super) fn check_dimensions(width: u32, height: u32) -> Result<(), String> {
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(
            "Image exceeds the 8192-pixel side or 24 megapixel limit, or has empty dimensions."
                .into(),
        );
    }
    Ok(())
}

fn schema(value: u32, description: &str) -> Result<(), String> {
    if value == 1 {
        Ok(())
    } else {
        Err(format!(
            "Unsupported schema {value} in {description}; expected 1."
        ))
    }
}

pub(super) fn check_id(value: &str, description: &str) -> Result<(), String> {
    if valid_id(value) {
        Ok(())
    } else {
        Err(format!(
            "Invalid {description}; use up to 80 ASCII letters, digits, hyphens or underscores."
        ))
    }
}

pub(super) fn check_category(value: &str) -> Result<(), String> {
    check_id(value, "category")?;
    if matches!(
        value.to_ascii_lowercase().as_str(),
        "cache" | "thumbnails" | "con" | "prn" | "aux" | "nul"
    ) {
        return Err("Reserved reference category.".into());
    }
    Ok(())
}

fn validate_identity(id: &str, version: u32) -> Result<(), String> {
    check_id(id, "reference ID")?;
    if version == 0 {
        return Err("Reference versions start at 1.".into());
    }
    Ok(())
}

pub(super) fn valid_prefix(prefix: &str) -> bool {
    prefix.len() <= 128 && prefix.split('/').all(valid_id)
}

pub(super) fn check_fingerprint(value: &str) -> Result<(), String> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err("Invalid SHA-256 fingerprint.".into());
    }
    Ok(())
}

pub(super) fn metadata(value: &str, description: &str, required: bool) -> Result<(), String> {
    let lower = value.to_ascii_lowercase();
    if (required && value.trim().is_empty())
        || value.len() > 1024
        || value.chars().any(char::is_control)
        || lower.contains("x-amz-signature=")
        || lower.contains("x-amz-credential=")
        || lower.contains("x-amz-security-token=")
    {
        return Err(format!(
            "Invalid {description}; use at most 1024 bytes of plain text with no signed URLs."
        ));
    }
    Ok(())
}

pub(super) fn check_tags(tags: &[String]) -> Result<(), String> {
    if tags.len() > 24 {
        return Err("Use no more than 24 tags per reference.".into());
    }
    for tag in tags {
        metadata(tag, "tag", true)?;
    }
    Ok(())
}

pub(super) fn check_date(value: Option<&str>) -> Result<(), String> {
    let Some(value) = value else {
        return Ok(());
    };
    let bytes = value.as_bytes();
    let invalid = || "Capture date must be YYYY-MM-DD.".to_owned();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, byte)| i == 4 || i == 7 || byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    let year = value[..4].parse::<u32>().map_err(|_| invalid())?;
    let month = value[5..7].parse::<u32>().map_err(|_| invalid())?;
    let day = value[8..].parse::<u32>().map_err(|_| invalid())?;
    let days = match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    };
    if year == 0 || day == 0 || day > days {
        return Err(invalid());
    }
    Ok(())
}
