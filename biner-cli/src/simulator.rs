use crate::{config, report::State};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub(crate) struct SimulatorInventory {
    devices: BTreeMap<String, Vec<Simulator>>,
    runtimes: Vec<Runtime>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Simulator {
    udid: Option<String>,
    name: Option<String>,
    state: Option<String>,
    device_type_identifier: Option<String>,
    is_available: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    identifier: String,
    version: Option<String>,
    platform: Option<String>,
    is_available: Option<bool>,
    supported_architectures: Option<Vec<String>>,
}

pub(crate) fn udid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

pub(crate) fn boot_policy(data: &SimulatorInventory) -> (State, String, Option<&str>) {
    let mut booted = 0;
    let mut unknown = false;
    let mut last = None;
    for dev in data.devices.values().flatten() {
        match dev.state.as_deref() {
            Some("Booted") => {
                booted += 1;
                last = dev.udid.as_deref();
            }
            Some("Shutdown") => (),
            _ => unknown = true,
        }
    }
    if booted > 1 {
        (
            State::Fail,
            format!("{booted} simulators booted; the host-wide limit is one."),
            None,
        )
    } else if unknown {
        (
            State::Unknown,
            format!("{booted} simulators confirmed booted; other device states are unresolved."),
            None,
        )
    } else {
        (
            State::Pass,
            format!("{booted} simulators booted; the host-wide limit is one."),
            last,
        )
    }
}

/// Runtime operations must distinguish no booted simulator from an unidentified one.
pub(crate) fn runtime_boot<'a>(
    data: &'a SimulatorInventory,
    transition: Option<(&str, &str)>,
) -> Result<(Option<&'a str>, bool), &'static str> {
    let mut active = None;
    let mut pending = false;
    for dev in data.devices.values().flatten() {
        match dev.state.as_deref() {
            Some("Shutdown") => (),
            Some("Booted") => {
                let pin = dev
                    .udid
                    .as_deref()
                    .filter(|s| udid(s))
                    .ok_or("A booted simulator has no verifiable UDID.")?;
                if active.replace(pin).is_some() {
                    return Err("Multiple simulators are booted. Restore the one-device limit.");
                }
            }
            state => {
                if pending
                    || !transition.is_some_and(|(pin, expected)| {
                        state == Some(expected)
                            && dev
                                .udid
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(pin))
                    })
                {
                    return Err(
                        "Simulator inventory contains an unknown or unexpected transitional state.",
                    );
                }
                pending = true;
            }
        }
    }
    if active.is_some() && pending {
        return Err("Another simulator booted during a simulator transition.");
    }
    Ok((active, pending))
}

pub(crate) fn pinned(
    data: &SimulatorInventory,
    pin: Option<&str>,
    display: Option<&str>,
    minimum: Option<&[u32]>,
    support: Option<bool>,
    arch: Option<&str>,
) -> (State, &'static str, bool) {
    let Some(pin) = pin.filter(|s| udid(s)) else {
        return (
            State::Unknown,
            "A literal simulator UDID was not declared.",
            false,
        );
    };
    let mut matches = data
        .devices
        .iter()
        .flat_map(|(id, devs)| devs.iter().map(move |d| (id, d)))
        .filter(|(_, dev)| {
            dev.udid
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case(pin))
        });
    let Some((runtime_id, dev)) = matches.next() else {
        return (State::Fail, "The pinned simulator was not found.", false);
    };
    if matches.next().is_some() {
        return (
            State::Unknown,
            "The simulator inventory contains an ambiguous pinned device.",
            false,
        );
    }
    if dev.is_available == Some(false) {
        return (State::Fail, "The pinned simulator is unavailable.", false);
    }
    if dev
        .device_type_identifier
        .as_deref()
        .is_some_and(|s| s != "com.apple.CoreSimulator.SimDeviceType.iPhone-17")
    {
        return (
            State::Fail,
            "The pinned simulator is not an iPhone 17.",
            false,
        );
    }
    if support == Some(false) {
        return (
            State::Fail,
            "The project does not support the iOS Simulator platform.",
            false,
        );
    }
    let mut runtimes = data.runtimes.iter().filter(|r| r.identifier == *runtime_id);
    let Some(runtime) = runtimes.next() else {
        return (
            State::Fail,
            "The pinned simulator runtime is not installed.",
            false,
        );
    };
    if runtimes.next().is_some() {
        return (
            State::Unknown,
            "The pinned simulator runtime is ambiguous.",
            false,
        );
    }
    if runtime.is_available == Some(false)
        || runtime.platform.as_deref().is_some_and(|p| p != "iOS")
    {
        return (
            State::Fail,
            "The pinned simulator does not have an available iOS runtime.",
            false,
        );
    }
    if let (Some(arches), Some(arch)) = (&runtime.supported_architectures, arch)
        && !arches.iter().any(|a| a == arch)
    {
        return (
            State::Fail,
            "The pinned simulator runtime does not support the host architecture.",
            false,
        );
    }
    let version = runtime.version.as_deref().and_then(config::version);
    if version
        .as_deref()
        .zip(minimum)
        .is_some_and(|(actual, required)| actual < required)
    {
        return (
            State::Fail,
            "The pinned simulator runtime is older than the deployment target.",
            false,
        );
    }
    if dev.is_available.is_none()
        || dev.device_type_identifier.is_none()
        || !matches!(dev.state.as_deref(), Some("Booted" | "Shutdown"))
        || runtime.is_available.is_none()
        || runtime.platform.is_none()
        || (runtime.supported_architectures.is_some() && arch.is_none())
        || version.is_none()
        || minimum.is_none()
    {
        return (
            State::Unknown,
            "Pinned simulator compatibility could not be established.",
            false,
        );
    }
    let mismatch = display
        .filter(|s| !s.trim().is_empty())
        .is_some_and(|name| dev.name.as_deref() != Some(name));
    (
        State::Pass,
        "Pinned iPhone 17 and installed iOS runtime verified.",
        mismatch,
    )
}
