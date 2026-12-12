//! Explicit local CLI sessions for observation only. No login or token fallback.
use crate::{
    config,
    operation::{self, Deadline, Failed, Outcome},
    plan, process, release_asc,
};
use serde_json::Value;
use std::{
    ffi::OsString,
    fs::Permissions,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const GUARD: &str = r#"(version 1) (allow default)
(deny file-write* (require-not (require-any (literal "/dev/null")
    (subpath (param "SCRATCH")) (subpath (param "LOCAL")))))"#;

pub(super) struct Session {
    name: &'static str,
    exe: PathBuf,
    home: PathBuf,
    path: OsString,
    local: PathBuf,
    scratch: tempfile::TempDir,
    account: Option<String>,
    deadline: Deadline,
}

fn unsupported() -> Failed {
    Failed::blocked(
        "cli_session_unsupported",
        "Use a supported CLI and runtime on a trusted PATH outside the project. Check ownership, permissions and version.",
    )
}

// The typed rc lists expose a cursor but not a continuation flag.
fn catalog_page(path: &str, project: &str) -> bool {
    let Some((resource, cursor)) = path.split_once("?starting_after=") else {
        return false;
    };
    let Some(suffix) = resource
        .strip_prefix("/projects/")
        .and_then(|s| s.strip_prefix(project))
        .and_then(|s| s.strip_prefix('/'))
    else {
        return false;
    };
    if !release_asc::identifier(cursor) || !release_asc::identifier(project) {
        return false;
    }
    let mut parts = suffix.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("products" | "offerings" | "entitlements"), None, None, None) => true,
        (Some("offerings"), Some(id), Some("packages"), None)
        | (Some("entitlements" | "packages"), Some(id), Some("products"), None) => {
            release_asc::identifier(id)
        }
        _ => false,
    }
}

fn allowed(name: &str, args: &[&str]) -> bool {
    match name {
        "asc" => match args {
            [
                "web",
                "bundle-ids",
                "view",
                "--bundle-id",
                reg,
                "--developer-team",
                team,
                "--output",
                "json",
            ] => release_asc::identifier(reg) && release_asc::identifier(team),
            [
                "web",
                "icloud-containers",
                "list",
                "--developer-team",
                team,
                "--output",
                "json",
            ] => release_asc::identifier(team),
            _ => false,
        },
        "sentry" => matches!(
            args,
            ["org" | "project", "view", _, "--fresh", "--json"]
                | [
                    "explore",
                    _,
                    "-F",
                    "count()",
                    "--period",
                    _,
                    "-q",
                    _,
                    "--fresh",
                    "--json"
                ]
        ),
        "posthog-cli" => matches!(
            args,
            [
                "api",
                "call",
                "--project-id",
                _,
                "--json",
                "project-get" | "execute-sql",
                _
            ]
        ),
        "cf" => matches!(
            args.strip_suffix(&["--dry-run"]).unwrap_or(args),
            ["zones", "get", "--zone", _]
                | ["workers", "get", _]
                | [
                    "workers",
                    "deployments",
                    "list",
                    "--worker",
                    _,
                    "--per-page",
                    "1"
                ]
                | ["workers", "versions", "get", _, "--worker-id", _]
        ),
        "rc" => {
            let [
                command @ ..,
                "--project-id",
                project,
                "--json",
                "--no-input",
                "--no-color",
            ] = args
            else {
                return false;
            };
            match command {
                ["projects", "show", id] => id == project && release_asc::identifier(id),
                ["apps", "show", id] | ["charts", "options", id]
                | ["entitlements" | "packages", "products", id]
                | ["offerings", "packages", id] => release_asc::identifier(id),
                ["products" | "entitlements" | "offerings", "list"] => true,
                ["api", "GET", path] => catalog_page(path, project),
                ["charts", "show", _, params @ ..] => !params.is_empty() && params.chunks(2).all(|p| matches!(p,["--filter", value] if !value.starts_with('-') && value.contains('='))),
                _ => false,
            }
        }
        _ => false,
    }
}

fn apple_session_error() -> Failed {
    Failed::blocked(
        "asc_web_session_unavailable",
        "Select ASC_WEB_APPLE_ID for the sole existing private ASC file session in ~/.asc/web. For multiple accounts, use an authorized scoped Developer Portal read instead. No login or account switch was attempted.",
    )
}

// ASC 7.16.0 refreshes last.json even on reads. Only allow its single-account
// file cache, never a Keychain fallback, a password, or a change of default.
fn apple_cache(dir: &Path, email: &str) -> Outcome {
    let expected = format!(
        "session-{}.json",
        plan::hash(email.to_ascii_lowercase().as_bytes())
    );
    if config::secret(&dir.join(&expected)) != config::Secret::Safe
        || !dir
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o077 == 0)
    {
        return Err(apple_session_error());
    }
    for entry in dir.read_dir().map_err(|_| apple_session_error())? {
        let name = entry.map_err(|_| apple_session_error())?.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("session-") && name.ends_with(".json") && name != expected {
            return Err(apple_session_error());
        }
    }
    Ok(())
}

