use crate::{
    operation::{Common, Deadline, Failed, Outcome, Report},
    plan, profile,
};
use clap::ArgGroup;
use serde::{Deserialize, Serialize};
use std::{fs::File, path::PathBuf};

mod install;
mod source;
#[cfg(test)]
mod tests;

#[derive(clap::Args)]
#[command(group(ArgGroup::new("mode").required(true).args(["check", "plan", "execute"])))]
pub(crate) struct Args {
    /// Check an exact release and target without downloading its binary archive.
    #[arg(long, conflicts_with = "rollback")]
    check: bool,
    /// Print the exact replacement plan and its approval digest without staging.
    #[arg(long)]
    plan: bool,
    /// Stage and replace only after revalidating the approved plan.
    #[arg(long, requires_all = ["approve", "confirm_idle"])]
    execute: bool,
    /// Restore the previous verified binary instead of fetching a release.
    #[arg(long, conflicts_with_all = ["check", "tag", "manifest_sha256", "allow_downgrade"])]
    rollback: bool,
    /// Pin the exact stable GitHub release tag (vX.Y.Z); never uses latest.
    #[arg(long, requires = "manifest_sha256")]
    tag: Option<String>,
    /// Owner-approved SHA-256 of the exact manifest bytes, obtained independently of GitHub.
    #[arg(long, requires = "tag", value_name = "SHA256")]
    manifest_sha256: Option<String>,
    /// Bind approval of a downgrade to the exact forward plan.
    #[arg(long)]
    allow_downgrade: bool,
    /// SHA-256 from the matching update or rollback plan.
    #[arg(long, requires = "execute", value_name = "SHA256")]
    approve: Option<String>,
    /// Confirm other app, OMP, and legacy CLI sessions and manual installers are idle.
    #[arg(long, requires = "execute")]
    confirm_idle: bool,
    /// Write one schema-versioned JSON report.
    #[arg(long)]
    json: bool,
    /// Bound GitHub reads, capability probes and staging in seconds.
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..=3600), default_value_t = 120)]
    timeout: u64,
}

impl Args {
    pub(crate) fn is_execute(&self) -> bool {
        self.execute
    }
}

pub(crate) fn session_guard() -> Outcome<Option<File>> {
    install::session_guard()
}

const MAX_BINARY: u64 = 128 * 1024 * 1024;
const REPOSITORY: &str = "binerlabs/biner";
const RECOVERY: &str = "Stop other Biner sessions and retain this transaction directory. Compare the installed and saved digests with receipt.json before manual recovery; never overwrite an intervening edit.";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Identity {
    version: String,
    revision: String,
    dirty: bool,
    build_type: String,
    target: String,
    schema_version: u64,
    capability_revision: u64,
}

