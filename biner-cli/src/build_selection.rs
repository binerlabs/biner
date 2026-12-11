use super::*;
use crate::simulator::udid;
use quick_xml::events::{BytesStart, Event};

const INVALID_SCOPE: &str = "Run biner build from an iOS project or pass --project <PATH>.";
const GENERATED_MISSING: &str = "The generated Xcode project is missing. Run the project's XcodeGen generation workflow and retry.";
const INVALID_BUNDLE: &str =
    "Select a readable, in-project Xcode project or workspace without conflicting declarations.";
const INVALID_SCHEME: &str = "Select exactly one valid shared scheme for the intended Debug app.";
const INVALID_TARGET: &str =
    "Verify that the shared scheme builds exactly one declared app for running.";
const INVALID_DEBUG: &str = "Verify the app's Debug iOS Simulator platform and minimum deployment target in its canonical build declarations.";

#[derive(Clone, Copy)]
pub(crate) enum BundleKind {
    Project,
    Workspace,
}

pub(crate) struct BuildSelection {
    pub bundle: PathBuf,
    pub kind: BundleKind,
    pub scheme: String,
    pub app_target: String,
    pub app_project: PathBuf,
    pub primary_udid: String,
    pub private_destination: bool,
    pub minimum: Vec<u32>,
}

pub(crate) fn build_scope(
    explicit: Option<&Path>,
    cwd: &Path,
    home: &Path,
) -> Result<(PathBuf, Option<PathBuf>), &'static str> {
    let Scope::Project {
        root,
        explicit_bundle,
    } = scope(explicit, cwd, Some(home))
    else {
        return Err(INVALID_SCOPE);
    };
    if fs::read_dir(&root).is_err() {
        return Err(INVALID_SCOPE);
    }
    if let Some(original) = explicit {
        let canonical_kind = explicit_bundle.as_deref().and_then(bundle_type);
        if bundle_type(original) != canonical_kind {
            return Err(INVALID_SCOPE);
        }
        if canonical_kind.is_some() {
            let mut base = original.parent().ok_or(INVALID_SCOPE)?;
            if canonical_kind == Some("xcworkspace") && bundle_type(base) == Some("xcodeproj") {
                base = base.parent().ok_or(INVALID_SCOPE)?;
            }
            if base.as_os_str().is_empty() {
                base = Path::new(".");
            }
            if !base.canonicalize().is_ok_and(|base| base == root) {
                return Err(INVALID_SCOPE);
            }
        }
    }
    Ok((root, explicit_bundle))
}

