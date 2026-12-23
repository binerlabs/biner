use super::{Common, json_bytes, optional, validate_text};
use crate::plan::hash;
use crate::workflow::{read, safe, transaction};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const DECISIONS: &str = "docs/discovery/DECISIONS.json";
const PRODUCT_FIELDS: &[&str] = &[
    "idea", "name", "audience", "problem", "payer", "reach", "evidence", "platform", "goal",
];

#[derive(Args)]
pub(crate) struct ImportArgs {
    #[command(flatten)]
    pub common: Common,
    /// Workspace-relative Markdown handoff or approved document
    #[arg(value_name = "HANDOFF.md", conflicts_with = "existing")]
    source: Option<String>,
    /// Adopt supported documents in place without duplicating them
    #[arg(long)]
    existing: bool,
    /// Owner's explicit decision; never taken from imported content
    #[arg(long, value_enum)]
    decision: Option<Decision>,
    /// Explicitly set a decision field; repeat for each field
    #[arg(long, value_name = "KEY=VALUE")]
    field: Vec<String>,
    /// Default choice when a destination already has different content
    #[arg(long, value_enum)]
    conflict: Option<Conflict>,
    /// Override the conflict choice for one destination; repeat as needed
    #[arg(long, value_name = "PATH=keep|replace")]
    file_conflict: Vec<String>,
    /// Default choice when a previously recorded field differs
    #[arg(long, value_enum)]
    field_conflict: Option<Conflict>,
    /// Apply the import shown in preview
    #[arg(long)]
    execute: bool,
    /// Require the exact preview digest when applying an import
    #[arg(long, requires = "execute", value_name = "SHA256")]
    digest: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "UPPERCASE")]
enum Decision {
    Stop,
    Test,
    Build,
}

#[derive(Clone, Copy, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
enum Conflict {
    Keep,
    Replace,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frontmatter {
    schema: Option<u8>,
    decision: Option<Decision>,
    #[serde(default)]
    fields: BTreeMap<String, String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decisions {
    schema: u8,
    decision: Option<Decision>,
    pub fields: BTreeMap<String, String>,
    pub documents: BTreeMap<String, String>,
}

pub(super) fn recorded(root: &Path) -> Result<Decisions, String> {
    let Some(raw) = optional(root, DECISIONS)? else {
        return Ok(Decisions {
            schema: 1,
            ..Decisions::default()
        });
    };
    let data: Decisions = serde_json::from_str(&raw).map_err(|e| format!("{DECISIONS}: {e}"))?;
    if data.schema != 1 {
        return Err(format!("{DECISIONS}: unsupported schema {}", data.schema));
    }
    check_fields(&data.fields)?;
    for path in data.documents.keys() {
        crate::workflow::safe(root, path)?;
    }
    Ok(data)
}

pub(crate) fn recommendation(root: &Path, context: &mut Value) -> Result<(), String> {
    let decisions = recorded(root)?;
    context["decision"] = json!(decisions.decision);
    match decisions.decision {
        Some(Decision::Stop) => {
            context["action"] = json!("stop; no build selected");
            context["invocation"] = Value::Null;
        }
        Some(Decision::Test) => {
            context["action"] = json!("test the opportunity again");
            context["invocation"] = json!("biner prompts validation");
        }
        Some(Decision::Build) => {
            context["task_kind"] = json!("setup");
            context["action"] = json!("choose the project target");
            context["invocation"] = json!("biner init --help");
        }
        None if !decisions.documents.is_empty() => {
            context["action"] = json!("review adopted documents and unresolved decisions");
            context["invocation"] = json!("biner import --existing");
        }
        None if safe(root, "HANDOFF.md")?.is_file() => {
            context["action"] = json!("review research handoff");
            context["invocation"] = json!("biner import HANDOFF.md");
        }
        None if context["project_state"] == "empty" && has_documents(root) => {
            context["action"] = json!("review existing documents");
            context["invocation"] = json!("biner import --existing");
        }
        None => {}
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Document {
    Opportunity,
    Market,
    Blueprint,
    Identity,
    Product,
    Roadmap,
    Handoff,
}

impl Document {
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Opportunity => &["BUSINESS_OPPORTUNITY_DISCOVERY.md"],
            Self::Market => &["MARKET_DISCOVERY.md", "ASO_PRODUCT_DISCOVERY.md"],
            Self::Blueprint => &["PRODUCT_BLUEPRINT.md"],
            Self::Identity => &["APP_IDENTITY.md"],
            Self::Product => &["PRODUCT.md", "PRODUCT_SPEC.md"],
            Self::Roadmap => &["ROADMAP.md", "PRODUCT_ROADMAP.md", "MVP_FLOW.md"],
            Self::Handoff => &["HANDOFF.md"],
        }
    }

    fn default_path(self) -> &'static str {
        match self {
            Self::Opportunity => "docs/discovery/BUSINESS_OPPORTUNITY_DISCOVERY.md",
            Self::Market => "docs/discovery/MARKET_DISCOVERY.md",
            Self::Blueprint => "docs/PRODUCT_BLUEPRINT.md",
            Self::Identity => "docs/APP_IDENTITY.md",
            Self::Product => "docs/PRODUCT.md",
            Self::Roadmap => "docs/ROADMAP.md",
            Self::Handoff => "docs/discovery/HANDOFF.md",
        }
    }

    fn from_heading(line: &str) -> Option<Self> {
        match line
            .strip_prefix("## ")?
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "opportunity" | "business opportunity discovery" => Some(Self::Opportunity),
            "market discovery" | "market evidence" => Some(Self::Market),
            "product blueprint" => Some(Self::Blueprint),
            "identity" | "app identity" => Some(Self::Identity),
            "product" | "product spec" | "product specification" => Some(Self::Product),
            "roadmap" | "product roadmap" => Some(Self::Roadmap),
            _ => None,
        }
    }