impl Identity {
    fn valid(&self, target: &str) -> bool {
        version(&self.version).is_some()
            && hex(&self.revision, 40)
            && self.revision.bytes().any(|byte| byte != b'0')
            && !self.dirty
            && self.build_type == "release"
            && self.target == target
            && self.schema_version > 0
            && self.capability_revision > 0
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Origin {
    Release(Box<source::ReleaseProof>),
    Rollback { from_approval: String },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Intent {
    schema_version: u8,
    installation: PathBuf,
    directory: install::DirectoryId,
    current: install::Binary,
    current_identity: Identity,
    replacement_sha256: String,
    replacement_identity: Identity,
    origin: Origin,
    allow_downgrade: bool,
}

#[derive(Default, Serialize)]
struct ResultData {
    action: &'static str,
    plan: Option<Intent>,
    approval_sha256: Option<String>,
    transaction: Option<PathBuf>,
    backup: Option<PathBuf>,
    installed: bool,
    restored: bool,
    recovery: Option<&'static str>,
}

pub(crate) fn run(args: Args) -> u8 {
    let common = Common {
        project: None,
        json: args.json,
        timeout: args.timeout,
    };
    Report::perform("update", &common, |report, deadline| {
        run_update(&args, report, deadline)
    })
}

fn run_update(args: &Args, report: &mut Report<ResultData>, deadline: Deadline) -> Outcome {
    report.result.action = match (args.rollback, args.execute, args.check, args.plan) {
        (true, true, _, _) => "rollback_execute",
        (true, _, _, true) => "rollback_plan",
        (false, true, _, _) => "update_execute",
        (false, _, true, _) => "check",
        (false, _, _, true) => "update_plan",
        _ => unreachable!("Clap requires exactly one update mode"),
    };
    if args.execute && !args.confirm_idle {
        return Err(Failed::blocked(
            "update_idle_confirmation_required",
            "Stop other app, OMP and CLI sessions and manual installers before confirming execution.",
        ));
    }
    let release = if args.rollback {
        None
    } else {
        Some(source::Pin::new(
            args.tag.as_deref(),
            args.manifest_sha256.as_deref(),
        )?)
    };
    let (installation, _guard, current, current_identity) = {
        let _phase = profile::phase("update.installation_preflight");
        let target = install::native_target()?;
        let installation = install::Installation::open()?;
        let lock = installation.lock(args.is_execute())?;
        let identity: Identity = serde_json::from_value(crate::identity::value())
            .map_err(|_| install::unexpected_current())?;
        let current = installation.running(&identity, target, deadline)?;
        (installation, lock, current, identity)
    };
    let mut github = None;
    let mut backup = None;
    report.stage = if args.rollback { "backup" } else { "release" };
    let (origin, replacement_identity, replacement_sha256) = if let Some(pin) = release {
        let _phase = profile::phase("update.release_manifest");
        let api = source::Github::open(installation.home())?;
        let proof = source::resolve(&api, &pin, &current_identity.target, deadline)?;
        let identity = proof.identity();
        let digest = proof.artifact.binary_sha256.clone();
        github = Some(api);
        (Origin::Release(Box::new(proof)), identity, digest)
    } else {
        let _phase = profile::phase("update.rollback_preflight");
        let (record, saved) = installation.backup(&current, &current_identity, deadline)?;
        backup = Some(saved);
        (
            Origin::Rollback {
                from_approval: record.approval,
            },
            record.intent.current_identity,
            record.intent.current.sha256,
        )
    };
    let intent = Intent {
        schema_version: 1,
        installation: installation.destination(),
        directory: installation.id()?,
        current,
        current_identity,
        replacement_sha256,
        replacement_identity,
        origin,
        allow_downgrade: args.allow_downgrade,
    };
    report.stage = "plan";
    let policy = replacement_policy(&intent);
    let approval = plan::digest(&intent)?;
    report.result.plan = Some(intent);
    let intent = report.result.plan.as_ref().unwrap();
    report.text.push(format!(
        "{} → {} at {}",
        intent.current_identity.version,
        intent.replacement_identity.version,
        intent.installation.display()
    ));
    if let Err(error) = policy {
        if args.check && error.code == "update_already_installed" {
            report.stage = "up_to_date";
            report
                .text
                .push("The pinned release is already installed.".into());
            return Ok(());
        }
        return Err(error);
    }
    if args.check {
        report.stage = "update_available";
        return Ok(());
    }
    installation.check_transaction(intent, &approval)?;
    report.result.approval_sha256 = Some(approval.clone());
    report.text.push(format!("Approval SHA-256: {approval}"));
    if !args.execute {
        return Ok(());
    }
    if args.approve.as_deref() != Some(&approval) {
        return Err(plan::stale());
    }
    report.stage = "staging";
    let mut staged = {
        let _phase = profile::phase("update.stage_binary");
        let mut staged = installation.stage()?;
        match &intent.origin {
            Origin::Release(proof) => {
                let api = github.as_ref().unwrap();
                source::stage(api, proof, staged.file(), deadline)?;
                source::recheck(api, proof, deadline)?;
            }
            Origin::Rollback { .. } => {
                install::copy_backup(backup.as_mut().unwrap(), staged.file(), deadline)?;
            }
        }
        staged.verify(intent, installation.home(), deadline)?;
        staged
    };
    report.stage = "replacement";
    let _phase = profile::phase("update.atomic_replacement");
    let record = install::Record {
        approval,
        intent: intent.clone(),
    };
    let published = installation.publish(&mut staged, &record, deadline)?;
    let previous = published.previous();
    report.result.transaction = Some(published.path().to_owned());
    report.artifact("update_receipt", &published.path().join("receipt.json"));
    report.artifact("transaction_executable", &previous);
    let result = installation.replace(published, &record, deadline, install::probe_identity);
    match result {
        Ok(()) => {
            report.stage = "verified";
            report.result.installed = true;
            report.result.backup = Some(previous);
            report
                .text
                .push("Verified the installed executable and its capability identity.".into());
            Ok(())
        }
        Err(install::ReplacementError::Restored) => {
            report.stage = "restored";
            report.result.restored = true;
            Err(Failed::new(
                "update_verification_restored",
                "Replacement verification failed; the verified original executable is restored. Its transaction was retained for inspection.",
            ))
        }
        Err(install::ReplacementError::Unchanged) => {
            report.result.recovery = Some(RECOVERY);
            Err(Failed::blocked(
                "update_not_replaced",
                format!("The atomic replacement was refused or did not complete. {RECOVERY}"),
            ))
        }
        Err(install::ReplacementError::Uncertain) => {
            report.result.recovery = Some(RECOVERY);
            Err(Failed::blocked("update_recovery_required", RECOVERY))
        }
    }
}

fn replacement_policy(intent: &Intent) -> Outcome {
    if intent.current.sha256 == intent.replacement_sha256 {
        return if intent.current_identity == intent.replacement_identity {
            Err(Failed::blocked(
                "update_already_installed",
                "The exact verified executable is already installed.",
            ))
        } else {
            Err(source::unverified())
        };
    }
    if matches!(intent.origin, Origin::Release(_)) {
        let current =
            version(&intent.current_identity.version).ok_or_else(install::unexpected_current)?;
        let proposed =
            version(&intent.replacement_identity.version).ok_or_else(source::unverified)?;
        if proposed == current {
            return Err(Failed::blocked(
                "update_version_conflict",
                "The same release version identifies different executable bytes. Investigate instead of replacing it.",
            ));
        }
        if proposed < current && !intent.allow_downgrade {
            return Err(Failed::blocked(
                "update_downgrade_not_allowed",
                "Review a new plan with --allow-downgrade before authorizing this release.",
            ));
        }
    }
    Ok(())
}

fn version(input: &str) -> Option<[u64; 3]> {
    let mut parts = input.split('.');
    let mut version = [0; 3];
    for number in &mut version {
        let part = parts.next()?;
        if part.is_empty()
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(version)
}

fn hex(input: &str, len: usize) -> bool {
    input.len() == len
        && input
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