pub(crate) fn resolve_build(
    root: &Path,
    explicit: Option<&Path>,
    home: &Path,
    mut plist: impl FnMut(&Path) -> Option<Value>,
) -> Result<BuildSelection, &'static str> {
    let (settings, context, mut spec, invalid) = documents(root, Some(home));
    let (Pins { studio, app }, toggles) = settings?;
    if invalid {
        return Err("Fix invalid PROJECT_CONTEXT.yaml or project.yml declarations.");
    }
    let primary_udid = studio
        .primary_simulator_udid
        .filter(|pin| udid(pin))
        .ok_or(if studio.migrated {
            "Declare a literal primary simulator UDID in studio biner.local.toml."
        } else {
            "Declare a literal primary simulator UDID in canonical studio metadata."
        })?;
    let gen_name = spec.name.take().and_then(nonempty);
    let generated = gen_name
        .as_ref()
        .map(|name| {
            let path = bundle(root, None, None, Some(name.clone()), Policy::Build)
                .map_err(bundle_message)?;
            match path.join("project.pbxproj").symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Err(GENERATED_MISSING),
                Err(_) => Err(INVALID_BUNDLE),
                Ok(_)
                    if !within(root, &path.join("project.pbxproj")).is_ok_and(|p| p.is_file()) =>
                {
                    Err(INVALID_BUNDLE)
                }
                Ok(_) => Ok(path),
            }
        })
        .transpose()?;
    let pin = app.xcode_project_or_workspace.and_then(nonempty);
    let selected = match &generated {
        Some(path) if explicit.is_none() && pin.is_none() => path.clone(),
        _ => bundle(root, explicit, pin, None, Policy::Build).map_err(bundle_message)?,
    };
    let (kind, members) = match bundle_type(&selected) {
        Some("xcodeproj") => (BundleKind::Project, vec![selected.clone()]),
        Some("xcworkspace") => (
            BundleKind::Workspace,
            workspace(root, &selected, Policy::Build).ok_or(INVALID_BUNDLE)?,
        ),
        _ => return Err(INVALID_BUNDLE),
    };
    if generated.as_ref().is_some_and(|p| !members.contains(p)) {
        return Err(INVALID_BUNDLE);
    }
    let scheme_pin = app.scheme.and_then(nonempty);
    if scheme_pin
        .as_ref()
        .is_some_and(|pin| !spec.schemes.is_empty() && !spec.schemes.contains_key(pin))
    {
        return Err(INVALID_SCHEME);
    }
    let required = scheme_pin.as_deref().or_else(|| {
        (spec.schemes.len() == 1).then(|| spec.schemes.first_key_value().unwrap().0.as_str())
    });
    if required.is_some_and(|name| !display_name(name)) {
        return Err(INVALID_SCHEME);
    }
    let bases = std::iter::once(selected.as_path()).chain(
        members
            .iter()
            .map(PathBuf::as_path)
            .filter(|p| *p != selected),
    );
    let mut schemes =
        scheme_files(root, bases, required, Policy::Build).map_err(|_| INVALID_SCHEME)?;
    if schemes.len() != 1 {
        return Err(INVALID_SCHEME);
    }
    let scheme = schemes.pop().unwrap();
    let projects = members
        .iter()
        .map(|p| {
            let project = BuildProject::load(root, p, &mut plist).ok_or(INVALID_BUNDLE)?;
            Ok((p.as_path(), project))
        })
        .collect::<Result<BTreeMap<_, _>, &str>>()?;
    let (project, id) = running_app(root, &scheme, &projects).ok_or(INVALID_TARGET)?;
    if generated.as_deref().is_some_and(|p| p != project) {
        return Err(INVALID_BUNDLE);
    }
    let pbx = &projects[project];
    let target = pbx.target(&id).ok_or(INVALID_TARGET)?;
    let app_target = target["name"].as_str().ok_or(INVALID_TARGET)?;
    if app
        .app_target
        .and_then(nonempty)
        .is_some_and(|p| p != app_target)
    {
        return Err(INVALID_TARGET);
    }
    let settings = pbx.debug_settings(target).ok_or(INVALID_DEBUG)?;
    let gen_has_targets = !spec.targets.is_empty();
    spec.targets.retain(|name, _| name == app_target);
    let project_settings = spec
        .settings
        .take()
        .map(serde_yaml_ng::from_value::<GenSettings>)
        .transpose()
        .map_err(|_| INVALID_DEBUG)?
        .unwrap_or_default()
        .debug()?;
    let gen_settings = spec
        .targets
        .get_mut(app_target)
        .map(|t| std::mem::take(&mut t.settings).debug())
        .transpose()?
        .unwrap_or_default()
        .over(project_settings);
    if studio.migrated
        && (!manifest::locale_matches(
            app.primary_locale.as_deref(),
            spec.options.development_language.as_deref(),
        ) || !manifest::locale_matches(
            app.primary_locale.as_deref(),
            pbx.root().and_then(|v| v["developmentRegion"].as_str()),
        ))
    {
        return Err("Reconcile the declared primary locale with the Xcode development region.");
    }
    let (gen_app, gen_min) = gen_target(spec, root, Some(app_target));
    let gen_app = gen_app.map_err(|_| INVALID_TARGET)?;
    if gen_has_targets
        && gen_app
            .as_ref()
            .is_none_or(|t| t.platform.as_deref().is_none_or(|p| !ios_platform(p)))
    {
        return Err(INVALID_TARGET);
    }
    if studio.migrated {
        let teams = [
            settings.development_team.as_deref(),
            gen_settings.development_team.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !expression(s))
        .chain(
            app.apple_team_override
                .as_deref()
                .or(studio.apple_development_team.as_deref()),
        );
        if reconcile(teams).is_err() {
            return Err(
                "Reconcile the declared Apple development team with the Debug build settings.",
            );
        }

        let [_, rc, sentry, posthog, cf, _, _] = toggles.values();
        if [rc, sentry, posthog].contains(&Some(false)) {
            let native = pbx_targets(project, &pbx.data)
                .ok_or(INVALID_TARGET)?
                .into_iter()
                .find(|t| t.name == app_target);
            let packages = gen_app
                .iter()
                .chain(native.iter())
                .flat_map(|t| &t.packages);
            for (toggle, names) in [
                (rc, &["RevenueCat", "purchases-ios"][..]),
                (sentry, &["Sentry", "sentry-cocoa"][..]),
                (posthog, &["PostHog", "posthog-ios"][..]),
            ] {
                if toggle == Some(false) && packages.clone().any(|p| package_matches(p, names)) {
                    return Err(
                        "An integration disabled in biner.toml conflicts with native package evidence.",
                    );
                }
            }
        }
        if cf == Some(false) && cloudflare_config_present(root, context.website.as_ref()) {
            return Err(
                "Cloudflare disabled in biner.toml conflicts with attached website configuration.",
            );
        }

        let generated_entitlements = gen_app.as_ref().map(|t| &t.entitlements);
        let native_entitlements = settings
            .code_sign_entitlements
            .as_deref()
            .filter(|path| !expression(path))
            .and_then(|path| declared(root, path).ok())
            .and_then(|path| plist(&path))
            .and_then(|value| serde_json::from_value::<Entitlements>(value).ok());
        for entitlements in generated_entitlements
            .into_iter()
            .chain(native_entitlements.as_ref())
        {
            manifest::reject_disabled(
                &toggles,
                Service::CloudKit,
                entitlements.services.iter().any(|s| s == "CloudKit")
                    || !entitlements.containers.is_empty(),
            )?;
            if let Some(pin) = app.cloudkit_container_id.as_deref()
                && !entitlements.containers.is_empty()
                && !entitlements.containers.iter().any(|s| s == pin)
            {
                return Err("Reconcile the declared CloudKit container with the app entitlements.");
            }
        }
    }
    let minimum = deployment(
        [
            app.deployment_target,
            context.minimum_ios,
            gen_min,
            gen_app.and_then(|t| t.deployment),
        ],
        [&settings, &gen_settings],
    )
    .ok_or(INVALID_DEBUG)?;
    if !simulator_platform(app.supported_platforms.as_ref(), [&settings, &gen_settings]) {
        return Err(INVALID_DEBUG);
    }
    let mut ids = [app.bundle_id, context.bundle_id]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    ids.extend(
        [settings, gen_settings]
            .into_iter()
            .filter_map(|s| s.product_bundle_identifier.filter(|id| !expression(id))),
    );
    if ids.iter().any(|id| !bundle_id(id)) || reconcile(ids).is_err() {
        return Err("Reconcile the declared app bundle identifier with the Debug build settings.");
    }
    let app_project = project.to_owned();
    let scheme = scheme.name;
    Ok(BuildSelection {
        bundle: selected,
        kind,
        scheme,
        app_target: app_target.to_owned(),
        app_project,
        primary_udid,
        private_destination: studio.migrated,
        minimum,
    })
}

