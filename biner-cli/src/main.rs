mod archive;
mod archive_fs;
mod aso;
mod assets;
mod brief;
mod build;
mod build_process;
mod build_report;
mod clean;
mod compact;
mod config;
mod deploy;
mod doctor;
mod git;
mod guide;
mod identity;
mod init;
mod lineage;
mod localization;
mod logs;
mod metadata;
mod metrics;
mod offline;
mod operation;
mod plan;
mod preview;
mod process;
mod profile;
mod providers;
mod qa;
mod record;
mod release;
mod release_asc;
mod report;
mod research;
mod run;
mod runtime;
mod scaffold;
mod screenshot;
mod setup;
mod ship;
mod sim;
mod simulator;
mod status;
mod testing;
mod ui;
mod update;
mod version;
mod watch;
mod workflow;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::{io, path::PathBuf, process::ExitCode};

#[derive(Parser)]
#[command(
    name = "biner",
    version,
    about = "Biner Labs agent-first development CLI",
    after_help = "Start with biner capabilities --json for command contracts and biner next --project DIR --json for read-only workspace guidance. Recommendations do not grant approval.\n\nFor mixed roots use --target web or --target ios after doctor, build, run, test, qa, screenshot, logs or deploy. Use biner web <COMMAND> --help for Web options.",
    arg_required_else_help = true
)]
struct Cli {
    /// Save bounded private counters and phase timings; no telemetry.
    #[arg(long, global = true)]
    profile: bool,
    /// Decision-only --json projection for supported commands (see capabilities).
    #[arg(long, global = true)]
    compact: bool,
    /// With --compact --json, also save the original JSON to a new private file.
    #[arg(
        long,
        global = true,
        requires = "compact",
        value_name = "ABSOLUTE_PATH"
    )]
    full_report: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    #[command(flatten)]
    Workflow(workflow::Commands),
    /// Show compiled build identity and command contracts, without probing accounts.
    Capabilities(identity::Args),
    /// Locate the applicable rules and step in this project's own workflow.
    Guide(guide::Args),
    /// Evaluate supplied market evidence and acquisition economics offline.
    Research(research::Args),
    /// Review a product PDF or compare design coverage without editing the app.
    Brief(brief::Args),
    /// Read or compare retained local execution profiles.
    Profile(profile::Args),
    /// Explain a bounded build, run, test, QA or logs JSON report locally.
    Diagnose(compact::Args),
    /// Watch development inputs and serialize relaunches on the active pin.
    Watch(watch::Args),
    /// Inspect the Biner repository, check a trusted commit, plan a PR or CLI release, or land a reviewed branch in any GitHub repository.
    Git(git::Args),
    /// Check, stage or explicitly replace/roll back a trusted manual installation.
    Update(update::Args),
    /// Audit or package approved local assets without uploading.
    Assets(assets::Args),
    /// Plan or create missing local app declarations and workflow directories.
    Init(init::Args),
    /// Plan or create a local SwiftUI/XcodeGen foundation with approved workflow inputs.
    Scaffold(scaffold::Args),
    /// Validate or show local declarations, or plan a schema migration.
    Config(config::command::Args),
    /// Reconcile app versions or apply an approved local XCConfig and automation edit.
    Version(version::Args),
    /// Audit local String Catalogs and storefront language coverage.
    Localization(localization::Args),
    /// Plan or reconcile exact service bindings and approved provider resources.
    Setup(setup::Args),
    /// Run declared simulator checks, review a candidate or bind it to a verified archive.
    Qa(qa::Args),
    /// Validate storefront content and reconcile approved edits without submission.
    Metadata(metadata::Args),
    /// Plan, build or deploy a locked Astro site to its verified Cloudflare target.
    Deploy(deploy::Args),
    /// Plan, execute or resume gated iOS delivery. Never requests manual publication.
    Ship(ship::Args),
    /// Inspect local receipts or refresh scoped provider and storefront observations.
    Status(status::Args),
    /// Read bounded app-specific aggregates for complete UTC days.
    Metrics(metrics::Args),
    /// Read comparable provider observations for direct apps in a validated studio.
    Portfolio(metrics::portfolio::Args),
    /// Research storefront keywords or separately plan approved tracking additions.
    Aso(aso::Args),
    /// Inventory or remove only approved old, unreferenced Biner build logs.
    Clean(clean::Args),
    /// Drive the app UI on the active pinned simulator through trusted idb: tap, type, swipe, wait and describe.
    Ui(ui::Args),
    /// Set appearance, Dynamic Type, contrast, Reduce Motion, permissions, status bar, location or open a URL on the active pinned simulator.
    Sim(sim::Args),
    /// Check this Mac and optionally a native iOS project.
    Doctor {
        /// Write one schema-versioned JSON report.
        #[arg(long)]
        json: bool,
        /// Attempt supported, scoped, read-only authentication checks.
        #[arg(long)]
        auth: bool,
        /// Inspect a project directory or an Xcode bundle.
        #[arg(long, value_name = "PATH")]
        project: Option<PathBuf>,
    },
    /// Build an existing iOS project for its declared primary simulator.
    Build {
        /// Select a project directory or an Xcode bundle.
        #[arg(long, value_name = "PATH")]
        project: Option<PathBuf>,
        /// Write one schema-versioned JSON report.
        #[arg(long)]
        json: bool,
        /// Limit Xcode execution and output drain, excluding preflight.
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..=3600), default_value_t = 900)]
        timeout: u64,
    },
    /// Plan a release or explicitly authorize App Store Connect delivery.
    Release {
        #[command(flatten)]
        common: operation::Common,
        /// Exact xcarchive from a successful Biner archive report.
        #[arg(long, value_name = "PATH")]
        archive: PathBuf,
        /// Allow upload and attachment, or the more narrowly selected authorized action.
        #[arg(long)]
        execute: bool,
        /// Check a bound candidate and App Store Connect readiness without changing delivery.
        #[arg(long, requires_all = ["auth", "qa_evidence", "bound_candidate"], conflicts_with_all = ["execute", "submit", "publish_approved"])]
        preflight: bool,
        /// Permit scoped App Store Connect reads for --preflight only.
        #[arg(long, requires = "preflight")]
        auth: bool,
        /// Exact QA binding for --preflight, not an approval to submit.
        #[arg(long, requires = "preflight", value_name = "PATH")]
        bound_candidate: Option<PathBuf>,
        /// Check this exact launch event in the same review draft during preflight.
        #[arg(long, requires = "preflight", value_name = "ID")]
        event_id: Option<String>,
        /// Also submit the exact prepared version for App Review.
        #[arg(long, requires = "execute", conflicts_with = "publish_approved")]
        submit: bool,
        /// Request publication of the exact approved manual-release version. Never uploads.
        #[arg(long, requires = "execute")]
        publish_approved: bool,
        /// Owner-approved private QA evidence bound to this archive SHA-256.
        #[arg(long, value_name = "PATH")]
        qa_evidence: Option<PathBuf>,
    },
    /// Verify a signed Release device archive and optionally export a local App Store IPA.
    Archive {
        #[command(flatten)]
        common: operation::Common,
        /// Export a local App Store Connect IPA without uploading it.
        #[arg(long)]
        export: bool,
    },
    /// Capture a PNG of the active pinned simulator without changing its state.
    Screenshot {
        #[command(flatten)]
        common: operation::Common,
        /// Publish to a nonexisting PNG path instead of the private Biner cache.
        #[arg(long, value_name = "PATH")]
        output: Option<PathBuf>,
        /// Also write a PNG copy whose long edge is at most 960 px (result.preview) for cheap viewing; the capture stays full size.
        #[arg(long)]
        preview: bool,
        /// Capture the peer only during an explicit sequential CloudKit QA phase.
        #[arg(long, value_enum, default_value = "primary")]
        simulator: operation::Role,
    },
    /// Read recent diagnostics for the installed app on the active pinned simulator.
    Logs {
        #[command(flatten)]
        common: operation::Common,
        /// Stream redacted app events as NDJSON until limit, timeout or cancellation.
        #[arg(long, conflicts_with_all = ["json", "since", "compact"])]
        follow: bool,
        /// Recent time window: 1m to 24h, with an m, h or d suffix.
        #[arg(long, default_value = "10m", value_parser = logs::parse_since)]
        since: u32,
        /// Maximum unified log entries to return, newest first.
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=500))]
        limit: u32,
        /// Read the peer only during an explicit sequential CloudKit QA phase.
        #[arg(long, value_enum, default_value = "primary")]
        simulator: operation::Role,
    },
    /// Execute the selected shared scheme's iOS tests on one pinned simulator. Repeated runs on unchanged inputs reuse built test products (result.build_reuse).
    Test {
        #[command(flatten)]
        common: operation::Common,
        /// Select enabled unit targets, UI targets, or both.
        #[arg(long, value_enum, default_value = "all")]
        kind: config::TestKind,
        /// Narrow development tests only when changes map unambiguously to test targets.
        #[arg(long, conflicts_with = "only")]
        affected: bool,
        /// Select a target, suite or test. Repeat for up to 32 independent, non-overlapping
        /// selections in one serial run. All must pass. Cannot combine with --affected.
        #[arg(long, value_name = "TEST-ID")]
        only: Vec<String>,
        /// Use the peer only for an explicit sequential CloudKit QA phase.
        #[arg(long, value_enum, default_value = "primary")]
        simulator: operation::Role,
        /// Forward a non-secret NAME=VALUE to the test process as TEST_RUNNER_NAME (max 8).
        /// Only names are reported. BINER_ names are reserved for biner qa.
        #[arg(long, value_name = "NAME=VALUE", value_parser = testing::parse_test_env)]
        test_env: Vec<testing::TestEnv>,
        /// Record the simulator screen during the test run as a private H.264 video (result.video).
        #[arg(long, conflicts_with = "affected")]
        record: bool,
        /// Export every test attachment (not only failures) with ≤960 px previews into a private directory (result.attachments).
        #[arg(long, conflicts_with = "affected")]
        attachments: bool,
    },
    /// Build, install and launch the intended iOS app on a pinned simulator.
    /// No separate build needed. JSON result.build records compilation even if launch fails.
    Run {
        #[command(flatten)]
        common: operation::Common,
        /// Reuse only when the Debug product and its current inputs can both be verified.
        #[arg(long, conflicts_with = "no_build")]
        if_changed: bool,
        /// Reuse a verified prior run, not a separate build. Does not check source freshness.
        #[arg(long)]
        no_build: bool,
        /// Pass a literal argument to the Debug app; repeat as --launch-arg=ARG (max 32).
        #[arg(long, value_name = "ARG", require_equals = true, value_parser = run::parse_launch_arg)]
        launch_arg: Vec<String>,
        /// After launch, return a settled screenshot, app logs since launch and interactable
        /// accessibility elements; fails with app_crashed on an attributed crash.
        #[arg(long)]
        observe: bool,
        /// Uninstall the app from the pinned simulator before installing, so it starts with an empty data container (first launch). Keychain items and privacy decisions may persist.
        #[arg(long)]
        fresh: bool,
        /// Use the peer only for an explicit sequential CloudKit QA phase.
        #[arg(long, value_enum, default_value = "primary")]
        simulator: operation::Role,
    },
}

