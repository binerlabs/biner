//! Sentry CLI 4.7.0 (`getsentry/toolkit`, tag `cli@4.7.0`). The CLI owns
//! transport backoff. Never replay a failed project create from this adapter.
use super::{Change, Discovery, session::Session};
use crate::{
    config::{self, AutomationProject},
    operation::{self, Deadline, Failed, Outcome},
    plan, process, release_asc,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

const PLATFORM: &str = "apple-ios";
const HOME_GUARD: &str = r#"(version 1) (allow default)
(deny file-write* (require-not (require-any (literal "/dev/null") (subpath (param "PRIVATE")))))"#;

fn unsupported() -> Failed {
    Failed::blocked(
        "unsupported_capability",
        "The version check failed. Use standalone sentry 4.7.0, not sentry-cli.",
    )
}

fn invalid() -> Failed {
    Failed::new(
        "sentry_response_invalid",
        "Sentry did not return a complete CLI 4.7.0 response. Check access and retry discovery.",
    )
}

fn mismatch() -> Failed {
    Failed::blocked(
        "sentry_target_mismatch",
        "Reconcile the Sentry organization, project slug, ID, iOS platform and team before continuing.",
    )
}

fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 50
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 24 && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
}

fn id(item: &Value) -> Outcome<&str> {
    item["id"]
        .as_str()
        .filter(|s| valid_id(s))
        .ok_or_else(invalid)
}

struct Target<'a> {
    org: &'a str,
    project: &'a str,
    project_id: Option<String>,
    team: Option<&'a str>,
    platform: Option<&'a str>,
}

impl<'a> Target<'a> {
    fn from(p: &'a AutomationProject) -> Outcome<Self> {
        let org = p
            .studio
            .sentry_org
            .as_deref()
            .filter(|s| slug(s))
            .ok_or_else(|| {
                Failed::blocked(
                    "sentry_org_missing",
                    "Declare studio.sentry_org as the exact Sentry organization slug.",
                )
            })?;
        let project = p
            .app
            .sentry_project_slug
            .as_deref()
            .filter(|s| slug(s))
            .ok_or_else(|| {
                Failed::blocked(
                    "sentry_project_missing",
                    "Declare app.sentry_project_slug as the exact Sentry project slug.",
                )
            })?;
        let team = p.spec.setup.sentry_team.as_deref();
        let platform = p.spec.setup.sentry_platform.as_deref();
        let project_id = config::scalar_text(p.app.sentry_project_id.as_ref());
        if p.app.sentry_project_id.is_some() && !project_id.as_deref().is_some_and(valid_id)
            || team.is_some_and(|v| !slug(v))
            || platform.is_some_and(|v| v != PLATFORM)
            || env::var_os("SENTRY_ORG").is_some_and(|v| v != org)
            || env::var_os("SENTRY_PROJECT").is_some_and(|v| {
                v != project && v.to_str().and_then(|s| s.split_once('/')) != Some((org, project))
            })
        {
            return Err(mismatch());
        }
        Ok(Self {
            org,
            project,
            team,
            platform,
            project_id,
        })
    }

    fn scope(&self) -> String {
        format!("{}/{}", self.org, self.project)
    }
}

struct Cli {
    executable: PathBuf,
    private: tempfile::TempDir,
    token: String,
}

impl Cli {
    fn new(root: &Path, d: Deadline) -> Outcome<Self> {
        let executable = release_asc::trusted_tool(
            &mut process::Tools::new(Some(root)),
            "sentry",
            "unsupported_capability",
        )?
        .to_owned();
        let private = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")?;
        let token = env::var("SENTRY_AUTH_TOKEN").ok().filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic())).ok_or_else(|| Failed::blocked("sentry_credentials_missing", "Provide SENTRY_AUTH_TOKEN for this Sentry organization. No stored login is used."))?;
        let cli = Self {
            executable,
            private,
            token,
        };
        let mut cmd = cli.command();
        cmd.arg("--version");
        let version = operation::capture(cmd, d.capped(Duration::from_secs(6)), 1024)?;
        if !version.status.success()
            || version.truncated
            || std::str::from_utf8(&version.stdout).map(str::trim) != Ok("4.7.0")
        {
            return Err(unsupported());
        }
        Ok(cli)
    }

    fn command(&self) -> Command {
        let home = self.private.path();
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-D")
            .arg(format!("PRIVATE={}", home.display()))
            .args(["-p", HOME_GUARD])
            .arg(&self.executable)
            .current_dir(home)
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("SENTRY_CONFIG_DIR", home)
            .envs([
                ("PATH", process::SYSTEM_PATH),
                ("LC_ALL", "C"),
                ("NO_COLOR", "1"),
                ("CI", "1"),
                ("SENTRY_FORCE_ENV_TOKEN", "1"),
                ("SENTRY_CLI_NO_TELEMETRY", "1"),
                ("SENTRY_CLI_NO_UPDATE_CHECK", "1"),
                ("SENTRY_CLI_NO_AUTO_REPAIR", "1"),
                ("SENTRY_NO_CACHE", "1"),
                ("SENTRY_DISABLE_TIPS", "1"),
            ]);
        cmd
    }

    fn call(&self, target: &Target<'_>, args: &[&str], d: Deadline) -> Outcome<Value> {
        let mut cmd = self.command();
        cmd.env("SENTRY_AUTH_TOKEN", &self.token)
            .env("SENTRY_ORG", target.org)
            .env("SENTRY_PROJECT", target.project)
            .args(args);
        let out = operation::capture_with_stderr(
            cmd,
            d.capped(Duration::from_secs(45)),
            4 * 1024 * 1024,
            64 * 1024,
        )?;
        if out.truncated {
            return Err(invalid());
        }
        match out.status.code() {
            Some(0) => serde_json::from_slice(&out.stdout).map_err(|_| invalid()),
            Some(10..=13) => Err(access()),
            Some(22 | 23) => Err(mismatch()),
            Some(32) => Err(Failed::blocked(
                "sentry_rate_limited",
                "Wait for the Sentry rate limit to reset, then repeat discovery.",
            )),
            _ if [
                b"401".as_slice(),
                b"403",
                b"Forbidden",
                b"permission",
                b"Permission",
            ]
            .iter()
            .any(|needle| out.stderr.windows(needle.len()).any(|s| s == *needle)) =>
            {
                Err(access())
            }
            _ => Err(Failed::new(
                "sentry_command_failed",
                "Sentry could not complete the scoped operation. Verify access and inspect the provider before retrying.",
            )),
        }
    }
}

