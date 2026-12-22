use super::{Path, PathBuf, Project, Value, failure, inputs, io_error, json, operation, plan};
use crate::{
    deploy,
    providers::cloudflare::{self, State, Target},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io};

const PLAN: &str = "web-deploy";
const MISSING: &str = "/biner-delivery-not-found/";

#[derive(clap::Args)]
pub(super) struct Args {
    #[command(flatten)]
    apply: plan::Remote,
    /// Target a configured preview or production Worker and custom domain.
    #[arg(long, value_enum, default_value = "preview")]
    environment: Environment,
    /// Verify a prior intent through Cloudflare and HTTPS; never upload.
    #[arg(long, conflicts_with_all = ["plan", "execute", "approve", "auth"])]
    read_back: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
enum Environment {
    Preview,
    Production,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    adapter: Adapter,
    #[serde(default = "dist")]
    output: String,
    #[serde(default)]
    runtime_directory: Option<String>,
    preview: Option<Binding>,
    production: Option<Binding>,
    #[serde(default)]
    verify_routes: Vec<String>,
}

fn dist() -> String {
    "dist".into()
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Adapter {
    CloudflareWorkers,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    account_id: String,
    zone_id: String,
    zone: String,
    worker: String,
    domain: String,
    compatibility_date: String,
}

impl Config {
    fn target(&self, environment: Environment) -> Result<Target, String> {
        if let (Some(preview), Some(prod)) = (&self.preview, &self.production)
            && (preview.domain.eq_ignore_ascii_case(&prod.domain)
                || (preview.account_id.eq_ignore_ascii_case(&prod.account_id)
                    && preview.worker == prod.worker))
        {
            return Err(
                "Preview and production require distinct Worker targets and custom domains.".into(),
            );
        }
        let binding = match environment {
            Environment::Preview => self
                .preview
                .as_ref()
                .ok_or("No preview Worker target is declared in biner.web.json."),
            Environment::Production => self
                .production
                .as_ref()
                .ok_or("No production Worker target is declared in biner.web.json."),
        }?;
        match self.adapter {
            Adapter::CloudflareWorkers => Target::standalone(
                &binding.account_id.to_ascii_lowercase(),
                &binding.zone_id.to_ascii_lowercase(),
                &binding.zone,
                &binding.worker,
                &binding.domain,
                &binding.compatibility_date,
            )
            .map_err(failure),
        }
    }

    pub(super) fn output_path(&self, project: &Project<'_>) -> Result<PathBuf, String> {
        super::super::safe(&project.directory, &self.output)
    }

    fn runtime(&self, project: &Project<'_>) -> Result<PathBuf, String> {
        match self.runtime_directory.as_deref() {
            None | Some(".") => Ok(project.directory.clone()),
            Some(dir) => super::super::safe(&project.directory, dir),
        }
    }
}

pub(super) fn output(project: &Project<'_>, cfg: &Config) -> Result<String, String> {
    let path = cfg.output_path(project)?;
    if !path.is_dir() {
        return Err(
            "Static output directory is missing. Check the build command and deployment.output."
                .into(),
        );
    }
    deploy::static_dist(&path, None, project.deadline).map_err(failure)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Route {
    path: String,
    status: u16,
    digest: String,
}

fn route_ok(route: &str) -> bool {
    route.len() <= 160
        && route.starts_with('/')
        && route.ends_with('/')
        && !route.contains("//")
        && route.trim_matches('/').split('/').all(|part| {
            !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        })
}

fn route_proofs(project: &Project<'_>, cfg: &Config, output: &Path) -> Result<Vec<Route>, String> {
    if cfg.verify_routes.len() > 16
        || cfg
            .verify_routes
            .iter()
            .any(|r| !route_ok(r) || r == MISSING)
    {
        return Err("Verify at most 16 static slash-terminated routes, with no credentials, query or fragment.".into());
    }
    let routes: BTreeSet<_> = cfg
        .verify_routes
        .iter()
        .map(String::as_str)
        .chain(["/"])
        .collect();
    if output.join(MISSING.trim_matches('/')).exists()
        || output.join("biner-delivery-not-found.html").exists()
    {
        return Err("Static output occupies the reserved Web 404 verification route.".into());
    }
    routes
        .into_iter()
        .map(|path| (path, 200))
        .chain([(MISSING, 404)])
        .map(|(path, status)| {
            let file = if status == 404 {
                output.join("404.html")
            } else {
                output.join(path.trim_matches('/')).join("index.html")
            };
            project.deadline.left().map_err(failure)?;
            let bytes = cloudflare::read(output, &file, 2 * 1024 * 1024).map_err(|_| {
                format!(
                    "Build a regular static HTML page for {path} (404.html for the missing route)."
                )
            })?;
            if bytes.is_empty() || std::str::from_utf8(&bytes).is_err() {
                return Err(format!("Expected non-empty UTF-8 HTML for {path}."));
            }
            Ok(Route {
                path: path.into(),
                status,
                digest: plan::hash(&bytes),
            })
        })
        .collect()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    schema: u8,
    environment: Environment,
    target: String,
    approval: String,
    output: String,
    routes: Vec<Route>,
    previous: State,
    uploaded: Option<State>,
}

impl Attempt {
    fn message(&self) -> String {
        format!("biner:{}:{}", self.approval, self.output)
    }

    fn proves(&self, current: &State, returned: Option<&str>) -> bool {
        current.worker_id.is_some()
            && current.deployment_id.is_some()
            && current.version_id.is_some()
            && current.deployment_id != self.previous.deployment_id
            && current.version_id != self.previous.version_id
            && self
                .previous
                .worker_id
                .as_ref()
                .is_none_or(|id| current.worker_id.as_ref() == Some(id))
            && self
                .previous
                .domain_id
                .as_ref()
                .is_none_or(|id| current.domain_id.as_ref() == Some(id))
            && self.uploaded.as_ref().is_none_or(|s| {
                s.worker_id == current.worker_id
                    && s.deployment_id == current.deployment_id
                    && s.version_id == current.version_id
                    && s.domain_id
                        .as_ref()
                        .is_none_or(|id| current.domain_id.as_ref() == Some(id))
            })
            && returned.is_none_or(|id| current.version_id.as_deref() == Some(id))
            && current.message_sha256.as_deref()
                == Some(plan::hash(self.message().as_bytes()).as_str())
    }
}

fn prior(path: &Path) -> Result<Option<Attempt>, String> {
    match operation::read_receipt::<Attempt>(path) {
        Ok(attempt) if attempt.schema == 1 => Ok(Some(attempt)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(failure(plan::unresolved())),
    }
}

fn observe_delivery(
    project: &Project<'_>,
    target: &Target,
    env: Environment,
    mut attempt: Attempt,
    current: State,
    path: &Path,
) -> Result<Value, String> {
    if !attempt.proves(&current, None) {
        return Err(failure(plan::unresolved()));
    }
    if attempt.uploaded.as_ref() != Some(&current) {
        attempt.uploaded = Some(current.clone());
        operation::save_receipt(path, &attempt).map_err(io_error)?;
    }
    let mut verified = Vec::new();
    if current.domain_id.is_some() {
        for route in &attempt.routes {
            if !deploy::static_route(
                target.domain(),
                &route.path,
                route.status,
                &route.digest,
                project.deadline,
            )
            .unwrap_or(false)
            {
                break;
            }
            verified.push(route.path.as_str());
        }
    }
    let live = verified.len() == attempt.routes.len();
    Ok(
        json!({"operation":"deploy","environment":env,"worker":target.worker.name,"domain":target.domain(),"failed":!live,
        "state":if live { "live_verified" } else { "uploaded_pending_https" },"version_id":current.version_id,"deployment_id":current.deployment_id,
        "verified_routes":verified,"approval_digest":attempt.approval,"output_sha256":attempt.output,
        "text":if live { format!("Verified the exact Worker version and public HTTPS content at https://{}/.",target.domain()) }
            else { "Cloudflare confirms the upload; public HTTPS did not yet match. Use deploy --read-back; do not upload again.".into() }}),
    )
}

fn workflow_delivery_ready(project: &Project<'_>) -> Result<(), String> {
    let next = super::super::next(project.root);
    if next["sprint_id"].is_string() && next["platform"] != "Web" {
        return Err("The selected sprint is not a Web release. Choose the Web sprint before Web deployment.".into());
    }
    super::super::delivery_ready(project.root)
}

pub(super) fn run(project: &Project<'_>, args: Args) -> Result<Value, String> {
    let cfg = project.config.deployment.as_ref().ok_or("Declare deployment in biner.web.json. The supported adapter is assets-only Cloudflare Workers.")?;
    let target = cfg.target(args.environment)?;
    let target_sha = plan::digest(&target).map_err(failure)?;
    let worker_key = format!(
        "cloudflare-worker:{}/{}",
        target.account, target.worker.name
    );
    let domain_key = format!("cloudflare-domain:{}", target.domain());
    let key = inputs::target_key(&[&target.account, &target.worker.name]);
    let execution = args.apply.apply.execute;
    let consent = args.apply.apply.approve.as_deref();
    if execution {
        workflow_delivery_ready(project)?;
        if consent.is_none() {
            return Err(
                "Web deployment needs --execute --approve SHA256 from deploy --plan --auth.".into(),
            );
        }
        // An invalid digest may not even trigger read-only account discovery.
        let approved: Value = plan::approved(
            &project.host,
            project.root,
            PLAN,
            consent.unwrap_or_default(),
        )
        .map_err(failure)?;
        if approved["target_sha256"] != target_sha
            || approved["environment"] != json!(args.environment)
        {
            return Err(failure(plan::stale()));
        }
    }
    let prepared = if args.read_back {
        None
    } else {
        let build = inputs::fresh_qa(project, cfg)?;
        let dist = cfg.output_path(project)?;
        let routes = route_proofs(project, cfg, &dist)?;
        Some((build, dist, routes))
    };
    if !execution && !args.read_back && !args.apply.auth {
        let (build, _, _) = prepared
            .as_ref()
            .ok_or("Missing Web deployment prerequisites.")?;
        return Ok(
            json!({"operation":"deploy","environment":args.environment,"state":"local_plan","worker":target.worker.name,"domain":target.domain(),
            "source_sha256":build.source,"output_sha256":build.output,"approval_digest":null,"blockers":["Authenticated account and Worker read-back needed for an approval digest."],
            "text":"Local Web deployment plan only. Run deploy --plan --auth for a scoped approval digest, or hold without uploading."}),
        );
    }
    let attempt_path = if execution {
        Some(project.cache()?)
    } else {
        project.artifacts(false)?
    }
    .map(|dir| dir.join(format!("deployment-{key}.json")));
    if args.read_back && attempt_path.is_none() {
        return Err("No matching Web deployment intent to verify.".into());
    }
    let mut keys = [worker_key.as_str(), domain_key.as_str()];
    keys.sort_by_cached_key(|s| plan::hash(s.as_bytes()));
    let _lock = (execution || args.read_back)
        .then(|| {
            Ok::<_, operation::Failed>([
                plan::target_lock(&project.host, project.root, keys[0])?,
                plan::target_lock(&project.host, project.root, keys[1])?,
            ])
        })
        .transpose()
        .map_err(failure)?;
    let attempt = attempt_path
        .as_ref()
        .map(|path| prior(path))
        .transpose()?
        .flatten();
    if args.read_back {
        let (attempt, path) = attempt
            .zip(attempt_path)
            .ok_or("No matching Web deployment intent to verify.")?;
        if attempt.target != target_sha || attempt.environment != args.environment {
            return Err(failure(plan::unresolved()));
        }
        let token = cloudflare::token().map_err(failure)?;
        let current = target.observe(&token, project.deadline).map_err(failure)?;
        return observe_delivery(project, &target, args.environment, attempt, current, &path);
    }
    let (build, dist, routes) = prepared.ok_or("Missing Web deployment prerequisites.")?;
    if attempt.as_ref().is_some_and(|p| p.uploaded.is_none()) {
        return Err("A prior deployment is unresolved. Use deploy --read-back against the exact configured target. No upload was replayed.".into());
    }
    let token = cloudflare::token().map_err(failure)?;
    let previous = target.observe(&token, project.deadline).map_err(failure)?;
    if let Some(attempt) = attempt
        && attempt.target == target_sha
        && attempt.environment == args.environment
        && build.output.as_deref() == Some(attempt.output.as_str())
        && attempt.proves(&previous, None)
    {
        return Ok(
            json!({"operation":"deploy","environment":args.environment,"state":"already_uploaded","worker":target.worker.name,"domain":target.domain(),
            "approval_digest":null,"version_id":previous.version_id,"deployment_id":previous.deployment_id,
            "text":"The exact static output is already uploaded. Use deploy --read-back to verify public HTTPS. No upload was replayed."}),
        );
    }
    let cache = project.cache()?;
    let work = tempfile::tempdir_in(cache).map_err(io_error)?;
    let worker = deploy::StaticWorker::stage(
        project.root,
        &cfg.runtime(project)?,
        work.path(),
        &target,
        project.deadline,
    )
    .map_err(failure)?;
    let action = if previous.worker_id.is_some() {
        "update_static_assets"
    } else {
        "create_static_worker"
    };
    let inputs = json!({"action":action,"environment":args.environment,"target":target,"target_sha256":target_sha,"previous":previous,
        "build":build,"routes":routes,"node":worker.version(),"adapter":"cf@1.1.0","bind_domain":previous.domain_id.is_none()});
    let approval = plan::authorize(
        &project.host,
        project.root,
        PLAN,
        &inputs,
        consent,
        execution,
    )
    .map_err(failure)?;
    if !execution {
        return Ok(
            json!({"operation":"deploy","environment":args.environment,"state":"awaiting_approval","action":action,"worker":target.worker.name,"domain":target.domain(),
            "source_sha256":build.source,"output_sha256":build.output,"previous":previous,"approval_digest":approval,
            "text":format!("Web deployment awaiting approval ({action}): {approval}. Hold by not executing.")}),
        );
    }
    let staged = work.path().join("dist");
    let output = deploy::static_dist(&dist, Some(&staged), project.deadline).map_err(failure)?;
    if build.output.as_deref() != Some(output.as_str()) {
        return Err(failure(plan::stale()));
    }
    let mut attempt = Attempt {
        schema: 1,
        environment: args.environment,
        target: target_sha,
        approval,
        output,
        routes,
        previous,
        uploaded: None,
    };
    let message = attempt.message();
    let dry = operation::capture(
        worker
            .command(work.path(), &target.account, &message, None)
            .map_err(failure)?,
        project.deadline,
        64 * 1024,
    )
    .map_err(failure)?;
    if !dry.status.success() || dry.truncated {
        return Err("The pinned Cloudflare static Worker dry run failed. Check the validated static configuration; nothing was uploaded.".into());
    }
    workflow_delivery_ready(project)?;
    if inputs::fresh_qa(project, cfg)? != build
        || deploy::static_dist(&staged, None, project.deadline).map_err(failure)? != attempt.output
        || target.observe(&token, project.deadline).map_err(failure)? != attempt.previous
    {
        return Err(failure(plan::stale()));
    }
    let path = attempt_path.ok_or("Missing Web deployment intent path.")?;
    let upload = worker
        .command(work.path(), &target.account, &message, Some(&token))
        .map_err(failure)?;
    project.deadline.left().map_err(failure)?;
    operation::save_receipt(&path, &attempt).map_err(io_error)?;
    let reply = operation::capture(upload, project.deadline, 128 * 1024);
    let returned = reply
        .as_ref()
        .ok()
        .and_then(|r| deploy::returned_id(&r.stdout));
    let current = target
        .observe(&token, project.deadline)
        .map_err(|_| failure(plan::unresolved()))?;
    if !attempt.proves(&current, returned) {
        return Err(failure(plan::unresolved()));
    }
    attempt.uploaded = Some(current.clone());
    operation::save_receipt(&path, &attempt).map_err(io_error)?;
    observe_delivery(project, &target, args.environment, attempt, current, &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_readback_needs_exact_version_and_scoped_message() {
        let attempt = Attempt {
            schema: 1,
            environment: Environment::Preview,
            target: "target".into(),
            approval: "approval".into(),
            output: "output".into(),
            routes: vec![],
            previous: State {
                worker_id: Some("worker".into()),
                version_id: Some("old".into()),
                deployment_id: Some("old-deploy".into()),
                ..State::default()
            },
            uploaded: None,
        };
        let mut current = State {
            worker_id: Some("worker".into()),
            version_id: Some("current".into()),
            deployment_id: Some("new-deploy".into()),
            message_sha256: Some(plan::hash(attempt.message().as_bytes())),
            ..State::default()
        };
        assert!(attempt.proves(&current, Some("current")));
        assert!(!attempt.proves(&current, Some("some-other-version")));
        current.message_sha256 = Some(plan::hash(b"different approval"));
        assert!(!attempt.proves(&current, None));
    }
}
