pub(crate) mod apple;
pub(crate) mod cloudflare;
pub(crate) mod posthog;
pub(crate) mod revenuecat;
pub(crate) mod sentry;
mod session;

use crate::{
    config::Service,
    operation::{self, Deadline, Failed, Outcome},
    process,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io::Write, process::Command, time::Duration};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Change {
    pub kind: String,
    pub target: String,
    pub before: Value,
    pub after: Value,
}
/// A check that cannot run yet and is not a blocker now. It never produces an
/// action and never counts as PASS; the named workflow step consumes it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Deferred {
    pub check: &'static str,
    pub reason: &'static str,
    pub consuming_step: &'static str,
}
#[derive(Default, Serialize)]
pub(crate) struct Discovery {
    pub changes: Vec<Change>,
    pub blockers: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deferred: Vec<Deferred>,
    pub evidence: Value,
}

impl Discovery {
    /// PASS needs no blockers, no changes and no deferred checks. Deferred-only
    /// discovery is PENDING: not a blocker, never reusable as PASS evidence.
    pub(crate) fn status(&self) -> &'static str {
        if !self.changes.is_empty() || !self.blockers.is_empty() {
            "BLOCKED"
        } else if !self.deferred.is_empty() {
            "PENDING"
        } else {
            "PASS"
        }
    }

    pub(crate) fn deferred_summary(&self) -> Option<String> {
        (!self.deferred.is_empty()).then(|| {
            self.deferred
                .iter()
                .map(|d| format!("Step {}: {} ({})", d.consuming_step, d.check, d.reason))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }
}

pub(super) fn with_evidence<T>(outcome: Outcome<T>, evidence: &Value) -> Outcome<T> {
    outcome.map_err(|mut error| {
        if error.partial_evidence.is_none() {
            error.partial_evidence = Some(Box::new(evidence.clone()));
        }
        error
    })
}

/// Map the adapter's stable exact failure code to a cross-provider category.
pub(crate) fn category(code: &str) -> &'static str {
    match code {
        "asc_unavailable" | "spawn_error" => "missing_tool",
        "provider_access_denied" | "asc_access_denied" | "posthog_project_denied" => {
            "missing_scope"
        }
        "timeout"
        | "provider_transport"
        | "provider_http"
        | "revenuecat_operation_failed"
        | "sentry_command_failed" => "transient_read_failure",
        "cancelled" => "cancelled",
        "mutation_unresolved" | "asc_operation_unverified" => "unverified_write",
        "stale_plan" => "changed_inputs",
        "cache_busy" => "concurrent_operation",
        "provider_conflict" | "asc_conflict" => "conflict",
        "unsupported_capability" => "unsupported_capability",
        "cloudflare_token" | "asc_authentication_failed" | "asc_web_session_unavailable" => {
            "missing_credentials"
        }
        _ if code.ends_with("_rate_limited") => "rate_limit",
        _ if code.ends_with("_credentials_missing")
            || code.ends_with("_credentials_unavailable") =>
        {
            "missing_credentials"
        }
        _ if code.ends_with("_contract_unsupported") || code == "cli_session_unsupported" => {
            "unsupported_version_or_tool"
        }
        _ if code.ends_with("_mismatch") => "identity_mismatch",
        _ if code.ends_with("_conflict") => "conflict",
        _ if code.ends_with("_invalid") || code.starts_with("invalid_") => "invalid_inputs",
        _ if code.ends_with("_unverified") => "unverified",
        _ => "missing_prerequisite",
    }
}

pub(crate) fn later_checks(service: Service) -> &'static [&'static str] {
    match service {
        Service::Asc => &[
            "signed_archive",
            "build_processing",
            "review",
            "public_availability",
        ],
        Service::CloudKit => &[
            "signed_app_entitlements",
            "runtime_sync",
            "production_schema_when_required",
        ],
        Service::RevenueCat => &["runtime_purchase_and_restore", "production_release_binding"],
        Service::Sentry | Service::PostHog => {
            &["runtime_sdk_initialization", "scoped_event_ingestion"]
        }
        Service::Cloudflare => &[
            "offline_site_build",
            "deployment",
            "live_route_verification",
        ],
        Service::OpenAso => &[],
    }
}