fn access() -> Failed {
    Failed::blocked(
        "provider_access_denied",
        "Check SENTRY_AUTH_TOKEN and grant access to the exact organization, team and project.",
    )
}

type Call<'a> = dyn FnMut(&[&str]) -> Outcome<Value> + 'a;

// Only an exhaustive, explicitly org-scoped list can establish absence. A
// failed view (even a 404), flat search result or partial page never does.
fn lookup(
    target: &Target<'_>,
    resource: &str,
    wanted: &str,
    call: &mut Call<'_>,
) -> Outcome<Option<String>> {
    let org = format!("{}/", target.org);
    let mut cursor = None::<String>;
    let mut seen = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut found = None;
    for _ in 0..20 {
        let mut args = vec![
            resource, "list", &org, "--limit", "100", "--fresh", "--json",
        ];
        if let Some(c) = &cursor {
            args.extend(["--cursor", c.as_str()]);
        }
        let result = call(&args)?;
        if result.get("errors").is_some() {
            return Err(invalid());
        }
        let rows = result["data"].as_array().ok_or_else(invalid)?;
        for row in rows {
            if row["orgSlug"] != target.org {
                return Err(mismatch());
            }
            let slug = row["slug"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            let row_id = id(row)?;
            if !ids.insert(row_id.to_owned()) {
                return Err(invalid());
            }
            if slug == wanted {
                if found.replace(row_id.to_owned()).is_some() {
                    return Err(mismatch());
                }
            } else if slug.trim().eq_ignore_ascii_case(wanted)
                || resource == "project"
                    && row["name"]
                        .as_str()
                        .ok_or_else(invalid)?
                        .trim()
                        .eq_ignore_ascii_case(wanted)
            {
                return Err(mismatch());
            }
        }
        match result["hasMore"].as_bool() {
            Some(false) if result["nextCursor"].is_null() => return Ok(found),
            Some(true) if !rows.is_empty() => {
                let c = result["nextCursor"]
                    .as_str()
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 256
                            && s.bytes().all(|b| b.is_ascii_digit() || b == b':')
                    })
                    .ok_or_else(invalid)?;
                if !seen.insert(c.to_owned()) {
                    return Err(invalid());
                }
                cursor = Some(c.to_owned());
            }
            _ => return Err(invalid()),
        }
    }
    Err(Failed::blocked(
        "sentry_pagination_limit",
        "Sentry inventory exceeds the safety bound. Bind the exact existing project ID instead.",
    ))
}

fn create_action(target: &Target<'_>, org_id: &str, team: &str, team_id: &str) -> Change {
    Change {
        kind: "sentry.project.create".into(),
        target: target.scope(),
        before: Value::Null,
        after: json!({"organization_id":org_id,"team":team,"team_id":team_id,"platform":PLATFORM,"default_rules":false}),
    }
}

fn organization(target: &Target<'_>, call: &mut Call<'_>) -> Outcome<Value> {
    let org = call(&["org", "view", target.org, "--fresh", "--json"])?;
    if org["slug"] != target.org || org["status"].get("id").is_some_and(|v| v != "active") {
        return Err(mismatch());
    }
    Ok(org)
}

