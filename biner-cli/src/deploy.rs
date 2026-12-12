//! Delivery for a single static Astro site. The credentialed process never sees the
//! application project: only a pinned CLI, regenerated literal config and validated dist.
use crate::{
    archive_fs,
    build::{self, BuildHost},
    config::{self, AutomationProject},
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    plan,
    process::{self, Tools},
    providers::cloudflare::{self, State, Target, read},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    pub environment: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    #[command(flatten)]
    remote: plan::Remote,
    /// Build and check the static site in private staging, without Cloudflare access.
    #[arg(long, conflicts_with_all = ["plan", "execute", "auth", "approve"])]
    build_only: bool,
}

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    pub approval_digest: Option<String>,
    pub blockers: Vec<String>,
    pub fingerprint: String,
    pub state: &'static str,
    pub deployment_id: Option<String>,
    pub version_id: Option<String>,
    domain: Option<String>,
    worker: Option<String>,
    target_sha256: Option<String>,
    dist_sha256: Option<String>,
    node: Option<String>,
    action: Option<&'static str>,
    verified_routes: Vec<String>,
}

pub(crate) fn run(args: Args) -> u8 {
    Report::perform("deploy", &args.common, |report, d| {
        let host = plan::host()?;
        let p = config::automation(args.common.project.as_deref(), &host)?;
        let _lock = (args.remote.apply.execute || args.build_only)
            .then(|| plan::lock(&host, &p.root))
            .transpose()?;
        perform(&host, &p, d, &args.remote, report, args.build_only)
    })
}

pub(crate) fn perform(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    remote: &plan::Remote,
    report: &mut Report<ResultFields>,
    build_only: bool,
) -> Outcome {
    report.project_path = Some(build::path_text(&p.root));
    report.result.state = "NOT_TESTED";
    let planning = !remote.apply.execute && !build_only;
    if planning {
        report.status = "PLANNED";
    }
    let result = deliver(host, p, d, remote, report, build_only);
    if let Err(e) = &result {
        report
            .result
            .blockers
            .push(format!("{}: {}", e.code, e.message));
        if planning && e.blocked {
            report.text.push(e.message.clone());
            return Ok(());
        }
    }
    result
}

