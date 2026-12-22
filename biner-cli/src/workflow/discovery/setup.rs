use super::{DiscoverArgs, Platform, next, optional, validate_text, write_prompt};
use crate::workflow::{safe, transaction};
use clap::ValueEnum;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

#[derive(Clone, Copy, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(super) enum Preset {
    Starter,
    Existing,
    Manual,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Table {
    TechStack,
    Cli,
    Lsp,
    Mcp,
}

impl Table {
    const ALL: [Self; 4] = [Self::TechStack, Self::Cli, Self::Lsp, Self::Mcp];

    fn label(self) -> &'static str {
        match self {
            Self::TechStack => "Tech stack",
            Self::Cli => "CLI",
            Self::Lsp => "LSP",
            Self::Mcp => "MCP",
        }
    }
    fn path(self) -> &'static str {
        match self {
            Self::TechStack => "docs/requirements/TECH_STACK.md",
            Self::Cli => "docs/requirements/CLI.md",
            Self::Lsp => "docs/requirements/LSP.md",
            Self::Mcp => "docs/requirements/MCP.md",
        }
    }
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "tech" | "tech-stack" => Ok(Self::TechStack),
            "cli" => Ok(Self::Cli),
            "lsp" => Ok(Self::Lsp),
            "mcp" => Ok(Self::Mcp),
            _ => Err("Select a table: tech, cli, lsp, or mcp".into()),
        }
    }
}

#[derive(Serialize)]
struct Row {
    table: Table,
    target: &'static str,
    name: String,
    detail: String,
    selected: bool,
    installed: &'static str,
    verified: bool,
    check: String,
    #[serde(skip)]
    executable: Option<String>,
}

fn row(
    table: Table,
    target: &'static str,
    name: &str,
    detail: &str,
    command: Option<&str>,
    check: &str,
) -> Row {
    Row {
        table,
        target,
        name: name.into(),
        detail: detail.into(),
        selected: true,
        installed: "not checked",
        verified: false,
        check: check.into(),
        executable: command.map(str::to_owned),
    }
}

fn web_rows(framework: Option<&str>, manager: Option<&str>, starter: bool) -> Vec<Row> {
    use Table::*;
    let mut rows = vec![row(
        Cli,
        "Web",
        "Node.js",
        "Project scripts",
        Some("node"),
        "Run biner web doctor; confirm supported runtime and lockfile",
    )];
    if let Some(framework) = framework {
        rows.push(row(
            TechStack,
            "Web",
            "Framework",
            framework,
            None,
            "Check package.json and the build script",
        ));
    }
    if let Some(manager) = manager {
        rows.push(row(
            Cli,
            "Web",
            "Package manager",
            manager,
            Some(manager),
            "Run biner web doctor; check the package manager against the lockfile",
        ));
    }
    if starter {
        rows.extend([
            row(
                TechStack,
                "Web",
                "Language",
                "TypeScript",
                None,
                "Check the project typecheck or build script",
            ),
            row(
                TechStack,
                "Web",
                "Styles",
                "Native scoped CSS",
                None,
                "Inspect the selected framework's CSS integration",
            ),
            row(
                TechStack,
                "Web",
                "Delivery adapter",
                "Cloudflare Workers (deployment not configured by this preset)",
                None,
                "Review biner web deploy plan separately; do not deploy",
            ),
            row(
                Lsp,
                "Web",
                "TypeScript language server",
                "JavaScript and TypeScript navigation",
                Some("typescript-language-server"),
                "Open a project file and resolve a definition in OMP",
            ),
            row(
                Lsp,
                "Web",
                "Astro language server",
                "Astro component navigation",
                Some("astro-ls"),
                "Open an Astro file and resolve a definition in OMP",
            ),
        ]);
    }
    rows
}

fn browser_rows() -> [Row; 2] {
    [
        row(
            Table::Cli,
            "Web",
            "Playwright",
            "Browser QA",
            Some("playwright"),
            "Run the scoped browser QA script through Biner",
        ),
        row(
            Table::Cli,
            "Web",
            "Chrome",
            "Chromium browser target",
            None,
            "Check the Playwright project's browser channel and QA startup",
        ),
    ]
}