fn project_row<'a>(
    target: &Target<'_>,
    view: &'a Value,
    expected_id: &str,
    org_id: &str,
) -> Outcome<&'a Value> {
    let [row] = view.as_array().ok_or_else(invalid)?.as_slice() else {
        return Err(mismatch());
    };
    if id(row)? != expected_id
        || row["slug"] != target.project
        || row["platform"] != PLATFORM
        || row["organization"]["slug"] != target.org
        || id(&row["organization"])? != org_id
        || row["hasAccess"] == false
        || row.get("status").is_some_and(|s| s != "active")
    {
        return Err(mismatch());
    }
    Ok(row)
}

fn session_binding(target: &Target<'_>, call: &mut Call<'_>) -> Outcome<Discovery> {
    let project = target.project_id.as_deref().ok_or_else(mismatch)?;
    let org = organization(target, call)?;
    let org_id = id(&org)?;
    let view = call(&["project", "view", &target.scope(), "--fresh", "--json"])?;
    let row = project_row(target, &view, project, org_id)?;
    if row["hasAccess"] != true
        || target.team.is_some_and(|team| {
            !row["teams"]
                .as_array()
                .is_some_and(|teams| teams.iter().any(|t| t["slug"] == team))
        })
    {
        return Err(mismatch());
    }
    Ok(Discovery {
        evidence: json!({"org":target.org, "org_id":org_id, "project_slug":target.project,
            "project_id":project, "platform":PLATFORM, "bound":true, "sdk_verified":null}),
        ..Default::default()
    })
}

pub(crate) fn session_status(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let target = Target::from(p)?;
    let cli = Session::open(&p.root, "sentry", d)?;
    session_binding(&target, &mut |args| cli.json(args))
}

fn discover(
    target: &Target<'_>,
    call: &mut Call<'_>,
    sdk: impl FnOnce(&str) -> bool,
) -> Outcome<Discovery> {
    let org = organization(target, call)?;
    let org_id = id(&org)?;
    let team_id = target
        .team
        .map(|team| {
            lookup(target, "team", team, call)?.ok_or_else(|| {
                Failed::blocked(
                    "sentry_team_unverified",
                    "Select an existing team visible in the approved Sentry organization.",
                )
            })
        })
        .transpose()?;
    let mut discovery = Discovery {
        evidence: json!({"org":target.org,"org_id":org_id,"project_slug":target.project,"project_id":null,"team_id":team_id,"bound":false,"sdk_verified":false}),
        ..Default::default()
    };
    let listed;
    let expected_id = if let Some(id) = &target.project_id {
        id
    } else {
        listed = lookup(target, "project", target.project, call)?;
        let Some(id) = &listed else {
            let (Some(team), Some(team_id), Some(PLATFORM)) =
                (target.team, team_id.as_deref(), target.platform)
            else {
                return Err(Failed::blocked(
                    "sentry_create_inputs_missing",
                    "Set setup.sentry_team and setup.sentry_platform = \"apple-ios\" to plan project creation.",
                ));
            };
            if !matches!(org["orgRole"].as_str(), Some("owner" | "manager")) {
                return Err(Failed::blocked(
                    "sentry_inventory_unverified",
                    "Use a Sentry organization owner or manager credential to establish project absence.",
                ));
            }
            if target.project.contains("--") {
                return Err(mismatch());
            }
            discovery
                .changes
                .push(create_action(target, org_id, team, team_id));
            return Ok(discovery);
        };
        id
    };
    let view = call(&["project", "view", &target.scope(), "--fresh", "--json"])?;
    let row = project_row(target, &view, expected_id, org_id)?;
    if let Some(team) = target.team {
        let teams = row["teams"].as_array().ok_or_else(invalid)?;
        if !teams
            .iter()
            .any(|t| t["slug"] == team && t["id"].as_str() == team_id.as_deref())
        {
            return Err(mismatch());
        }
    }
    discovery.evidence["project_id"] = json!(expected_id);
    discovery.evidence["platform"] = json!(PLATFORM);
    discovery.evidence["team"] = json!(target.team);
    if target.project_id.is_none() {
        discovery.evidence["manifest_patch"] = json!({"app":{"sentry_project_id":expected_id}});
        discovery.blockers.push("Verify the observed project and bind app.sentry_project_id in biner.toml; a matching slug alone is not authorization.".into());
    } else {
        discovery.evidence["bound"] = json!(true);
        let verified = row["dsn"]
            .as_str()
            .is_some_and(|dsn| public_dsn(dsn, expected_id) && sdk(dsn));
        discovery.evidence["sdk_verified"] = json!(verified);
        if !verified {
            discovery.blockers.push("Verify access to the primary Sentry DSN and match SENTRY_DSN in the Release target's approved setup.sdk_config with Sentry linked.".into());
        }
    }
    Ok(discovery)
}

fn public_dsn(dsn: &str, expected_id: &str) -> bool {
    let Some((key, endpoint)) = dsn.strip_prefix("https://").and_then(|s| s.split_once('@')) else {
        return false;
    };
    !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && endpoint.split_once('/').is_some_and(|(host, id)| {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                && id == expected_id
        })
}

pub(crate) fn local(p: &AutomationProject) -> Outcome {
    Target::from(p).map(|_| ())
}

