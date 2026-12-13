use super::*;
use crate::{
    archive::{Identity, Platform},
    build::BuildHost,
    operation::{Failed, Outcome},
    plan::Spec,
};

pub(crate) struct AutomationProject {
    pub root: PathBuf,
    pub explicit_bundle: Option<PathBuf>,
    pub app: App,
    pub studio: Studio,
    pub site: Option<PathBuf>,
    pub site_expected: bool,
    pub spec: Spec,
    pub integrations: [Integration; 7],
    pub findings: Vec<Finding>,
}
impl AutomationProject {
    pub fn enabled(&self, s: Service) -> bool {
        self.integrations[s as usize].selection == Selection::Enabled
    }
    pub fn disabled(&self, s: Service) -> bool {
        self.integrations[s as usize].selection == Selection::Disabled
    }
    pub fn team(&self) -> Option<&str> {
        self.app
            .apple_team_override
            .as_deref()
            .or(self.studio.apple_development_team.as_deref())
    }
    pub fn asc_id(&self) -> Option<String> {
        scalar_text(self.app.asc_app_id.as_ref())
    }
    pub fn identity(&self) -> Outcome<Identity> {
        let missing = || {
            Failed::blocked(
                "release_identity_missing",
                "Declare app.bundle_id and release.version and build_number in the app and automation manifests.",
            )
        };
        Ok(Identity {
            bundle_id: self.app.bundle_id.clone().ok_or_else(missing)?,
            version: self.spec.release.version.clone().ok_or_else(missing)?,
            build_number: self.spec.release.build_number.clone().ok_or_else(missing)?,
            platform: Platform::Ios,
        })
    }
}

pub(super) fn select_site(
    root: &Path,
    website: Option<&Website>,
) -> (Result<(PathBuf, Package), State>, bool) {
    let mut unsafe_path = false;
    let found = if let Some(path) = website.and_then(|w| w.path.as_ref()) {
        declared(root, path)
            .map_err(|e| {
                unsafe_path = e.kind() != io::ErrorKind::NotFound;
                State::Fail
            })
            .and_then(|site| {
                package(root, &site)
                    .filter(astro)
                    .map(|p| (site, p))
                    .ok_or(State::Fail)
            })
    } else {
        let mut candidates = ["website", "web"].into_iter().filter_map(|directory| {
            let site = declared(root, directory).ok()?;
            let p = package(root, &site).filter(astro)?;
            Some((site, p))
        });
        match (candidates.next(), candidates.next()) {
            (Some(a), None) => Ok(a),
            (Some(_), Some(_)) => Err(State::Unknown),
            _ if website.is_some() => Err(State::Fail),
            _ => Err(State::Skipped),
        }
    };
    (found, unsafe_path)
}
fn invalid(msg: impl Into<String>) -> Failed {
    Failed::new("invalid_project", msg)
}
pub(crate) fn studio_for(root: &Path, home: &Path) -> Option<PathBuf> {
    manifest::studio_root(root, Some(home)).map(Path::to_owned)
}
pub(crate) fn check_project_input(explicit: Option<&Path>, host: &BuildHost) -> Outcome {
    if let Some(path) = explicit {
        let path: PathBuf = host.cwd.join(path).components().collect();
        if path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            return Err(invalid(
                "Select the project directory or Xcode bundle directly, not a symbolic link.",
            ));
        }
    }
    Ok(())
}

pub(crate) fn automation_studio(root: &Path, home: &Path) -> Outcome<PathBuf> {
    let base = root.canonicalize()?;
    for name in [BINER_TOML, "biner.local.toml"] {
        crate::operation::owned_path(&base, &base.join(name), false).map_err(|_| {
            invalid("Select a studio with owned, unlinked studio and machine manifests.")
        })?;
    }
    manifest::studio_config(&base, home).map_err(invalid)?;
    Ok(base)
}
pub(crate) fn studio_policy(root: &Path, home: &Path) -> Outcome<Studio> {
    let base = studio_for(root, home).ok_or_else(|| {
        Failed::blocked(
            "studio_missing",
            "Select a directory under a versioned Biner studio.",
        )
    })?;
    manifest::studio_config(&base, home).map_err(invalid)
}
fn spec(root: &Path) -> Outcome<Spec> {
    let path = root.join("biner.automation.toml");
    match read(&path) {
        Ok(text) => {
            crate::operation::owned_path(root, &path, false)?;
            Spec::parse(&text)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Spec::default()),
        Err(_) => Err(invalid(
            "Use a bounded regular biner.automation.toml, not a symlink.",
        )),
    }
}
pub(crate) fn automation(explicit: Option<&Path>, host: &BuildHost) -> Outcome<AutomationProject> {
    let (root, explicit_bundle) = build_scope(explicit, &host.cwd, &host.home).map_err(invalid)?;
    let docs = documents(&root, Some(&host.home), false);
    let app = docs
        .0
        .as_ref()
        .map_err(|e| invalid(e.clone()))?
        .0
        .app
        .clone();
    if let Some(detail) = &docs.3 {
        return Err(invalid(invalid_documents(detail)));
    }
    let site = select_site(&root, docs.1.website.as_ref())
        .0
        .ok()
        .map(|(path, _)| path);
    let checked = inspect_documents(
        &root,
        explicit_bundle.as_deref(),
        docs,
        |file| host.plist(file),
        None::<fn(&Path) -> Option<String>>,
    );
    if !checked.auth_config_valid {
        return Err(invalid(
            "Resolve conflicting project identity, target, integration or site declarations.",
        ));
    }
    Ok(AutomationProject {
        spec: spec(&root)?,
        root,
        explicit_bundle,
        app,
        studio: checked.studio,
        site,
        site_expected: checked.website,
        integrations: checked.integrations,
        findings: checked.findings,
    })
}

