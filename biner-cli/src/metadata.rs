//! Approved App Store content. Marketing exports are not simulator QA or proof of publication.
use crate::{
    archive::Identity,
    build::{self, BuildHost},
    config::{self, AutomationProject},
    operation::{Common, Deadline, Failed, Outcome, Report},
    plan, providers, release,
    release_asc::{Asc, Cli},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

mod input;
mod local;
pub(crate) mod media;
pub(crate) mod packaging;
mod store;
mod submission;
use local::read_local;
pub(crate) use local::{LocalError, read_identified, unique_json};
pub(crate) use store::{AsoText, aso_text, audit_localizations};
mod remote;
pub(crate) use remote::privacy::Web as PrivacyWeb;
#[cfg(test)]
mod tests;

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    locales: Vec<String>,
    pub(crate) eula_url: Option<String>,
    review_file: Option<PathBuf>,
    asset_manifests: Vec<PathBuf>,
    event_file: Option<PathBuf>,
    /// Publish APP_PRIVACY.json through the owner's existing Apple web session on --execute.
    publish_app_privacy: bool,
}

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    #[command(flatten)]
    remote: plan::Remote,
    /// Reconcile only this approved in-app event draft; never schedule or submit it.
    #[arg(long, value_name = "KEY")]
    event: Option<String>,
}

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    pub approval_digest: Option<String>,
    pub blockers: Vec<String>,
    #[serde(skip)]
    pub blocked_reason: Option<&'static str>,
    pub fingerprint: String,
    inventory: input::Inventory,
    pub version_id: Option<String>,
    changes: Vec<remote::Change>,
    verified: BTreeMap<String, Vec<String>>,
    delivery: &'static str,
    next_action: Option<&'static str>,
}

pub(crate) fn run(args: Args) -> u8 {
    Report::perform("metadata", &args.common, |report, deadline| {
        let preflight = crate::profile::phase("metadata_preflight");
        let host = plan::host()?;
        let project = config::automation(args.common.project.as_deref(), &host)?;
        let _lock = args
            .remote
            .apply
            .execute
            .then(|| plan::lock(&host, &project.root))
            .transpose()?;
        drop(preflight);
        perform(
            &host,
            &project,
            deadline,
            &args.remote,
            report,
            args.event.as_deref(),
        )
    })
}

pub(crate) fn perform(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    remote: &plan::Remote,
    report: &mut Report<ResultFields>,
    event: Option<&str>,
) -> Outcome {
    report.project_path = Some(build::path_text(&p.root));
    report.stage = "inventory";
    report.result.delivery = "NOT_TESTED";
    let outcome = inventory_and_sync(host, p, d, remote, report, event);
    if matches!(&outcome, Err(error) if error.code == "metadata_processing") {
        report.result.delivery = "PENDING";
    }
    if let Err(error) = &outcome
        && error.blocked
    {
        report.result.blocked_reason = Some(error.code);
        let reason = format!("{}: {}", error.code, error.message);
        if !report.result.blockers.contains(&reason) {
            report.result.blockers.push(reason);
        }
    }
    report.text.push(format!(
        "{} locales, {} validated images, {} changes. No submission or publication.",
        report.result.inventory.locales.len(),
        report.result.inventory.images.len(),
        report.result.changes.len()
    ));
    report.text.extend(report.result.blockers.iter().cloned());
    if let Some(digest) = &report.result.approval_digest {
        report.text.push(format!("Approval digest: {digest}"));
    }
    if let Some(action) = report.result.next_action {
        report.text.push(action.into());
    }
    if !remote.apply.execute && outcome.as_ref().err().is_none_or(|error| error.blocked) {
        report.status = "PLANNED";
        Ok(())
    } else {
        outcome
    }
}