pub(crate) fn observed(action: &Change, fresh: &Discovery, receipt: Option<&str>) -> bool {
    let e = &fresh.evidence;
    action
        .target
        .split_once('/')
        .is_some_and(|(org, slug)| e["org"] == org && e["project_slug"] == slug)
        && e["org_id"] == action.after["organization_id"]
        && e["team_id"] == action.after["team_id"]
        && e["team"] == action.after["team"]
        && e["platform"] == action.after["platform"]
        && e["project_id"]
            .as_str()
            .is_some_and(|id| valid_id(id) && receipt.is_none_or(|r| r == id))
}

pub(crate) fn inspect(p: &AutomationProject, d: Deadline) -> Outcome<Discovery> {
    let target = Target::from(p)?;
    let cli = Cli::new(&p.root, d)?;
    discover(&target, &mut |args| cli.call(&target, args, d), |dsn| {
        sdk_matches(p, "SENTRY_DSN", dsn, d)
    })
}

fn create(
    target: &Target<'_>,
    action: &Change,
    call: &mut Call<'_>,
    before_write: impl FnOnce() -> Outcome,
) -> Outcome<String> {
    let current = discover(target, call, |_| false)?;
    if current.changes.as_slice() != std::slice::from_ref(action) {
        return Err(plan::stale());
    }
    let team = target.team.ok_or_else(mismatch)?;
    let scope = target.scope();
    before_write()?;
    let created = call(&[
        "project",
        "create",
        &format!("{scope}:{PLATFORM}"),
        "--team",
        team,
        "--no-default-rules",
        "--json",
    ])?;
    let project = &created["project"];
    if created["orgSlug"] != target.org
        || created["teamSlug"] != team
        || project["slug"] != target.project
        || project["platform"] != PLATFORM
    {
        return Err(mismatch());
    }
    Ok(id(project)?.to_owned())
}

pub(crate) fn apply(
    p: &AutomationProject,
    action: &Change,
    d: Deadline,
    before_write: impl FnOnce() -> Outcome,
) -> Outcome<String> {
    let target = Target::from(p)?;
    let cli = Cli::new(&p.root, d)?;
    create(
        &target,
        action,
        &mut |args| cli.call(&target, args, d),
        before_write,
    )
}

pub(crate) fn read(
    p: &AutomationProject,
    args: &[&str],
    d: Deadline,
    cli_session: bool,
) -> Outcome<Value> {
    let target = Target::from(p)?;
    let [
        "explore",
        scope,
        "-F",
        "count()",
        "--period",
        period,
        "-q",
        filter,
        "--fresh",
        "--json",
    ] = args
    else {
        return Err(mismatch());
    };
    let bundle = p.app.bundle_id.as_deref().ok_or_else(mismatch)?;
    if target.project_id.is_none()
        || *scope != target.scope()
        || !period.contains("..")
        || period.starts_with('-')
        || *filter != format!("release:{bundle}@*")
    {
        return Err(mismatch());
    }
    if cli_session {
        let cli = Session::open(&p.root, "sentry", d)?;
        session_binding(&target, &mut |a| cli.json(a))?;
        return cli.json(args);
    }
    let cli = Cli::new(&p.root, d)?;
    discover(&target, &mut |args| cli.call(&target, args, d), |_| false)?;
    cli.call(&target, args, d)
}

// All three SDKs share this narrow Release configuration check. No app code,
// package resolution, Xcode build phases or shell expansions run during it.
pub(super) fn sdk_matches(p: &AutomationProject, key: &str, expected: &str, d: Deadline) -> bool {
    sdk_bindings(p, &[(key, expected)], d)
}

pub(super) fn sdk_bindings(p: &AutomationProject, expected: &[(&str, &str)], d: Deadline) -> bool {
    let Some(config) = p.spec.setup.sdk_config.as_deref() else {
        return false;
    };
    let Some((key, _)) = expected.first() else {
        return false;
    };
    let Some(host) = crate::build::BuildHost::system() else {
        return false;
    };
    let mut candidates = Vec::new();
    let selected = config::resolve_distribution(
        &p.root,
        p.explicit_bundle.as_deref(),
        &host.home,
        false,
        |path| {
            let data = process::plist(path, |args| {
                let mut cmd = Command::new("/usr/bin/plutil");
                cmd.env_clear().current_dir(process::EMPTY).args(args);
                let out =
                    operation::capture(cmd, d.capped(Duration::from_secs(6)), 4 * 1024 * 1024)
                        .map_err(|_| process::Error::Io)?;
                if out.truncated {
                    return Err(process::Error::Overflow);
                }
                Ok(process::Output {
                    status: out.status,
                    stdout: out.stdout,
                    stderr: out.stderr,
                })
            })?;
            if path.file_name()?.to_str()? == "project.pbxproj" {
                let project = path.parent()?;
                let objects = data["objects"].as_object()?;
                for t in objects.values().filter(|v| {
                    v["isa"] == "PBXNativeTarget"
                        && v["productType"] == "com.apple.product-type.application"
                }) {
                    if let Some(base) = release_base(project, objects, t, key, expected) {
                        candidates.push((project.to_owned(), t["name"].as_str()?.to_owned(), base));
                    }
                }
            }
            Some(data)
        },
    );
    let Ok(selected) = selected else {
        return false;
    };
    if p.app.bundle_id.as_deref() != Some(selected.bundle_id.as_str())
        || p.team().is_some_and(|team| team != selected.team)
    {
        return false;
    }
    let mut bases = candidates.iter().filter(|(project, name, _)| {
        *project == selected.app_project && *name == selected.app_target
    });
    let Some((_, _, base)) = bases.next() else {
        return false;
    };
    bases.next().is_none()
        && d.left().is_ok()
        && verify_config(&p.root, base, config, expected).is_some()
}

