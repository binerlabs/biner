//! Project-owned reference catalog, immutable pins and the shared gallery.
mod gallery;
mod model;
mod r2;

use crate::{
    plan::hash,
    workflow::{next, safe, save},
};
use clap::{Args as ClapArgs, Subcommand};
use model::*;
use serde_json::{Value, json, to_value};
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(ClapArgs)]
pub(crate) struct Args {
    #[command(flatten)]
    pub common: super::Common,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Browse local metadata and the last synchronized catalog, without network access.
    List(ListArgs),
    /// Browse the shared gallery or fetch a small thumbnail without importing it.
    Gallery(gallery::GalleryArgs),
    /// Import, select and pin exact shared gallery references in one batch.
    Collect(gallery::CollectArgs),
    /// Explicitly publish exact originals and their thumbnails to the shared gallery.
    PublishGallery(gallery::PublishArgs),
    /// Import an image or directory without uploading it.
    Add(AddArgs),
    /// Choose one primary direction and optional alternatives for a surface.
    Select(SelectArgs),
    /// List verified local images or open a private contact sheet.
    Preview(PreviewArgs),
    /// Record exact versions and provenance for a surface.
    Pin(PinArgs),
    /// Verify local objects, fetch selected objects from R2 or explicitly publish them.
    Sync(SyncArgs),
    /// Inspect or plan a storage switch; add --execute to apply it.
    Storage(StorageArgs),
}

#[derive(ClapArgs)]
struct ListArgs {
    #[arg(long)]
    surface: Option<String>,
    #[arg(long)]
    collection: Option<String>,
    #[arg(long)]
    category: Option<String>,
    #[arg(long)]
    tag: Option<String>,
    #[arg(long)]
    search: Option<String>,
}

#[derive(ClapArgs)]
struct AddArgs {
    path: PathBuf,
    #[arg(long)]
    category: String,
    #[arg(long, default_value = "Personal")]
    collection: String,
    #[arg(long = "tag")]
    tags: Vec<String>,
    #[arg(long)]
    source: Option<String>,
    #[arg(long, value_name = "YYYY-MM-DD")]
    captured: Option<String>,
    #[arg(long, default_value = "Owner-supplied local file")]
    provenance: String,
    #[arg(long, default_value = "")]
    characteristics: String,
    #[arg(long, default_value = "")]
    adaptation: String,
    /// Append a version to a known ID when importing one file with new content.
    #[arg(long, value_name = "ID")]
    id: Option<String>,
}

#[derive(ClapArgs)]
struct SelectArgs {
    surface: String,
    #[arg(value_name = "ID[@VERSION]")]
    reference: String,
    #[arg(long, value_enum, default_value = "primary")]
    role: Role,
    #[arg(long = "use", default_value = "Design inspiration")]
    intended_use: String,
    #[arg(long)]
    remove: bool,
}

#[derive(ClapArgs)]
struct PreviewArgs {
    #[arg(value_name = "ID[@VERSION]")]
    references: Vec<String>,
    #[arg(long)]
    surface: Option<String>,
    #[arg(long)]
    open: bool,
}

#[derive(ClapArgs)]
struct PinArgs {
    surface: String,
    #[arg(long, conflicts_with = "unavailable")]
    replace: bool,
    #[arg(long, value_name = "ID[@VERSION]", requires = "reason")]
    unavailable: Option<String>,
    #[arg(long, requires = "unavailable")]
    reason: Option<String>,
}

#[derive(ClapArgs)]
struct SyncArgs {
    #[arg(value_name = "ID[@VERSION]")]
    references: Vec<String>,
    #[arg(long)]
    surface: Option<String>,
    #[arg(long)]
    upload: bool,
    #[arg(long, conflicts_with = "upload")]
    offline: bool,
}

#[derive(ClapArgs)]
struct StorageArgs {
    #[arg(value_enum)]
    mode: Option<Storage>,
    #[arg(long, requires = "mode")]
    prefix: Option<String>,
    #[arg(long)]
    execute: bool,
}

