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
    fs,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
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
    let site = p
        .site
        .as_deref()
        .ok_or_else(|| Failed::blocked("astro_missing", "Declare one attached Astro website."))?;
    operation::owned_path(&p.root, site, true)?;
    let target = (!build_only).then(|| Target::resolve(p)).transpose()?;
    if let Some(target) = &target {
        report.result.domain = Some(target.domain().into());
        report.result.worker = Some(target.worker.name.clone());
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
    }
    let policy = Pages::resolve(p)?;
    let node = Node::resolve(&p.root, d)?;
    report.result.node = Some(node.version.clone());
    let Some(target) = target else {
        report.result.domain = policy.base.strip_prefix("https://").map(str::to_owned);
        let work = staging(host, p)?;
        // There is no remote approval to compare. Fingerprint the private
        // copy actually built, without reading the dependency tree twice.
        let (inputs, _) = fingerprint(site, &node, None, &policy, Some(work.path()), d)?;
        report.result.fingerprint = inputs;
        report.stage = "astro_build";
        let output = build_site(work.path(), &node, &policy, d)?;
        built(report, &output);
        return Ok(());
    };
    let target_digest = plan::digest(&target)?;
    report.result.target_sha256 = Some(target_digest.clone());
    let (inputs, snapshot) = fingerprint(site, &node, Some(&target), &policy, None, d)?;
    report.result.fingerprint = inputs.clone();
    if !execute && !remote.auth {
        return Err(Failed::blocked(
            "cloudflare_discovery",
            "Run deploy --plan --auth to compare the current production deployment and obtain a scoped approval digest.",
        ));
    }
    report.stage = "cloudflare_discovery";
    let discovery = crate::profile::phase("cloudflare.discovery");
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
    drop(discovery);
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
    if Snapshot::capture(site, Some(work.path()), d)? != snapshot {
        return Err(plan::stale());
    }
    let output = build_site(work.path(), &node, &policy, d)?;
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
            Some(&target),
            &Pages::resolve(&fresh)?,
            None,
            d,
        )?
        .0 != intent.fingerprint
        || tree(&upload.path().join("dist"), None, Tree::Dist, d)? != intent.dist_digest
        || target.observe(&token, d)? != intent.previous
    {
        return Err(plan::stale());
    }
    report.stage = "cloudflare_upload";
    let upload_phase = crate::profile::phase("cloudflare.upload");
    let deploy = node.deploy(upload.path(), &cli, &target.account, &message, Some(&token))?;
    d.left()?;
    operation::save_receipt(&path, &intent)?;
    report.artifact("deployment", &path);
    // cf 1.1.0 prints `Current Version ID:` on a completed upload. A lost reply
    // must still match the unique version annotation via the authenticated API.
    let reply = operation::capture(deploy, d, 128 * 1024);
    let returned = reply.as_ref().ok().and_then(|r| returned_id(&r.stdout));
    drop(upload_phase);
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
pub(crate) fn returned_id(bytes: &[u8]) -> Option<&str> {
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
        "Use npm with one v3 package-lock.json, exact Astro 7.5.0 and scripts.build = \"astro build\" without hooks. Restore the locked dependencies with npm ci. Biner does not install dependencies.",
    )
}

fn parse_json(root: &Path, file: &Path) -> Outcome<Value> {
    parse_package_json(&read(root, file, 4 * 1024 * 1024)?)
}

pub(crate) fn parse_package_json(bytes: &[u8]) -> Outcome<Value> {
    serde_json::from_slice::<PackageJson>(bytes)
        .map(|value| value.0)
        .map_err(|_| Failed::new("website_json", "Fix invalid website package metadata."))
}

// A duplicate key must not hide an alternate registry, pin, or build script.
struct PackageJson(Value);

