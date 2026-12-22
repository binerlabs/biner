use super::{Path, Project, delivery, failure, fs, io_error, operation, plan};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, os::unix::fs::MetadataExt};

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BuildReceipt {
    schema: u8,
    pub source: String,
    pub output: Option<String>,
}

impl BuildReceipt {
    pub(super) fn new(source: String) -> Self {
        Self {
            schema: 1,
            source,
            output: None,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct QaReceipt {
    schema: u8,
    pub passed: bool,
    pub build: Option<BuildReceipt>,
    sprint: Option<String>,
    checked_at: u64,
}

impl QaReceipt {
    pub(super) fn new(project: &Project<'_>) -> Self {
        Self {
            schema: 1,
            passed: false,
            build: None,
            sprint: sprint(project),
            checked_at: operation::now(),
        }
    }
}

fn sprint(project: &Project<'_>) -> Option<String> {
    super::super::next(project.root)["sprint_id"]
        .as_str()
        .map(str::to_owned)
}

pub(super) fn fingerprint(project: &Project<'_>, cfg: &delivery::Config) -> Result<String, String> {
    let output = cfg.output_path(project)?;
    let mut sha = Sha256::new();
    let digest =
        |file: &Path| crate::archive_fs::digest_file(file, project.deadline).map_err(failure);
    for special in ["biner.web.json", "biner.workflow.json", "biner.toml"] {
        let path = super::super::safe(project.root, special)?;
        if path.try_exists().map_err(io_error)? {
            sha.update(special.as_bytes());
            sha.update([0]);
            sha.update(digest(&path)?);
        }
    }
    let mut files = BTreeMap::new();
    let mut pending = vec![(project.directory.clone(), 0)];
    let mut total = 0u64;
    let mut count = 0usize;
    while let Some((dir, depth)) = pending.pop() {
        project.deadline.left().map_err(failure)?;
        if depth > 40 {
            return Err("Web input tree is too deep.".into());
        }
        for entry in fs::read_dir(&dir).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            count += 1;
            if count > 100_000 {
                return Err("Web input tree exceeds 100,000 entries.".into());
            }
            let name = entry.file_name();
            let name = name
                .to_str()
                .filter(|n| !n.chars().any(char::is_control))
                .ok_or("Expected UTF-8 Web input names without control characters.")?;
            let path = entry.path();
            let rel = path
                .strip_prefix(&project.directory)
                .map_err(|_| "Invalid Web source path.")?;
            if path == output || excluded(rel, name) {
                continue;
            }
            let meta = entry.metadata().map_err(io_error)?;
            if meta.is_dir() {
                if meta.mode() & 0o022 != 0 || meta.uid() != unsafe { libc::geteuid() } {
                    return Err(format!("Unsafe Web input directory: {}.", rel.display()));
                }
                pending.push((path, depth + 1));
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
                if total > 2 * 1024 * 1024 * 1024 || meta.len() > 512 * 1024 * 1024 {
                    return Err("Web inputs exceed the delivery fingerprint size limit.".into());
                }
                files.insert(rel.to_owned(), (path, meta.mode() & 0o777));
            } else {
                return Err(format!(
                    "Unsupported linked or non-regular Web input: {}.",
                    rel.display()
                ));
            }
        }
    }
    for (rel, (path, mode)) in files {
        sha.update(rel.as_os_str().as_encoded_bytes());
        sha.update([0]);
        sha.update(mode.to_be_bytes());
        sha.update(digest(&path)?);
    }
    Ok(crate::archive_fs::hex(&sha.finalize()))
}

fn excluded(relative: &Path, name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".DS_Store"
            | "node_modules"
            | ".astro"
            | ".next"
            | ".wrangler"
            | ".cache"
            | "coverage"
            | "playwright-report"
            | "test-results"
            | "biner.web.json"
            | "biner.workflow.json"
            | "biner.toml"
    ) || name.starts_with(".biner-")
        || [
            "docs/sprints",
            "docs/design/evidence",
            "docs/design/REVIEW.json",
        ]
        .iter()
        .any(|p| relative == Path::new(p))
}

pub(super) fn fresh_build(
    project: &Project<'_>,
    cfg: &delivery::Config,
) -> Result<BuildReceipt, String> {
    let file = project
        .artifacts(false)?
        .ok_or("No Web build evidence. Run biner web build.")?
        .join("build.json");
    let receipt: BuildReceipt = operation::read_receipt(&file)
        .map_err(|_| "No valid Web build evidence. Run biner web build.")?;
    if receipt.schema != 1
        || receipt.output.is_none()
        || fingerprint(project, cfg)? != receipt.source
        || receipt.output.as_deref() != Some(delivery::output(project, cfg)?.as_str())
    {
        return Err("Web build evidence is stale or failed. Rebuild, then rerun Web QA.".into());
    }
    Ok(receipt)
}

pub(super) fn fresh_qa(
    project: &Project<'_>,
    cfg: &delivery::Config,
) -> Result<BuildReceipt, String> {
    let file = project
        .artifacts(false)?
        .ok_or("No Web QA evidence. Run biner web build and biner web qa.")?
        .join("qa.json");
    let receipt: QaReceipt = operation::read_receipt(&file)
        .map_err(|_| "No valid Web QA evidence. Run biner web qa.")?;
    if receipt.schema != 1 || !receipt.passed {
        return Err("Web QA did not pass. Fix the failing check and rerun biner web qa.".into());
    }
    let build = fresh_build(project, cfg)?;
    if receipt.sprint != sprint(project) || receipt.build.as_ref() != Some(&build) {
        return Err(
            "Web QA evidence is stale for this sprint or build. Rerun biner web qa.".into(),
        );
    }
    Ok(build)
}

pub(super) fn target_key(parts: &[&str]) -> String {
    plan::hash(parts.join("\0").as_bytes())
}
