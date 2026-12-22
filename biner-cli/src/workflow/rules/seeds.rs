use super::library::{Metadata, Platform, Rule, SETTINGS, Switches, Task};

struct Seed {
    id: &'static str,
    name: &'static str,
    category: &'static str,
    tasks: &'static [Task],
    platform: Platform,
    mandatory: bool,
    body: &'static str,
}

pub(crate) fn seed() -> Vec<(String, Vec<u8>, bool)> {
    let mut files = Vec::with_capacity(RULES.len() + 1);
    files.push((
        SETTINGS.into(),
        Switches::default()
            .encode()
            .expect("seed settings are valid"),
        false,
    ));
    files.extend(RULES.iter().map(|seed| {
        let metadata = Metadata {
            id: seed.id.into(),
            name: seed.name.into(),
            category: seed.category.into(),
            task_kinds: seed.tasks.to_vec(),
            platform: seed.platform,
            capabilities: Vec::new(),
            mandatory: seed.mandatory,
        };
        let rule = Rule::create(&metadata, seed.body).expect("built-in rule is valid");
        (rule.path, rule.source.into_bytes(), false)
    }));
    files
}

const RULES: &[Seed] = &[
    Seed {
        id: "language",
        name: "Working language",
        category: "general",
        tasks: &[Task::All],
        platform: Platform::All,
        mandatory: false,
        body: "# Working language\n\nUse English for code, identifiers, tests, documentation, commit messages and downstream prompts. Use the owner's requested language when discussing decisions with them. Preserve established product copy and literal values.\n",
    },
    Seed {
        id: "one-task",
        name: "One authorized task per session",
        category: "general",
        tasks: &[Task::All],
        platform: Platform::All,
        mandatory: true,
        body: "# One authorized task per session\n\nRead the live Biner action and active brief before working. Stay within that brief and stop before the next one, even when work appears related. Record actual verification and evidence before marking work verified. Never treat a draft, copied prompt or model claim as acceptance or permission to release. Follow project entry instructions even when optional rules are disabled.\n",
    },
    Seed {
        id: "ardia-fallback",
        name: "Ardia and safe browser fallback",
        category: "general",
        tasks: &[
            Task::Discovery,
            Task::FigmaDesign,
            Task::FigmaAudit,
            Task::Qa,
        ],
        platform: Platform::All,
        mandatory: false,
        body: "# Ardia and safe browser fallback\n\nPrefer Ardia when an authorized task uses the owner's active tab or signed-in browser. If unavailable, use public read-only sources or an isolated local test browser for tasks that do not need that session. Report a signed-in step as manual when the right session is not reachable. Do not copy credentials or navigate a borrowed tab outside the request.\n",
    },
    Seed {
        id: "figma-components",
        name: "Figma components",
        category: "design",
        tasks: &[Task::FigmaDesign, Task::FigmaAudit],
        platform: Platform::All,
        mandatory: false,
        body: "# Figma components\n\nUse the existing design system and component variants before drawing replacements. Name reusable tokens and components, connect the defined interaction states, and record the reviewed version and relevant node links. Audit missing states and local overrides before requesting approval.\n",
    },
    Seed {
        id: "pinned-references",
        name: "Pinned visual references",
        category: "design",
        tasks: &[Task::FigmaDesign, Task::FigmaAudit, Task::Ui, Task::Qa],
        platform: Platform::All,
        mandatory: false,
        body: "# Pinned visual references\n\nConsult the primary pin and alternatives only for the active surface. Use references to describe layout, hierarchy, interaction and adaptation decisions, not as production assets. Record provenance and keep reference originals unchanged.\n",
    },
    Seed {
        id: "original-artwork",
        name: "Original artwork",
        category: "design",
        tasks: &[Task::FigmaDesign, Task::Ui, Task::Export],
        platform: Platform::All,
        mandatory: false,
        body: "# Original artwork\n\nUse original or appropriately licensed production assets. Do not trace, copy or imply ownership of reference artwork. Preserve source and license attribution and keep reference originals separate from deliverable assets.\n",
    },
    Seed {
        id: "avoid-over-engineering",
        name: "Avoid over-engineering",
        category: "development",
        tasks: &[
            Task::Planning,
            Task::Ui,
            Task::Logic,
            Task::Export,
            Task::BugFix,
        ],
        platform: Platform::All,
        mandatory: false,
        body: "# Avoid over-engineering\n\nSolve the current brief with the smallest maintainable change. Reuse existing conventions and remove obsolete code when replacing it. Avoid speculative abstractions, unrelated refactors, and duplicate sources of truth.\n",
    },
    Seed {
        id: "reusable-components",
        name: "Reusable application components",
        category: "development",
        tasks: &[Task::Ui],
        platform: Platform::All,
        mandatory: false,
        body: "# Reusable application components\n\nReuse approved components, variants and tokens. Match actual state behavior, accessibility and responsive boundaries before extracting abstractions. Add a new variant only when an existing component cannot express the approved design.\n",
    },
    Seed {
        id: "export-fidelity",
        name: "Export fidelity",
        category: "development",
        tasks: &[Task::Export],
        platform: Platform::All,
        mandatory: false,
        body: "# Export fidelity\n\nKeep the approved source unchanged. Verify the exported format, dimensions, content, and appearance with the intended reader or viewer. Preserve required metadata and licensing; do not publish or replace an existing deliverable without permission.\n",
    },
    Seed {
        id: "regression-testing",
        name: "Regression testing",
        category: "testing",
        tasks: &[Task::Logic, Task::BugFix, Task::Qa],
        platform: Platform::All,
        mandatory: false,
        body: "# Regression testing\n\nExercise the observable failure or behavior in a focused, deterministic check. Prefer relevant call sites to a broad suite where the focused result is sufficient. Record the command, exit result, evidence location and any cases that were not run.\n",
    },
    Seed {
        id: "playwright",
        name: "Playwright browser QA",
        category: "testing",
        tasks: &[Task::Qa],
        platform: Platform::Web,
        mandatory: false,
        body: "# Playwright browser QA\n\nUse the configured Web test runner to exercise the affected route, user transitions and responsive states. Run Playwright only against an authorized local or isolated environment. Capture actual evidence and report missing tooling rather than assuming a pass.\n",
    },
    Seed {
        id: "ios-simulator",
        name: "iOS simulator QA",
        category: "testing",
        tasks: &[Task::Qa],
        platform: Platform::Ios,
        mandatory: false,
        body: "# iOS simulator QA\n\nUse the project's configured iOS simulator, reusing the approved booted device when available. Verify relevant screens and state transitions with the native build and simulator workflow. Record the simulator and build, capture evidence, and do not switch to a real device or account-backed purchase without separate approval.\n",
    },
    Seed {
        id: "visual-comparison",
        name: "Visual comparison",
        category: "testing",
        tasks: &[Task::FigmaAudit, Task::Ui, Task::Export, Task::Qa],
        platform: Platform::All,
        mandatory: false,
        body: "# Visual comparison\n\nCompare the actual output with the approved reference at equivalent viewport, state, locale and appearance. Check hierarchy, spacing, typography and meaningful loading, empty and error states. Record discrepancies and provide evidence rather than claiming a visual match from source alone.\n",
    },
    Seed {
        id: "release-review",
        name: "Release review",
        category: "release",
        tasks: &[Task::Release],
        platform: Platform::All,
        mandatory: false,
        body: "# Release review\n\nReview the actual release artifact, compatibility, current evidence, version, unresolved risks and recovery plan. Treat upload, submission, publication and deployment as separate operations requiring explicit approval. Record a hold or a no-publication outcome when that is the owner's decision.\n",
    },
    Seed {
        id: "commit-conventions",
        name: "Commit conventions",
        category: "git",
        tasks: &[
            Task::Ui,
            Task::Logic,
            Task::Export,
            Task::BugFix,
            Task::Release,
        ],
        platform: Platform::All,
        mandatory: false,
        body: "# Commit conventions\n\nCommit only when instructed, following repository conventions. Stage only the authorized change, preserve unrelated work, and use an English subject describing the outcome. Never include secrets, private sources or temporary evidence. Do not push, tag or publish without separate authorization.\n",
    },
];