impl<'de> Deserialize<'de> for PackageJson {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, SeqAccess, Visitor};
        struct Unique;
        impl<'de> Visitor<'de> for Unique {
            type Value = PackageJson;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON without duplicate object keys")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PackageJson, A::Error> {
                let mut out = serde_json::Map::new();
                while let Some((key, PackageJson(value))) =
                    map.next_entry::<String, PackageJson>()?
                {
                    if out.insert(key, value).is_some() {
                        return Err(A::Error::custom("duplicate object key"));
                    }
                }
                Ok(PackageJson(Value::Object(out)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<PackageJson, A::Error> {
                let mut array = Vec::new();
                while let Some(PackageJson(value)) = seq.next_element()? {
                    array.push(value);
                }
                Ok(PackageJson(Value::Array(array)))
            }
            fn visit_bool<E: Error>(self, v: bool) -> Result<PackageJson, E> {
                Ok(PackageJson(v.into()))
            }
            fn visit_i64<E: Error>(self, v: i64) -> Result<PackageJson, E> {
                Ok(PackageJson(v.into()))
            }
            fn visit_u64<E: Error>(self, v: u64) -> Result<PackageJson, E> {
                Ok(PackageJson(v.into()))
            }
            fn visit_f64<E: Error>(self, v: f64) -> Result<PackageJson, E> {
                Ok(PackageJson(v.into()))
            }
            fn visit_str<E: Error>(self, v: &str) -> Result<PackageJson, E> {
                Ok(PackageJson(v.into()))
            }
            fn visit_unit<E: Error>(self) -> Result<PackageJson, E> {
                Ok(PackageJson(Value::Null))
            }
        }
        d.deserialize_any(Unique)
    }
}

/// Check the attached site's declarations and npm lock without inspecting its
/// installed modules or executing Node. Deploy adds those checks below.
pub(crate) fn check_package_lock(
    site: &Path,
    d: Deadline,
    mut load: impl FnMut(&Path) -> Outcome<Value>,
) -> Outcome<(Value, Value)> {
    let invalid = || {
        Failed::new(
            "website_lock_invalid",
            "Reconcile package.json and its single npm v3 lock with the pinned Astro version and registry integrity.",
        )
    };
    for other in [
        "yarn.lock",
        "pnpm-lock.yaml",
        "bun.lock",
        "bun.lockb",
        "npm-shrinkwrap.json",
        "deno.lock",
    ] {
        match site.join(other).symlink_metadata() {
            Ok(_) => return Err(invalid()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    d.left()?;
    for name in ["package.json", "package-lock.json"] {
        match site.join(name).symlink_metadata() {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Failed::blocked(
                    "website_lock_missing",
                    "Declare package.json and its npm v3 package-lock.json for the attached Astro site.",
                ));
            }
            Err(e) => return Err(e.into()),
        }
    }
    let package = load(&site.join("package.json"))?;
    let lock = load(&site.join("package-lock.json"))?;
    let root = &lock["packages"][""];
    if package["scripts"]["build"] != "astro build"
        || !package["workspaces"].is_null()
        || !package["scripts"]["prebuild"].is_null()
        || !package["scripts"]["postbuild"].is_null()
        || !package["packageManager"].is_null()
            && !package["packageManager"]
                .as_str()
                .is_some_and(|v| v.starts_with("npm@"))
        || package["dependencies"]["astro"] != "7.5.0"
        || lock["lockfileVersion"] != 3
        || !root.is_object()
        || lock["packages"]["node_modules/astro"]["version"] != "7.5.0"
        || lock["packages"]["node_modules/astro"]["resolved"]
            != "https://registry.npmjs.org/astro/-/astro-7.5.0.tgz"
        || lock["packages"]["node_modules/astro"]
            .get("name")
            .is_some_and(|name| name != "astro")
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
        return Err(invalid());
    }
    let locked = lock["packages"].as_object().ok_or_else(invalid)?;
    for (key, spec) in locked {
        d.left()?;
        if !key.is_empty() && !npm_pin(key, spec) {
            return Err(invalid());
        }
    }
    for field in ["dependencies", "devDependencies", "optionalDependencies"] {
        let Some(declared) = package.get(field) else {
            continue;
        };
        for (name, requirement) in declared.as_object().ok_or_else(invalid)? {
            let requirement = requirement
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(invalid)?;
            d.left()?;
            let actual = &lock["packages"][format!("node_modules/{name}")]["version"];
            if !actual.is_string() || npm_version(requirement) && actual != requirement {
                return Err(invalid());
            }
        }
    }
    Ok((package, lock))
}

