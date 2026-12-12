use crate::{
    archive_fs,
    build::{self, BuildHost},
    operation::{self, Failed, Outcome},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(crate) use crate::runtime::system_host as host;

#[derive(Default, clap::Args)]
pub(crate) struct Apply {
    /// Inspect only (default); never authorize a write.
    #[arg(long, conflicts_with = "execute")]
    pub plan: bool,
    /// Reconcile and apply only the approved changes.
    #[arg(long)]
    pub execute: bool,
    /// Exact SHA-256 from the matching action plan.
    #[arg(long, requires = "execute", value_name = "SHA256")]
    pub approve: Option<String>,
}
#[derive(Default, clap::Args)]
pub(crate) struct Remote {
    #[command(flatten)]
    pub apply: Apply,
    /// Include scoped read-only discovery in a plan. Execution always rechecks.
    #[arg(long)]
    pub auth: bool,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Spec {
    schema_version: u8,
    scope: String,
    #[serde(default)]
    pub release: Release,
    #[serde(default)]
    pub setup: Setup,
    #[serde(default)]
    pub qa: crate::qa::Config,
    #[serde(default)]
    pub metadata: crate::metadata::Config,
    #[serde(default)]
    pub localization: Option<crate::localization::Config>,
    #[serde(default)]
    pub deploy: crate::deploy::Config,
    #[serde(default)]
    pub metrics: crate::metrics::Config,
    #[serde(default)]
    pub aso: crate::aso::Config,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Release {
    pub version: Option<String>,
    pub build_number: Option<String>,
    pub mode: Option<String>,
    pub earliest_release_date: Option<String>,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Setup {
    pub catalog: Option<String>,
    pub catalog_currency: Option<String>,
    pub register_bundle: bool,
    pub enable_icloud: bool,
    pub cloudkit_environment: Option<String>,
    pub cloudkit_schema: Option<String>,
    pub revenuecat_project_name: Option<String>,
    pub revenuecat_catalog: Option<String>,
    pub sentry_team: Option<String>,
    pub sentry_platform: Option<String>,
    pub posthog_project_name: Option<String>,
    pub sdk_config: Option<String>,
}
impl Spec {
    pub fn parse(text: &str) -> Outcome<Self> {
        let invalid = || {
            Failed::new(
                "invalid_automation",
                "Check biner.automation.toml schema 1, app scope, supported keys and release policy.",
            )
        };
        let spec: Self = toml::from_str(text).map_err(|_| invalid())?;
        let r = &spec.release;
        if spec.schema_version != 1
            || spec.scope != "app"
            || !matches!(
                r.mode.as_deref(),
                None | Some("manual" | "automatic" | "scheduled")
            )
            || (r.mode.as_deref() == Some("scheduled")) != r.earliest_release_date.is_some()
            || r.earliest_release_date
                .as_ref()
                .is_some_and(|s| s.trim().is_empty() || s.chars().any(char::is_control))
            || [&r.version, &r.build_number]
                .into_iter()
                .flatten()
                .any(|v| crate::config::version(v).is_none())
        {
            return Err(invalid());
        }
        Ok(spec)
    }
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    archive_fs::hex(&Sha256::digest(bytes))
}
pub(crate) fn digest(value: &impl Serialize) -> Outcome<String> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| Failed::new("invalid_plan", "Cannot serialize action fingerprint."))?;
    Ok(hash(&bytes))
}
fn base(host: &BuildHost, root: &Path) -> Outcome<PathBuf> {
    let base = build::private_cache(&host.home, root)?.join("automation-v1");
    build::directory(&base, 0o077)?;
    Ok(base)
}
pub(crate) fn dir(host: &BuildHost, root: &Path, kind: &str) -> Outcome<PathBuf> {
    if kind.is_empty() || !kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(Failed::new(
            "invalid_cache",
            "Invalid automation cache section.",
        ));
    }
    let project = base(host, root)?.join(hash(root.as_os_str().as_bytes()));
    build::directory(&project, 0o077)?;
    let out = project.join(kind);
    build::directory(&out, 0o077)?;
    Ok(out)
}
pub(crate) fn lock(host: &BuildHost, root: &Path) -> Outcome<build::Lock> {
    Ok(build::exclusive_lock(
        &dir(host, root, "locks")?.join("project"),
    )?)
}
pub(crate) fn target_lock(host: &BuildHost, root: &Path, key: &str) -> Outcome<build::Lock> {
    let locks = base(host, root)?.join("locks");
    build::directory(&locks, 0o077)?;
    Ok(build::exclusive_lock(&locks.join(hash(key.as_bytes())))?)
}
#[derive(Serialize, Deserialize, PartialEq)]
struct ActionPlan {
    schema_version: u8,
    command: String,
    root: PathBuf,
    actions: serde_json::Value,
}
impl ActionPlan {
    fn digest(&self) -> String {
        digest(self).expect("canonical UTF-8 plan")
    }
}

pub(crate) fn stale() -> Failed {
    Failed::blocked(
        "stale_plan",
        "Replan with fresh scoped reads and approve the exact action digest before retrying.",
    )
}
pub(crate) fn approved<T: serde::de::DeserializeOwned>(
    host: &BuildHost,
    root: &Path,
    command: &str,
    id: &str,
) -> Outcome<T> {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(stale());
    }
    let file = dir(host, root, "plans")?.join(format!("{id}.json"));
    let stored: ActionPlan = operation::read_receipt(&file).map_err(|_| stale())?;
    if stored.schema_version != 1
        || stored.root != root
        || stored.command != command
        || stored.digest() != id
    {
        return Err(stale());
    }
    serde_json::from_value(stored.actions).map_err(|_| stale())
}

