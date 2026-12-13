use super::*;
use crate::{
    build::BuildHost,
    operation::{self, Common, Failed, Outcome, Report},
    plan,
};
use serde::Serialize;
use serde_json::json;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Action,
}
#[derive(clap::Subcommand)]
enum Action {
    /// Check the selected app or studio declarations without initializing them.
    Validate(Common),
    /// Show only public identity, policy and binding presence, never credentials.
    Show(Common),
    /// Preview the v1 header for a legacy integration-only app. Never writes.
    Migrate {
        #[command(flatten)]
        common: Common,
        #[arg(long, required = true)]
        plan: bool,
    },
}
#[derive(Default, Serialize)]
struct ResultFields {
    scopes: BTreeMap<&'static str, Value>,
    missing: Vec<&'static str>,
    warnings: Vec<String>,
    changes: Vec<Value>,
    blockers: Vec<&'static str>,
}
const INVALID: &str = "Check schema_version, scope, supported keys, ownership and conflicting declarations. No files were changed.";
fn invalid() -> Failed {
    Failed::new("config_invalid", INVALID)
}
/// Appends a non-secret cause: a file location or the conflicting field path.
fn invalid_because(cause: &str) -> Failed {
    Failed::new("config_invalid", format!("{INVALID} Cause: {cause}"))
}
fn toml_invalid(file: &str, text: &str, error: &toml::de::Error) -> Failed {
    invalid_because(&format!("{}.", toml_location(file, text, error)))
}
impl ResultFields {
    fn required(&mut self, key: &'static str) -> Failed {
        self.missing.push(key);
        Failed::blocked("config_missing", format!("Supply {key} before continuing."))
    }
    fn policy(&mut self, studio: &Studio) {
        self.scopes.insert("studio",json!({
            "schema_version":1,"simulator_only":true,"pinned_pair_only":true,"routine_max_booted_simulators":1,
            "rules_override":studio.rules_file.is_some(),"workflow_override":studio.workflow_file.is_some(),
            "team_present":studio.apple_development_team.is_some(), "bundle_prefix_present":studio.bundle_id_prefix.is_some(),
            "release_tag_prefix_present":studio.preferred_release_tag_prefix.is_some(),"posthog_host_present":studio.posthog_host.is_some()
        }));
        self.scopes.insert("machine",json!({
            "schema_version":1,"primary_simulator_present":studio.primary_simulator_udid.is_some(),
            "peer_simulator_present":studio.icloud_peer_simulator_udid.is_some(),
            "shared_env_declared":studio.shared_env_file.is_some(),"asc_key_declared":studio.asc_private_key_path.is_some(),
            "iap_key_declared":studio.apple_iap_key_path.is_some()
        }));
    }
    fn require_studio(&mut self, base: &Path) -> Outcome {
        for key in ["biner.toml", "biner.local.toml"] {
            match operation::owned_path(base, &base.join(key), false) {
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(self.required(key)),
                Err(_) => return Err(invalid()),
            }
        }
        Ok(())
    }
    fn inspect(&mut self, common: &Common, host: &BuildHost, migrate: bool) -> Outcome {
        check_project_input(common.project.as_deref(), host)?;
        let selected = common.project.as_ref().unwrap_or(&host.cwd);
        let dir = selected
            .canonicalize()
            .map_err(|_| self.required("project directory"))?;
        if !dir.is_dir() {
            return Err(invalid());
        }
        match manifest::file_role(&dir) {
            manifest::FileRole::Studio => {
                self.require_studio(&dir)?;
                self.policy(
                    &manifest::studio_config(&dir, &host.home).map_err(|e| invalid_because(&e))?,
                );
                return Ok(());
            }
            manifest::FileRole::Local => return Err(invalid()),
            _ => (),
        }
        let (root, _) = build_scope(common.project.as_deref(), &host.cwd, &host.home)
            .map_err(|_| self.required("app biner.toml"))?;
        let path = root.join(BINER_TOML);
        if !present(&path) {
            return Err(self.required("app biner.toml"));
        }
        operation::owned_path(&root, &path, false).map_err(|_| invalid())?;
        let original = read(&path).map_err(|_| invalid())?;
        let table: toml::Table =
            toml::from_str(&original).map_err(|e| toml_invalid(BINER_TOML, &original, &e))?;
        let legacy = !table.contains_key("schema_version") && !table.contains_key("scope");
        if legacy && migrate && !table.contains_key("integrations") {
            return Err(Failed::blocked(
                "migration_scope_ambiguous",
                "Confirm app scope with a legacy [integrations] table before planning a migration.",
            ));
        }
        if !legacy && manifest::typed_app(table).is_none() {
            return Err(manifest::app_location(&original)
                .map_or_else(invalid, |at| invalid_because(&format!("{at}."))));
        }
        if !legacy || migrate {
            let base = studio_for(&root, &host.home)
                .ok_or_else(|| self.required("ancestor studio biner.toml"))?;
            self.require_studio(&base)?;
        }
        let p = automation(common.project.as_deref(), host).map_err(|e| {
            if e.code == "invalid_automation" {
                self.blockers.push("biner.automation.toml");
            } else {
                self.blockers
                    .push("app, studio, machine or project evidence");
            }
            invalid_because(&e.message)
        })?;
        if p.root != root {
            return Err(invalid());
        }
        let mut bad = None;
        let generator: Gen = yaml_document(&root, "project.yml", &mut bad);
        let context: Context = yaml_document(&root, "PROJECT_CONTEXT.yaml", &mut bad);
        if let Some(detail) = bad {
            return Err(invalid_because(&format!("{detail}.")));
        }
        if !legacy {
            self.policy(&p.studio);
        }
        let app = &p.app;
        let scheme = app.scheme.as_ref().or_else(|| {
            (generator.schemes.len() == 1)
                .then(|| generator.schemes.keys().next())
                .flatten()
        });
        let mut targets = generator
            .targets
            .iter()
            .filter(|(_, t)| t.kind == "application");
        let target = targets.next().filter(|_| targets.next().is_none());
        let min = app
            .deployment_target
            .as_ref()
            .or(context.minimum_ios.as_ref())
            .or_else(|| target.and_then(|(_, t)| t.deployment_target.as_ref()))
            .or_else(|| generator.options.deployment_target.get("iOS"));
        let mut integrations = BTreeMap::new();
        for service in Service::ALL {
            let item = &p.integrations[service as usize];
            let state = match item.selection {
                Selection::Enabled => "enabled",
                Selection::Disabled => "disabled",
                Selection::Undeclared => "undeclared",
            };
            let bound = item.binding.is_some() || item.id.is_some();
            if p.enabled(service) && !bound && service != Service::OpenAso {
                self.warnings.push(format!(
                    "Verify integrations.{} binding before use.",
                    service.slug()
                ));
            }
            integrations.insert(
                service.slug(),
                json!({"selection":state,"binding_present":bound}),
            );
        }
        // Legacy YAML has no v1 scalar validation. Never print arbitrary legacy values.
        if legacy {
            self.scopes
                .insert("app", json!({"legacy":true,"integrations":integrations}));
        } else {
            let name = app
                .name
                .as_ref()
                .or(context.project.as_ref())
                .or(generator.name.as_ref());
            let slug = app.slug.as_ref().or(context.slug.as_ref());
            let bundle = app.bundle_id.as_ref().or(context.bundle_id.as_ref());
            if app.name.is_none() && name.is_some_and(|s| !display_name(s) || s.trim().is_empty())
                || slug.is_some_and(|s| !literal(s))
                || bundle.is_some_and(|s| !bundle_id(s))
            {
                return Err(invalid());
            }
            for (key, value) in [
                ("app.name", name),
                ("app.slug", slug),
                ("app.bundle_id", bundle),
            ] {
                if value.is_none() {
                    self.missing.push(key);
                }
            }
            let source = |app: bool, studio: bool| {
                if app {
                    "app"
                } else if studio {
                    "studio"
                } else {
                    "absent"
                }
            };
            self.scopes.insert("app",json!({"schema_version":1,"name":name,"slug":slug,"bundle_id":bundle,
                "target":app.app_target.as_ref().or_else(||target.map(|(name,_)|name)).filter(|s|display_name(s)),
                "scheme":scheme.filter(|s|display_name(s)),"minimum_ios":scalar_text(min),"primary_locale":app.primary_locale,
                "team_source":source(app.apple_team_override.is_some(),p.studio.apple_development_team.is_some()),
                "posthog_host_source":source(app.posthog_host_override.is_some(),p.studio.posthog_host.is_some()),"integrations":integrations}));
        }
        let path = root.join("biner.automation.toml");
        if present(&path) {
            let text = read(&path).map_err(|_| invalid())?;
            let table: toml::Table = toml::from_str(&text)
                .map_err(|e| toml_invalid("biner.automation.toml", &text, &e))?;
            let sections: Vec<_> = table
                .keys()
                .filter(|s| {
                    matches!(
                        s.as_str(),
                        "release"
                            | "setup"
                            | "qa"
                            | "metadata"
                            | "deploy"
                            | "metrics"
                            | "aso"
                            | "localization"
                    )
                })
                .collect();
            let release = &p.spec.release;
            self.scopes.insert("automation",json!({"schema_version":1,"sections":sections,"release":{"version":release.version,"build_number":release.build_number,"mode":release.mode}}));
        }
        if legacy && migrate {
            let conflict = || {
                Failed::blocked(
                    "migration_conflict",
                    "Reconcile legacy pins, studio policy and native project evidence before adding the v1 header.",
                )
            };
            let proposed = format!("schema_version = 1\nscope = \"app\"\n{original}");
            let table = toml::from_str(&proposed).map_err(|_| invalid())?;
            let (pins, toggles) =
                manifest::validate_table(&root, Some(&host.home), table).map_err(|_| conflict())?;
            manifest::evidence(&pins, &toggles, &context).map_err(|_| conflict())?;
            let checked = inspect_documents(
                &root,
                p.explicit_bundle.as_deref(),
                (Ok((pins, toggles)), context, generator, None),
                |path| host.plist(path),
                None::<fn(&Path) -> Option<String>>,
            );
            if !checked.auth_config_valid {
                return Err(conflict());
            }
            self.policy(&checked.studio);
            self.changes = vec![
                json!({"file":BINER_TOML,"field":"schema_version","before":null,"after":1}),
                json!({"file":BINER_TOML,"field":"scope","before":null,"after":"app"}),
            ];
        }
        if !migrate && !self.missing.is_empty() {
            return Err(Failed::blocked(
                "config_missing",
                "Supply the missing app identity keys.",
            ));
        }
        Ok(())
    }
}

