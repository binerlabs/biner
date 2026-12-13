use crate::{
    archive_fs,
    operation::{self, Deadline, Failed, Outcome},
    runtime::Runtime,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

#[path = "native.rs"]
mod native;
pub(crate) use native::ClosedProject;

const MAX_ENTRIES: usize = 24_000;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum Scope {
    Proof,
    Watch,
}

pub(super) fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

fn metadata(hash: &mut Sha256, meta: &Metadata) {
    for value in [
        meta.dev(),
        meta.ino(),
        meta.mode().into(),
        meta.uid().into(),
        meta.nlink(),
        meta.len(),
        meta.mtime() as u64,
        meta.mtime_nsec() as u64,
        meta.ctime() as u64,
        meta.ctime_nsec() as u64,
    ] {
        hash.update(value.to_be_bytes());
    }
}

fn stamp(meta: &Metadata) -> [u8; 32] {
    let mut hash = Sha256::new();
    metadata(&mut hash, meta);
    hash.finalize().into()
}

fn ignored(name: &str, depth: usize, scope: Scope) -> bool {
    name == ".git" && depth == 0
        || matches!(scope, Scope::Watch)
            && (matches!(
                name,
                ".git"
                    | "DerivedData"
                    | ".build"
                    | "build"
                    | "xcuserdata"
                    | "node_modules"
                    | ".astro"
                    | "dist"
                    | ".DS_Store"
            ) || name.ends_with(".xcuserstate"))
}

pub(crate) struct Snapshot {
    pub generation: [u8; 32],
    files: BTreeMap<PathBuf, [u8; 32]>,
}

impl Snapshot {
    pub fn digest(&self) -> String {
        self.partition(|_| None).0
    }

    pub fn partition<'a>(
        &self,
        owner: impl Fn(&Path) -> Option<&'a str>,
    ) -> (String, BTreeMap<String, String>) {
        let mut common = Sha256::new();
        let mut targets = BTreeMap::<&str, Sha256>::new();
        for (path, digest) in &self.files {
            let hash = match owner(path) {
                Some(target) => targets.entry(target).or_default(),
                None => &mut common,
            };
            field(hash, path.as_os_str().as_bytes());
            hash.update(digest);
        }
        (
            archive_fs::hex(&common.finalize()),
            targets
                .into_iter()
                .map(|(target, hash)| (target.to_owned(), archive_fs::hex(&hash.finalize())))
                .collect(),
        )
    }
}

pub(crate) fn observe(
    root: &Path,
    deadline: Deadline,
    scope: Scope,
    content: bool,
) -> Outcome<Snapshot> {
    let _phase = crate::profile::phase(match scope {
        Scope::Proof => "development_inputs",
        Scope::Watch => "watch_inputs",
    });
    let mut scan = Scan {
        root,
        deadline,
        scope,
        content,
        entries: MAX_ENTRIES,
        bytes: MAX_BYTES,
        generation: Sha256::new(),
        files: BTreeMap::new(),
        buffer: [0; 64 * 1024],
    };
    scan.visit(root, 0)?;
    Ok(Snapshot {
        generation: scan.generation.finalize().into(),
        files: scan.files,
    })
}

fn unknown() -> Failed {
    Failed::blocked(
        "development_inputs_unverified",
        "Could not prove bounded, local development inputs.",
    )
}

// Names the first input that prevents a proof so the next action is exact.
fn rejected(relative: &Path, reason: &str) -> Failed {
    Failed::blocked(
        "development_inputs_unverified",
        format!(
            "Could not prove bounded, local development inputs: {} {reason}",
            crate::lineage::input_path(relative)
        ),
    )
}

struct Scan<'a> {
    root: &'a Path,
    deadline: Deadline,
    scope: Scope,
    content: bool,
    entries: usize,
    bytes: u64,
    generation: Sha256,
    files: BTreeMap<PathBuf, [u8; 32]>,
    buffer: [u8; 64 * 1024],
}

