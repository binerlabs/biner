//! Read-only projection of a completed setup plan. No provider reads or approvals.
use super::{Observation, ResultFields, Selection};
use crate::providers::Deferred;
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};

// Declaration order is priority. A provider can have both a prerequisite and
// changes, or a later check alongside either; never flatten these to one state.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    ReconcileWrite,
    ResolvePrerequisites,
    ReviewChanges,
    ReplanChanges,
    Discover,
    RefreshHistory,
    Deferred,
    Observed,
}

#[derive(Serialize)]
struct Group {
    action: Action,
    services: Vec<&'static str>,
}

type Arguments = Vec<String>;

#[derive(Serialize)]
struct Resume {
    only_blocked: Arguments,
    refresh: Arguments,
}

#[derive(Serialize)]
struct Integration {
    service: &'static str,
    status: &'static str,
    freshness: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_category: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prerequisite: Option<String>,
    changes: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deferred: Vec<Deferred>,
    later_checks: &'static [&'static str],
    #[serde(skip_serializing_if = "Option::is_none")]
    recheck: Option<Arguments>,
}

#[derive(Serialize)]
pub(super) struct Summary {
    mode: &'static str,
    // Keep the exact selector separate, both for compact output and so paths
    // are passed as one argument, never interpolated into shell commands.
    project: Option<(&'static str, &'static str, &'static str, String)>,
    action_groups: Vec<Group>,
    integrations: Vec<Integration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<Arguments>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume: Option<Resume>,
}

impl Summary {
    pub(super) fn new(
        result: &ResultFields,
        project: &Path,
        auth: bool,
        selection: &Selection<'_>,
    ) -> Self {
        let mode = match (auth, result.resumed_from.is_some()) {
            (false, false) => "local",
            (false, true) => "history",
            (true, false) => "authenticated",
            (true, true) => "authenticated_resume",
        };
        let jobs = selection.jobs.to_string();
        let plan = |suffix: &[&str]| -> Arguments {
            ["--plan", "--auth", "--readiness", "--json", "--jobs", &jobs]
                .into_iter()
                .chain(suffix.iter().copied())
                .map(str::to_owned)
                .collect()
        };
        let scoped = |service: &str| plan(&["--service", service]);
        let resume = result
            .run_id
            .as_ref()
            .or(result.resumed_from.as_ref())
            .map(|id| Resume {
                only_blocked: plan(&["--resume", id, "--only-blocked"]),
                refresh: plan(&["--resume", id, "--refresh"]),
            });
        let write_history = selection.previous.is_some_and(|p| p.write_plan.is_some());
        let mut groups = BTreeMap::<Action, Vec<&'static str>>::new();
        let mut integrations = Vec::with_capacity(result.services.len());
        for row in &result.services {
            let mut add = |action| groups.entry(action).or_default().push(row.stage);
            let changed = !row.actions.is_empty();
            // Discovery with changes sets reason only for additional blockers.
            // PENDING reasons describe a later gate, never a prerequisite.
            let blocked =
                matches!(row.status, "BLOCKED" | "FAIL") && (!changed || row.reason.is_some());
            let reconcile = row.failure_category == Some("unverified_write");
            let replan = changed && result.approval_digest.is_none();
            if blocked {
                add(if reconcile {
                    Action::ReconcileWrite
                } else {
                    Action::ResolvePrerequisites
                });
            }
            if changed {
                add(if replan {
                    Action::ReplanChanges
                } else {
                    Action::ReviewChanges
                });
            }
            if row.status == "NOT_TESTED" {
                add(if matches!(row.freshness, "historical" | "stale") {
                    Action::RefreshHistory
                } else {
                    Action::Discover
                });
            }
            if !row.deferred.is_empty() {
                add(Action::Deferred);
            }
            if row.status == "PASS" && row.freshness == "fresh" {
                add(Action::Observed);
            }
            integrations.push(Integration {
                service: row.stage,
                status: row.status,
                freshness: row.freshness,
                failure_category: row.failure_category,
                blocker: if blocked { row.reason.clone() } else { None },
                prerequisite: prerequisite(row, blocked),
                changes: row.actions.len(),
                deferred: row.deferred.clone(),
                later_checks: row.later_checks,
                // A prior writer needs exact intent reconciliation first. Do not
                // steer an unresolved write into a separate approval plan.
                recheck: (!reconcile
                    && (replan
                        || (!write_history
                            && (blocked || matches!(row.status, "NOT_TESTED" | "PENDING")))))
                .then(|| scoped(row.stage)),
            });
        }
        let next =
            if !auth && result.resumed_from.is_none() && groups.contains_key(&Action::Discover) {
                Some(selection.filter.map_or_else(|| plan(&[]), scoped))
            } else {
                None
            };
        Self {
            mode,
            project: project
                .to_str()
                .map(|path| ("biner", "setup", "--project", path.to_owned())),
            action_groups: groups
                .into_iter()
                .map(|(action, services)| Group { action, services })
                .collect(),
            integrations,
            next,
            resume,
        }
    }
}

fn prerequisite(row: &Observation, blocked: bool) -> Option<String> {
    // For mixed rows next_action concerns the approval, not the prerequisite.
    if !blocked || !row.actions.is_empty() || row.next_action == row.reason {
        None
    } else {
        row.next_action.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Service,
        operation::Failed,
        providers::{Change, Discovery},
        setup::{Args, Saved},
    };
    use clap::Parser;
    use serde_json::{Value, json};

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        setup: Args,
    }

