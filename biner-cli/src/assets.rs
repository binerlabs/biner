use crate::{
    build, config,
    metadata::packaging::{self, ResultFields},
    operation::{Common, Report},
    plan,
};
use std::path::PathBuf;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Audit explicit approved local assets without writing anything.
    Audit(Inputs),
    /// Copy validated bytes into a new private directory without replacing anything.
    Export {
        #[command(flatten)]
        inputs: Inputs,
        /// Absolute path of a directory that does not yet exist, outside Git and the project.
        #[arg(long, value_name = "NEW_DIRECTORY")]
        output: PathBuf,
    },
}

#[derive(clap::Args)]
struct Inputs {
    #[command(flatten)]
    common: Common,
    /// Project-relative versioned manifest of the approved source assets.
    #[arg(long, value_name = "PATH")]
    manifest: PathBuf,
}

pub(crate) fn run(args: Args) -> u8 {
    let (inputs, output) = match args.command {
        Command::Audit(inputs) => (inputs, None),
        Command::Export { inputs, output } => (inputs, Some(output)),
    };
    Report::<ResultFields>::perform("assets", &inputs.common, |report, d| {
        report.stage = if output.is_some() { "export" } else { "audit" };
        let host = plan::host()?;
        let p = config::automation(inputs.common.project.as_deref(), &host)?;
        report.project_path = Some(build::path_text(&p.root));
        let receipt = packaging::run(
            &p,
            &inputs.manifest,
            output.as_deref(),
            d,
            &mut report.result,
        );
        report.result.text_findings(&mut report.text);
        report.status = if let Some(receipt) = receipt? {
            report.artifact("asset_package_manifest", &receipt);
            "EXPORTED"
        } else {
            "AUDITED"
        };
        report.text.push(format!("{} verified files. Creative review is still required; no App Store operations were performed.", report.result.files.len()));
        Ok(())
    })
}