impl Session {
    pub(super) fn open(root: &Path, name: &'static str, d: Deadline) -> Outcome<Self> {
        Self::new(root, name, None, d)
    }

    pub(super) fn apple(root: &Path, d: Deadline) -> Outcome<Self> {
        let email = std::env::var("ASC_WEB_APPLE_ID")
            .ok()
            .filter(|s| {
                s.is_ascii()
                    && s.len() <= 254
                    && !s.chars().any(|c| c.is_control() || c.is_whitespace())
                    && s.split_once('@').is_some_and(|(name, domain)| {
                        !name.is_empty() && !domain.is_empty() && !domain.contains('@')
                    })
            })
            .ok_or_else(apple_session_error)?;
        Self::new(root, "asc", Some(email), d)
    }

    pub(super) fn cloudflare(root: &Path, account: &str, d: Deadline) -> Outcome<Self> {
        Self::new(root, "cf", Some(account.to_owned()), d)
    }

    fn new(
        root: &Path,
        name: &'static str,
        account: Option<String>,
        deadline: Deadline,
    ) -> Outcome<Self> {
        let version = match name {
            "asc" if account.is_some() => release_asc::ASC_VERSION,
            "rc" => "rc version 1.0.1",
            "sentry" => "4.7.0",
            "posthog-cli" => "posthog-cli 0.20.2",
            "cf" if account.is_some() => "1.0.0-beta.26",
            _ => return Err(unsupported()),
        };
        let mut tools = process::Tools::new(Some(root));
        let exe =
            release_asc::trusted_tool(&mut tools, name, "cli_session_unsupported")?.to_owned();
        let mut path = OsString::from(process::SYSTEM_PATH);
        if matches!(name, "cf" | "posthog-cli") {
            let node = release_asc::trusted_tool(&mut tools, "node", "cli_session_unsupported")?;
            path = std::env::join_paths(
                std::iter::once(node.parent().ok_or_else(unsupported)?.to_owned())
                    .chain(std::env::split_paths(process::SYSTEM_PATH)),
            )
            .map_err(|_| unsupported())?;
        }
        let home = plan::host()?.home;
        let scratch = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")?;
        // Sentry opens its session DB read/write. PostHog materializes its bundled JS client.
        let local = match name {
            "asc" => home.join(".asc/web"),
            "sentry" => home.join(".config/sentry"),
            "posthog-cli" => home.join(".posthog/api-cli"),
            // cf rotates its refresh token during ordinary GETs. Denying the local
            // write after a remote refresh can leave the old session unusable.
            "cf" => home.join("Library/Preferences/cloudflare/config"),
            _ => scratch.path().to_owned(),
        };
        if local != scratch.path() && (!release_asc::trusted(&local) || local.starts_with(root)) {
            return Err(Failed::blocked(
                "cli_session_unavailable",
                "Use an existing, trusted provider session outside the project.",
            ));
        }
        if name == "asc" {
            apple_cache(&local, account.as_deref().ok_or_else(apple_session_error)?)?;
        }
        let cli = Self {
            name,
            exe,
            home,
            path,
            local,
            scratch,
            account,
            deadline,
        };
        let out = cli.run(&["--version"])?;
        let actual = std::str::from_utf8(&out).ok().map(str::trim);
        let actual = if name == "asc" {
            actual.and_then(|s| s.split_ascii_whitespace().next())
        } else {
            actual
        };
        if actual != Some(version) {
            return Err(Failed::blocked(
                "cli_session_unsupported",
                format!("The {name} version check failed. Expected version output: {version}."),
            ));
        }
        Ok(cli)
    }