fn release_base(
    project: &Path,
    objects: &serde_json::Map<String, Value>,
    t: &Value,
    key: &str,
    expected: &[(&str, &str)],
) -> Option<PathBuf> {
    let (product, url) = match key {
        "SENTRY_DSN" => ("Sentry", "https://github.com/getsentry/sentry-cocoa"),
        "REVENUECAT_API_KEY" => ("RevenueCat", "https://github.com/RevenueCat/purchases-ios"),
        "POSTHOG_API_KEY" => ("PostHog", "https://github.com/PostHog/posthog-ios"),
        _ => return None,
    };
    let get = |ref_id: &Value| objects.get(ref_id.as_str()?);
    let deps = t["packageProductDependencies"].as_array()?;
    let linked = t["buildPhases"]
        .as_array()?
        .iter()
        .filter_map(get)
        .filter(|p| p["isa"] == "PBXFrameworksBuildPhase")
        .filter_map(|p| p["files"].as_array())
        .flatten()
        .filter_map(get)
        .any(|file| {
            let dep_id = &file["productRef"];
            let Some(dep) = get(dep_id) else {
                return false;
            };
            let Some(package) = get(&dep["package"]) else {
                return false;
            };
            deps.contains(dep_id)
                && file["isa"] == "PBXBuildFile"
                && file.get("platformFilter").is_none()
                && file.get("platformFilters").is_none()
                && dep["isa"] == "XCSwiftPackageProductDependency"
                && dep["productName"] == product
                && package["isa"] == "XCRemoteSwiftPackageReference"
                && package["repositoryURL"].as_str().is_some_and(|s| {
                    s.strip_suffix(".git")
                        .unwrap_or(s)
                        .eq_ignore_ascii_case(url)
                })
        });
    if !linked {
        return None;
    }
    let mut configs = get(&t["buildConfigurationList"])?["buildConfigurations"]
        .as_array()?
        .iter()
        .filter_map(get)
        .filter(|cfg| cfg["name"] == "Release");
    let release = configs.next()?;
    if configs.next().is_some()
        || release["buildSettings"].as_object()?.keys().any(|s| {
            expected
                .iter()
                .any(|(k, _)| s.split('[').next() == Some(*k))
        })
    {
        return None;
    }
    let base = &release["baseConfigurationReference"];
    let file = get(base)?;
    let path = Path::new(file["path"].as_str()?);
    if file["isa"] != "PBXFileReference" || !local_config(path) {
        return None;
    }
    match file["sourceTree"].as_str()? {
        "SOURCE_ROOT" => Some(project.parent()?.join(path)),
        "<group>" => config::pbx_group(objects, base, path, project.parent()?, 0),
        _ => None,
    }
}

fn local_config(path: &Path) -> bool {
    path.extension().is_some_and(|x| x == "xcconfig")
        && path.components().all(|c| matches!(c, Component::Normal(_)))
        && path
            .to_str()
            .is_some_and(|s| !s.contains(['$', '~', '\\', '"']) && !s.chars().any(char::is_control))
}