fn npm_pin(key: &str, spec: &Value) -> bool {
    key.starts_with("node_modules/")
        && !key.split('/').any(|s| matches!(s, "" | "." | ".."))
        && spec["version"].as_str().is_some_and(npm_version)
        && spec["resolved"]
            .as_str()
            .and_then(|s| s.strip_prefix("https://registry.npmjs.org/"))
            .is_some_and(|s| !s.is_empty())
        && spec["integrity"].as_str().is_some_and(|s| {
            s.strip_prefix("sha512-")
                .and_then(|s| s.strip_suffix("=="))
                .is_some_and(|s| {
                    s.len() == 86
                        && s.ends_with(['A', 'Q', 'g', 'w'])
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
                })
        })
}

fn npm_version(value: &str) -> bool {
    let mut parts = value.splitn(2, ['-', '+']);
    parts.next().and_then(version).is_some()
        && parts.next().is_none_or(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        })
}

fn check_packages(site: &Path, deploy: bool, d: Deadline) -> Outcome<Value> {
    if !site.join("node_modules/.package-lock.json").try_exists()? {
        return Err(dependency_error());
    }
    let (package, lock) =
        check_package_lock(site, d, |path| parse_json(site, path)).map_err(|e| {
            if matches!(e.code, "website_lock_missing" | "website_lock_invalid") {
                dependency_error()
            } else {
                e
            }
        })?;
    let installed = parse_json(site, &site.join("node_modules/.package-lock.json"))?;
    if installed["lockfileVersion"] != 3 {
        return Err(dependency_error());
    }
    let vendors = installed["packages"]
        .as_object()
        .ok_or_else(dependency_error)?;
    let locked = lock["packages"].as_object().ok_or_else(dependency_error)?;
    if locked.iter().any(|(key, spec)| {
        !key.is_empty()
            && spec["optional"] != true
            && (deploy || spec["dev"] != true && spec["devOptional"] != true)
            && !vendors.contains_key(key)
    }) {
        return Err(dependency_error());
    }
    for (key, actual) in vendors {
        d.left()?;
        let spec = &lock["packages"][key];
        if !npm_pin(key, spec)
            || actual["integrity"] != spec["integrity"]
            || actual["version"] != spec["version"]
            || actual["resolved"] != spec["resolved"]
            || !actual["version"].is_string()
        {
            return Err(dependency_error());
        }
        let manifest = site.join(key).join("package.json");
        if !manifest.try_exists()? || parse_json(site, &manifest)?["version"] != actual["version"] {
            return Err(dependency_error());
        }
    }
    let launcher = site.join("node_modules/astro/bin/astro.mjs");
    if installed["packages"]["node_modules/astro"]["version"] != "7.5.0"
        || !launcher.try_exists()?
        || operation::owned_path(site, &launcher, false)?.mode() & 0o100 == 0
    {
        return Err(dependency_error());
    }
    if deploy
        && (package["devDependencies"]["cf"] != "1.1.0"
            || RUNTIME.iter().any(|&(name, expected, _)| {
                vendors
                    .get(&format!("node_modules/{name}"))
                    .is_none_or(|v| v["version"] != expected)
            }))
    {
        return Err(Failed::blocked(
            "cf_dependencies",
            "Deployment requires devDependencies.cf pinned to 1.1.0 and its supported locked npm runtime. Use --build-only for offline Astro validation.",
        ));
    }
    Ok(package)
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
    target: Option<&Target>,
    policy: &Pages<'_>,
    stage: Option<&Path>,
    d: Deadline,
) -> Outcome<(String, Snapshot)> {
    let pkg = check_packages(site, target.is_some(), d)?;
    let v = version(&node.version).ok_or_else(node_error)?;
    if !engine(">=22.23.4", v)
        || !pkg["engines"]["node"].is_null()
            && !pkg["engines"]["node"]
                .as_str()
                .is_some_and(|s| engine(s, v))
    {
        return Err(Failed::blocked(
            "website_node_engine",
            "Select Node matching the site's declared engine and Astro (>=22.23.4).",
        ));
    }
    if target.is_some() && !engine("^22.23.0 || ^24.22.0 || ^26.12.0", v) {
        return Err(Failed::blocked(
            "website_node_engine",
            "Deployment with cf 1.1.0 requires Node ^22.23.0 || ^24.22.0 || ^26.12.0. Use --build-only for offline Astro validation.",
        ));
    }
    let snapshot = Snapshot::capture(site, stage, d)?;
    if let Some(dir) = stage
        && check_packages(dir, false, d)? != pkg
    {
        return Err(plan::stale());
    }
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
    let mut links = BTreeMap::new();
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
                if m.nlink() != 1 {
                    // npm packages such as workerd hard-link their platform
                    // binary. Every name must be in the included module tree.
                    if kind != Tree::Modules {
                        return Err(unsafe_site());
                    }
                    *links.entry((m.dev(), m.ino())).or_insert(0u64) += 1;
                }
                files.insert(path.into_os_string(), m);
            } else {
                return Err(unsafe_site());
            }
        }
    }
    let mut sha = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    for (relative, meta) in files {
        d.left()?;
        sha.update(relative.as_encoded_bytes());
        sha.update([0]);
        if kind != Tree::Runtime {
            sha.update((meta.mode() & 0o777).to_be_bytes());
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
            if let Some(to) = destination {
                let out = to.join(relative);
                fs::create_dir_all(out.parent().unwrap())?;
                let mut dest = fs::File::create_new(out)?;
                dest.set_permissions(fs::Permissions::from_mode(meta.mode() & 0o777))?;
                dest.write_all(&bytes)?;
            }
        } else if kind == Tree::Dist {
            let out = destination.map(|to| to.join(relative));
            sha.update(if out.is_some() {
                copy_input(&file, &meta, out.as_deref(), &mut buffer, d)?
            } else {
                archive_fs::digest_file(&file, d)?
            });
        } else if destination.is_some() || meta.nlink() != 1 {
            if meta.nlink() != 1 && links.get(&(meta.dev(), meta.ino())) != Some(&meta.nlink()) {
                return Err(unsafe_site());
            }
            let out = destination.map(|to| to.join(relative));
            sha.update(copy_input(&file, &meta, out.as_deref(), &mut buffer, d)?);
        } else {
            sha.update(archive_fs::digest_file(&file, d)?);
        }
    }
    Ok(archive_fs::hex(&sha.finalize()))
}

