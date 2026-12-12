use super::*;
use crate::operation::Failed;
use clap::Parser;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    io::{Cursor, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use zip::{ZipWriter, write::SimpleFileOptions};

const TARGET: &str = "aarch64-apple-darwin";
const OTHER: &str = "x86_64-apple-darwin";
const OLD_SHA: &str = "1111111111111111111111111111111111111111";
const NEW_SHA: &str = "2222222222222222222222222222222222222222";
const TAG: &str = "v1.3.0";
const ARCHIVE: &str = "biner-v1.3.0-aarch64-apple-darwin.zip";
const META: &str = "repos/binerlabs/biner/releases/tags/v1.3.0";
const MANIFEST: &str = "repos/binerlabs/biner/releases/assets/21";
const ZIP: &str = "repos/binerlabs/biner/releases/assets/22";
const COMMIT: &str = "repos/binerlabs/biner/commits/v1.3.0";

fn deadline() -> Deadline {
    Deadline(Instant::now() + Duration::from_secs(10))
}

fn identity(version: &str, revision: &str) -> Identity {
    Identity {
        version: version.into(),
        revision: revision.into(),
        dirty: false,
        build_type: "release".into(),
        target: TARGET.into(),
        schema_version: 1,
        capability_revision: 2,
    }
}

fn binary(target: &str, payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0; 32];
    bytes[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
    let cputype: u32 = if target == TARGET {
        0x0100_000c
    } else {
        0x0100_0007
    };
    bytes[4..8].copy_from_slice(&cputype.to_le_bytes());
    bytes[12..16].copy_from_slice(&2u32.to_le_bytes());
    bytes.extend(payload);
    bytes
}

fn archive(path: &str, bytes: &[u8]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(path, SimpleFileOptions::default().unix_permissions(0o755))
        .unwrap();
    zip.write_all(bytes).unwrap();
    zip.finish().unwrap().into_inner()
}

#[derive(Default)]
struct GithubFixture {
    bodies: HashMap<&'static str, Vec<u8>>,
    observed: RefCell<Vec<String>>,
}

impl source::Api for GithubFixture {
    fn get(&self, path: &str, _: &'static str, max: usize, _: Deadline) -> Outcome<Vec<u8>> {
        self.observed.borrow_mut().push(path.into());
        self.bodies
            .get(path)
            .filter(|body| body.len() <= max)
            .cloned()
            .ok_or_else(|| {
                Failed::blocked(
                    "fixture_response_missing",
                    "No complete fake response for this exact endpoint.",
                )
            })
    }
}

fn api(
    zip: Vec<u8>,
    executable_digest: &str,
    edit: impl FnOnce(&mut Value),
) -> (GithubFixture, source::Pin) {
    let mut manifest = json!({
        "schema_version": 1, "repository": REPOSITORY, "tag": TAG, "version": "1.3.0", "revision": NEW_SHA,
        "artifacts": [{ "target": TARGET, "archive": ARCHIVE, "archive_sha256": plan::hash(&zip),
            "binary_sha256": executable_digest, "capability_schema_version": 1, "capability_revision": 2 }]
    });
    edit(&mut manifest);
    let manifest = serde_json::to_vec(&manifest).unwrap();
    let pin = source::Pin::new(Some(TAG), Some(&plan::hash(&manifest))).unwrap();
    let asset = |id, name, size| {
        json!({ "id": id, "name": name, "size": size, "state": "uploaded",
            "url": format!("https://api.github.com/repos/{REPOSITORY}/releases/assets/{id}"),
            "browser_download_url": format!("https://github.com/{REPOSITORY}/releases/download/{TAG}/{name}") })
    };
    let release = json!({ "id": 11, "tag_name": TAG, "draft": false, "prerelease": false,
        "url": format!("https://api.github.com/repos/{REPOSITORY}/releases/11"),
        "assets": [asset(21, "biner-manifest.json", manifest.len()), asset(22, ARCHIVE, zip.len())] });
    let bodies = HashMap::from([
        (META, serde_json::to_vec(&release).unwrap()),
        (MANIFEST, manifest),
        (ZIP, zip),
        (
            COMMIT,
            serde_json::to_vec(&json!({ "sha": NEW_SHA })).unwrap(),
        ),
    ]);
    (
        GithubFixture {
            bodies,
            ..GithubFixture::default()
        },
        pin,
    )
}

#[test]
fn release_check_reads_only_pinned_metadata_and_stages_exact_bytes() {
    let executable = binary(TARGET, b"next executable");
    let (api, pin) = api(
        archive("biner", &executable),
        &plan::hash(&executable),
        |_| {},
    );
    let release = source::resolve(&api, &pin, TARGET, deadline()).unwrap();
    assert_eq!(release.identity(), identity("1.3.0", NEW_SHA));
    assert_eq!(*api.observed.borrow(), [META, MANIFEST, COMMIT]);
    let mut staged = Vec::new();
    source::stage(&api, &release, &mut staged, deadline()).unwrap();
    assert_eq!(staged, executable);
    assert_eq!(api.observed.borrow().last().unwrap(), ZIP);
}

#[test]
fn unpinned_missing_and_wrong_target_metadata_never_fetch_an_archive() {
    let executable = binary(TARGET, b"test");
    let digest = plan::hash(&executable);
    assert_eq!(
        source::Pin::new(Some(TAG), None).unwrap_err().code,
        "update_manifest_pin_required"
    );
    assert_eq!(
        source::Pin::new(Some("latest"), Some(&digest))
            .unwrap_err()
            .code,
        "update_invalid_pin"
    );
    let (mut fake, pin) = api(archive("biner", &executable), &digest, |_| {});
    let wrong_pin = source::Pin::new(Some(TAG), Some(&"0".repeat(64))).unwrap();
    assert_eq!(
        source::resolve(&fake, &wrong_pin, TARGET, deadline())
            .unwrap_err()
            .code,
        "update_bad_checksum"
    );
    assert_eq!(
        source::resolve(&fake, &pin, OTHER, deadline())
            .unwrap_err()
            .code,
        "update_platform_unavailable"
    );
    fake.bodies.remove(MANIFEST);
    assert!(source::resolve(&fake, &pin, TARGET, deadline()).is_err());
    assert!(fake.observed.borrow().iter().all(|request| request != ZIP));
}

#[test]
fn reject_fork_or_ambiguous_provenance_and_changed_remote_tag() {
    let executable = binary(TARGET, b"test");
    let digest = plan::hash(&executable);
    let (fork, pin) = api(archive("biner", &executable), &digest, |manifest| {
        manifest["repository"] = json!("someone-else/biner");
    });
    assert_eq!(
        source::resolve(&fork, &pin, TARGET, deadline())
            .unwrap_err()
            .code,
        "update_release_unverified"
    );
    let (duplicate, pin) = api(archive("biner", &executable), &digest, |manifest| {
        let items = manifest["artifacts"].as_array_mut().unwrap();
        items.push(items[0].clone());
    });
    assert!(source::resolve(&duplicate, &pin, TARGET, deadline()).is_err());
    let (mut fake, pin) = api(archive("biner", &executable), &digest, |_| {});
    let initial = source::resolve(&fake, &pin, TARGET, deadline()).unwrap();
    fake.bodies.insert(
        COMMIT,
        serde_json::to_vec(&json!({ "sha": OLD_SHA })).unwrap(),
    );
    assert_eq!(
        source::recheck(&fake, &initial, deadline())
            .unwrap_err()
            .code,
        plan::stale().code
    );
    assert!(source::resolve(&fake, &pin, TARGET, deadline()).is_err());
}

#[test]
fn partial_and_tampered_archives_never_yield_candidate_bytes() {
    let executable = binary(TARGET, b"test");
    let digest = plan::hash(&executable);
    let (mut fake, pin) = api(archive("biner", &executable), &digest, |_| {});
    let release = source::resolve(&fake, &pin, TARGET, deadline()).unwrap();
    let original = fake.bodies[ZIP].clone();
    fake.bodies
        .get_mut(ZIP)
        .unwrap()
        .truncate(original.len() - 1);
    let mut output = Vec::new();
    assert_eq!(
        source::stage(&fake, &release, &mut output, deadline())
            .unwrap_err()
            .code,
        "update_bad_checksum"
    );
    let mut altered = original;
    altered[0] ^= 0xff;
    fake.bodies.insert(ZIP, altered);
    assert_eq!(
        source::stage(&fake, &release, &mut output, deadline())
            .unwrap_err()
            .code,
        "update_bad_checksum"
    );
    assert!(output.is_empty());
}

#[test]
fn even_pinned_archives_must_have_the_exact_layout_and_executable_digest() {
    let executable = binary(TARGET, b"test");
    let (traversal, pin) = api(
        archive("../biner", &executable),
        &plan::hash(&executable),
        |_| {},
    );
    let release = source::resolve(&traversal, &pin, TARGET, deadline()).unwrap();
    let mut output = Vec::new();
    assert_eq!(
        source::stage(&traversal, &release, &mut output, deadline())
            .unwrap_err()
            .code,
        "update_release_unverified"
    );
    assert!(output.is_empty());
    let (fake, pin) = api(archive("biner", &executable), &"0".repeat(64), |_| {});
    let release = source::resolve(&fake, &pin, TARGET, deadline()).unwrap();
    assert_eq!(
        source::stage(&fake, &release, &mut output, deadline())
            .unwrap_err()
            .code,
        "update_bad_checksum"
    );
}

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    args: Args,
}

