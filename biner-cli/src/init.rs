use crate::{
    config::{self, InitialApp, Service},
    operation::{self, Common, Failed, Outcome, Report},
    plan,
};
use serde::Serialize;
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Component, Path},
};

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    /// Local app name; required for a new app.
    #[arg(long)]
    pub name: Option<String>,
    /// Lowercase ASCII app slug with internal hyphens.
    #[arg(long)]
    pub slug: Option<String>,
    /// Planned bundle identifier, not an Apple registration.
    #[arg(long)]
    pub bundle_id: Option<String>,
    /// Enable an integration without inventing remote identifiers; repeat as needed.
    #[arg(long, value_enum)]
    pub integration: Vec<Service>,
    /// Show missing paths only (default).
    #[arg(long, conflicts_with = "execute")]
    plan: bool,
    /// Create only missing files and directories, never replace an existing manifest.
    #[arg(long)]
    execute: bool,
}
#[derive(Default, Serialize)]
struct ResultFields {
    planned_identity: Option<InitialApp>,
    missing: Vec<&'static str>,
    created: Vec<&'static str>,
    next_action: &'static str,
}
fn unsafe_path() -> Failed {
    Failed::new(
        "unsafe_path",
        "Use an owned canonical directory, no traversal, links, collisions, or group/world-writable paths.",
    )
}
fn safe_dir(path: &Path) -> Outcome {
    let m = path.symlink_metadata()?;
    if !m.is_dir()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o022 != 0
        || path.canonicalize()? != path
    {
        return Err(unsafe_path());
    }
    Ok(())
}
fn write_new(path: &Path, contents: &str) -> Outcome {
    let parent = path.parent().ok_or_else(unsafe_path)?;
    safe_dir(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(contents.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
const PATHS: [&str; 8] = [
    "biner.toml",
    "PROJECT_CONTEXT.yaml",
    "docs",
    "docs/aso",
    "docs/qa",
    "app-store",
    "app-store/metadata",
    "app-store/promotions",
];
pub(crate) fn run(args: Args) -> u8 {
    Report::<ResultFields>::perform("init", &args.common, |r, d| {
        let host = plan::host()?;
        let root = match args.common.project.as_deref() {
            Some(path) => {
                if path.components().any(|c| matches!(c, Component::ParentDir))
                    || path.as_os_str().is_empty()
                {
                    return Err(unsafe_path());
                }
                let absolute = host.cwd.join(path);
                if absolute.is_dir()
                    && matches!(
                        absolute.extension().and_then(|s| s.to_str()),
                        Some("xcodeproj" | "xcworkspace")
                    )
                {
                    safe_dir(&absolute)?;
                    config::build_scope(Some(&absolute), &host.cwd, &host.home)
                        .map_err(|msg| Failed::new("invalid_project", msg))?
                        .0
                } else {
                    absolute
                }
            }
            None => {
                config::build_scope(None, &host.cwd, &host.home)
                    .map_err(|_| {
                        Failed::blocked(
                            "project_required",
                            "Supply --project for a new directory under the studio.",
                        )
                    })?
                    .0
            }
        };
        r.project_path = Some(crate::build::path_text(&root));
        let new = match root.symlink_metadata() {
            Ok(_) => {
                safe_dir(&root)?;
                false
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                safe_dir(root.parent().ok_or_else(unsafe_path)?)?;
                true
            }
            Err(e) => return Err(e.into()),
        };
        if new {
            r.result.missing.push(".")
        }
        for (index, name) in PATHS.into_iter().enumerate() {
            let path = root.join(name);
            match path.symlink_metadata() {
                Ok(_) => {
                    operation::owned_path(&root, &path, index >= 2).map_err(|_| unsafe_path())?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => r.result.missing.push(name),
                Err(_) => return Err(unsafe_path()),
            }
        }
        let (app, manifest) = config::initial_app(&root, &host, &args)?;
        let context=serde_yaml_ng::to_string(&serde_json::json!({"project":app.name,"slug":app.slug,"bundle_id":app.bundle_id,"verification":{}})).map_err(|_|unsafe_path())?;
        r.result.planned_identity = Some(app);
        r.result.next_action =
            "Use OMP for native app code and verify provider bindings separately.";
        if !args.execute {
            r.stage = "PLANNED";
            r.status = "PLANNED";
            r.text
                .push(format!("Missing: {}", r.result.missing.join(", ")));
        } else {
            r.stage = "creating";
            while let Some(&name) = r.result.missing.first() {
                d.left()?;
                let path = if name == "." {
                    root.clone()
                } else {
                    root.join(name)
                };
                safe_dir(path.parent().ok_or_else(unsafe_path)?)?;
                match name {
                    "biner.toml" => write_new(&path, manifest.as_deref().ok_or_else(unsafe_path)?)?,
                    "PROJECT_CONTEXT.yaml" => write_new(&path, &context)?,
                    _ => fs::DirBuilder::new().mode(0o700).create(&path)?,
                }
                r.result.created.push(name);
                r.result.missing.remove(0);
            }
            config::automation(Some(&root), &host)?;
            r.stage = "initialized";
            r.text
                .push(format!("Created {} paths.", r.result.created.len()));
        }
        r.text.push(r.result.next_action.into());
        Ok(())
    })
}