pub(crate) fn run(root: &Path, args: Args) -> Result<Value, String> {
    match args.command {
        Action::List(args) => list(root, args),
        Action::Gallery(args) => gallery::browse(root, args),
        Action::Collect(args) => gallery::collect(root, args),
        Action::PublishGallery(args) => gallery::publish(root, args),
        Action::Add(args) => add(root, &args),
        Action::Select(args) => select(root, args),
        Action::Preview(args) => preview(root, args),
        Action::Pin(args) => pin(root, &args),
        Action::Sync(args) => {
            let targets = targets(root, &args.references, args.surface.as_deref(), true)?;
            if args.upload && targets.is_empty() {
                return Err("No references to upload. Specify exact IDs or select a surface's references first.".into());
            }
            r2::sync(root, &targets, args.upload, args.offline)
        }
        Action::Storage(args) => storage(root, args),
    }
}

pub(crate) use gallery::{GalleryPreview, gallery_preview};

pub(crate) fn pinned(root: &Path, surfaces: &[String]) -> Result<Value, String> {
    if surfaces.is_empty() {
        return Ok(json!([]));
    }
    let mut document = Pins::load_for(root, Some(surfaces))?;
    for pin in &mut document.pins {
        pin.path = pin.resolve(root)?;
    }
    to_value(document.pins).map_err(|error| error.to_string())
}

fn list(root: &Path, args: ListArgs) -> Result<Value, String> {
    if let Some(surface) = &args.surface {
        check_id(surface, "surface")?;
    }
    let catalog = Catalog::load(root)?;
    let state = state(root)?;
    let pins = Pins::load(root)?;
    let on_surface = |surface: &str| {
        args.surface
            .as_deref()
            .is_none_or(|expected| surface == expected)
    };
    let selections = state
        .selections
        .iter()
        .filter(|selection| on_surface(&selection.surface))
        .collect::<Vec<_>>();
    let pins = pins
        .pins
        .iter()
        .filter(|pin| on_surface(&pin.selection.surface))
        .collect::<Vec<_>>();
    let mut references = Vec::new();
    let mut categories = CATEGORIES
        .iter()
        .map(|category| (*category).to_owned())
        .collect::<BTreeSet<_>>();
    let search = args.search.as_deref().map(str::to_lowercase);
    let mut text = format!("Reference library ({})", state.storage.label());
    for entry in &catalog.entries {
        categories.insert(entry.category.clone());
        if args.surface.is_some()
            && !selections
                .iter()
                .any(|s| s.id == entry.id && s.version == entry.version)
            && !pins
                .iter()
                .any(|p| p.selection.id == entry.id && p.selection.version == entry.version)
        {
            continue;
        }
        if args
            .collection
            .as_deref()
            .is_some_and(|name| !entry.collection.eq_ignore_ascii_case(name))
            || args
                .category
                .as_deref()
                .is_some_and(|name| !entry.category.eq_ignore_ascii_case(name))
            || args
                .tag
                .as_deref()
                .is_some_and(|name| !entry.tags.iter().any(|tag| tag.eq_ignore_ascii_case(name)))
        {
            continue;
        }
        if let Some(search) = &search
            && ![
                &entry.id,
                &entry.collection,
                &entry.category,
                &entry.source,
                &entry.provenance,
                &entry.characteristics,
                &entry.adaptation,
            ]
            .into_iter()
            .chain(&entry.tags)
            .any(|field| field.to_lowercase().contains(search))
        {
            continue;
        }
        let original = entry.original();
        let cache = entry.cache();
        let path = if exists(root, &original)? {
            Some(original)
        } else if exists(root, &cache)? {
            Some(cache)
        } else {
            None
        };
        let mut row = to_value(entry).map_err(|e| e.to_string())?;
        row["path"] = json!(path);
        row["availability"] = json!(if path.is_some() {
            "unchecked-local"
        } else {
            "not-cached"
        });
        let _ = write!(
            text,
            "\n{}  {} / {}  {}×{}  {}{}",
            entry.spec(),
            entry.collection,
            entry.category,
            entry.width,
            entry.height,
            entry.source,
            if path.is_none() { " [not cached]" } else { "" }
        );
        references.push(row);
    }
    if references.is_empty() {
        text.push_str("\nNo matching references.");
    }
    Ok(
        json!({"references":references,"selections":selections,"pins":pins,"storage":state.storage,
        "prefix":state.prefix,"categories":categories,"text":text}),
    )
}

