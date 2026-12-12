use crate::{
    build::{self, BuildHost, Cache, Xcode},
    build_process, build_report,
    config::{self, BuildSelection},
    operation::{self, Captured, Deadline, Failed, Outcome, Report, Role},
    report::State,
    simulator::{self, SimulatorInventory},
};
use serde::Serialize;
use std::{
    ffi::OsStr,
    fs::File,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

pub(crate) struct Runtime<'a> {
    pub host: &'a BuildHost,
    pub root: PathBuf,
    pub selected: BuildSelection,
    pub xcode: Xcode,
    pub arch: String,
    pub role: Role,
    pub deadline: Deadline,
    _host_lock: File,
}

impl<'a> Runtime<'a> {
    pub fn resolve<T: Serialize>(
        host: &'a BuildHost,
        explicit: Option<&Path>,
        role: Role,
        initialize: bool,
        report: &mut Report<T>,
        deadline: Deadline,
    ) -> Outcome<Self> {
        let (root, bundle) = config::build_scope(explicit, &host.cwd, &host.home)
            .map_err(|reason| Failed::new("invalid_project", reason))?;
        report.project_path = Some(build::path_text(&root));
        let selected =
            config::resolve_simulator(&root, bundle.as_deref(), &host.home, initialize, |p| {
                host.plist(p)
            })
            .map_err(|reason| Failed::new("invalid_project", reason))?;
        if role == Role::Peer && selected.cloudkit_peer.is_none() {
            return Err(Failed::new(
                "peer_unavailable",
                "Peer requires explicit CloudKit app evidence and a distinct declared peer pin.",
            ));
        }
        let xcode = host.xcode(&root).ok_or_else(|| {
            Failed::new(
                "xcode_unavailable",
                "Select a trusted full Xcode with iOS Simulator support.",
            )
        })?;
        let arch = host.arch().ok_or_else(|| {
            Failed::new(
                "destination_unavailable",
                "Could not verify the host architecture.",
            )
        })?;
        let cache = build::private_cache(&host.home, &root)?;
        let lock = build::exclusive_lock(&cache.join("simulator-host.lock"))?;
        Ok(Self {
            host,
            root,
            selected,
            xcode,
            arch,
            role,
            deadline,
            _host_lock: lock,
        })
    }

    pub fn cache(&self) -> Outcome<Cache> {
        Ok(Cache::acquire(
            &self.host.home,
            &self.root,
            &self.selected.bundle,
            &self.selected.scheme,
        )?)
    }

    pub fn pin(&self) -> &str {
        match self.role {
            Role::Primary => &self.selected.primary_udid,
            Role::Peer => self.selected.cloudkit_peer.as_deref().unwrap(),
        }
    }

    pub fn clean(&self, raw: &str, truncated: &mut bool) -> String {
        let mut value = raw.to_owned();
        for pin in [
            Some(self.selected.primary_udid.as_str()),
            self.selected.cloudkit_peer.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            build_report::redact_pin(&mut value, pin);
        }
        build_report::field(&value, truncated)
    }

    pub fn bundle_id(&self) -> Outcome<&str> {
        self.selected.bundle_id.as_deref().ok_or_else(|| {
            Failed::new(
                "bundle_unverified",
                "Declare a literal, reconciled app bundle identifier.",
            )
        })
    }

    pub fn tool(&self, name: &str) -> Command {
        let mut cmd =
            build_process::command(&self.host.xcrun, &self.xcode.developer, &self.host.home);
        cmd.arg(name);
        cmd
    }

    pub fn project_command(&self) -> Command {
        self.xcode.project_command(
            &self.host.home,
            self.selected.kind,
            &self.selected.bundle,
            &self.selected.scheme,
        )
    }

    pub fn sim(&self, args: &[impl AsRef<OsStr>], limit: usize) -> Outcome<Captured> {
        let mut cmd = self.tool("simctl");
        cmd.args(args);
        operation::capture(cmd, self.deadline, limit)
    }

    fn inventory(&self) -> Outcome<SimulatorInventory> {
        operation::json(
            &self.sim(&["list", "--json"], 4 * 1024 * 1024)?,
            "inventory_unavailable",
            "Could not read complete selected-Xcode simulator inventory.",
        )
    }

    fn verify_pin(&self, inventory: &SimulatorInventory, pin: &str) -> Outcome {
        let (status, reason, _) = simulator::pinned(
            inventory,
            Some(pin),
            None,
            Some(&self.selected.minimum),
            Some(true),
            Some(&self.arch),
        );
        if status != State::Pass {
            return Err(Failed::new("destination_unavailable", reason));
        }
        Ok(())
    }

