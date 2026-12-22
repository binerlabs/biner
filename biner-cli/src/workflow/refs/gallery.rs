use super::{
    model::*,
    r2::{Client, Request, Response, no_bucket},
};
use crate::{
    plan::hash,
    workflow::{next, safe, save, transaction},
};
use clap::Args;
use image::{DynamicImage, ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Write as _,
    fs,
    io::Cursor,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const PREFIX: &str = "biner-gallery/v1";
const INDEX: &str = "index.json";
const MAX_THUMBNAIL: usize = 512 * 1024;
const MAX_BATCH: usize = 32;
const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;

#[derive(Args)]
pub(super) struct GalleryArgs {
    /// Match an ID, title or category (case insensitive).
    #[arg(long)]
    search: Option<String>,
    #[arg(long)]
    category: Option<String>,
    /// Fetch only the verified small image into an external temporary cache.
    #[arg(long, value_name = "ID@V", conflicts_with_all = ["search", "category"])]
    thumbnail: Option<String>,
}

#[derive(Args)]
pub(super) struct CollectArgs {
    /// First pick per surface is primary; additional picks are optional.
    #[arg(long = "pick", value_name = "SURFACE=ID@V", required = true)]
    picks: Vec<String>,
    /// Allow replacing changed pins for the surfaces in this batch only.
    #[arg(long)]
    replace: bool,
    /// Attribute the selections to this active sprint and require its declared surfaces.
    #[arg(long, value_name = "ID")]
    sprint: Option<String>,
}

#[derive(Args)]
pub(super) struct PublishArgs {
    /// Exact local versions; their original bytes and generated thumbnails become public.
    #[arg(value_name = "ID@V", required_unless_present = "samples")]
    references: Vec<String>,
    /// Publish only Biner's bundled sample images.
    #[arg(long, conflicts_with = "references")]
    samples: bool,
    /// Write the bundled sample object tree to a new directory inside the project, without uploading.
    #[arg(long, value_name = "DIR", requires = "samples")]
    export: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    fingerprint: String,
    bytes: usize,
}

impl Blob {
    fn of(bytes: &[u8]) -> Self {
        Self {
            fingerprint: hash(bytes),
            bytes: bytes.len(),
        }
    }

    fn validate(&self, limit: usize) -> Result<(), String> {
        check_fingerprint(&self.fingerprint)?;
        if self.bytes == 0 || self.bytes > limit {
            return Err("Invalid gallery object byte count.".into());
        }
        Ok(())
    }

    fn verify(&self, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() != self.bytes || hash(bytes) != self.fingerprint {
            return Err("Gallery object did not match its index fingerprint or length.".into());
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Original {
    blob: Blob,
    format: Format,
    width: u32,
    height: u32,
}

impl Original {
    fn key(&self) -> String {
        format!("originals/{}.{}", self.blob.fingerprint, self.format.ext())
    }

    fn validate(&self) -> Result<(), String> {
        self.blob.validate(MAX_IMAGE)?;
        check_dimensions(self.width, self.height)
    }

    fn verify(&self, bytes: &[u8]) -> Result<DynamicImage, String> {
        self.blob.verify(bytes)?;
        let (format, image) = decode(bytes)?;
        if format != self.format || image.width() != self.width || image.height() != self.height {
            return Err("Gallery original format or dimensions did not match its index.".into());
        }
        Ok(image)
    }

    fn content_type(&self) -> &'static str {
        match self.format {
            Format::Png => "image/png",
            Format::Jpeg => "image/jpeg",
            Format::Webp => "image/webp",
        }
    }
}

fn thumbnail_key(blob: &Blob) -> String {
    format!("thumbnails/{}.png", blob.fingerprint)
}

fn verify_thumbnail(blob: &Blob, bytes: &[u8]) -> Result<(), String> {
    blob.validate(MAX_THUMBNAIL)?;
    blob.verify(bytes)?;
    let reader = || ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let (width, height) = reader()
        .into_dimensions()
        .map_err(|_| "Invalid gallery PNG thumbnail.")?;
    if !(1..=THUMBNAIL_SIDE).contains(&width) || !(1..=THUMBNAIL_SIDE).contains(&height) {
        return Err("Gallery thumbnail exceeds 320 pixels on a side.".into());
    }
    reader()
        .decode()
        .map_err(|_| "Invalid gallery PNG thumbnail.")?;
    Ok(())
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GalleryEntry {
    id: String,
    version: u32,
    title: String,
    category: String,
    original: Original,
    thumbnail: Blob,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema: u32,
    entries: Vec<GalleryEntry>,
}

impl Index {
    fn empty() -> Self {
        Self {
            schema: 1,
            entries: Vec::new(),
        }
    }

    fn parse(data: &[u8]) -> Result<Self, String> {
        let index = serde_json::from_slice::<Self>(data)
            .map_err(|_| "Invalid JSON in the gallery index.")?;
        if index.schema != 1 {
            return Err("Unsupported gallery index schema; expected 1.".into());
        }
        let mut seen = BTreeSet::new();
        for entry in &index.entries {
            check_id(&entry.id, "gallery reference ID")?;
            check_category(&entry.category)?;
            metadata(&entry.title, "gallery title", true)?;
            entry.original.validate()?;
            entry.thumbnail.validate(MAX_THUMBNAIL)?;
            if entry.version == 0 || !seen.insert((&entry.id, entry.version)) {
                return Err("Invalid or duplicate reference version in the gallery index.".into());
            }
        }
        Ok(index)
    }
}

struct Sample {
    id: &'static str,
    title: &'static str,
    category: &'static str,
    bytes: &'static [u8],
}

impl Sample {
    fn original(&self) -> Result<Original, String> {
        let (width, height) = ImageReader::with_format(Cursor::new(self.bytes), ImageFormat::Png)
            .into_dimensions()
            .map_err(|_| "Invalid bundled gallery image.")?;
        Ok(Original {
            blob: Blob::of(self.bytes),
            format: Format::Png,
            width,
            height,
        })
    }
}

macro_rules! sample {
    ($id:literal, $title:literal, $category:literal) => {
        Sample {
            id: $id,
            title: $title,
            category: $category,
            bytes: include_bytes!(concat!("../../../assets/gallery/", $id, ".png")),
        }
    };
}

const SAMPLES: &[Sample] = &[
    sample!("app-icon-1", "Bloom Icon", "app-icon"),
    sample!("app-icon-2", "Lunar Icon", "app-icon"),
    sample!("app-ui-1", "Daily Rhythm", "app-ui"),
    sample!("app-ui-2", "Evening Tide", "app-ui"),
    sample!(
        "app-store-screenshots-1",
        "Small Wins Campaign",
        "app-store-screenshots"
    ),
    sample!(
        "app-store-screenshots-2",
        "Stillness Campaign",
        "app-store-screenshots"
    ),
    sample!("onboarding-1", "Quiet Onboarding", "onboarding"),
    sample!("paywall-1", "Yearly Offer", "paywall"),
    sample!("landing-page-1", "Sprig Landing Page", "landing-page"),
    sample!("illustrations-1", "Orbit Illustration", "illustrations"),
];

pub(super) fn validate_private_prefix(prefix: &str) -> Result<(), String> {
    if prefix == PREFIX
        || PREFIX
            .strip_prefix(prefix)
            .is_some_and(|tail| tail.starts_with('/'))
        || prefix
            .strip_prefix(PREFIX)
            .is_some_and(|tail| tail.starts_with('/'))
    {
        return Err(
            "The shared gallery R2 prefix is reserved; choose a separate private prefix.".into(),
        );
    }
    Ok(())
}

fn exact(input: &str) -> Result<Target, String> {
    let target = Target::parse(input)?;
    if target.version.is_none() {
        return Err("An exact gallery version is required; use ID@V.".into());
    }
    Ok(target)
}

fn http_error(response: &Response, action: &str) -> String {
    format!("Could not {action} (HTTP {}).", response.status)
}

fn get(client: &Client, key: &str, limit: usize, action: &str) -> Result<Vec<u8>, String> {
    let response = client.request(key, Request::Get, limit)?;
    if response.status != 200 {
        return Err(http_error(&response, action));
    }
    Ok(response.body)
}

enum Source {
    Bundled,
    Remote(Client, Index),
}

impl Source {
    fn configured_base() -> Result<Cow<'static, str>, String> {
        match env::var("BINER_GALLERY_URL") {
            Ok(base) => Ok(Cow::Owned(base)),
            Err(env::VarError::NotPresent) => {
                Ok(Cow::Borrowed(crate::workflow::DEFAULT_GALLERY_URL))
            }
            Err(env::VarError::NotUnicode(_)) => Err("Invalid BINER_GALLERY_URL.".into()),
        }
    }

    fn load() -> Result<Self, String> {
        Self::at(&Self::configured_base()?)
    }

    fn at(base: &str) -> Result<Self, String> {
        if base.is_empty() {
            return Ok(Self::Bundled);
        }
        let client = Client::public_gallery(base)?;
        let index = Index::parse(&get(
            &client,
            INDEX,
            MAX_JSON,
            "read the public gallery index",
        )?)?;
        Ok(Self::Remote(client, index))
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Bundled => "bundled",
            Self::Remote(..) => "r2",
        }
    }

    fn find(&self, target: &Target) -> Result<Reference<'_>, String> {
        match self {
            Self::Bundled => SAMPLES
                .iter()
                .find(|s| target.id == s.id && target.version == Some(1))
                .map(Reference::Bundled),
            Self::Remote(client, index) => index
                .entries
                .iter()
                .find(|entry| target.id == entry.id && target.version == Some(entry.version))
                .map(|entry| Reference::Remote(client, entry)),
        }
        .ok_or_else(|| format!("Gallery reference {} was not found.", target.spec()))
    }
}

enum Reference<'a> {
    Bundled(&'a Sample),
    Remote(&'a Client, &'a GalleryEntry),
}

impl<'a> Reference<'a> {
    fn details(&self) -> (&str, u32, &str, &str) {
        match self {
            Self::Bundled(sample) => (sample.id, 1, sample.title, sample.category),
            Self::Remote(_, entry) => (&entry.id, entry.version, &entry.title, &entry.category),
        }
    }

    fn original(&self) -> Result<Original, String> {
        match self {
            Self::Bundled(sample) => sample.original(),
            Self::Remote(_, entry) => Ok(entry.original.clone()),
        }
    }

    fn bytes(&self, original: &Original) -> Result<Cow<'a, [u8]>, String> {
        match self {
            Self::Bundled(sample) => Ok(Cow::Borrowed(sample.bytes)),
            Self::Remote(client, _) => get(
                client,
                &original.key(),
                original.blob.bytes,
                "download the selected gallery original",
            )
            .map(Cow::Owned),
        }
    }

    fn thumbnail(&self, root: &Path) -> Result<PathBuf, String> {
        let cached = ThumbnailCache::new(root)?;
        match self {
            Self::Bundled(sample) => {
                let (_, image) = decode(sample.bytes)?;
                let bytes = thumbnail_png(&image)?;
                cached.store(&Blob::of(&bytes), &bytes)
            }
            Self::Remote(client, entry) => {
                if let Some(path) = cached.find(&entry.thumbnail)? {
                    return Ok(path);
                }
                let bytes = get(
                    client,
                    &thumbnail_key(&entry.thumbnail),
                    entry.thumbnail.bytes,
                    "download the gallery thumbnail",
                )?;
                cached.store(&entry.thumbnail, &bytes)
            }
        }
    }
}