fn storage(root: &Path, args: StorageArgs) -> Result<Value, String> {
    if args.execute && args.mode.is_none() {
        return Err("Choose local or r2 before using --execute.".into());
    }
    let mut state = state(root)?;
    let current = state.storage;
    let target = args.mode.unwrap_or(current);
    let prefix = args.prefix.unwrap_or_else(|| state.prefix.clone());
    if !valid_prefix(&prefix) {
        return Err("R2 prefix must be slash-separated IDs, at most 128 bytes in total.".into());
    }
    if target == Storage::R2 {
        gallery::validate_private_prefix(&prefix)?;
    }
    if target == Storage::Local && state.prefix != prefix {
        return Err("Set a different R2 prefix only when targeting R2 storage.".into());
    }
    let changed = current != target || state.prefix != prefix;
    if args.execute && changed {
        state.storage = target;
        state.prefix.clone_from(&prefix);
        protect(root)?;
        save_json(root, STATE, &state)?;
    }
    let mut text = format!("Reference storage: {}.", state.storage.label());
    if changed && !args.execute {
        let _ = write!(
            text,
            " Plan: switch to {} (R2 prefix: {prefix}); repeat with --execute to apply.",
            target.label()
        );
    } else if changed {
        let _ = write!(text, " Switched from {}.", current.label());
    }
    text.push_str(
        " Originals, pins and existing cache stay in place. No network requests or transfers.",
    );
    Ok(
        json!({"storage":state.storage,"previous":current,"target":target,"prefix":prefix,"executed":args.execute,"changed":changed,"text":text}),
    )
}

fn add(root: &Path, args: &AddArgs) -> Result<Value, String> {
    check_category(&args.category)?;
    metadata(&args.collection, "collection", true)?;
    metadata(&args.provenance, "provenance", true)?;
    metadata(&args.characteristics, "characteristics", false)?;
    metadata(&args.adaptation, "adaptation note", false)?;
    if let Some(source) = &args.source {
        metadata(source, "source", true)?;
    }
    check_date(args.captured.as_deref())?;
    check_tags(&args.tags)?;
    let mut catalog = Catalog::load(root)?;
    if let Some(id) = &args.id {
        check_id(id, "reference ID")?;
        if !catalog.entries.iter().any(|entry| &entry.id == id) {
            return Err("The ID does not exist; omit --id to import a new reference.".into());
        }
        let info = fs::symlink_metadata(&args.path)
            .map_err(|e| format!("Cannot inspect the import source: {e}"))?;
        if !info.is_file() {
            return Err("--id is only for importing a new version from one regular file.".into());
        }
    }
    let mut inputs = Vec::new();
    let mut remaining = 4_096;
    collect_inputs(&args.path, 0, &mut remaining, &mut inputs)?;
    if inputs.is_empty() {
        return Err("The import directory contains no non-hidden files.".into());
    }
    inputs.sort_unstable();
    let mut imported = Vec::new();
    let mut deduplicated = Vec::new();
    let mut errors = Vec::new();
    let mut protected = false;
    for path in inputs {
        match import_one(root, &mut catalog, args, &path, &mut protected) {
            Ok((entry, added)) => {
                let mut row = to_value(entry).map_err(|e| e.to_string())?;
                row["path"] = json!(entry.original());
                if added {
                    imported.push(row);
                } else {
                    deduplicated.push(row);
                }
            }
            Err(error) => errors.push(json!({"path":path.to_string_lossy(),"error":error})),
        }
    }
    if !imported.is_empty() {
        save_json(root, CATALOG, &catalog)?;
    }
    let mut text = format!(
        "Imported {}; reused {} exact copies; {} errors. No files uploaded.",
        imported.len(),
        deduplicated.len(),
        errors.len()
    );
    for row in imported.iter().chain(&deduplicated) {
        let _ = write!(
            text,
            "\n{}@{}",
            row["id"].as_str().unwrap_or_default(),
            row["version"]
        );
    }
    for error in &errors {
        let _ = write!(
            text,
            "\n{}: {}",
            error["path"],
            error["error"].as_str().unwrap_or_default()
        );
    }
    Ok(
        json!({"imported":imported,"deduplicated":deduplicated,"errors":errors,"failed":!errors.is_empty(),"text":text}),
    )
}