    fn snapshot(&self, transition: Option<(&str, &str)>) -> Outcome<(Option<String>, bool)> {
        let inventory = self.inventory()?;
        let (active, pending) = simulator::runtime_boot(&inventory, transition)
            .map_err(|reason| Failed::new("simulator_policy", reason))?;
        let selected = self.pin();
        if !pending || transition.is_none_or(|(pin, _)| !pin.eq_ignore_ascii_case(selected)) {
            self.verify_pin(&inventory, selected)?;
        }
        if let Some(other) = active.filter(|pin| !pin.eq_ignore_ascii_case(selected)) {
            let paired = self.selected.cloudkit_peer.as_deref().is_some_and(|peer| {
                other.eq_ignore_ascii_case(peer)
                    || other.eq_ignore_ascii_case(&self.selected.primary_udid)
            });
            if !paired {
                return Err(Failed::new(
                    "foreign_simulator_booted",
                    "An unrelated simulator is booted. Resolve the conflict without Biner shutting it down.",
                ));
            }
            self.verify_pin(&inventory, other)?;
        }
        Ok((active.map(str::to_owned), pending))
    }

    pub fn preflight(&self) -> Outcome {
        self.available().map(|_| ())
    }

    fn available(&self) -> Outcome<bool> {
        let (active, _) = self.snapshot(None)?;
        if active.is_some() && !is_pin(active.as_deref(), self.pin()) {
            return Err(Failed::blocked(
                "other_pin_active",
                "The other pin is active. Only a managed CloudKit QA transition may switch devices.",
            ));
        }
        Ok(active.is_some())
    }

    /// The caller owns both the simulator lock and this run's selected build slot.
    pub fn switch_cloudkit(&mut self, next: Role) -> Outcome {
        let peer = self.selected.cloudkit_peer.as_deref().ok_or_else(|| {
            Failed::blocked("peer_unavailable", "Verify a distinct CloudKit peer pin.")
        })?;
        if next == self.role || peer.eq_ignore_ascii_case(&self.selected.primary_udid) {
            return Err(Failed::new(
                "invalid_transition",
                "Expected two distinct CloudKit roles.",
            ));
        }
        let inventory = self.inventory()?;
        self.verify_pin(&inventory, peer)?;
        self.verify_pin(&inventory, &self.selected.primary_udid)?;
        self.require_active()?;
        self.sim_success(&["shutdown", self.pin()], "shutdown_failed")?;
        self.transition(self.pin(), "Shutting Down", false)?;
        self.role = next;
        self.boot()
    }

    pub fn require_active(&self) -> Outcome {
        let (active, _) = self.snapshot(None)?;
        if is_pin(active.as_deref(), self.pin()) {
            return Ok(());
        }
        Err(Failed::blocked(
            "simulator_not_active",
            "The requested pinned simulator is not the sole booted device. Run the app on that role first.",
        ))
    }

    fn transition(&self, pin: &str, state: &str, expected_booted: bool) -> Outcome {
        let wait = self.deadline.capped(Duration::from_secs(15));
        loop {
            let (active, pending) = self.snapshot(Some((pin, state)))?;
            if !pending {
                if expected_booted && is_pin(active.as_deref(), pin)
                    || !expected_booted && active.is_none()
                {
                    return Ok(());
                }
                if active
                    .as_deref()
                    .is_some_and(|id| !id.eq_ignore_ascii_case(pin))
                {
                    return Err(Failed::new(
                        "simulator_race",
                        "Simulator state changed externally during a transition.",
                    ));
                }
            }
            thread::sleep(wait.left()?.min(Duration::from_millis(150)));
        }
    }

    pub fn ready(&self) -> Outcome {
        if self.available()? {
            self.await_boot()
        } else {
            self.boot()
        }
    }

    fn boot(&self) -> Outcome {
        if self.snapshot(None)?.0.is_some() {
            return Err(Failed::new(
                "simulator_race",
                "A simulator booted before Biner could boot the selected device.",
            ));
        }
        self.sim_success(&["boot", self.pin()], "boot_failed")?;
        self.transition(self.pin(), "Booting", true)?;
        self.await_boot()
    }

    fn await_boot(&self) -> Outcome {
        self.sim_success(&["bootstatus", self.pin()], "boot_not_ready")?;
        self.require_active()
    }

    pub fn sim_success(&self, args: &[impl AsRef<OsStr>], code: &'static str) -> Outcome<Captured> {
        let result = self.sim(args, 16 * 1024)?;
        if !result.status.success() {
            return Err(Failed::new(
                code,
                "Selected-Xcode simctl rejected the operation; check the app, pin and device state.",
            ));
        }
        Ok(result)
    }
}

pub(crate) fn system_host() -> Outcome<BuildHost> {
    BuildHost::system().ok_or_else(|| {
        Failed::new(
            "host_unavailable",
            "Could not verify the effective user's account home.",
        )
    })
}

fn is_pin(active: Option<&str>, pin: &str) -> bool {
    active.is_some_and(|s| s.eq_ignore_ascii_case(pin))
}