struct ThumbnailCache(PathBuf);

impl ThumbnailCache {
    fn new(root: &Path) -> Result<Self, String> {
        let dir = env::temp_dir()
            .canonicalize()
            .map_err(|_| "Cannot locate the system temporary directory.")?;
        if dir.starts_with(root) {
            return Err("The gallery thumbnail cache must be outside the project; set TMPDIR to an external directory.".into());
        }
        let uid = unsafe { libc::geteuid() };
        let cache = dir.join(format!("biner-gallery-thumbnails-{uid}"));
        match fs::DirBuilder::new().mode(0o700).create(&cache) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(_) => return Err("Cannot create the private gallery thumbnail cache.".into()),
        }
        let meta = fs::symlink_metadata(&cache)
            .map_err(|_| "Cannot inspect the gallery thumbnail cache.")?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err("The gallery thumbnail cache must be a private directory owned by the current user.".into());
        }
        Ok(Self(cache))
    }

    fn find(&self, blob: &Blob) -> Result<Option<PathBuf>, String> {
        let name = format!("{}.png", blob.fingerprint);
        let path = safe(&self.0, &name)?;
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Ok(info) if info.is_file() => {
                if info.len() != blob.bytes as u64 {
                    return Ok(None);
                }
                Ok(verify_thumbnail(blob, &read_image(&path)?)
                    .is_ok()
                    .then_some(path))
            }
            _ => Err("Cannot inspect the gallery thumbnail cache file.".into()),
        }
    }

    fn store(&self, blob: &Blob, bytes: &[u8]) -> Result<PathBuf, String> {
        if let Some(path) = self.find(blob)? {
            return Ok(path);
        }
        verify_thumbnail(blob, bytes)?;
        let name = format!("{}.png", blob.fingerprint);
        match save(&self.0, &name, bytes, exists(&self.0, &name)?) {
            Ok(()) => Ok(self.0.join(name)),
            Err(error) => self.find(blob)?.ok_or(error),
        }
    }
}