    fn candidates(self) -> impl Iterator<Item = String> {
        self.names().iter().flat_map(|name| {
            [
                name.to_string(),
                format!("docs/{name}"),
                format!("docs/discovery/{name}"),
            ]
        })
    }
}

const DOCUMENTS: [Document; 7] = [
    Document::Opportunity,
    Document::Market,
    Document::Blueprint,
    Document::Identity,
    Document::Product,
    Document::Roadmap,
    Document::Handoff,
];

struct Candidate {
    source: String,
    destination: String,
    content: String,
}

fn parse_assignments<A>(
    values: Vec<String>,
    mut parse: impl FnMut(&str) -> Result<A, String>,
) -> Result<BTreeMap<String, A>, String> {
    let mut result = BTreeMap::new();
    for entry in values {
        let (key, value) = entry
            .split_once('=')
            .ok_or_else(|| "Expected KEY=VALUE".to_owned())?;
        validate_text("key", key)?;
        if result.insert(key.into(), parse(value)?).is_some() {
            return Err(format!("Duplicate choice for {key}"));
        }
    }
    Ok(result)
}

fn check_fields(fields: &BTreeMap<String, String>) -> Result<(), String> {
    for (key, value) in fields {
        if !PRODUCT_FIELDS.contains(&key.as_str()) {
            return Err(format!(
                "Unknown decision field {key}; choose {}",
                PRODUCT_FIELDS.join(", ")
            ));
        }
        validate_text(key, value)?;
    }
    Ok(())
}

fn markdown(path: &str, content: &str) -> Result<(), String> {
    if content.trim().is_empty()
        || content
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err(format!(
            "{path}: expected nonempty Markdown without control characters"
        ));
    }
    Ok(())
}

fn sections(content: &str) -> impl Iterator<Item = (Document, &str)> {
    let mut fence: Option<(u8, usize)> = None;
    let mut boundaries = Vec::new();
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() <= 3 {
            let first = trimmed.as_bytes().first().copied();
            let marker = first
                .filter(|c| matches!(*c, b'`' | b'~'))
                .map(|c| (c, trimmed.bytes().take_while(|b| *b == c).count()));
            match (fence, marker) {
                (Some((c, len)), Some((d, n)))
                    if c == d && len <= n && trimmed[n..].trim().is_empty() =>
                {
                    fence = None
                }
                (None, Some((c, n))) if n >= 3 => fence = Some((c, n)),
                (None, _) if line.starts_with("## ") => {
                    boundaries.push((offset, Document::from_heading(line)))
                }
                _ => {}
            }
        }
        offset += line.len();
    }
    boundaries.push((content.len(), None));
    (0..boundaries.len() - 1).filter_map(move |i| {
        let (start, doc) = boundaries[i];
        doc.map(|doc| (doc, &content[start..boundaries[i + 1].0]))
    })
}

fn split_frontmatter(content: &str) -> Result<(Frontmatter, &str), String> {
    let mut lines = content.split_inclusive('\n');
    let Some(first) = lines.next().filter(|s| s.trim_end() == "---") else {
        return Ok((Frontmatter::default(), content));
    };
    let mut offset = first.len();
    for line in lines {
        if line.trim_end() == "---" {
            let data: Frontmatter = serde_yaml_ng::from_str(&content[first.len()..offset])
                .map_err(|e| format!("Invalid handoff frontmatter: {e}"))?;
            if data.schema != Some(1) {
                return Err("Handoff frontmatter must declare schema: 1".into());
            }
            check_fields(&data.fields)?;
            return Ok((data, &content[offset + line.len()..]));
        }
        offset += line.len();
    }
    Err("Handoff frontmatter is missing its closing ---".into())
}

