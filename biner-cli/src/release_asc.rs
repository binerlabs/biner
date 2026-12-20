use crate::{
    archive::{Context, Identity},
    config,
    operation::{self, Deadline, Failed, Outcome},
    process,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub(crate) const ASC_VERSION: &str = "7.16.0";
const READ_WRITE_GUARD: &str =
    r#"(version 1) (allow default) (deny file-write* (require-not (literal "/dev/null")))"#;

pub(crate) struct Response {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub(crate) trait Transport {
    fn call(&mut self, mutate: bool, args: &[&OsStr], deadline: Deadline) -> Outcome<Response>;
}

pub(crate) struct Cli {
    executable: PathBuf,
    scoped_config: PathBuf,
}

impl Cli {
    pub fn verify(ctx: &Context<'_>) -> Outcome<Self> {
        Self::verify_root(&ctx.root, ctx.deadline)
    }

    pub fn verify_root(root: &Path, deadline: Deadline) -> Outcome<Self> {
        let scoped_config = config::asc_config(root);
        if config::secret(&scoped_config) != config::Secret::Safe
            || scoped_config
                .parent()
                .is_none_or(|p| operation::owned_path(root, p, true).is_err())
        {
            return Err(Failed::blocked(
                "asc_credentials_unavailable",
                "Configure the project's owner-only .asc/config.json. Global accounts and Keychain are not used.",
            ));
        }
        let executable = trusted_tool(
            &mut process::Tools::new(Some(root)),
            "asc",
            "asc_unavailable",
        )?
        .to_owned();
        let mut cli = Self {
            executable,
            scoped_config,
        };
        let mut version = cli.command(false);
        version.env_remove("ASC_CONFIG_PATH").arg("--version");
        let version = operation::capture(version, deadline.capped(Duration::from_secs(5)), 8192)?;
        if !version.status.success()
            || version.truncated
            || std::str::from_utf8(&version.stdout)
                .ok()
                .and_then(|s| s.split_ascii_whitespace().next())
                != Some(ASC_VERSION)
        {
            return Err(Failed::blocked(
                "asc_contract_unsupported",
                "This release adapter supports ASC CLI 7.16.0 only.",
            ));
        }
        // Check once more before providing credentials to the transport.
        cli.scoped_config = cli.scoped_config.canonicalize().map_err(|_| {
            Failed::blocked(
                "asc_credentials_unavailable",
                "Could not verify the scoped ASC configuration path.",
            )
        })?;
        Ok(cli)
    }

    fn command(&self, mutate: bool) -> Command {
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        self.configure(&mut cmd, mutate, READ_WRITE_GUARD);
        cmd
    }

    fn configure(&self, cmd: &mut Command, mutate: bool, guard: &str) {
        cmd.args(["-p", guard])
            .arg(&self.executable)
            .current_dir(process::EMPTY)
            .env_clear()
            .envs([
                ("PATH", process::SYSTEM_PATH),
                ("HOME", process::EMPTY),
                ("XDG_CONFIG_HOME", process::EMPTY),
                ("XDG_CACHE_HOME", process::EMPTY),
                ("XDG_STATE_HOME", process::EMPTY),
                ("LC_ALL", "C"),
                ("ASC_BYPASS_KEYCHAIN", "1"),
                ("ASC_MAX_RETRIES", "0"),
                ("DO_NOT_TRACK", "1"),
                ("CI", "1"),
            ])
            .env("ASC_CONFIG_PATH", &self.scoped_config)
            .args(["--strict-auth", "--no-telemetry", "--error-format", "json"]);
        if !mutate {
            cmd.arg("--read-only");
        }
    }

    pub fn file_call(
        &self,
        mutate: bool,
        args: &[&OsStr],
        output_dir: &Path,
        d: Deadline,
    ) -> Outcome<Response> {
        let meta = output_dir.symlink_metadata()?;
        let path = output_dir.to_str().ok_or_else(contract)?;
        if !meta.is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o077 != 0
            || output_dir.canonicalize()? != output_dir
            || path.contains(['"', '\\'])
            || path.chars().any(char::is_control)
        {
            return Err(contract());
        }
        let guard = format!(
            r#"(version 1) (allow default) (deny file-write* (require-all (require-not (literal "/dev/null")) (require-not (subpath "{path}"))))"#
        );
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        self.configure(&mut cmd, mutate, &guard);
        cmd.env("TMPDIR", output_dir);
        if args.first() == Some(&OsStr::new("cloudkit")) {
            if mutate {
                return Err(contract());
            }
            let token = std::env::var("CLOUDKIT_MANAGEMENT_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    Failed::blocked(
                        "cloudkit_credentials_missing",
                        "Provide a scoped CloudKit management token.",
                    )
                })?;
            cmd.env_remove("ASC_CONFIG_PATH")
                .env("CLOUDKIT_MANAGEMENT_TOKEN", token);
        }
        if args.starts_with(&[OsStr::new("analytics"), OsStr::new("sales")]) {
            let number = std::env::var("ASC_VENDOR_NUMBER")
                .ok()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| {
                    Failed::blocked(
                        "vendor_number_missing",
                        "Provide the verified numeric ASC vendor number.",
                    )
                })?;
            cmd.env("ASC_VENDOR_NUMBER", number);
        }
        cmd.args(args);
        let out = operation::capture_with_stderr(cmd, d, 4 * 1024 * 1024, 64 * 1024)?;
        if out.truncated {
            return Err(contract());
        }
        Ok(Response {
            code: out.status.code().ok_or_else(contract)?,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}

impl Transport for Cli {
    fn call(&mut self, mutate: bool, args: &[&OsStr], deadline: Deadline) -> Outcome<Response> {
        let mut cmd = self.command(mutate);
        cmd.args(args).args(["--output", "json"]);
        let deadline = if mutate {
            deadline
        } else {
            deadline.capped(Duration::from_secs(30))
        };
        let out = operation::capture_with_stderr(cmd, deadline, 4 * 1024 * 1024, 64 * 1024)?;
        if out.truncated {
            return Err(contract());
        }
        Ok(Response {
            code: out.status.code().ok_or_else(contract)?,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}

pub(crate) fn trusted_tool<'a>(
    tools: &'a mut process::Tools,
    name: &'static str,
    code: &'static str,
) -> Outcome<&'a Path> {
    let path = tools.resolve(name).ok_or_else(|| {
        Failed::blocked(code, format!("No eligible {name} executable on PATH. Select an executable outside the project using an absolute PATH directory."))
    })?;
    if !trusted_executable(path) {
        return Err(Failed::blocked(
            code,
            format!(
                "Found {name} but its resolved path is not trusted. Use a verified binary outside the project: the file and each parent directory must be owned by you or root and not writable by others; the file must not be group-writable, and a parent directory may be group-writable only when its group is admin and you are a member (as in a standard Homebrew install). Do not change shared directory permissions."
            ),
        ));
    }
    Ok(path)
}

/// Trust rule for a resolved tool executable. Unlike [`trusted`], a parent
/// directory may be group-writable when its group is the local `admin` group
/// and the current user belongs to it, which covers Homebrew prefixes.
pub(crate) fn trusted_executable(executable: &Path) -> bool {
    let euid = unsafe { libc::geteuid() };
    let mut admin = None;
    executable.is_absolute()
        && executable.ancestors().enumerate().all(|(depth, p)| {
            p.symlink_metadata().is_ok_and(|m| {
                let leaf = depth == 0;
                let shared = !leaf
                    && m.mode() & 0o020 != 0
                    && *admin.get_or_insert_with(member_admin_gid) == Some(m.gid());
                executable_entry_trusted(m.uid(), m.mode(), m.is_symlink(), leaf, euid, shared)
            })
        })
}

/// `shared` means the entry is a parent directory owned by the admin group
/// that the current user belongs to.
fn executable_entry_trusted(
    uid: u32,
    mode: u32,
    symlink: bool,
    leaf: bool,
    euid: u32,
    shared: bool,
) -> bool {
    !symlink
        && (uid == 0 || uid == euid)
        && mode & 0o002 == 0
        && (mode & 0o020 == 0 || (!leaf && shared))
}

/// The gid of the `admin` group when the current process is a member.
fn member_admin_gid() -> Option<libc::gid_t> {
    let mut group = std::mem::MaybeUninit::<libc::group>::uninit();
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut found = std::ptr::null_mut();
    let rc = unsafe {
        libc::getgrnam_r(
            c"admin".as_ptr(),
            group.as_mut_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    if rc != 0 || found.is_null() {
        return None;
    }
    let gid = unsafe { group.assume_init_ref() }.gr_gid;
    if unsafe { libc::getegid() } == gid {
        return Some(gid);
    }
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    let mut groups = vec![0 as libc::gid_t; usize::try_from(count).ok()?];
    let count = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
    groups.truncate(usize::try_from(count).ok()?);
    groups.contains(&gid).then_some(gid)
}

pub(crate) fn trusted(executable: &Path) -> bool {
    executable.is_absolute()
        && executable.ancestors().all(|p| {
            p.symlink_metadata().is_ok_and(|m| {
                (m.uid() == 0 || m.uid() == unsafe { libc::geteuid() })
                    && m.mode() & 0o022 == 0
                    && !m.is_symlink()
            })
        })
}

#[cfg(test)]
mod trust_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const EUID: u32 = 501;

    #[test]
    fn admin_group_writable_parent_is_trusted_only_for_members() {
        assert!(executable_entry_trusted(
            EUID, 0o40775, false, false, EUID, true
        ));
        assert!(executable_entry_trusted(
            0, 0o40775, false, false, EUID, true
        ));
        // Not admin, or admin but the user is not a member.
        assert!(!executable_entry_trusted(
            EUID, 0o40775, false, false, EUID, false
        ));
        // Foreign owner.
        assert!(!executable_entry_trusted(
            502, 0o40775, false, false, EUID, true
        ));
        // Symlinked ancestor.
        assert!(!executable_entry_trusted(
            EUID, 0o40755, true, false, EUID, true
        ));
    }

    #[test]
    fn world_writable_parent_and_group_writable_leaf_are_rejected() {
        assert!(!executable_entry_trusted(
            EUID, 0o40777, false, false, EUID, true
        ));
        assert!(!executable_entry_trusted(
            EUID, 0o40757, false, false, EUID, false
        ));
        assert!(!executable_entry_trusted(
            EUID, 0o100775, false, true, EUID, true
        ));
        assert!(!executable_entry_trusted(
            EUID, 0o100757, false, true, EUID, true
        ));
        assert!(executable_entry_trusted(
            EUID, 0o100755, false, true, EUID, false
        ));
    }

    fn tool_dir() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let bin = root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let exe = bin.join("tool");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        (temp, bin, exe)
    }

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn filesystem_rules_for_tool_executables() {
        let (_temp, bin, exe) = tool_dir();
        assert!(trusted_executable(&exe));
        chmod(&bin, 0o777);
        assert!(!trusted_executable(&exe));
        chmod(&bin, 0o755);
        chmod(&exe, 0o775);
        assert!(!trusted_executable(&exe));
        chmod(&exe, 0o755);
        // New directories inherit the temp parent's group, normally not admin.
        if member_admin_gid() != Some(bin.metadata().unwrap().gid()) {
            chmod(&bin, 0o775);
            assert!(!trusted_executable(&exe));
        }
    }

    #[test]
    fn admin_group_writable_directory_is_trusted_for_members() {
        // Only hosts where the current user is in admin can create this state.
        let Some(admin) = member_admin_gid() else {
            return;
        };
        let (_temp, bin, exe) = tool_dir();
        let path = std::ffi::CString::new(bin.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::chown(path.as_ptr(), u32::MAX, admin) }, 0);
        chmod(&bin, 0o775);
        assert!(trusted_executable(&exe));
        assert!(!trusted(&exe));
        chmod(&bin, 0o777);
        assert!(!trusted_executable(&exe));
    }
}

fn contract() -> Failed {
    Failed::blocked(
        "asc_evidence_unverified",
        "ASC did not return complete evidence for the exact selected app, version or build. No unverified response authorizes a write.",
    )
}

#[derive(Deserialize)]
struct ApiError {
    schema_version: u8,
    error: ApiErrorBody,
}
#[derive(Deserialize)]
struct ApiErrorBody {
    exit_code: i32,
    http_status: Option<u16>,
}

pub(crate) fn response_failure(response: &Response) -> Failed {
    let status = std::str::from_utf8(&response.stderr)
        .ok()
        .and_then(|s| {
            serde_json::from_str::<ApiError>(s.lines().rev().find(|l| !l.trim().is_empty())?).ok()
        })
        .filter(|e| e.schema_version == 1 && e.error.exit_code == response.code)
        .and_then(|e| e.error.http_status);
    match status {
        Some(401) => Failed::blocked(
            "asc_authentication_failed",
            "ASC rejected the scoped credential.",
        ),
        Some(403 | 404) => Failed::blocked(
            "asc_access_denied",
            "ASC denied scoped access or did not find the exact requested resource.",
        ),
        Some(429) => Failed::blocked(
            "asc_rate_limited",
            "ASC rate limited the request. Reconcile remote state before resuming; no write was automatically replayed by Biner.",
        ),
        Some(409 | 422) => Failed::blocked(
            "asc_conflict",
            "ASC rejected the current action. Check the exact resource state and reconcile before resuming.",
        ),
        _ => Failed::blocked(
            "asc_operation_unverified",
            "ASC failed or did not return a usable result. If a write was attempted, reconcile before resuming.",
        ),
    }
}

pub(crate) fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReleaseType {
    Manual,
    Automatic,
    Scheduled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VersionState {
    Editable,
    Submitted,
    InReview,
    Approved,
    Distributing,
    Released,
    Ineligible,
}

impl VersionState {
    pub fn parse(state: &str) -> Self {
        match state {
            "PREPARE_FOR_SUBMISSION" | "READY_FOR_REVIEW" => Self::Editable,
            "WAITING_FOR_REVIEW" => Self::Submitted,
            "IN_REVIEW" => Self::InReview,
            "PENDING_DEVELOPER_RELEASE" => Self::Approved,
            "PENDING_APPLE_RELEASE"
            | "PROCESSING_FOR_DISTRIBUTION"
            | "PROCESSING_FOR_APP_STORE" => Self::Distributing,
            "READY_FOR_DISTRIBUTION" | "READY_FOR_SALE" => Self::Released,
            _ => Self::Ineligible,
        }
    }
}

pub(crate) struct Version {
    pub id: String,
    pub state: VersionState,
    pub release: ReleaseType,
    pub earliest_release_date: Option<String>,
    pub attached: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuildState {
    Ready,
    Processing,
    Invalid,
}

pub(crate) struct Build {
    pub id: String,
    pub state: BuildState,
}

pub(crate) struct Upload {
    pub id: String,
    pub state: BuildState,
    pub build_id: Option<String>,
}

pub(crate) struct Draft {
    pub id: String,
    pub version: Option<String>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct ReviewItem {
    pub id: String,
    pub version: Option<String>,
    ready_iap_version: Option<String>,
    ready_subscription_version: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) enum Readiness<'a> {
    AttachOnly,
    Submit(&'a [ReviewItem]),
}

#[derive(Deserialize)]
struct Linked {
    #[serde(rename = "type")]
    kind: String,
    id: String,
}

#[derive(Deserialize)]
struct Resource {
    #[serde(flatten)]
    link: Linked,
    #[serde(default)]
    attributes: Value,
    #[serde(default)]
    relationships: Value,
}

impl Resource {
    fn id(&self, kind: &str) -> Outcome<&str> {
        if self.link.kind == kind && identifier(&self.link.id) {
            Ok(&self.link.id)
        } else {
            Err(contract())
        }
    }

    fn review_relation(&self, field: &str, kind: &str) -> Outcome<Option<&str>> {
        // ASC can represent an empty to-one review relationship with both fields blank.
        let data = &self.relationships[field]["data"];
        if data["type"] == "" && data["id"] == "" {
            return Ok(None);
        }
        self.relation(field, kind)
    }

    fn relation(&self, field: &str, kind: &str) -> Outcome<Option<&str>> {
        let data = &self.relationships[field]["data"];
        if data.is_null() {
            return Ok(None);
        }
        if data["type"] != kind {
            return Err(contract());
        }
        Ok(Some(
            data["id"]
                .as_str()
                .filter(|id| identifier(id))
                .ok_or_else(contract)?,
        ))
    }
}

#[derive(Deserialize)]
struct Data<T> {
    data: T,
    #[serde(default)]
    links: Value,
    #[serde(default)]
    errors: Value,
    #[serde(default)]
    meta: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Validation {
    app_id: String,
    version_id: String,
    version_string: String,
    platform: String,
    strict: bool,
    summary: ValidationSummary,
    checks: Option<Vec<Check>>,
}
#[derive(Deserialize)]
struct ValidationSummary {
    errors: usize,
    warnings: usize,
    blocking: usize,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Check {
    id: String,
    severity: String,
    resource_type: Option<String>,
    resource_id: Option<String>,
    field: Option<String>,
}

impl Check {
    fn subscription_warning_id(&self, code: &str, field: &str) -> Option<&str> {
        if self.id == code
            && self.severity == "warning"
            && self.resource_type.as_deref() == Some("subscription")
            && self.field.as_deref() == Some(field)
        {
            self.resource_id.as_deref().filter(|id| identifier(id))
        } else {
            None
        }
    }

    fn iap_status_warning_id(&self) -> Option<&str> {
        if self.id == "iap.review_readiness.needs_attention"
            && self.severity == "warning"
            && self.resource_type.as_deref() == Some("inAppPurchaseV2")
            && self.field.as_deref() == Some("state")
        {
            self.resource_id.as_deref().filter(|id| identifier(id))
        } else {
            None
        }
    }
}

pub(crate) struct Asc<T>(pub T);

impl<T: Transport> Asc<T> {
    fn call(
        &mut self,
        mutate: bool,
        args: &[impl AsRef<OsStr>],
        deadline: Deadline,
    ) -> Outcome<Response> {
        let args = args.iter().map(AsRef::as_ref).collect::<Vec<_>>();
        self.0.call(mutate, &args, deadline)
    }

    pub(crate) fn parse<R: serde::de::DeserializeOwned>(
        &mut self,
        mutate: bool,
        args: &[impl AsRef<OsStr>],
        deadline: Deadline,
    ) -> Outcome<R> {
        let reply = self.call(mutate, args, deadline)?;
        if reply.code != 0 {
            return Err(response_failure(&reply));
        }
        serde_json::from_slice(&reply.stdout).map_err(|_| contract())
    }

    fn list(&mut self, args: &[&str], deadline: Deadline) -> Outcome<Vec<Resource>> {
        let page: Data<Vec<Resource>> = self.parse(false, args, deadline)?;
        if page.data.len() > 2000
            || !page.errors.is_null()
            || !page.links["next"].is_null() && page.links["next"] != ""
            || page.meta["paging"]["total"]
                .as_u64()
                .is_some_and(|n| n != page.data.len() as u64)
        {
            return Err(contract());
        }
        Ok(page.data)
    }

    pub fn bind_app(
        &mut self,
        identity: &Identity,
        declared: Option<&str>,
        team: &str,
        d: Deadline,
    ) -> Outcome<String> {
        self.bind_bundle(&identity.bundle_id, declared, team, d)
    }

    pub fn bind_bundle(
        &mut self,
        bundle_id: &str,
        declared: Option<&str>,
        team: &str,
        d: Deadline,
    ) -> Outcome<String> {
        let fail = || {
            Failed::blocked(
                "asc_app_team_mismatch",
                "ASC did not prove the exact app ID, bundle ID and developer team under the scoped account.",
            )
        };
        let apps = self.list(&["apps", "list", "--bundle-id", bundle_id, "--paginate"], d)?;
        let [app] = apps.as_slice() else {
            return Err(fail());
        };
        let app_id = app.id("apps")?;
        if app.attributes["bundleId"] != bundle_id
            || !app_id.bytes().all(|b| b.is_ascii_digit())
            || declared.is_some_and(|id| id != app_id)
        {
            return Err(fail());
        }
        let bindings = self.list(
            &[
                "bundle-ids",
                "list",
                "--identifier",
                bundle_id,
                "--paginate",
            ],
            d,
        )?;
        let [binding] = bindings.as_slice() else {
            return Err(fail());
        };
        binding.id("bundleIds")?;
        // Apple rejects include=app on bundleIds. Without a direct link, require
        // a pinned numeric app and two unique, exact matches in the same account.
        let linked = match binding.relationships.get("app") {
            Some(_) => binding.relation("app", "apps")? == Some(app_id),
            None => declared == Some(app_id),
        };
        if binding.attributes["identifier"] != bundle_id
            || binding.attributes["seedId"] != team
            || !matches!(
                binding.attributes["platform"].as_str(),
                Some("IOS" | "UNIVERSAL")
            )
            || !linked
        {
            return Err(fail());
        }
        Ok(app_id.into())
    }

    pub fn version(&mut self, app: &str, identity: &Identity, d: Deadline) -> Outcome<Version> {
        self.version_observation(app, identity, d).map(|(v, _)| v)
    }

    pub fn version_observation(
        &mut self,
        app: &str,
        identity: &Identity,
        d: Deadline,
    ) -> Outcome<(Version, String)> {
        let versions = self.list(
            &[
                "versions",
                "list",
                "--app",
                app,
                "--platform",
                "IOS",
                "--version",
                &identity.version,
                "--include",
                "app",
                "--paginate",
            ],
            d,
        )?;
        let [row] = versions.as_slice() else {
            return Err(Failed::blocked(
                "asc_version_unverified",
                "The exact existing iOS App Store version was not found uniquely.",
            ));
        };
        let id = row.id("appStoreVersions")?;
        if row.attributes["versionString"] != identity.version
            || row.attributes["platform"] != "IOS"
            || row.relation("app", "apps")? != Some(app)
        {
            return Err(contract());
        }
        let state = row.attributes["appVersionState"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| row.attributes["appStoreState"].as_str())
            .ok_or_else(contract)?;
        let release = match row.attributes["releaseType"].as_str() {
            Some("MANUAL") => ReleaseType::Manual,
            Some("AFTER_APPROVAL") => ReleaseType::Automatic,
            Some("SCHEDULED") => ReleaseType::Scheduled,
            _ => {
                return Err(Failed::blocked(
                    "asc_release_mode_unknown",
                    "ASC did not report a supported approved release mode.",
                ));
            }
        };
        let path = format!("/v1/appStoreVersions/{id}/relationships/build");
        let response: Data<Option<Linked>> = self.parse(false, &["api", "GET", &path], d)?;
        let attached = response
            .data
            .map(|linked| {
                if linked.kind == "builds" && identifier(&linked.id) {
                    Ok(linked.id)
                } else {
                    Err(contract())
                }
            })
            .transpose()?;
        Ok((
            Version {
                id: id.into(),
                state: VersionState::parse(state),
                release,
                earliest_release_date: row.attributes["earliestReleaseDate"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                attached,
            },
            state.into(),
        ))
    }

    pub fn builds(
        &mut self,
        app: &str,
        identity: &Identity,
        d: Deadline,
    ) -> Outcome<Option<Build>> {
        let rows = self.list(
            &[
                "builds",
                "list",
                "--app",
                app,
                "--version",
                &identity.version,
                "--build-number",
                &identity.build_number,
                "--platform",
                "IOS",
                "--processing-state",
                "all",
                "--paginate",
            ],
            d,
        )?;
        match rows.as_slice() {
            [] => Ok(None),
            [item] if item.attributes["version"] == identity.build_number => {
                let state = match (
                    item.attributes["processingState"].as_str(),
                    item.attributes["expired"].as_bool(),
                ) {
                    (Some("VALID"), Some(false)) => BuildState::Ready,
                    (Some("PROCESSING"), Some(false)) => BuildState::Processing,
                    (Some("FAILED" | "INVALID"), _) | (_, Some(true)) => BuildState::Invalid,
                    _ => return Err(contract()),
                };
                Ok(Some(Build {
                    id: item.id("builds")?.into(),
                    state,
                }))
            }
            _ => Err(contract()),
        }
    }

    fn upload_rows(
        &mut self,
        app: &str,
        identity: &Identity,
        d: Deadline,
    ) -> Outcome<Vec<Resource>> {
        self.list(
            &[
                "builds",
                "uploads",
                "list",
                "--app",
                app,
                "--cf-bundle-short-version",
                &identity.version,
                "--cf-bundle-version",
                &identity.build_number,
                "--platform",
                "IOS",
                "--paginate",
            ],
            d,
        )
    }

    pub fn uploads(
        &mut self,
        app: &str,
        identity: &Identity,
        d: Deadline,
    ) -> Outcome<Option<String>> {
        match self.upload_rows(app, identity, d)?.as_slice() {
            [] => Ok(None),
            [item] => Ok(Some(upload_identity(item, identity)?.into())),
            _ => Err(contract()),
        }
    }

    /// Returns the only matching upload when it is an empty reservation: `AWAITING_UPLOAD`,
    /// no build and no upload files. `xcodebuild -exportArchive` creates such a slot during
    /// its App Store symbols step without uploading the IPA.
    pub fn empty_reservation(
        &mut self,
        app: &str,
        identity: &Identity,
        d: Deadline,
    ) -> Outcome<Option<String>> {
        let rows = self.upload_rows(app, identity, d)?;
        let [row] = rows.as_slice() else {
            return Ok(None);
        };
        let id = upload_identity(row, identity)?.to_owned();
        let path = format!("/v1/buildUploads/{id}");
        let current: Data<Resource> =
            self.parse(false, &["api", "GET", &path, "--query", "include=build"], d)?;
        if upload_identity(&current.data, identity)? != id
            || current.data.attributes["state"]["state"] != "AWAITING_UPLOAD"
            || current.data.relation("build", "builds")?.is_some()
        {
            return Ok(None);
        }
        let files: Data<Vec<Value>> = self.parse(
            false,
            &["api", "GET", &format!("{path}/buildUploadFiles")],
            d,
        )?;
        let empty = files.data.is_empty()
            && files.meta["paging"]["total"]
                .as_u64()
                .is_none_or(|n| n == 0);
        Ok(empty.then_some(id))
    }

    /// Deletes an empty reservation found by `empty_reservation`; callers read back absence.
    pub fn discard_reservation(&mut self, id: &str, d: Deadline) -> Outcome {
        if !identifier(id) {
            return Err(contract());
        }
        self.mutate(&["builds", "uploads", "delete", "--id", id, "--confirm"], d)
    }

    // Status may observe a completed build alongside an abandoned upload slot.
    // A release must still reject non-unique attempts, even with this evidence.
    pub fn observed_upload(
        &mut self,
        app: &str,
        identity: &Identity,
        build: Option<&Build>,
        d: Deadline,
    ) -> Outcome<(Option<Upload>, usize)> {
        let rows = self.upload_rows(app, identity, d)?;
        let id = match rows.as_slice() {
            [] => return Ok((None, 0)),
            [item] => upload_identity(item, identity)?,
            _ => {
                let mut ids = std::collections::BTreeSet::new();
                let mut complete = None;
                for row in &rows {
                    let id = upload_identity(row, identity)?;
                    if !ids.insert(id) {
                        return Err(contract());
                    }
                    match row.attributes["state"]["state"].as_str() {
                        Some("COMPLETE") if complete.is_none() => complete = Some(id),
                        Some("AWAITING_UPLOAD") if row.relation("build", "builds")?.is_none() => (),
                        _ => return Err(contract()),
                    }
                }
                complete.ok_or_else(contract)?
            }
        };
        let upload = self.upload_state(id, identity, d)?;
        if rows.len() > 1
            && (upload.state != BuildState::Ready
                || !build.is_some_and(|b| {
                    b.state == BuildState::Ready && upload.build_id.as_ref() == Some(&b.id)
                }))
        {
            return Err(contract());
        }
        Ok((Some(upload), rows.len()))
    }

    pub fn upload_state(&mut self, id: &str, identity: &Identity, d: Deadline) -> Outcome<Upload> {
        if !identifier(id) {
            return Err(contract());
        }
        let path = format!("/v1/buildUploads/{id}");
        let response: Data<Resource> =
            self.parse(false, &["api", "GET", &path, "--query", "include=build"], d)?;
        let item = response.data;
        if upload_identity(&item, identity)? != id {
            return Err(contract());
        }
        let state = match item.attributes["state"]["state"].as_str() {
            Some("COMPLETE") => BuildState::Ready,
            Some("PROCESSING" | "AWAITING_UPLOAD") => BuildState::Processing,
            Some("FAILED") => BuildState::Invalid,
            _ => return Err(contract()),
        };
        Ok(Upload {
            id: id.into(),
            state,
            build_id: item.relation("build", "builds")?.map(str::to_owned),
        })
    }

    pub fn readiness(
        &mut self,
        app: &str,
        version: &Version,
        identity: &Identity,
        ipa: &Path,
        scope: Readiness<'_>,
        d: Deadline,
    ) -> Outcome<Vec<String>> {
        let args = [
            "validate".as_ref(),
            "--app".as_ref(),
            app.as_ref(),
            "--version-id".as_ref(),
            version.id.as_ref(),
            "--platform".as_ref(),
            "IOS".as_ref(),
            "--strict".as_ref(),
            "--ipa".as_ref(),
            ipa.as_os_str(),
        ];
        let response = self.call(false, &args, d)?;
        let validation: Validation = match serde_json::from_slice(&response.stdout) {
            Ok(report) => report,
            Err(_) if response.code != 0 => return Err(response_failure(&response)),
            Err(_) => return Err(contract()),
        };
        if validation.app_id != app
            || validation.version_id != version.id
            || validation.version_string != identity.version
            || validation.platform != "IOS"
            || !validation.strict
        {
            return Err(contract());
        }
        let checks = validation.checks.unwrap_or_default();
        let mut codes = Vec::new();
        let mut ready_iaps: Option<Vec<Resource>> = None;
        let mut staged_iaps = None;
        let mut ready_subscriptions = None;
        let mut staged_subscriptions = None;
        let mut errors = 0;
        let mut warnings = 0;
        for check in checks {
            match check.severity.as_str() {
                "info" => continue,
                "error" => errors += 1,
                "warning" => warnings += 1,
                _ => return Err(contract()),
            }
            if version.attached.is_none()
                && check.id == "build.required.missing"
                && check.severity == "error"
            {
                continue;
            }
            if let Some(id) = check.iap_status_warning_id() {
                let review_ready = match scope {
                    Readiness::AttachOnly => true,
                    Readiness::Submit(items) => {
                        let staged = match &staged_iaps {
                            Some(staged) => staged,
                            None => staged_iaps.insert(self.staged_ready_iaps(items, d)?),
                        };
                        staged.contains(id)
                    }
                };
                if review_ready {
                    let ready = match &ready_iaps {
                        Some(ready) => ready,
                        None => ready_iaps.insert(self.list(
                            &[
                                "iap",
                                "list",
                                "--app",
                                app,
                                "--state",
                                "READY_TO_SUBMIT",
                                "--paginate",
                            ],
                            d,
                        )?),
                    };
                    if ready.iter().any(|item| {
                        item.id("inAppPurchases").ok() == Some(id)
                            && item.attributes["state"] == "READY_TO_SUBMIT"
                    }) {
                        continue;
                    }
                }
            }
            if check
                .subscription_warning_id("subscriptions.images.recommended", "images")
                .is_some()
            {
                continue;
            }
            if let Some(id) = check
                .subscription_warning_id("subscriptions.review_readiness.needs_attention", "state")
            {
                let staged = match scope {
                    Readiness::AttachOnly => true,
                    Readiness::Submit(items) => {
                        let parents = match &staged_subscriptions {
                            Some(parents) => parents,
                            None => staged_subscriptions
                                .insert(self.staged_ready_subscriptions(items, d)?),
                        };
                        parents.contains(id)
                    }
                };
                if staged {
                    let ready = match &ready_subscriptions {
                        Some(ready) => ready,
                        None => ready_subscriptions.insert(
                            self.list(&["subscriptions", "list", "--app", app, "--paginate"], d)?,
                        ),
                    };
                    if ready.iter().any(|row| {
                        row.id("subscriptions").ok() == Some(id)
                            && row.attributes["state"] == "READY_TO_SUBMIT"
                    }) {
                        continue;
                    }
                }
            }
            if !identifier(&check.id) {
                return Err(contract());
            }
            if codes.len() < 40 {
                codes.push(check.id);
            }
        }
        if errors != validation.summary.errors
            || warnings != validation.summary.warnings
            || errors + warnings != validation.summary.blocking
            || (response.code == 0) != (validation.summary.blocking == 0)
        {
            return Err(contract());
        }
        Ok(codes)
    }

    pub fn upload(
        &mut self,
        app: &str,
        identity: &Identity,
        ipa: &Path,
        d: Deadline,
    ) -> Outcome<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct UploadResult {
            upload_id: String,
            #[serde(default)]
            already_uploaded: bool,
        }
        let values = [
            "builds",
            "upload",
            "--app",
            app,
            "--version",
            &identity.version,
            "--build-number",
            &identity.build_number,
            "--platform",
            "IOS",
            "--if-exists",
            "fail",
            "--ipa",
        ];
        let mut args = values.iter().map(OsStr::new).collect::<Vec<_>>();
        args.push(ipa.as_os_str());
        let sent: UploadResult = self.parse(true, &args, d)?;
        if sent.already_uploaded || !identifier(&sent.upload_id) {
            return Err(contract());
        }
        Ok(sent.upload_id)
    }

    pub fn attach(&mut self, version: &str, build: &str, deadline: Deadline) -> Outcome {
        self.mutate(
            &[
                "versions",
                "attach-build",
                "--version-id",
                version,
                "--build-id",
                build,
            ],
            deadline,
        )
    }

    pub fn drafts(&mut self, app: &str, d: Deadline) -> Outcome<Vec<Draft>> {
        let rows = self.list(
            &[
                "review",
                "submissions-list",
                "--app",
                app,
                "--platform",
                "IOS",
                "--state",
                "READY_FOR_REVIEW",
                "--include",
                "app,appStoreVersionForReview",
                "--paginate",
            ],
            d,
        )?;
        rows.into_iter()
            .map(|row| {
                if row.attributes["platform"] != "IOS"
                    || row.attributes["state"] != "READY_FOR_REVIEW"
                    || row.relation("app", "apps")? != Some(app)
                {
                    return Err(contract());
                }
                Ok(Draft {
                    id: row.id("reviewSubmissions")?.into(),
                    version: row
                        .review_relation("appStoreVersionForReview", "appStoreVersions")?
                        .map(str::to_owned),
                })
            })
            .collect()
    }

    pub fn items(&mut self, draft: &str, d: Deadline) -> Outcome<Vec<ReviewItem>> {
        Self::parse_items(&self.item_rows(draft, false, d)?)
    }

    fn item_rows(
        &mut self,
        draft: &str,
        include_event: bool,
        d: Deadline,
    ) -> Outcome<Vec<Resource>> {
        let include = if include_event {
            "appStoreVersion,inAppPurchaseVersion,subscriptionVersion,appEvent"
        } else {
            "appStoreVersion,inAppPurchaseVersion,subscriptionVersion"
        };
        self.list(
            &[
                "review",
                "items",
                "list",
                "--submission",
                draft,
                "--include",
                include,
                "--paginate",
            ],
            d,
        )
    }

    /// Read the event on the same submission items as the version, not the app's
    /// event inventory. Missing relationships are not evidence of membership.
    pub(crate) fn preflight_items(
        &mut self,
        draft: &str,
        event: Option<&str>,
        d: Deadline,
    ) -> Outcome<(Vec<ReviewItem>, Option<String>)> {
        if !identifier(draft) {
            return Err(contract());
        }
        let rows = self.item_rows(draft, event.is_some(), d)?;
        let items = Self::parse_items(&rows)?;
        if items.windows(2).any(|pair| pair[0].id == pair[1].id) {
            return Err(contract());
        }
        let mut matched = None;
        for row in &rows {
            if row.attributes["state"] != "READY_FOR_REVIEW" {
                return Err(Failed::blocked(
                    "asc_review_item_not_ready",
                    "Every staged item must be confirmed READY_FOR_REVIEW in the exact draft.",
                ));
            }
            if let Some(expected) = event
                && let Some(id) = row.review_relation("appEvent", "appEvents")?
            {
                if row
                    .review_relation("appStoreVersion", "appStoreVersions")?
                    .is_some()
                    || row
                        .review_relation("inAppPurchaseVersion", "inAppPurchaseVersions")?
                        .is_some()
                    || row
                        .review_relation("subscriptionVersion", "subscriptionVersions")?
                        .is_some()
                {
                    return Err(contract());
                }
                if id == expected {
                    if matched.is_some() {
                        return Err(contract());
                    }
                    matched = Some(row.id("reviewSubmissionItems")?.to_owned());
                }
            }
        }
        Ok((items, matched))
    }

    fn parse_items(rows: &[Resource]) -> Outcome<Vec<ReviewItem>> {
        let mut items = rows
            .iter()
            .map(|row| {
                let version = row.review_relation("appStoreVersion", "appStoreVersions")?;
                let iap = row.review_relation("inAppPurchaseVersion", "inAppPurchaseVersions")?;
                let subscription =
                    row.review_relation("subscriptionVersion", "subscriptionVersions")?;
                if [version, iap, subscription].into_iter().flatten().count() > 1 {
                    return Err(contract());
                }
                let ready = row.attributes["state"] == "READY_FOR_REVIEW";
                Ok(ReviewItem {
                    id: row.id("reviewSubmissionItems")?.into(),
                    version: version.map(str::to_owned),
                    ready_iap_version: iap.filter(|_| ready).map(str::to_owned),
                    ready_subscription_version: subscription.filter(|_| ready).map(str::to_owned),
                })
            })
            .collect::<Outcome<Vec<_>>>()?;
        items.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Ok(items)
    }

    fn staged_ready_iaps(
        &mut self,
        items: &[ReviewItem],
        d: Deadline,
    ) -> Outcome<BTreeSet<String>> {
        let mut parents = BTreeSet::new();
        for id in items
            .iter()
            .filter_map(|item| item.ready_iap_version.as_deref())
        {
            let version: Data<Resource> = self.parse(
                false,
                &[
                    "iap",
                    "versions",
                    "view",
                    "--version-id",
                    id,
                    "--include",
                    "inAppPurchase",
                ],
                d,
            )?;
            let row = version.data;
            if !version.errors.is_null() || row.id("inAppPurchaseVersions")? != id {
                return Err(contract());
            }
            if row.attributes["state"] == "READY_FOR_REVIEW"
                && let Some(parent) = row.relation("inAppPurchase", "inAppPurchases")?
            {
                parents.insert(parent.to_owned());
            }
        }
        Ok(parents)
    }

    fn staged_ready_subscriptions(
        &mut self,
        items: &[ReviewItem],
        d: Deadline,
    ) -> Outcome<BTreeSet<String>> {
        let mut parents = BTreeSet::new();
        for id in items
            .iter()
            .filter_map(|item| item.ready_subscription_version.as_deref())
        {
            let version: Data<Resource> = self.parse(
                false,
                &[
                    "subscriptions",
                    "versions",
                    "view",
                    "--id",
                    id,
                    "--include",
                    "subscription",
                ],
                d,
            )?;
            let row = version.data;
            if !version.errors.is_null() || row.id("subscriptionVersions")? != id {
                return Err(contract());
            }
            if row.attributes["state"] == "READY_FOR_REVIEW"
                && let Some(parent) = row.relation("subscription", "subscriptions")?
            {
                parents.insert(parent.to_owned());
            }
        }
        Ok(parents)
    }

    pub fn create_draft(&mut self, app: &str, d: Deadline) -> Outcome<String> {
        let response: Data<Resource> = self.parse(
            true,
            &[
                "review",
                "submissions-create",
                "--app",
                app,
                "--platform",
                "IOS",
            ],
            d,
        )?;
        Ok(response.data.id("reviewSubmissions")?.into())
    }

    pub fn add_version_item(&mut self, draft: &str, version: &str, d: Deadline) -> Outcome {
        self.mutate(
            &[
                "review",
                "items",
                "add",
                "--submission",
                draft,
                "--item-type",
                "appStoreVersions",
                "--item-id",
                version,
            ],
            d,
        )
    }

    pub fn submission_state(
        &mut self,
        app: &str,
        draft: &str,
        version: &str,
        d: Deadline,
    ) -> Outcome<VersionState> {
        let response: Data<Resource> = self.parse(
            false,
            &[
                "review",
                "submissions-get",
                "--id",
                draft,
                "--include",
                "app,appStoreVersionForReview",
            ],
            d,
        )?;
        let item = response.data;
        if item.id("reviewSubmissions")? != draft
            || item.attributes["platform"] != "IOS"
            || item.relation("app", "apps")? != Some(app)
            || item.relation("appStoreVersionForReview", "appStoreVersions")? != Some(version)
        {
            return Err(contract());
        }
        match item.attributes["state"].as_str() {
            Some("WAITING_FOR_REVIEW") => Ok(VersionState::Submitted),
            Some("IN_REVIEW") => Ok(VersionState::InReview),
            Some("READY_FOR_REVIEW") => Ok(VersionState::Editable),
            _ => Err(contract()),
        }
    }

    pub fn submit(&mut self, draft: &str, d: Deadline) -> Outcome {
        self.mutate(
            &["review", "submissions-submit", "--id", draft, "--confirm"],
            d,
        )
    }

    pub fn publish(&mut self, version: &str, d: Deadline) -> Outcome {
        self.mutate(
            &["versions", "release", "--version-id", version, "--confirm"],
            d,
        )
    }

    fn mutate(&mut self, args: &[&str], d: Deadline) -> Outcome {
        let response = self.call(true, args, d)?;
        if response.code != 0 {
            return Err(response_failure(&response));
        }
        // Write acknowledgments are never used as proof; callers must read back the resource.
        Ok(())
    }
}

fn upload_identity<'a>(item: &'a Resource, expected: &Identity) -> Outcome<&'a str> {
    if item.attributes["cfBundleShortVersionString"] != expected.version
        || item.attributes["cfBundleVersion"] != expected.build_number
        || item.attributes["platform"] != "IOS"
    {
        return Err(contract());
    }
    item.id("buildUploads")
}
