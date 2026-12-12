use crate::{
    archive::{self, Identity, Platform},
    build::BuildHost,
    config::{self, AutomationProject, ReleaseInputs},
    lineage,
    operation::{Common, Deadline, Failed, Outcome, Report},
    plan, release,
};
use serde::Serialize;
use std::path::{Path, PathBuf};

mod edit;
mod transaction;

#[cfg(test)]
mod tests;

const VERSION: &str = "MARKETING_VERSION";
const BUILD: &str = "CURRENT_PROJECT_VERSION";
const AUTOMATION: &str = "biner.automation.toml";

#[derive(clap::Args)]
#[command(group(clap::ArgGroup::new("operation").required(true).args(["show", "set"])))]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    /// Inspect versions and static write eligibility without changing anything.
    #[arg(long, requires = "project", conflicts_with_all = ["plan", "execute", "approve"])]
    show: bool,
    /// Explicit app marketing version; never increments automatically.
    #[arg(long, value_name = "VERSION", requires_all = ["project", "build"])]
    set: Option<String>,
    /// Explicit app build number.
    #[arg(long, value_name = "NUMBER", requires = "set")]
    build: Option<String>,
    #[command(flatten)]
    apply: plan::Apply,
}

fn valid(value: &str) -> bool {
    archive::valid_number(value) && config::version(value).is_some()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Values {
    version: String,
    #[serde(rename = "build_number")]
    build: String,
}

impl Values {
    fn new(version: String, build: String) -> Outcome<Self> {
        if valid(&version) && valid(&build) {
            return Ok(Self { version, build });
        }
        Err(Failed::new(
            "invalid_app_version",
            "Use one to three nonempty numeric components, at most 32 characters, for both the app version and build number.",
        ))
    }
}

#[derive(Default, Serialize)]
struct Evidence {
    version: Option<String>,
    build_number: Option<String>,
}
impl Evidence {
    fn read(version: Option<&str>, build: Option<&str>) -> Self {
        Self {
            version: version.filter(|s| valid(s)).map(str::to_owned),
            build_number: build.filter(|s| valid(s)).map(str::to_owned),
        }
    }

    fn text(&self) -> String {
        format!(
            "{} / {}",
            self.version.as_deref().unwrap_or("unverified"),
            self.build_number.as_deref().unwrap_or("unverified")
        )
    }
}

#[derive(Serialize)]
struct Change {
    file: PathBuf,
    field: &'static str,
    before: String,
    after: String,
}

#[derive(Default, Serialize)]
struct ResultFields {
    xcode_project: Option<PathBuf>,
    scheme: Option<String>,
    target: Option<String>,
    version_source: Option<PathBuf>,
    source: Evidence,
    generated: Evidence,
    generator: Evidence,
    automation: Evidence,
    issues: Vec<&'static str>,
    write_eligible: bool,
    changes: Vec<Change>,
    approval_digest: Option<String>,
    applied: bool,
    // A local read alone cannot rule out build reuse at App Store Connect.
    remote_build_reuse: &'static str,
}

fn declarations() -> Failed {
    Failed::blocked(
        "version_declarations_unverified",
        "Use one shared literal XCConfig version pair for Debug and Release, a matching generated project, and a matching explicit [release] table in biner.automation.toml.",
    )
}

impl ResultFields {
    fn selection(&mut self, p: &AutomationProject, inputs: &ReleaseInputs) {
        self.xcode_project = inputs
            .app_project
            .strip_prefix(&p.root)
            .ok()
            .map(Path::to_owned);
        self.scheme = Some(inputs.scheme.clone());
        self.target = Some(inputs.target.clone());
        self.version_source = inputs
            .version_file
            .as_ref()
            .and_then(|f| f.strip_prefix(&p.root).ok())
            .map(Path::to_owned);
        self.source = Evidence::read(
            inputs.source_version.as_deref(),
            inputs.source_build.as_deref(),
        );
        self.generated = Evidence::read(
            inputs.generated_version.as_deref(),
            inputs.generated_build.as_deref(),
        );
        self.generator = Evidence::read(
            inputs.generator_version.as_deref(),
            inputs.generator_build.as_deref(),
        );
        self.automation = Evidence::read(
            inputs.automation_version.as_deref(),
            inputs.automation_build.as_deref(),
        );
        self.issues.clone_from(&inputs.issues);
    }
}

struct Declarations {
    xcconfig: transaction::Original,
    automation: transaction::Original,
    current: Values,
}

impl Declarations {
    fn read(p: &AutomationProject, inputs: &ReleaseInputs) -> Outcome<Self> {
        if !inputs.version_writable {
            return Err(declarations());
        }
        let source = inputs.version_file.as_ref().ok_or_else(declarations)?;
        let current = Values::new(
            inputs.source_version.clone().ok_or_else(declarations)?,
            inputs.source_build.clone().ok_or_else(declarations)?,
        )?;
        if !matches_values(inputs, &current)
            || inputs.bundle_id.as_ref() != p.app.bundle_id.as_ref()
            || inputs.bundle_id.is_none()
        {
            return Err(declarations());
        }
        let xcconfig = transaction::Original::read(&p.root, source)?;
        let automation = transaction::Original::read(&p.root, &p.root.join(AUTOMATION))?;
        Ok(Self {
            xcconfig,
            automation,
            current,
        })
    }

    fn validate(&self) -> Outcome {
        edit::validate(&self.xcconfig.text, &self.automation.text, &self.current)
    }

    fn proposals(&self, requested: &Values) -> Outcome<(String, String)> {
        Ok((
            edit::xcconfig(&self.xcconfig.text, &self.current, requested)?,
            edit::automation(&self.automation.text, &self.current, requested)?,
        ))
    }

    fn recheck(&self, root: &Path) -> Outcome {
        self.xcconfig.recheck(root)?;
        self.automation.recheck(root)
    }

    fn changes(&self, after: &Values) -> Vec<Change> {
        let mut changes = Vec::new();
        for (file, version, build) in [
            (&self.xcconfig.path, VERSION, BUILD),
            (&self.automation.path, "version", "build_number"),
        ] {
            for (field, before, after) in [
                (version, &self.current.version, &after.version),
                (build, &self.current.build, &after.build),
            ] {
                if before != after {
                    changes.push(Change {
                        file: file.clone(),
                        field,
                        before: before.clone(),
                        after: after.clone(),
                    });
                }
            }
        }
        changes.sort_unstable_by(|a, b| a.file.cmp(&b.file).then(a.field.cmp(b.field)));
        changes
    }
}

fn matches_values(inputs: &ReleaseInputs, values: &Values) -> bool {
    [
        (inputs.source_version.as_ref(), inputs.source_build.as_ref()),
        (
            inputs.generated_version.as_ref(),
            inputs.generated_build.as_ref(),
        ),
        (
            inputs.automation_version.as_ref(),
            inputs.automation_build.as_ref(),
        ),
    ]
    .into_iter()
    .all(|(version, build)| version == Some(&values.version) && build == Some(&values.build))
}

#[derive(Serialize)]
struct Input<'a> {
    path: &'a Path,
    root_id: &'a transaction::DirectoryId,
    parent_id: &'a transaction::DirectoryId,
    stamp: &'a transaction::Stamp,
    before_sha256: &'a str,
    after_sha256: String,
}
impl<'a> Input<'a> {
    fn new(original: &'a transaction::Original, proposal: &str) -> Self {
        Self {
            path: &original.path,
            root_id: &original.root_id,
            parent_id: &original.parent_id,
            stamp: &original.stamp,
            before_sha256: &original.sha256,
            after_sha256: plan::hash(proposal.as_bytes()),
        }
    }
}