fn config_text(root: &Path, path: &Path, private: bool) -> Option<String> {
    let meta = operation::owned_path(root, path, false).ok()?;
    if meta.len() > 64 * 1024 || (private && meta.mode() & 0o777 != 0o600) {
        return None;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let current = file.metadata().ok()?;
    if current.dev() != meta.dev() || current.ino() != meta.ino() {
        return None;
    }
    let mut text = String::new();
    file.take(64 * 1024 + 1).read_to_string(&mut text).ok()?;
    (text.len() <= 64 * 1024 && !text.contains(['\0', '\\'])).then_some(text)
}

fn verify_config(
    root: &Path,
    base: &Path,
    approved: &str,
    expected: &[(&str, &str)],
) -> Option<()> {
    if !local_config(Path::new(approved)) {
        return None;
    }
    let approved = root.join(approved);
    if base != approved {
        let mut linked = false;
        for line in config_text(root, base, false)?.lines().map(str::trim) {
            if line.is_empty() || line.starts_with("//") {
                continue;
            }
            if line.starts_with('#') {
                let value = line
                    .strip_prefix("#include?")
                    .or_else(|| line.strip_prefix("#include"))?
                    .trim()
                    .strip_prefix('"')?
                    .strip_suffix('"')?;
                if linked
                    || !local_config(Path::new(value))
                    || base.parent()?.join(value) != approved
                {
                    return None;
                }
                linked = true;
            } else {
                let (key, _) = line.split_once('=')?;
                if expected.iter().any(|(k, _)| key.trim().starts_with(k)) {
                    return None;
                }
            }
        }
        if !linked {
            return None;
        }
    }
    let mut seen = BTreeSet::new();
    let text = config_text(root, &approved, true)?;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let (key, value) = line.split_once('=')?;
        let key = key.trim();
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || matches!(
                key,
                "SENTRY_AUTH_TOKEN"
                    | "RC_API_KEY"
                    | "POSTHOG_PERSONAL_API_KEY"
                    | "CLOUDFLARE_API_TOKEN"
                    | "CLOUDKIT_MANAGEMENT_TOKEN"
            )
        {
            return None;
        }
        if let Some((_, wanted)) = expected.iter().find(|(k, _)| *k == key) {
            let value = value.trim();
            // In an xcconfig a literal // begins a comment. Only permit the
            // empty macro separator in the HTTPS scheme, never interpolation.
            let matches = match wanted.strip_prefix("https://") {
                Some(rest) => {
                    value.strip_prefix("https:/$()/") == Some(rest) && !rest.contains('$')
                }
                None => !value.contains('$') && value == *wanted,
            };
            if !matches || value.is_empty() || value.contains("//") || !seen.insert(key) {
                return None;
            }
        }
    }
    (seen.len() == expected.len()).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[cfg(target_os = "macos")]
    #[test]
    fn cli_scopes_token_home_argv_and_redacts_failure() {
        let private = tempfile::tempdir_in("/private/tmp").unwrap();
        let executable = private.path().join("sentry");
        fs::write(
            &executable,
            r#"#!/bin/sh
set -eu
[ "$PWD" = "$HOME" ]
[ "$SENTRY_CONFIG_DIR" = "$HOME" ]
[ "$SENTRY_AUTH_TOKEN" = 'secret-sentinel' ]
[ "$SENTRY_ORG" = studio ] && [ "$SENTRY_PROJECT" = reader ]
[ "$SENTRY_FORCE_ENV_TOKEN" = 1 ]
[ "$SENTRY_CLI_NO_TELEMETRY" = 1 ]
[ -z "${SENTRY_DSN:-}${SENTRY_URL:-}${SENTRY_HOST:-}${POSTHOG_PERSONAL_API_KEY:-}" ]
if [ "$#" = 5 ] && [ "$*" = 'org view studio --fresh --json' ]; then
  printf '%s\n' '{"id":"10","slug":"studio"}'
else
  printf 'HTTP 403 %s\n' "$SENTRY_AUTH_TOKEN" >&2
  exit 30
fi
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let cli = Cli {
            private,
            executable,
            token: "secret-sentinel".into(),
        };
        // These independent process fixtures test scoping and redaction, not latency.
        let deadline = || Deadline(std::time::Instant::now() + Duration::from_secs(30));
        let org = cli
            .call(
                &target(),
                &["org", "view", "studio", "--fresh", "--json"],
                deadline(),
            )
            .unwrap();
        assert_eq!(org["slug"], "studio");
        let denied = cli
            .call(
                &target(),
                &["project", "view", "studio/reader", "--fresh", "--json"],
                deadline(),
            )
            .unwrap_err();
        assert_eq!(denied.code, "provider_access_denied");
        assert!(!denied.message.contains("secret-sentinel"));
    }

    fn target() -> Target<'static> {
        Target {
            org: "studio",
            project: "reader",
            project_id: None,
            team: Some("ios"),
            platform: Some(PLATFORM),
        }
    }

    // cli@4.7.0 packages/cli/src/commands/{org/view,team/list,project/*}.ts
    // and src/lib/org-list.ts. Project view is an array, unlike creation.
    fn response(args: &[&str], exists: bool) -> Outcome<Value> {
        Ok(match args {
            ["org", "view", "studio", "--fresh", "--json"] => {
                json!({"id":"10","slug":"studio","orgRole":"owner"})
            }
            [
                "team",
                "list",
                "studio/",
                "--limit",
                "100",
                "--fresh",
                "--json",
            ] => json!({"data":[{"id":"20","orgSlug":"studio","slug":"ios"}],"hasMore":false}),
            [
                "project",
                "list",
                "studio/",
                "--limit",
                "100",
                "--fresh",
                "--json",
            ] if exists => {
                json!({"data":[{"id":"30","orgSlug":"studio","slug":"reader","name":"reader"}],"hasMore":false})
            }
            [
                "project",
                "list",
                "studio/",
                "--limit",
                "100",
                "--fresh",
                "--json",
            ] => json!({"data":[],"hasMore":false}),
            ["project", "view", "studio/reader", "--fresh", "--json"] if exists => {
                json!([{"id":"30","slug":"reader","platform":"apple-ios","organization":{"id":"10","slug":"studio"},"teams":[{"id":"20","slug":"ios"}],"dsn":"https://private-sentinel@o10.ingest.sentry.io/30"}])
            }
            _ => panic!("Unexpected call: {args:?}"),
        })
    }

    #[test]
    fn session_requires_exact_access_and_does_not_report_dsn_or_sdk_readiness() {
        let mut scope = target();
        assert!(session_binding(&scope, &mut |_| panic!("no listing")).is_err());
        scope.project_id = Some("30".into());
        assert!(session_binding(&scope, &mut |a| response(a, true)).is_err());
        let mut with_access = |a: &[&str]| {
            let mut reply = response(a, true)?;
            if a[0] == "project" {
                reply[0]["hasAccess"] = json!(true);
            }
            Ok(reply)
        };
        let observed = session_binding(&scope, &mut with_access).unwrap();
        assert!(observed.evidence["sdk_verified"].is_null());
        assert!(!observed.evidence.to_string().contains("private-sentinel"));
        scope.project_id = Some("31".into());
        assert!(session_binding(&scope, &mut with_access).is_err());
    }

    #[test]
    fn approved_create_and_verified_readback_never_adopt_by_slug() {
        let mut scope = target();
        let mut plan = discover(&scope, &mut |a| response(a, false), |_| false).unwrap();
        let action = plan.changes.pop().unwrap();
        let mut created = false;
        let receipt = create(&scope, &action, &mut |args| {
            if args.starts_with(&["project","create"]) {
                assert_eq!(args, ["project","create","studio/reader:apple-ios","--team","ios","--no-default-rules","--json"]);
                assert!(!created);
                created = true;
                Ok(json!({"orgSlug":"studio","teamSlug":"ios","project":{"id":"30","platform":"apple-ios","slug":"reader"}}))
            } else { response(args, false) }
        }, || Ok(())).unwrap();
        let mut observed = discover(&scope, &mut |a| response(a, created), |_| true).unwrap();
        assert!(observed.changes.is_empty() && !observed.blockers.is_empty());
        assert!(super::observed(&action, &observed, Some(&receipt)));
        assert!(!super::observed(&action, &observed, Some("31")));
        observed.evidence["team_id"] = json!("21");
        assert!(!super::observed(&action, &observed, None));
        assert_eq!(
            observed.evidence["manifest_patch"]["app"]["sentry_project_id"],
            "30"
        );
        assert_eq!(
            create(&scope, &action, &mut |a| response(a, true), || panic!(
                "prewrite must not run for stale state"
            ))
            .unwrap_err()
            .code,
            "stale_plan"
        );
        scope.project_id = Some("30".into());
        let ready = discover(&scope, &mut |a| response(a, true), |dsn| {
            dsn == "https://private-sentinel@o10.ingest.sentry.io/30"
        })
        .unwrap();
        assert!(ready.blockers.is_empty() && ready.changes.is_empty());
        assert_eq!(ready.evidence["project_id"], "30");
        assert!(
            !serde_json::to_string(&ready)
                .unwrap()
                .contains("private-sentinel")
        );
        let missing = discover(&scope, &mut |a| response(a, true), |_| false).unwrap();
        assert!(!missing.blockers.is_empty() && missing.evidence["bound"] == true);
    }

    #[test]
    fn wrong_owner_missing_team_and_incomplete_list_cannot_authorize_creation() {
        for what in [
            "denied",
            "partial",
            "wrong-org",
            "wrong-team",
            "wrong-id",
            "partial-view",
            "duplicate-row",
            "conflicting-slug",
        ] {
            let result = discover(
                &target(),
                &mut |args| {
                    let mut value = response(args, true)?;
                    match (what, args[0], args[1]) {
                        ("denied", "project", "list") => return Err(access()),
                        ("partial", "project", "list") => value = json!({"data":[],"hasMore":true}),
                        ("wrong-org", "project", "view") => {
                            value[0]["organization"]["id"] = json!("11")
                        }
                        ("wrong-team", "project", "view") => {
                            value[0]["teams"][0]["id"] = json!("21")
                        }
                        ("wrong-id", "project", "view") => value[0]["id"] = json!("99"),
                        ("partial-view", "project", "view") => value = json!([]),
                        ("duplicate-row", "project", "list") => {
                            value["data"] = json!([
                                {"id":"30","orgSlug":"studio","slug":"a","name":"a"},
                                {"id":"30","orgSlug":"studio","slug":"b","name":"b"}
                            ]);
                        }
                        ("conflicting-slug", "project", "list") => {
                            value["data"][0]["slug"] = json!("Reader");
                            value["data"][0]["name"] = json!("Reader iOS");
                        }
                        _ => {}
                    }
                    Ok(value)
                },
                |_| true,
            );
            assert!(result.is_err(), "{what}");
        }
    }

    #[test]
    fn ambiguous_create_is_not_retried_and_readback_reconciles() {
        let action = discover(&target(), &mut |a| response(a, false), |_| false)
            .unwrap()
            .changes
            .remove(0);
        let mut writes = 0;
        let authorized = std::cell::Cell::new(false);
        let result = create(
            &target(),
            &action,
            &mut |args| {
                if args.starts_with(&["project", "create"]) {
                    assert!(authorized.get());
                    writes += 1;
                    return Err(Failed::new("timeout", "No result"));
                }
                response(args, false)
            },
            || {
                authorized.set(true);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(writes, 1);
        assert!(
            discover(&target(), &mut |a| response(a, true), |_| false)
                .unwrap()
                .changes
                .is_empty()
        );
        assert_eq!(
            discover(&target(), &mut |a| response(a, false), |_| false)
                .unwrap()
                .changes,
            [action]
        );
    }

    #[test]
    fn sdk_requires_approved_private_literal_and_single_safe_include() {
        assert!(!public_dsn(
            "https://key:secret@o10.ingest.sentry.io/30",
            "30"
        ));
        assert!(!public_dsn("https://key@o10.ingest.sentry.io/31", "30"));
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let base = root.join("Base.xcconfig");
        let approved = root.join("Private.xcconfig");
        let expected = [
            ("POSTHOG_HOST", "https://eu.i.posthog.com"),
            ("POSTHOG_API_KEY", "phc_example"),
        ];
        let matches = || verify_config(root, &base, "Private.xcconfig", &expected).is_some();
        fs::write(&base, "#include? \"Private.xcconfig\"\n").unwrap();
        fs::write(
            &approved,
            "POSTHOG_HOST = https:/$()/eu.i.posthog.com\nPOSTHOG_API_KEY = phc_example\n",
        )
        .unwrap();
        fs::set_permissions(&approved, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches());
        for replacement in [
            "POSTHOG_HOST = https://eu.i.posthog.com\nPOSTHOG_API_KEY = phc_example",
            "POSTHOG_HOST = https:/$()/eu.i.posthog.com\nPOSTHOG_API_KEY = $(DYNAMIC)",
            "POSTHOG_HOST = https:/$()/eu.i.posthog.com\nPOSTHOG_API_KEY = phc_example\nPOSTHOG_API_KEY = other",
            "#include \"Other.xcconfig\"\nPOSTHOG_HOST = https:/$()/eu.i.posthog.com\nPOSTHOG_API_KEY = phc_example",
            "POSTHOG_HOST = https:/$()/eu.i.posthog.com\nPOSTHOG_API_KEY = phc_example\nRC_API_KEY = sk_private",
        ] {
            fs::write(&approved, replacement).unwrap();
            assert!(!matches());
        }
        fs::write(
            &approved,
            "POSTHOG_HOST = https:/$()/eu.i.posthog.com\nPOSTHOG_API_KEY = phc_example\n",
        )
        .unwrap();
        fs::write(
            &base,
            "#include \"Private.xcconfig\"\nPOSTHOG_HOST[sdk=iphoneos*] = other",
        )
        .unwrap();
        assert!(!matches());
        fs::write(&base, "#include \"Private.xcconfig\"").unwrap();
        fs::rename(&approved, root.join("Other.xcconfig")).unwrap();
        symlink(root.join("Other.xcconfig"), &approved).unwrap();
        assert!(!matches());
    }

    #[test]
    fn sdk_evidence_is_tied_to_release_target_and_linked_package() {
        let project = Path::new("/example/App.xcodeproj");
        let mut pbx = json!({
            "T":{"buildConfigurationList":"L","packageProductDependencies":["D"],"buildPhases":["F"]},
            "D":{"isa":"XCSwiftPackageProductDependency","productName":"RevenueCat","package":"P"},
            "P":{"isa":"XCRemoteSwiftPackageReference","repositoryURL":"https://github.com/RevenueCat/purchases-ios.git"},
            "F":{"isa":"PBXFrameworksBuildPhase","files":["X"]},
            "X":{"isa":"PBXBuildFile","productRef":"D"},
            "L":{"buildConfigurations":["C"]},
            "C":{"name":"Release","buildSettings":{},"baseConfigurationReference":"B"},
            "B":{"isa":"PBXFileReference","sourceTree":"SOURCE_ROOT","path":"Base.xcconfig"}
        });
        let base = |obj: &Value| {
            release_base(
                project,
                obj.as_object().unwrap(),
                &obj["T"],
                "REVENUECAT_API_KEY",
                &[("REVENUECAT_API_KEY", "example")],
            )
        };
        assert_eq!(base(&pbx), Some(PathBuf::from("/example/Base.xcconfig")));
        pbx["C"]["buildSettings"]["REVENUECAT_API_KEY"] = json!("override");
        assert!(base(&pbx).is_none());
        pbx["C"]["buildSettings"] = json!({});
        pbx["F"]["files"] = json!([]);
        assert!(base(&pbx).is_none());
    }
}