fn bundle_message(error: BundleError) -> &'static str {
    match error {
        BundleError::MissingGenerated => GENERATED_MISSING,
        BundleError::Missing => "No Xcode project or workspace was found in the project root.",
        BundleError::Ambiguous => {
            "Multiple Xcode bundles were found. Select one with --project or the canonical app pin."
        }
        BundleError::Invalid | BundleError::Unreadable => INVALID_BUNDLE,
    }
}

struct BuildProject {
    data: Value,
}

impl BuildProject {
    fn load(
        root: &Path,
        path: &Path,
        plist: &mut impl FnMut(&Path) -> Option<Value>,
    ) -> Option<Self> {
        let project = Self {
            data: pbx_payload(root, path, plist)?,
        };
        let pbx = project.root()?;
        project.configs(pbx)?;
        for id in pbx["targets"].as_array()? {
            let target = project.object(id)?;
            if !matches!(
                target["isa"].as_str()?,
                "PBXNativeTarget" | "PBXAggregateTarget" | "PBXLegacyTarget"
            ) {
                return None;
            }
            target["name"].as_str()?;
        }
        Some(project)
    }

    fn object(&self, key: &Value) -> Option<&Value> {
        self.data.get("objects")?.as_object()?.get(key.as_str()?)
    }

    fn root(&self) -> Option<&Value> {
        self.object(&self.data["rootObject"])
            .filter(|v| v["isa"] == "PBXProject")
    }