// Honor a provider's delay rather than retrying early. Release the caller
// promptly on cancellation; a server cannot force this operation to sleep.
pub(super) fn retry_after(wait: Duration, d: Deadline) -> Outcome<bool> {
    if wait > Duration::from_secs(15) || !d.left().is_ok_and(|left| left > wait) {
        return Ok(false);
    }
    let end = std::time::Instant::now() + wait;
    while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
        if crate::build_process::cancelled() {
            return Err(Failed::new("cancelled", "Provider retry was cancelled."));
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
    crate::profile::retry();
    Ok(true)
}

fn request_allowed(host: &str, path: &str, token: &str) -> bool {
    let prefix = match host {
        "api.cloudflare.com" => "/client/v4/",
        "us.posthog.com" | "eu.posthog.com" => "/api/",
        _ => return false,
    };
    path.starts_with(prefix)
        && path.is_ascii()
        && !path.contains(['%', '\\', '#', '@'])
        && !path.contains("..")
        && !path.contains("//")
        && !path.chars().any(|c| c.is_whitespace() || c.is_control())
        && !token.is_empty()
        && token.bytes().all(|b| b.is_ascii_graphic())
}
fn bad_response() -> Failed {
    Failed::new(
        "provider_response_invalid",
        "Provider did not return bounded, valid JSON. Check the supported API contract.",
    )
}
pub(crate) fn http(
    host: &str,
    path: &str,
    token: &str,
    post: Option<&Value>,
    d: Deadline,
) -> Outcome<Value> {
    if !request_allowed(host, path, token) {
        return Err(Failed::blocked(
            "unsafe_provider_request",
            "Use a supported HTTPS API host, scoped path and valid credential.",
        ));
    }
    let mut header = tempfile::NamedTempFile::new()?;
    writeln!(header, "Authorization: Bearer {token}")?;
    let body = post
        .map(|v| -> Outcome<_> {
            let mut file = tempfile::NamedTempFile::new()?;
            serde_json::to_writer(&mut file, v).map_err(|_| bad_response())?;
            Ok(file)
        })
        .transpose()?;
    let retry = post.is_none() || path.ends_with("/query/");
    for attempt in 0..=2 {
        let mut cmd = Command::new("/usr/bin/curl");
        cmd.current_dir(process::EMPTY)
            .env_clear()
            .env("HOME", process::EMPTY)
            .args([
                "-q",
                "--silent",
                "--globoff",
                "--proto",
                "=https",
                "--noproxy",
                "*",
                "--max-filesize",
                "4194304",
                "--connect-timeout",
                "10",
                "--max-time",
                "30",
                "--header",
            ])
            .arg(format!("@{}", header.path().display()))
            .args(["--write-out", "\n%{response_code}\n%header{retry-after}"]);
        if let Some(body) = &body {
            cmd.args([
                "--header",
                "Content-Type: application/json",
                "--data-binary",
            ])
            .arg(format!("@{}", body.path().display()));
        }
        cmd.arg(format!("https://{host}{path}"));
        let out = operation::capture(cmd, d, 4 * 1024 * 1024 + 1024)?;
        if out.truncated {
            return Err(bad_response());
        }
        let mut parts = out.stdout.rsplitn(3, |b| *b == b'\n');
        let delay = std::str::from_utf8(parts.next().unwrap_or_default())
            .map_err(|_| bad_response())?
            .trim();
        let code = std::str::from_utf8(parts.next().unwrap_or_default())
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or_default();
        if (100..=599).contains(&code) {
            crate::profile::http();
        }
        let transient = if out.status.success() {
            matches!(code, 408 | 429 | 500 | 502 | 503 | 504)
        } else {
            matches!(out.status.code(), Some(6 | 7 | 28 | 52 | 56))
        };
        if retry && transient && attempt < 2 {
            let seconds = if delay.is_empty() {
                Some(1 << attempt)
            } else {
                delay.parse().ok()
            };
            if let Some(wait) = seconds.map(Duration::from_secs)
                && retry_after(wait, d)?
            {
                continue;
            }
        }
        if !out.status.success() {
            return Err(Failed::new(
                "provider_transport",
                "HTTPS did not complete. Check connectivity and reconcile any attempted write.",
            ));
        }
        return match code {
            200..=299 => serde_json::from_slice(parts.next().ok_or_else(bad_response)?)
                .map_err(|_| bad_response()),
            401 | 403 | 404 => Err(Failed::blocked(
                "provider_access_denied",
                "Verify scoped access to the exact organization and resource. Absence was not proven.",
            )),
            409 | 422 => Err(Failed::blocked(
                "provider_conflict",
                "Reconcile conflicting resource state and plan again.",
            )),
            429 => Err(Failed::blocked(
                "provider_rate_limited",
                "Wait for the provider rate limit before requesting fresh evidence.",
            )),
            _ => Err(Failed::new(
                "provider_http",
                format!("Unexpected HTTP {code}. Verify the scoped endpoint and provider state."),
            )),
        };
    }
    unreachable!()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_never_follow_foreign_hosts_or_path_injection() {
        for (host, path, token) in [
            ("us.posthog.com.evil", "/api/projects/", "valid"),
            ("api.cloudflare.com", "/client/v4/../foreign", "valid"),
            ("api.cloudflare.com", "/client/v4/%2e%2e/foreign", "valid"),
            ("us.posthog.com", "/api/org%2fother/projects/", "valid"),
            ("eu.posthog.com", "/api/", "key\nX-Fake: bad"),
            ("us.posthog.com", "https://other.test/api/", "test"),
        ] {
            assert!(!request_allowed(host, path, token))
        }
        assert!(request_allowed(
            "api.cloudflare.com",
            "/client/v4/zones?page=1",
            "scoped"
        ));
    }
}
