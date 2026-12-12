use crate::{
    build_process,
    operation::{Common, Deadline, Failed, Outcome, Report, Role},
    run::{self, ResultFields, inputs},
    runtime::{self, Runtime},
};
use clap::Args as ClapArgs;
use serde::Serialize;
use std::{
    thread,
    time::{Duration, Instant},
};

#[derive(ClapArgs)]
pub(crate) struct Args {
    #[command(flatten)]
    pub(crate) common: Common,
    /// Use an already-booted approved pin; never boot or switch simulators.
    #[arg(long, value_enum, default_value = "primary")]
    pub(crate) simulator: Role,
    /// Pass a literal argument only to this app on each launch.
    #[arg(long, allow_hyphen_values = true, value_parser = run::parse_launch_arg)]
    pub(crate) launch_arg: Vec<String>,
    /// Wait for this much input-quiet time before rebuilding.
    #[arg(long, value_parser = clap::value_parser!(u64).range(100..=5000), default_value_t = 400)]
    pub(crate) debounce_ms: u64,
    /// Run one iteration and exit without waiting for further edits.
    #[arg(long, conflicts_with = "max_builds")]
    pub(crate) once: bool,
    /// Stop after this many build/relaunch attempts, including the first.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=30), default_value_t = 30)]
    pub(crate) max_builds: u32,
}

#[derive(Default, Serialize)]
pub(crate) struct Summary {
    attempts: u32,
    launches: u32,
    failed_iterations: u32,
    coalesced_changes: u32,
    stopped: &'static str,
}

pub(crate) fn run(args: Args) -> u8 {
    Report::perform("watch", &args.common, |report, deadline| {
        let mut summary = Summary::default();
        let result = runtime::system_host()
            .and_then(|host| execute(&host, &args, deadline, report, &mut summary));
        if let Err(error) = &result {
            summary.stopped = error.code;
        }
        if result.is_ok() {
            report.stage = "watch_complete";
        }
        if !args.common.json {
            report.text.push(format!(
                "Watch stopped: {} ({} attempts, {} launches, {} failed).",
                summary.stopped, summary.attempts, summary.launches, summary.failed_iterations
            ));
        }
        report.result.watch = Some(summary);
        result
    })
}

pub(crate) fn execute(
    host: &crate::build::BuildHost,
    args: &Args,
    deadline: Deadline,
    report: &mut Report<ResultFields>,
    summary: &mut Summary,
) -> Outcome {
    run::validate_launch_args(&args.launch_arg)?;
    let _signals = build_process::Signals::install()?;
    let project = args.common.project.as_deref();
    let mut rt = Runtime::resolve(host, project, args.simulator, false, report, deadline)?;
    rt.bundle_id()?;
    // Runtime retains the host-wide simulator lock for the entire session.
    // The build slot is separately held only for one serialized iteration.
    rt.require_active()?;
    let max_builds = if args.once { 1 } else { args.max_builds };
    let initial = inputs::observe(&rt.root, deadline, inputs::Scope::Watch, true)?;
    let (mut generation, mut content) = (initial.generation, initial.digest());
    drop(initial);
    let mut debounce = Debounce::new(Duration::from_millis(args.debounce_ms));
    loop {
        check_cancelled()?;
        rt.selected = run::current_selection(&rt, project)?;
        rt.require_active()?;
        report.stage = "watch_iteration";
        report.result = ResultFields::default();
        report.diagnostics.clear();
        report.diagnostics_truncated = false;
        report.logs_truncated = false;
        summary.attempts += 1;
        let last = {
            let _phase = crate::profile::phase("watch_iteration");
            let cache = rt.cache()?;
            run::watch_launch(&rt, &cache, project, &args.launch_arg, report)
        };
        match &last {
            Ok(()) => summary.launches += 1,
            Err(error) => {
                summary.failed_iterations += 1;
                if !matches!(
                    error.code,
                    "xcodebuild_failed" | "development_inputs_changed"
                ) {
                    return last;
                }
            }
        }
        if !args.common.json {
            eprintln!(
                "Watch iteration {}: {}",
                summary.attempts,
                last.as_ref().err().map_or("launched", |e| e.code)
            );
        }
        if summary.attempts >= max_builds {
            summary.stopped = "iteration_limit";
            return last;
        }
        report.stage = "watch_idle";
        loop {
            check_cancelled()?;
            let wait = match deadline.left() {
                Ok(left) => left.min(Duration::from_millis(100)),
                Err(error) if debounce.pending() => return Err(error),
                Err(_) => {
                    summary.stopped = "time_limit";
                    return last;
                }
            };
            thread::sleep(wait);
            check_cancelled()?;
            if deadline.left().is_err() {
                continue;
            }
            let observed = match inputs::observe(&rt.root, deadline, inputs::Scope::Watch, false) {
                Ok(observed) => observed,
                Err(error) if error.code == "development_inputs_changed" => {
                    debounce.change(Instant::now(), summary);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if observed.generation != generation {
                generation = observed.generation;
                debounce.change(Instant::now(), summary);
            }
            if debounce.ready(Instant::now()) {
                let snapshot = match inputs::observe(&rt.root, deadline, inputs::Scope::Watch, true)
                {
                    Ok(snapshot) => snapshot,
                    Err(error) if error.code == "development_inputs_changed" => {
                        debounce.change(Instant::now(), summary);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if snapshot.generation != generation {
                    generation = snapshot.generation;
                    debounce.change(Instant::now(), summary);
                    continue;
                }
                debounce.clear();
                let changed = snapshot.digest();
                if changed != content {
                    content = changed;
                    break;
                }
            }
        }
    }
}

fn check_cancelled() -> Outcome {
    if build_process::cancelled() {
        Err(Failed::new("cancelled", "Foreground watch was cancelled."))
    } else {
        Ok(())
    }
}

struct Debounce {
    since: Option<Instant>,
    quiet: Duration,
}

impl Debounce {
    fn new(quiet: Duration) -> Self {
        Self { since: None, quiet }
    }
    fn pending(&self) -> bool {
        self.since.is_some()
    }
    fn change(&mut self, now: Instant, summary: &mut Summary) {
        if self.since.replace(now).is_some() {
            summary.coalesced_changes = summary.coalesced_changes.saturating_add(1);
        }
    }
    fn ready(&self, now: Instant) -> bool {
        self.since
            .is_some_and(|since| now.duration_since(since) >= self.quiet)
    }
    fn clear(&mut self) {
        self.since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rapid_changes_yield_one_iteration_after_the_last_quiet_period() {
        let at = Instant::now();
        let tick = |ms| at + Duration::from_millis(ms);
        let mut gate = Debounce::new(Duration::from_millis(400));
        let mut summary = Summary::default();
        gate.change(tick(0), &mut summary);
        gate.change(tick(150), &mut summary);
        gate.change(tick(300), &mut summary);
        assert!(!gate.ready(tick(699)));
        assert!(gate.ready(tick(700)));
        gate.clear();
        assert!(!gate.ready(tick(3000)));
        assert_eq!(summary.coalesced_changes, 2);
    }
}
