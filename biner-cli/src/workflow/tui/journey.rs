use super::{Action, App, Item, Page, Route};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stage {
    Discover,
    Decide,
    Setup,
    Plan,
    References,
    Design,
    Prototype,
    Audit,
    Build,
    Qa,
    Review,
    Release,
    Close,
    Iterate,
}

use Stage::*;

const STEPS: &[(Stage, &str, &str)] = &[
    (
        Discover,
        "Discover a problem",
        "Start with people you can reach. Explore a problem or test an existing idea with a research prompt.",
    ),
    (
        Decide,
        "Decide what to build",
        "Review the evidence. Record the owner's choice: stop, test again or build. A prompt is not approval.",
    ),
    (
        Setup,
        "Set up the project",
        "Choose Web, iOS or Mixed. Preview project initialization or adopt existing documents before writing files.",
    ),
    (
        Plan,
        "Plan a sprint",
        "Choose one goal and split it into small tasks called briefs. Review the plan, then start the sprint separately.",
    ),
    (
        References,
        "Pin references",
        "Choose real examples for each visual surface. Pin the versions you will use before moving to design.",
    ),
    (
        Design,
        "Design the direction",
        "Review the proposed direction and sample. Record what you decided before prototyping.",
    ),
    (
        Prototype,
        "Try the prototype",
        "Walk through the main interaction. Record what worked and what needs to change.",
    ),
    (
        Audit,
        "Audit the design",
        "Compare the result with the approved scope. A current, reviewed design handoff is required before development.",
    ),
    (
        Build,
        "Build & verify",
        "Start one brief, do the work, then record the check and evidence. Accept it separately. Repeat for each brief.",
    ),
    (
        Qa,
        "Test the full sprint",
        "Run the real regression checks. Record the command, exit code, evidence file and result. Only a pass reaches review.",
    ),
    (
        Review,
        "Review the evidence",
        "Review the result and any visual checks. Reopen QA if needed, close locally or move to release planning.",
    ),
    (
        Release,
        "Plan a release",
        "Review the delivery plan and obtain separate approval to publish. This map never uploads or deploys anything.",
    ),
    (
        Close,
        "Close the sprint",
        "After passing QA, record the outcome from review or release planning. Closing is not proof of publication.",
    ),
    (
        Iterate,
        "Plan the next iteration",
        "Choose a closed sprint, read its outcome and plan an improvement. The new sprint starts with fresh tasks and checks.",
    ),
];

impl App {
    pub(super) fn stage(&self) -> Stage {
        let state = &self.state;
        match state["project_state"].as_str() {
            Some("invalid") => Setup,
            Some("empty" | "legacy") => match state["decision"].as_str() {
                Some("STOP" | "TEST") => Decide,
                Some("BUILD") => Setup,
                _ if state["project_state"] == "legacy"
                    || state["task_kind"] == "setup"
                    || state["invocation"] == "biner import --existing" =>
                {
                    Setup
                }
                _ => Discover,
            },
            Some("completed") => Iterate,
            Some("planned" | "configured" | "conflict") => Plan,
            _ => match state["phase"].as_str() {
                Some("references") => References,
                Some("design") => Design,
                Some("prototype") => Prototype,
                Some("audit") => Audit,
                Some("development") => Build,
                Some("qa") => Qa,
                Some("review") => Review,
                Some("release") => Release,
                _ => Plan,
            },
        }
    }

    pub(super) fn map(&self) -> Page {
        let state = &self.state;
        let current = self.stage();
        let id = state["sprint_id"].as_str();
        let visual = state["surfaces"].as_array().is_some_and(|s| !s.is_empty());
        let mut items = Vec::with_capacity(STEPS.len());
        let mut selected = 0;
        for &(stage, title, description) in STEPS {
            let visual_step = (References..=Audit).contains(&stage);
            let badge = if stage == current {
                selected = items.len();
                match state["project_state"].as_str() {
                    Some("conflict") => "Choose",
                    Some("invalid") => "Repair",
                    _ if state["blocked"] == true => "Blocked",
                    Some("paused") => "Paused",
                    Some("planned") if id.is_some() => "Planned",
                    Some("completed") => "Next",
                    Some("active") => "Current",
                    _ => "Start here",
                }
            } else if visual_step && !visual {
                if id.is_some() {
                    "Skipped"
                } else {
                    "Visual only"
                }
            } else if stage == Release && current != Close {
                "Optional"
            } else if id.is_some() && stage >= Plan && stage < current {
                "Passed"
            } else {
                ""
            };
            let (route, destination) = match stage {
                Discover | Decide => (Route::Discovery, "Discovery"),
                Setup if state["project_state"] == "invalid" => (Route::Files, "Project files"),
                Setup => (Route::Setup, "Project setup"),
                Plan | Iterate => (Route::Sprints, "Sprints & iterations"),
                References => (Route::References(Vec::new()), "Reference Library"),
                Design | Prototype | Audit if visual => (Route::Design, "Design handoff"),
                Design | Prototype | Audit => (Route::Standards, "Visual Standards"),
                _ => match id {
                    Some(id) => (Route::Sprint(id.into()), "Sprint actions"),
                    None => (Route::Sprints, "Sprints & iterations"),
                },
            };
            let mut item = Item::new(
                title,
                format!("{description}\n\nEnter opens {destination}."),
                Action::Open(route),
            );
            item.badge = Some(badge);
            items.push(item);
        }
        let mut body = format!(
            "Current recommendation\n{}\n{}",
            self.pages[0].items[0].label, self.pages[0].items[0].detail
        );
        if let Some(decision) = state["decision"].as_str() {
            body.push_str(&format!("\nOwner decision: {decision}"));
        }
        body.push_str("\n\nOnly visual sprints need references through audit. Opening a step does not advance it.");
        let mut page = Page::new("Workflow map", body, items);
        page.selected = selected;
        page
    }
}
