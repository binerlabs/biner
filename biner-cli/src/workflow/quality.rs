mod standards;

use super::design::{
    Evidence, evidence, evidence_current, json_bytes, open_evidence, parse, surfaces, timestamp,
};
use super::{Common, Value, json, next, read, safe, save, transaction, valid_id};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use standards::Surface;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read},
    path::Path,
};

const INPUTS: &str = "docs/standards/INPUTS.json";
const REVIEW: &str = "docs/design/REVIEW.json";
const APPLE_SPECS: &str = "https://developer.apple.com/help/app-store-connect/reference/app-information/screenshot-specifications/";
const APPLE_GUIDE: &str =
    "https://developer.apple.com/app-store/review/guidelines/#accurate-metadata";

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Browse versioned checklists and original studies; optionally write templates.
    Standards {
        surface: Option<Surface>,
        #[arg(long)]
        write: bool,
    },
    /// Inspect an original before/after study; optionally export both target-size previews.
    Study {
        surface: Surface,
        #[arg(long)]
        export: bool,
    },
    /// Check real inputs deterministically without recording a human result.
    Preflight { surface: Option<Surface> },
    /// Inspect current status, stale results, and review history.
    Show { surface: Option<Surface> },
    /// Record a human judgment. Practice never authorizes release.
    Review {
        surface: Surface,
        #[arg(long)]
        variant: Option<String>,
        #[arg(long, value_enum)]
        decision: Decision,
        #[arg(long)]
        reviewer: String,
        #[arg(long)]
        evidence: String,
        #[arg(long)]
        note: String,
        #[arg(long, conflicts_with = "variant")]
        practice: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
enum Decision {
    Pass,
    Fail,
    Pending,
    Exclude,
}

impl Decision {
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Pending => "pending",
            Self::Exclude => "excluded",
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    schema: u32,
    surfaces: BTreeMap<Surface, SurfaceInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SurfaceInput {
    #[serde(default)]
    variants: BTreeMap<String, Variant>,
    exclusion: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Variant {
    source: String,
    size: [u32; 2],
    locale: Option<String>,
    figma_revision: Option<String>,
    build: Option<Build>,
    files: Vec<Artifact>,
    apple: Option<Apple>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Build {
    id: String,
    receipt: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    path: String,
    kind: Kind,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Export,
    Capture,
    Source,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Apple {
    device: String,
    checked_on: String,
}

#[derive(Serialize, Deserialize)]
struct Book {
    schema: u32,
    reviews: Vec<Record>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    surface: Surface,
    variant: Option<String>,
    sprint: Option<String>,
    practice: bool,
    decision: Decision,
    reviewer: String,
    timestamp: u64,
    note: String,
    evidence: Evidence,
    binding: String,
    target: Value,
}

#[derive(Serialize)]
struct Status<'a> {
    id: &'static str,
    title: &'static str,
    status: &'static str,
    reason: String,
    variants: Vec<Check>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    history: Vec<&'a Record>,
}

#[derive(Serialize)]
struct Check {
    id: Option<String>,
    status: &'static str,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<Value>,
}

struct Verified {
    binding: String,
    target: Value,
}

fn read_inputs(root: &Path) -> Result<Inputs, String> {
    if !safe(root, INPUTS)?
        .try_exists()
        .map_err(|e| format!("{INPUTS}: {e}"))?
    {
        return Ok(Inputs::default());
    }
    let inputs: Inputs = parse(root, INPUTS)?;
    if inputs.schema != 1 {
        return Err(format!("{INPUTS}: unsupported schema"));
    }
    Ok(inputs)
}

fn book(root: &Path) -> Result<Book, String> {
    if !safe(root, REVIEW)?
        .try_exists()
        .map_err(|e| format!("{REVIEW}: {e}"))?
    {
        return Ok(Book {
            schema: 1,
            reviews: Vec::new(),
        });
    }
    let book: Book = parse(root, REVIEW)?;
    if book.schema != 1 {
        return Err(format!("{REVIEW}: unsupported schema"));
    }
    if book.reviews.iter().any(|record| {
        record.practice != record.sprint.is_none()
            || (record.practice
                && (record.variant.is_some() || record.decision == Decision::Exclude))
            || record.sprint.as_deref().is_some_and(|id| !valid_id(id))
            || record.variant.as_deref().is_some_and(|id| !valid_id(id))
            || record.reviewer.trim().is_empty()
            || record.note.trim().is_empty()
    }) {
        return Err(format!(
            "{REVIEW}: invalid review scope or missing review attribution"
        ));
    }
    Ok(book)
}

fn sprint(context: &Value) -> Option<&str> {
    context["sprint_id"].as_str().filter(|id| valid_id(id))
}

fn selected(context: &Value, explicit: Option<Surface>) -> Result<Vec<Surface>, String> {
    if let Some(surface) = explicit {
        return Ok(vec![surface]);
    }
    let ids = surfaces(context)?;
    if ids.is_empty() {
        Ok(Surface::ALL.to_vec())
    } else {
        ids.iter().map(|id| Surface::parse(id)).collect()
    }
}

fn custom_standard(root: &Path, surface: Surface) -> Result<Option<String>, String> {
    let path = surface.path();
    if safe(root, &path)?
        .try_exists()
        .map_err(|e| format!("{path}: {e}"))?
    {
        let text = read(root, &path)?;
        if !text.starts_with("<!-- biner-standard:1 -->\n") {
            return Err(format!(
                "{path}: expected the biner-standard:1 template marker"
            ));
        }
        Ok(Some(text))
    } else {
        Ok(None)
    }
}

fn binding(
    surface: Surface,
    target: &Value,
    custom: Option<&str>,
    pins: &Value,
) -> Result<String, String> {
    let body = serde_json::to_vec(&json!([
        surface.id(),
        surface.markdown(),
        custom,
        pins,
        target
    ]))
    .map_err(|e| e.to_string())?;
    Ok(crate::plan::hash(&body))
}

fn image_evidence(root: &Path, file: &str, apple: bool) -> Result<([u32; 2], Evidence), String> {
    use crate::metadata::media::image_reader;
    use image::{ImageFormat, ImageReader, Limits};
    let path = Path::new(file);
    let (source, expected) = open_evidence(root, file)?;
    let mut bytes = Vec::with_capacity(expected as usize);
    source
        .take(expected + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{file}: {e}"))?;
    if bytes.len() as u64 != expected {
        return Err(format!("{file}: changed during evidence read; retry"));
    }
    let format = path.extension().and_then(ImageFormat::from_extension);
    let reader = if format == Some(ImageFormat::WebP)
        && !apple
        && image::guess_format(&bytes).ok() == format
    {
        let mut reader = ImageReader::with_format(Cursor::new(bytes.as_slice()), ImageFormat::WebP);
        let mut limits = Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(96 * 1024 * 1024);
        reader.limits(limits);
        Some(reader)
    } else {
        image_reader(&bytes, path, 8192)
    };
    let image = reader
        .ok_or_else(|| {
            format!(
                "{file}: invalid image or unsupported format{}",
                if apple {
                    "; Apple exports require PNG or JPEG"
                } else {
                    ""
                }
            )
        })?
        .decode()
        .map_err(|e| format!("{file}: {e}"))?;
    Ok((
        [image.width(), image.height()],
        Evidence {
            path: file.into(),
            fingerprint: crate::plan::hash(&bytes),
        },
    ))
}

fn verified(
    root: &Path,
    surface: Surface,
    id: &str,
    v: &Variant,
    custom: Option<&str>,
    pins: &Value,
    decode_images: bool,
) -> Result<Verified, String> {
    if !valid_id(id)
        || v.source.trim().is_empty()
        || v.size.contains(&0)
        || v.size.iter().any(|n| *n > 8192)
    {
        return Err(format!(
            "{INPUTS}: {id} needs a valid ID, source, and positive target dimensions up to 8192 px"
        ));
    }
    let named = |value: Option<&str>| value.is_some_and(|text| !text.trim().is_empty());
    let localized = matches!(
        surface,
        Surface::AppStoreScreenshots
            | Surface::AppUi
            | Surface::LandingPage
            | Surface::Onboarding
            | Surface::Paywall
    );
    if (localized || v.locale.is_some())
        && !v.locale.as_deref().is_some_and(|locale| {
            locale.len() <= 40
                && locale
                    .split('-')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
        })
    {
        return Err(format!("{INPUTS}: {id} needs a locale such as en-US"));
    }
    if (matches!(
        surface,
        Surface::AppUi | Surface::Onboarding | Surface::Paywall
    ) || v.figma_revision.is_some())
        && !named(v.figma_revision.as_deref())
    {
        return Err(format!(
            "{INPUTS}: {id} needs the approved named Figma revision"
        ));
    }
    let apple = surface == Surface::AppStoreScreenshots;
    if apple {
        let apple = v.apple.as_ref().ok_or_else(|| format!("{INPUTS}: {id} needs an Apple device class and verification date; see {APPLE_SPECS}"))?;
        let date = apple.checked_on.as_bytes();
        if apple.device.trim().is_empty()
            || date.len() != 10
            || date.iter().enumerate().any(|(i, b)| {
                if matches!(i, 4 | 7) {
                    *b != b'-'
                } else {
                    !b.is_ascii_digit()
                }
            })
        {
            return Err(format!(
                "{INPUTS}: {id} needs an Apple device class and YYYY-MM-DD verification date"
            ));
        }
        let count = v
            .files
            .iter()
            .filter(|file| file.kind == Kind::Export)
            .count();
        if !(1..=10).contains(&count) {
            return Err(format!(
                "{id}: expected 1–10 final Apple screenshots per locale and device-size variant"
            ));
        }
    } else if v.apple.is_some() {
        return Err(format!(
            "{INPUTS}: Apple device rules apply only to App Store screenshots ({id})"
        ));
    }
    let runtime = !matches!(surface, Surface::AppIcon | Surface::Illustrations);
    if runtime && v.build.is_none() {
        return Err(format!(
            "{INPUTS}: {id} needs a build ID and local build receipt"
        ));
    }
    let mut bound_files = Vec::new();
    let mut paths = BTreeSet::new();
    if let Some(build) = &v.build {
        if build.id.trim().is_empty() {
            return Err(format!("{INPUTS}: missing build ID for {id}"));
        }
        paths.insert(build.receipt.as_str());
        bound_files.push(evidence(root, &build.receipt)?);
    }
    let captures = v
        .files
        .iter()
        .filter(|file| file.kind == Kind::Capture)
        .count();
    let exports = v
        .files
        .iter()
        .filter(|file| file.kind == Kind::Export)
        .count();
    if (runtime && captures == 0) || (apple && captures < exports) || (!runtime && exports == 0) {
        return Err(format!(
            "{INPUTS}: {id} needs runtime captures or exports for every reviewed target; provide at least one same-build source capture per App Store image"
        ));
    }
    for file in &v.files {
        if !paths.insert(&file.path) {
            return Err(format!("{INPUTS}: duplicate input path {}", file.path));
        }
        if file.path.starts_with(".biner/quality/studies/")
            || file.path.starts_with("docs/design/references/")
            || pins
                .as_array()
                .is_some_and(|pins| pins.iter().any(|pin| pin["path"] == file.path))
        {
            return Err(format!(
                "{} is a practice or reference asset, not release evidence",
                file.path
            ));
        }
        let fingerprint = if decode_images && file.kind != Kind::Source {
            let check_apple = apple && file.kind == Kind::Export;
            let (actual, fingerprint) = image_evidence(root, &file.path, check_apple)?;
            if (!apple || check_apple) && actual != v.size {
                return Err(format!(
                    "{}: expected {}×{}, got {}×{}",
                    file.path, v.size[0], v.size[1], actual[0], actual[1]
                ));
            }
            fingerprint
        } else {
            evidence(root, &file.path)?
        };
        bound_files.push(fingerprint);
    }
    let target = json!({"variant":id,"input":v,"files":bound_files});
    Ok(Verified {
        binding: binding(surface, &target, custom, pins)?,
        target,
    })
}

fn exclusion(
    root: &Path,
    context: &Value,
    surface: Surface,
    reason: &str,
    custom: Option<&str>,
    pins: &Value,
) -> Result<Verified, String> {
    if reason.trim().is_empty() {
        return Err(format!("{INPUTS}: an exclusion needs a reason"));
    }
    let sprint = sprint(context).ok_or("Select an active sprint before excluding a surface")?;
    let path = format!("docs/sprints/{sprint}/SPEC.md");
    let target = json!({"excluded":reason,"spec":evidence(root, &path)?});
    Ok(Verified {
        binding: binding(surface, &target, custom, pins)?,
        target,
    })
}

fn check(
    root: &Path,
    id: Option<String>,
    result: Result<Verified, String>,
    record: Option<&Record>,
    preflight: bool,
) -> Check {
    let (status, reason, target) = match result {
        Err(reason) => ("fail", reason, None),
        Ok(verified) if preflight => (
            "pass",
            "Files and dimensions passed deterministic preflight; human judgment is separate"
                .into(),
            Some(verified.target),
        ),
        Ok(verified) => {
            let (status, reason) = match record {
                None => ("pending", "No real review recorded".into()),
                Some(record) if verified.binding != record.binding => (
                    "pending",
                    "Inputs changed since the last review; rerun preflight and review".into(),
                ),
                Some(record) => match evidence_current(root, &record.evidence) {
                    Ok(()) => (record.decision.label(), record.note.clone()),
                    Err(reason) => ("pending", reason),
                },
            };
            (status, reason, Some(verified.target))
        }
    };
    Check {
        id,
        status,
        reason,
        target,
    }
}

struct Assessment<'a> {
    root: &'a Path,
    context: &'a Value,
    inputs: &'a Inputs,
    reviews: &'a [Record],
    preflight: bool,
}

impl<'a> Assessment<'a> {
    fn status(&self, surface: Surface, history: bool) -> Status<'a> {
        let variants = self.checks(surface).unwrap_or_else(|reason| {
            vec![Check {
                id: None,
                status: "fail",
                reason,
                target: None,
            }]
        });
        let blocking = variants
            .iter()
            .find(|item| item.status == "fail")
            .or_else(|| variants.iter().find(|item| item.status == "pending"));
        let (status, reason) = blocking.map_or_else(
            || {
                if variants.iter().all(|item| item.status == "excluded") {
                    ("excluded", variants[0].reason.clone())
                } else {
                    ("pass", "All configured variants pass".into())
                }
            },
            |failed| {
                (
                    failed.status,
                    failed.id.as_ref().map_or_else(
                        || failed.reason.clone(),
                        |id| format!("{id}: {}", failed.reason),
                    ),
                )
            },
        );
        let history = if history {
            self.reviews
                .iter()
                .filter(|record| {
                    record.surface == surface
                        && (record.practice || record.sprint.as_deref() == sprint(self.context))
                })
                .collect()
        } else {
            Vec::new()
        };
        Status {
            id: surface.id(),
            title: surface.standard().title,
            status,
            reason,
            variants,
            history,
        }
    }

    fn checks(&self, surface: Surface) -> Result<Vec<Check>, String> {
        let Some(input) = self.inputs.surfaces.get(&surface) else {
            return Ok(vec![Check {
                id: None,
                status: "pending",
                reason: format!("Configure this surface in {INPUTS}"),
                target: None,
            }]);
        };
        let custom = custom_standard(self.root, surface)?;
        let pins = super::design::scoped_pins(self.root, self.context, &[surface.id().into()])?;
        let previous = |variant: Option<&str>| {
            self.reviews.iter().rev().find(|r| {
                !r.practice
                    && r.sprint.as_deref() == sprint(self.context)
                    && r.surface == surface
                    && r.variant.as_deref() == variant
            })
        };
        match (&input.exclusion, input.variants.is_empty()) {
            (Some(reason), true) => {
                let verified = exclusion(
                    self.root,
                    self.context,
                    surface,
                    reason,
                    custom.as_deref(),
                    &pins,
                );
                Ok(vec![check(
                    self.root,
                    None,
                    verified,
                    previous(None),
                    self.preflight,
                )])
            }
            (None, false) => Ok(input
                .variants
                .iter()
                .map(|(id, v)| {
                    check(
                        self.root,
                        Some(id.clone()),
                        verified(
                            self.root,
                            surface,
                            id,
                            v,
                            custom.as_deref(),
                            &pins,
                            self.preflight,
                        ),
                        previous(Some(id)),
                        self.preflight,
                    )
                })
                .collect()),
            _ => Err(format!(
                "{INPUTS}: configure variants or a reasoned exclusion, not both"
            )),
        }
    }
}

pub(crate) fn approved(root: &Path, context: &Value) -> Result<(), String> {
    let selected = surfaces(context)?;
    if selected.is_empty() {
        return Ok(());
    }
    if sprint(context).is_none() {
        return Err("No active sprint for visual release review".into());
    }
    let inputs = read_inputs(root)?;
    let book = book(root)?;
    let assessment = Assessment {
        root,
        context,
        inputs: &inputs,
        reviews: &book.reviews,
        preflight: false,
    };
    let mut blockers = Vec::new();
    for id in selected {
        let status = assessment.status(Surface::parse(&id)?, false);
        if !matches!(status.status, "pass" | "excluded") {
            blockers.push(format!("{}: {}", status.id, status.reason));
        }
    }
    if blockers.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Visual review blocked: {}. Run biner quality show",
            blockers.join("; ")
        ))
    }
}

