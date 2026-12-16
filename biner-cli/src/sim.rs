//! Apply bounded simulator settings to the active pinned simulator without booting it.
use crate::{
    operation::{Common, Failed, Outcome, Report, Role},
    runtime::{self, Runtime},
};
use clap::ValueEnum;
use serde::Serialize;

const MAX_PRIVACY: usize = 8;
const PRIVACY_SERVICES: [&str; 13] = [
    "all",
    "calendar",
    "contacts-limited",
    "contacts",
    "location",
    "location-always",
    "photos-add",
    "photos",
    "media-library",
    "microphone",
    "motion",
    "reminders",
    "siri",
];

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    #[command(flatten)]
    settings: Settings,
    /// Use the peer only for an explicit sequential CloudKit QA phase.
    #[arg(long, value_enum, default_value = "primary")]
    simulator: Role,
}

/// Settings apply in this fixed order: appearance, content size, contrast, Reduce Motion,
/// privacy, status bar, location, then the URL.
#[derive(clap::Args, Default)]
#[group(id = "setting", required = true, multiple = true)]
pub(crate) struct Settings {
    /// Set the system appearance; read back after applying.
    #[arg(long, value_enum)]
    pub appearance: Option<Appearance>,
    /// Set the Dynamic Type content size; read back after applying.
    #[arg(long, value_enum)]
    pub content_size: Option<ContentSize>,
    /// Turn Increase Contrast on or off; read back after applying.
    #[arg(long, value_enum)]
    pub increase_contrast: Option<Toggle>,
    /// Turn Reduce Motion on or off; read back after applying. Relaunch the app (run --no-build) to apply it.
    #[arg(long, value_enum)]
    pub reduce_motion: Option<Toggle>,
    /// Grant, revoke or reset a privacy permission for this app only; repeat up to 8.
    #[arg(long, value_name = "ACTION:SERVICE", value_parser = parse_privacy)]
    pub privacy: Vec<Privacy>,
    /// Apply a clean 9:41 full-signal status bar, or clear the override.
    #[arg(long, value_enum)]
    pub status_bar: Option<StatusBar>,
    /// Simulate a location as LAT,LON in decimal degrees, or clear it.
    #[arg(long, value_name = "LAT,LON|clear", value_parser = parse_location)]
    pub location: Option<Location>,
    /// Open a URL, such as a deep link, on the simulator.
    #[arg(long, value_name = "URL", value_parser = parse_url)]
    pub open_url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Appearance {
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum ContentSize {
    ExtraSmall,
    Small,
    Medium,
    Large,
    ExtraLarge,
    ExtraExtraLarge,
    ExtraExtraExtraLarge,
    AccessibilityMedium,
    AccessibilityLarge,
    AccessibilityExtraLarge,
    AccessibilityExtraExtraLarge,
    AccessibilityExtraExtraExtraLarge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Toggle {
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum StatusBar {
    Clean,
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Privacy {
    pub action: &'static str,
    pub service: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Location {
    Set { latitude: f64, longitude: f64 },
    Clear,
}

pub(crate) fn parse_privacy(raw: &str) -> Result<Privacy, &'static str> {
    let invalid = "use ACTION:SERVICE with grant, revoke or reset and a simctl privacy service such as photos";
    let (action, service) = raw.split_once(':').ok_or(invalid)?;
    let action = ["grant", "revoke", "reset"]
        .into_iter()
        .find(|a| *a == action)
        .ok_or(invalid)?;
    let service = PRIVACY_SERVICES
        .into_iter()
        .find(|s| *s == service)
        .ok_or(invalid)?;
    Ok(Privacy { action, service })
}

pub(crate) fn parse_location(raw: &str) -> Result<Location, &'static str> {
    if raw == "clear" {
        return Ok(Location::Clear);
    }
    let invalid = "use LAT,LON in decimal degrees (latitude -90..90, longitude -180..180) or clear";
    let (lat, lon) = raw.split_once(',').ok_or(invalid)?;
    let number = |s: &str| {
        s.parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && !s.contains(['e', 'E', ' ']))
    };
    let (latitude, longitude) = (number(lat).ok_or(invalid)?, number(lon).ok_or(invalid)?);
    if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
        return Err(invalid);
    }
    Ok(Location::Set {
        latitude,
        longitude,
    })
}

fn scheme(url: &str) -> Option<&str> {
    let (scheme, _) = url.split_once(':')?;
    let mut chars = scheme.chars();
    (chars.next()?.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
    .then_some(scheme)
}

pub(crate) fn parse_url(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty()
        || raw.len() > 2048
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || scheme(raw).is_none()
    {
        return Err(
            "use an absolute URL of 1–2048 bytes with a scheme, such as myapp://path, and no spaces",
        );
    }
    Ok(raw.to_owned())
}

#[derive(Serialize)]
pub(crate) struct Applied {
    pub setting: &'static str,
    pub value: String,
    pub read_back: &'static str,
}

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    simulator_role: Role,
    pub applied: Vec<Applied>,
}

pub(crate) fn run(args: Args) -> u8 {
    let Args {
        common,
        settings,
        simulator,
    } = args;
    Report::<ResultFields>::perform("sim", &common, |report, deadline| {
        report.result.simulator_role = simulator;
        too_many(&settings)?;
        let host = runtime::system_host()?;
        let rt = Runtime::resolve(
            &host,
            common.project.as_deref(),
            simulator,
            false,
            report,
            deadline,
        )?;
        execute(&rt, &settings, report)
    })
}

fn too_many(settings: &Settings) -> Outcome {
    if settings.privacy.len() > MAX_PRIVACY {
        return Err(Failed::new(
            "too_many_privacy_changes",
            "Pass at most 8 --privacy changes.",
        ));
    }
    Ok(())
}

/// Applies the settings in a fixed order to the active pin; never boots or switches devices.
pub(crate) fn execute(
    rt: &Runtime<'_>,
    settings: &Settings,
    report: &mut Report<ResultFields>,
) -> Outcome {
    report.result.simulator_role = rt.role;
    too_many(settings)?;
    rt.require_active()?;
    let pin = rt.pin();
    report.stage = "sim_settings";
    let mut applied = |setting, value: String, read_back| {
        report.result.applied.push(Applied {
            setting,
            value,
            read_back,
        });
    };
    for (setting, key, value) in [
        (
            "appearance",
            "appearance",
            settings.appearance.map(value_name),
        ),
        (
            "content-size",
            "content_size",
            settings.content_size.map(value_name),
        ),
        (
            "increase-contrast",
            "increase_contrast",
            settings.increase_contrast.map(value_name),
        ),
    ] {
        let Some(value) = value else { continue };
        rt.sim_success(&["ui", pin, key, &value], "sim_setting_failed")?;
        let read = rt.sim(&["ui", pin, key], 4096)?;
        if !read.status.success() || String::from_utf8_lossy(&read.stdout).trim() != value {
            return Err(Failed::new(
                "sim_read_back_mismatch",
                format!("The simulator did not report the requested {setting} after applying it."),
            ));
        }
        applied(setting, value, "verified");
    }
    if let Some(toggle) = settings.reduce_motion {
        let enabled = toggle == Toggle::Enabled;
        rt.sim_success(
            &[
                "spawn",
                pin,
                "defaults",
                "write",
                "com.apple.Accessibility",
                "ReduceMotionEnabled",
                "-bool",
                if enabled { "true" } else { "false" },
            ],
            "sim_setting_failed",
        )?;
        let read = rt.sim(
            &[
                "spawn",
                pin,
                "defaults",
                "read",
                "com.apple.Accessibility",
                "ReduceMotionEnabled",
            ],
            4096,
        )?;
        let expected = if enabled { "1" } else { "0" };
        if !read.status.success() || String::from_utf8_lossy(&read.stdout).trim() != expected {
            return Err(Failed::new(
                "sim_read_back_mismatch",
                "The simulator did not report the requested reduce-motion after applying it.",
            ));
        }
        applied("reduce-motion", value_name(toggle), "verified");
    }
    if !settings.privacy.is_empty() {
        let bundle = rt.bundle_id()?;
        for privacy in &settings.privacy {
            rt.sim_success(
                &["privacy", pin, privacy.action, privacy.service, bundle],
                "sim_setting_failed",
            )?;
            applied(
                "privacy",
                format!("{}:{}", privacy.action, privacy.service),
                "not_available",
            );
        }
    }
    match settings.status_bar {
        Some(StatusBar::Clean) => {
            rt.sim_success(
                &[
                    "status_bar",
                    pin,
                    "override",
                    "--time",
                    "9:41",
                    "--dataNetwork",
                    "wifi",
                    "--wifiMode",
                    "active",
                    "--wifiBars",
                    "3",
                    "--cellularMode",
                    "active",
                    "--cellularBars",
                    "4",
                    "--batteryState",
                    "charged",
                    "--batteryLevel",
                    "100",
                ],
                "sim_setting_failed",
            )?;
            applied("status-bar", "clean".into(), "not_available");
        }
        Some(StatusBar::Clear) => {
            rt.sim_success(&["status_bar", pin, "clear"], "sim_setting_failed")?;
            applied("status-bar", "clear".into(), "not_available");
        }
        None => {}
    }
    match settings.location {
        Some(Location::Set {
            latitude,
            longitude,
        }) => {
            let value = format!("{latitude:.6},{longitude:.6}");
            rt.sim_success(&["location", pin, "set", &value], "sim_setting_failed")?;
            applied("location", value, "not_available");
        }
        Some(Location::Clear) => {
            rt.sim_success(&["location", pin, "clear"], "sim_setting_failed")?;
            applied("location", "clear".into(), "not_available");
        }
        None => {}
    }
    if let Some(url) = &settings.open_url {
        rt.sim_success(&["openurl", pin, url], "sim_setting_failed")?;
        // Report only the scheme; paths and queries can carry private values.
        let scheme = scheme(url).unwrap_or_default();
        applied("open-url", format!("{scheme}:"), "not_available");
    }
    rt.require_active()?;
    report.stage = "sim_applied";
    Ok(())
}

/// simctl's literal value for a clap value enum.
fn value_name(value: impl ValueEnum) -> String {
    value
        .to_possible_value()
        .expect("value enums have no skipped variants")
        .get_name()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse_only_known_bounded_values() {
        assert_eq!(
            parse_privacy("grant:photos"),
            Ok(Privacy {
                action: "grant",
                service: "photos"
            })
        );
        assert!(parse_privacy("grant:nope").is_err());
        assert!(parse_privacy("allow:photos").is_err());
        assert_eq!(
            parse_location("-6.2,106.8"),
            Ok(Location::Set {
                latitude: -6.2,
                longitude: 106.8
            })
        );
        assert_eq!(parse_location("clear"), Ok(Location::Clear));
        for invalid in ["91,0", "0,181", "NaN,0", "1e1,0", "0", "a,b"] {
            assert!(parse_location(invalid).is_err(), "{invalid}");
        }
        assert_eq!(parse_url("myapp://x"), Ok("myapp://x".to_owned()));
        for invalid in ["not a url", "", "://x", "1app:x", "app:\u{7}"] {
            assert!(parse_url(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            value_name(ContentSize::AccessibilityExtraExtraExtraLarge),
            "accessibility-extra-extra-extra-large"
        );
    }
}
