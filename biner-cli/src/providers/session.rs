//! Explicit local CLI sessions for observation only. No login or token fallback.
use crate::{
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

fn allowed(name: &str, args: &[&str]) -> bool {
    match name {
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
                _,
                "--json",
                "--no-input",
                "--no-color",
            ] = args
            else {
                return false;
            };
            match command {
                ["projects" | "apps", "show", _] | ["charts", "options", _] => true,
                ["charts", "show", _, params @ ..] => !params.is_empty() && params.chunks(2).all(|p| matches!(p,["--filter", value] if !value.starts_with('-') && value.contains('='))),
                _ => false,
            }
        }
        _ => false,
    }
}

impl Session {
    pub(super) fn open(root: &Path, name: &'static str, d: Deadline) -> Outcome<Self> {
        Self::new(root, name, None, d)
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
            "rc" => "rc version 1.0.1",
            "sentry" => "4.7.0",
            "posthog-cli" => "posthog-cli 0.20.2",
            "cf" if account.is_some() => "1.0.0-beta.26",
            _ => return Err(unsupported()),
        };
        let mut tools = process::Tools::new(Some(root));
        let exe = tools
            .resolve(name)
            .filter(|p| release_asc::trusted(p))
            .ok_or_else(unsupported)?
            .to_owned();
        let mut path = OsString::from(process::SYSTEM_PATH);
        if matches!(name, "cf" | "posthog-cli") {
            let node = tools
                .resolve("node")
                .filter(|p| release_asc::trusted(p))
                .ok_or_else(unsupported)?;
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
        if std::str::from_utf8(&out).map(str::trim) != Ok(version) {
            return Err(unsupported());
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
            cmd.env("CLOUDFLARE_ACCOUNT_ID", id);
        }
        for (key, path) in [("SCRATCH=", dir), ("LOCAL=", self.local.as_path())] {
            let mut arg = OsString::from(key);
            arg.push(path);
            cmd.arg("-D").arg(arg);
        }
        cmd.args(["-p", GUARD]).arg(&self.exe).args(args);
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
            ("sentry", &["auth", "login"]),
            ("sentry", &["project", "list", "org/", "--fresh", "--json"]),
        ] {
            assert!(!allowed(name, args));
        }
    }
}
