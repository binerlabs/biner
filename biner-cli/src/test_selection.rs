use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TestKind {
    #[default]
    All,
    Unit,
    Ui,
}

#[derive(PartialEq, Eq)]
pub(crate) struct TestSelection {
    pub plan: Option<String>,
    pub targets: BTreeMap<String, TestKind>,
}

impl TestSelection {
    /// Xcode test plans can specify configuration-specific filters and external
    /// runtime inputs. Affected mode only narrows a direct scheme Test action.
    pub(crate) fn can_select_affected_targets(&self) -> bool {
        self.plan.is_none()
    }

    /// A missing integration toggle cannot override positive native evidence.
    pub(crate) fn native_gates(
        root: &Path,
        selection: &BuildSelection,
        mut plist: impl FnMut(&Path) -> Option<Value>,
    ) -> Result<(bool, bool), &'static str> {
        let native = pbx(root, &selection.app_project, &mut plist)
            .ok_or(INVALID_TARGET)?
            .into_iter()
            .find(|t| t.name == selection.app_target)
            .ok_or(INVALID_TARGET)?;
        let mut invalid = false;
        let spec = document(root, "project.yml", yaml::<Gen>, &mut invalid);
        if invalid {
            return Err(INVALID_TARGET);
        }
        let generated = gen_target(spec, root, Some(&selection.app_target))
            .0
            .map_err(|_| INVALID_TARGET)?;
        let mut purchase = false;
        let mut cloudkit = false;
        for target in std::iter::once(native).chain(generated) {
            purchase |= target
                .packages
                .iter()
                .any(|name| package_matches(name, &["RevenueCat", "purchases-ios"]));
            cloudkit |= target
                .entitlements
                .services
                .iter()
                .any(|service| service == "CloudKit")
                || !target.entitlements.containers.is_empty();
        }
        Ok((purchase, cloudkit))
    }
}

#[derive(Deserialize)]
struct Scheme {
    #[serde(rename = "TestAction")]
    test: Option<TestAction>,
}

#[derive(Deserialize)]
struct TestAction {
    #[serde(rename = "@buildConfiguration")]
    config: String,
    #[serde(rename = "Testables")]
    testables: Option<Testables>,
    #[serde(rename = "TestPlans")]
    plans: Option<TestPlans>,
}

#[derive(Deserialize)]
struct Testables {
    #[serde(rename = "TestableReference", default)]
    entries: Vec<Testable>,
}

#[derive(Deserialize)]
struct Testable {
    #[serde(rename = "@skipped")]
    skipped: Option<String>,
    #[serde(rename = "BuildableReference")]
    target: Reference,
}

#[derive(Deserialize)]
struct TestPlans {
    #[serde(rename = "TestPlanReference", default)]
    plans: Vec<Plan>,
}

#[derive(Deserialize)]
struct Plan {
    #[serde(rename = "@reference")]
    reference: String,
    #[serde(rename = "@default")]
    default: Option<String>,
}

#[derive(Deserialize)]
struct PlanFile {
    version: u32,
    #[serde(rename = "testTargets")]
    targets: Vec<PlanTarget>,
}

#[derive(Deserialize)]
struct PlanTarget {
    enabled: Option<bool>,
    target: Reference,
}

#[derive(Deserialize)]
struct Reference {
    #[serde(rename = "@ReferencedContainer", alias = "containerPath")]
    container: String,
    #[serde(rename = "@BlueprintIdentifier", alias = "identifier")]
    id: String,
    #[serde(rename = "@BlueprintName", alias = "name")]
    name: String,
}

const INVALID_TEST: &str = "Could not verify the shared scheme's Debug Test action, default test plan, or enabled test targets.";

pub(crate) fn resolve_tests(
    root: &Path,
    selection: &BuildSelection,
    mut plist: impl FnMut(&Path) -> Option<Value>,
) -> Result<TestSelection, &'static str> {
    let scheme: Scheme = quick_xml::de::from_str(&xml(&selection.scheme_file).ok_or(INVALID_TEST)?)
        .map_err(|_| INVALID_TEST)?;
    let action = scheme.test.ok_or("The shared scheme has no Test action.")?;
    if action.config != "Debug" {
        return Err("The shared scheme Test action must use Debug for simulator QA.");
    }
    let (plan, entries) = if let Some(plans) = action.plans.filter(|p| !p.plans.is_empty()) {
        let mut defaults = plans
            .plans
            .iter()
            .filter(|p| p.default.as_deref() == Some("YES"));
        let plan = defaults
            .next()
            .or_else(|| (plans.plans.len() == 1).then(|| &plans.plans[0]))
            .ok_or(INVALID_TEST)?;
        if defaults.next().is_some() {
            return Err(INVALID_TEST);
        }
        let tail = plan
            .reference
            .strip_prefix("container:")
            .filter(|s| !s.contains(['$', '~', '\\']) && !s.chars().any(char::is_control))
            .ok_or(INVALID_TEST)?;
        let tail = Path::new(tail);
        if tail.is_absolute() || tail.extension().is_none_or(|ext| ext != "xctestplan") {
            return Err(INVALID_TEST);
        }
        let path = within(
            root,
            &selection
                .scheme_owner
                .parent()
                .ok_or(INVALID_TEST)?
                .join(tail),
        )
        .map_err(|_| INVALID_TEST)?;
        let plan: PlanFile = serde_json::from_str(&read(&path).map_err(|_| INVALID_TEST)?)
            .map_err(|_| INVALID_TEST)?;
        if plan.version != 1 {
            return Err("Unsupported Xcode test plan format version.");
        }
        (
            Some(
                path.file_stem()
                    .and_then(|n| n.to_str())
                    .filter(|s| display_name(s))
                    .ok_or(INVALID_TEST)?
                    .to_owned(),
            ),
            plan.targets
                .into_iter()
                .filter(|t| t.enabled != Some(false))
                .map(|t| t.target)
                .collect::<Vec<_>>(),
        )
    } else {
        (
            None,
            action
                .testables
                .into_iter()
                .flat_map(|t| t.entries)
                .filter(|t| t.skipped.as_deref() != Some("YES"))
                .map(|t| t.target)
                .collect(),
        )
    };
    let projects = selection
        .project_members
        .iter()
        .map(|p| {
            Ok((
                p.as_path(),
                BuildProject::load(root, p, &mut plist).ok_or(INVALID_TEST)?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, &str>>()?;
    let mut targets = BTreeMap::new();
    for entry in entries {
        let project =
            referenced_project(root, &selection.scheme_owner, &entry.container, &projects)
                .ok_or(INVALID_TEST)?;
        let target = projects[project].target(&entry.id).ok_or(INVALID_TEST)?;
        let kind = match target["productType"].as_str() {
            Some("com.apple.product-type.bundle.unit-test") => TestKind::Unit,
            Some("com.apple.product-type.bundle.ui-testing") => TestKind::Ui,
            _ => return Err(INVALID_TEST),
        };
        if target["isa"] != "PBXNativeTarget"
            || target["name"] != entry.name.as_str()
            || !display_name(&entry.name)
            || entry.name.contains(['/', ':', '@'])
            || targets.insert(entry.name, kind).is_some()
        {
            return Err(INVALID_TEST);
        }
    }
    Ok(TestSelection { plan, targets })
}