// A studio has no app. An invalid declaration has no role. Keep the typed
// identity even if separate automation files later fail validation.
pub(crate) fn app_manifest_role(root: &Path) -> Option<Option<App>> {
    let text = read(&root.join(BINER_TOML)).ok()?;
    let table: toml::Table = toml::from_str(&text).ok()?;
    match (
        table.get("schema_version")?.as_integer()?,
        table.get("scope")?.as_str()?,
    ) {
        (1, "app") => manifest::typed_app(table).map(Some),
        (1, "studio") => Some(None),
        _ => None,
    }
}

pub(crate) fn validate_scaffold(
    root: &Path,
    home: &Path,
    app_text: &str,
    context: &str,
    rules: &[&str],
    generator: &str,
    enabled: &[Service],
) -> Outcome {
    let conflict =
        || invalid("Reconcile the v1 app, workflow, generator and selected integrations.");
    let table = toml::from_str(app_text).map_err(|_| conflict())?;
    let (pins, toggles) =
        manifest::validate_proposal(root, Some(home), table, rules).map_err(invalid)?;
    let context: Context = yaml(context).ok_or_else(conflict)?;
    manifest::evidence(&pins, &toggles, &context).map_err(invalid)?;
    let mut spec: Gen = yaml(generator).ok_or_else(conflict)?;
    let app = &pins.app;
    let min = spec
        .options
        .deployment_target
        .get("iOS")
        .and_then(|v| scalar_text(Some(v)));
    if !pins.studio.migrated
        || app.name != spec.name
        || app.xcode_project_or_workspace.is_some()
        || [&app.scheme, &app.app_target]
            .into_iter()
            .flatten()
            .any(|s| Some(s) != spec.name.as_ref())
        || [&context.minimum_ios, &app.deployment_target]
            .into_iter()
            .flatten()
            .any(|v| {
                scalar_text(Some(v)).as_deref().and_then(version)
                    != min.as_deref().and_then(version)
            })
        || Service::ALL
            .into_iter()
            .any(|s| (toggles.values()[s as usize] == Some(true)) != enabled.contains(&s))
    {
        return Err(conflict());
    }
    // Config-specific entitlements are proposed files, not existing evidence.
    // Their generated contents and paths are bound by scaffold's tree receipt.
    for target in spec.targets.values_mut() {
        if let Some(configs) = &mut target.settings.configs {
            for settings in configs.values_mut() {
                settings.code_sign_entitlements = None;
            }
        }
    }
    // Resolve the proposed declarations together, including integration evidence,
    // before committing provenance or creating a directory. No provider or Xcode I/O.
    let checked = inspect_documents(
        root,
        None,
        (Ok((pins, toggles)), context, spec, None),
        |_| None,
        None::<fn(&Path) -> Option<String>>,
    );
    if !checked.auth_config_valid
        || Service::ALL.into_iter().any(|service| {
            (checked.service(service).selection == Selection::Enabled) != enabled.contains(&service)
        })
    {
        return Err(conflict());
    }
    Ok(())
}