#[test]
fn mutation_requires_idle_confirmation_and_disjoint_rollback_scope() {
    let plan = Cli::try_parse_from(["update", "--rollback", "--plan", "--json"]).unwrap();
    assert!(!plan.args.is_execute());
    assert!(Cli::try_parse_from(["update", "--execute", "--approve", "digest"]).is_err());
    assert!(Cli::try_parse_from(["update", "--rollback", "--check"]).is_err());
    assert!(Cli::try_parse_from(["update", "--rollback", "--plan", "--allow-downgrade"]).is_err());
    assert!(Cli::try_parse_from(["update", "--plan", "--approve", "digest"]).is_err());
    assert!(
        Cli::try_parse_from([
            "update",
            "--rollback",
            "--execute",
            "--approve",
            "digest",
            "--confirm-idle"
        ])
        .unwrap()
        .args
        .is_execute()
    );
}

fn write_executable(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Local {
    _tmp: TempDir,
    installation: install::Installation,
    original: Vec<u8>,
    next: Vec<u8>,
}

impl Local {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let installation = install::Installation::fixture(&tmp.path().canonicalize().unwrap());
        let original = binary(TARGET, b"original");
        write_executable(&installation.destination(), &original);
        Self {
            _tmp: tmp,
            installation,
            original,
            next: binary(TARGET, b"replacement"),
        }
    }

    fn intent(&self) -> Intent {
        let (fake, pin) = api(
            archive("biner", &self.next),
            &plan::hash(&self.next),
            |_| {},
        );
        let release = source::resolve(&fake, &pin, TARGET, deadline()).unwrap();
        Intent {
            schema_version: 1,
            installation: self.installation.destination(),
            directory: self.installation.id().unwrap(),
            current: self.installation.snapshot(TARGET, deadline()).unwrap(),
            current_identity: identity("1.2.0", OLD_SHA),
            replacement_sha256: plan::hash(&self.next),
            replacement_identity: release.identity(),
            origin: Origin::Release(Box::new(release)),
            allow_downgrade: false,
        }
    }

    #[cfg(target_os = "macos")]
    fn publish(&self, intent: Intent) -> (install::Record, install::Published) {
        let mut staged = self.installation.stage().unwrap();
        staged.file().write_all(&self.next).unwrap();
        staged
            .finish(
                &intent,
                self.installation.home(),
                deadline(),
                |_, _, _, _| Ok(()),
            )
            .unwrap();
        let record = install::Record {
            approval: plan::digest(&intent).unwrap(),
            intent,
        };
        let published = self
            .installation
            .publish(&mut staged, &record, deadline())
            .unwrap();
        (record, published)
    }
}