impl Scan<'_> {
    fn visit(&mut self, path: &Path, depth: usize) -> Outcome {
        if crate::build_process::cancelled() {
            return Err(Failed::new(
                "cancelled",
                "Development input observation was cancelled.",
            ));
        }
        if depth > 48 {
            return Err(unknown());
        }
        self.deadline.left()?;
        let relative = path.strip_prefix(self.root).map_err(|_| unknown())?;
        self.entries = self
            .entries
            .checked_sub(1)
            .ok_or_else(|| rejected(relative, crate::lineage::TOO_LARGE))?;
        let meta = path.symlink_metadata().map_err(scan_io)?;
        let before = stamp(&meta);
        let proof = matches!(self.scope, Scope::Proof);
        if proof && let Some(reason) = crate::lineage::ownership_problem(&meta) {
            return Err(rejected(relative, reason));
        }
        field(&mut self.generation, relative.as_os_str().as_bytes());
        if proof || !meta.is_dir() {
            self.generation.update(before);
        }
        if meta.is_dir() {
            let mut names = Vec::new();
            for (index, entry) in fs::read_dir(path).map_err(scan_io)?.enumerate() {
                if index > MAX_ENTRIES {
                    return Err(rejected(relative, crate::lineage::TOO_LARGE));
                }
                let name = entry.map_err(scan_io)?.file_name();
                let name = name.to_str().ok_or_else(unknown)?;
                if !ignored(name, depth, self.scope) {
                    if matches!(name, ".git" | ".gitmodules") && proof {
                        return Err(rejected(&relative.join(name), crate::lineage::NESTED_GIT));
                    }
                    names.push(name.to_owned());
                }
            }
            if names.len() > self.entries {
                return Err(rejected(relative, crate::lineage::TOO_LARGE));
            }
            names.sort_unstable();
            // Empty directories can be inputs (for example, a folder resource).
            if self.content && !relative.as_os_str().is_empty() {
                let mut hash = Sha256::new();
                hash.update([0]);
                hash.update(meta.mode().to_be_bytes());
                self.files
                    .insert(relative.to_owned(), hash.finalize().into());
            }
            for name in names {
                self.visit(&path.join(name), depth + 1)?;
            }
        } else if !proof && meta.is_symlink() {
            // Observe link replacement but never follow a linked tree.
            if self.content {
                let mut hash = Sha256::new();
                hash.update([1]);
                field(&mut hash, fs::read_link(path)?.as_os_str().as_bytes());
                self.files
                    .insert(relative.to_owned(), hash.finalize().into());
            }
        } else if meta.is_file() && (!proof || meta.nlink() == 1) {
            if self.content {
                let mut file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(path)
                    .map_err(scan_io)?;
                if stamp(&file.metadata()?) != before {
                    return Err(changed());
                }
                self.bytes = self
                    .bytes
                    .checked_sub(meta.len())
                    .ok_or_else(|| rejected(relative, crate::lineage::TOO_LARGE))?;
                let mut hash = Sha256::new();
                hash.update([2]);
                hash.update(meta.mode().to_be_bytes());
                let mut left = meta.len();
                while left != 0 {
                    self.deadline.left()?;
                    if crate::build_process::cancelled() {
                        return Err(Failed::new(
                            "cancelled",
                            "Development input observation was cancelled.",
                        ));
                    }
                    let limit = left.min(self.buffer.len() as u64) as usize;
                    let len = file.read(&mut self.buffer[..limit])?;
                    if len == 0 {
                        return Err(unknown());
                    }
                    left -= len as u64;
                    hash.update(&self.buffer[..len]);
                }
                if stamp(&file.metadata()?) != before {
                    return Err(changed());
                }
                self.files
                    .insert(relative.to_owned(), hash.finalize().into());
            }
        } else {
            return Err(rejected(relative, crate::lineage::entry_problem(&meta)));
        }
        if stamp(&path.symlink_metadata().map_err(scan_io)?) != before {
            return Err(changed());
        }
        Ok(())
    }
}

fn scan_io(error: io::Error) -> Failed {
    if error.kind() == io::ErrorKind::NotFound {
        changed()
    } else {
        error.into()
    }
}

