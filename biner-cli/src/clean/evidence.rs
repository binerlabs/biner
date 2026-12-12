use super::*;
use crate::release::{self, IndexedUpload, key};
use std::path::Component;

pub(super) const ARCHIVE_RECEIPT: &CStr = c"archive-receipt.json";

pub(super) fn archive_receipt(
    attempt: &File,
    device: u64,
) -> io::Result<(Stamp, archive::Receipt, Vec<u8>)> {
    debug_assert_eq!(ARCHIVE_RECEIPT.to_bytes(), archive::RECEIPT.as_bytes());
    let (stamp, contents) = access::private_read(attempt, ARCHIVE_RECEIPT, device)?;
    let receipt: archive::Receipt = serde_json::from_slice(&contents).map_err(io::Error::other)?;
    let b = &receipt.binding;
    let literal = |s: &str| !s.is_empty() && s.trim() == s && !s.chars().any(char::is_control);
    let canonical_syntax = |p: &Path| {
        p.is_absolute()
            && p.components().collect::<PathBuf>().as_os_str() == p.as_os_str()
            && !p.components().any(|c| matches!(c, Component::ParentDir))
    };
    if receipt.schema_version != 1
        || !canonical_syntax(&b.project)
        || !canonical_syntax(&b.xcode_bundle)
        || !b.xcode_bundle.starts_with(&b.project)
        || b.project == b.xcode_bundle
        || !matches!(
            b.xcode_bundle.extension().and_then(OsStr::to_str),
            Some("xcodeproj" | "xcworkspace")
        )
        || !literal(&b.target)
        || !literal(&b.scheme)
        || b.configuration != "Release"
        || b.team.len() != 10
        || !b
            .team
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        || b.asc_app_id
            .as_deref()
            .is_some_and(|id| id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()))
        || !receipt.identity.bundle_id.contains('.')
        || !receipt
            .identity
            .bundle_id
            .split('.')
            .all(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        || !archive::valid_number(&receipt.identity.version)
        || config::version(&receipt.identity.version).is_none()
        || !archive::valid_number(&receipt.identity.build_number)
        || config::version(&receipt.identity.build_number).is_none()
        || !hex(receipt.archive_sha256.as_bytes(), 64)
        || receipt.ipa.as_ref().is_some_and(|ipa| {
            let mut parts = ipa.relative_path.iter();
            !matches!((parts.next(), parts.next(), parts.next(), parts.next()),
                (Some(export), Some(output), Some(file), None)
                    if export.to_str().is_some_and(|n| generated_name(n, "export-", 6))
                        && output == "output"
                        && Path::new(file).extension() == Some(OsStr::new("ipa")))
                || !hex(ipa.sha256.as_bytes(), 64)
        })
    {
        return Err(unsafe_cache());
    }
    Ok((stamp, receipt, contents))
}

#[derive(Default)]
pub(super) struct ReleaseIndex {
    journals: BTreeMap<String, Option<archive::Receipt>>,
    inferred: BTreeMap<String, Vec<archive::Receipt>>,
    locks: BTreeMap<String, Option<PathBuf>>,
}

impl ReleaseIndex {
    pub(super) fn add(&mut self, receipt: archive::Receipt) {
        let lock = key(&[
            &receipt.binding.team,
            &receipt.identity.bundle_id,
            &receipt.identity.version,
        ]);
        self.locks
            .entry(lock)
            .and_modify(|old| {
                if old.as_ref() != Some(&receipt.binding.project) {
                    *old = None;
                }
            })
            .or_insert_with(|| Some(receipt.binding.project.clone()));
        let Some(ipa) = &receipt.ipa else {
            return;
        };
        if receipt.binding.asc_disabled {
            return;
        }
        let Some(app) = &receipt.binding.asc_app_id else {
            self.inferred
                .entry(ipa.sha256.clone())
                .or_default()
                .push(receipt);
            return;
        };
        let journal = key(&[
            app,
            &receipt.identity.version,
            &receipt.identity.build_number,
            &receipt.archive_sha256,
            &ipa.sha256,
        ]);
        match self.journals.entry(journal) {
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(Some(receipt));
            }
            std::collections::btree_map::Entry::Occupied(mut e) => {
                if e.get().as_ref().is_some_and(|old| {
                    old.binding != receipt.binding || old.identity != receipt.identity
                }) {
                    e.insert(None);
                }
            }
        }
    }

    pub(super) fn journal<'a>(
        &'a self,
        name: &str,
        contents: &[u8],
        deadline: Deadline,
    ) -> io::Result<(&'a Path, IndexedUpload)> {
        let stem = index_stem(name, ".json").ok_or_else(unsafe_cache)?;
        let state = release::indexed_upload(contents).map_err(|_| unsafe_cache())?;
        let same = |receipt: &archive::Receipt| {
            receipt.identity == state.identity
                && receipt.ipa.as_ref().map(|ipa| &ipa.sha256) == Some(&state.digest)
                && state.matches_key(name, &receipt.archive_sha256)
        };
        let mut matched = None;
        if let Some(bound) = self.journals.get(stem) {
            let receipt = bound.as_ref().ok_or_else(unsafe_cache)?;
            if !same(receipt) || receipt.binding.asc_app_id.as_deref() != Some(state.app.as_str()) {
                return Err(unsafe_cache());
            }
            matched = Some(receipt.binding.project.as_path());
        }
        // Older receipts may bind the app during release via the exact bundle
        // rather than carry an explicit ASC ID. Only the actual journal key
        // and full artifact identity can associate those records.
        for inferred in self.inferred.get(&state.digest).into_iter().flatten() {
            deadline.left().map_err(|_| unsafe_cache())?;
            if same(inferred) {
                let root = inferred.binding.project.as_path();
                if matched.is_some_and(|old| old != root) {
                    return Err(unsafe_cache());
                }
                matched = Some(root);
            }
        }
        Ok((matched.ok_or_else(unsafe_cache)?, state))
    }

    pub(super) fn lock(&self, name: &str) -> Option<&Path> {
        self.locks.get(index_stem(name, ".lock")?)?.as_deref()
    }
}

pub(super) fn index_stem<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    name.strip_suffix(suffix).filter(|s| hex(s.as_bytes(), 64))
}
