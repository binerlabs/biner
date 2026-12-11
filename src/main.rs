mod config;
mod doctor;
mod process;
mod report;

use clap::{Parser, Subcommand};
use std::{io, path::PathBuf, process::ExitCode};

#[derive(Parser)]
#[command(
    name = "biner",
    version,
    about = "Biner Labs local diagnostics",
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
}

fn main() -> ExitCode {
    let Action::Doctor {
        json,
        auth,
        project,
    } = Cli::parse().command;
    let report = doctor::run(project.as_deref(), auth);
    if report.write(io::stdout().lock(), json).is_err() {
        eprintln!("Could not write the diagnostic report.");
        return ExitCode::FAILURE;
    }
    ExitCode::from(report.exit_code())
}