fn collect_inputs(
    path: &Path,
    depth: usize,
    remaining: &mut usize,
    files: &mut Vec<PathBuf>,
) -> Result<(), String> {
    const MAX_FILES: usize = 256;
    *remaining = remaining
        .checked_sub(1)
        .ok_or("Import at most 4096 files and directories at a time.")?;
    let info = fs::symlink_metadata(path)
        .map_err(|e| format!("Cannot inspect import source {}: {e}", path.display()))?;
    if info.is_dir() {
        if depth >= 16 {
            return Err("Import directory exceeds the 16-level nesting limit.".into());
        }
        for item in fs::read_dir(path)
            .map_err(|e| format!("Cannot open import directory {}: {e}", path.display()))?
        {
            let item = item.map_err(|e| format!("Cannot enumerate import directory: {e}"))?;
            if !item.file_name().to_string_lossy().starts_with('.') {
                collect_inputs(&item.path(), depth + 1, remaining, files)?;
            }
        }
    } else {
        if files.len() == MAX_FILES {
            return Err("Import at most 256 files at a time.".into());
        }
        files.push(path.to_owned());
    }
    Ok(())
}

fn import_one<'a>(
    root: &Path,
    catalog: &'a mut Catalog,
    args: &AddArgs,
    path: &Path,
    protected: &mut bool,
) -> Result<(&'a Entry, bool), String> {
    let bytes = read_image(path)?;
    let fingerprint = hash(&bytes);
    if let Some(existing) = catalog
        .entries
        .iter()
        .position(|entry| entry.fingerprint == fingerprint)
    {
        let entry = &catalog.entries[existing];
        if args.id.as_ref().is_some_and(|id| id != &entry.id) {
            return Err(format!(
                "These bytes already belong to {}; choose that reference instead.",
                entry.spec()
            ));
        }
        store_original(root, entry, &bytes, None, protected)?;
        return Ok((entry, false));
    }
    let (format, image) = decode(&bytes)?;
    // A content-derived initial ID is portable between catalogs. Later versions keep that ID.
    let (id, version) = if let Some(id) = &args.id {
        let latest = catalog
            .entries
            .iter()
            .filter(|entry| &entry.id == id)
            .map(|entry| entry.version)
            .max()
            .unwrap_or(0);
        (
            id.clone(),
            latest
                .checked_add(1)
                .ok_or("This reference has reached its version limit.")?,
        )
    } else {
        (format!("ref-{}", &fingerprint[..24]), 1)
    };
    if catalog.exact(&id, version).is_some() {
        return Err("Reference ID collision. No image was overwritten.".into());
    }
    let source = args.source.clone().unwrap_or_else(|| {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    });
    metadata(&source, "source", true)?;
    let entry = Entry {
        id,
        version,
        collection: args.collection.clone(),
        category: args.category.clone(),
        tags: args.tags.clone(),
        source,
        captured: args.captured.clone(),
        provenance: args.provenance.clone(),
        characteristics: args.characteristics.clone(),
        adaptation: args.adaptation.clone(),
        fingerprint,
        format,
        width: image.width(),
        height: image.height(),
        bytes: bytes.len(),
    };
    store_original(root, &entry, &bytes, Some(&image), protected)?;
    let index = catalog.entries.len();
    catalog.entries.push(entry);
    Ok((&catalog.entries[index], true))
}

fn store_original(
    root: &Path,
    entry: &Entry,
    bytes: &[u8],
    decoded: Option<&image::DynamicImage>,
    protected: &mut bool,
) -> Result<(), String> {
    let original = entry.original();
    let present = exists(root, &original)?;
    if present {
        verify(root, &original, &entry.fingerprint)?;
    }
    let has_thumbnail = exists(root, &entry.thumbnail())?;
    if !present || !has_thumbnail {
        if !*protected {
            protect(root)?;
            *protected = true;
        }
        if !has_thumbnail {
            match decoded {
                Some(image) => save_thumbnail(root, entry, image)?,
                None => save_thumbnail(root, entry, &decode(bytes)?.1)?,
            }
        }
        if !present {
            save(root, &original, bytes, false)?;
        }
    }
    Ok(())
}