// Open the inode inspected by the walk, then hash the same bytes we write.
// Each staged name gets its own private file, never a link to a project input.
fn copy_input(
    path: &Path,
    expected: &fs::Metadata,
    out: Option<&Path>,
    buffer: &mut [u8],
    d: Deadline,
) -> Outcome<String> {
    let mut input = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = input.metadata()?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o022 != 0
        || m.dev() != expected.dev()
        || m.ino() != expected.ino()
        || m.mode() != expected.mode()
        || m.nlink() != expected.nlink()
        || m.len() != expected.len()
    {
        return Err(unsafe_site());
    }
    let mut output = if let Some(path) = out {
        fs::create_dir_all(path.parent().unwrap())?;
        let file = fs::File::create_new(path)?;
        file.set_permissions(fs::Permissions::from_mode(m.mode() & 0o777))?;
        Some(file)
    } else {
        None
    };
    let mut sha = Sha256::new();
    let mut left = m.len();
    while left != 0 {
        d.left()?;
        let count = buffer.len().min(left as usize);
        input.read_exact(&mut buffer[..count])?;
        sha.update(&buffer[..count]);
        if let Some(file) = &mut output {
            file.write_all(&buffer[..count])?;
        }
        left -= count as u64;
    }
    if input.read(&mut buffer[..1])? != 0 {
        return Err(plan::stale());
    }
    Ok(archive_fs::hex(&sha.finalize()))
}