pub(crate) fn authorize(
    host: &BuildHost,
    root: &Path,
    command: &str,
    actions: &impl Serialize,
    approval: Option<&str>,
    execute: bool,
) -> Outcome<String> {
    if root.to_str().is_none() || root.canonicalize()? != root {
        return Err(stale());
    }
    let plan = ActionPlan {
        schema_version: 1,
        command: command.into(),
        root: root.into(),
        actions: serde_json::to_value(actions).map_err(|_| stale())?,
    };
    let id = plan.digest();
    if execute && approval != Some(&id) {
        return Err(stale());
    }
    let file = dir(host, root, "plans")?.join(format!("{id}.json"));
    if execute {
        let stored: ActionPlan = operation::read_receipt(&file).map_err(|_| stale())?;
        if stored != plan {
            return Err(stale());
        }
    } else {
        operation::save_receipt(&file, &plan)?;
    }
    Ok(id)
}

#[derive(Serialize, Deserialize)]
struct Record {
    schema_version: u8,
    action_sha256: String,
    started_at: u64,
    verified_at: Option<u64>,
    proof: Option<serde_json::Value>,
    #[serde(default)]
    rejected: bool,
    #[serde(default)]
    setup_run: Option<String>,
    #[serde(default)]
    response_id: Option<String>,
}
pub(crate) struct Intent {
    path: PathBuf,
    record: Record,
}
pub(crate) fn unresolved() -> Failed {
    Failed::blocked(
        "mutation_unresolved",
        "Reconcile the prior action against the exact remote resource. No write was replayed.",
    )
}
pub(crate) fn intent(
    host: &BuildHost,
    root: &Path,
    key: &str,
    action: &impl Serialize,
) -> Outcome<Intent> {
    intent_for(host, root, key, action, None)
}

pub(crate) fn intent_for(
    host: &BuildHost,
    root: &Path,
    key: &str,
    action: &impl Serialize,
    setup_run: Option<&str>,
) -> Outcome<Intent> {
    let path = dir(host, root, "intents")?.join(format!("{}.json", hash(key.as_bytes())));
    let record = Record {
        schema_version: 1,
        action_sha256: digest(action)?,
        started_at: operation::now(),
        verified_at: None,
        proof: None,
        rejected: false,
        setup_run: setup_run.map(str::to_owned),
        response_id: None,
    };
    match operation::read_receipt::<Record>(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Ok(old)
            if old.schema_version == 1
                && old.verified_at.is_some()
                && old.action_sha256 != record.action_sha256 => {}
        _ => return Err(unresolved()),
    }
    operation::save_receipt(&path, &record)?;
    Ok(Intent { path, record })
}
/// Load the exact prior intent while holding the same target lock as its writer.
/// Missing and already verified intents need no recovery. A different action or
/// an explicit rejection cannot be made successful by another writer.
pub(crate) fn pending_intent(
    host: &BuildHost,
    root: &Path,
    key: &str,
    action: &impl Serialize,
    setup_run: &str,
) -> Outcome<Option<Intent>> {
    let path = dir(host, root, "intents")?.join(format!("{}.json", hash(key.as_bytes())));
    let record: Record = match operation::read_receipt(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other.map_err(|_| unresolved())?,
    };
    if record.schema_version != 1 {
        return Err(unresolved());
    }
    if record.verified_at.is_some() {
        return Ok(None);
    }
    if record.rejected
        || record.action_sha256 != digest(action)?
        || record.setup_run.as_deref() != Some(setup_run)
    {
        return Err(unresolved());
    }
    Ok(Some(Intent { path, record }))
}