    fn project(result: &ResultFields, auth: bool, filter: Option<&str>) -> Value {
        serde_json::to_value(Summary::new(
            result,
            Path::new("/projects/A 'quoted' app/App.xcodeproj"),
            auth,
            &Selection {
                filter,
                jobs: 1,
                previous: None,
                only_blocked: false,
                refresh: false,
                checkpoint: true,
                readiness: true,
            },
        ))
        .unwrap()
    }

    fn parse(summary: &Value, args: &Value) -> Args {
        let argv = summary["project"]
            .as_array()
            .unwrap()
            .iter()
            .skip(1)
            .chain(args.as_array().unwrap())
            .map(|v| v.as_str().unwrap());
        let args = Cli::try_parse_from(argv).unwrap().setup;
        assert_eq!(
            args.common.project.as_deref(),
            Some(Path::new("/projects/A 'quoted' app/App.xcodeproj"))
        );
        assert!(args.remote.auth && args.remote.apply.plan && args.readiness);
        assert_eq!(args.jobs, 1);
        args
    }

    #[test]
    fn scoped_local_discovery_is_not_a_pass_or_write() {
        let result = ResultFields {
            services: vec![Observation::new(Service::Asc, false)],
            ..Default::default()
        };
        let summary = project(&result, false, Some("asc"));
        assert_eq!(
            summary["action_groups"],
            json!([{"action":"discover","services":["asc"]}])
        );
        assert_eq!(
            parse(&summary, &summary["next"]).service.as_deref(),
            Some("asc")
        );
        assert!(summary["resume"].is_null());
        assert!(Cli::try_parse_from(["setup", "--readiness", "--json", "--execute"]).is_err());
        assert!(Cli::try_parse_from(["setup", "--readiness"]).is_err());
        let empty = project(&ResultFields::default(), false, None);
        assert_eq!(empty["action_groups"], json!([]));
        assert!(empty["next"].is_null());
    }

    fn change() -> Change {
        Change {
            kind: "enable_icloud".into(),
            target: "private-target".into(),
            before: Value::Null,
            after: json!({"registration":"private-registration"}),
        }
    }