#[test]
fn install_rejects_unsafe_path_links_permissions_and_wrong_macho() {
    let local = Local::new();
    let current = local.installation.destination();
    let sibling = current.with_file_name("sibling");
    fs::rename(&current, &sibling).unwrap();
    symlink(&sibling, &current).unwrap();
    assert!(local.installation.snapshot(TARGET, deadline()).is_err());
    fs::remove_file(&current).unwrap();
    fs::hard_link(&sibling, &current).unwrap();
    assert!(local.installation.snapshot(TARGET, deadline()).is_err());
    fs::remove_file(&sibling).unwrap();
    fs::set_permissions(&current, fs::Permissions::from_mode(0o775)).unwrap();
    assert!(local.installation.snapshot(TARGET, deadline()).is_err());
    write_executable(&current, &binary(OTHER, b"foreign"));
    assert_eq!(
        local
            .installation
            .snapshot(TARGET, deadline())
            .unwrap_err()
            .code,
        "update_incompatible_binary"
    );
}

#[test]
fn forward_authorization_binds_downgrade_target_inode_and_release() {
    let local = Local::new();
    let mut initial = local.intent();
    let original_digest = plan::digest(&initial).unwrap();
    replacement_policy(&initial).unwrap();
    initial.current_identity.version = "2.0.0".into();
    assert_eq!(
        replacement_policy(&initial).unwrap_err().code,
        "update_downgrade_not_allowed"
    );
    let refused = plan::digest(&initial).unwrap();
    initial.allow_downgrade = true;
    replacement_policy(&initial).unwrap();
    assert_ne!(plan::digest(&initial).unwrap(), refused);
    let replacement = local
        .installation
        .destination()
        .with_file_name("replacement");
    write_executable(&replacement, &local.original);
    fs::rename(&replacement, local.installation.destination()).unwrap();
    let reseated = local.intent();
    assert_eq!(reseated.current.sha256, initial.current.sha256);
    assert_ne!(plan::digest(&reseated).unwrap(), original_digest);
    let mut same_version = reseated;
    same_version.current_identity.version = same_version.replacement_identity.version.clone();
    assert_eq!(
        replacement_policy(&same_version).unwrap_err().code,
        "update_version_conflict"
    );
}