// The selected, trusted Xcode installation is the toolchain boundary. Bind the
// canonical locations and observed generations of its version, active SDK and
// default compiler/tools. This is not a signature check of the Xcode install.
fn tool_files(rt: &Runtime<'_>, hash: &mut Sha256) -> Option<()> {
    let developer = &rt.xcode.developer;
    let contents = developer.parent()?;
    let sdk =
        developer.join("Platforms/iPhoneSimulator.platform/Developer/SDKs/iPhoneSimulator.sdk");
    let toolchain = developer.join("Toolchains/XcodeDefault.xctoolchain");
    for path in [
        contents.join("version.plist"),
        developer.join("usr/bin/xcodebuild"),
        sdk.clone(),
        sdk.join("SDKSettings.json"),
        toolchain.clone(),
        toolchain.join("usr/bin/swiftc"),
        rt.host.xcrun.clone(),
    ] {
        let canonical = path.canonicalize().ok()?;
        if path != rt.host.xcrun && !canonical.starts_with(contents) {
            return None;
        }
        field(hash, canonical.as_os_str().as_bytes());
        metadata(hash, &fs::metadata(canonical).ok()?);
    }
    optional_host_file(
        &rt.host
            .home
            .join("Library/Preferences/com.apple.dt.Xcode.plist"),
        hash,
    )?;
    optional_host_file(
        Path::new("/System/Library/CoreServices/SystemVersion.plist"),
        hash,
    )?;
    Some(())
}

fn optional_host_file(path: &Path, hash: &mut Sha256) -> Option<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.nlink() == 1 => metadata(hash, &meta),
        Err(e) if e.kind() == io::ErrorKind::NotFound => field(hash, b"absent"),
        _ => return None,
    }
    Some(())
}

#[derive(Deserialize)]
struct Inventory {
    devices: BTreeMap<String, Vec<Device>>,
    runtimes: Vec<SimulatorRuntime>,
}
#[derive(Deserialize)]
struct Device {
    udid: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SimulatorRuntime {
    identifier: String,
    version: Option<String>,
    #[serde(alias = "buildVersion")]
    buildversion: Option<String>,
}

pub(crate) fn toolchain(rt: &Runtime<'_>) -> Outcome<String> {
    let _phase = crate::profile::phase("development_toolchain");
    let mut hash = Sha256::new();
    field(&mut hash, b"biner-development-v1");
    for value in [
        rt.root.as_os_str().as_bytes(),
        rt.selected.app_project.as_os_str().as_bytes(),
        rt.selected.scheme.as_bytes(),
        rt.selected.app_target.as_bytes(),
        rt.bundle_id()?.as_bytes(),
        rt.xcode.developer.as_os_str().as_bytes(),
        rt.arch.as_bytes(),
        rt.pin().as_bytes(),
        b"Debug-iphonesimulator",
    ] {
        field(&mut hash, value);
    }
    tool_files(rt, &mut hash).ok_or_else(unknown)?;
    let inventory: Inventory = operation::json(
        &rt.sim(&["list", "--json"], 4 * 1024 * 1024)?,
        "development_inputs_unverified",
        "Could not read the pinned simulator runtime identity.",
    )?;
    let mut ids = inventory.devices.iter().flat_map(|(id, devices)| {
        devices.iter().filter_map(move |device| {
            device
                .udid
                .as_deref()
                .is_some_and(|pin| pin.eq_ignore_ascii_case(rt.pin()))
                .then_some(id)
        })
    });
    let id = ids.next().ok_or_else(unknown)?;
    if ids.next().is_some() {
        return Err(unknown());
    }
    let mut runtimes = inventory
        .runtimes
        .iter()
        .filter(|runtime| &runtime.identifier == id);
    let runtime = runtimes.next().ok_or_else(unknown)?;
    if runtimes.next().is_some() {
        return Err(unknown());
    }
    for value in [
        Some(id.as_str()),
        runtime.version.as_deref(),
        runtime.buildversion.as_deref(),
    ] {
        field(
            &mut hash,
            value
                .filter(|s| !s.is_empty())
                .ok_or_else(unknown)?
                .as_bytes(),
        );
    }
    Ok(archive_fs::hex(&hash.finalize()))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Proof {
    pub inputs: String,
    pub toolchain: String,
}

pub(crate) struct Guard {
    pub snapshot: Snapshot,
    pub toolchain: String,
}

impl Guard {
    pub fn start(rt: &Runtime<'_>) -> Outcome<(Self, ClosedProject)> {
        let _ = crate::lineage::repair_xcode_shared(&rt.root);
        let snapshot = observe(&rt.root, rt.deadline, Scope::Proof, true)?;
        let graph = ClosedProject::read(rt)?;
        let toolchain = toolchain(rt)?;
        let guard = Self {
            snapshot,
            toolchain,
        };
        guard.check_sources(rt)?;
        Ok((guard, graph))
    }

    pub fn proof(&self) -> Proof {
        Proof {
            inputs: self.snapshot.digest(),
            toolchain: self.toolchain.clone(),
        }
    }

    pub fn check_sources(&self, rt: &Runtime<'_>) -> Outcome {
        if observe(&rt.root, rt.deadline, Scope::Proof, false)?.generation
            != self.snapshot.generation
        {
            return Err(changed());
        }
        Ok(())
    }

    pub fn check(&self, rt: &Runtime<'_>) -> Outcome {
        if toolchain(rt)? != self.toolchain {
            return Err(changed());
        }
        self.check_sources(rt)
    }
}

pub(crate) fn changed() -> Failed {
    Failed::new(
        "development_inputs_changed",
        "Development inputs changed during verification or execution. Run again from stable inputs.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::symlink,
        time::{Duration, Instant},
    };

    fn capture(root: &Path, scope: Scope, content: bool) -> Outcome<Snapshot> {
        observe(
            root,
            Deadline(Instant::now() + Duration::from_secs(3)),
            scope,
            content,
        )
    }

    #[test]
    fn dirty_code_resources_configuration_and_lockfiles_affect_the_proof() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let digest = || capture(root, Scope::Proof, true).unwrap().digest();
        let mut before = digest();
        for file in [
            "Screen.swift",
            "Asset.png",
            "Build.xcconfig",
            "Info.plist",
            "App.entitlements",
            "Package.resolved",
            "project.yml",
            "App.xcscheme",
        ] {
            fs::write(root.join(file), "old").unwrap();
            let added = digest();
            assert_ne!(added, before, "untracked {file}");
            fs::write(root.join(file), "new").unwrap();
            before = digest();
            assert_ne!(before, added, "edited {file}");
            assert_eq!(before, digest());
        }
    }

    #[test]
    fn restored_bytes_do_not_hide_a_write_during_a_guard() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("App.swift");
        fs::write(&file, "initial").unwrap();
        let before = capture(tmp.path(), Scope::Proof, true).unwrap();
        fs::rename(&file, tmp.path().join("original")).unwrap();
        fs::write(&file, "initial").unwrap();
        fs::remove_file(tmp.path().join("original")).unwrap();
        let after = capture(tmp.path(), Scope::Proof, true).unwrap();
        assert_eq!(before.digest(), after.digest());
        assert_ne!(before.generation, after.generation);
        assert_eq!(
            after.generation,
            capture(tmp.path(), Scope::Proof, false).unwrap().generation
        );
    }