    fn run(&self, args: &[&str]) -> Outcome<Vec<u8>> {
        let dir = self.scratch.path();
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.env_clear()
            .current_dir(dir)
            .env("HOME", &self.home)
            .env("PATH", &self.path)
            .env("TMPDIR", dir)
            .envs([
                ("CI", "1"),
                ("NO_COLOR", "1"),
                ("LC_ALL", "C"),
                ("DO_NOT_TRACK", "1"),
                ("SENTRY_CLI_NO_TELEMETRY", "1"),
                ("SENTRY_CLI_NO_UPDATE_CHECK", "1"),
                ("SENTRY_NO_CACHE", "1"),
                ("SENTRY_CLI_NO_AUTO_REPAIR", "1"),
            ]);
        if let Some(id) = &self.account {
            if self.name == "asc" {
                cmd.envs([
                    ("ASC_WEB_APPLE_ID", id.as_str()),
                    ("ASC_WEB_SESSION_CACHE_BACKEND", "file"),
                    ("ASC_WEB_DONT_STORE_PASSWORD", "1"),
                    ("ASC_BYPASS_KEYCHAIN", "1"),
                    ("ASC_WEB_NO_AUTO_LOGIN", "1"),
                    ("ASC_MAX_RETRIES", "0"),
                    ("ASC_READ_ONLY", "1"),
                ])
                .env("ASC_WEB_SESSION_CACHE_DIR", &self.local)
                .env("HOME", dir);
            } else {
                cmd.env("CLOUDFLARE_ACCOUNT_ID", id);
            }
        }
        for (key, path) in [("SCRATCH=", dir), ("LOCAL=", self.local.as_path())] {
            let mut arg = OsString::from(key);
            arg.push(path);
            cmd.arg("-D").arg(arg);
        }
        cmd.args(["-p", GUARD]).arg(&self.exe);
        if self.name == "asc" {
            cmd.args(["--read-only", "--no-telemetry"]);
        }
        cmd.args(args);
        let out = operation::capture_with_stderr(
            cmd,
            self.deadline.capped(Duration::from_secs(35)),
            4 * 1024 * 1024,
            64 * 1024,
        )?;
        if self.name == "cf"
            && !out.status.success()
            && String::from_utf8_lossy(&out.stderr)
                .contains("Could not refresh your stored OAuth token")
        {
            return Err(Failed::blocked(
                "cloudflare_session_expired",
                "Cloudflare could not renew the existing session. Verify the account in cf before retrying. Biner will not request login.",
            ));
        }
        if !out.status.success() || out.truncated {
            return Err(Failed::blocked(
                "cli_session_read_failed",
                "Check the existing CLI session, tool version and read permissions for this exact binding. No credential fallback was attempted.",
            ));
        }
        Ok(out.stdout)
    }

    pub(super) fn json(&self, args: &[&str]) -> Outcome<Value> {
        if !allowed(self.name, args) {
            return Err(unsupported());
        }
        serde_json::from_slice(&self.run(args)?).map_err(|_| {
            Failed::blocked(
                "cli_session_invalid",
                "The provider CLI did not return a single valid JSON response.",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn apple_cache_cannot_switch_accounts_or_read_public_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        std::fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        let email = "test@example.org";
        let file = dir.join(format!("session-{}.json", plan::hash(email.as_bytes())));
        std::fs::write(&file, b"{}").unwrap();
        std::fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        apple_cache(&dir, email).unwrap();
        assert!(apple_cache(&dir, "other@example.org").is_err());
        std::fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
        assert!(apple_cache(&dir, email).is_err());
        std::fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        std::fs::write(dir.join("session-other.json"), b"{}").unwrap();
        assert!(apple_cache(&dir, email).is_err());
    }

    #[test]
    fn catalog_reads_only_follow_typed_project_cursors() {
        let read = |path| {
            allowed(
                "rc",
                &[
                    "api",
                    "GET",
                    path,
                    "--project-id",
                    "proj",
                    "--json",
                    "--no-input",
                    "--no-color",
                ],
            )
        };
        assert!(read(
            "/projects/proj/packages/pkg1/products?starting_after=prod1"
        ));
        for path in [
            "/projects/other/products?starting_after=prod1",
            "/projects/proj/customers?starting_after=a",
            "/projects/proj/products?starting_after=a&other=b",
            "/projects/proj/offerings/../packages?starting_after=x",
        ] {
            assert!(!read(path));
        }
    }

    #[test]
    fn sessions_reject_account_changes_writes_and_arbitrary_verbs() {
        for (name, args) in [
            ("cf", &["workers", "delete", "app"][..]),
            ("cf", &["workers", "get", "app", "--profile", "other"]),
            (
                "rc",
                &[
                    "apps",
                    "create",
                    "app",
                    "--project-id",
                    "proj",
                    "--json",
                    "--no-input",
                    "--no-color",
                ],
            ),
            (
                "posthog-cli",
                &[
                    "api",
                    "call",
                    "--project-id",
                    "1",
                    "--json",
                    "project-update",
                    "{}",
                ],
            ),
            ("asc", &["web", "auth", "login"]),
            (
                "asc",
                &[
                    "web",
                    "icloud-containers",
                    "create",
                    "--developer-team",
                    "TEAM",
                    "--output",
                    "json",
                ],
            ),
            (
                "asc",
                &[
                    "web",
                    "bundle-ids",
                    "view",
                    "--bundle-id",
                    "--confirm",
                    "--developer-team",
                    "TEAM",
                    "--output",
                    "json",
                ],
            ),
            ("sentry", &["auth", "login"]),
            ("sentry", &["project", "list", "org/", "--fresh", "--json"]),
        ] {
            assert!(!allowed(name, args));
        }
    }
}