/// Validate static output, optionally staging the exact checked bytes for delivery.
pub(crate) fn static_dist(
    path: &Path,
    destination: Option<&Path>,
    deadline: Deadline,
) -> Outcome<String> {
    if let Some(to) = destination {
        fs::create_dir(to)?;
    }
    tree(path, destination, Tree::Dist, deadline)
}

pub(crate) struct StaticWorker {
    node: Node,
    cli: PathBuf,
}

impl StaticWorker {
    pub(crate) fn stage(
        root: &Path,
        runtime: &Path,
        work: &Path,
        target: &Target,
        deadline: Deadline,
    ) -> Outcome<Self> {
        Ok(Self {
            node: Node::resolve(root, deadline)?,
            cli: stage_cli_from(runtime, work, target, deadline, true)?,
        })
    }

    pub(crate) fn version(&self) -> &str {
        &self.node.version
    }

    pub(crate) fn command(
        &self,
        work: &Path,
        account: &str,
        message: &str,
        token: Option<&str>,
    ) -> Outcome<Command> {
        self.node.deploy(work, &self.cli, account, message, token)
    }
}

fn stage_cli(site: &Path, stage: &Path, target: &Target, d: Deadline) -> Outcome<PathBuf> {
    stage_cli_from(site, stage, target, d, false)
}