fn review(root: &Path, context: &Value, mut record: Record) -> Result<Value, String> {
    let surface = record.surface;
    if record.reviewer.trim().is_empty() || record.note.trim().is_empty() {
        return Err("Supply a reviewer name and a concrete review note".into());
    }
    let custom = custom_standard(root, surface)?;
    if record.practice {
        if record.decision == Decision::Exclude {
            return Err("Practice can record pass, fail or pending, not exclusions".into());
        }
        record.target = json!({"practice":true,"study":surface.standard().study});
        record.binding = binding(surface, &record.target, custom.as_deref(), &Value::Null)?;
    } else {
        record.sprint = Some(
            sprint(context)
                .ok_or("Select an active sprint before submitting a real review")?
                .into(),
        );
        if !surfaces(context)?.iter().any(|id| id == surface.id()) {
            return Err(format!(
                "{} is not an affected sprint surface",
                surface.id()
            ));
        }
        if record.evidence.path.starts_with(".biner/quality/studies/")
            || record.evidence.path.starts_with("docs/design/references/")
        {
            return Err(
                "Practice studies and pinned references are not real review evidence".into(),
            );
        }
        let inputs = read_inputs(root)?;
        let input = inputs
            .surfaces
            .get(&surface)
            .ok_or_else(|| format!("Configure {} in {INPUTS} first", surface.id()))?;
        let pins = super::design::scoped_pins(root, context, &[surface.id().into()])?;
        let verified = match (&input.exclusion, input.variants.is_empty(), record.decision) {
            (Some(reason), true, Decision::Exclude) if record.variant.is_none() => {
                exclusion(root, context, surface, reason, custom.as_deref(), &pins)
            }
            (None, false, decision) if decision != Decision::Exclude => {
                let id = match &record.variant {
                    Some(id) => id,
                    None if input.variants.len() == 1 => input.variants.keys().next().unwrap(),
                    None => return Err("Select the reviewed target with --variant ID".into()),
                };
                let result = verified(
                    root,
                    surface,
                    id,
                    input
                        .variants
                        .get(id)
                        .ok_or_else(|| format!("Unknown review variant: {id}"))?,
                    custom.as_deref(),
                    &pins,
                    true,
                );
                record.variant = Some(id.clone());
                result
            }
            _ => {
                return Err(format!(
                    "{INPUTS}: review variants with pass/fail/pending or explicitly approve a configured exclusion"
                ));
            }
        };
        match verified {
            Ok(verified) => {
                record.binding = verified.binding;
                record.target = verified.target;
            }
            Err(reason) if matches!(record.decision, Decision::Fail | Decision::Pending) => {
                record.target = json!({"preflight_failure":reason});
            }
            Err(reason) => return Err(reason),
        }
    }
    let mut book = book(root)?;
    let status = record.decision.label();
    let mode = if record.practice { "practice" } else { "real" };
    book.reviews.push(record);
    save(root, REVIEW, &json_bytes(&book)?, true)?;
    Ok(
        json!({"mode":mode,"status":status,"text":format!("Recorded {mode} {status} for {}. No sprint or release state changed.", surface.id())}),
    )
}