fn deliver(
    host: &BuildHost,
    p: &AutomationProject,
    d: Deadline,
    remote: &plan::Remote,
    report: &mut Report<ResultFields>,
    build_only: bool,
) -> Outcome {
    let execute = remote.apply.execute;
    report.stage = "website_inputs";
    let target = Target::resolve(p)?;
    let site = p.site.as_deref().expect("resolved Cloudflare website");
    let target_digest = plan::digest(&target)?;
    report.result.domain = Some(target.domain().into());
    report.result.worker = Some(target.worker.name.clone());
    report.result.target_sha256 = Some(target_digest.clone());
    report.text.push(format!(
        "Static Worker {} at https://{}/ (production)",
        target.worker.name,
        target.domain()
    ));
    if p.spec.deploy.environment.as_deref() != Some("production") {
        return Err(Failed::blocked(
            "deploy_environment",
            "Set [deploy] environment = \"production\" in biner.automation.toml. No other mode is inferred.",
        ));
    }
    let policy = Pages::resolve(p, &target)?;
    let node = Node::resolve(&p.root, d)?;
    report.result.node = Some(node.version.clone());
    let (inputs, snapshot) = fingerprint(site, &node, &target, &policy, d, build_only)?;
    report.result.fingerprint = inputs.clone();
    if build_only {
        report.stage = "astro_build";
        let work = staging(host, p)?;
        let output = build_site(site, work.path(), &node, &policy, &snapshot, d)?;
        built(report, &output);
        return Ok(());
    }
    if !execute && !remote.auth {
        return Err(Failed::blocked(
            "cloudflare_discovery",
            "Run deploy --plan --auth to compare the current production deployment and obtain a scoped approval digest.",
        ));
    }
    report.stage = "cloudflare_discovery";
    let mut keys = [
        format!(
            "cloudflare-worker:{}/{}",
            target.account, target.worker.name
        ),
        format!("cloudflare-domain:{}", target.domain()),
    ];
    let worker_key = plan::hash(keys[0].as_bytes());
    keys.sort_by_cached_key(|s| plan::hash(s.as_bytes()));
    let _locks = if execute {
        Some([
            plan::target_lock(host, &p.root, &keys[0])?,
            plan::target_lock(host, &p.root, &keys[1])?,
        ])
    } else {
        None
    };
    let token = cloudflare::token()?;
    let previous = target.observe(&token, d)?;
    report.result.deployment_id = previous.deployment_id.clone();
    report.result.version_id = previous.version_id.clone();
    let path = plan::dir(host, &p.root, "intents")?.join(format!("deploy-{worker_key}.json"));
    match operation::read_receipt::<Intent>(&path) {
        Ok(mut prior) => {
            if prior.schema_version != 1 {
                return Err(plan::unresolved());
            }
            if prior.verified.is_none() {
                if prior.target_digest != target_digest || !prior.proves(&previous, None) {
                    return Err(plan::unresolved());
                }
                if execute {
                    prior.verified = Some(previous.clone());
                    operation::save_receipt(&path, &prior)?;
                }
            }
            if prior.target_digest == target_digest
                && prior.fingerprint == inputs
                && prior.proves(&previous, None)
            {
                report.result.action = Some("verify_existing");
                report.result.dist_sha256 = Some(prior.dist_digest);
                report.result.state = "UPLOADED";
                report.artifact("deployment", &path);
                report.text.push(
                    "Reusing the matching Worker version without another build or upload.".into(),
                );
                return verify_live(&target, &previous, &prior.pages, report, d);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(_) => return Err(plan::unresolved()),
    }
    let action = if previous.worker_id.is_some() {
        "update_assets"
    } else {
        "create_assets_worker"
    };
    report.result.action = Some(action);
    let actions = json!({"action":action, "environment":"production", "target":target, "previous":previous, "inputs":inputs, "bind_domain":previous.domain_id.is_none()});
    report.stage = "approval";
    let approval = plan::authorize(
        host,
        &p.root,
        "deploy",
        &actions,
        remote.apply.approve.as_deref(),
        execute,
    )?;
    report.result.approval_digest = Some(approval.clone());
    report.text.push(format!("{action}: {approval}"));
    if !execute {
        return Ok(());
    }
    report.stage = "astro_build";
    let work = staging(host, p)?;
    let output = build_site(site, work.path(), &node, &policy, &snapshot, d)?;
    built(report, &output);
    report.stage = "cf_dry_run";
    let upload = staging(host, p)?;
    let cli = stage_cli(site, upload.path(), &target, d)?;
    fs::rename(work.path().join("dist"), upload.path().join("dist"))?;
    let mut intent = Intent {
        schema_version: 1,
        approval_digest: approval,
        fingerprint: inputs,
        dist_digest: output.digest,
        target_digest,
        previous,
        pages: output.pages,
        verified: None,
    };
    let message = intent.message();
    let dry = node.deploy(upload.path(), &cli, &target.account, &message, None)?;
    let dry = operation::capture(dry, d, 64 * 1024)?;
    if !dry.status.success() || dry.truncated {
        return Err(Failed::new(
            "cloudflare_dry_run",
            "The pinned cf deploy ./dist --no-provision --dry-run failed. Verify the static routing config and assets limits.",
        ));
    }
    report.stage = "revalidate";
    let fresh = config::automation(Some(&p.root), host)?;
    if fresh.site != p.site
        || fresh.spec.deploy.environment != p.spec.deploy.environment
        || Target::resolve(&fresh)? != target
        || fingerprint(
            site,
            &node,
            &target,
            &Pages::resolve(&fresh, &target)?,
            d,
            false,
        )?
        .0 != intent.fingerprint
        || tree(&upload.path().join("dist"), None, Tree::Dist, d)? != intent.dist_digest
        || target.observe(&token, d)? != intent.previous
    {
        return Err(plan::stale());
    }
    report.stage = "cloudflare_upload";
    let deploy = node.deploy(upload.path(), &cli, &target.account, &message, Some(&token))?;
    d.left()?;
    operation::save_receipt(&path, &intent)?;
    report.artifact("deployment", &path);
    // cf 1.1.0 prints `Current Version ID:` on a completed upload. A lost reply
    // must still match the unique version annotation via the authenticated API.
    let reply = operation::capture(deploy, d, 128 * 1024);
    let returned = reply.as_ref().ok().and_then(|r| returned_id(&r.stdout));
    report.stage = "verify_upload";
    let current = target.observe(&token, d).map_err(|_| plan::unresolved())?;
    if !intent.proves(&current, returned) {
        return Err(plan::unresolved());
    }
    report.result.state = "UPLOADED";
    report.result.deployment_id = current.deployment_id.clone();
    report.result.version_id = current.version_id.clone();
    intent.verified = Some(current.clone());
    operation::save_receipt(&path, &intent)?;
    verify_live(&target, &current, &intent.pages, report, d)
}

fn staging(host: &BuildHost, p: &AutomationProject) -> Outcome<tempfile::TempDir> {
    Ok(tempfile::tempdir_in(plan::dir(host, &p.root, "deploy")?)?)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    schema_version: u8,
    approval_digest: String,
    fingerprint: String,
    dist_digest: String,
    target_digest: String,
    previous: State,
    pages: Vec<Page>,
    verified: Option<State>,
}
impl Intent {
    fn message(&self) -> String {
        format!("biner:{}:{}", self.approval_digest, self.dist_digest)
    }
    fn proves(&self, now: &State, returned: Option<&str>) -> bool {
        now.version_id.is_some()
            && now.deployment_id.is_some()
            && now.worker_id.is_some()
            && now.version_id != self.previous.version_id
            && now.deployment_id != self.previous.deployment_id
            && (self.previous.worker_id.is_none() || self.previous.worker_id == now.worker_id)
            && (self.previous.domain_id.is_none() || self.previous.domain_id == now.domain_id)
            && self.verified.as_ref().is_none_or(|v| {
                v.worker_id == now.worker_id
                    && v.deployment_id == now.deployment_id
                    && v.version_id == now.version_id
                    && (v.domain_id.is_none() || v.domain_id == now.domain_id)
            })
            && returned.is_none_or(|id| now.version_id.as_deref() == Some(id))
            && now.message_sha256.as_deref() == Some(plan::hash(self.message().as_bytes()).as_str())
    }
}
fn returned_id(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok()?.lines().find_map(|line| {
        line.split_once("Current Version ID:")
            .map(|(_, v)| v.trim())
            .filter(|v| cloudflare::uuid(v))
    })
}

fn built(report: &mut Report<ResultFields>, output: &Output) {
    report.result.state = "BUILT";
    report.result.dist_sha256 = Some(output.digest.clone());
    report
        .text
        .push(format!("Validated static output: sha256:{}", output.digest));
}

// Registry archives validated against their published SHA-512 SRI. Each pin is
// SHA-256 over sorted (relative UTF-8 path, NUL, raw SHA-256 of file) tuples.
// Only this runtime closure is copied for `cf deploy`; no .bin shim or app module.
const RUNTIME: [(&str, &str, &str); 4] = [
    (
        "cf",
        "1.1.0",
        "f466596482c33c52d14e3a1e936e007019b6b77280a7dd13e0d1b7e65f6a298a",
    ),
    (
        "@cloudflare/config",
        "1.1.1",
        "5c430d857ffe9c9cc089d95adb33bd8680c256de7f8ae78a3f443521041dca70",
    ),
    (
        "@cloudflare/build-output-utils",
        "1.0.2",
        "b6202d634b087edf5b95c0808cb21010c2c2443cd3f24897b0f13c2cc623caa5",
    ),
    (
        "@cloudflare/config/node_modules/zod",
        "4.6.6",
        "db46a4d7204c9de4701f51791c62271afeaa809e1d44902f772b9fb174253987",
    ),
];

fn dependency_error() -> Failed {
    Failed::blocked(
        "website_dependencies",
        "Use one npm package-lock.json (v3), exact Astro 7.5.0 and cf 1.1.0, and run npm ci in the website before planning. Biner does not install dependencies.",
    )
}

fn parse_json(root: &Path, file: &Path) -> Outcome<Value> {
    serde_json::from_slice(&read(root, file, 4 * 1024 * 1024)?)
        .map_err(|_| Failed::new("website_json", "Fix invalid website package metadata."))
}

fn check_packages(site: &Path) -> Outcome {
    for other in [
        "yarn.lock",
        "pnpm-lock.yaml",
        "bun.lock",
        "bun.lockb",
        "npm-shrinkwrap.json",
        "deno.lock",
    ] {
        if site.join(other).try_exists()? {
            return Err(dependency_error());
        }
    }
    if !site.join("package-lock.json").try_exists()?
        || !site.join("node_modules/.package-lock.json").try_exists()?
    {
        return Err(dependency_error());
    }
    let package = parse_json(site, &site.join("package.json"))?;
    let lock = parse_json(site, &site.join("package-lock.json"))?;
    let installed = parse_json(site, &site.join("node_modules/.package-lock.json"))?;
    let root = &lock["packages"][""];
    if package["scripts"]["build"] != "astro build"
        || !package["workspaces"].is_null()
        || !package["scripts"]["prebuild"].is_null()
        || !package["scripts"]["postbuild"].is_null()
        || package["packageManager"]
            .as_str()
            .is_some_and(|v| !v.starts_with("npm@"))
        || package["dependencies"]["astro"] != "7.5.0"
        || package["devDependencies"]["cf"] != "1.1.0"
        || lock["lockfileVersion"] != 3
        || installed["lockfileVersion"] != 3
        || [
            "dependencies",
            "devDependencies",
            "optionalDependencies",
            "engines",
            "name",
            "version",
        ]
        .iter()
        .any(|&k| package[k] != root[k])
    {
        return Err(dependency_error());
    }
    let vendors = installed["packages"]
        .as_object()
        .ok_or_else(dependency_error)?;
    for (key, actual) in vendors {
        let spec = &lock["packages"][key];
        if !key.starts_with("node_modules/")
            || key.split('/').any(|s| matches!(s, "" | "." | ".."))
            || !spec["resolved"]
                .as_str()
                .is_some_and(|s| s.starts_with("https://registry.npmjs.org/"))
            || !spec["integrity"]
                .as_str()
                .is_some_and(|s| s.starts_with("sha512-"))
            || actual["integrity"] != spec["integrity"]
            || actual["version"] != spec["version"]
            || actual["resolved"] != spec["resolved"]
        {
            return Err(dependency_error());
        }
    }
    for (name, expected) in RUNTIME
        .iter()
        .map(|&(n, v, _)| (n, v))
        .chain([("astro", "7.5.0")])
    {
        let key = format!("node_modules/{name}");
        if vendors.get(&key).is_none_or(|v| v["version"] != expected)
            || parse_json(site, &site.join(&key).join("package.json"))?["version"] != expected
        {
            return Err(dependency_error());
        }
    }
    Ok(())
}

fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.');
    let v = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(v)
}

fn engine(s: &str, node: [u32; 3]) -> bool {
    s.split("||").map(str::trim).any(|range| {
        if let Some(v) = range.strip_prefix(">=").and_then(version) {
            node >= v
        } else if let Some(v) = range.strip_prefix('^').and_then(version) {
            node[0] == v[0] && node >= v
        } else {
            version(range) == Some(node)
        }
    })
}

#[derive(Serialize, PartialEq)]
struct Snapshot {
    source: String,
    modules: String,
}
impl Snapshot {
    fn capture(site: &Path, stage: Option<&Path>, d: Deadline) -> Outcome<Self> {
        let source = tree(site, stage, Tree::Source, d)?;
        let modules = tree(
            &site.join("node_modules"),
            stage.map(|dir| dir.join("node_modules")).as_deref(),
            Tree::Modules,
            d,
        )?;
        Ok(Self { source, modules })
    }
}

fn fingerprint(
    site: &Path,
    node: &Node,
    target: &Target,
    policy: &Pages<'_>,
    d: Deadline,
    build_only: bool,
) -> Outcome<(String, Snapshot)> {
    check_packages(site)?;
    let pkg = parse_json(site, &site.join("package.json"))?;
    let v = version(&node.version).ok_or_else(dependency_error)?;
    if !engine(">=22.23.4", v)
        || pkg["engines"]["node"]
            .as_str()
            .is_some_and(|s| !engine(s, v))
        || (!build_only && !engine("^22.23.0 || ^24.22.0 || ^26.12.0", v))
    {
        return Err(Failed::blocked(
            "website_node_engine",
            "Select Node matching the site and Astro (>=22.23.4), plus cf 1.1.0 for deployment (^22.23.0 || ^24.22.0 || ^26.12.0).",
        ));
    }
    let snapshot = Snapshot::capture(site, None, d)?;
    let id = plan::digest(&(
        "astro-production-v1",
        site,
        target,
        policy,
        &node.version,
        &node.npm_version,
        &snapshot,
    ))?;
    Ok((id, snapshot))
}

#[derive(PartialEq, Clone, Copy)]
enum Tree {
    Source,
    Modules,
    Runtime,
    Dist,
}

fn unsafe_site() -> Failed {
    Failed::new(
        "unsafe_website",
        "Use owned regular website files without links, secrets, executable deployment hooks or oversized assets.",
    )
}

fn secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with(".env")
        || name.starts_with(".dev.vars")
        || name.starts_with("biner.")
        || matches!(
            name.as_str(),
            ".npmrc" | ".netrc" | "credentials" | "secrets" | "id_rsa" | "id_ed25519"
        )
        || [
            ".pem",
            ".key",
            ".p8",
            ".p12",
            ".mobileprovision",
            ".jks",
            ".env",
            ".xcconfig",
            ".sqlite",
            ".cer",
        ]
        .iter()
        .any(|s| name.ends_with(s))
}