#[test]
fn even_a_dangling_manual_backup_refuses_the_transaction() {
    let local = Local::new();
    let intent = local.intent();
    let old = local
        .installation
        .destination()
        .with_file_name("biner.previous");
    symlink(old.with_file_name("absent"), &old).unwrap();
    let result = local
        .installation
        .check_transaction(&intent, &plan::digest(&intent).unwrap());
    assert_eq!(result.unwrap_err().code, "update_backup_conflict");
    assert!(old.symlink_metadata().unwrap().is_symlink());
}

#[cfg(target_os = "macos")]
#[test]
fn concurrent_updates_and_ordinary_cli_sessions_are_mutually_exclusive() {
    let local = Local::new();
    let a = local.installation.lock(false).unwrap();
    let b = local.installation.lock(false).unwrap();
    assert_eq!(
        local.installation.lock(true).unwrap_err().code,
        "update_sessions_busy"
    );
    drop((a, b));
    let writer = local.installation.lock(true).unwrap();
    assert_eq!(
        local.installation.lock(true).unwrap_err().code,
        "update_sessions_busy"
    );
    assert_eq!(
        local.installation.lock(false).unwrap_err().code,
        "update_sessions_busy"
    );
    drop(writer);
    let next = local.installation.lock(true).unwrap();
    assert!(next.metadata().unwrap().is_file());
}

#[cfg(target_os = "macos")]
#[test]
fn verified_atomic_update_and_approved_rollback_preserve_both_binaries() {
    let local = Local::new();
    let install = &local.installation;
    let (record, published) = local.publish(local.intent());
    let original_backup = published.previous();
    assert_eq!(fs::read(install.destination()).unwrap(), local.original);
    install
        .replace(published, &record, deadline(), |path, _, expected, _| {
            assert_eq!(expected, &identity("1.3.0", NEW_SHA));
            assert_eq!(fs::read(path).unwrap(), local.next);
            Ok(())
        })
        .unwrap();
    assert_eq!(fs::read(&original_backup).unwrap(), local.original);
    let current = install.snapshot(TARGET, deadline()).unwrap();
    let (old, mut backup) = install
        .backup(&current, &identity("1.3.0", NEW_SHA), deadline())
        .unwrap();
    assert_eq!(old.approval, record.approval);
    let rollback = Intent {
        schema_version: 1,
        installation: install.destination(),
        directory: install.id().unwrap(),
        current,
        current_identity: identity("1.3.0", NEW_SHA),
        replacement_sha256: old.intent.current.sha256,
        replacement_identity: old.intent.current_identity,
        origin: Origin::Rollback {
            from_approval: old.approval,
        },
        allow_downgrade: false,
    };
    let mut staged = install.stage().unwrap();
    install::copy_backup(&mut backup, staged.file(), deadline()).unwrap();
    staged
        .finish(&rollback, install.home(), deadline(), |_, _, _, _| Ok(()))
        .unwrap();
    let record = install::Record {
        approval: plan::digest(&rollback).unwrap(),
        intent: rollback,
    };
    let txn = install.publish(&mut staged, &record, deadline()).unwrap();
    let displaced = txn.previous();
    install
        .replace(txn, &record, deadline(), |_, _, expected, _| {
            assert_eq!(expected, &identity("1.2.0", OLD_SHA));
            Ok(())
        })
        .unwrap();
    assert_eq!(fs::read(install.destination()).unwrap(), local.original);
    assert_eq!(fs::read(original_backup).unwrap(), local.original);
    assert_eq!(fs::read(displaced).unwrap(), local.next);
}

