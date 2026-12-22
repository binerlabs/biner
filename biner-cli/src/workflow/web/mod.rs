use super::{Path, PathBuf, Value, fs, json};
use crate::{
    build::{self, BuildHost},
    build_process,
    operation::{self, Deadline},
    plan, process,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    process::Command,
    time::{Duration, Instant},
};

mod delivery;
mod dev;
mod inputs;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    pub common: super::Common,
    /// Bound the operation (including the dev server lifetime) in seconds.
    #[arg(long, global = true, default_value_t = 900, value_parser = clap::value_parser!(u64).range(1..=3600))]
    timeout: u64,
    #[command(subcommand)]
    operation: Operation,
}

impl Args {
    pub(crate) fn owns_lock(&self) -> bool {
        !matches!(self.operation, Operation::Run | Operation::Dev { .. })
    }
}

#[derive(clap::Subcommand)]
enum Operation {
    /// Check only Web prerequisites, without executing project scripts.
    Doctor,
    /// Build using the configured command or the package build script.
    Build,
    /// Start and supervise a foreground development server.
    Run,
    /// Start, inspect or stop Biner's foreground development server.
    Dev {
        #[command(subcommand)]
        action: dev::Action,
    },
    /// Run the project's unit tests.
    Test,
    /// Run unit tests (if declared) and browser QA; record release evidence.
    Qa,
    /// Capture a local page in a browser and validate the resulting PNG.
    Screenshot {
        /// Loopback HTTP URL; defaults to the development readiness URL.
        #[arg(long)]
        url: Option<String>,
        /// New root-relative PNG path.
        #[arg(long)]
        output: String,
    },
    /// Locate the last local tool log; print its tail only on explicit request.
    Logs {
        /// Operation log to read.
        #[arg(long, value_enum, default_value_t = Step::Dev)]
        operation: Step,
        /// Number of lines to display in plain text (never included in JSON).
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=2000))]
        tail: Option<u64>,
    },
    /// Plan, authorize or verify static Cloudflare Workers delivery.
    Deploy(delivery::Args),
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Step {
    Dev,
    Build,
    Test,
    Qa,
    Screenshot,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Build => "build",
            Self::Test => "test",
            Self::Qa => "qa",
            Self::Screenshot => "screenshot",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    schema: u8,
    #[serde(default)]
    directory: Option<String>,
    #[serde(default)]
    framework: Option<String>,
    #[serde(default)]
    package_manager: Option<Manager>,
    #[serde(default)]
    integrations: Vec<Integration>,
    #[serde(default)]
    commands: BTreeMap<Script, CommandSpec>,
    #[serde(default)]
    dev: DevConfig,
    #[serde(default)]
    deployment: Option<delivery::Config>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Manager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl Manager {
    const LOCKFILES: [(&str, Self); 6] = [
        ("package-lock.json", Self::Npm),
        ("npm-shrinkwrap.json", Self::Npm),
        ("pnpm-lock.yaml", Self::Pnpm),
        ("yarn.lock", Self::Yarn),
        ("bun.lock", Self::Bun),
        ("bun.lockb", Self::Bun),
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Script {
    Dev,
    Build,
    Test,
    Qa,
    Screenshot,
}

impl Script {
    fn scripts(self) -> &'static [&'static str] {
        match self {
            Self::Dev => &["dev", "start"],
            Self::Build => &["build"],
            Self::Test => &["test:unit", "test"],
            Self::Qa => &["qa", "test:e2e", "e2e"],
            Self::Screenshot => &["screenshot"],
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Build => "build",
            Self::Test => "test",
            Self::Qa => "qa",
            Self::Screenshot => "screenshot",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandSpec {
    executable: String,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
enum Integration {
    Supabase,
    CloudflareR2,
    DodoPayments,
    Sentry,
    Posthog,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DevConfig {
    ready_url: Option<String>,
}

struct Project<'a> {
    root: &'a Path,
    directory: PathBuf,
    config: Config,
    manager: Manager,
    lockfiles: Vec<&'static str>,
    scripts: BTreeSet<String>,
    ready: dev::Address,
    host: BuildHost,
    deadline: Deadline,
}

pub(crate) fn preset() -> Vec<(String, Vec<u8>, bool)> {
    vec![(
        "biner.web.json".into(),
        br#"{
  "schema": 1,
  "framework": "astro",
  "package_manager": "pnpm",
  "dev": { "ready_url": "http://127.0.0.1:4321/" },
  "integrations": []
}
"#
        .to_vec(),
        false,
    )]
}

pub(crate) fn requirements_summary(root: &Path) -> Result<Value, String> {
    let project = Project::load(root, Deadline(Instant::now() + Duration::from_secs(5)))?;
    let operations = [
        Script::Dev,
        Script::Build,
        Script::Test,
        Script::Qa,
        Script::Screenshot,
    ];
    let scripts: BTreeSet<_> = operations
        .iter()
        .filter_map(|&op| project.script(op))
        .collect();
    let commands: Vec<_> = operations
        .iter()
        .copied()
        .filter(|op| project.config.commands.contains_key(op) || project.script(*op).is_some())
        .map(Script::name)
        .collect();
    Ok(
        json!({"directory":project.config.directory.as_deref().unwrap_or("."),
        "framework":project.config.framework,"package_manager":project.manager.name(),"lockfiles":project.lockfiles,
        "integrations":project.config.integrations,"commands":commands,"scripts":scripts}),
    )
}

pub(crate) fn run(root: &Path, args: Args) -> Result<Value, String> {
    let deadline = Deadline(Instant::now() + Duration::from_secs(args.timeout));
    // Logs and stop remain available during a broken package/config edit.
    match args.operation {
        Operation::Logs { operation, tail } => {
            return logs(root, operation, if args.common.json { None } else { tail });
        }
        Operation::Dev {
            action: dev::Action::Status,
        } => return dev::status(root),
        Operation::Dev {
            action: dev::Action::Stop,
        } => return dev::stop(root, deadline),
        _ => {}
    }
    let project = Project::load(root, deadline)?;
    match args.operation {
        Operation::Doctor => project.doctor(),
        Operation::Build => project.build(),
        Operation::Run
        | Operation::Dev {
            action: dev::Action::Start,
        } => dev::start(&project, args.common.json),
        Operation::Test => project.check(Step::Test, project.required(Script::Test, None)?),
        Operation::Qa => project.qa(),
        Operation::Screenshot { url, output } => project.screenshot(url, &output),
        Operation::Deploy(args) => delivery::run(&project, args),
        _ => unreachable!(),
    }
}

impl<'a> Project<'a> {
    fn load(root: &'a Path, deadline: Deadline) -> Result<Self, String> {
        let source = super::read(root, "biner.web.json")?;
        let metadata = crate::deploy::parse_package_json(source.as_bytes())
            .map_err(|_| "Invalid or duplicate JSON fields in biner.web.json.")?;
        let mut config: Config = serde_json::from_value(metadata).map_err(
            |_| "Invalid biner.web.json. Check the schema, field types and supported values.",
        )?;
        if config.schema != 1 {
            return Err("Unsupported biner.web.json schema; expected 1.".into());
        }
        if config
            .framework
            .as_deref()
            .is_some_and(|s| !super::valid_id(s))
            || config.integrations.iter().collect::<BTreeSet<_>>().len()
                != config.integrations.len()
            || config.commands.values().any(|c| {
                c.executable.is_empty()
                    || c.executable.chars().any(char::is_control)
                    || c.args.len() > 128
                    || c.args.iter().any(|a| a.len() > 8192 || a.contains('\0'))
            })
        {
            return Err(
                "Check Web framework, integration names and executable/argument declarations."
                    .into(),
            );
        }
        let directory = match config.directory.as_deref() {
            None | Some(".") => root.to_owned(),
            Some(dir) => super::safe(root, dir)?,
        };
        if !directory.is_dir() {
            return Err("The configured Web directory does not exist.".into());
        }
        let package = super::safe(&directory, "package.json")?;
        let package = if package.try_exists().map_err(io_error)? {
            let contents = super::read(&directory, "package.json")?;
            crate::deploy::parse_package_json(contents.as_bytes()).map_err(failure)?
        } else {
            json!({})
        };
        if !package.is_object()
            || package.get("scripts").is_some_and(|s| {
                s.as_object().is_none_or(|m| {
                    m.values()
                        .any(|s| s.as_str().is_none_or(|v| v.trim().is_empty()))
                })
            })
        {
            return Err("package.json must be an object with nonempty string scripts.".into());
        }
        let scripts = package["scripts"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, _)| k.clone())
            .collect();
        if config.framework.is_none() {
            config.framework = ["astro", "next"]
                .into_iter()
                .find(|name| {
                    package["dependencies"].get(*name).is_some()
                        || package["devDependencies"].get(*name).is_some()
                })
                .map(str::to_owned);
        }
        let mut lockfiles = Vec::new();
        let mut detected = None;
        let mut ambiguous = false;
        for (lockfile, manager) in Manager::LOCKFILES {
            let path = super::safe(&directory, lockfile)?;
            if path.try_exists().map_err(io_error)? {
                if !path.is_file() {
                    return Err(format!("Expected a regular lockfile: {lockfile}."));
                }
                lockfiles.push(lockfile);
                ambiguous |= detected.is_some_and(|prior| prior != manager);
                detected = Some(manager);
            }
        }
        if ambiguous {
            return Err("Conflicting package-manager lockfiles. Keep only the lockfiles for the manager this Web project actually uses.".into());
        }
        let declared = if let Some(declaration) = package.get("packageManager") {
            let (manager, _) = declaration
                .as_str()
                .and_then(|v| v.split_once('@'))
                .filter(|(_, v)| !v.is_empty())
                .ok_or("Use a supported package.json packageManager declaration with a version.")?;
            Some(
                [Manager::Npm, Manager::Pnpm, Manager::Yarn, Manager::Bun]
                    .into_iter()
                    .find(|m| m.name() == manager)
                    .ok_or("Unsupported package.json packageManager.")?,
            )
        } else {
            None
        };
        let manager = config
            .package_manager
            .or(declared)
            .or(detected)
            .unwrap_or(Manager::Npm);
        if declared.is_some_and(|v| v != manager) || detected.is_some_and(|v| v != manager) {
            return Err(
                "biner.web.json, package.json and lockfiles disagree about the package manager."
                    .into(),
            );
        }
        let default_url = if config.framework.as_deref() == Some("astro") {
            "http://127.0.0.1:4321/"
        } else {
            "http://127.0.0.1:3000/"
        };
        let ready = dev::Address::parse(config.dev.ready_url.as_deref().unwrap_or(default_url))?;
        let host = plan::host().map_err(failure)?;
        Ok(Self {
            root,
            directory,
            config,
            manager,
            lockfiles,
            scripts,
            ready,
            host,
            deadline,
        })
    }

    fn doctor(&self) -> Result<Value, String> {
        let mut tools = process::Tools::new(Some(self.root));
        let needs_manager = (self.config.commands.is_empty() && self.config.framework.is_some())
            || [
                Script::Dev,
                Script::Build,
                Script::Test,
                Script::Qa,
                Script::Screenshot,
            ]
            .into_iter()
            .any(|script| {
                !self.config.commands.contains_key(&script) && self.script(script).is_some()
            });
        let version = |result: Result<process::Output, process::Error>| {
            result.ok().filter(|o| o.status.success()).and_then(|o| {
                let raw = std::str::from_utf8(&o.stdout).ok()?.trim();
                (raw.len() <= 80
                    && !raw.is_empty()
                    && raw
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b)))
                .then(|| raw.to_owned())
            })
        };
        let mut probe = |name| {
            let path = tools.resolve(name)?.to_owned();
            let checked = version(tools.get(name, &["--version"], process::Probe::Service));
            Some(json!({"path": path, "version":checked, "verified":checked.is_some()}))
        };
        let node = probe("node");
        let manager = probe(self.manager.name());
        let mut capabilities = BTreeMap::new();
        for script in [
            Script::Dev,
            Script::Build,
            Script::Test,
            Script::Qa,
            Script::Screenshot,
        ] {
            let result = self.resolve(script, None);
            let configured =
                self.config.commands.contains_key(&script) || self.script(script).is_some();
            capabilities.insert(script.name(), match result {
                Ok(Some(cmd)) if script != Script::Screenshot || configured => json!({"configured":configured,"executable":cmd.get_program().to_string_lossy(),"status":"available"}),
                Ok(Some(_)) => json!({"configured":false,"status":"requires_playwright_and_chrome"}),
                Ok(None) => json!({"configured":false,"status":"not_declared"}),
                Err(message) => json!({"configured":configured,"status":"unavailable","reason":message}),
            });
        }
        let chrome = tools
            .resolve("google-chrome")
            .map(Path::to_owned)
            .or_else(|| {
                [
                    Path::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
                        .to_owned(),
                    self.host
                        .home
                        .join("Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                ]
                .into_iter()
                .find(|p| process::executable(p))
            });
        let packages: BTreeMap<_, _> = [
            "astro",
            "next",
            "typescript",
            "@playwright/test",
            "playwright",
        ]
        .into_iter()
        .map(|p| {
            (
                p,
                self.directory
                    .join("node_modules")
                    .join(p)
                    .join("package.json")
                    .is_file(),
            )
        })
        .collect();
        let missing = (needs_manager
            && (node.as_ref().is_none_or(|v| v["verified"] != true)
                || manager.as_ref().is_none_or(|v| v["verified"] != true)))
            || capabilities
                .values()
                .any(|c| c["configured"] == true && c["status"] == "unavailable");
        let integrations: Vec<_> = self
            .config
            .integrations
            .iter()
            .map(|name| json!({"name":name,"status":"declared","verified":false}))
            .collect();
        Ok(
            json!({"operation":"doctor","platform":"Web","directory":self.directory,"framework":self.config.framework,
            "package_manager":self.manager.name(),"lockfiles":self.lockfiles,"node":node,"manager":manager,
            "commands":capabilities,"installed_packages":packages,"chrome":chrome,"integrations":integrations,
            "deployment_declared":self.config.deployment.is_some(),"failed":missing,
            "text":format!("Web prerequisites: {}. Package manager: {}. No integrations verified.", if missing { "missing" } else { "checked" }, self.manager.name())}),
        )
    }

    fn script(&self, script: Script) -> Option<&'static str> {
        script
            .scripts()
            .iter()
            .copied()
            .find(|name| self.scripts.contains(*name))
    }

    fn required(&self, script: Script, capture: Option<(&str, &Path)>) -> Result<Command, String> {
        self.resolve(script, capture)?.ok_or_else(|| {
            format!(
                "No Web {} command. Declare it in biner.web.json or add a package script ({}).",
                script.name(),
                script.scripts().join(", ")
            )
        })
    }

    fn resolve(
        &self,
        script: Script,
        capture: Option<(&str, &Path)>,
    ) -> Result<Option<Command>, String> {
        let executable = |raw: &str| -> Result<PathBuf, String> {
            let path = Path::new(raw);
            let found = if let Some(rel) = raw.strip_prefix("./") {
                Some(super::safe(&self.directory, rel)?)
            } else if path.is_absolute() {
                path.canonicalize()
                    .ok()
                    .filter(|p| !p.starts_with(self.root))
            } else if super::valid_id(raw)
                || (!raw.starts_with('.')
                    && raw
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)))
            {
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                    .filter(|p| p.is_absolute())
                    .find_map(|dir| {
                        dir.join(path)
                            .canonicalize()
                            .ok()
                            .filter(|p| !p.starts_with(self.root) && process::executable(p))
                    })
            } else {
                None
            };
            found.filter(|p| process::executable(p)).ok_or_else(|| {
                format!(
                    "Executable unavailable for Web {}. Check the reviewed configuration and PATH.",
                    script.name()
                )
            })
        };
        let mut command = if let Some(spec) = self.config.commands.get(&script) {
            let mut cmd = Command::new(executable(&spec.executable)?);
            if let Some((url, path)) = capture {
                if !spec.args.iter().any(|a| a == "{output}")
                    || !spec.args.iter().any(|a| a == "{url}")
                {
                    return Err("A custom screenshot command must contain standalone {url} and {output} arguments.".into());
                }
                cmd.args(spec.args.iter().map(|a| match a.as_str() {
                    "{url}" => OsStr::new(url),
                    "{output}" => path.as_os_str(),
                    _ => OsStr::new(a),
                }));
            } else {
                cmd.args(&spec.args);
            }
            cmd
        } else if let Some(name) = self.script(script) {
            let mut cmd = Command::new(executable(self.manager.name())?);
            cmd.args(["run", name]);
            if let Some((url, path)) = capture {
                if self.manager == Manager::Npm {
                    cmd.arg("--");
                }
                cmd.arg(url).arg(path);
            }
            cmd
        } else if script == Script::Screenshot {
            let installed = self.local_playwright();
            let node = match installed {
                Some(path) => (executable("node")?, path),
                None => return Ok(None),
            };
            let mut cmd = Command::new(node.0);
            cmd.arg(node.1).args(["screenshot", "--channel", "chrome"]);
            if let Some((url, path)) = capture {
                cmd.arg(url).arg(path);
            }
            cmd
        } else {
            return Ok(None);
        };
        command
            .current_dir(&self.directory)
            .env_clear()
            .env(
                "PATH",
                std::env::join_paths(
                    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).filter(
                        |p| {
                            p.is_absolute()
                                && !p.canonicalize().is_ok_and(|p| p.starts_with(self.root))
                        },
                    ),
                )
                .map_err(|_| "Invalid Web tool PATH.")?,
            )
            .env("CI", "1")
            .env("NO_COLOR", "1")
            .env("ASTRO_TELEMETRY_DISABLED", "1")
            .env("NEXT_TELEMETRY_DISABLED", "1")
            .env("DO_NOT_TRACK", "1");
        Ok(Some(command))
    }

    fn local_playwright(&self) -> Option<PathBuf> {
        [
            "node_modules/playwright/cli.js",
            "node_modules/@playwright/test/cli.js",
        ]
        .into_iter()
        .find_map(|rel| {
            self.directory
                .join(rel)
                .canonicalize()
                .ok()
                .filter(|p| p.starts_with(self.root) && p.is_file())
        })
    }

    fn cache(&self) -> Result<PathBuf, String> {
        cache(&self.host, self.root, true)?
            .ok_or_else(|| "Web artifact directory unavailable.".into())
    }

    fn artifacts(&self, create: bool) -> Result<Option<PathBuf>, String> {
        cache(&self.host, self.root, create)
    }

    fn child_environment(&self, command: &mut Command) -> Result<tempfile::TempDir, String> {
        let home = tempfile::tempdir_in(self.cache()?).map_err(io_error)?;
        command.env("HOME", home.path()).env("TMPDIR", home.path());
        Ok(home)
    }

    fn check(&self, step: Step, mut command: Command) -> Result<Value, String> {
        let _home = self.child_environment(&mut command)?;
        let artifact = self.cache()?;
        let log_path = artifact.join(format!("{}.log", step.name()));
        let log = tempfile::NamedTempFile::new_in(&artifact).map_err(io_error)?;
        let mut truncated = false;
        let result = build_process::observe(
            command,
            self.deadline.left().map_err(failure)?,
            log.as_file(),
            &mut truncated,
            |_, _| (),
        );
        log.persist(&log_path).map_err(|e| io_error(e.error))?;
        let success = result.failure.is_none() && result.status.is_some_and(|s| s.success());
        Ok(
            json!({"operation":step.name(),"platform":"Web","failed":!success,"exit_code":result.status.and_then(|s| s.code()),
            "failure":result.failure.map(|code| code.label()),"log":log_path,"log_truncated":truncated,
            "text":format!("Web {} {}. Log: {}", step.name(), if success { "passed" } else { "failed" }, log_path.display())}),
        )
    }

    fn build(&self) -> Result<Value, String> {
        let command = self.required(Script::Build, None)?;
        let Some(deployment) = &self.config.deployment else {
            return self.check(Step::Build, command);
        };
        let before = inputs::fingerprint(self, deployment)?;
        let path = self.cache()?.join("build.json");
        let mut receipt = inputs::BuildReceipt::new(before);
        operation::save_receipt(&path, &receipt).map_err(io_error)?;
        let mut outcome = self.check(Step::Build, command)?;
        if outcome["failed"] == false {
            if inputs::fingerprint(self, deployment)? != receipt.source {
                return Err("Web source changed during build. Review changes and rebuild.".into());
            }
            receipt.output = Some(delivery::output(self, deployment)?);
            operation::save_receipt(&path, &receipt).map_err(io_error)?;
            outcome["build"] = json!(receipt);
        }
        Ok(outcome)
    }

    fn qa(&self) -> Result<Value, String> {
        let dir = self.cache()?;
        let path = dir.join("qa.json");
        let mut receipt = inputs::QaReceipt::new(self);
        // Invalidate old success before prerequisite checks or launching children.
        operation::save_receipt(&path, &receipt).map_err(io_error)?;
        let build = self
            .config
            .deployment
            .as_ref()
            .map(|cfg| inputs::fresh_build(self, cfg))
            .transpose()?;
        let browser = self.required(Script::Qa, None)?;
        let unit = self
            .resolve(Script::Test, None)?
            .map(|cmd| self.check(Step::Test, cmd))
            .transpose()?;
        let result = if unit.as_ref().is_some_and(|v| v["failed"] == true) {
            json!({"operation":"qa","platform":"Web","failed":true,"failed_check":"unit_tests","unit_tests":unit,"text":"Web QA stopped after unit tests failed. Fix and rerun QA."})
        } else {
            let mut report = self.check(Step::Qa, browser)?;
            report["unit_tests"] = json!(unit);
            report
        };
        if result["failed"] == false {
            if let (Some(cfg), Some(before)) = (&self.config.deployment, build) {
                let after = inputs::fresh_build(self, cfg)?;
                if before != after {
                    return Err("Web inputs changed during QA. Build and rerun QA.".into());
                }
                receipt.build = Some(after);
            }
            receipt.passed = true;
            operation::save_receipt(&path, &receipt).map_err(io_error)?;
        }
        let mut result = result;
        result["evidence"] = json!(path);
        result["build"] = json!(receipt.build);
        Ok(result)
    }

    fn screenshot(&self, url: Option<String>, output: &str) -> Result<Value, String> {
        let destination = super::safe(self.root, output)?;
        if destination.extension() != Some(OsStr::new("png"))
            || destination.try_exists().map_err(io_error)?
        {
            return Err("Choose a new root-relative output path ending in .png.".into());
        }
        let addr = url.as_deref().map(dev::Address::parse).transpose()?;
        let url = addr.as_ref().unwrap_or(&self.ready).url.as_str();
        let temp = tempfile::tempdir_in(self.cache()?).map_err(io_error)?;
        let png = temp.path().join("capture.png");
        let command = self.required(Script::Screenshot, Some((url, &png)))?;
        let mut result = self.check(Step::Screenshot, command)?;
        if result["failed"] == false {
            operation::owned_path(temp.path(), &png, false)
                .map_err(|_| "Screenshot command did not produce an owned regular PNG.")?;
            let file = fs::File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&png)
                .map_err(io_error)?;
            let mut bytes = Vec::new();
            file.take(32 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(io_error)?;
            if bytes.len() > 32 * 1024 * 1024 {
                return Err("Screenshot exceeds the 32 MiB limit.".into());
            }
            let mut reader =
                image::ImageReader::with_format(io::Cursor::new(&bytes), image::ImageFormat::Png);
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(8192);
            limits.max_image_height = Some(8192);
            limits.max_alloc = Some(80 * 1024 * 1024);
            reader.limits(limits);
            let image = reader
                .decode()
                .map_err(|_| "Screenshot command produced an invalid or oversized PNG.")?;
            super::save(self.root, output, &bytes, false)?;
            result["artifact"] = json!(output);
            result["width"] = json!(image.width());
            result["height"] = json!(image.height());
            result["text"] = json!(format!(
                "Captured {} × {} PNG at {output}.",
                image.width(),
                image.height()
            ));
        }
        Ok(result)
    }
}