fn ignore(kind: Tree, first: bool, name: &str) -> Outcome<bool> {
    Ok(match kind {
        Tree::Source => {
            secret(name)
                || matches!(
                    name,
                    ".git"
                        | ".asc"
                        | ".cloudflare"
                        | ".wrangler"
                        | ".astro"
                        | ".cache"
                        | ".DS_Store"
                        | "node_modules"
                )
                || first
                    && matches!(
                        name,
                        "dist" | "coverage" | ".gitignore" | ".idea" | ".vscode"
                    )
        }
        Tree::Modules => {
            secret(name)
                || matches!(
                    name,
                    ".bin" | ".cache" | ".vite" | ".vite-temp" | ".astro" | ".DS_Store"
                )
        }
        Tree::Runtime => first && name == "node_modules",
        Tree::Dist => {
            if name.starts_with('.') && name != ".well-known"
                || secret(name)
                || matches!(
                    name,
                    "_worker.js"
                        | "functions"
                        | "_routes.json"
                        | "_redirects"
                        | "package.json"
                        | "package-lock.json"
                        | "node_modules"
                        | "cloudflare.config.ts"
                        | "tsconfig.json"
                )
                || name.ends_with(".map")
            {
                return Err(unsafe_site());
            }
            false
        }
    })
}

