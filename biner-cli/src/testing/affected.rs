use super::*;

#[derive(Serialize)]
pub(super) struct Decision {
    scope: &'static str,
    rationale: &'static str,
    selected_targets: Vec<String>,
    excluded_targets: Vec<String>,
    baseline_saved: bool,
    release_qa: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Baseline {
    schema_version: u8,
    toolchain: String,
    shared: String,
    test_sources: BTreeMap<String, String>,
}

impl Baseline {
    fn selection<'a>(
        &self,
        old: &Self,
        requested: &BTreeSet<&'a str>,
    ) -> Result<BTreeSet<&'a str>, &'static str> {
        if self.schema_version != old.schema_version || self.toolchain != old.toolchain {
            return Err("baseline_scope_changed");
        }
        if self.shared != old.shared || !self.test_sources.keys().eq(old.test_sources.keys()) {
            return Err("shared_or_unmapped_inputs_changed");
        }
        let changed: BTreeSet<_> = requested
            .iter()
            .copied()
            .filter(|name| self.test_sources.get(*name) != old.test_sources.get(*name))
            .collect();
        if changed.is_empty() {
            Err("no_affected_target_in_requested_suite")
        } else if changed.len() == requested.len() {
            Err("all_requested_targets_affected")
        } else {
            Ok(changed)
        }
    }
}

pub(crate) fn run(
    rt: &Runtime<'_>,
    cache: &build::Cache,
    plan: &TestSelection,
    kind: TestKind,
    project: Option<&Path>,
    report: &mut Report<ResultFields>,
) -> Outcome {
    let phase = crate::profile::phase("test_affected_selection");
    report.stage = "affected_selection";
    let requested = selected_targets(plan, kind, &[])?;
    let role = match rt.role {
        Role::Primary => "primary",
        Role::Peer => "peer",
    };
    let kind_key = match kind {
        TestKind::All => "all",
        TestKind::Unit => "unit",
        TestKind::Ui => "ui",
    };
    let receipt = cache
        .slot
        .join(format!("affected-v1-{role}-{kind_key}.json"));
    let (proof, selection) = if plan.can_select_affected_targets() {
        match inputs::Guard::start(rt) {
            Ok((guard, graph)) => {
                let (shared, test_sources) =
                    guard.snapshot.partition(|path| graph.test_owner(path));
                let current = Baseline {
                    schema_version: 1,
                    toolchain: guard.toolchain.clone(),
                    shared,
                    test_sources,
                };
                let selection = operation::read_receipt::<Baseline>(&receipt)
                    .map_err(|_| "full_baseline_missing")
                    .and_then(|old| current.selection(&old, &requested));
                (Some((guard, current)), selection)
            }
            Err(error) if super::run::interrupted(&error) => return Err(error),
            Err(error) => (None, Err(error.code)),
        }
    } else {
        (None, Err("test_plan_mapping_ambiguous"))
    };
    let narrow = selection.is_ok();
    crate::profile::cache(narrow);
    let (scope, rationale, selected, excluded) = match &selection {
        Ok(targets) => (
            "affected_targets",
            "only_exclusive_test_swift_sources_changed",
            targets,
            requested
                .difference(targets)
                .map(|name| (*name).to_owned())
                .collect(),
        ),
        Err(reason) => ("full_requested_suite", *reason, &requested, Vec::new()),
    };
    let decision = Decision {
        scope,
        rationale,
        selected_targets: selected.iter().map(|target| (*target).to_owned()).collect(),
        excluded_targets: excluded,
        baseline_saved: false,
        release_qa: false,
    };
    if !decision.excluded_targets.is_empty() {
        report.text.push(format!(
            "Excluded targets: {}",
            decision.excluded_targets.join(", ")
        ));
    }
    report.text.push(format!(
        "Test selection: {scope} ({rationale}); targets: {}",
        decision.selected_targets.join(", ")
    ));
    report.result.affected = Some(decision);
    drop(phase);

    if let Some((guard, _)) = &proof {
        scope_current(rt, project, plan)?;
        guard.check(rt)?;
    }
    let selection = match selection {
        Ok(targets) => Selection::Affected { kind, targets },
        Err(_) => Selection::Standard {
            kind,
            only: &[],
            env: &[],
            record: false,
            attachments: false,
        },
    };
    execute(rt, cache, plan, selection, report)?;
    if let Some((guard, baseline)) = proof {
        let verified = scope_current(rt, project, plan).and_then(|_| guard.check(rt));
        if narrow {
            // A filtered result is not current if the scope can no longer be proved.
            verified?;
        } else if verified.is_ok() && operation::save_receipt(&receipt, &baseline).is_ok() {
            report.result.affected.as_mut().unwrap().baseline_saved = true;
        }
    }
    Ok(())
}

fn scope_current(rt: &Runtime<'_>, project: Option<&Path>, prior: &TestSelection) -> Outcome {
    let selected = super::run::current_selection(rt, project)?;
    match config::resolve_tests(&rt.root, &selected, |path| rt.host.plist(path)) {
        Ok(plan) if plan == *prior => Ok(()),
        _ => Err(inputs::changed()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline(shared: &str, first: &str, second: &str) -> Baseline {
        Baseline {
            schema_version: 1,
            toolchain: "sdk".into(),
            shared: shared.into(),
            test_sources: [
                ("UnitA".into(), first.into()),
                ("UnitB".into(), second.into()),
            ]
            .into(),
        }
    }

    #[test]
    fn only_exclusive_changed_targets_are_selected_from_a_current_full_baseline() {
        let before = baseline("app", "testA", "testB");
        let requested = ["UnitA", "UnitB"].into();
        assert_eq!(
            baseline("app", "changed", "testB").selection(&before, &requested),
            Ok(["UnitA"].into())
        );
        assert_eq!(
            baseline("app", "changed", "changed").selection(&before, &requested),
            Err("all_requested_targets_affected")
        );
        assert_eq!(
            baseline("app", "testA", "changed").selection(&before, &["UnitA"].into()),
            Err("no_affected_target_in_requested_suite")
        );
    }

    #[test]
    fn shared_unmapped_or_toolchain_changes_select_the_full_requested_suite() {
        let before = baseline("app", "testA", "testB");
        let requested = ["UnitA", "UnitB"].into();
        assert_eq!(
            baseline("updated app", "changed", "testB").selection(&before, &requested),
            Err("shared_or_unmapped_inputs_changed")
        );
        let mut mutated = baseline("app", "changed", "testB");
        mutated.test_sources.remove("UnitB");
        assert_eq!(
            mutated.selection(&before, &requested),
            Err("shared_or_unmapped_inputs_changed")
        );
        mutated.toolchain = "other sdk".into();
        assert_eq!(
            mutated.selection(&before, &requested),
            Err("baseline_scope_changed")
        );
    }
}