fn cache(host: &BuildHost, root: &Path, create: bool) -> Result<Option<PathBuf>, String> {
    let Some(base) = (if create {
        build::private_cache(&host.home, root).map(Some)
    } else {
        build::existing_cache(&host.home, root)
    })
    .map_err(io_error)?
    else {
        return Ok(None);
    };
    let section = base.join("web-v1");
    let dir = section.join(plan::hash(root.as_os_str().as_encoded_bytes()));
    for dir in [&section, &dir] {
        if create {
            build::directory(dir, 0o077).map_err(io_error)?;
        } else {
            match build::checked_directory(dir, 0o077) {
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(io_error(e)),
            }
        }
    }
    Ok(Some(dir))
}

fn private_read(path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    build::private_file(&file)?;
    Ok(file)
}

fn logs(root: &Path, step: Step, tail: Option<u64>) -> Result<Value, String> {
    let host = plan::host().map_err(failure)?;
    let path = cache(&host, root, false)?.map(|dir| dir.join(format!("{}.log", step.name())));
    if let Some(path) = path {
        let mut file = match private_read(&path) {
            Ok(f) => Some(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(io_error(e)),
        };
        if let Some(file) = file.as_mut() {
            let mut text = format!("Web {} log: {}", step.name(), path.display());
            if let Some(lines) = tail {
                const LIMIT: u64 = 128 * 1024;
                let len = file.metadata().map_err(io_error)?.len();
                file.seek(SeekFrom::Start(len.saturating_sub(LIMIT)))
                    .map_err(io_error)?;
                let mut bytes = Vec::new();
                file.take(LIMIT).read_to_end(&mut bytes).map_err(io_error)?;
                let contents = String::from_utf8_lossy(&bytes);
                let start = contents
                    .trim_end_matches('\n')
                    .match_indices('\n')
                    .rev()
                    .nth(lines as usize - 1)
                    .map_or(0, |(i, _)| i + 1);
                text.push('\n');
                for line in contents[start..].lines() {
                    text.push_str(&crate::report::visible(line));
                    text.push('\n');
                }
            }
            return Ok(json!({"operation":"logs","platform":"Web","log":path,"text":text}));
        }
    }
    Ok(
        json!({"operation":"logs","platform":"Web","log":null,"text":format!("No Web {} log yet.",step.name())}),
    )
}

fn io_error(_: io::Error) -> String {
    "Could not access Web project artifacts. Check file ownership, permissions and available space."
        .into()
}

fn failure(e: operation::Failed) -> String {
    format!("{}: {}", e.code, e.message)
}