// Sort full paths, not directory prefixes, so the runtime pins can be independently
// reproduced from registry tarballs. Never traverse npm's executable symlinks.
fn tree(root: &Path, destination: Option<&Path>, kind: Tree, d: Deadline) -> Outcome<String> {
    let mut pending = vec![PathBuf::new()];
    let mut files = BTreeMap::new();
    let mut entries = 0;
    let mut bytes = 0;
    while let Some(relative) = pending.pop() {
        d.left()?;
        let dir = root.join(&relative);
        let meta = dir.symlink_metadata()?;
        if !meta.is_dir()
            || meta.mode() & 0o022 != 0
            || meta.uid() != unsafe { libc::geteuid() }
            || relative.components().count() > 40
        {
            return Err(unsafe_site());
        }
        for e in fs::read_dir(dir)? {
            let e = e?;
            entries += 1;
            if entries > 100_000 {
                return Err(unsafe_site());
            }
            let filename = e.file_name();
            let name = filename
                .to_str()
                .filter(|s| !s.chars().any(char::is_control))
                .ok_or_else(unsafe_site)?;
            if ignore(kind, relative.as_os_str().is_empty(), name)? {
                continue;
            }
            let path = relative.join(name);
            let ft = e.file_type()?;
            if ft.is_dir() {
                pending.push(path);
            } else if ft.is_file() {
                let m = e.metadata()?;
                bytes += m.len();
                if bytes > 2 * 1024 * 1024 * 1024
                    || m.len() > 512 * 1024 * 1024
                    || kind == Tree::Dist && m.len() > 25 * 1024 * 1024
                {
                    return Err(unsafe_site());
                }
                files.insert(path.into_os_string(), m.mode());
            } else {
                return Err(unsafe_site());
            }
        }
    }
    let mut sha = Sha256::new();
    for (relative, mode) in files {
        d.left()?;
        sha.update(relative.as_encoded_bytes());
        sha.update([0]);
        if kind != Tree::Runtime {
            sha.update((mode & 0o777).to_be_bytes());
        }
        let file = root.join(&relative);
        if kind == Tree::Runtime {
            // Hash the exact bytes copied, not a second read of project-owned JS.
            let bytes = read(root, &file, 32 * 1024 * 1024)?;
            sha.update(Sha256::digest(&bytes));
            if let Some(to) = destination {
                let out = to.join(relative);
                fs::create_dir_all(out.parent().unwrap())?;
                fs::write(out, bytes)?;
            }
        } else if kind == Tree::Dist
            && matches!(
                file.extension().and_then(|x| x.to_str()),
                Some(
                    "html" | "css" | "js" | "mjs" | "json" | "txt" | "xml" | "svg" | "yaml" | "yml"
                ) | None
            )
        {
            let bytes = read(root, &file, 25 * 1024 * 1024)?;
            sha.update(plan::hash(&bytes));
            let text = std::str::from_utf8(&bytes).map_err(|_| unsafe_site())?;
            if [
                "PRIVATE KEY-----",
                "CLOUDFLARE_API_TOKEN",
                "SENTRY_AUTH_TOKEN",
                "POSTHOG_PERSONAL_API_KEY",
                "RC_API_KEY",
                "Authorization: Bearer ",
                "_authToken=",
            ]
            .iter()
            .any(|s| text.contains(s))
            {
                return Err(unsafe_site());
            }
        } else if let Some(to) = destination {
            operation::owned_path(root, &file, false)?;
            let out = to.join(relative);
            fs::create_dir_all(out.parent().unwrap())?;
            fs::copy(file, &out)?;
            sha.update(archive_fs::digest_file(&out, d)?);
        } else {
            sha.update(archive_fs::digest_file(&file, d)?);
        }
    }
    Ok(archive_fs::hex(&sha.finalize()))
}

fn stage_cli(site: &Path, stage: &Path, target: &Target, d: Deadline) -> Outcome<PathBuf> {
    let modules = stage.join("node_modules");
    for (name, _, pin) in RUNTIME {
        let package = site.join("node_modules").join(name);
        operation::owned_path(site, &package, true)?;
        if tree(&package, Some(&modules.join(name)), Tree::Runtime, d)? != pin {
            return Err(Failed::blocked(
                "cf_integrity",
                "The project cf 1.1.0 runtime does not match the verified public npm packages. Restore locked dependencies with npm ci.",
            ));
        }
    }
    let literal =
        serde_json::to_string(&json!({"worker":target.worker})).map_err(|_| unsafe_site())?;
    fs::write(
        stage.join("cloudflare.config.ts"),
        format!(
            "import {{ defineConfig }} from \"cf/config\";\nexport default defineConfig({literal});\n"
        ),
    )?;
    Ok(modules.join("cf/bin/cf"))
}

struct Node {
    exe: PathBuf,
    npm: PathBuf,
    version: String,
    npm_version: String,
}

fn node_error() -> Failed {
    Failed::blocked(
        "website_tools",
        "Select trusted Node and npm executables outside the application, with npm >=9.6.5 and a compatible Node engine.",
    )
}

