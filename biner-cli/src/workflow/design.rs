use super::{Common, Value, json, next, read, refs, safe, save, transaction, valid_id};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const HANDOFF: &str = "docs/design/HANDOFF.json";
const DIRECTION: &str = "docs/design/DESIGN_DIRECTION.md";
const SYSTEM: &str = "docs/design/DESIGN_SYSTEM.md";
const STATES: &[&str] = &[
    "loading",
    "empty",
    "error",
    "retry",
    "permission",
    "long-copy",
    "purchase",
];

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the scoped handoff for OMP without opening Figma.
    Brief,
    /// Inspect the current review and its history.
    Show,
    /// Import a sample or audited Figma handoff for owner review.
    Import {
        file: String,
        #[arg(long)]
        replace: bool,
    },
    /// Request a revision or approve the current named version.
    Review {
        #[arg(long)]
        decision: Decision,
        #[arg(long)]
        reviewer: String,
        #[arg(long)]
        evidence: String,
        #[arg(long)]
        note: String,
        /// Explicitly replace existing direction and system Markdown on final approval.
        #[arg(long)]
        replace_docs: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
enum Decision {
    Revise,
    Approve,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Stage {
    Sample,
    Final,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Handoff {
    schema: u32,
    stage: Stage,
    version: String,
    file: String,
    representative: String,
    demanding_state: String,
    evidence: Vec<String>,
    direction: Direction,
    #[serde(default)]
    delivery: Option<Delivery>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Direction {
    observations: BTreeMap<String, String>,
    adaptation: String,
    exclusions: String,
    hierarchy: String,
    artwork: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    typography: String,
    colors: String,
    spacing: String,
    components: String,
    variants: String,
    layout: String,
    audit: String,
    flows: Vec<Flow>,
    states: BTreeMap<String, State>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Flow {
    entry: String,
    destination: String,
    back: String,
    recovery: String,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum State {
    Frame { node: String },
    Exclusion { excluded: String },
}

#[derive(Serialize, Deserialize)]
struct Book {
    schema: u32,
    sprints: BTreeMap<String, Vec<Submission>>,
    generated: Option<Generated>,
}

#[derive(Serialize, Deserialize)]
struct Submission {
    handoff: Handoff,
    binding: String,
    pins: Value,
    evidence: Vec<Evidence>,
    review: Option<Review>,
}

#[derive(Serialize, Deserialize)]
struct Review {
    decision: Decision,
    reviewer: String,
    evidence: Evidence,
    note: String,
    timestamp: u64,
}

#[derive(Serialize, Deserialize)]
struct Generated {
    direction: String,
    system: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Evidence {
    pub path: String,
    pub fingerprint: String,
}

pub(super) fn timestamp() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|e| e.to_string())
}

const MAX_EVIDENCE: u64 = 32 * 1024 * 1024;

pub(super) fn open_evidence(root: &Path, rel: &str) -> Result<(File, u64), String> {
    // Build receipts, captures and review notes must be files, never directories or pipes.
    let path = safe(root, rel)?;
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("{rel}: {e}"))?;
    let metadata = file.metadata().map_err(|e| format!("{rel}: {e}"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_EVIDENCE {
        return Err(format!(
            "{rel}: expected a nonempty evidence file of at most 32 MiB"
        ));
    }
    Ok((file, metadata.len()))
}

pub(super) fn evidence(root: &Path, rel: &str) -> Result<Evidence, String> {
    let (file, expected) = open_evidence(root, rel)?;
    let mut digest = Sha256::new();
    let mut source = file.take(expected + 1);
    let mut buffer = [0; 8192];
    let mut bytes = 0;
    loop {
        let count = source
            .read(&mut buffer)
            .map_err(|e| format!("{rel}: {e}"))?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        digest.update(&buffer[..count]);
    }
    if bytes != expected {
        return Err(format!("{rel}: changed during evidence read; retry"));
    }
    Ok(Evidence {
        path: rel.into(),
        fingerprint: crate::archive_fs::hex(&digest.finalize()),
    })
}

pub(super) fn evidence_current(root: &Path, saved: &Evidence) -> Result<(), String> {
    if evidence(root, &saved.path)? == *saved {
        Ok(())
    } else {
        Err(format!("Evidence changed: {}", saved.path))
    }
}

pub(super) fn surfaces(context: &Value) -> Result<Vec<String>, String> {
    let Some(value) = context.get("surfaces") else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let mut result = serde_json::from_value::<Vec<String>>(value.clone())
        .map_err(|e| format!("Invalid sprint surfaces: {e}"))?;
    result.sort_unstable();
    if result.windows(2).any(|pair| pair[0] == pair[1]) || result.iter().any(|id| !valid_id(id)) {
        return Err("Invalid or duplicate sprint surface IDs".into());
    }
    Ok(result)
}

pub(super) fn valid_source(source: Option<&str>, file: Option<&str>) -> bool {
    match (source, file) {
        (None | Some("references" | "scratch"), None) => true,
        (Some("existing"), Some(link)) => {
            link.len() <= 2048 && !link.chars().any(char::is_control) && figma_key(link).is_some()
        }
        _ => false,
    }
}

pub(super) fn scoped_pins(
    root: &Path,
    context: &Value,
    surfaces: &[String],
) -> Result<Value, String> {
    if matches!(
        context["design_source"].as_str(),
        Some("scratch" | "existing")
    ) {
        return Ok(json!([]));
    }
    refs::pinned(root, surfaces)
}

struct Scope<'a> {
    sprint: &'a str,
    existing: Option<&'a str>,
    spec: String,
    surfaces: Vec<String>,
    pins: Value,
    binding: String,
}

fn scope<'a>(root: &Path, context: &'a Value) -> Result<Scope<'a>, String> {
    let sprint = context["sprint_id"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or("Select an active design sprint first")?;
    let surfaces = surfaces(context)?;
    if surfaces.is_empty() {
        return Err("No visual surfaces are in scope; skip design for this work".into());
    }
    let spec = format!("docs/sprints/{sprint}/SPEC.md");
    let spec_digest = crate::plan::hash(read(root, &spec)?.as_bytes());
    let pins = scoped_pins(root, context, &surfaces)?;
    if context["design_source"] == "references" && pins.as_array().is_none_or(Vec::is_empty) {
        return Err(
            "Restore or replace the sprint's selected reference pins before design review".into(),
        );
    }
    let existing = context["existing_design"].as_str();
    let mut data = json!([sprint, context["platform"], surfaces, spec_digest, pins]);
    // Keep existing reference-based handoff fingerprints valid.
    if matches!(
        context["design_source"].as_str(),
        Some("scratch" | "existing")
    ) {
        data.as_array_mut()
            .unwrap()
            .push(json!([context["design_source"], existing]));
    }
    let binding = crate::plan::hash(&serde_json::to_vec(&data).map_err(|e| e.to_string())?);
    Ok(Scope {
        sprint,
        existing,
        spec,
        surfaces,
        pins,
        binding,
    })
}

fn book(root: &Path) -> Result<Book, String> {
    if !safe(root, HANDOFF)?
        .try_exists()
        .map_err(|e| format!("{HANDOFF}: {e}"))?
    {
        return Ok(Book {
            schema: 1,
            sprints: BTreeMap::new(),
            generated: None,
        });
    }
    let book: Book = parse(root, HANDOFF)?;
    if book.schema != 1 || book.sprints.keys().any(|id| !valid_id(id)) {
        return Err(format!(
            "Unsupported schema or invalid sprint ID in {HANDOFF}"
        ));
    }
    Ok(book)
}

pub(super) fn parse<T: serde::de::DeserializeOwned>(root: &Path, path: &str) -> Result<T, String> {
    serde_json::from_str(&read(root, path)?).map_err(|e| format!("{path}: {e}"))
}

pub(super) fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > 1024 * 1024 {
        return Err("Review history exceeds the 1 MiB document limit".into());
    }
    Ok(bytes)
}

fn figma_key(link: &str) -> Option<&str> {
    let (kind, tail) = link
        .strip_prefix("https://www.figma.com/")
        .or_else(|| link.strip_prefix("https://figma.com/"))?
        .split_once('/')?;
    let key = tail.split(['/', '?', '#']).next()?;
    (matches!(kind, "design" | "file")
        && !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_alphanumeric())
        && !link.chars().any(char::is_whitespace))
    .then_some(key)
}

fn node(link: &str, key: &str) -> bool {
    figma_key(link) == Some(key)
        && link.split_once('?').is_some_and(|(_, parameters)| {
            parameters.split('&').any(|parameter| {
                parameter.strip_prefix("node-id=").is_some_and(|id| {
                    id.split_once('-')
                        .or_else(|| id.split_once(':'))
                        .is_some_and(|(left, right)| {
                            [left, right].iter().all(|part| {
                                !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
                            })
                        })
                })
            })
        })
}

fn filled(values: &[&str], field: &str) -> Result<(), String> {
    if values.iter().any(|value| value.trim().is_empty()) {
        Err(format!("Incomplete {field}"))
    } else {
        Ok(())
    }
}

fn validate(handoff: &Handoff, scope: &Scope<'_>) -> Result<(), String> {
    if handoff.schema != 1 {
        return Err("Unsupported design handoff schema".into());
    }
    let key = figma_key(&handoff.file).ok_or("A real HTTPS Figma design file link is required")?;
    if scope
        .existing
        .is_some_and(|link| figma_key(link) != Some(key))
    {
        return Err("Use the existing Figma file selected for this sprint".into());
    }
    if !node(&handoff.representative, key)
        || !node(&handoff.demanding_state, key)
        || handoff.representative == handoff.demanding_state
    {
        return Err(
            "Supply distinct representative and demanding-state node links in the same Figma file"
                .into(),
        );
    }
    let direction = &handoff.direction;
    filled(
        &[
            &handoff.version,
            &direction.adaptation,
            &direction.exclusions,
            &direction.hierarchy,
            &direction.artwork,
        ],
        "named version or direction",
    )?;
    let paths = scope
        .pins
        .as_array()
        .ok_or("Invalid reference pin list")?
        .iter()
        .map(|pin| {
            pin["path"]
                .as_str()
                .ok_or("Reference pin has no local path")
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    if direction
        .observations
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        != paths
        || direction
            .observations
            .values()
            .any(|note| note.trim().is_empty())
    {
        return Err("Record one observation per exact scoped pinned reference path".into());
    }
    if handoff.evidence.is_empty()
        || handoff.evidence.iter().collect::<BTreeSet<_>>().len() != handoff.evidence.len()
    {
        return Err("Supply distinct local design review evidence paths".into());
    }
    match (&handoff.stage, &handoff.delivery) {
        (Stage::Sample, None) => Ok(()),
        (Stage::Final, Some(delivery)) => {
            filled(
                &[
                    &delivery.typography,
                    &delivery.colors,
                    &delivery.spacing,
                    &delivery.components,
                    &delivery.variants,
                    &delivery.layout,
                    &delivery.audit,
                ],
                "design tokens, component behavior or audit",
            )?;
            if delivery.flows.is_empty() {
                return Err(
                    "Record connected flows with entry, destination, back and recovery".into(),
                );
            }
            for flow in &delivery.flows {
                if !node(&flow.entry, key)
                    || !node(&flow.destination, key)
                    || !node(&flow.back, key)
                    || !node(&flow.recovery, key)
                {
                    return Err("Every connected flow needs entry, destination, back and recovery node links in the design file".into());
                }
            }
            for state in STATES {
                let valid = match delivery.states.get(*state) {
                    Some(State::Frame { node: link }) => node(link, key),
                    Some(State::Exclusion { excluded }) => {
                        !matches!(*state, "error" | "retry") && !excluded.trim().is_empty()
                    }
                    None => false,
                };
                if !valid {
                    return Err(format!(
                        "Missing or invalid {state} state; provide the recovery frame, or a reasoned exclusion where applicable"
                    ));
                }
            }
            if delivery.states.len() != STATES.len() {
                return Err("Unknown design state in final handoff".into());
            }
            Ok(())
        }
        _ => Err("Samples omit delivery; final designs require delivery and audit".into()),
    }
}

fn current(root: &Path, scope: &Scope<'_>, entry: &Submission) -> Result<(), String> {
    if entry.binding != scope.binding || entry.pins != scope.pins {
        return Err(
            "Design scope, sprint spec or reference pins changed; import a new handoff for review"
                .into(),
        );
    }
    validate(&entry.handoff, scope)?;
    if !entry
        .evidence
        .iter()
        .map(|e| &e.path)
        .eq(&entry.handoff.evidence)
    {
        return Err("Design review evidence paths no longer match the handoff".into());
    }
    for item in &entry.evidence {
        evidence_current(root, item)?;
    }
    if let Some(review) = &entry.review {
        filled(
            &[&review.reviewer, &review.note],
            "reviewer or decision note",
        )?;
        evidence_current(root, &review.evidence)?;
    }
    Ok(())
}

fn approved_sample(
    root: &Path,
    scope: &Scope<'_>,
    sample: &Submission,
    final_design: &Handoff,
) -> Result<(), String> {
    if sample.handoff.stage != Stage::Sample
        || !sample
            .review
            .as_ref()
            .is_some_and(|r| r.decision == Decision::Approve)
    {
        return Err("Approve a representative sample and demanding state first".into());
    }
    current(root, scope, sample)?;
    let first = &sample.handoff;
    if first.representative != final_design.representative
        || first.demanding_state != final_design.demanding_state
        || first.direction != final_design.direction
    {
        return Err("The representative screen, demanding state or art direction changed; review an updated sample first".into());
    }
    Ok(())
}

fn markdown(
    entry: &Submission,
    scope: &Scope<'_>,
    review: &Review,
) -> Result<(String, String), String> {
    let Handoff {
        file,
        version,
        representative,
        demanding_state,
        direction,
        delivery,
        ..
    } = &entry.handoff;
    let delivery = delivery.as_ref().ok_or("Missing final design delivery")?;
    let header = format!(
        "Sprint: `{}`  \nSurfaces: {}  \nFigma file: {file}  \nNamed version: {version}  \nApproved by: {}  \nReview evidence: `{}`\n",
        scope.sprint,
        scope.surfaces.join(", "),
        review.reviewer,
        review.evidence.path
    );
    let mut direction_doc = format!(
        "# Design direction\n\n{header}\nRepresentative: {representative}  \nDemanding state: {demanding_state}\n\n## Reference observations\n"
    );
    if direction.observations.is_empty() {
        direction_doc.push_str("No reference pins were used.\n");
    }
    for (path, observation) in &direction.observations {
        direction_doc.push_str(&format!("- `{path}`: {observation}\n"));
    }
    direction_doc.push_str(&format!(
        "\n## Adaptation\n{}\n\n## Exclusions\n{}\n\n## Hierarchy\n{}\n\n## Original artwork\n{}\n",
        direction.adaptation, direction.exclusions, direction.hierarchy, direction.artwork
    ));
    let mut system_doc = format!(
        "# Design system\n\n{header}\n## Typography\n{}\n\n## Color\n{}\n\n## Spacing\n{}\n\n## Components\n{}\n\n## Variants\n{}\n\n## Layout behavior\n{}\n\n## Design audit\n{}\n\n## Connected flows\n",
        delivery.typography,
        delivery.colors,
        delivery.spacing,
        delivery.components,
        delivery.variants,
        delivery.layout,
        delivery.audit
    );
    for flow in &delivery.flows {
        system_doc.push_str(&format!(
            "- {} → {} (back: {}; recovery: {})\n",
            flow.entry, flow.destination, flow.back, flow.recovery
        ));
    }
    system_doc.push_str("\n## State coverage\n");
    for (id, state) in &delivery.states {
        match state {
            State::Frame { node } => system_doc.push_str(&format!("- {id}: {node}\n")),
            State::Exclusion { excluded } => {
                system_doc.push_str(&format!("- {id}: out of scope ({excluded})\n"))
            }
        }
    }
    Ok((direction_doc, system_doc))
}

pub(super) fn sample_ready(root: &Path, context: &Value) -> Result<(), String> {
    let scope = scope(root, context)?;
    let book = book(root)?;
    let sample = book
        .sprints
        .get(scope.sprint)
        .and_then(|entries| {
            entries
                .iter()
                .rev()
                .find(|e| e.handoff.stage == Stage::Sample)
        })
        .ok_or("Review the representative screen and demanding state first")?;
    approved_sample(root, &scope, sample, &sample.handoff)
}

pub(crate) fn approved(root: &Path, context: &Value) -> Result<(), String> {
    if surfaces(context)?.is_empty() {
        return Ok(());
    }
    let scope = scope(root, context)?;
    let book = book(root)?;
    let entries = book
        .sprints
        .get(scope.sprint)
        .ok_or("No design handoff imported; run biner design brief")?;
    let entry = entries
        .last()
        .ok_or("No design handoff imported; run biner design brief")?;
    current(root, &scope, entry)?;
    let review = entry
        .review
        .as_ref()
        .filter(|r| r.decision == Decision::Approve && entry.handoff.stage == Stage::Final)
        .ok_or("Current audited design is not approved; run biner design show")?;
    let sample = entries
        .iter()
        .rev()
        .find(|e| e.handoff.stage == Stage::Sample)
        .ok_or("Missing approved representative sample")?;
    approved_sample(root, &scope, sample, &entry.handoff)?;
    let (direction, system) = markdown(entry, &scope, review)?;
    for (file, expected) in [(DIRECTION, direction), (SYSTEM, system)] {
        if read(root, file)? != expected {
            return Err(format!(
                "{file} changed after approval; review the new design version"
            ));
        }
    }
    Ok(())
}

pub(crate) fn brief(root: &Path, context: &Value) -> Result<String, String> {
    let scope = scope(root, context)?;
    let book = book(root)?;
    let entry = book
        .sprints
        .get(scope.sprint)
        .and_then(|entries| entries.last());
    let mut text = format!(
        "# OMP Figma handoff\n\nRead `AGENTS.md`, `{}` and the resolved rules for this task.\nSurfaces: {}. Work only in this scope.\n\n## Inspect pinned sources first\n",
        scope.spec,
        scope.surfaces.join(", ")
    );
    if let Some(link) = scope.existing {
        text.push_str(&format!("Continue in the existing Figma file: {link}. Inspect its current components and approved screens before editing. Preserve unrelated work.\n"));
    } else if context["design_source"] == "scratch" {
        text.push_str("Design from scratch using the sprint brief. Propose an original visual direction without using previous project pins.\n");
    }
    for pin in scope.pins.as_array().ok_or("Invalid pin list")? {
        text.push_str(&format!("- Inspect `{}` ({} v{}, {}) for {}; record observed patterns, adaptation and exclusions.\n", pin["path"].as_str().ok_or("Missing pinned path")?, pin["id"].as_str().unwrap_or("pin"), pin["version"], pin["role"].as_str().unwrap_or("reference"), pin["surface"].as_str().unwrap_or("surface")));
    }
    if scope.pins.as_array().is_some_and(Vec::is_empty) {
        text.push_str("No pins in scope. Do not claim a visual reference was inspected.\n");
    }
    text.push_str("\nUse the Figma MCP in OMP with editable text, buttons, charts and Auto Layout. Reuse existing components, variables and variants; use OMP generate_image for original artwork only. Do not spend Figma AI credits. Label references, original art, concept mocks and verified runtime captures distinctly.\n\n");
    match entry {
        Some(entry) if current(root, &scope, entry).is_ok() => {
            text.push_str(&format!("Current Figma file: {}\nNamed version: {}\nRepresentative: {}\nDemanding state: {}\n", entry.handoff.file, entry.handoff.version, entry.handoff.representative, entry.handoff.demanding_state));
            match (&entry.handoff.stage, &entry.review) {
                (_, Some(review)) if review.decision == Decision::Revise => text.push_str(&format!("\nRequested revision: {}\nReview evidence: `{}`. Change only the affected nodes; import a new named version at the same stage. Stop for owner review.\n", review.note, review.evidence.path)),
                (Stage::Sample, Some(_)) => text.push_str("\nDevelop the approved direction into tokens and components, connect the prototype (entry, back, recovery), and audit loading, empty, error, retry, permission, long copy and applicable purchases. Document exclusions and audit evidence. Import the final named version and stop for owner review.\n"),
                (Stage::Final, Some(_)) => {
                    approved(root, context)?;
                    text.push_str(&format!("\nRead the approved `{DIRECTION}` and `{SYSTEM}`. Design approval is not implementation authorization. Wait for an explicit sprint/task transition.\n"));
                }
                (_, None) => text.push_str("\nAwait owner review of this version. Do not start another design or implementation.\n"),
            }
        }
        _ => text.push_str("Design one representative editable screen and one demanding state. Document art direction and local evidence, import the sample named version, and stop for owner review.\n"),
    }
    text.push_str("\nIf Figma tooling is unavailable, keep the handoff pending. Import real links and evidence later with `biner design import HANDOFF.json`; do not invent them.\n");
    Ok(text)
}

pub(crate) fn run(root: &Path, args: Args) -> Result<Value, String> {
    let context = next(root);
    match args.command {
        Command::Brief => Ok(json!({"text":brief(root, &context)?})),
        Command::Show => {
            let scope = scope(root, &context)?;
            let book = book(root)?;
            let history = book
                .sprints
                .get(scope.sprint)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let (status, reason) = match history.last() {
                None => ("pending", "No handoff imported".into()),
                Some(entry) => match current(root, &scope, entry) {
                    Err(reason) => ("stale", reason),
                    Ok(()) => match (&entry.handoff.stage, &entry.review) {
                        (_, None) => ("pending", "Awaiting owner review".into()),
                        (_, Some(r)) if r.decision == Decision::Revise => {
                            ("revision-requested", r.note.clone())
                        }
                        (Stage::Sample, Some(_)) => (
                            "sample-approved",
                            "Continue design system and audit; implementation is not authorized"
                                .into(),
                        ),
                        (Stage::Final, Some(_)) => match approved(root, &context) {
                            Ok(()) => (
                                "approved",
                                "Design approved; no sprint or task changed".into(),
                            ),
                            Err(reason) => ("stale", reason),
                        },
                    },
                },
            };
            Ok(
                json!({"status":status,"reason":reason,"history":history,"text":format!("Design {status}: {reason}")}),
            )
        }
        Command::Import { file, replace } => {
            let scope = scope(root, &context)?;
            let handoff: Handoff = parse(root, &file)?;
            validate(&handoff, &scope)?;
            let mut book = book(root)?;
            let entries = book.sprints.entry(scope.sprint.into()).or_default();
            if entries
                .iter()
                .any(|entry| entry.handoff.version == handoff.version)
            {
                return Err(
                    "Use a new named Figma version; this version is already in review history"
                        .into(),
                );
            }
            if entries.last().is_some_and(|entry| {
                entry.review.is_none()
                    || entry.review.as_ref().is_some_and(|r| {
                        r.decision == Decision::Approve && entry.handoff.stage == Stage::Final
                    })
            }) && !replace
            {
                return Err(
                    "Use --replace to supersede a pending handoff or final approval".into(),
                );
            }
            if handoff.stage == Stage::Final {
                let sample = entries
                    .iter()
                    .rev()
                    .find(|entry| entry.handoff.stage == Stage::Sample)
                    .ok_or("Import and approve a representative sample first")?;
                approved_sample(root, &scope, sample, &handoff)?;
            }
            let evidence = handoff
                .evidence
                .iter()
                .map(|path| evidence(root, path))
                .collect::<Result<_, _>>()?;
            entries.push(Submission {
                handoff,
                binding: scope.binding,
                pins: scope.pins,
                evidence,
                review: None,
            });
            save(root, HANDOFF, &json_bytes(&book)?, true)?;
            Ok(
                json!({"status":"pending","text":"Design handoff imported. Await owner review; no sprint or task changed."}),
            )
        }
        Command::Review {
            decision,
            reviewer,
            evidence: path,
            note,
            replace_docs,
        } => {
            let scope = scope(root, &context)?;
            filled(&[&reviewer, &note], "reviewer or decision note")?;
            let mut book = book(root)?;
            let entries = book
                .sprints
                .get_mut(scope.sprint)
                .ok_or("No design handoff to review")?;
            let (entry, previous) = entries
                .split_last_mut()
                .ok_or("No design handoff to review")?;
            if entry.review.is_some() {
                return Err(
                    "This version already has a decision; import the next named version".into(),
                );
            }
            current(root, &scope, entry)?;
            let review = Review {
                decision,
                reviewer,
                evidence: evidence(root, &path)?,
                note,
                timestamp: timestamp()?,
            };
            let final_approval =
                decision == Decision::Approve && entry.handoff.stage == Stage::Final;
            if replace_docs && !final_approval {
                return Err("--replace-docs applies to final design approval only".into());
            }
            let mut changes = Vec::new();
            if final_approval {
                let sample = previous
                    .iter()
                    .rev()
                    .find(|e| e.handoff.stage == Stage::Sample)
                    .ok_or("Missing approved representative sample")?;
                approved_sample(root, &scope, sample, &entry.handoff)?;
                let (direction, system) = markdown(entry, &scope, &review)?;
                let generated = Generated {
                    direction: crate::plan::hash(direction.as_bytes()),
                    system: crate::plan::hash(system.as_bytes()),
                };
                for (file, body, prior) in [
                    (
                        DIRECTION,
                        direction,
                        book.generated.as_ref().map(|g| &g.direction),
                    ),
                    (SYSTEM, system, book.generated.as_ref().map(|g| &g.system)),
                ] {
                    let exists = safe(root, file)?
                        .try_exists()
                        .map_err(|e| format!("{file}: {e}"))?;
                    if exists && !replace_docs {
                        let contents = read(root, file)?;
                        if contents != body
                            && !prior
                                .is_some_and(|hash| crate::plan::hash(contents.as_bytes()) == *hash)
                        {
                            return Err(format!(
                                "{file} contains owner changes; inspect them before explicitly approving with --replace-docs"
                            ));
                        }
                    }
                    if body.len() > 1024 * 1024 {
                        return Err(format!(
                            "{file}: generated document exceeds the 1 MiB limit"
                        ));
                    }
                    changes.push((file.into(), body.into_bytes(), exists));
                }
                book.generated = Some(generated);
            }
            entry.review = Some(review);
            changes.push((HANDOFF.into(), json_bytes(&book)?, true));
            transaction(root, changes)?;
            let status = match (decision, final_approval) {
                (Decision::Revise, _) => "revision-requested",
                (Decision::Approve, false) => "sample-approved",
                (Decision::Approve, true) => "approved",
            };
            Ok(
                json!({"status":status,"text":format!("Design {status}. No sprint or task changed.")}),
            )
        }
    }
}