fn select(root: &Path, args: SelectArgs) -> Result<Value, String> {
    check_id(&args.surface, "surface")?;
    let target = Target::parse(&args.reference)?;
    let mut state = state(root)?;
    let before = state.selections.len();
    if args.remove {
        state.selections.retain(|s| {
            !(s.surface == args.surface
                && s.id == target.id
                && target.version.is_none_or(|v| v == s.version))
        });
        let removed = state.selections.len() != before;
        if removed {
            protect(root)?;
            save_json(root, STATE, &state)?;
        }
        return Ok(
            json!({"removed":removed,"selections":state.selections,"text":if removed {"Selection removed; existing pins are unchanged."} else {"No matching selection."}}),
        );
    }
    metadata(&args.intended_use, "intended use", true)?;
    let catalog = Catalog::load(root)?;
    let entry = find(&catalog, &target)?;
    let selection = Selection {
        id: entry.id.clone(),
        version: entry.version,
        surface: args.surface,
        role: args.role,
        intended_use: args.intended_use,
    };
    if !state.selections.contains(&selection) {
        state.selections.retain(|s| {
            s.surface != selection.surface
                || (s.id != selection.id
                    && (selection.role != Role::Primary || s.role != Role::Primary))
        });
        state.selections.push(selection.clone());
        state
            .selections
            .sort_unstable_by(|a, b| (&a.surface, a.role, &a.id).cmp(&(&b.surface, b.role, &b.id)));
        protect(root)?;
        save_json(root, STATE, &state)?;
    }
    let text = format!(
        "Selected {} for {}. Existing pins are unchanged.",
        entry.spec(),
        selection.surface
    );
    Ok(json!({"selection":selection,"selections":state.selections,"text":text}))
}

fn pin(root: &Path, args: &PinArgs) -> Result<Value, String> {
    check_id(&args.surface, "surface")?;
    let mut document = Pins::load(root)?;
    if let (Some(reference), Some(reason)) = (&args.unavailable, &args.reason) {
        metadata(reason, "unavailable reason", true)?;
        let target = Target::parse(reference)?;
        let pin = document
            .pins
            .iter_mut()
            .find(|pin| {
                pin.selection.surface == args.surface
                    && pin.selection.id == target.id
                    && target
                        .version
                        .is_none_or(|version| version == pin.selection.version)
            })
            .ok_or("No matching pin to mark unavailable.")?;
        if pin.unavailable.as_deref() != Some(reason) {
            pin.unavailable = Some(reason.clone());
            save_json(root, PINS, &document)?;
        }
        return Ok(
            json!({"pins":document.pins,"text":"Marked the exact pinned version unavailable. The pin remains recorded and blocks use for this surface."}),
        );
    }
    let state = state(root)?;
    let selected = state
        .selections
        .into_iter()
        .filter(|selection| selection.surface == args.surface)
        .collect::<Vec<_>>();
    if !selected
        .iter()
        .any(|selection| selection.role == Role::Primary)
    {
        return Err("Select a primary reference for this surface before pinning.".into());
    }
    let catalog = Catalog::load(root)?;
    let mut replacements = Vec::new();
    for selection in selected {
        let entry = catalog
            .exact(&selection.id, selection.version)
            .ok_or("A selected version is missing from the catalog.")?;
        let path = entry.available(root).map_err(|e| {
            format!(
                "Cannot pin {}: {e} Restore the exact image or sync it first.",
                entry.spec()
            )
        })?;
        replacements.push(Pin::from_entry(selection, entry, path, state.storage));
    }
    replacements.sort_unstable_by(|a, b| {
        (a.selection.role, &a.selection.id).cmp(&(b.selection.role, &b.selection.id))
    });
    let previous = document
        .pins
        .iter()
        .filter(|pin| pin.selection.surface == args.surface)
        .collect::<Vec<_>>();
    if !previous.into_iter().eq(replacements.iter()) {
        if !args.replace
            && document
                .pins
                .iter()
                .any(|pin| pin.selection.surface == args.surface)
        {
            return Err(format!(
                "{} already has pins in {PINS}. Review the new selection and repeat with --replace.",
                args.surface
            ));
        }
        document
            .pins
            .retain(|pin| pin.selection.surface != args.surface);
        document.pins.extend(replacements);
        document.pins.sort_unstable_by(|a, b| {
            (&a.selection.surface, a.selection.role, &a.selection.id).cmp(&(
                &b.selection.surface,
                b.selection.role,
                &b.selection.id,
            ))
        });
        save_json(root, PINS, &document)?;
    }
    Ok(json!({"pins":document.pins,"text":format!("Pinned {} in {PINS}.", args.surface)}))
}