fn native_rows() -> [Row; 4] {
    [
        row(
            Table::TechStack,
            "iOS",
            "Language",
            "Swift",
            None,
            "Inspect the target's existing source and project settings",
        ),
        row(
            Table::TechStack,
            "iOS",
            "UI",
            "SwiftUI for new work; preserve an existing UIKit or SwiftUI stack",
            None,
            "Inspect the target's existing application entry point",
        ),
        row(
            Table::Cli,
            "iOS",
            "Xcode",
            "Native build and simulator tools",
            Some("xcodebuild"),
            "Use the iOS doctor path for the selected scheme; do not boot a device for setup",
        ),
        row(
            Table::Lsp,
            "iOS",
            "SourceKit-LSP",
            "Swift navigation",
            Some("sourcekit-lsp"),
            "Select a compatible toolchain and resolve a Swift definition in OMP",
        ),
    ]
}

fn default_rows(platform: Platform) -> Vec<Row> {
    let mut rows = Vec::new();
    if matches!(platform, Platform::Web | Platform::Mixed) {
        rows.extend(web_rows(Some("Astro"), Some("pnpm"), true));
        rows.extend(browser_rows());
    }
    if matches!(platform, Platform::Ios | Platform::Mixed) {
        rows.extend(native_rows());
    }
    rows
}

fn format_table(table: Table, target: Platform, rows: &[Row]) -> String {
    let mut text = format!(
        "# {} requirements\n\nTarget: {}\n\nSelected describes a choice, not readiness. Installed is a local lookup; verified requires a successful check with evidence.\n\n",
        table.label(),
        target.label()
    );
    let mut entries = rows.iter().filter(|r| r.table == table).peekable();
    if entries.peek().is_none() {
        text.push_str("No selection for this scope. Add a row only when the work needs it.\n");
        return text;
    }
    text.push_str("| Target | Item | Scope | Selected | Installed | Verified | Check |\n| --- | --- | --- | --- | --- | --- | --- |\n");
    for r in entries {
        let _ = writeln!(
            text,
            "| {} | {} | {} | {} | {} | {} | {} |",
            r.target,
            cell(&r.name),
            cell(&r.detail),
            if r.selected { "yes" } else { "no" },
            r.installed,
            if r.verified { "yes" } else { "not verified" },
            cell(&r.check)
        );
    }
    text
}

fn cell(value: &str) -> String {
    value.replace('|', "\\|").replace(['\r', '\n', '\t'], " ")
}

pub(crate) fn requirements(platform: &str) -> Vec<(String, Vec<u8>, bool)> {
    let Some(platform) = Platform::parse(platform).filter(|p| !matches!(p, Platform::Open)) else {
        return Vec::new();
    };
    let rows = default_rows(platform);
    Table::ALL
        .into_iter()
        .map(|table| {
            (
                table.path().into(),
                format_table(table, platform, &rows).into_bytes(),
                false,
            )
        })
        .collect()
}

fn scoped_path(directory: &str, name: &str) -> String {
    if directory == "." {
        name.into()
    } else {
        format!("{directory}/{name}")
    }
}

fn json_file(root: &Path, path: &str) -> Result<Option<Value>, String> {
    optional(root, path)?
        .map(|raw| serde_json::from_str(&raw).map_err(|e| format!("{path}: {e}")))
        .transpose()
}