// Only suggest a preview. Parsing and conflict checks belong to import.
fn has_documents(root: &Path) -> bool {
    DOCUMENTS
        .into_iter()
        .flat_map(Document::candidates)
        .any(|path| safe(root, &path).is_ok_and(|file| file.is_file()))
}

fn existing(root: &Path) -> Result<Vec<Candidate>, String> {
    let mut files = Vec::new();
    for path in DOCUMENTS.into_iter().flat_map(Document::candidates) {
        if let Some(content) = optional(root, &path)? {
            markdown(&path, &content)?;
            files.push(Candidate {
                source: path.clone(),
                destination: path,
                content,
            });
        }
    }
    if files.is_empty() {
        return Err(
            "No supported Markdown documents found at workspace root, docs/, or docs/discovery/"
                .into(),
        );
    }
    Ok(files)
}

fn destination(root: &Path, doc: Document) -> Result<String, String> {
    let mut paths = Vec::new();
    for path in doc.candidates() {
        if optional(root, &path)?.is_some() {
            paths.push(path);
        }
    }
    match paths.len() {
        0 => Ok(doc.default_path().into()),
        1 => Ok(paths.remove(0)),
        _ => Err(format!(
            "Multiple existing destinations are possible ({}). Import the chosen document directly or adopt with --existing.",
            paths.join(", ")
        )),
    }
}

fn from_source(root: &Path, source: &str) -> Result<(Frontmatter, Vec<Candidate>), String> {
    if Path::new(source).extension().and_then(|e| e.to_str()) != Some("md")
        || source.chars().any(char::is_control)
    {
        return Err("Import source must be a workspace-relative Markdown file".into());
    }
    let content = read(root, source)?;
    markdown(source, &content)?;
    let filename = Path::new(source)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if let Some(doc) = DOCUMENTS[..6]
        .iter()
        .find(|doc| doc.names().contains(&filename))
    {
        let destination = if doc.candidates().any(|path| path == source) {
            source.into()
        } else {
            destination(root, *doc)?
        };
        return Ok((
            Frontmatter::default(),
            vec![Candidate {
                source: source.into(),
                destination,
                content,
            }],
        ));
    }
    let (meta, body) = split_frontmatter(&content)?;
    markdown(source, body)?;
    let mut docs = Vec::new();
    let mut seen = BTreeSet::new();
    for (doc, section) in sections(body) {
        let path = destination(root, doc)?;
        if !seen.insert(path.clone()) {
            return Err(format!("Handoff contains multiple sections for {path}"));
        }
        docs.push(Candidate {
            source: source.into(),
            destination: path,
            content: section.into(),
        });
    }
    // The full original remains the evidence source, including unmapped sections.
    docs.insert(
        0,
        Candidate {
            source: source.into(),
            destination: source.into(),
            content,
        },
    );
    Ok((meta, docs))
}