fn stage_cli_from(
    site: &Path,
    stage: &Path,
    target: &Target,
    d: Deadline,
    standalone: bool,
) -> Outcome<PathBuf> {
    let installed = site.join("node_modules");
    let modules = stage.join("node_modules");
    for (name, _, pin) in RUNTIME {
        let mut package = installed.join(name);
        if standalone {
            // pnpm uses local links into .pnpm; npm can hoist Zod. Either
            // layout still has to resolve inside this runtime directory and
            // match the same exact package bytes before staging.
            let resolved = package.canonicalize().or_else(|e| {
                if e.kind() == io::ErrorKind::NotFound
                    && name == "@cloudflare/config/node_modules/zod"
                {
                    installed.join("zod").canonicalize()
                } else {
                    Err(e)
                }
            })?;
            if !resolved.starts_with(&installed) {
                return Err(unsafe_site());
            }
            package = resolved;
        }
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
        // Reserved by secret(), so project files cannot seed npm's home.
        let home = dir.join("biner.home");
        fs::create_dir_all(&home)?;
        let node_bin = self.exe.parent().ok_or_else(node_error)?;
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
                (require-not (subpath (param "WORK"))) (require-not (literal (param "NODE")))
                (require-not (subpath (param "NPM"))) (require-not (subpath "/usr")) (require-not (subpath "/bin"))
                (require-not (subpath "/System")) (require-not (subpath "/dev")) (require-not (subpath "/private/etc"))
                (require-not (subpath "/Library/Apple")) (require-not (subpath "/private/var/db"))))"#,
        );
        if !upload {
            policy.push_str("(deny network*)");
        }
        for (key, p) in [
            ("WORK", dir.as_path()),
            ("NODE", self.exe.as_path()),
            ("NPM", npm),
        ] {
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
            .env("npm_config_globalconfig", dir.join("biner.home/npmrc"));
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

fn build_site(dir: &Path, node: &Node, policy: &Pages<'_>, d: Deadline) -> Outcome<Output> {
    let _phase = crate::profile::phase("astro.build");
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
    base: &'a str,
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
    fn resolve(p: &'a AutomationProject) -> Outcome<Self> {
        let base = p
            .app
            .website_url
            .as_deref()
            .map(|url| url.strip_suffix('/').unwrap_or(url))
            .filter(|url| url.strip_prefix("https://").is_some_and(cloudflare::hostname))
            .ok_or_else(|| {
                Failed::blocked(
                    "website_origin",
                    "Set app.website_url to the approved HTTPS origin for the site's canonical URLs.",
                )
            })?;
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
            base,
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
        let base = self.base;
        let mut paths = vec!["/", "/privacy/", "/support/"];
        if let Some(path) = self
            .eula
            .and_then(|s| s.strip_prefix(base))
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
                || !missing && info.canonical != Some(format!("{base}{path}").as_str())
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
                    .strip_prefix(base)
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
    let pages = Pages::resolve(p)?.check(None, |path, status| {
        let (response, bytes) = public_get(target.domain(), path, d)?;
        if !html_status(&response, status) {
            return Err(pending());
        }
        Ok(bytes)
    })?;
    Ok(pages.into_iter().map(|p| p.path).collect())
}

/// Public resolver used only when the host resolver cannot resolve the hostname,
/// for example a negative answer cached before the custom domain existed.
const PUBLIC_DOH: &str = "https://cloudflare-dns.com/dns-query";
/// curl's exit code for "Could not resolve host".
const CURL_UNRESOLVED: i32 = 6;

fn public_curl(domain: &str, path: &str, doh: bool) -> Command {
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.env_clear().current_dir(process::EMPTY).args([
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
    ]);
    if doh {
        // TLS still verifies the same hostname; only name resolution changes.
        cmd.args(["--doh-url", PUBLIC_DOH]);
    }
    cmd.arg(format!("https://{domain}{path}"));
    cmd
}

fn public_get(domain: &str, path: &str, d: Deadline) -> Outcome<(String, Vec<u8>)> {
    if !route(path) || !cloudflare::hostname(domain) {
        return Err(plan::unresolved());
    }
    let fetch = |doh| {
        operation::capture(
            public_curl(domain, path, doh),
            d.capped(Duration::from_secs(15)),
            2 * 1024 * 1024 + 256,
        )
    };
    let mut out = fetch(false)?;
    if out.status.code() == Some(CURL_UNRESOLVED) {
        out = fetch(true)?;
    }
    if !out.status.success() || out.truncated {
        return Err(pending());
    }
    let Some(index) = out.stdout.iter().rposition(|b| *b == b'\n') else {
        return Err(pending());
    };
    let status = std::str::from_utf8(&out.stdout[index + 1..])
        .unwrap_or_default()
        .to_owned();
    crate::profile::http();
    out.stdout.truncate(index);
    Ok((status, out.stdout))
}
pub(crate) fn static_route(
    domain: &str,
    path: &str,
    status: u16,
    expected: &str,
    deadline: Deadline,
) -> Outcome<bool> {
    let (response, bytes) = public_get(domain, path, deadline)?;
    Ok(html_status(&response, status) && plan::hash(&bytes) == expected)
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
            base: "https://orchard.example.org",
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
    fn npm_links_must_stay_inside_the_snapshot_and_are_staged_as_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let modules = tmp.path().join("node_modules");
        let stage = tmp.path().join("stage");
        let first = modules.join("tool/bin/tool");
        let other = modules.join("platform/bin/tool");
        fs::create_dir_all(first.parent().unwrap()).unwrap();
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&first, "locked").unwrap();
        fs::hard_link(&first, &other).unwrap();
        let inspect = |kind| tree(&modules, None, kind, deadline());
        let expected = inspect(Tree::Modules).unwrap();
        assert_eq!(
            tree(&modules, Some(&stage), Tree::Modules, deadline()).unwrap(),
            expected
        );
        let copy = stage.join("tool/bin/tool");
        fs::write(&copy, "changed").unwrap();
        assert_eq!(
            fs::read(stage.join("platform/bin/tool")).unwrap(),
            b"locked"
        );
        assert_eq!(fs::read(&first).unwrap(), b"locked");
        for kind in [Tree::Source, Tree::Dist, Tree::Runtime] {
            assert!(inspect(kind).is_err());
        }
        fs::hard_link(&other, tmp.path().join("outside")).unwrap();
        assert!(inspect(Tree::Modules).is_err());
    }

    #[test]
    fn local_build_uses_the_locked_astro_tree_without_cf_or_a_remote_target() {
        let tmp = tempfile::tempdir().unwrap();
        let site = tmp.path().join("site");
        let modules = site.join("node_modules");
        let astro = modules.join("astro");
        fs::create_dir_all(astro.join("bin")).unwrap();
        let launcher = astro.join("bin/astro.mjs");
        fs::write(&launcher, "#!/usr/bin/env node").unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
        let package = json!({
            "scripts": {"build": "astro build"},
            "dependencies": {"astro": "7.5.0"},
            "engines": {"node": ">=22.23.4"}
        });
        let entry = json!({
            "version": "7.5.0",
            "resolved": "https://registry.npmjs.org/astro/-/astro-7.5.0.tgz",
            "integrity": format!("sha512-{}==", "A".repeat(86))
        });
        let lock = json!({
            "lockfileVersion": 3,
            "packages": {"": package, "node_modules/astro": entry}
        });
        let installed = json!({
            "lockfileVersion": 3,
            "packages": {"node_modules/astro": entry}
        });
        fs::write(site.join("package.json"), package.to_string()).unwrap();
        fs::write(site.join("package-lock.json"), lock.to_string()).unwrap();
        fs::write(modules.join(".package-lock.json"), installed.to_string()).unwrap();
        fs::write(astro.join("package.json"), entry.to_string()).unwrap();
        let node = Node {
            exe: tmp.path().join("tools/bin/node"),
            npm: tmp.path().join("npm/bin/npm-cli.js"),
            version: "24.14.0".into(),
            npm_version: "11.9.0".into(),
        };
        let local = || {
            let stage = tempfile::tempdir_in(tmp.path()).unwrap();
            fingerprint(
                &site,
                &node,
                None,
                &policy(),
                Some(stage.path()),
                deadline(),
            )
            .map(|(id, _)| id)
        };
        let digest = local().unwrap();
        assert_eq!(local().unwrap(), digest);
        assert_eq!(
            check_packages(&site, true, deadline()).unwrap_err().code,
            "cf_dependencies"
        );
        let mut incomplete = lock.clone();
        incomplete["packages"]["node_modules/required"] = entry;
        fs::write(site.join("package-lock.json"), incomplete.to_string()).unwrap();
        assert_eq!(local().unwrap_err().code, "website_dependencies");
        fs::write(site.join("package-lock.json"), lock.to_string()).unwrap();
        fs::write(astro.join("package.json"), r#"{"version":"7.5.1"}"#).unwrap();
        assert_eq!(local().unwrap_err().code, "website_dependencies");
    }

    #[test]
    fn static_astro_lock_does_not_use_installed_modules() {
        let tmp = tempfile::tempdir().unwrap();
        let site = tmp.path();
        let package = json!({
            "scripts": {"build": "astro build"},
            "dependencies": {"astro": "7.5.0"},
        });
        let mut lock = json!({
            "lockfileVersion": 3,
            "packages": {
                "": package,
                "node_modules/astro": {
                    "version": "7.5.0",
                    "resolved": "https://registry.npmjs.org/astro/-/astro-7.5.0.tgz",
                    "integrity": format!("sha512-{}==", "A".repeat(86)),
                }
            }
        });
        let file = site.join("package-lock.json");
        let inspect = || check_package_lock(site, deadline(), |path| parse_json(site, path));
        fs::write(site.join("package.json"), package.to_string()).unwrap();
        assert_eq!(inspect().unwrap_err().code, "website_lock_missing");
        fs::write(&file, lock.to_string()).unwrap();
        assert!(inspect().is_ok());
        assert!(check_packages(site, false, deadline()).is_err());
        assert!(!site.join("node_modules").exists());
        let mut wrong_tarball = lock.clone();
        wrong_tarball["packages"]["node_modules/astro"]["resolved"] =
            json!("https://registry.npmjs.org/other/-/other-7.5.0.tgz");
        fs::write(&file, wrong_tarball.to_string()).unwrap();
        assert_eq!(inspect().unwrap_err().code, "website_lock_invalid");
        lock["packages"]["node_modules/astro"]["integrity"] = json!("sha512-short");
        fs::write(&file, lock.to_string()).unwrap();
        assert_eq!(inspect().unwrap_err().code, "website_lock_invalid");
        assert_eq!(
            parse_package_json(br#"{"packages":{"astro":{"integrity":"one","integrity":"two"}}}"#)
                .unwrap_err()
                .code,
            "website_json",
        );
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
            check_packages(root, true, deadline()).unwrap_err().code,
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
        fs::create_dir_all(dir.join("npm/bin")).unwrap();
        fs::write(dir.join("tools/private"), "outside the selected node").unwrap();
        let node = Node {
            exe: bin.join("node"),
            npm: dir.join("npm/bin/npm-cli.js"),
            version: "24.22.0".into(),
            npm_version: "11.9.0".into(),
        };
        symlink("/bin/sh", &node.exe).unwrap();
        let site = dir.join("src");
        fs::create_dir_all(site.join("node_modules/astro/bin")).unwrap();
        fs::write(site.join("node_modules/astro/bin/astro.mjs"), "").unwrap();
        fs::write(site.join(".env"), "DO_NOT_COPY=1").unwrap();
        fs::create_dir(site.join("biner.home")).unwrap();
        fs::write(site.join("biner.home/npmrc"), "offline=false").unwrap();
        pages(&site.join("public"));
        fs::write(
            &node.npm,
            r#"set -eu
test "$*" = 'run build --ignore-scripts'
test "$npm_config_offline" = true
test "$ASTRO_TELEMETRY_DISABLED" = 1
test -z "${CLOUDFLARE_API_TOKEN:-}"
test "$HOME" = "$PWD/biner.home"
test ! -e "$HOME/npmrc"
if /bin/cat ../tools/private >/dev/null 2>&1; then exit 11; fi
test ! -e .env
test ! -e dist
/bin/cp -R public dist
"#,
        )
        .unwrap();
        let run = || {
            let stage = tempfile::tempdir_in(&dir).unwrap();
            Snapshot::capture(&site, Some(stage.path()), deadline()).unwrap();
            build_site(stage.path(), &node, &policy(), deadline())
        };
        assert_eq!(run().unwrap().pages[2].path, "/support/");
        fs::write(&node.npm, "exit 9").unwrap();
        assert!(matches!(run(),Err(e) if e.code=="astro_build"));
    }

    #[test]
    fn unresolved_hosts_retry_through_public_dns_only() {
        let args = |doh| {
            public_curl("orchard.example.org", "/privacy/", doh)
                .get_args()
                .map(|a| a.to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let plain = args(false);
        assert!(!plain.iter().any(|a| a == "--doh-url"));
        let doh = args(true);
        let at = doh.iter().position(|a| a == "--doh-url").unwrap();
        assert_eq!(doh[at + 1], PUBLIC_DOH);
        assert!(PUBLIC_DOH.starts_with("https://"));
        // Everything else, including the HTTPS-only protocol and the URL, is unchanged.
        let mut same = doh.clone();
        same.drain(at..=at + 1);
        assert_eq!(same, plain);
        assert_eq!(
            plain.last().unwrap(),
            "https://orchard.example.org/privacy/"
        );
    }
}