fn existing_web(root: &Path, summary: &Value) -> Result<Vec<Row>, String> {
    let directory = summary["directory"].as_str().unwrap_or(".");
    let package_path = scoped_path(directory, "package.json");
    let package = json_file(root, &package_path)?.unwrap_or(Value::Null);
    let declared_framework = ["astro", "next", "@sveltejs/kit", "nuxt", "vite"]
        .into_iter()
        .find(|name| {
            package["dependencies"].get(*name).is_some()
                || package["devDependencies"].get(*name).is_some()
        });
    let framework = summary["framework"].as_str().or(declared_framework);
    let mut locks = BTreeSet::new();
    if summary.is_null() {
        for (lock, manager) in [
            ("pnpm-lock.yaml", "pnpm"),
            ("package-lock.json", "npm"),
            ("npm-shrinkwrap.json", "npm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
        ] {
            if safe(root, lock)?.is_file() {
                locks.insert(manager);
            }
        }
    }
    let manager = summary["package_manager"]
        .as_str()
        .or_else(|| {
            package["packageManager"]
                .as_str()
                .and_then(|s| s.split_once('@').map(|(name, _)| name))
                .filter(|name| matches!(*name, "npm" | "pnpm" | "yarn" | "bun"))
        })
        .or_else(|| (locks.len() == 1).then(|| *locks.first().unwrap()));
    let mut rows = web_rows(framework, manager, false);
    if manager.is_none() && locks.len() > 1 {
        rows.push(row(
            Table::TechStack,
            "Web",
            "Package manager conflict",
            "Multiple lockfiles; select the intended manager in biner.web.json",
            None,
            "Run biner web doctor after resolving the choice",
        ));
    }
    let scripts = if let Some(names) = summary["scripts"].as_array() {
        names.iter().filter_map(Value::as_str).collect::<Vec<_>>()
    } else {
        [
            "dev",
            "start",
            "build",
            "test:unit",
            "test",
            "qa",
            "test:e2e",
            "screenshot",
        ]
        .into_iter()
        .filter(|name| package["scripts"].get(*name).is_some())
        .collect()
    };
    if !scripts.is_empty() {
        rows.push(row(
            Table::TechStack,
            "Web",
            "Declared project scripts",
            &scripts.join(", "),
            None,
            "Review the named scripts before executing them",
        ));
    }
    let commands = summary["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    if !commands.is_empty() {
        rows.push(row(
            Table::TechStack,
            "Web",
            "Configured operations",
            &commands.join(", "),
            None,
            "Review the selected scripts or command overrides before use",
        ));
    }
    if ["@playwright/test", "playwright"].into_iter().any(|name| {
        package["dependencies"].get(name).is_some()
            || package["devDependencies"].get(name).is_some()
    }) {
        rows.extend(browser_rows());
    }
    if let Some(integrations) = summary["integrations"].as_array() {
        for name in integrations
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| {
                matches!(
                    *name,
                    "supabase" | "cloudflare-r2" | "dodo-payments" | "sentry" | "posthog"
                )
            })
        {
            rows.push(row(
                Table::TechStack,
                "Web",
                name,
                "Declared integration; access and readiness are not verified",
                None,
                "Run the relevant approved service check separately",
            ));
        }
    }
    Ok(rows)
}

fn available(root: &Path, web_directory: Option<&str>, executable: &str) -> bool {
    if executable.is_empty()
        || matches!(executable, "." | "..")
        || !executable
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return false;
    }
    // Packages commonly create `.bin` symlinks; only count their workspace-local targets.
    let local = web_directory.is_some_and(|directory| {
        let bin = scoped_path(directory, "node_modules/.bin");
        safe(root, &bin)
            .ok()
            .and_then(|p| p.join(executable).canonicalize().ok())
            .is_some_and(|p| p.starts_with(root) && crate::process::executable(&p))
    });
    local
        || std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| crate::process::executable(&dir.join(executable)))
}

