mod build;
mod build_process;
mod build_report;
mod config;
mod doctor;
mod process;
mod report;
mod simulator;

use clap::{Parser, Subcommand};
use std::{io, path::PathBuf, process::ExitCode};

#[derive(Parser)]
#[command(
    name = "biner",
    version,
    about = "Biner Labs local development CLI",
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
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
}

fn write_build(report: &build::BuildReport, writer: impl io::Write, json: bool) -> u8 {
    if report.write(writer, json).is_err() {
        eprintln!("Could not write the build report.");
        return 1;
    }
    report.exit_code()
}

fn main() -> ExitCode {
    let code = match Cli::parse().command {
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
    };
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