fn write_build(report: &build::BuildReport, writer: impl io::Write, json: bool) -> u8 {
    if report.write(writer, json).is_err() {
        eprintln!("Could not write the build report.");
        return 1;
    }
    report.exit_code()
}

fn main() -> ExitCode {
    let argv = match workflow::route() {
        Ok(argv) => argv,
        Err(code) => return ExitCode::from(code),
    };
    let mut matches = Cli::command().get_matches_from(argv);
    let command = matches
        .subcommand_name()
        .expect("required subcommand")
        .to_owned();
    let mut leaf = &matches;
    while let Some((_, next)) = leaf.subcommand() {
        leaf = next;
    }
    let json = leaf.try_get_one::<bool>("json").ok().flatten() == Some(&true);
    let cli = Cli::from_arg_matches_mut(&mut matches).unwrap_or_else(|e| e.exit());
    if cli.compact
        && (command != "guide" && (!json || !compact::COMMANDS.contains(&command.as_str())))
    {
        Cli::command()
            .error(
                clap::error::ErrorKind::ArgumentConflict,
                "--compact requires a supported --json operation or guide; see capabilities",
            )
            .exit();
    }
    if let Some(path) = cli.full_report
        && (command == "guide" || compact::prepare(path).is_err())
    {
        eprintln!(
            "--full-report needs a supported compact operation and a new absolute file in a private, canonical, owned local directory."
        );
        return ExitCode::from(2);
    }
    let _session = if matches!(&cli.command, Action::Capabilities(_) | Action::Update(_)) {
        None
    } else {
        match update::session_guard() {
            Ok(guard) => guard,
            Err(e) => {
                eprintln!("{}: {}", e.code, e.message);
                return ExitCode::from(3);
            }
        }
    };
    profile::start(&command, cli.profile, cli.compact);
    let phase = profile::phase("command");
    let code = match cli.command {
        Action::Workflow(args) => workflow::run(args),
        Action::Capabilities(args) => identity::run(args),
        Action::Profile(args) => profile::run(args),
        Action::Guide(args) => guide::run(args, cli.compact),
        Action::Research(args) => research::run(args),
        Action::Brief(args) => brief::run(args),
        Action::Diagnose(args) => compact::diagnose(args),
        Action::Watch(args) => watch::run(args),
        Action::Git(args) => git::run(args),
        Action::Update(args) => update::run(args),
        Action::Assets(args) => assets::run(args),
        Action::Init(args) => init::run(args),
        Action::Scaffold(args) => scaffold::run(args),
        Action::Config(args) => config::command::run(args),
        Action::Version(args) => version::run(args),
        Action::Localization(args) => localization::run(args),
        Action::Setup(args) => setup::run(args),
        Action::Qa(args) => qa::run(args),
        Action::Metadata(args) => metadata::run(args),
        Action::Deploy(args) => deploy::run(args),
        Action::Ship(args) => ship::run(args),
        Action::Status(args) => status::run(args),
        Action::Metrics(args) => metrics::run(args),
        Action::Portfolio(args) => metrics::portfolio::run(args),
        Action::Aso(args) => aso::run(args),
        Action::Clean(args) => clean::run(args),
        Action::Ui(args) => ui::run(args),
        Action::Sim(args) => sim::run(args),
        Action::Release {
            common,
            archive,
            execute,
            submit,
            publish_approved,
            qa_evidence,
            preflight,
            auth: _,
            bound_candidate,
            event_id,
        } => {
            if preflight {
                release::preflight(
                    common,
                    archive,
                    qa_evidence.expect("required by --preflight"),
                    bound_candidate.expect("required by --preflight"),
                    event_id,
                )
            } else {
                release::run(
                    common,
                    &archive,
                    release::Mode::from_flags(execute, submit, publish_approved),
                    qa_evidence.as_deref(),
                )
            }
        }
        Action::Archive { common, export } => archive::run(common, export),
        Action::Screenshot {
            common,
            output,
            preview,
            simulator,
        } => screenshot::run(common, simulator, output.as_deref(), preview),
        Action::Logs {
            common,
            since,
            limit,
            simulator,
            follow,
        } => {
            if follow {
                logs::follow(common, simulator, limit)
            } else {
                logs::run(common, simulator, since, limit)
            }
        }
        Action::Test {
            common,
            kind,
            only,
            simulator,
            affected,
            test_env,
            record,
            attachments,
        } => testing::run(
            common,
            simulator,
            kind,
            &only,
            affected,
            testing::Options {
                env: &test_env,
                record,
                attachments,
            },
        ),
        Action::Doctor {
            json,
            auth,
            project,
        } => {
            let report = doctor::run(project.as_deref(), auth);
            if report.write(io::stdout().lock(), json).is_err() {
                eprintln!("Could not write the diagnostic report.");
                return ExitCode::FAILURE;
            }
            report.exit_code()
        }
        Action::Build {
            project,
            json,
            timeout,
        } => {
            let report = build::run(project.as_deref(), timeout);
            write_build(&report, io::stdout().lock(), json)
        }
        Action::Run {
            common,
            no_build,
            launch_arg,
            simulator,
            if_changed,
            observe,
            fresh,
        } => run::run(
            common,
            simulator,
            no_build,
            &launch_arg,
            if_changed,
            observe,
            fresh,
        ),
    };
    drop(phase);
    profile::finish(code);
    ExitCode::from(code)
}

#[cfg(test)]
#[test]
fn build_report_flush_failure_is_a_cli_failure() {
    struct FailsOnFlush;
    impl io::Write for FailsOnFlush {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("fixture flush failed"))
        }
    }

    let mut report = build::BuildReport::new();
    report.pass();
    assert_eq!(write_build(&report, FailsOnFlush, true), 1);
}
