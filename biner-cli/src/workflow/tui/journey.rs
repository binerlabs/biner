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

    pub(super) fn learn(&self) -> Page {
        let lead = &self.pages[0].items[0];
        let Some(Action::Open(route)) = &lead.action else {
            unreachable!("Home recommends a page, never a command");
        };
        let tip = match route {
            Route::Discovery => {
                "Choose No idea yet if you know who to talk to, or Existing idea if you already have a solution in mind."
            }
            Route::Setup => {
                "For a new project, preview initialization. If you already have project documents, preview adoption instead."
            }
            Route::Sprints if self.state["project_state"] == "configured" => {
                "Press A to plan your first sprint. Saving the plan does not start it."
            }
            Route::Sprints if self.state["project_state"] == "completed" => {
                "Open a completed sprint, read its outcome and press N to plan a follow-up."
            }
            Route::Sprints => {
                "Check the sprint ID and status before choosing one. Opening it does not start or resume work."
            }
            Route::Sprint(_) => {
                "Press Tab in the sprint to read the goal, current phase and any missing evidence before acting."
            }
            Route::Files => {
                "Check the folder and inspect the files. Press Ctrl+R after fixing a problem to refresh the recommendation."
            }
            Route::Prompts => {
                "Choose a research prompt to test the idea. The decision to build is still separate."
            }
            _ => "Press Tab to read the details before choosing an action.",
        };
        let mut topics = vec![
            Item::new(
                "What should I do now?",
                format!(
                    "Enter: {}\n{}\n\n{tip}\n\nBiner tracks your project from an idea to tested work. It reads this folder to suggest your next step. Use the arrow keys to explore other questions.",
                    lead.label, lead.detail
                ),
                Action::Open(route.clone()),
            ),
            Item::new(
                "How do I test an idea?",
                "Enter: Discovery\n\nChoose Known problem. In the first field, describe who you can reach, for example: five shop owners I know.\n\nPress Tab and describe the problem: importing the same order twice. Press Enter to preview a research prompt.\n\nPress C to copy it, then paste it into OMP. You still need to talk to those people.",
                Action::Open(Route::Discovery),
            ),
        ];
        if matches!(
            self.state["project_state"].as_str(),
            Some("empty" | "legacy")
        ) && !matches!(self.state["decision"].as_str(), Some("STOP" | "TEST"))
        {
            topics.push(Item::new(
                "How do I set up this folder?",
                "Enter: Project setup\n\nNew project: choose Preview project initialization. Use Space to choose a platform, Tab to name the project and Enter to see the file plan.\n\nExisting documents: choose Preview adoption of existing documents. Check the target and conflicts. Only apply a plan you want to keep.",
                Action::Open(Route::Setup),
            ));
        }
        topics.extend([
            Item::new(
                "How do I plan a sprint?",
                "Enter: Sprints & iterations\n\nA sprint is one goal split into tasks. Resolve any blockers first. If setup is needed, return with I after the project is ready.\n\nWhen Plan a new sprint is available, press A. Try Goal: Prevent duplicate orders. Press Tab. First task: Reject an order ID that already exists.\n\nEnter reviews the plan. Esc cancels. Saving a plan does not start it.",
                Action::Open(Route::Sprints),
            ),
            Item::new(
                "What do I give OMP?",
                "Enter: OMP context\n\nA brief describes one task. OMP is the coding agent that can work on it. Check the reading order and whether implementation is authorized.\n\nFor an authorized brief, preview the implementation prompt. Press C on the result and paste it into OMP. Copying does not start the agent.",
                Action::Open(Route::Omp),
            ),
            Item::new(
                "How do I finish the work?",
                "Enter: Workflow map\n\nFind Build & verify. In development, open the current brief and start it before working. Run the check outside Biner. For example, import the same order twice and check that only one was saved.\n\nRecord the real command, exit code, evidence file and outcome. Accept passing work separately. After all tasks, run QA for the whole sprint and review the result. Closing does not publish.",
                Action::Open(Route::Map),
            ),
        ]);
        Page::new("Learn · Choose a question", "", topics)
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
