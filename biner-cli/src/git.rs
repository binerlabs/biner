//! Local-first Git automation: checks, PRs and CLI releases for the Biner repository, and `land` for any reviewed GitHub branch.
use crate::{
    operation::{Common, Deadline, Failed, Outcome, Report},
    plan::{self, Remote},
};
use clap::Subcommand;
use serde_json::{Value, json};
use std::path::PathBuf;

mod checks;
mod github;
mod land;
mod repo;
mod workflows;

const REPOSITORY: &str = "binerlabs/biner";
const SLUG: &str = "github.com/binerlabs/biner";
const REMOTE: &str = "https://github.com/binerlabs/biner.git";
const BASE: &str = "main";

type GitReport = Report<Value>;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Inspect the canonical Biner checkout without fetching or running code.
    Status(Common),
    /// Run offline format, lint, test and release build on a reviewed commit.
    Check {
        #[command(flatten)]
        common: Common,
        /// Exact reviewed HEAD whose build scripts and tests you trust to execute.
        #[arg(long, value_name = "SHA", value_parser = repo::parse_sha)]
        trust_reviewed_commit: String,
        /// Reuse an exact local proof and intact artifacts for this toolchain.
        #[arg(long)]
        reuse: bool,
    },
    /// Plan or perform a non-force push and open a PR to the Biner main branch.
    Pr {
        #[command(flatten)]
        common: Common,
        #[command(flatten)]
        remote: Remote,
        /// Authenticated GitHub login expected to act in the pinned repository.
        #[arg(long, required_if_eq_any = [("auth", "true"), ("execute", "true")], value_parser = github::parse_actor)]
        actor: Option<String>,
        /// Exact approved single-line PR title.
        #[arg(long)]
        title: String,
        /// Owned regular UTF-8 file containing the approved PR body.
        #[arg(long, value_name = "FILE")]
        body_file: PathBuf,
    },
    /// Plan or publish the exact CLI version at verified remote main, not an app release.
    Release {
        #[command(flatten)]
        common: Common,
        #[command(flatten)]
        remote: Remote,
        /// Authenticated GitHub login expected to act in the pinned repository.
        #[arg(long, required_if_eq_any = [("auth", "true"), ("execute", "true")], value_parser = github::parse_actor)]
        actor: Option<String>,
        /// Explicit stable package version (major.minor.patch) already committed to main.
        #[arg(long, value_parser = repo::parse_version)]
        version: String,
        /// Owned regular UTF-8 file containing the approved changelog and compatibility notes.
        #[arg(long, value_name = "FILE")]
        notes_file: PathBuf,
    },
    /// Push the current branch, open or reuse its PR, merge it and fast-forward the local base, in any GitHub repository. Plans unless --execute.
    Land {
        #[command(flatten)]
        common: Common,
        /// Branch the PR merges into.
        #[arg(long, default_value = "main", value_parser = land::parse_branch)]
        base: String,
        /// Title for a new PR; defaults to the HEAD commit subject.
        #[arg(long)]
        title: Option<String>,
        /// Owned UTF-8 file with the body for a new PR; defaults to the list of commit subjects.
        #[arg(long, value_name = "FILE")]
        body_file: Option<PathBuf>,
        /// Push, open or reuse the PR, merge it and fast-forward the local base.
        #[arg(long)]
        execute: bool,
    },
}

struct Context<'a> {
    host: &'a crate::build::BuildHost,
    repo: repo::Repo,
    status: repo::Status,
    deadline: Deadline,
}

fn with_repo(
    name: &'static str,
    common: &Common,
    task: impl FnOnce(&Context<'_>, &mut GitReport) -> Outcome,
) -> u8 {
    Report::perform(name, common, |report, deadline| {
        let host = plan::host()?;
        let repo = repo::Repo::resolve(common.project.as_deref(), &host.cwd, deadline)?;
        report.project_path = Some(crate::build::path_text(&repo.root));
        let status = repo.status(deadline)?;
        report.text.push(format!(
            "{REPOSITORY} · {} · {} · {}",
            status.branch.as_deref().unwrap_or("detached"),
            status.head,
            if status.dirty { "dirty" } else { "clean" }
        ));
        report.result = json!({"repository": status});
        task(
            &Context {
                host: &host,
                repo,
                status,
                deadline,
            },
            report,
        )
    })
}

fn unavailable(code: &'static str, message: &'static str) -> Failed {
    Failed::blocked(code, message)
}

pub(crate) fn run(args: Args) -> u8 {
    match args.command {
        Action::Status(common) => with_repo("git status", &common, |_, r| {
            r.stage = "local_status";
            Ok(())
        }),
        Action::Check {
            common,
            trust_reviewed_commit,
            reuse,
        } => with_repo("git check", &common, |ctx, r| {
            checks::run(ctx, r, &trust_reviewed_commit, reuse)
        }),
        Action::Pr {
            common,
            remote,
            actor,
            title,
            body_file,
        } => with_repo("git pr", &common, |ctx, r| {
            workflows::pr(ctx, r, &remote, actor.as_deref(), &title, &body_file)
        }),
        Action::Release {
            common,
            remote,
            actor,
            version,
            notes_file,
        } => with_repo("git release", &common, |ctx, r| {
            workflows::release(ctx, r, &remote, actor.as_deref(), &version, &notes_file)
        }),
        Action::Land {
            common,
            base,
            title,
            body_file,
            execute,
        } => land::run(
            &common,
            land::Options {
                base: &base,
                title: title.as_deref(),
                body_file: body_file.as_deref(),
                execute,
            },
        ),
    }
}