impl Intent {
    pub fn remember_response(&mut self, id: &str) -> Outcome {
        let mut record = self.current()?;
        if record.response_id.as_deref().is_some_and(|old| old != id) {
            return Err(unresolved());
        }
        record.response_id = Some(id.to_owned());
        operation::save_receipt(&self.path, &record)?;
        self.record = record;
        Ok(())
    }

    pub fn response_id(&self) -> Option<&str> {
        self.record.response_id.as_deref()
    }

    pub fn reject(&self) -> Outcome {
        let mut record = self.current()?;
        record.rejected = true;
        Ok(operation::save_receipt(&self.path, &record)?)
    }

    fn current(&self) -> Outcome<Record> {
        let record: Record = operation::read_receipt(&self.path)?;
        if record.schema_version != 1
            || record.action_sha256 != self.record.action_sha256
            || record.started_at != self.record.started_at
            || record.setup_run != self.record.setup_run
            || record.verified_at.is_some()
            || record.rejected
        {
            return Err(unresolved());
        }
        Ok(record)
    }

    pub fn finish(&self, proof: &impl Serialize) -> Outcome {
        let mut record = self.current()?;
        record.proof = Some(serde_json::to_value(proof).map_err(|_| unresolved())?);
        record.verified_at = Some(operation::now());
        Ok(operation::save_receipt(&self.path, &record)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approvals_bind_command_root_and_sorted_diff() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join("app");
        std::fs::create_dir(&root).unwrap();
        let mut host = host().unwrap();
        host.home = home;
        let diff = serde_json::json!({"org":"one","field":"old"});
        let id = authorize(&host, &root, "setup", &diff, None, false).unwrap();
        authorize(&host, &root, "setup", &diff, Some(&id), true).unwrap();
        for (command, changed) in [
            ("setup", serde_json::json!({"org":"two","field":"old"})),
            ("ship", diff.clone()),
        ] {
            assert_eq!(
                authorize(&host, &root, command, &changed, Some(&id), true)
                    .unwrap_err()
                    .code,
                "stale_plan"
            );
        }
        let write = intent(&host, &root, "resource", &diff).unwrap();
        assert!(intent(&host, &root, "resource", &diff).is_err());
        write.finish(&"verified").unwrap();
        assert!(intent(&host, &root, "resource", &diff).is_err());
    }
    #[test]
    fn write_recovery_is_bound_to_the_attempt_action_and_response() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join("app");
        std::fs::create_dir(&root).unwrap();
        let mut host = host().unwrap();
        host.home = home;
        let _target = target_lock(&host, &root, "fixture").unwrap();
        assert!(target_lock(&host, &root, "fixture").is_err());
        let action = serde_json::json!({"resource":"exact"});
        let mut write = intent_for(&host, &root, "resource", &action, Some("writer")).unwrap();
        assert!(intent_for(&host, &root, "resource", &action, Some("replay")).is_err());
        assert!(pending_intent(&host, &root, "resource", &action, "other").is_err());
        assert!(pending_intent(&host, &root, "resource", &"wrong-action", "writer").is_err());
        write.remember_response("expected-resource").unwrap();
        let recovered = pending_intent(&host, &root, "resource", &action, "writer")
            .unwrap()
            .unwrap();
        assert_eq!(recovered.response_id(), Some("expected-resource"));
        recovered.finish(&"verified").unwrap();
        assert!(
            pending_intent(&host, &root, "resource", &action, "writer")
                .unwrap()
                .is_none()
        );

        let denied = intent_for(&host, &root, "denied", &action, Some("writer")).unwrap();
        denied.reject().unwrap();
        assert!(pending_intent(&host, &root, "denied", &action, "writer").is_err());
        assert!(intent_for(&host, &root, "denied", &action, Some("writer")).is_err());
    }

    #[test]
    fn strict_scope_and_release_policy() {
        for bad in [
            "scope='studio'",
            "scope='app'\n[setup]\ntoken='private'",
            "scope='app'\n[release]\nmode='scheduled'",
            "scope='app'\n[release]\nmode='manual'\nearliest_release_date='today'",
        ] {
            assert!(Spec::parse(&format!("schema_version=1\n{bad}")).is_err())
        }
    }
}