pub(crate) fn run(args: Args) -> u8 {
    let (common, stage) = match &args.action {
        Action::Validate(c) => (c, "validate"),
        Action::Show(c) => (c, "show"),
        Action::Migrate { common, .. } => (common, "migrate"),
    };
    Report::<ResultFields>::perform("config", common, |r, d| {
        r.stage = stage;
        let result = r.result.inspect(common, &plan::host()?, stage == "migrate");
        if let Err(error) = &result {
            r.result.blockers.push(error.code);
        }
        for (scope, value) in &r.result.scopes {
            r.text.push(if stage == "show" {
                format!("{scope}: {value}")
            } else {
                format!("Checked {scope} declarations.")
            });
        }
        if !r.result.missing.is_empty() {
            r.text
                .push(format!("Missing: {}", r.result.missing.join(", ")));
        }
        r.text.extend(r.result.warnings.iter().cloned());
        result?;
        d.left()?;
        if stage == "migrate" {
            r.stage = "PLANNED";
            r.status = "PLANNED";
            if r.result.changes.is_empty() {
                r.text.push("No schema changes required.".into());
            }
            for change in &r.result.changes {
                r.text.push(format!(
                    "Add {} = {}",
                    change["field"].as_str().unwrap_or_default(),
                    change["after"]
                ));
            }
        }
        Ok(())
    })
}