    fn target(&self, id: &str) -> Option<&Value> {
        let member = self.root()?["targets"]
            .as_array()?
            .iter()
            .find(|v| v.as_str() == Some(id))?;
        self.object(member)
    }

    fn configs(&self, item: &Value) -> Option<&[Value]> {
        let list = self.object(&item["buildConfigurationList"])?;
        (list["isa"] == "XCConfigurationList")
            .then_some(list["buildConfigurations"].as_array()?.as_slice())
    }

    fn debug(&self, item: &Value) -> Option<Option<Settings>> {
        let mut debug = None;
        for id in self.configs(item)? {
            let config = self.object(id)?;
            if config["name"] == "Debug" {
                if debug.is_some()
                    || config["isa"] != "XCBuildConfiguration"
                    || !config["buildSettings"].is_object()
                {
                    return None;
                }
                debug = Some(Settings::deserialize(&config["buildSettings"]).ok()?);
            }
        }
        Some(debug)
    }

    fn debug_settings(&self, target: &Value) -> Option<Settings> {
        Some(
            self.debug(target)??
                .over(self.debug(self.root()?)?.unwrap_or_default()),
        )
    }
}

fn attr(element: &BytesStart<'_>, key: &[u8]) -> Option<String> {
    Some(
        element
            .try_get_attribute(key)
            .ok()??
            .unescape_value()
            .ok()?
            .into_owned(),
    )
}

fn running_app<'a>(
    root: &Path,
    scheme: &SchemeFile<'_>,
    projects: &BTreeMap<&'a Path, BuildProject>,
) -> Option<(&'a Path, String)> {
    let mut ancestors = Vec::new();
    let mut seen_reference = false;
    let mut app = None;
    xml_events(&xml(&scheme.path)?, b"Scheme", |event| {
        match event {
            Event::Start(e) | Event::Empty(e) => {
                for attr in e.attributes() {
                    attr.ok()?.unescape_value().ok()?;
                }
                let name = e.name();
                let name = name.as_ref();
                let active = match ancestors.as_slice() {
                    [] => name == b"Scheme",
                    [true] => name == b"BuildAction",
                    [true, true] => name == b"BuildActionEntries",
                    [true, true, true] => {
                        seen_reference = false;
                        name == b"BuildActionEntry"
                            && attr(e, b"buildForRunning").as_deref() == Some("YES")
                    }
                    [true, true, true, true] if name == b"BuildableReference" => {
                        seen_reference = true;
                        let container = attr(e, b"ReferencedContainer")?;
                        let project = referenced_project(root, scheme.owner, &container, projects)?;
                        let id = attr(e, b"BlueprintIdentifier")?;
                        let target = projects[project].target(&id)?;
                        if target["name"].as_str()? != attr(e, b"BlueprintName")? {
                            return None;
                        }
                        if target["isa"] == "PBXNativeTarget"
                            && target["productType"] == "com.apple.product-type.application"
                        {
                            let candidate = (project, id);
                            if app.as_ref().is_some_and(|app| *app != candidate) {
                                return None;
                            }
                            app = Some(candidate);
                        }
                        false
                    }
                    _ => false,
                };
                if matches!(event, Event::Start(_)) {
                    ancestors.push(active);
                } else if active && ancestors.len() == 3 {
                    return None;
                }
            }
            Event::End(_) => {
                if ancestors.len() == 4 && ancestors.last() == Some(&true) && !seen_reference {
                    return None;
                }
                ancestors.pop()?;
            }
            _ => (),
        }
        Some(())
    })?;
    app
}