#[derive(Serialize)]
struct Action<'a> {
    xcode_bundle: &'a Path,
    xcode_project: &'a Path,
    scheme: &'a str,
    target: &'a str,
    configuration: &'a str,
    asc_app_id: Option<&'a str>,
    team: Option<&'a str>,
    source_lineage: lineage::Lineage,
    preferred_tag: Option<&'a str>,
    delivery_evidence: &'a release::LocalVersionEvidence,
    before: Identity,
    after: &'a Identity,
    inputs: [Input<'a>; 2],
}

pub(crate) fn run(args: Args) -> u8 {
    Report::<ResultFields>::perform("version", &args.common, |report, d| {
        let host = plan::host()?;
        run_with(&host, &args, report, d)
    })
}

fn run_with(
    host: &BuildHost,
    args: &Args,
    report: &mut Report<ResultFields>,
    d: Deadline,
) -> Outcome {
    report.result.remote_build_reuse = "unknown";
    config::check_project_input(args.common.project.as_deref(), host)?;
    let requested = args
        .set
        .as_ref()
        .zip(args.build.as_ref())
        .map(|(v, b)| Values::new(v.clone(), b.clone()))
        .transpose()?;
    d.left()?;
    let explicit = args.common.project.as_deref();
    // Block writes after interruption even if one file is now inconsistent, so
    // the operator receives recovery instructions instead of a generic conflict.
    if requested.is_some() {
        let (root, _) = config::build_scope(explicit, &host.cwd, &host.home)
            .map_err(|detail| Failed::new("invalid_project", detail))?;
        transaction::check_pending(host, &root)?;
    }
    let mut p = config::automation(explicit, host)?;
    report.project_path = Some(crate::build::path_text(&p.root));
    report.result.automation = Evidence::read(
        p.spec.release.version.as_deref(),
        p.spec.release.build_number.as_deref(),
    );
    let mut inputs = config::release_inputs(&p, host).inspect_err(|failure| {
        report.result.issues.push(failure.code);
        if args.show {
            report
                .text
                .push(format!("Automation: {}", report.result.automation.text()));
        }
    })?;
    report.result.selection(&p, &inputs);
    if args.show {
        report.stage = "shown";
        report.text.extend([
            format!("Shared XCConfig: {}", report.result.source.text()),
            format!("Generated Release: {}", report.result.generated.text()),
            format!(
                "XcodeGen direct settings: {}",
                report.result.generator.text()
            ),
            format!("Automation: {}", report.result.automation.text()),
        ]);
    }
    let mut files = Declarations::read(&p, &inputs);
    if args.show {
        if let Ok(files) = &files {
            match files.validate() {
                Ok(()) => report.result.write_eligible = true,
                Err(_) => report
                    .result
                    .issues
                    .push("version_literal_spans_unverified"),
            }
        }
        if !report.result.write_eligible && report.result.issues.is_empty() {
            report.result.issues.push("version_declarations_unverified");
        }
        report.text.push(format!(
            "Static write eligibility: {}. Git, local tags and build reuse were not evaluated.",
            if report.result.write_eligible {
                "eligible"
            } else {
                "unverified"
            }
        ));
        report.text.extend(
            report
                .result
                .issues
                .iter()
                .map(|issue| format!("Check: {issue}")),
        );
        return Ok(());
    }
    let requested = requested.ok_or_else(declarations)?;
    let initial = files.as_ref().map_err(Clone::clone)?;
    if initial.current == requested {
        // An approval is for a specific transition, not merely a desired state.
        if args.apply.approve.is_some() {
            return Err(plan::stale());
        }
        initial.validate()?;
        report.result.write_eligible = true;
        report.stage = "unchanged";
        report
            .text
            .push("The exact app version and build already agree. No files changed.".into());
        return Ok(());
    }

    let root = p.root.clone();
    let execute = args.apply.execute;
    if execute && args.apply.approve.is_none() {
        return Err(plan::stale());
    }
    let _project_lock = execute.then(|| plan::lock(host, &root)).transpose()?;
    if execute {
        transaction::check_pending(host, &root)?;
        p = config::automation(explicit, host)?;
        if p.root != root {
            return Err(plan::stale());
        }
        inputs = config::release_inputs(&p, host)?;
        report.result.selection(&p, &inputs);
        files = Declarations::read(&p, &inputs);
    }
    let files = files?;
    let (xcconfig, automation) = files.proposals(&requested)?;
    report.result.write_eligible = true;
    report.result.changes = files.changes(&requested);
    if report.result.changes.is_empty() {
        // The initial non-no-op changed underneath us before acquiring the lock.
        return Err(plan::stale());
    }
    let before = p.identity()?;
    let after = Identity {
        bundle_id: before.bundle_id.clone(),
        version: requested.version.clone(),
        build_number: requested.build.clone(),
        platform: Platform::Ios,
    };
    let app = p.asc_id();
    let _release_lock = if execute && p.team().is_some() {
        app.as_deref()
            .map(|app| release::version_lock(host, &root, app, &after.version))
            .transpose()?
    } else {
        None
    };
    let preferred_tag = p
        .studio
        .preferred_release_tag_prefix
        .as_ref()
        .map(|prefix| format!("refs/tags/{prefix}{}", requested.version));
    let evidence = release::local_version_evidence(host, &root, app.as_deref(), &after, d)?;
    let lineage = lineage::clean(&root, &[&files.xcconfig.path, &files.automation.path], d)?;
    if let Some(reference) = &preferred_tag {
        lineage::require_untagged(&root, reference, d)?;
    }
    files.recheck(&root)?;
    let action = Action {
        xcode_bundle: &inputs.bundle,
        xcode_project: &inputs.app_project,
        scheme: &inputs.scheme,
        target: &inputs.target,
        configuration: &inputs.configuration,
        asc_app_id: app.as_deref(),
        team: p.team(),
        source_lineage: lineage,
        preferred_tag: preferred_tag.as_deref(),
        delivery_evidence: &evidence,
        before,
        after: &after,
        inputs: [
            Input::new(&files.xcconfig, &xcconfig),
            Input::new(&files.automation, &automation),
        ],
    };
    d.left()?;
    let approval = plan::authorize(
        host,
        &root,
        "version",
        &action,
        args.apply.approve.as_deref(),
        execute,
    )?;
    if execute {
        let dir = plan::dir(host, &root, "version")?;
        let mut reconciled = None;
        transaction::apply(
            &root,
            &dir,
            [
                (&files.xcconfig, &xcconfig),
                (&files.automation, &automation),
            ],
            d,
            || {
                let next = config::automation(explicit, host)?;
                let selected = config::release_inputs(&next, host)?;
                if next.root != root
                    || next.identity()? != after
                    || next.asc_id() != app
                    || next.team() != p.team()
                    || next.studio.preferred_release_tag_prefix
                        != p.studio.preferred_release_tag_prefix
                    || !selected.version_writable
                    || selected.bundle != inputs.bundle
                    || selected.app_project != inputs.app_project
                    || selected.target != inputs.target
                    || selected.scheme != inputs.scheme
                    || selected.configuration != inputs.configuration
                    || selected.version_file != inputs.version_file
                    || !matches_values(&selected, &requested)
                {
                    return Err(Failed::new(
                        "version_verification_failed",
                        "The written files did not reconcile with the exact selected generated project.",
                    ));
                }
                if let Some(reference) = &preferred_tag {
                    lineage::require_untagged(&root, reference, d)?;
                }
                if release::local_version_evidence(host, &root, app.as_deref(), &after, d)?
                    != evidence
                {
                    return Err(plan::stale());
                }
                reconciled = Some((next, selected));
                Ok(())
            },
        )?;
        report.stage = "applied";
        let (next, selected) =
            reconciled.expect("successful transaction has reconciled declarations");
        report.result.selection(&next, &selected);
        report.result.applied = true;
    } else {
        report.stage = "planned";
        report
            .text
            .push("No project files changed; execute with the exact approval digest.".into());
    }
    for change in &report.result.changes {
        report.text.push(format!(
            "{} {}: {} → {}",
            change.file.display(),
            change.field,
            change.before,
            change.after
        ));
    }
    report
        .text
        .push("No App Store Connect lookup was made; remote build reuse is unknown.".into());
    report.text.push(format!("Approval SHA-256: {approval}"));
    report.result.approval_digest = Some(approval);
    Ok(())
}
