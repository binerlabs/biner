use crate::{
    config::{self, InitialApp, Service},
    operation::{self, Common, Failed, Outcome, Report},
    plan,
};
use serde::Serialize;
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path},
};

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    #[command(flatten)]
    identity: IdentityArgs,
    /// Adopt a sprint workspace without replacing existing declarations.
    #[arg(long, value_enum, conflicts_with_all = ["slug", "bundle_id", "integration"])]
    platform: Option<crate::workflow::Platform>,
    /// Show missing paths only (default).
    #[arg(long, conflicts_with = "execute")]
    plan: bool,
    /// Create only missing files and directories, never replace an existing manifest.
    #[arg(long)]
    execute: bool,
}

#[derive(clap::Args)]
pub(crate) struct IdentityArgs {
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
}
#[derive(Default, Serialize)]
struct ResultFields {
    planned_identity: Option<InitialApp>,
    missing: Vec<&'static str>,
    created: Vec<&'static str>,
    next_action: &'static str,
}
pub(crate) fn unsafe_path() -> Failed {
    Failed::new(
        "unsafe_path",
        "Use an owned canonical directory, no traversal, links, collisions, or group/world-writable paths.",
    )
}
pub(crate) fn safe_dir(path: &Path) -> Outcome {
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
pub(crate) fn matches_file(path: &Path, expected: &[u8]) -> Outcome<bool> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != expected.len() as u64 {
        return Ok(false);
    }
    let mut buffer = [0u8; 8192];
    for chunk in expected.chunks(buffer.len()) {
        let read = &mut buffer[..chunk.len()];
        file.read_exact(read)?;
        if &*read != chunk {
            return Ok(false);
        }
    }
    Ok(file.read(&mut buffer[..1])? == 0)
}

pub(crate) const PATHS: [&str; 8] = [
    "biner.toml",
    "PROJECT_CONTEXT.yaml",
    "docs",
    "docs/aso",
    "docs/qa",
    "app-store",
    "app-store/metadata",
    "app-store/promotions",
];
pub(crate) fn resolve(
    common: &Common,
    host: &crate::build::BuildHost,
) -> Outcome<std::path::PathBuf> {
    Ok(match common.project.as_deref() {
        Some(path) => {
            if path.components().any(|c| matches!(c, Component::ParentDir))
                || path.as_os_str().is_empty()
            {
                return Err(unsafe_path());
            }
            let absolute = host.cwd.join(path);
            if matches!(
                absolute.extension().and_then(|s| s.to_str()),
                Some("xcodeproj" | "xcworkspace")
            ) {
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
    })
}

pub(crate) fn preflight(root: &Path) -> Outcome<Vec<&'static str>> {
    let mut missing = Vec::new();
    let new = match root.symlink_metadata() {
        Ok(_) => {
            safe_dir(root)?;
            false
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            safe_dir(root.parent().ok_or_else(unsafe_path)?)?;
            true
        }
        Err(e) => return Err(e.into()),
    };
    if new {
        missing.push(".")
    }
    for (index, name) in PATHS.into_iter().enumerate() {
        let path = root.join(name);
        match path.symlink_metadata() {
            Ok(_) => {
                operation::owned_path(root, &path, index >= 2).map_err(|_| unsafe_path())?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => missing.push(name),
            Err(_) => return Err(unsafe_path()),
        }
    }
    Ok(missing)
}

pub(crate) fn declarations(
    root: &Path,
    host: &crate::build::BuildHost,
    args: &IdentityArgs,
) -> Outcome<(InitialApp, Option<String>, String)> {
    let (app, manifest) = config::initial_app(root, host, args)?;
    let context = serde_yaml_ng::to_string(&serde_json::json!({
        "project":app.name,"slug":app.slug,"bundle_id":app.bundle_id,"verification":{}
    }))
    .map_err(|_| unsafe_path())?;
    Ok((app, manifest, context))
}

pub(crate) fn create(path: &Path, contents: Option<&str>) -> Outcome {
    safe_dir(path.parent().ok_or_else(unsafe_path)?)?;
    if let Some(text) = contents {
        write_new(path, text)?;
    } else {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    Ok(())
}

pub(crate) fn run(args: Args) -> u8 {
    if let Some(platform) = args.platform {
        return crate::workflow::init(args.common, platform, args.identity.name, args.execute);
    }
    Report::<ResultFields>::perform("init", &args.common, |r, d| {
        let host = plan::host()?;
        let root = resolve(&args.common, &host)?;
        r.project_path = Some(crate::build::path_text(&root));
        r.result.missing = preflight(&root)?;
        let (app, manifest, context) = declarations(&root, &host, &args.identity)?;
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
                create(
                    &path,
                    match name {
                        "biner.toml" => Some(manifest.as_deref().ok_or_else(unsafe_path)?),
                        "PROJECT_CONTEXT.yaml" => Some(&context),
                        _ => None,
                    },
                )?;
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
