mod coverage;
mod pdf;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Subcommand)]
enum Action {
    /// Print a local HTML brief to a new review directory and inspect the PDF.
    Render(pdf::RenderArgs),
    /// Inspect an existing PDF and produce review images without replacing it.
    Validate(pdf::ValidateArgs),
    /// Compare brief requirements with supplied design observations offline.
    Coverage(coverage::Args),
}

pub(crate) fn run(args: Args) -> u8 {
    match args.action {
        Action::Render(args) => pdf::render(args),
        Action::Validate(args) => pdf::validate(args),
        Action::Coverage(args) => coverage::run(args),
    }
}