impl Node {
    fn resolve(root: &Path, d: Deadline) -> Outcome<Self> {
        let mut tools = Tools::new(Some(root));
        let exe = tools.resolve("node").ok_or_else(node_error)?.to_owned();
        let npm = tools.resolve("npm").ok_or_else(node_error)?.to_owned();
        let npm_root = npm.parent().and_then(Path::parent).ok_or_else(node_error)?;
        if !npm.ends_with("bin/npm-cli.js") || npm_root.starts_with(root) {
            return Err(node_error());
        }
        let manifest = npm_root.join("package.json");
        let meta = manifest.symlink_metadata()?;
        if !meta.is_file() || meta.len() > 1024 * 1024 || meta.mode() & 0o022 != 0 {
            return Err(node_error());
        }
        let pkg: Value = serde_json::from_slice(&fs::read(manifest)?).map_err(|_| node_error())?;
        let npm_version = pkg["version"]
            .as_str()
            .filter(|s| version(s).is_some_and(|v| v >= [9, 6, 5]))
            .ok_or_else(node_error)?
            .to_owned();
        if pkg["name"] != "npm" {
            return Err(node_error());
        }
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command
            .env_clear()
            .current_dir(process::EMPTY)
            .args([
                "-p",
                "(version 1)(allow default)(deny network*)(deny file-write*)",
            ])
            .arg(&exe)
            .arg("--version");
        let out = operation::capture(command, d.capped(Duration::from_secs(5)), 128)?;
        let version = std::str::from_utf8(&out.stdout)
            .ok()
            .and_then(|s| s.trim().strip_prefix('v'))
            .filter(|s| out.status.success() && !out.truncated && version(s).is_some())
            .ok_or_else(node_error)?
            .to_owned();
        Ok(Self {
            exe,
            npm,
            version,
            npm_version,
        })
    }

    fn command(&self, dir: &Path, cli: &Path, upload: bool) -> Outcome<Command> {
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        let dir = dir.canonicalize()?;
        let home = dir.join("home");
        fs::create_dir_all(&home)?;
        let node_bin = self.exe.parent().ok_or_else(node_error)?;
        let prefix = node_bin.parent().ok_or_else(node_error)?;
        let npm = self
            .npm
            .parent()
            .and_then(Path::parent)
            .ok_or_else(node_error)?;
        let path = std::env::join_paths(
            std::iter::once(node_bin.to_path_buf())
                .chain(std::env::split_paths(process::SYSTEM_PATH)),
        )
        .map_err(|_| node_error())?;
        let mut policy = String::from(
            r#"(version 1)(allow default)
            (deny file-write* (require-all (require-not (subpath (param "WORK"))) (require-not (literal "/dev/null"))))
            (deny file-read-data (require-all (require-not (literal "/"))
                (require-not (subpath (param "WORK"))) (require-not (subpath (param "NODE")))
                (require-not (subpath (param "NPM"))) (require-not (subpath "/usr")) (require-not (subpath "/bin"))
                (require-not (subpath "/System")) (require-not (subpath "/dev")) (require-not (subpath "/private/etc"))
                (require-not (subpath "/Library/Apple")) (require-not (subpath "/private/var/db"))))"#,
        );
        if !upload {
            policy.push_str("(deny network*)");
        }
        for (key, p) in [("WORK", dir.as_path()), ("NODE", prefix), ("NPM", npm)] {
            if p == Path::new("/") {
                return Err(node_error());
            }
            cmd.arg("-D")
                .arg(format!("{key}={}", p.to_str().ok_or_else(node_error)?));
        }
        cmd.arg("-p").arg(policy).arg(&self.exe).arg(cli);
        cmd.current_dir(&dir)
            .env_clear()
            .env("PATH", path)
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .env("CI", "1")
            .env("NO_COLOR", "1")
            .env("LANG", "en_US.UTF-8");
        Ok(cmd)
    }

    fn build(&self, dir: &Path) -> Outcome<Command> {
        let mut cmd = self.command(dir, &self.npm, false)?;
        cmd.args(["run", "build", "--ignore-scripts"])
            .env("ASTRO_TELEMETRY_DISABLED", "1")
            .env("npm_config_offline", "true")
            .env("npm_config_update_notifier", "false")
            .env("npm_config_userconfig", "/dev/null")
            .env("npm_config_globalconfig", dir.join("home/npmrc"));
        Ok(cmd)
    }

    fn deploy(
        &self,
        dir: &Path,
        cli: &Path,
        account: &str,
        message: &str,
        token: Option<&str>,
    ) -> Outcome<Command> {
        let mut cmd = self.command(dir, cli, token.is_some())?;
        cmd.args(["deploy", "./dist", "--no-provision", "--message", message]);
        if let Some(token) = token {
            cmd.env("CLOUDFLARE_ACCOUNT_ID", account)
                .env("CLOUDFLARE_API_TOKEN", token);
        } else {
            cmd.arg("--dry-run");
        }
        Ok(cmd)
    }
}

fn build_site(
    site: &Path,
    dir: &Path,
    node: &Node,
    policy: &Pages<'_>,
    snapshot: &Snapshot,
    d: Deadline,
) -> Outcome<Output> {
    if Snapshot::capture(site, Some(dir), d)? != *snapshot {
        return Err(plan::stale());
    }
    let modules = dir.join("node_modules");
    fs::create_dir(modules.join(".bin"))?;
    symlink("../astro/bin/astro.mjs", modules.join(".bin/astro"))?;
    let run = operation::capture(node.build(dir)?, d, 128 * 1024)?;
    if !run.status.success() || run.truncated {
        return Err(Failed::new(
            "astro_build",
            "npm run build failed or produced excessive output. Check the locked, offline static build without account variables.",
        ));
    }
    policy.validate(&dir.join("dist"), d)
}

#[derive(Serialize)]
struct Pages<'a> {
    base: String,
    brand: &'a str,
    contact: &'a str,
    eula: Option<&'a str>,
}

#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
struct Page {
    path: String,
    sha256: String,
    status: u16,
}

struct Output {
    digest: String,
    pages: Vec<Page>,
}

fn pages_error() -> Failed {
    Failed::blocked(
        "website_content",
        "Provide branded landing, privacy, support and 404 pages with the exact production canonicals, working local links, public contact and approved EULA when applicable.",
    )
}

fn route(s: &str) -> bool {
    s.starts_with('/')
        && !s.contains("//")
        && !s.split('/').any(|p| matches!(p, "." | ".."))
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b))
}

fn valid_https(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    cloudflare::hostname(rest.split('/').next().unwrap_or_default())
        && !rest
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'\\')
}