    #[test]
    fn watch_ignores_generated_output_without_reusing_linked_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let watched = || capture(root, Scope::Watch, true).unwrap().digest();
        let initial = watched();
        for name in ["DerivedData", "xcuserdata", "build", "node_modules", "dist"] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("Generated.swift"), "generated").unwrap();
        }
        assert_eq!(initial, watched());
        symlink("/unverified/Swift", root.join("Linked.swift")).unwrap();
        assert_ne!(initial, watched());
        assert!(capture(root, Scope::Proof, true).is_err());
    }

    #[test]
    fn proof_failures_name_the_first_blocking_input() {
        use std::os::unix::fs::PermissionsExt;
        let message = |root: &Path| match capture(root, Scope::Proof, false) {
            Err(e) => (e.code, e.message),
            Ok(_) => panic!("proof unexpectedly succeeded"),
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let shared = root.join("App.xcodeproj/project.xcworkspace/xcshareddata");
        fs::create_dir_all(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o775)).unwrap();
        let (code, text) = message(root);
        assert_eq!(code, "development_inputs_unverified");
        assert!(
            text.contains("\"App.xcodeproj/project.xcworkspace/xcshareddata\""),
            "{text}"
        );
        assert!(text.contains("group- or world-writable"), "{text}");
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(capture(root, Scope::Proof, false).is_ok());
        symlink("/unverified/Swift", root.join("Linked.swift")).unwrap();
        let (_, text) = message(root);
        assert!(
            text.contains("\"Linked.swift\" is a symbolic link"),
            "{text}"
        );
    }
}
