use super::{Observation, name};
use crate::{
    build::BuildHost,
    config::{AutomationProject, Service},
    operation::{self, Failed, Outcome},
    plan,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::Permissions,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
};

const SCHEMA: u8 = 1;

pub(super) fn run_id(id: &str) -> Result<String, &'static str> {
    if id.len() == 24
        && id.starts_with("run-")
        && id[4..].bytes().all(|b| b.is_ascii_alphanumeric())
    {
        Ok(id.to_owned())
    } else {
        Err("Use the exact setup run ID, not a path.")
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Attempt {
    schema_version: u8,
    adapter_revision: String,
    pub id: String,
    root: PathBuf,
    pub filter: Option<String>,
    pub rows: Vec<Saved>,
    /// A reference to the existing exact, approved setup plan, not an approval
    /// for any resumed operation. Uncertain writes live in the existing intents.
    pub write_plan: Option<WritePlan>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct WritePlan {
    pub digest: String,
    pub writer: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Saved {
    service: String,
    fingerprint: Option<String>,
    pub observed_at: u64,
    pub status: String,
    pub category: Option<String>,
}

impl Saved {
    pub fn new(row: &Observation, fingerprint: Option<&str>) -> Self {
        Self {
            service: row.stage.to_owned(),
            fingerprint: fingerprint.map(str::to_owned),
            observed_at: row.observed_at,
            // Carry forward historical status only with its original timestamp.
            status: row.evidence["previous_status"]
                .as_str()
                .unwrap_or(row.status)
                .into(),
            category: row.failure_category.map(str::to_owned),
        }
    }

    pub fn matches(&self, service: Service, fingerprint: &str) -> bool {
        self.service == name(service) && self.fingerprint.as_deref() == Some(fingerprint)
    }

    pub fn valid_scope(&self, service: Service, fingerprint: Option<&str>) -> bool {
        self.service == name(service)
            && (self.fingerprint.is_none() || self.fingerprint.as_deref() == fingerprint)
    }

    pub fn eligible(&self, now: u64) -> bool {
        now.checked_sub(self.observed_at)
            .is_some_and(|age| age <= super::EVIDENCE_FRESH_FOR)
    }
}

fn revision() -> Outcome<String> {
    // Credentials and provider responses are never persisted for cache lookup.
    plan::digest(&(crate::identity::value(), super::ADAPTER_REVISION))
}

fn unavailable() -> Failed {
    Failed::blocked(
        "setup_attempt_unavailable",
        "Select an existing setup run ID for this exact project and binary, or run a fresh authenticated plan.",
    )
}

impl Attempt {
    pub fn create(
        host: &BuildHost,
        p: &AutomationProject,
        filter: Option<&str>,
        rows: Vec<Saved>,
        approved: Option<&str>,
        previous_write: Option<&WritePlan>,
    ) -> Outcome<Self> {
        let base = plan::dir(host, &p.root, "setup-runs")?;
        let directory = tempfile::Builder::new()
            .prefix("run-")
            .rand_bytes(20)
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(base)?;
        let id = directory
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(unavailable)?;
        let attempt = Self {
            schema_version: SCHEMA,
            adapter_revision: revision()?,
            id: run_id(id).map_err(|_| unavailable())?,
            root: p.root.clone(),
            filter: filter.map(str::to_owned),
            rows,
            write_plan: approved
                .map(|digest| WritePlan {
                    digest: digest.to_owned(),
                    writer: id.to_owned(),
                })
                .or_else(|| previous_write.cloned()),
        };
        operation::save_receipt(&directory.path().join("run.json"), &attempt)?;
        let _ = directory.keep();
        Ok(attempt)
    }

    pub fn load(host: &BuildHost, p: &AutomationProject, id: &str) -> Outcome<Self> {
        run_id(id).map_err(|_| unavailable())?;
        let base = plan::dir(host, &p.root, "setup-runs")?;
        let directory = base.join(id);
        let meta = operation::owned_path(&base, &directory, true).map_err(|_| unavailable())?;
        if meta.mode() & 0o077 != 0 {
            return Err(unavailable());
        }
        let attempt: Self =
            operation::read_receipt(&directory.join("run.json")).map_err(|_| unavailable())?;
        if attempt.schema_version != SCHEMA
            || attempt.adapter_revision != revision()?
            || attempt.root != p.root
            || attempt.id != id
            || attempt.rows.len() > super::SERVICES.len()
        {
            return Err(unavailable());
        }
        Ok(attempt)
    }

    pub fn replace(&self, host: &BuildHost, rows: Vec<Saved>) -> Outcome {
        let path = plan::dir(host, &self.root, "setup-runs")?.join(&self.id);
        // Replace the final states without altering the immutable plan/target.
        let checkpoint = Self {
            schema_version: self.schema_version,
            adapter_revision: self.adapter_revision.clone(),
            id: self.id.clone(),
            root: self.root.clone(),
            filter: self.filter.clone(),
            rows,
            write_plan: self.write_plan.clone(),
        };
        operation::save_receipt(&path.join("run.json"), &checkpoint)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_evidence_never_matches_a_changed_fingerprint_or_target() {
        let row = Saved {
            service: "revenuecat".into(),
            fingerprint: Some("exact".into()),
            observed_at: 100,
            status: "PASS".into(),
            category: None,
        };
        assert!(row.matches(Service::RevenueCat, "exact"));
        assert!(!row.matches(Service::RevenueCat, "other-project/revision"));
        assert!(!row.matches(Service::Sentry, "exact"));
        assert!(row.eligible(super::super::EVIDENCE_FRESH_FOR + 100));
        assert!(!row.eligible(super::super::EVIDENCE_FRESH_FOR + 101));
        assert!(!row.eligible(99));
    }
}