// Read only quoted static attributes and skip non-rendered markup. Astro's static
// output is HTML rather than XML (e.g. void tags and raw script text).
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut tail = tag;
    while !tail.is_empty() {
        tail = tail.trim_start();
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(tail.len());
        let key = &tail[..end];
        if key.is_empty() {
            return None;
        }
        tail = tail[end..].trim_start();
        if let Some(next) = tail.strip_prefix('=') {
            tail = next.trim_start();
            if tail.starts_with(['\'', '"']) {
                let (value, rest) = tail[1..].split_once(tail.as_bytes()[0] as char)?;
                if key.eq_ignore_ascii_case(name) {
                    return Some(value);
                }
                tail = rest;
            } else {
                tail = tail.split_once(char::is_whitespace).map_or("", |(_, r)| r);
            }
        }
    }
    None
}

#[derive(Default)]
struct Markup<'a> {
    title: Option<&'a str>,
    canonical: Option<&'a str>,
    links: Vec<&'a str>,
    body: bool,
    heading: bool,
}

fn markup(mut text: &str) -> Outcome<Markup<'_>> {
    let mut info = Markup::default();
    while let Some((_, tail)) = text.split_once('<') {
        if let Some(comment) = tail.strip_prefix("!--") {
            text = comment.split_once("-->").ok_or_else(pages_error)?.1;
            continue;
        }
        let (tag, rest) = tail.split_once('>').ok_or_else(pages_error)?;
        text = rest;
        let (kind, attrs) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        match kind {
            "script" | "style" | "template" => {
                text = text
                    .split_once(match kind {
                        "style" => "</style>",
                        "script" => "</script>",
                        _ => "</template>",
                    })
                    .ok_or_else(pages_error)?
                    .1;
            }
            "title" if !info.body => {
                let (title, rest) = text.split_once("</title>").ok_or_else(pages_error)?;
                info.title = Some(title);
                text = rest;
            }
            "body" => info.body = true,
            "h1" => info.heading = true,
            "a" | "link" => {
                let Some(link) = attribute(attrs, "href") else {
                    continue;
                };
                if kind == "link" && attribute(attrs, "rel") == Some("canonical") {
                    if info.canonical.replace(link).is_some() {
                        return Err(pages_error());
                    }
                } else if kind == "a" {
                    info.links.push(link);
                }
            }
            _ => (),
        }
    }
    Ok(info)
}

impl<'a> Pages<'a> {
    fn resolve(p: &'a AutomationProject, target: &Target) -> Outcome<Self> {
        let brand = p
            .app
            .name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(pages_error)?;
        let contact = p
            .app
            .public_contact_email
            .as_deref()
            .filter(|s| {
                s.split_once('@')
                    .is_some_and(|(name, host)| !name.is_empty() && cloudflare::hostname(host))
            })
            .ok_or_else(pages_error)?;
        let eula = p.spec.metadata.eula_url.as_deref();
        if eula.is_some_and(|s| !valid_https(s)) {
            return Err(pages_error());
        }
        Ok(Self {
            base: format!("https://{}", target.domain()),
            brand,
            contact,
            eula,
        })
    }

    fn validate(&self, dist: &Path, d: Deadline) -> Outcome<Output> {
        let digest = tree(dist, None, Tree::Dist, d)?;
        let pages = self.check(Some(dist), |path, status| {
            let file = if status == 404 {
                dist.join("404.html")
            } else {
                dist.join(&path[1..]).join("index.html")
            };
            if !file.try_exists()? {
                return Err(pages_error());
            }
            read(dist, &file, 2 * 1024 * 1024)
        })?;
        Ok(Output { digest, pages })
    }

    fn check(
        &self,
        dist: Option<&Path>,
        mut get: impl FnMut(&str, u16) -> Outcome<Vec<u8>>,
    ) -> Outcome<Vec<Page>> {
        let mut pages = Vec::new();
        let mut paths = vec!["/", "/privacy/", "/support/"];
        if let Some(path) = self
            .eula
            .and_then(|s| s.strip_prefix(&self.base))
            .filter(|p| p.starts_with('/'))
        {
            if !route(path) || !path.ends_with('/') || paths.contains(&path) {
                return Err(pages_error());
            }
            paths.push(path);
        }
        for path in paths.into_iter().chain(["/biner-not-found-check/"]) {
            let missing = path == "/biner-not-found-check/";
            let status = if missing { 404 } else { 200 };
            let bytes = get(path, status)?;
            let html = std::str::from_utf8(&bytes).map_err(|_| pages_error())?;
            let info = markup(html)?;
            if !info.body
                || !info.heading
                || !info
                    .title
                    .is_some_and(|title| title.to_lowercase().contains(&self.brand.to_lowercase()))
                || !missing && info.canonical != Some(format!("{}{path}", self.base).as_str())
            {
                return Err(pages_error());
            }
            let mut contact = false;
            let mut privacy = false;
            let mut support = false;
            let mut eula = false;
            for link in info.links {
                let link_base = link.split(['?', '#']).next().unwrap_or("");
                if link_base.is_empty() {
                    continue;
                }
                if let Some(mail) = link_base.strip_prefix("mailto:") {
                    if mail != self.contact {
                        return Err(pages_error());
                    }
                    contact = true;
                    continue;
                }
                if Some(link) == self.eula {
                    eula = true;
                }
                let local = link_base
                    .strip_prefix(&self.base)
                    .filter(|p| p.starts_with('/'))
                    .unwrap_or(link_base);
                if let Some(relative) = local.strip_prefix('/') {
                    if !route(local) {
                        return Err(pages_error());
                    }
                    if let Some(dist) = dist {
                        let mut input = dist.join(relative);
                        if local.ends_with('/') {
                            input.push("index.html");
                        }
                        if !input.is_file() {
                            return Err(pages_error());
                        }
                    }
                    privacy |= local == "/privacy/";
                    support |= local == "/support/";
                } else if !valid_https(link) {
                    return Err(pages_error());
                }
            }
            if path == "/" && (!privacy || !support || self.eula.is_some() && !eula)
                || path == "/support/" && !contact
            {
                return Err(pages_error());
            }
            pages.push(Page {
                path: path.into(),
                sha256: plan::hash(&bytes),
                status,
            });
        }
        Ok(pages)
    }
}