pub(crate) fn run(root: &Path, args: Args) -> Result<Value, String> {
    match args.command {
        Command::Standards { surface, write } => {
            let selected = surface.map_or_else(|| Surface::ALL.to_vec(), |surface| vec![surface]);
            let mut paths = Vec::new();
            if write {
                let mut changes = Vec::new();
                for surface in &selected {
                    let path = surface.path();
                    if custom_standard(root, *surface)?.is_none() {
                        changes.push((path.clone(), surface.markdown().into_bytes(), false));
                    }
                    paths.push(path);
                }
                if !changes.is_empty() {
                    transaction(root, changes)?;
                }
            }
            if let Some(surface) = surface {
                let standard = surface.standard();
                let mut markdown = surface.markdown();
                if let Some(custom) =
                    custom_standard(root, surface)?.filter(|body| *body != markdown)
                {
                    markdown.push_str("\n## Project standard\n\n");
                    markdown.push_str(&custom);
                }
                let book = book(root)?;
                let history = book
                    .reviews
                    .iter()
                    .filter(|r| r.surface == surface)
                    .collect::<Vec<_>>();
                let study = standard.study;
                let text = format!(
                    "{markdown}\n{}\nReview history: {} recorded. Run biner quality study {} --export for previews.",
                    study.summary(),
                    history.len(),
                    surface.id()
                );
                Ok(
                    json!({"id":surface.id(),"title":standard.title,"standard":markdown,"study":study,"history":history,"paths":paths,"text":text}),
                )
            } else {
                let surfaces = selected
                    .iter()
                    .map(|surface| json!({"id":surface.id(),"title":surface.standard().title}))
                    .collect::<Vec<_>>();
                let text = selected
                    .iter()
                    .map(|surface| format!("{} — {}", surface.id(), surface.standard().title))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(json!({"surfaces":surfaces,"paths":paths,"text":text}))
            }
        }
        Command::Study { surface, export } => {
            let study = surface.standard().study;
            let mut paths = Vec::new();
            if export {
                let mut changes = Vec::new();
                for (after, suffix) in [(false, "before"), (true, "after")] {
                    let path = format!(".biner/quality/studies/{}-{suffix}.svg", surface.id());
                    let svg = surface.preview(after);
                    if safe(root, &path)?
                        .try_exists()
                        .map_err(|e| format!("{path}: {e}"))?
                    {
                        if read(root, &path)? != svg {
                            return Err(format!(
                                "{path} already contains different content; move it before exporting"
                            ));
                        }
                    } else {
                        changes.push((path.clone(), svg.into_bytes(), false));
                    }
                    paths.push(path);
                }
                if !changes.is_empty() {
                    transaction(root, changes)?;
                }
            }
            let mut text = study.summary();
            for path in &paths {
                text.push_str(&format!("\n{path}"));
            }
            Ok(json!({"study":study,"paths":paths,"text":text}))
        }
        Command::Preflight { surface } | Command::Show { surface } => {
            let preflight = matches!(args.command, Command::Preflight { .. });
            let context = next(root);
            let selected = selected(&context, surface)?;
            let inputs = read_inputs(root)?;
            let book = if preflight {
                Book {
                    schema: 1,
                    reviews: Vec::new(),
                }
            } else {
                book(root)?
            };
            let assessment = Assessment {
                root,
                context: &context,
                inputs: &inputs,
                reviews: &book.reviews,
                preflight,
            };
            let statuses = selected
                .into_iter()
                .map(|surface| assessment.status(surface, !preflight))
                .collect::<Vec<_>>();
            let failed = preflight
                && statuses
                    .iter()
                    .any(|value| !matches!(value.status, "pass" | "excluded"));
            let text = statuses
                .iter()
                .map(|value| format!("{}: {} — {}", value.title, value.status, value.reason))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(json!({"failed":failed,"surfaces":statuses,"text":text}))
        }
        Command::Review {
            surface,
            variant,
            decision,
            reviewer,
            evidence: path,
            note,
            practice,
        } => {
            let context = if practice { Value::Null } else { next(root) };
            review(
                root,
                &context,
                Record {
                    surface,
                    variant,
                    sprint: None,
                    practice,
                    decision,
                    reviewer,
                    timestamp: timestamp()?,
                    note,
                    evidence: evidence(root, &path)?,
                    binding: String::new(),
                    target: Value::Null,
                },
            )
        }
    }
}
