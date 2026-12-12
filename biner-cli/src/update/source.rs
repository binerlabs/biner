use super::{Identity, MAX_BINARY, REPOSITORY, hex, version};
use crate::{
    operation::{self, Deadline, Failed, Outcome},
    plan, process, profile, release_asc,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const MANIFEST: &str = "biner-manifest.json";
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_ARCHIVE: u64 = MAX_BINARY + 1024 * 1024;
const MAX_RELEASE_METADATA: usize = 512 * 1024;
const API_ROOT: &str = "https://api.github.com";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Pin {
    tag: String,
    manifest_sha256: String,
}

impl Pin {
    pub(super) fn new(tag: Option<&str>, digest: Option<&str>) -> Outcome<Self> {
        let (Some(tag), Some(digest)) = (tag, digest) else {
            return Err(Failed::blocked(
                "update_manifest_pin_required",
                "Pass --tag and the independently owner-approved --manifest-sha256. A checksum downloaded from GitHub alone does not authorize installation.",
            ));
        };
        if tag.strip_prefix('v').and_then(version).is_none() || !hex(digest, 64) {
            return Err(Failed::blocked(
                "update_invalid_pin",
                "Use an exact stable tag vX.Y.Z and a lowercase SHA-256 manifest digest.",
            ));
        }
        Ok(Self {
            tag: tag.into(),
            manifest_sha256: digest.into(),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u8,
    repository: String,
    tag: String,
    version: String,
    revision: String,
    artifacts: Vec<Artifact>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Artifact {
    target: String,
    archive: String,
    archive_sha256: String,
    pub(super) binary_sha256: String,
    capability_schema_version: u64,
    capability_revision: u64,
}

impl Artifact {
    fn valid(&self, tag: &str) -> bool {
        matches!(
            self.target.as_str(),
            "aarch64-apple-darwin" | "x86_64-apple-darwin"
        ) && self.archive == format!("biner-{tag}-{}.zip", self.target)
            && hex(&self.archive_sha256, 64)
            && hex(&self.binary_sha256, 64)
            && self.capability_schema_version > 0
            && self.capability_revision > 0
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct ReleaseProof {
    repository: String,
    pin: Pin,
    commit: String,
    release: ReleaseAssets,
    pub(super) artifact: Artifact,
}

impl ReleaseProof {
    pub(super) fn identity(&self) -> Identity {
        Identity {
            version: self.pin.tag[1..].into(),
            revision: self.commit.clone(),
            dirty: false,
            build_type: "release".into(),
            target: self.artifact.target.clone(),
            schema_version: self.artifact.capability_schema_version,
            capability_revision: self.artifact.capability_revision,
        }
    }
}

#[derive(Deserialize)]
struct Release {
    id: u64,
    url: String,
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

impl Release {
    fn asset(&self, tag: &str, name: &str, limit: u64) -> Outcome<Asset> {
        let mut candidates = self.assets.iter().filter(|asset| asset.name == name);
        let asset = candidates.next().ok_or_else(unverified)?;
        if candidates.next().is_some()
            || asset.id == 0
            || asset.state != "uploaded"
            || !(1..=limit).contains(&asset.size)
            || asset.url != format!("{API_ROOT}/repos/{REPOSITORY}/releases/assets/{}", asset.id)
            || asset.browser_download_url
                != format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{name}")
        {
            return Err(unverified());
        }
        Ok(asset.clone())
    }

    fn exact(&self, tag: &str) -> Outcome {
        if self.id > 0
            && self.url == format!("{API_ROOT}/repos/{REPOSITORY}/releases/{}", self.id)
            && self.tag_name == tag
            && !self.draft
            && !self.prerelease
        {
            Ok(())
        } else {
            Err(unverified())
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Asset {
    id: u64,
    url: String,
    browser_download_url: String,
    name: String,
    state: String,
    size: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct ReleaseAssets {
    id: u64,
    manifest: Asset,
    archive: Asset,
}

#[derive(Deserialize)]
struct Commit {
    sha: String,
}

pub(super) trait Api {
    fn get(
        &self,
        path: &str,
        accept: &'static str,
        max: usize,
        deadline: Deadline,
    ) -> Outcome<Vec<u8>>;
}

pub(super) struct Github {
    gh: PathBuf,
    home: PathBuf,
}

impl Github {
    pub(super) fn open(home: &Path) -> Outcome<Self> {
        let cwd = std::env::current_dir()?.canonicalize()?;
        let mut tools =
            process::Tools::new(Some(cwd.as_path()).filter(|p| p.parent().is_some() && *p != home));
        let gh = release_asc::trusted_tool(&mut tools, "gh", "update_gh_unavailable")?;
        Ok(Self {
            gh: gh.to_owned(),
            home: home.to_owned(),
        })
    }
}

impl Api for Github {
    fn get(
        &self,
        path: &str,
        accept: &'static str,
        max: usize,
        deadline: Deadline,
    ) -> Outcome<Vec<u8>> {
        let mut cmd = Command::new(&self.gh);
        cmd.env_clear()
            .current_dir(process::EMPTY)
            .env("PATH", process::SYSTEM_PATH)
            .env("HOME", &self.home)
            .env("LC_ALL", "C")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
            .args([
                "api",
                "--hostname",
                "github.com",
                "--method",
                "GET",
                "-H",
                accept,
                path,
            ]);
        let out = operation::capture(cmd, deadline.capped(Duration::from_secs(90)), max)?;
        if !out.status.success() || out.truncated {
            return Err(Failed::blocked(
                "update_release_read_failed",
                "The bounded GitHub release read failed. Use trusted gh with approved access to the exact GitHub repository; no release was selected or installed.",
            ));
        }
        profile::http();
        Ok(out.stdout)
    }
}

fn metadata<T: DeserializeOwned>(api: &impl Api, endpoint: &str, deadline: Deadline) -> Outcome<T> {
    let bytes = api.get(
        endpoint,
        "Accept: application/vnd.github+json",
        MAX_RELEASE_METADATA,
        deadline,
    )?;
    serde_json::from_slice(&bytes).map_err(|_| unverified())
}

fn download(api: &impl Api, asset: &Asset, digest: &str, deadline: Deadline) -> Outcome<Vec<u8>> {
    let endpoint = format!("repos/{REPOSITORY}/releases/assets/{}", asset.id);
    let bytes = api.get(
        &endpoint,
        "Accept: application/octet-stream",
        asset.size as usize,
        deadline,
    )?;
    if bytes.len() as u64 != asset.size || plan::hash(&bytes) != digest {
        return Err(Failed::blocked(
            "update_bad_checksum",
            "The release asset is partial or its SHA-256 does not match the pinned proof.",
        ));
    }
    Ok(bytes)
}

pub(super) fn resolve(
    api: &impl Api,
    pin: &Pin,
    target: &str,
    deadline: Deadline,
) -> Outcome<ReleaseProof> {
    let release = release(api, &pin.tag, deadline)?;
    let manifest_asset = release.asset(&pin.tag, MANIFEST, MAX_MANIFEST)?;
    let bytes = download(api, &manifest_asset, &pin.manifest_sha256, deadline)?;
    let mut manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| unverified())?;
    if manifest.schema_version != 1
        || manifest.repository != REPOSITORY
        || manifest.tag != pin.tag
        || manifest.version != pin.tag[1..]
        || !hex(&manifest.revision, 40)
        || manifest.revision.bytes().all(|byte| byte == b'0')
        || !(1..=2).contains(&manifest.artifacts.len())
        || !manifest
            .artifacts
            .iter()
            .all(|artifact| artifact.valid(&pin.tag))
        || (manifest.artifacts.len() == 2
            && manifest.artifacts[0].target == manifest.artifacts[1].target)
    {
        return Err(unverified());
    }
    let i = manifest
        .artifacts
        .iter()
        .position(|artifact| artifact.target == target)
        .ok_or_else(|| {
            Failed::blocked(
                "update_platform_unavailable",
                "The trusted release has no unique artifact for the native macOS target.",
            )
        })?;
    let artifact = manifest.artifacts.swap_remove(i);
    let archive = release.asset(&pin.tag, &artifact.archive, MAX_ARCHIVE)?;
    if archive.id == manifest_asset.id || revision(api, &pin.tag, deadline)? != manifest.revision {
        return Err(unverified());
    }
    Ok(ReleaseProof {
        repository: REPOSITORY.into(),
        pin: pin.clone(),
        commit: manifest.revision,
        release: ReleaseAssets {
            id: release.id,
            manifest: manifest_asset,
            archive,
        },
        artifact,
    })
}

fn release(api: &impl Api, tag: &str, deadline: Deadline) -> Outcome<Release> {
    let endpoint = format!("repos/{REPOSITORY}/releases/tags/{tag}");
    let release: Release = metadata(api, &endpoint, deadline)?;
    release.exact(tag)?;
    Ok(release)
}

fn revision(api: &impl Api, tag: &str, deadline: Deadline) -> Outcome<String> {
    let commit: Commit = metadata(api, &format!("repos/{REPOSITORY}/commits/{tag}"), deadline)?;
    Ok(commit.sha)
}

pub(super) fn recheck(api: &impl Api, proof: &ReleaseProof, deadline: Deadline) -> Outcome {
    let tag = &proof.pin.tag;
    let current = release(api, tag, deadline)?;
    if current.id != proof.release.id
        || current.asset(tag, MANIFEST, MAX_MANIFEST)? != proof.release.manifest
        || current.asset(tag, &proof.artifact.archive, MAX_ARCHIVE)? != proof.release.archive
        || revision(api, tag, deadline)? != proof.commit
    {
        return Err(plan::stale());
    }
    Ok(())
}

pub(super) fn stage(
    api: &impl Api,
    proof: &ReleaseProof,
    output: &mut impl Write,
    deadline: Deadline,
) -> Outcome {
    let bytes = download(
        api,
        &proof.release.archive,
        &proof.artifact.archive_sha256,
        deadline,
    )?;
    unzip(bytes, &proof.artifact.binary_sha256, output, deadline)
}

fn unzip(bytes: Vec<u8>, digest: &str, output: &mut impl Write, deadline: Deadline) -> Outcome {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| unverified())?;
    if zip.len() != 1 {
        return Err(unverified());
    }
    let mut binary = zip.by_index(0).map_err(|_| unverified())?;
    let size = binary.size();
    if binary.name_raw() != b"biner"
        || binary.unix_mode() != Some(0o100755)
        || !(32..=MAX_BINARY).contains(&size)
    {
        return Err(unverified());
    }
    let mut hash = Sha256::new();
    let mut received = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        deadline.left()?;
        let n = binary.read(&mut buffer).map_err(|_| unverified())?;
        if n == 0 {
            break;
        }
        received += n as u64;
        if received > size {
            return Err(unverified());
        }
        hash.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
    }
    if received != size || crate::archive_fs::hex(&hash.finalize()) != digest {
        return Err(Failed::blocked(
            "update_bad_checksum",
            "The staged executable does not match the owner-pinned manifest.",
        ));
    }
    Ok(())
}

pub(super) fn unverified() -> Failed {
    Failed::blocked(
        "update_release_unverified",
        "The exact repository, stable release, commit, manifest or archive could not be verified. No executable was approved from this evidence.",
    )
}