fn referenced_project<'a>(
    root: &Path,
    owner: &Path,
    container: &str,
    projects: &BTreeMap<&'a Path, BuildProject>,
) -> Option<&'a Path> {
    let tail = container.strip_prefix("container:")?;
    if tail.contains(['$', '~', '\\']) || tail.chars().any(char::is_control) {
        return None;
    }
    let tail = Path::new(tail);
    if tail.is_absolute() || bundle_type(tail) != Some("xcodeproj") {
        return None;
    }
    let parent = owner.parent()?;
    let member = |base: &Path| {
        let path = within(root, &base.join(tail)).ok()?;
        projects.get_key_value(path.as_path()).map(|(key, _)| *key)
    };
    let direct = member(parent);
    let embedded = (bundle_type(parent) == Some("xcodeproj")
        && owner.file_name()? == "project.xcworkspace")
        .then(|| member(parent.parent()?).filter(|p| *p == parent))
        .flatten();
    reconcile(direct.into_iter().chain(embedded)).ok().flatten()
}

impl GenSettings {
    fn debug(self) -> Result<Settings, &'static str> {
        if self.base.is_none() && self.configs.is_none() && self.groups.is_none() {
            return Ok(self.direct);
        }
        let mut debug = self
            .configs
            .into_iter()
            .flat_map(BTreeMap::into_iter)
            .filter(|(name, _)| name.eq_ignore_ascii_case("Debug"));
        let settings = debug.next().map(|(_, s)| s).unwrap_or_default();
        if debug.next().is_some() {
            return Err(INVALID_DEBUG);
        }
        Ok(settings.over(self.base.unwrap_or_default()))
    }
}

impl Settings {
    fn over(self, base: Self) -> Self {
        Self {
            product_bundle_identifier: self
                .product_bundle_identifier
                .or(base.product_bundle_identifier),
            development_team: self.development_team.or(base.development_team),
            iphoneos_deployment_target: self
                .iphoneos_deployment_target
                .or(base.iphoneos_deployment_target),
            supported_platforms: self.supported_platforms.or(base.supported_platforms),
            code_sign_entitlements: self.code_sign_entitlements.or(base.code_sign_entitlements),
            sdkroot: self.sdkroot.or(base.sdkroot),
        }
    }
}

fn expression(value: &str) -> bool {
    value.contains(['$', '#'])
}

fn deployment<const N: usize>(
    pins: [Option<Scalar>; N],
    settings: [&Settings; 2],
) -> Option<Vec<u32>> {
    let declared = pins.into_iter().flatten().map(Scalar::text);
    let values = declared.chain(
        settings
            .into_iter()
            .filter_map(|s| scalar_text(s.iphoneos_deployment_target.as_ref())),
    );
    let mut minimums = values.map(|s| version(&s));
    let first = minimums.next()??;
    minimums
        .all(|minimum| minimum.as_ref() == Some(&first))
        .then_some(first)
}

fn simulator_platform(pin: Option<&Words>, settings: [&Settings; 2]) -> bool {
    let sdk = settings
        .into_iter()
        .filter_map(|s| s.sdkroot.as_deref())
        .filter(|s| !expression(s) && *s != "iOS");
    let Ok(sdk) = reconcile(sdk) else {
        return false;
    };
    if sdk.is_some_and(|s| !ios_platform(s)) {
        return false;
    }
    let mut sets = Vec::new();
    for words in pin.into_iter().chain(
        settings
            .into_iter()
            .filter_map(|s| s.supported_platforms.as_ref()),
    ) {
        let unresolved = match words {
            Words::Text(s) => expression(s),
            Words::List(words) => words.iter().any(|s| expression(s)),
        };
        if unresolved {
            continue;
        }
        let Some(set) = valid_platforms(Some(words)) else {
            return false;
        };
        if set.len() != 1 || !set.contains("iOS") {
            sets.push(set);
        }
    }
    match reconcile(sets) {
        Ok(Some(set)) => set.contains("iphonesimulator"),
        Ok(None) => sdk == Some("iphonesimulator"),
        Err(()) => false,
    }
}