fn targets(
    root: &Path,
    requested: &[String],
    surface: Option<&str>,
    include_existing_pins: bool,
) -> Result<Vec<Target>, String> {
    if let Some(surface) = surface {
        check_id(surface, "surface")?;
    }
    if !requested.is_empty() {
        return requested
            .iter()
            .map(|reference| Target::parse(reference))
            .collect();
    }
    let surfaces = if let Some(surface) = surface {
        vec![surface.to_owned()]
    } else {
        let context = next(root);
        context["surfaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let relevant =
        |surface: &str| surfaces.is_empty() || surfaces.iter().any(|name| name == surface);
    let state = state(root)?;
    let pins = if surfaces.is_empty() {
        Pins::load(root)?
    } else {
        Pins::load_for(root, Some(&surfaces))?
    };
    let selected = state
        .selections
        .iter()
        .filter(|selection| relevant(&selection.surface))
        .collect::<Vec<_>>();
    let unique = selected
        .iter()
        .copied()
        .chain(pins.pins.iter().filter_map(|pin| {
            (include_existing_pins || !selected.iter().any(|s| s.surface == pin.selection.surface))
                .then_some(&pin.selection)
        }))
        .map(|s| Target::exact(&s.id, s.version))
        .collect::<BTreeSet<_>>();
    Ok(unique.into_iter().collect())
}

fn find<'a>(catalog: &'a Catalog, target: &Target) -> Result<&'a Entry, String> {
    catalog.find(target).ok_or_else(|| {
        format!(
            "Unknown reference {}. Browse `biner refs list` or explicitly sync the catalog.",
            target.spec()
        )
    })
}

fn preview(root: &Path, args: PreviewArgs) -> Result<Value, String> {
    let targets = targets(root, &args.references, args.surface.as_deref(), false)?;
    let catalog = Catalog::load(root)?;
    let mut images = Vec::new();
    let mut unavailable = Vec::new();
    let mut gallery_items = Vec::new();
    let mut seen = BTreeSet::new();
    let mut text = String::new();
    for target in targets {
        let Ok(entry) = find(&catalog, &target) else {
            unavailable.push(json!({"id":target.id,"version":target.version,"reason":"Missing catalog entry; import the original or refresh the catalog."}));
            let _ = writeln!(
                text,
                "{}: missing catalog entry; import or sync.",
                target.spec()
            );
            continue;
        };
        if !seen.insert((&entry.id, entry.version)) {
            continue;
        }
        match entry.available(root) {
            Ok(path) => {
                let thumbnail = entry.thumbnail();
                let thumbnail = usable_thumbnail(root, &thumbnail).then_some(thumbnail);
                let _ = writeln!(text, "{}: {path}", entry.spec());
                if args.open {
                    gallery_items.push(GalleryItem {
                        entry,
                        original: path.clone(),
                        thumbnail: thumbnail.clone(),
                    });
                }
                let mut value = to_value(entry).map_err(|e| e.to_string())?;
                value["path"] = json!(path);
                value["thumbnail"] = json!(thumbnail);
                images.push(value);
            }
            Err(reason) => {
                let _ = writeln!(
                    text,
                    "{}: {reason} Restore it or explicitly sync this version.",
                    entry.spec()
                );
                unavailable.push(json!({"id":entry.id,"version":entry.version,"reason":reason}));
            }
        }
    }
    let mut gallery = None;
    let mut viewer_error = None;
    if args.open && !images.is_empty() {
        match open_gallery(root, &gallery_items) {
            Ok(path) => {
                let _ = writeln!(text, "Opened offline reference gallery.");
                gallery = Some(path);
            }
            Err(error) => {
                let _ = writeln!(
                    text,
                    "Cannot open reference gallery: {error} Use the local paths above."
                );
                viewer_error = Some(error);
            }
        }
    }
    if images.is_empty() && unavailable.is_empty() {
        text.push_str("No selected references. Pass IDs or select a direction for a surface.");
    }
    Ok(
        json!({"images":images,"unavailable":unavailable,"opened":gallery.is_some(),"gallery":gallery,"viewer_error":viewer_error,
        "failed":!unavailable.is_empty() || viewer_error.is_some(),"text":text.trim_end()}),
    )
}