pub(super) fn guided(root: &Path, args: DiscoverArgs) -> Result<Value, String> {
    let state = next(root);
    let platform = args.platform.or_else(|| state["platform"].as_str().and_then(Platform::parse)).filter(|p| !matches!(p, Platform::Open)).ok_or("Guided setup needs --platform web, ios, or mixed; discovery can keep the platform open")?;
    let has_web = matches!(platform, Platform::Web | Platform::Mixed);
    let has_ios = matches!(platform, Platform::Ios | Platform::Mixed);
    let preset = args.preset.unwrap_or_else(|| {
        if (has_web
            && (root.join("biner.web.json").is_file() || root.join("package.json").is_file()))
            || (has_ios && root.join("biner.toml").is_file())
        {
            Preset::Existing
        } else {
            Preset::Starter
        }
    });
    let summary = if has_web
        && matches!(preset, Preset::Existing)
        && safe(root, "biner.web.json")?.exists()
    {
        crate::workflow::web::requirements_summary(root)?
    } else {
        Value::Null
    };
    let directory = summary["directory"].as_str().unwrap_or(".");
    let mut rows = match preset {
        Preset::Starter => default_rows(platform),
        Preset::Existing => {
            let mut rows = Vec::new();
            if has_web {
                rows.extend(existing_web(root, &summary)?);
            }
            if has_ios {
                let [_, _, xcode, lsp] = native_rows();
                rows.extend([
                    row(
                        Table::TechStack,
                        "iOS",
                        "Existing app target",
                        "Preserve the selected app and scheme in biner.toml",
                        None,
                        "Review the native project and the configured target before execution",
                    ),
                    xcode,
                    lsp,
                ]);
            }
            rows
        }
        Preset::Manual if args.select.is_empty() => {
            return Err("The manual preset needs at least one --select TABLE:NAME=DETAIL".into());
        }
        Preset::Manual => Vec::new(),
    };
    if state["surfaces"]
        .as_array()
        .is_some_and(|items| !items.is_empty())
        && !matches!(preset, Preset::Manual)
    {
        rows.push(row(
            Table::Mcp,
            platform.label(),
            "Figma MCP",
            "Editable design handoff for the selected visual scope",
            None,
            "Check MCP access in OMP before opening or editing the target file",
        ));
    }
    let mut selected = BTreeSet::new();
    for choice in args.select {
        let (table, row_spec) = choice
            .split_once(':')
            .ok_or("Expected --select TABLE:NAME=DETAIL")?;
        let table = Table::parse(table)?;
        let (name, detail) = row_spec
            .split_once('=')
            .ok_or("Expected --select TABLE:NAME=DETAIL")?;
        let name = name.trim();
        validate_text("requirement name", name)?;
        validate_text("requirement detail", detail)?;
        if !selected.insert((table.path(), name.to_ascii_lowercase())) {
            return Err(format!("Duplicate selection for {}: {name}", table.label()));
        }
        if let Some(existing) = rows.iter_mut().find(|r| {
            r.table == table
                && r.name.eq_ignore_ascii_case(name)
                && (r.target == platform.label() || !matches!(platform, Platform::Mixed))
        }) {
            existing.detail = detail.into();
            // A manually changed choice needs its own verification, not the previous tool's lookup.
            existing.executable = None;
            existing.check = "Verify the manually selected item for this target".into();
        } else {
            rows.push(row(
                table,
                platform.label(),
                name,
                detail,
                None,
                "Verify the manually selected item for this target",
            ));
        }
    }
    for requirement in &mut rows {
        if let Some(executable) = &requirement.executable {
            requirement.installed = if available(
                root,
                (requirement.target == "Web").then_some(directory),
                executable,
            ) {
                "installed"
            } else {
                "missing from lookup"
            };
        }
    }
    let mut changes = Vec::new();
    let mut tables = Vec::new();
    let mut protected = Vec::new();
    let mut text = String::new();
    for table in Table::ALL {
        let path = table.path();
        let rendered = format_table(table, platform, &rows);
        text.push_str(&rendered);
        text.push('\n');
        let old = optional(root, path)?;
        let status = match &old {
            Some(value) if *value == rendered => "unchanged",
            Some(_) if !args.replace => {
                protected.push(path);
                "protected"
            }
            old => {
                let replace = old.is_some();
                changes.push((path.into(), rendered.into_bytes(), replace));
                if replace { "replace" } else { "create" }
            }
        };
        tables.push(json!({"path":path,"status":status}));
    }
    if !protected.is_empty() {
        let _ = writeln!(
            text,
            "Existing tables will be preserved unless you preview and select --replace: {}",
            protected.join(", ")
        );
    }
    let advice = match platform {
        Platform::Web => "Use biner web doctor for the Web target after project configuration.",
        Platform::Ios => "Use the native iOS doctor path for the selected app and scheme.",
        Platform::Mixed => {
            "Use --platform web or ios when checking or operating on a single target."
        }
        Platform::Open => unreachable!(),
    };
    let _ = writeln!(
        text,
        "{advice} Guided requirements do not change execution configuration, install tools, or check provider access. Do not put secrets in requirements or --select inputs."
    );
    if args.execute && !changes.is_empty() {
        transaction(root, changes)?;
    }
    if let Some(path) = &args.output {
        write_prompt(root, path, &text)?;
    }
    Ok(
        json!({"text":text,"platform":platform.label(),"preset":preset,"requirements":rows,"tables":tables,"applied":args.execute,"output":args.output,"next":advice}),
    )
}