    #[test]
    fn mixed_changes_never_mask_current_or_later_requirements() {
        let mut apple = Observation::new(Service::Asc, false);
        apple.discover(Discovery::default());
        let mut cloud = Observation::new(Service::CloudKit, false);
        cloud.discover(Discovery {
            changes: vec![change()],
            blockers: vec!["Check profile association.".into()],
            deferred: vec![Deferred {
                check: "cloudkit_container_access",
                reason: "cloudkit_credentials_missing",
                consuming_step: "09",
            }],
            evidence: json!({"registration":"private-registration"}),
        });
        let mut partial = Observation::new(Service::PostHog, false);
        let mut failure = Failed::blocked("posthog_project_denied", "Verify scoped access.");
        failure.partial_evidence = Some(Box::new(json!({"organization":"private-organization"})));
        partial.fail(&mut failure);
        let mut site = Observation::new(Service::Cloudflare, false);
        site.discover(Discovery {
            deferred: vec![Deferred {
                check: "cloudflare_website",
                reason: "website_not_started",
                consuming_step: "10",
            }],
            ..Default::default()
        });
        let result = ResultFields {
            services: vec![apple, cloud, partial, site],
            approval_digest: Some("private-digest".into()),
            ..Default::default()
        };
        let summary = project(&result, true, None);
        assert_eq!(
            summary["action_groups"],
            json!([
                {"action":"resolve_prerequisites","services":["cloudkit","posthog"]},
                {"action":"review_changes","services":["cloudkit"]},
                {"action":"deferred","services":["cloudkit","cloudflare"]},
                {"action":"observed","services":["asc"]}
            ])
        );
        let rows = &summary["integrations"];
        assert_eq!(rows[1]["blocker"], "Check profile association.");
        assert_eq!(rows[1]["deferred"][0]["consuming_step"], "09");
        assert_eq!(rows[2]["prerequisite"], "Verify scoped access.");
        assert_eq!(rows[2]["freshness"], "fresh_partial");
        assert_eq!(
            parse(&summary, &rows[2]["recheck"]).service.as_deref(),
            Some("posthog")
        );
        assert!(rows[3]["blocker"].is_null());
        assert!(!summary.to_string().contains("private-"));
        assert_eq!(
            result.services[2].evidence["organization"],
            "private-organization"
        );
    }

    #[test]
    fn history_is_not_fresh_and_uncertain_writes_only_offer_exact_resume() {
        let mut old = Observation::new(Service::Asc, false);
        old.discover(Discovery::default());
        let mut past = Observation::new(Service::Asc, false);
        past.historical(&Saved::new(&old, Some("fp")), false);
        let mut cloud = Observation::new(Service::CloudKit, false);
        cloud.discover(Discovery {
            changes: vec![change()],
            ..Default::default()
        });
        let mut pending = Observation::new(Service::Sentry, false);
        pending.fail(&mut crate::plan::unresolved());
        let result = ResultFields {
            services: vec![past, cloud, pending],
            run_id: Some("run-abcdefghijklmnopqrst".into()),
            resumed_from: Some("run-tsrqponmlkjihgfedcba".into()),
            ..Default::default()
        };
        let summary = project(&result, true, None);
        assert_eq!(
            summary["action_groups"],
            json!([
                {"action":"reconcile_write","services":["sentry"]},
                {"action":"replan_changes","services":["cloudkit"]},
                {"action":"refresh_history","services":["asc"]}
            ])
        );
        assert_eq!(summary["integrations"][0]["status"], "NOT_TESTED");
        assert!(summary["integrations"][2]["recheck"].is_null());
        let focused = parse(&summary, &summary["resume"]["only_blocked"]);
        assert!(focused.only_blocked && !focused.refresh);
        assert_eq!(focused.resume, result.run_id);
        let refresh = parse(&summary, &summary["resume"]["refresh"]);
        assert!(refresh.refresh && !refresh.only_blocked);
        assert_eq!(refresh.resume, result.run_id);
    }
}