fn inventory_and_sync(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    options: &plan::Remote,
    report: &mut Report<ResultFields>,
    event: Option<&str>,
) -> Outcome {
    let execute = options.apply.execute;
    let result = &mut report.result;
    let input = {
        let _phase = crate::profile::phase("metadata_local_inventory");
        input::collect(p, d, event, result)?
    };
    if !p.enabled(config::Service::Asc) {
        result
            .blockers
            .push("Enable the app_store_connect integration for delivery.".into());
    }
    if !execute && !options.auth {
        result.next_action =
            Some("Run metadata --plan --auth with the same selectors for an exact remote diff.");
        return Ok(());
    }
    if !result.blockers.is_empty() {
        return Err(Failed::blocked(
            "metadata_incomplete",
            "Resolve the local inventory blockers before ASC discovery.",
        ));
    }
    let identity = p.identity()?;
    let target = Target {
        identity,
        app: p
            .asc_id()
            .ok_or_else(|| Failed::blocked("asc_app_missing", "Bind the verified ASC app ID."))?,
        team: p
            .team()
            .ok_or_else(|| {
                Failed::blocked("asc_team_missing", "Configure the Apple development team.")
            })?
            .to_owned(),
    };
    let _provider =
        plan::target_lock(host, &p.root, &format!("asc:{}", target.identity.bundle_id))?;
    let _version = release::version_lock(host, &p.root, &target.app, &target.identity.version)?;
    report.stage = "discover";
    let (mut asc, mut scan, mut web) = {
        let _phase = crate::profile::phase("metadata_remote_discovery");
        let mut asc = Asc(Cli::verify_root(&p.root, d)?);
        let mut scan = remote::inspect(&mut asc, &target, &input, d)?;
        let mut web = input
            .privacy
            .as_ref()
            .map(|_| providers::apple::AppPrivacy::open(&p.root, d))
            .transpose()?;
        if let (Some(web), Some(declaration)) = (web.as_mut(), input.privacy.as_deref()) {
            // Pushed last, so App Privacy is published only after every ASC write verified.
            match remote::privacy::discover(web, &target, declaration)? {
                Some(change) => scan.changes.push(change),
                None => {
                    scan.verified
                        .insert(remote::privacy::SELECTOR.into(), vec![target.app.clone()]);
                }
            }
        }
        (asc, scan, web)
    };
    result.version_id = Some(scan.version.clone());
    result.verified = std::mem::take(&mut scan.verified);
    result.changes = std::mem::take(&mut scan.changes);
    if result.changes.is_empty() {
        result.delivery = if event.is_some() {
            "DRAFT_VERIFIED"
        } else {
            "CONTENT_VERIFIED"
        };
        return Ok(());
    }
    report.stage = "approve";
    let scope = (
        &target,
        &result.fingerprint,
        &scan.version,
        event,
        &result.changes,
    );
    result.approval_digest = Some({
        let _phase = crate::profile::phase("metadata_approval_gate");
        plan::authorize(
            host,
            &p.root,
            "metadata",
            &scope,
            options.apply.approve.as_deref(),
            execute,
        )?
    });
    if !execute {
        result.next_action = Some(
            "Review the diff, then use metadata --execute --approve <digest> with the same selectors. Newly created parents may require a fresh plan.",
        );
        return Ok(());
    }
    report.stage = "reconcile";
    let session = remote::Session {
        host,
        root: &p.root,
        target: &target,
        input: &input,
        deadline: d,
    };
    {
        let _phase = crate::profile::phase("metadata_reconcile");
        session.reconcile(
            &mut asc,
            &scan.version,
            result,
            web.as_mut().map(|w| w as &mut dyn PrivacyWeb),
        )?;
    }
    result.delivery = if event.is_some() {
        "DRAFT_VERIFIED"
    } else {
        "CONTENT_VERIFIED"
    };
    Ok(())
}

#[derive(Serialize)]
struct Target {
    app: String,
    team: String,
    identity: Identity,
}

fn invalid(message: impl Into<String>) -> Failed {
    Failed::new("metadata_invalid", message)
}

fn stale() -> Failed {
    Failed::blocked(
        "stale_plan",
        "Metadata, assets or ASC state changed. Reconcile with a new authenticated plan.",
    )
}
