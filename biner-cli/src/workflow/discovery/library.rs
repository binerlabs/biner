use super::{
    Common, handoff, json_bytes, next, optional, validate_text, with_prompt, write_prompt,
};
use crate::workflow::{design, read, rules, save, valid_id};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

const LIBRARY: &str = "docs/prompts/LIBRARY.json";

const DISCOVERY_BODY: &str = "Extract known decisions and sources first. If a material input is missing, ask a targeted question rather than guessing. Reuse this conversation and earlier evidence for follow-ups; a new prompt is not required each turn.\n\nInvestigate repeated pain, the current workaround, frequency and urgency, the affected person and actual payer, observed spending, realistic acquisition, alternatives, and cost to serve. Seek contrary evidence and propose the cheapest credible test, including recruitment, a success threshold, and what would falsify the case. Use dated links to the underlying research sources. Separate facts, assumptions, and hypothetical examples; report missing data and do not invent customers, spending, sales, or validation.\n\nOutput a short evidence ledger, open questions, the cheapest test, and STOP, TEST again, or BUILD as options with reasons. Recommend only when evidence supports a recommendation. Leave the decision to me; a recommendation is never approval. If we prepare a HANDOFF.md, record what was approved and what remains open without inventing answers.\n";

#[derive(Args)]
pub(crate) struct PromptsArgs {
    #[command(flatten)]
    pub common: Common,
    /// Prompt ID; omit to list the library
    #[arg(value_name = "ID", conflicts_with = "export_library")]
    id: Option<String>,
    /// Override the workspace prompt library with a workspace-relative JSON file
    #[arg(long, value_name = "FILE")]
    library: Option<String>,
    /// Export the effective library to a new JSON file for editing
    #[arg(long, value_name = "FILE")]
    export_library: Option<String>,
    /// Supply a known input to the prompt; repeat for each input
    #[arg(long, requires = "id", value_name = "KEY=VALUE")]
    input: Vec<String>,
    /// Copy the rendered prompt or get the printable fallback
    #[arg(long, requires = "id")]
    copy: bool,
    /// Write a prompt to a new workspace-relative Markdown or text file
    #[arg(long, requires = "id", value_name = "FILE")]
    output: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Library {
    schema: u8,
    prompts: Vec<Prompt>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Prompt {
    id: String,
    title: String,
    target: String,
    inputs: Vec<Input>,
    body: String,
    expected_output: String,
    next_step: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Input {
    key: String,
    description: String,
    required: bool,
}

struct Template {
    id: &'static str,
    title: &'static str,
    target: &'static str,
    inputs: &'static [(&'static str, &'static str, bool)],
    body: &'static str,
    expected_output: &'static str,
    next_step: &'static str,
}

const WEB: &str = "ChatGPT Web";
const OMP: &str = "OMP";

const BUILTINS: &[Template] = &[
    Template {
        id: "discovery",
        title: "Opportunity discovery",
        target: WEB,
        inputs: &[
            (
                "reach",
                "People you can contact and through which channels",
                false,
            ),
            ("idea", "Any starting problem or idea", false),
        ],
        body: DISCOVERY_BODY,
        expected_output: "Dated evidence ledger and the next cheapest test; no assumed decision.",
        next_step: "Continue in the same conversation, or record the owner's choice with biner import.",
    },
    Template {
        id: "validation",
        title: "Validate an opportunity",
        target: WEB,
        inputs: &[
            ("idea", "Opportunity under test", true),
            ("reach", "Realistic access to participants", false),
            ("evidence", "Prior observations and dates", false),
        ],
        body: "Separate evidence of pain from willingness to pay. Identify the riskiest assumption and the cheapest falsifiable test. Provide a recruitment route, realistic budget, success threshold, and contrary evidence; distinguish observations, assumptions, and examples.",
        expected_output: "A test plan and dated results if already available, followed by STOP, TEST again, or BUILD options.",
        next_step: "Run the test before treating the result as validation. Leave any BUILD decision to the owner.",
    },
    Template {
        id: "decision-extraction",
        title: "Extract decisions from a discussion",
        target: WEB,
        inputs: &[],
        body: "Review this conversation. Separate owner decisions from model recommendations, hypotheses, and unresolved details. Preserve sources and dates. For a Markdown handoff, use optional YAML frontmatter (schema: 1, decision: STOP|TEST|BUILD, and a fields map using idea, name, audience, problem, payer, reach, evidence, platform, goal). Omit unknown fields; treat any file's decision as a recommendation until the owner confirms it locally. Use second-level sections for Business Opportunity Discovery, Market Discovery, Product Blueprint, App Identity, Product Spec, and Roadmap only when supported.",
        expected_output: "One HANDOFF.md or updates to existing approved documents, with decisions, rationale, evidence and gaps.",
        next_step: "Preview biner import HANDOFF.md and select an explicit owner decision.",
    },
    Template {
        id: "product-blueprint",
        title: "Product blueprint",
        target: WEB,
        inputs: &[
            ("idea", "Chosen opportunity", true),
            ("audience", "Reachable initial audience", false),
        ],
        body: "Describe the first valuable outcome, user's current workaround, primary flow, exclusions, and risk. Do not infer demand or include future features as committed scope.",
        expected_output: "A concise blueprint with audience, flow, minimum usable increment, exclusions, and verifiable acceptance criteria.",
        next_step: "Review the blueprint with the owner before turning it into milestones.",
    },
    Template {
        id: "identity",
        title: "App identity",
        target: WEB,
        inputs: &[
            ("idea", "Product and intended outcome", true),
            ("audience", "Initial audience", false),
            ("name", "Any approved name", false),
        ],
        body: "Develop original positioning, product naming options, voice, and exclusions from the approved scope. Distinguish suggestions from approved choices. Do not claim name, trademark, or domain availability without verification.",
        expected_output: "A short identity brief with positioning, tone, original direction, and open decisions.",
        next_step: "Ask the owner to choose and update the existing identity document.",
    },
    Template {
        id: "roadmap",
        title: "Product roadmap",
        target: WEB,
        inputs: &[("goal", "Product milestone or primary outcome", true)],
        body: "Separate product milestones from delivery sprints. Order the smallest valuable increments by dependencies and learning. Keep later work lightweight and carry unresolved product decisions forward.",
        expected_output: "A compact roadmap with milestone outcomes, dependencies, non-goals, and the first candidate sprint.",
        next_step: "Create only the chosen delivery sprint with biner sprint new.",
    },
    Template {
        id: "tech-stack",
        title: "Choose a technology stack",
        target: OMP,
        inputs: &[(
            "platform",
            "Web, iOS, or a clearly scoped mixed project",
            true,
        )],
        body: "Inspect supported existing project configuration before suggesting a stack. Compare the simplest options against product and deployment constraints. Separate selected, installed, verified and missing states; do not provision services.",
        expected_output: "A concise target-specific TECH_STACK table and a reason for each selected component.",
        next_step: "Preview guided requirements with biner discover --setup --platform web or ios.",
    },
    Template {
        id: "tool-requirements",
        title: "Choose CLI, LSP and MCP requirements",
        target: OMP,
        inputs: &[("platform", "Active target for this operation", true)],
        body: "Inspect local project configuration and select only tools that support this target and scope. Separate selected, installed, verified and missing. Describe the smallest explicit check for each tool. Never put credentials in requirements Markdown or claim that a declaration proves readiness.",
        expected_output: "Concise CLI, LSP, MCP and relevant integration checks with honest statuses.",
        next_step: "Review guided setup, then run the applicable Biner doctor/check path separately.",
    },
    Template {
        id: "project-rules",
        title: "Review project rules",
        target: OMP,
        inputs: &[],
        body: "Read the entry instructions and use biner rules resolve --json for the current scope. Identify existing invariants before suggesting new policy. Keep rules independent and task/platform-scoped; optional switches never override mandatory policy.",
        expected_output: "A minimal proposed rule set with scopes, preserved invariants, and named conflicts.",
        next_step: "Review rules in the library before explicitly changing a rule or preset.",
    },
    Template {
        id: "sprint-planning",
        title: "Plan a delivery sprint",
        target: OMP,
        inputs: &[("goal", "Chosen delivery outcome", true)],
        body: "Read only the relevant product material and existing sprint state. Define a small delivery increment with ordered briefs, dependencies, exclusions and evidence. Do not manufacture design work for a nonvisual fix.",
        expected_output: "A proposed sprint goal with focused tasks and verifiable acceptance criteria.",
        next_step: "Choose the scope and create the sprint explicitly; do not start implementation from planning output.",
    },
    Template {
        id: "reference-analysis",
        title: "Analyze visual references",
        target: OMP,
        inputs: &[("surface", "Affected product or marketing surface", true)],
        body: "Inspect the actual pinned images, provenance, intended surface and adaptation notes. Compare useful patterns at the target size and state. Separate observations, adaptations and exclusions. Do not claim an image was inspected from its brand name or copy distinctive artwork.",
        expected_output: "A primary visual direction, optional alternatives, and concrete adaptation notes tied to the inspected pins.",
        next_step: "Review the selected direction and use the Figma handoff for relevant visual work.",
    },
    Template {
        id: "figma",
        title: "Figma design handoff",
        target: OMP,
        inputs: &[],
        body: "Use the live Figma brief below. Reuse the target file's editable components, variables, variants and Auto Layout. Keep originals and references separate. If tool access is unavailable, report the handoff as pending; do not invent a file, version, or approval.",
        expected_output: "An editable representative screen, demanding state, review links and evidence, or an explicit pending handoff.",
        next_step: "Request owner review before expansion or implementation.",
    },
    Template {
        id: "implementation",
        title: "Implement the current brief",
        target: OMP,
        inputs: &[],
        body: "Follow the live context below. Re-read biner next --json before acting. If implementation is authorized, implement only the current brief, run the affected checks, and record the actual command, status, evidence and outcome with Biner. Otherwise handle or explain the next authorized action. Do not approve or publish on the owner's behalf.",
        expected_output: "One focused implementation, real check evidence, and a concise recorded outcome, or the exact blocker.",
        next_step: "Stop before the next brief or a separately gated action.",
    },
    Template {
        id: "bug-fix",
        title: "Investigate a bug fix",
        target: OMP,
        inputs: &[("problem", "Observed failure and expected behavior", true)],
        body: "Treat the reported failure as fact. Locate the root cause, constrain scope and plan a deterministic regression check. If this interrupts another sprint, preserve its recorded resume point and keep this fix separate. Check biner next --json before changing code.",
        expected_output: "A focused fix brief, reproduction evidence when already available, and a regression check with an observable result.",
        next_step: "Verify the fix before explicitly resuming any paused sprint.",
    },
    Template {
        id: "qa",
        title: "Verify the current target",
        target: OMP,
        inputs: &[(
            "platform",
            "Active target for the current QA operation",
            true,
        )],
        body: "Inspect live sprint state and use only target-appropriate checks. Include relevant failure and recovery states. Distinguish pass, fail and pending, attach actual evidence to the exact build, and do not claim coverage for work not exercised.",
        expected_output: "A bounded QA result with commands, outcomes, evidence, and who needs to resolve any gap.",
        next_step: "Record actual verification results and leave failed or pending work open.",
    },
    Template {
        id: "release",
        title: "Review release readiness",
        target: OMP,
        inputs: &[("platform", "Active release target", true)],
        body: "Separate local readiness, release plan, approval, application, provider read-back, and actual availability. Inspect current QA and evidence freshness. Do not deploy, upload, submit, or publish from this prompt; follow the existing approval and digest contract.",
        expected_output: "A release readiness decision with blockers, exact target, held actions and required evidence.",
        next_step: "Ask for the separately gated action only after readiness is established, or record a hold.",
    },
];

fn builtins() -> Library {
    Library {
        schema: 1,
        prompts: BUILTINS
            .iter()
            .map(|p| Prompt {
                id: p.id.into(),
                title: p.title.into(),
                target: p.target.into(),
                body: p.body.into(),
                expected_output: p.expected_output.into(),
                next_step: p.next_step.into(),
                inputs: p
                    .inputs
                    .iter()
                    .map(|(key, description, required)| Input {
                        key: (*key).into(),
                        description: (*description).into(),
                        required: *required,
                    })
                    .collect(),
            })
            .collect(),
    }
}

pub(super) fn discovery_body(root: &Path) -> Result<Cow<'static, str>, String> {
    if let Some(raw) = optional(root, LIBRARY)?
        && let Some(prompt) = checked(&raw, LIBRARY)?
            .prompts
            .into_iter()
            .find(|p| p.id == "discovery")
    {
        return Ok(Cow::Owned(prompt.body));
    }
    Ok(Cow::Borrowed(DISCOVERY_BODY))
}

fn checked(raw: &str, source: &str) -> Result<Library, String> {
    let library: Library = serde_json::from_str(raw).map_err(|e| format!("{source}: {e}"))?;
    if library.schema != 1 || library.prompts.is_empty() {
        return Err(format!(
            "{source}: expected schema 1 and a nonempty prompts array"
        ));
    }
    let mut ids = BTreeSet::new();
    for entry in &library.prompts {
        if !valid_id(&entry.id) || !ids.insert(&entry.id) {
            return Err(format!(
                "{source}: invalid or duplicate prompt ID {}",
                entry.id
            ));
        }
        for (name, value) in [
            ("title", &entry.title),
            ("target", &entry.target),
            ("body", &entry.body),
            ("expected_output", &entry.expected_output),
            ("next_step", &entry.next_step),
        ] {
            validate_text(name, value)?;
        }
        let mut keys = BTreeSet::new();
        for input in &entry.inputs {
            if !valid_id(&input.key) || !keys.insert(&input.key) {
                return Err(format!(
                    "{}: invalid or duplicate input key {}",
                    entry.id, input.key
                ));
            }
            validate_text("input description", &input.description)?;
        }
    }
    Ok(library)
}

fn implementation_context(root: &Path, state: &Value) -> Result<(String, Value), String> {
    let resolved = rules::resolve(root, state)?;
    let mut prompt = String::from("\n## Live Biner context\n");
    writeln!(
        prompt,
        "Sprint: {}\nPhase: {}\nTask: {} — {}\nImplementation authorized: {}",
        shown(state, "sprint_id"),
        shown(state, "phase"),
        shown(state, "task_id"),
        shown(state, "task_title"),
        state["implementation_authorized"]
            .as_bool()
            .unwrap_or(false)
    )
    .unwrap();
    writeln!(prompt, "Next action: {}", shown(state, "action")).unwrap();
    if let Some(invocation) = state["invocation"].as_str() {
        writeln!(prompt, "Next safe invocation to inspect: {invocation}").unwrap();
    }
    if let Some(rules_text) = resolved["text"].as_str() {
        prompt.push('\n');
        prompt.push_str(rules_text);
    }
    Ok((prompt, resolved))
}

fn shown<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("not selected")
}

pub(crate) fn prompts(root: &Path, args: PromptsArgs) -> Result<Value, String> {
    let (library, source) = if let Some(path) = args.library.as_deref() {
        (checked(&read(root, path)?, path)?, path)
    } else if let Some(raw) = optional(root, LIBRARY)? {
        (checked(&raw, LIBRARY)?, LIBRARY)
    } else {
        (builtins(), "built-in")
    };
    if let Some(path) = args.export_library {
        if Path::new(&path).extension().and_then(|e| e.to_str()) != Some("json") {
            return Err("Prompt library export must be a workspace-relative .json file".into());
        }
        save(root, &path, &json_bytes(&library)?, false)?;
        return Ok(
            json!({"output":path,"source":source,"text":format!("Prompt library exported to {path}")}),
        );
    }
    let Some(id) = args.id else {
        let mut text = String::new();
        let entries: Vec<_> = library.prompts.iter().map(|p| {
            let _ = writeln!(text, "{} — {} ({})", p.id, p.title, p.target);
            json!({"id":p.id,"title":p.title,"target":p.target,"inputs":p.inputs,"expected_output":p.expected_output,"next_step":p.next_step})
        }).collect();
        return Ok(json!({"text":text,"source":source,"prompts":entries}));
    };
    let entry = library
        .prompts
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| format!("Unknown prompt {id}; run biner prompts to list the library"))?;
    let mut known = handoff::recorded(root)?;
    let live = matches!(id.as_str(), "implementation" | "figma")
        || entry
            .inputs
            .iter()
            .any(|input| matches!(input.key.as_str(), "platform" | "surface"));
    let context = live.then(|| next(root));
    if let Some(state) = &context {
        if let Some(platform) = state["platform"].as_str().filter(|p| *p != "Mixed") {
            known.fields.insert("platform".into(), platform.into());
        }
        if let Some(surfaces) = state["surfaces"].as_array() {
            let surfaces: Vec<_> = surfaces.iter().filter_map(Value::as_str).collect();
            if !surfaces.is_empty() {
                known.fields.insert("surface".into(), surfaces.join(", "));
            }
        }
    }
    let mut provided = BTreeMap::new();
    for pair in args.input {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| "Expected --input KEY=VALUE".to_string())?;
        if !entry.inputs.iter().any(|i| i.key == key) {
            return Err(format!("Input {key} is not declared for prompt {id}"));
        }
        validate_text(key, value)?;
        if provided.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(format!("Duplicate prompt input {key}"));
        }
    }
    known.fields.extend(provided);
    let mut missing: Vec<_> = entry
        .inputs
        .iter()
        .filter(|i| i.required && !known.fields.contains_key(&i.key))
        .map(|i| i.key.as_str())
        .collect();
    if id == "implementation"
        && context
            .as_ref()
            .is_none_or(|state| state["task_id"].as_str().is_none())
    {
        missing.push("current_task");
    }
    if !missing.is_empty() {
        return Ok(
            json!({"failed":true,"id":id,"target":entry.target,"missing_inputs":missing,"text":format!("Missing inputs for {id}: {}. Review biner prompts --json and biner next --json.", missing.join(", "))}),
        );
    }
    let mut prompt = format!(
        "# {}\n\nTarget: {}\n\nExtract known decisions first and reuse this conversation and approved material. Ask targeted questions only when needed; do not invent missing requirements or treat suggestions as approval.\n\n{}\n",
        entry.title,
        entry.target,
        entry.body.trim()
    );
    for input in &entry.inputs {
        if let Some(value) = known.fields.get(&input.key) {
            writeln!(prompt, "\n{} ({}): {value}", input.key, input.description).unwrap();
        }
    }
    if entry.target == OMP && !known.documents.is_empty() {
        prompt.push_str("\nPreviously adopted document paths (check the current content, and read only what this task needs):\n");
        for path in known.documents.keys() {
            writeln!(prompt, "- {path}").unwrap();
        }
    }
    let mut result = json!({"id":id,"title":entry.title,"target":entry.target,"source":source,"missing_inputs":[],"expected_output":entry.expected_output,"next_step":entry.next_step});
    if id == "implementation"
        && let Some(state) = &context
    {
        let (addition, resolved) = implementation_context(root, state)?;
        result["rules"] = resolved;
        result["revision"] = state["revision"].clone();
        prompt.push_str(&addition);
    }
    if id == "figma"
        && let Some(state) = &context
    {
        match design::brief(root, state) {
            Ok(brief) => prompt.push_str(&format!("\n{brief}\n")),
            Err(reason) => {
                return Ok(
                    json!({"failed":true,"id":id,"target":entry.target,"missing_inputs":["figma_brief"],"blockers":[reason],"text":format!("Figma handoff unavailable: {reason}")}),
                );
            }
        }
    }
    writeln!(
        prompt,
        "\nExpected output: {}\n\nNext step: {}",
        entry.expected_output, entry.next_step
    )
    .unwrap();
    if let Some(path) = args.output {
        write_prompt(root, &path, &prompt)?;
        result["output"] = json!(path);
    }
    Ok(with_prompt(result, prompt, args.copy))
}