#[cfg(target_os = "macos")]
#[test]
fn installed_identity_failure_restores_only_the_unchanged_original() {
    let local = Local::new();
    let (record, txn) = local.publish(local.intent());
    let candidate = txn.previous();
    let installed = local.installation.destination();
    let result = local
        .installation
        .replace(txn, &record, deadline(), |path, _, _, _| {
            assert_eq!(fs::read(path).unwrap(), local.next);
            Err(Failed::new(
                "fixture_identity_mismatch",
                "Installed identity differs.",
            ))
        });
    assert_eq!(result, Err(install::ReplacementError::Restored));
    assert_eq!(fs::read(installed).unwrap(), local.original);
    assert_eq!(fs::read(candidate).unwrap(), local.next);
}

#[cfg(target_os = "macos")]
#[test]
fn no_replacement_or_automatic_restore_over_intervening_target() {
    let local = Local::new();
    let (record, txn) = local.publish(local.intent());
    let installed = local.installation.destination();
    let intervening = binary(TARGET, b"independent edit");
    write_executable(&installed, &intervening);
    let result = local
        .installation
        .replace(txn, &record, deadline(), |_, _, _, _| {
            unreachable!("never execute after target changes")
        });
    assert_eq!(result, Err(install::ReplacementError::Unchanged));
    assert_eq!(fs::read(installed).unwrap(), intervening);

    let local = Local::new();
    let (record, txn) = local.publish(local.intent());
    let saved = txn.previous();
    let result = local
        .installation
        .replace(txn, &record, deadline(), |path, _, _, _| {
            write_executable(path, &intervening);
            Err(Failed::new(
                "fixture_concurrent_edit",
                "Installed binary changed after replacement.",
            ))
        });
    assert_eq!(result, Err(install::ReplacementError::Uncertain));
    assert_eq!(
        fs::read(local.installation.destination()).unwrap(),
        intervening
    );
    assert_eq!(fs::read(saved).unwrap(), local.original);
}

#[cfg(target_os = "macos")]
#[test]
fn matching_identity_without_compatible_rollback_is_not_enough() {
    let local = Local::new();
    let tool = local
        .installation
        .destination()
        .with_file_name("capabilities-fixture");
    let identity = identity("1.3.0", NEW_SHA);
    let manifest = |flags: &[&str]| {
        let json = json!({"identity": identity, "commands": [{"name": "update", "flags": flags}]});
        write_executable(
            &tool,
            format!("#!/bin/sh\nprintf '%s\\n' '{json}'\n").as_bytes(),
        );
    };
    manifest(&[
        "--plan",
        "--execute",
        "--approve",
        "--confirm-idle",
        "--json",
    ]);
    let result = install::probe_identity(&tool, local.installation.home(), &identity, deadline());
    assert_eq!(result.unwrap_err().code, "update_identity_unverified");
    manifest(&[
        "--plan",
        "--execute",
        "--approve",
        "--confirm-idle",
        "--json",
        "--rollback",
    ]);
    install::probe_identity(&tool, local.installation.home(), &identity, deadline()).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn rollback_refuses_a_replaced_backup_even_with_identical_bytes() {
    let local = Local::new();
    let install = &local.installation;
    let (record, published) = local.publish(local.intent());
    let previous = published.previous();
    install
        .replace(published, &record, deadline(), |_, _, _, _| Ok(()))
        .unwrap();
    let impostor = previous.with_file_name("other");
    write_executable(&impostor, &local.original);
    fs::rename(impostor, previous).unwrap();
    let current = install.snapshot(TARGET, deadline()).unwrap();
    let failure = install
        .backup(&current, &identity("1.3.0", NEW_SHA), deadline())
        .err()
        .unwrap();
    assert_eq!(failure.code, "update_backup_unverified");
    assert_eq!(fs::read(install.destination()).unwrap(), local.next);
}