pub(crate) fn import(root: &Path, args: ImportArgs) -> Result<Value, String> {
    let (meta, candidates) = if let Some(source) = &args.source {
        from_source(root, source)?
    } else if args.existing {
        (Frontmatter::default(), existing(root)?)
    } else if args.decision.is_some() {
        (Frontmatter::default(), Vec::new())
    } else {
        return Err("Provide HANDOFF.md, --existing, or an explicit --decision".into());
    };
    let mut records = recorded(root)?;
    let applied_decision = args.decision.or(records.decision);
    let mut text = String::from("Handoff import preview\n");
    let mut blockers = Vec::new();
    if args.source.is_some() && args.decision.is_none() {
        blockers.push(
            "Choose --decision stop, test, or build; imported recommendations are not approval"
                .into(),
        );
    }
    if let Some(decision) = meta.decision {
        use std::fmt::Write;
        let rendered = serde_json::to_value(decision).map_err(|e| e.to_string())?;
        let _ = writeln!(
            text,
            "Handoff recommendation: {} (unapproved)",
            rendered.as_str().unwrap_or_default()
        );
    }
    let explicit_fields = parse_assignments(args.field, |v| Ok(v.to_owned()))?;
    check_fields(&explicit_fields)?;
    let mut field_plan = Vec::new();
    for key in meta
        .fields
        .keys()
        .chain(explicit_fields.keys())
        .collect::<BTreeSet<_>>()
    {
        let explicit = explicit_fields.get(key);
        let incoming = explicit.unwrap_or_else(|| &meta.fields[key]);
        let prior = records.fields.get(key);
        let comparison = json!({"recorded":prior,"incoming":incoming});
        let had_prior = prior.is_some();
        let status = if prior == Some(incoming) {
            "unchanged"
        } else if explicit.is_some()
            || !had_prior
            || matches!(args.field_conflict, Some(Conflict::Replace))
        {
            records.fields.insert(key.clone(), incoming.clone());
            if had_prior { "replace" } else { "record" }
        } else if matches!(args.field_conflict, Some(Conflict::Keep)) {
            "keep"
        } else {
            blockers.push(format!(
                "Resolve field {key} with --field KEY=VALUE or --field-conflict keep|replace"
            ));
            "conflict"
        };
        field_plan.push(json!({"field":key,"status":status,"values":comparison}));
        text.push_str(&format!("Field {key}: {status}\n"));
    }
    let mut choices = parse_assignments(args.file_conflict, |v| match v {
        "keep" => Ok(Conflict::Keep),
        "replace" => Ok(Conflict::Replace),
        _ => Err("File conflict choice must be keep or replace".into()),
    })?;
    let mut changes = Vec::new();
    let mut files = Vec::new();
    let mut fingerprints = Vec::new();
    for Candidate {
        source,
        destination,
        content,
    } in candidates
    {
        let current = optional(root, &destination)?;
        if source == destination && current.as_deref() != Some(content.as_str()) {
            return Err(format!(
                "{source} changed while preparing the import; preview again"
            ));
        }
        let source_hash = hash(content.as_bytes());
        let choice = choices.remove(&destination).or(args.conflict);
        fingerprints.push((
            source.clone(),
            destination.clone(),
            source_hash.clone(),
            current.as_deref().map(|s| hash(s.as_bytes())),
            choice,
        ));
        let (status, digest) = match current {
            Some(data) if data == content => ("unchanged", Some(source_hash)),
            Some(data) => match choice {
                Some(Conflict::Keep) => ("keep", Some(hash(data.as_bytes()))),
                Some(Conflict::Replace) => {
                    changes.push((destination.clone(), content.into_bytes(), true));
                    ("replace", Some(source_hash))
                }
                None => {
                    blockers.push(format!("Resolve {destination} with --file-conflict '{destination}=keep|replace' or --conflict"));
                    ("conflict", None)
                }
            },
            None => {
                changes.push((destination.clone(), content.into_bytes(), false));
                ("create", Some(source_hash))
            }
        };
        if let Some(digest) = digest {
            records.documents.insert(destination.clone(), digest);
        }
        files.push(json!({"source":source,"destination":destination,"status":status}));
        text.push_str(&format!("{destination}: {status}\n"));
    }
    if let Some(path) = choices.keys().next() {
        return Err(format!(
            "File conflict choice does not match an import destination: {path}"
        ));
    }
    records.decision = applied_decision;
    let old = optional(root, DECISIONS)?;
    let data = json_bytes(&records)?;
    let digest_input = serde_json::to_vec(&(
        root,
        &fingerprints,
        &explicit_fields,
        args.field_conflict,
        hash(&data),
        old.as_deref().map(|s| hash(s.as_bytes())),
    ))
    .map_err(|e| e.to_string())?;
    let digest = hash(&digest_input);
    if args.digest.as_ref().is_some_and(|given| given != &digest) {
        return Err("Handoff preview changed. Preview again before applying a decision.".into());
    }
    if old.as_ref().is_none_or(|raw| raw.as_bytes() != data) {
        changes.push((DECISIONS.into(), data, old.is_some()));
    }
    if args.execute && !blockers.is_empty() {
        return Err(blockers.join("; "));
    }
    if args.execute && !changes.is_empty() {
        transaction(root, changes)?;
        text = text.replacen("preview", "applied", 1);
    }
    if !blockers.is_empty() {
        text.push_str(&blockers.join("\n"));
    }
    let open: Vec<_> = PRODUCT_FIELDS
        .iter()
        .copied()
        .filter(|k| !records.fields.contains_key(*k))
        .collect();
    let next = match applied_decision {
        Some(Decision::Stop) => {
            "Keep the research. Do not start project setup on the basis of this decision."
        }
        Some(Decision::Test) => {
            "Run the cheapest test and record new dated evidence before revisiting BUILD."
        }
        Some(Decision::Build) => {
            "Review open decisions, then preview guided setup or use the existing project configuration. This does not authorize implementation."
        }
        None => {
            "Use the adopted documents in the existing workflow; no discovery decision is assumed."
        }
    };
    text.push_str(&format!("\n{next}\n"));
    Ok(
        json!({"text":text,"files":files,"fields":field_plan,"open_fields":open,"declared_decision":meta.decision,"decision":applied_decision,"can_apply":blockers.is_empty(),"applied":args.execute,"blockers":blockers,"next":next,"digest":digest}),
    )
}