fn pending() -> Failed {
    Failed::blocked(
        "pending_domain",
        "The deployment is not yet verified live. Check DNS, TLS and public routing, then retry with the same inputs; Biner will recheck without uploading again.",
    )
}

pub(crate) fn public_status(
    p: &AutomationProject,
    target: &Target,
    d: Deadline,
) -> Outcome<Vec<String>> {
    let pages = Pages::resolve(p, target)?.check(None, |path, status| {
        let (response, bytes) = public_get(target.domain(), path, d)?;
        if !html_status(&response, status) {
            return Err(pending());
        }
        Ok(bytes)
    })?;
    Ok(pages.into_iter().map(|p| p.path).collect())
}

fn public_get(domain: &str, path: &str, d: Deadline) -> Outcome<(String, Vec<u8>)> {
    if !route(path) || !cloudflare::hostname(domain) {
        return Err(plan::unresolved());
    }
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.env_clear()
        .current_dir(process::EMPTY)
        .args([
            "-q",
            "--silent",
            "--globoff",
            "--proto",
            "=https",
            "--noproxy",
            "*",
            "--max-filesize",
            "2097152",
            "--write-out",
            "\\n%{response_code} %{content_type}",
        ])
        .arg(format!("https://{domain}{path}"));
    let mut out = operation::capture(
        cmd,
        d.capped(Duration::from_secs(15)),
        2 * 1024 * 1024 + 256,
    )?;
    if !out.status.success() || out.truncated {
        return Err(pending());
    }
    let Some(index) = out.stdout.iter().rposition(|b| *b == b'\n') else {
        return Err(pending());
    };
    let status = std::str::from_utf8(&out.stdout[index + 1..])
        .unwrap_or_default()
        .to_owned();
    out.stdout.truncate(index);
    Ok((status, out.stdout))
}
fn html_status(response: &str, status: u16) -> bool {
    response.split(';').next() == Some(format!("{status} text/html").as_str())
}
fn matches_page(page: &Page, status: &str, body: &[u8]) -> bool {
    html_status(status, page.status) && plan::hash(body) == page.sha256
}

fn verify_live(
    target: &Target,
    state: &State,
    pages: &[Page],
    report: &mut Report<ResultFields>,
    d: Deadline,
) -> Outcome {
    report.stage = "verify_https";
    report.result.state = "PENDING_DOMAIN";
    if state.domain_id.is_none() {
        return Err(pending());
    }
    verify_pages(pages, &mut report.result.verified_routes, |page| {
        let (status, bytes) = public_get(target.domain(), &page.path, d)?;
        Ok(matches_page(page, &status, &bytes))
    })?;
    report.result.state = "LIVE_VERIFIED";
    report.text.push(format!(
        "Verified production HTTPS content and 404 handling at https://{}/",
        target.domain()
    ));
    Ok(())
}