pub(crate) enum GalleryPreview {
    Native {
        png: Cow<'static, [u8]>,
        width: u32,
        height: u32,
    },
    Blocks(image::RgbImage),
}

pub(crate) fn gallery_preview(
    root: &Path,
    id: &str,
    native: bool,
) -> Result<GalleryPreview, String> {
    // Desktop cursor movement reuses the in-process index. A selector absent
    // from that index can be newly published; refresh it before reporting a miss.
    type Cached = Option<(Cow<'static, str>, Arc<Source>)>;
    static INDEX_CACHE: Mutex<Cached> = Mutex::new(None);
    let target = exact(id)?;
    let base = Source::configured_base()?;
    let source = {
        let mut cached = INDEX_CACHE
            .lock()
            .map_err(|_| "The gallery preview index is unavailable.")?;
        if let Some((endpoint, source)) = cached.as_ref()
            && endpoint == &base
            && (base.is_empty() || source.find(&target).is_ok())
        {
            Arc::clone(source)
        } else {
            let fetched = Arc::new(Source::at(&base)?);
            *cached = Some((base, Arc::clone(&fetched)));
            fetched
        }
    };
    let reference = source.find(&target)?;
    if !native {
        let path = reference.thumbnail(root)?;
        return image::open(path)
            .map(|im| GalleryPreview::Blocks(im.into_rgb8()))
            .map_err(|err| err.to_string());
    }
    let original = reference.original()?;
    let bytes = reference.bytes(&original)?;
    let image = original.verify(&bytes)?;
    // Keep the verified PNG intact for sharp type. Bound terminal uploads for
    // large photos and convert formats that the graphics protocol cannot read.
    const LIMIT: u32 = 2560;
    let (width, height) = (original.width, original.height);
    if original.format == Format::Png
        && width.max(height) <= LIMIT
        && bytes.len() <= 8 * 1024 * 1024
    {
        let png = match reference {
            Reference::Bundled(sample) => Cow::Borrowed(sample.bytes),
            Reference::Remote(..) => Cow::Owned(bytes.into_owned()),
        };
        return Ok(GalleryPreview::Native { png, width, height });
    }
    let image = if width.max(height) > LIMIT {
        image.resize(LIMIT, LIMIT, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let mut png = Cursor::new(Vec::new());
    image
        .into_rgba8()
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|err| format!("Cannot encode image for terminal preview: {err}"))?;
    Ok(GalleryPreview::Native {
        png: Cow::Owned(png.into_inner()),
        width,
        height,
    })
}

pub(super) fn browse(root: &Path, args: GalleryArgs) -> Result<Value, String> {
    if let Some(thumbnail) = args.thumbnail {
        let target = exact(&thumbnail)?;
        let source = Source::load()?;
        let path = source.find(&target)?.thumbnail(root)?;
        let text = path
            .to_str()
            .ok_or("The thumbnail cache path is not UTF-8.")?;
        return Ok(json!({"path":text,"source":source.label(),"text":text}));
    }
    if let Some(category) = &args.category {
        check_category(category)?;
    }
    let search = args.search.as_deref().map(str::to_lowercase);
    let matches = |id: &str, title: &str, category: &str| {
        args.category
            .as_deref()
            .is_none_or(|filter| category.eq_ignore_ascii_case(filter))
            && search.as_ref().is_none_or(|term| {
                [id, title, category]
                    .iter()
                    .any(|field| field.to_lowercase().contains(term))
            })
    };
    let source = Source::load()?;
    let mut entries = Vec::new();
    let mut text = format!("Shared reference gallery ({})", source.label());
    let mut append = |reference: Reference<'_>| {
        let (id, version, title, category) = reference.details();
        if matches(id, title, category) {
            entries.push(json!({"id":id,"version":version,"title":title,"category":category,"thumbnail_available":true}));
            let _ = write!(text, "\n{id}@{version}  {category}  {title}");
        }
    };
    match &source {
        Source::Bundled => SAMPLES
            .iter()
            .for_each(|sample| append(Reference::Bundled(sample))),
        Source::Remote(client, index) => index
            .entries
            .iter()
            .for_each(|entry| append(Reference::Remote(client, entry))),
    }
    if entries.is_empty() {
        text.push_str("\nNo matching gallery references.");
    }
    Ok(json!({"entries":entries,"source":source.label(),"text":text}))
}

fn check_sprint(
    root: &Path,
    sprint: &str,
    surfaces: &BTreeMap<&str, Vec<Target>>,
) -> Result<(), String> {
    check_id(sprint, "sprint ID")?;
    let context = next(root);
    if context["project_state"] != "active" || context["sprint_id"] != sprint {
        return Err("--sprint must name the active sprint in this project.".into());
    }
    let declared = context["surfaces"]
        .as_array()
        .ok_or("The active sprint has no declared surfaces.")?;
    if let Some(surface) = surfaces
        .keys()
        .find(|surface| !declared.iter().any(|name| name.as_str() == Some(**surface)))
    {
        return Err(format!(
            "Surface {surface} is not declared in active sprint {sprint}."
        ));
    }
    Ok(())
}

pub(super) fn collect(root: &Path, args: CollectArgs) -> Result<Value, String> {
    if args.picks.len() > MAX_BATCH {
        return Err(format!("Collect at most {MAX_BATCH} picks at a time."));
    }
    let mut surfaces = BTreeMap::<&str, Vec<Target>>::new();
    for pick in &args.picks {
        let (surface, spec) = pick
            .split_once('=')
            .ok_or("Expected --pick SURFACE=ID@V.")?;
        check_id(surface, "surface")?;
        let target = exact(spec)?;
        let targets = surfaces.entry(surface).or_default();
        if targets.iter().any(|existing| existing.id == target.id) {
            return Err(format!(
                "Surface {surface} has more than one pick for {}.",
                target.id
            ));
        }
        targets.push(target);
    }
    if let Some(sprint) = &args.sprint {
        check_sprint(root, sprint, &surfaces)?;
    }
    let source = Source::load()?;
    let mut catalog = Catalog::load(root)?;
    let mut state = state(root)?;
    let mut pins = Pins::load(root)?;
    let mut replacements = Vec::with_capacity(args.picks.len());
    let mut pending = BTreeMap::<Target, (Reference<'_>, Original)>::new();
    let mut catalog_changed = false;
    let mut state_changed = false;
    let mut pins_changed = false;
    for (surface, targets) in &surfaces {
        let start = replacements.len();
        for (position, target) in targets.iter().enumerate() {
            let version = target.version.ok_or("Expected ID@V.")?;
            let entry = if let Some(entry) = catalog.exact(&target.id, version)
                && pending.contains_key(target)
            {
                entry
            } else {
                let reference = source.find(target)?;
                let original = reference.original()?;
                let (_, _, title, category) = reference.details();
                if let Some(entry) = catalog.exact(&target.id, version) {
                    if entry.fingerprint != original.blob.fingerprint
                        || entry.bytes != original.blob.bytes
                        || entry.format != original.format
                        || entry.width != original.width
                        || entry.height != original.height
                    {
                        return Err(format!(
                            "Gallery reference {} conflicts with an immutable local version.",
                            target.spec()
                        ));
                    }
                } else {
                    catalog.entries.push(Entry {
                        id: target.id.clone(),
                        version,
                        collection: "Shared gallery".into(),
                        category: category.into(),
                        tags: Vec::new(),
                        source: title.into(),
                        captured: None,
                        provenance: "Biner shared reference gallery".into(),
                        characteristics: String::new(),
                        adaptation: String::new(),
                        fingerprint: original.blob.fingerprint.clone(),
                        format: original.format,
                        width: original.width,
                        height: original.height,
                        bytes: original.blob.bytes,
                    });
                    catalog_changed = true;
                }
                pending.insert(target.clone(), (reference, original));
                catalog
                    .exact(&target.id, version)
                    .ok_or("Missing gallery entry in the collection plan.")?
            };
            let selection = Selection {
                id: target.id.clone(),
                version,
                surface: (*surface).into(),
                role: if position == 0 {
                    Role::Primary
                } else {
                    Role::Optional
                },
                intended_use: args.sprint.as_ref().map_or_else(
                    || "Design inspiration".into(),
                    |sprint| format!("Design inspiration for sprint {sprint}"),
                ),
            };
            replacements.push(Pin::from_entry(
                selection,
                entry,
                entry.original(),
                state.storage,
            ));
        }
        let replacement = &mut replacements[start..];
        replacement.sort_unstable_by(|a, b| {
            (a.selection.role, &a.selection.id).cmp(&(b.selection.role, &b.selection.id))
        });
        let mut previous = pins
            .pins
            .iter()
            .filter(|pin| pin.selection.surface == *surface)
            .peekable();
        let had_pins = previous.peek().is_some();
        if !previous.eq(replacement.iter()) {
            if had_pins && !args.replace {
                return Err(format!(
                    "{surface} already has pins in {PINS}. Review the new picks and repeat with --replace."
                ));
            }
            pins_changed = true;
        }
        if !state
            .selections
            .iter()
            .filter(|selection| selection.surface == *surface)
            .eq(replacement.iter().map(|pin| &pin.selection))
        {
            state_changed = true;
        }
    }
    let mut changes = Vec::new();
    if let Some(change) = protection_change(root)? {
        changes.push(change);
    }
    let mut remaining = MAX_BATCH_BYTES;
    let mut staged = BTreeSet::new();
    let mut original_staged = BTreeMap::<String, usize>::new();
    for (target, (reference, original)) in pending {
        let entry = catalog
            .find(&target)
            .ok_or("Missing gallery entry in the collection plan.")?;
        let path = entry.original();
        let thumbnail = entry.thumbnail();
        let write_original = !staged.contains(&path) && !exists(root, &path)?;
        let write_thumbnail = !staged.contains(&thumbnail) && !exists(root, &thumbnail)?;
        if !write_original && !write_thumbnail {
            if !staged.contains(&path) {
                verify(root, &path, &entry.fingerprint)?;
            }
            continue;
        }
        remaining = remaining
            .checked_sub(original.blob.bytes)
            .ok_or("Gallery batch exceeds the 64 MiB original limit.")?;
        let bytes = if !write_original && !staged.contains(&path) {
            Cow::Owned(read_image(&safe(root, &path)?)?)
        } else if let Some(index) = original_staged.get(&entry.fingerprint) {
            Cow::Borrowed(changes[*index].1.as_slice())
        } else {
            reference.bytes(&original)?
        };
        let image = original.verify(&bytes)?;
        let original_bytes = write_original.then(|| bytes.into_owned());
        if write_thumbnail {
            changes.push((thumbnail.clone(), thumbnail_png(&image)?, false));
            staged.insert(thumbnail);
        }
        if let Some(bytes) = original_bytes {
            original_staged.insert(entry.fingerprint.clone(), changes.len());
            changes.push((path.clone(), bytes, false));
            staged.insert(path);
        }
    }
    if catalog_changed {
        changes.push((
            CATALOG.into(),
            json_bytes(&catalog)?,
            exists(root, CATALOG)?,
        ));
    }
    if state_changed {
        state
            .selections
            .retain(|selection| !surfaces.contains_key(selection.surface.as_str()));
        state
            .selections
            .extend(replacements.iter().map(|pin| pin.selection.clone()));
        changes.push((STATE.into(), json_bytes(&state)?, exists(root, STATE)?));
    }
    if pins_changed {
        pins.pins
            .retain(|pin| !surfaces.contains_key(pin.selection.surface.as_str()));
        pins.pins.extend(replacements.iter().cloned());
        changes.push((PINS.into(), json_bytes(&pins)?, exists(root, PINS)?));
    }
    transaction(root, changes)?;
    Ok(
        json!({"pins":replacements,"sprint":args.sprint,"source":source.label(),"text":
        format!("Collected and pinned {} reference picks for {} surfaces. No files uploaded.", replacements.len(), surfaces.len())}),
    )
}

struct Prepared {
    entry: GalleryEntry,
    original: Cow<'static, [u8]>,
    thumbnail: Vec<u8>,
}

impl Prepared {
    fn new(
        id: String,
        version: u32,
        title: String,
        category: String,
        original: Original,
        bytes: Cow<'static, [u8]>,
    ) -> Result<Self, String> {
        original.validate()?;
        let image = original.verify(&bytes)?;
        let thumbnail = thumbnail_png(&image)?;
        let entry = GalleryEntry {
            id,
            version,
            title,
            category,
            original,
            thumbnail: Blob::of(&thumbnail),
        };
        entry.thumbnail.validate(MAX_THUMBNAIL)?;
        Ok(Self {
            entry,
            original: bytes,
            thumbnail,
        })
    }

    fn objects(&self) -> [(String, &Blob, &[u8], &'static str); 2] {
        let original = &self.entry.original;
        let thumbnail = &self.entry.thumbnail;
        [
            (
                original.key(),
                &original.blob,
                &self.original,
                original.content_type(),
            ),
            (
                thumbnail_key(thumbnail),
                thumbnail,
                &self.thumbnail,
                "image/png",
            ),
        ]
    }
}

fn upload_object(
    client: &Client,
    key: &str,
    blob: &Blob,
    bytes: &[u8],
    content_type: &'static str,
) -> Result<(), String> {
    let response = client.request(
        key,
        Request::Put {
            body: bytes,
            content_type,
            etag: None,
        },
        MAX_JSON,
    )?;
    match response.status {
        200 | 201 | 204 => Ok(()),
        409 | 412 => {
            let existing = get(
                client,
                key,
                blob.bytes,
                "verify an existing immutable gallery object",
            )?;
            blob.verify(&existing)
        }
        _ => Err(http_error(&response, "publish an immutable gallery object")),
    }
}

fn export_samples(root: &Path, directory: &Path, entries: &[Prepared]) -> Result<PathBuf, String> {
    let relative = if directory.is_absolute() {
        directory
            .strip_prefix(root)
            .map_err(|_| "The export directory must be inside the project.")?
    } else {
        directory
    };
    if !relative
        .components()
        .all(|component| matches!(component, std::path::Component::Normal(_)))
    {
        return Err("Choose a new export directory inside the project without traversal.".into());
    }
    let relative = relative
        .to_str()
        .ok_or("The export directory must be UTF-8.")?;
    let output = safe(root, relative)?;
    let index = Index {
        schema: 1,
        entries: entries.iter().map(|row| row.entry.clone()).collect(),
    };
    let index = json_bytes(&index)?;
    fs::create_dir(&output).map_err(|error| format!("Cannot create a new gallery export directory: {error}. Its parent must exist and the output directory must not exist."))?;
    let mut seen = BTreeSet::new();
    for entry in entries {
        for (key, _, bytes, _) in entry.objects() {
            if seen.insert(key.clone()) {
                save(&output, &key, bytes, false)?;
            }
        }
    }
    save(&output, INDEX, &index, false)?;
    Ok(output)
}

pub(super) fn publish(root: &Path, args: PublishArgs) -> Result<Value, String> {
    let mut prepared = Vec::new();
    if args.samples {
        for sample in SAMPLES {
            prepared.push(Prepared::new(
                sample.id.into(),
                1,
                sample.title.into(),
                sample.category.into(),
                sample.original()?,
                Cow::Borrowed(sample.bytes),
            )?);
        }
    } else {
        if args.references.len() > MAX_BATCH {
            return Err(format!(
                "Publish at most {MAX_BATCH} gallery references at a time."
            ));
        }
        let targets = args
            .references
            .iter()
            .map(|target| exact(target))
            .collect::<Result<BTreeSet<_>, _>>()?;
        let catalog = Catalog::load(root)?;
        let mut remaining = MAX_BATCH_BYTES;
        for target in targets {
            let entry = catalog
                .find(&target)
                .ok_or_else(|| format!("Unknown local reference {}.", target.spec()))?;
            remaining = remaining
                .checked_sub(entry.bytes)
                .ok_or("Gallery batch exceeds the 64 MiB original transfer limit.")?;
            let blob = Blob {
                fingerprint: entry.fingerprint.clone(),
                bytes: entry.bytes,
            };
            let original = Original {
                blob,
                format: entry.format,
                width: entry.width,
                height: entry.height,
            };
            let path = entry.available(root)?;
            let bytes = read_image(&safe(root, &path)?)?;
            // Only identity, category and image facts are copied from the private catalog.
            prepared.push(Prepared::new(
                entry.id.clone(),
                entry.version,
                entry.id.clone(),
                entry.category.clone(),
                original,
                Cow::Owned(bytes),
            )?);
        }
    }
    let specs = prepared
        .iter()
        .map(|p| format!("{}@{}", p.entry.id, p.entry.version))
        .collect::<Vec<_>>();
    if let Some(directory) = &args.export {
        let path = export_samples(root, directory, &prepared)?;
        return Ok(
            json!({"path":path,"exported":specs,"text":format!("Exported {} gallery entries to {}. No files uploaded.", specs.len(), path.display())}),
        );
    }
    let client = Client::from_env(PREFIX)?;
    let response = client.request(INDEX, Request::Get, MAX_JSON)?;
    let (mut index, etag) = match response.status {
        200 => (
            Index::parse(&response.body)?,
            Some(
                response
                    .etag
                    .ok_or("The gallery index has no usable ETag; cannot publish safely.")?,
            ),
        ),
        404 if !no_bucket(&response) => (Index::empty(), None),
        _ => {
            return Err(http_error(
                &response,
                "read the shared gallery index for publishing",
            ));
        }
    };
    let mut changed = false;
    for item in &prepared {
        let row = &item.entry;
        match index
            .entries
            .iter()
            .find(|entry| entry.id == row.id && entry.version == row.version)
        {
            Some(existing) if existing != row => {
                return Err(format!(
                    "Conflicting immutable gallery version {}@{}. Publish different content as a new version.",
                    row.id, row.version
                ));
            }
            Some(_) => (),
            None => {
                index.entries.push(row.clone());
                changed = true;
            }
        }
    }
    let body = if changed {
        index
            .entries
            .sort_unstable_by(|a, b| (&a.id, a.version).cmp(&(&b.id, b.version)));
        Some(json_bytes(&index)?)
    } else {
        None
    };
    let mut seen = BTreeSet::new();
    for item in &prepared {
        for (key, blob, bytes, content_type) in item.objects() {
            if seen.insert(key.clone()) {
                upload_object(&client, &key, blob, bytes, content_type)?;
            }
        }
    }
    if let Some(body) = body {
        let response = client.request(
            INDEX,
            Request::Put {
                body: &body,
                content_type: "application/json",
                etag: etag.as_deref(),
            },
            MAX_JSON,
        )?;
        match response.status {
            200 | 201 | 204 => (),
            409 | 412 => return Err("The shared gallery index changed while publishing. Nothing was overwritten; retry to merge the current index.".into()),
            _ => return Err(http_error(&response, "publish the shared gallery index")),
        }
    }
    Ok(
        json!({"published":specs,"index_changed":changed,"text":format!("Published or verified {} exact shared gallery entries.", specs.len())}),
    )
}