fn usable_thumbnail(root: &Path, relative: &str) -> bool {
    let Ok(path) = safe(root, relative) else {
        return false;
    };
    if !path
        .metadata()
        .is_ok_and(|info| info.is_file() && info.len() <= 512 * 1024)
    {
        return false;
    }
    image::ImageReader::open(path)
        .and_then(image::ImageReader::with_guessed_format)
        .ok()
        .filter(|reader| reader.format() == Some(image::ImageFormat::Png))
        .is_some_and(|reader| {
            reader
                .into_dimensions()
                .is_ok_and(|(w, h)| (1..=320).contains(&w) && (1..=320).contains(&h))
        })
}

struct GalleryItem<'a> {
    entry: &'a Entry,
    original: String,
    thumbnail: Option<String>,
}

fn open_gallery(root: &Path, entries: &[GalleryItem<'_>]) -> Result<PathBuf, String> {
    if entries.len() > 48 {
        return Err(
            "Open at most 48 images at once; narrow the gallery by surface or explicit IDs.".into(),
        );
    }
    let work = tempfile::Builder::new()
        .prefix("biner-reference-gallery-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    let gallery = work.path().join("index.html");
    let mut html = String::from(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Biner Reference Gallery</title><style>body{margin:2rem;font:1rem system-ui;color:#17191b;background:#f1f2f4}main{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,260px),1fr));gap:1rem}article{background:white;padding:1rem;border-radius:.6rem;overflow-wrap:anywhere}img{width:100%;height:240px;object-fit:contain}dt{font-weight:600}dd{margin:0 0 .4rem}</style><h1>Reference Gallery</h1><main>",
    );
    for GalleryItem {
        entry,
        original,
        thumbnail,
    } in entries
    {
        let original = file_url(&safe(root, original)?)?;
        let image = if let Some(thumbnail) = thumbnail {
            file_url(&safe(root, thumbnail)?)?
        } else {
            original.clone()
        };
        let _ = write!(
            html,
            "<article><a href=\"{original}\"><img loading=\"lazy\" src=\"{image}\" alt=\"{}\"></a><h2>{}</h2><dl><dt>Collection</dt><dd>{} · {}</dd><dt>Source</dt><dd>{}</dd><dt>Provenance</dt><dd>{}</dd><dt>Capture date</dt><dd>{}</dd><dt>Visual notes</dt><dd>{}</dd><dt>Adaptation</dt><dd>{}</dd><dt>Tags</dt><dd>{}</dd></dl></article>",
            escape_html(&entry.source),
            entry.spec(),
            escape_html(&entry.collection),
            escape_html(&entry.category),
            escape_html(&entry.source),
            escape_html(&entry.provenance),
            entry.captured.as_deref().unwrap_or("Not recorded"),
            escape_html(&entry.characteristics),
            escape_html(&entry.adaptation),
            escape_html(&entry.tags.join(", ")),
        );
    }
    html.push_str("</main></html>\n");
    fs::write(&gallery, html).map_err(|e| e.to_string())?;
    let mut viewer = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(target_os = "windows") {
        let mut viewer = Command::new("rundll32.exe");
        viewer.arg("url.dll,FileProtocolHandler");
        viewer
    } else {
        Command::new("xdg-open")
    };
    let status = viewer
        .arg(&gallery)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("The default viewer did not accept the local gallery.".into());
    }
    // The viewer loads asynchronously. Keep its private static sheet in the OS temp directory.
    Ok(work.keep().join("index.html"))
}

fn file_url(path: &Path) -> Result<String, String> {
    let path = path
        .to_str()
        .ok_or("The viewer requires UTF-8 image paths; use the terminal path list instead.")?;
    let mut url = String::from("file://");
    if cfg!(target_os = "windows") {
        url.push('/');
    }
    for byte in path.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => {
                url.push(char::from(byte))
            }
            b'\\' if cfg!(target_os = "windows") => url.push('/'),
            _ => {
                let _ = write!(url, "%{byte:02X}");
            }
        }
    }
    Ok(url)
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}