fn verify_pages(
    pages: &[Page],
    observed: &mut Vec<String>,
    mut fetch: impl FnMut(&Page) -> Outcome<bool>,
) -> Outcome {
    if !(4..=5).contains(&pages.len())
        || ["/", "/privacy/", "/support/", "/biner-not-found-check/"]
            .iter()
            .any(|path| {
                !pages.iter().any(|p| {
                    p.path == *path
                        && p.status
                            == if path == &"/biner-not-found-check/" {
                                404
                            } else {
                                200
                            }
                })
            })
    {
        return Err(plan::unresolved());
    }
    for page in pages {
        if !fetch(page)? {
            return Err(pending());
        }
        observed.push(page.path.clone());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn deadline() -> Deadline {
        Deadline(Instant::now() + Duration::from_secs(10))
    }

    fn policy() -> Pages<'static> {
        Pages {
            base: "https://orchard.example.org".into(),
            brand: "Orchard",
            contact: "mail@example.org",
            eula: Some("https://example.org/terms/"),
        }
    }

    fn pages(root: &Path) {
        for (path, file) in [
            ("/", "index.html"),
            ("/privacy/", "privacy/index.html"),
            ("/support/", "support/index.html"),
            ("/404/", "404.html"),
        ] {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file,format!(r#"<html><head><title>Orchard</title><link href="https://orchard.example.org{path}" rel="canonical"></head>
                <body><h1>Orchard</h1><a href="/privacy/">Privacy</a><a href="/support/">Support</a>
                <a href="mailto:mail@example.org?subject=Help">Contact</a><a href="https://example.org/terms/">License</a></body></html>"#)).unwrap();
        }
    }

    #[test]
    fn verify_exact_public_replies_and_pending_dns() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        pages(dir);
        let output = policy().validate(dir, deadline()).unwrap();
        let all = &output.pages;
        let mut observed = Vec::new();
        verify_pages(all, &mut observed, |p| {
            let path = if p.status == 404 {
                dir.join("404.html")
            } else {
                dir.join(&p.path[1..]).join("index.html")
            };
            let body = fs::read(path)?;
            assert!(!matches_page(p, "301 text/html", &body));
            Ok(matches_page(
                p,
                &format!("{} text/html; charset=utf-8", p.status),
                &body,
            ))
        })
        .unwrap();
        assert_eq!(
            observed,
            ["/", "/privacy/", "/support/", "/biner-not-found-check/"]
        );
        observed.clear();
        assert_eq!(
            verify_pages(all, &mut observed, |_| Ok(false))
                .unwrap_err()
                .code,
            "pending_domain"
        );
        assert!(!matches_page(&all[0], "200 text/html", b"other deployment"));
        assert_eq!(
            verify_pages(&[], &mut observed, |_| Ok(true))
                .unwrap_err()
                .code,
            "mutation_unresolved"
        );
    }

    #[test]
    fn fail_closed_on_missing_content_secrets_or_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        pages(dir);
        let blocked = || policy().validate(dir, deadline()).is_err();
        let mut wrong = policy();
        wrong.eula = Some("https://example.org/other/");
        assert!(wrong.validate(dir, deadline()).is_err());
        wrong = policy();
        wrong.brand = "Other";
        assert!(wrong.validate(dir, deadline()).is_err());
        wrong = policy();
        wrong.contact = "elsewhere@example.org";
        assert!(wrong.validate(dir, deadline()).is_err());
        fs::write(dir.join(".env"), b"private").unwrap();
        assert!(blocked());
        fs::remove_file(dir.join(".env")).unwrap();
        fs::remove_file(dir.join("privacy/index.html")).unwrap();
        assert!(blocked());
        symlink("../index.html", dir.join("privacy/index.html")).unwrap();
        assert!(blocked());
        assert!(!route("/../wrong"));
        assert!(!route("//elsewhere/"));
    }

    #[test]
    fn bind_source_not_old_dist_or_dotenv() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let digest = || tree(dir, None, Tree::Source, deadline()).unwrap();
        fs::write(dir.join("astro.config.mjs"), "original").unwrap();
        let original = digest();
        pages(&dir.join("dist"));
        fs::write(dir.join(".env.production"), "account").unwrap();
        assert_eq!(digest(), original);
        fs::write(dir.join("astro.config.mjs"), "changed").unwrap();
        assert_ne!(digest(), original);
    }

    #[test]
    fn verify_worker_version_and_ambiguous_upload_by_annotation() {
        let mut intent = Intent {
            schema_version: 1,
            approval_digest: "a".repeat(64),
            fingerprint: "b".repeat(64),
            dist_digest: "c".repeat(64),
            target_digest: "d".repeat(64),
            previous: State::default(),
            pages: vec![],
            verified: None,
        };
        let id = "12345678-0000-1234-1234-1234567890ab";
        let reply = format!("Current Version ID: {id}\n");
        let mut now = State {
            worker_id: Some("e".repeat(32)),
            version_id: Some(id.into()),
            deployment_id: Some("87654321-0000-1234-1234-1234567890ab".into()),
            ..State::default()
        };
        assert!(!intent.proves(&now, None));
        now.message_sha256 = Some(plan::hash(intent.message().as_bytes()));
        assert!(intent.proves(&now, None));
        assert!(intent.proves(&now, returned_id(reply.as_bytes())));
        assert!(!intent.proves(&now, Some("other")));
        intent.verified = Some(now.clone());
        now.deployment_id = Some("other".into());
        assert!(!intent.proves(&now, None));
    }

    #[test]
    fn only_compatible_node_and_pinned_cli() {
        let cf = "^22.23.0 || ^24.22.0 || ^26.12.0";
        assert!(!engine(cf, [24, 14, 0]));
        assert!(engine(cf, [24, 22, 0]));
        assert!(engine(">=22.23.4", [24, 14, 0]));
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join("node_modules/cf");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package.json"), r#"{"version":"1.1.0"}"#).unwrap();
        fs::write(dir.join("bin"), "untrusted").unwrap();
        assert_ne!(
            tree(&dir, None, Tree::Runtime, deadline()).unwrap(),
            RUNTIME[0].2
        );
        fs::write(root.join("yarn.lock"), "").unwrap();
        assert_eq!(
            check_packages(root).unwrap_err().code,
            "website_dependencies"
        );
    }

    #[test]
    fn scoped_cf_deploy_never_passes_token_to_dry_run_or_argv() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let node = Node {
            exe: dir.join("tools/bin/node"),
            npm: dir.join("tools/bin/npm-cli.js"),
            version: "24.22.0".into(),
            npm_version: "11.9.0".into(),
        };
        let cli = dir.join("node_modules/cf/bin/cf");
        for token in [None, Some("PRIVATE_SENTINEL")] {
            let cmd = node
                .deploy(&dir, &cli, "123", "biner:approval:dist", token)
                .unwrap();
            assert_eq!(cmd.get_current_dir(), Some(dir.as_path()));
            let args = cmd
                .get_args()
                .map(|a| a.to_str().unwrap())
                .collect::<Vec<_>>();
            let mut tail = vec![
                cli.to_str().unwrap(),
                "deploy",
                "./dist",
                "--no-provision",
                "--message",
                "biner:approval:dist",
            ];
            if token.is_none() {
                tail.push("--dry-run");
            }
            assert!(args.ends_with(&tail));
            assert!(!args.iter().any(|s| s.contains("PRIVATE_SENTINEL")));
            let env = cmd
                .get_envs()
                .map(|(k, v)| (k.to_str().unwrap(), v.unwrap().to_str().unwrap()))
                .collect::<BTreeMap<_, _>>();
            assert_eq!(env.get("CLOUDFLARE_API_TOKEN").copied(), token);
            assert_eq!(
                env.get("CLOUDFLARE_ACCOUNT_ID").copied(),
                token.map(|_| "123")
            );
            assert!(!env.contains_key("NODE_OPTIONS"));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn offline_build_fixture_enforces_argv_environment_and_exit_status() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let bin = dir.join("tools/bin");
        fs::create_dir_all(&bin).unwrap();
        let node = Node {
            exe: bin.join("node"),
            npm: bin.join("npm-cli.js"),
            version: "24.22.0".into(),
            npm_version: "11.9.0".into(),
        };
        symlink("/bin/sh", &node.exe).unwrap();
        let site = dir.join("src");
        fs::create_dir_all(site.join("node_modules/astro/bin")).unwrap();
        fs::write(site.join("node_modules/astro/bin/astro.mjs"), "").unwrap();
        fs::write(site.join(".env"), "DO_NOT_COPY=1").unwrap();
        pages(&site.join("public"));
        fs::write(
            &node.npm,
            r#"set -eu
test "$*" = 'run build --ignore-scripts'
test "$npm_config_offline" = true
test "$ASTRO_TELEMETRY_DISABLED" = 1
test -z "${CLOUDFLARE_API_TOKEN:-}"
test "$HOME" = "$PWD/home"
test ! -e .env
test ! -e dist
/bin/cp -R public dist
"#,
        )
        .unwrap();
        let run = || {
            let stage = tempfile::tempdir_in(&dir).unwrap();
            let snapshot = Snapshot::capture(&site, None, deadline()).unwrap();
            build_site(&site, stage.path(), &node, &policy(), &snapshot, deadline())
        };
        assert_eq!(run().unwrap().pages[2].path, "/support/");
        fs::write(&node.npm, "exit 9").unwrap();
        assert!(matches!(run(),Err(e) if e.code=="astro_build"));
    }
}