#[derive(serde::Serialize)]
pub(crate) struct InitialApp {
    pub name: String,
    pub slug: String,
    pub bundle_id: String,
}
pub(crate) fn initial_app(
    root: &Path,
    host: &BuildHost,
    args: &crate::init::IdentityArgs,
) -> Outcome<(InitialApp, Option<String>)> {
    let conflict = || {
        invalid(
            "Reconcile the app name, slug, bundle ID and unambiguous iOS target before initialization.",
        )
    };
    let existing = present(&root.join(BINER_TOML));
    let mut bad = None;
    let context: Context = yaml_document(root, "PROJECT_CONTEXT.yaml", &mut bad);
    let generator: Gen = yaml_document(root, "project.yml", &mut bad);
    if let Some(detail) = bad {
        return Err(invalid(format!("{} {detail}.", conflict().message)));
    }
    spec(root)?;
    let (pins, toggles) = if existing {
        manifest::load(root, Some(&host.home), false).map_err(invalid)?
    } else {
        (
            Pins {
                studio: studio_policy(root, &host.home)?,
                app: App::default(),
            },
            Toggles::default(),
        )
    };
    let app = &pins.app;
    if existing {
        for (field, requested, stored) in [
            ("name", &args.name, &app.name),
            ("slug", &args.slug, &app.slug),
            ("bundle_id", &args.bundle_id, &app.bundle_id),
        ] {
            if requested.is_some() && requested != stored {
                return Err(Failed::blocked(
                    "manifest_reconciliation",
                    format!(
                        "Reconcile app.{field} in the existing manifest; init never overwrites it."
                    ),
                ));
            }
        }
        for service in &args.integration {
            if toggles.values()[*service as usize] != Some(true) {
                return Err(Failed::blocked(
                    "manifest_reconciliation",
                    format!(
                        "Reconcile integrations.{} in the existing manifest.",
                        service.slug()
                    ),
                ));
            }
        }
    }
    let choose = |values: [Option<&String>; 4]| {
        reconcile(values.into_iter().flatten())
            .map_err(|_| conflict())
            .map(|v| v.cloned())
    };
    let name = choose([
        args.name.as_ref(),
        app.name.as_ref(),
        context.project.as_ref(),
        generator.name.as_ref(),
    ])?
    .ok_or_else(|| Failed::blocked("name_missing", "Supply --name for the app."))?;
    let slug = choose([
        args.slug.as_ref(),
        app.slug.as_ref(),
        context.slug.as_ref(),
        None,
    ])?
    .ok_or_else(|| Failed::blocked("slug_missing", "Supply --slug for the app."))?;
    if !slug.split('-').all(|p| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    }) {
        return Err(invalid(
            "Use lowercase ASCII words or digits separated by single hyphens for --slug.",
        ));
    }
    let mut identifiers = vec![
        args.bundle_id.clone(),
        app.bundle_id.clone(),
        context.bundle_id.clone(),
    ];
    let gen_name = generator.name.clone();
    let (target, _) = gen_target(generator, root, app.app_target.as_deref());
    let target = target.map_err(|_| conflict())?;
    let mut targets = Vec::new();
    if root.is_dir()
        && (app.xcode_project_or_workspace.is_some()
            || fs::read_dir(root)?.any(|e| e.is_ok_and(|e| bundle_type(&e.path()).is_some())))
    {
        let path = bundle(
            root,
            None,
            app.xcode_project_or_workspace.clone(),
            gen_name,
            Policy::Build,
        )
        .map_err(|_| conflict())?;
        let projects = if bundle_type(&path) == Some("xcworkspace") {
            workspace(root, &path, Policy::Build).ok_or_else(conflict)?
        } else {
            vec![path]
        };
        for project in projects {
            let candidates = pbx(root, &project, &mut |f| host.plist(f)).ok_or_else(conflict)?;
            if let Some(t) = pick(
                candidates,
                app.app_target
                    .as_deref()
                    .or_else(|| target.as_ref().map(|t| t.name.as_str())),
            )
            .map_err(|_| conflict())?
            {
                targets.push(t)
            }
        }
        if targets.len() != 1 {
            return Err(conflict());
        }
    }
    for t in targets.iter().chain(target.iter()) {
        identifiers.extend(
            t.settings
                .iter()
                .map(|s| literal_settings(s.product_bundle_identifier.clone())),
        );
        if t.settings
            .iter()
            .filter_map(|s| literal_settings(s.development_team.clone()))
            .any(|team| {
                app.apple_team_override
                    .as_ref()
                    .or(pins.studio.apple_development_team.as_ref())
                    .is_some_and(|expected| expected != &team)
            })
        {
            return Err(conflict());
        }
    }
    let bundle_id = reconcile(identifiers.into_iter().flatten())
        .map_err(|_| conflict())?
        .or_else(|| {
            pins.studio
                .bundle_id_prefix
                .as_ref()
                .map(|prefix| format!("{prefix}.{slug}"))
        })
        .ok_or_else(|| {
            Failed::blocked(
                "bundle_missing",
                "Supply --bundle-id or set the studio bundle_id_prefix.",
            )
        })?;
    if !super::bundle_id(&bundle_id) || name.trim().is_empty() || name.chars().any(char::is_control)
    {
        return Err(conflict());
    }
    let identity = InitialApp {
        name,
        slug,
        bundle_id,
    };
    if existing {
        manifest::evidence(&pins, &toggles, &context).map_err(invalid)?;
        return Ok((identity, None));
    }
    let integrations = args
        .integration
        .iter()
        .map(|s| (s.slug().to_owned(), toml::Value::Boolean(true)))
        .collect::<toml::Table>();
    let mut table = toml::toml! {schema_version=1
    scope="app"};
    table.insert(
        "app".into(),
        toml::Value::try_from(&identity).map_err(|_| conflict())?,
    );
    table.insert("integrations".into(), integrations.into());
    let text = toml::to_string(&table).map_err(|_| conflict())?;
    let (pins, toggles) =
        manifest::validate_table(root, Some(&host.home), table).map_err(invalid)?;
    manifest::evidence(&pins, &toggles, &context).map_err(invalid)?;
    Ok((identity, Some(text)))
}
