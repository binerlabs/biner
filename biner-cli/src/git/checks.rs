use super::{Context, GitReport, REPOSITORY, repo, unavailable};
use crate::{
    archive_fs,
    operation::{self, Deadline, Failed, Outcome},
    plan, process,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

const STEPS: [(&str, &[&str]); 4] = [
    ("format", &["fmt", "--all", "--", "--check"]),
    (
        "lint",
        &[
            "clippy",
            "--offline",
            "--locked",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
    ),
    ("test", &["test", "--offline", "--locked"]),
    ("build", &["build", "--offline", "--locked", "--release"]),
];
const MANIFEST: &str = "biner-manifest.json";
const SUMS: &str = "SHA256SUMS";
const PROVENANCE: &str = "biner-provenance.json";
const DEPLOYMENT_TARGET: &str = "11.0";
const MAX_BIN: u64 = 128 * 1024 * 1024;

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Asset {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
struct Artifact {
    target: String,
    archive: String,
    archive_sha256: String,
    binary_sha256: String,
    capability_schema_version: u64,
    capability_revision: u64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub(super) struct Receipt {
    schema_version: u8,
    revision: String,
    version: String,
    toolchain: String,
    steps: Vec<String>,
    bundle: String,
    pub assets: Vec<Asset>,
    artifact: Artifact,
}

fn proof_missing() -> Failed {
    unavailable(
        "git_check_proof_missing",
        "Run git check for this exact reviewed commit using the native release toolchain. Local proof is not evidence that GitHub checks passed.",
    )
}

fn tools_unverified() -> Failed {
    unavailable(
        "git_toolchain_unverified",
        "Use an installed trusted native macOS Rust toolchain with Cargo, Clippy, rustfmt, Apple command-line tools and the locked crates already cached. No tool or dependency was installed.",
    )
}

struct Runner {
    cargo: PathBuf,
    rustc: PathBuf,
    home: PathBuf,
    path: OsString,
    target: &'static str,
}

fn launcher(root: &Path, home: &Path, name: &str) -> Outcome<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .chain([home.join(".cargo/bin")])
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| dir.canonicalize().ok())
        .filter(|dir| !dir.starts_with(root) && crate::release_asc::trusted(dir))
        .find_map(|dir| {
            let invocation = dir.join(name);
            let executable = invocation.canonicalize().ok()?;
            (!executable.starts_with(root)
                && crate::release_asc::trusted(&executable)
                && process::executable(&executable))
            .then_some(invocation)
        })
        .ok_or_else(tools_unverified)
}

fn target() -> Outcome<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("macos", "x86_64") => Ok("x86_64-apple-darwin"),
        _ => Err(tools_unverified()),
    }
}

impl Runner {
    fn resolve(ctx: &Context<'_>) -> Outcome<Self> {
        let target = target()?;
        let home = ctx.host.home.clone();
        let cargo = launcher(&ctx.repo.root, &home, "cargo")?;
        let rustc = launcher(&ctx.repo.root, &home, "rustc")?;
        let rustfmt = launcher(&ctx.repo.root, &home, "rustfmt")?;
        let clippy = launcher(&ctx.repo.root, &home, "cargo-clippy")?;
        let mut dirs = Vec::with_capacity(8);
        for dir in [&cargo, &rustc, &rustfmt, &clippy]
            .into_iter()
            .filter_map(|p| p.parent())
        {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        let path = std::env::join_paths(
            dirs.into_iter()
                .map(Path::to_owned)
                .chain(std::env::split_paths(process::SYSTEM_PATH)),
        )
        .map_err(|_| tools_unverified())?;
        Ok(Self {
            cargo,
            rustc,
            home,
            path,
            target,
        })
    }

    fn command(&self, exe: &Path, cwd: &Path, stage: &Path) -> Command {
        let mut cmd = Command::new(exe);
        cmd.env_clear()
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("PATH", &self.path)
            .env("LC_ALL", "C")
            .env("CI", "true")
            .env("NO_COLOR", "1")
            .env("RUSTUP_AUTO_INSTALL", "0")
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TERM_COLOR", "never")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("MACOSX_DEPLOYMENT_TARGET", DEPLOYMENT_TARGET)
            .env("RUSTC", &self.rustc)
            .env("CARGO_HOME", stage.join("cargo-home"))
            .env("CARGO_TARGET_DIR", stage.join("target"));
        cmd
    }

    fn toolchain(&self, cwd: &Path, stage: &Path, d: Deadline) -> Outcome<Value> {
        let _phase = crate::profile::phase("git.check.toolchain");
        let cargo = probe(self.command(&self.cargo, cwd, stage), &["-vV"], d)?;
        let rustc = probe(self.command(&self.rustc, cwd, stage), &["-vV"], d)?;
        let host = format!("host: {}", self.target);
        if !rustc.lines().any(|line| line == host) || !cargo.lines().any(|line| line == host) {
            return Err(tools_unverified());
        }
        let rustfmt = probe(
            self.command(&self.cargo, cwd, stage),
            &["fmt", "--version"],
            d,
        )?;
        let clippy = probe(
            self.command(&self.cargo, cwd, stage),
            &["clippy", "--version"],
            d,
        )?;
        let sdk = probe(
            self.command(Path::new("/usr/bin/xcrun"), cwd, stage),
            &["--sdk", "macosx", "--show-sdk-version"],
            d,
        )?;
        let developer = probe(
            self.command(Path::new("/usr/bin/xcode-select"), cwd, stage),
            &["--print-path"],
            d,
        )?;
        let linker = Path::new(&developer).join("usr/bin/ld");
        let fallback = Path::new("/usr/bin/ld");
        let linker = if linker.is_file() {
            linker.as_path()
        } else {
            fallback
        };
        // Local reuse includes resolved inputs as well as reported versions;
        // the published sidecar contains neither tool paths nor inode data.
        let file_facts = |p: &Path| -> Outcome<_> {
            let m = p.metadata()?;
            Ok((m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
        };
        Ok(json!({
            "provenance": {"cargo": cargo, "rustc": rustc, "rustfmt": rustfmt, "clippy": clippy, "macos_sdk": sdk, "target": self.target, "macosx_deployment_target": DEPLOYMENT_TARGET},
            "local": {"developer": developer, "linker": file_facts(linker)?, "cargo": file_facts(&self.cargo)?, "rustc": file_facts(&self.rustc)?},
        }))
    }
}

fn probe(mut cmd: Command, args: &[&str], d: Deadline) -> Outcome<String> {
    cmd.args(args);
    let o = operation::capture(cmd, d, 16 * 1024)?;
    let raw = std::str::from_utf8(&o.stdout)
        .map_err(|_| tools_unverified())?
        .trim();
    if !o.status.success()
        || o.truncated
        || raw.is_empty()
        || raw.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err(tools_unverified());
    }
    Ok(raw.to_owned())
}

fn private_stage(ctx: &Context<'_>) -> Outcome<PathBuf> {
    plan::dir(ctx.host, &ctx.repo.root, "git-check")
}

fn receipt_path(base: &Path, revision: &str) -> PathBuf {
    base.join(format!("{revision}.json"))
}

fn load(base: &Path, revision: &str, version: &str, d: Deadline) -> Outcome<Receipt> {
    let receipt: Receipt =
        operation::read_receipt(&receipt_path(base, revision)).map_err(|_| proof_missing())?;
    let safe_bundle_name = receipt
        .bundle
        .strip_prefix("bundle-")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()));
    if receipt.schema_version != 1
        || receipt.revision != revision
        || receipt.version != version
        || receipt
            .steps
            .iter()
            .map(String::as_str)
            .ne(STEPS.iter().map(|(name, _)| *name))
        || !safe_bundle_name
        || receipt.artifact.target != target()?
    {
        return Err(proof_missing());
    }
    let expected_archive = format!("biner-v{version}-{}.zip", receipt.artifact.target);
    let mut names: Vec<_> = receipt.assets.iter().map(|a| a.name.as_str()).collect();
    names.sort_unstable();
    if names != [SUMS, MANIFEST, PROVENANCE, &expected_archive]
        || receipt.artifact.archive != expected_archive
    {
        return Err(proof_missing());
    }
    let bundle = base.join(&receipt.bundle);
    operation::owned_path(base, &bundle, true).map_err(|_| proof_missing())?;
    for asset in &receipt.assets {
        let path = bundle.join(&asset.name);
        if operation::owned_path(base, &path, false).is_err()
            || fs::metadata(&path)?.len() != asset.size
            || archive_fs::digest_file(&path, d)? != asset.sha256
        {
            return Err(proof_missing());
        }
    }
    Ok(receipt)
}

pub(super) fn release_proof(
    ctx: &Context<'_>,
    revision: &str,
    version: &str,
) -> Outcome<(Receipt, PathBuf)> {
    let _phase = crate::profile::phase("git.release.local_proof");
    let base = private_stage(ctx)?;
    let proof = load(&base, revision, version, ctx.deadline)?;
    let base = base.join(&proof.bundle);
    Ok((proof, base))
}

pub(super) fn stage_release_assets(
    receipt: &Receipt,
    source: &Path,
    destination: &Path,
    d: Deadline,
) -> Outcome<Vec<PathBuf>> {
    receipt
        .assets
        .iter()
        .map(|asset| {
            let path = destination.join(&asset.name);
            fs::copy(source.join(&asset.name), &path)?;
            if fs::metadata(&path)?.len() != asset.size
                || archive_fs::digest_file(&path, d)? != asset.sha256
            {
                return Err(proof_missing());
            }
            Ok(path)
        })
        .collect()
}

fn link_cargo_cache(stage: &Path, home: &Path) -> Outcome {
    let from = home.join(".cargo");
    let into = stage.join("cargo-home");
    crate::build::directory(&into, 0o077)?;
    for name in ["registry", "git"] {
        let path = from.join(name);
        if path.symlink_metadata().is_ok() {
            if !path.is_dir() || !crate::release_asc::trusted(&path) {
                return Err(tools_unverified());
            }
            symlink(path, into.join(name))?;
        }
    }
    Ok(())
}

fn describe(report: &mut GitReport, receipt: &Receipt, base: &Path, reused: bool) {
    report.result["check"] =
        json!({"proof":receipt,"reused":reused,"github_required_checks":"not_observed"});
    report.text.push(
        if reused {
            "Exact local check proof reused; GitHub checks not observed."
        } else {
            "Local format, lint, tests and release build passed; GitHub checks not observed."
        }
        .into(),
    );
    report.artifact(
        "local_check_receipt",
        &receipt_path(base, &receipt.revision),
    );
    for asset in &receipt.assets {
        report.artifact(
            "local_release_asset",
            &base.join(&receipt.bundle).join(&asset.name),
        );
    }
}

pub(super) fn run(ctx: &Context<'_>, r: &mut GitReport, reviewed: &str, reuse: bool) -> Outcome {
    let d = ctx.deadline;
    let initial = &ctx.status;
    if initial.dirty {
        return Err(repo::clean_required());
    }
    if initial.head != reviewed {
        return Err(unavailable(
            "git_check_unreviewed",
            "Review the exact current commit before explicitly authorizing its build scripts and tests.",
        ));
    }
    let _lock = plan::lock(ctx.host, &ctx.repo.root)?;
    let runner = Runner::resolve(ctx)?;
    let base = private_stage(ctx)?;
    let stage = tempfile::Builder::new()
        .prefix("check-")
        .tempdir_in(&base)?;
    let source = ctx.repo.snapshot(stage.path(), reviewed, true, d)?;
    let crate_root = source.join("biner-cli");
    link_cargo_cache(stage.path(), &runner.home)?;
    let toolchain = runner.toolchain(&crate_root, stage.path(), d)?;
    let fingerprint = plan::digest(&json!({"toolchain":toolchain,"steps":STEPS,"schema":1}))?;
    if reuse {
        let existing = load(&base, reviewed, &initial.package_version, d)
            .ok()
            .filter(|p| p.toolchain == fingerprint);
        crate::profile::cache(existing.is_some());
        if let Some(receipt) = existing {
            fresh(ctx, reviewed)?;
            r.stage = "check_reused";
            describe(r, &receipt, &base, true);
            return Ok(());
        }
    }
    let mut steps = Vec::with_capacity(STEPS.len());
    for (name, args) in STEPS {
        let _phase = crate::profile::phase(match name {
            "format" => "git.check.format",
            "lint" => "git.check.lint",
            "test" => "git.check.test",
            _ => "git.check.build",
        });
        r.stage = name;
        let mut command = runner.command(&runner.cargo, &crate_root, stage.path());
        command.args(args);
        let o = operation::capture(command, d, 0)?;
        if !o.status.success() {
            return Err(Failed::new(
                "git_local_check_failed",
                format!(
                    "The local {name} gate failed (exit {}). Inspect it in the reviewed checkout with the corresponding offline Cargo command; tool output was not retained.",
                    o.status
                        .code()
                        .map_or_else(|| "signal".into(), |c| c.to_string())
                ),
            ));
        }
        steps.push(name.to_owned());
        r.result["completed_checks"] = json!(steps);
    }
    r.stage = "release_assets";
    let _phase = crate::profile::phase("git.check.artifacts");
    let bundle = tempfile::Builder::new()
        .prefix("bundle-")
        .tempdir_in(&base)?;
    let binary = stage.path().join("target/release/biner");
    let (artifact, assets) = create_assets(
        &runner,
        stage.path(),
        &binary,
        bundle.path(),
        initial,
        &toolchain["provenance"],
        d,
    )?;
    fresh(ctx, reviewed)?;
    let receipt = Receipt {
        schema_version: 1,
        revision: initial.head.clone(),
        version: initial.package_version.clone(),
        toolchain: fingerprint,
        steps,
        bundle: bundle
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        assets,
        artifact,
    };
    operation::save_receipt(&receipt_path(&base, reviewed), &receipt)?;
    let _ = bundle.keep();
    describe(r, &receipt, &base, false);
    r.stage = "check_complete";
    Ok(())
}

fn fresh(ctx: &Context<'_>, reviewed: &str) -> Outcome {
    let after = ctx.repo.status(ctx.deadline)?;
    if after.head != reviewed || after.dirty {
        return Err(plan::stale());
    }
    Ok(())
}

// Cargo can hard-link its output to deps/biner-<hash>. Only accept that
// second name inside this private, freshly built stage, never a third link.
fn cargo_product(stage: &Path, binary: &Path, d: Deadline) -> Outcome {
    let parent = binary.parent().ok_or_else(proof_missing)?;
    operation::owned_path(stage, parent, true)?;
    let m = binary.symlink_metadata()?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o6022 != 0
        || m.mode() & 0o111 == 0
        || m.len() == 0
        || m.len() > MAX_BIN
    {
        return Err(proof_missing());
    }
    if m.nlink() == 1 {
        return Ok(());
    }
    if m.nlink() == 2 {
        let deps = parent.join("deps");
        operation::owned_path(stage, &deps, true)?;
        for item in fs::read_dir(deps)? {
            d.left()?;
            let item = item?;
            let name = item.file_name();
            if let Some(suffix) = name.to_str().and_then(|s| s.strip_prefix("biner-"))
                && !suffix.is_empty()
                && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            {
                let alias = item.metadata()?;
                if (alias.dev(), alias.ino()) == (m.dev(), m.ino()) {
                    return Ok(());
                }
            }
        }
    }
    Err(proof_missing())
}

#[test]
fn only_cargos_private_executable_alias_is_accepted() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let stage = tmp.path();
    let dir = stage.join("target/release");
    let binary = dir.join("biner");
    let deps = dir.join("deps");
    fs::create_dir_all(&deps).unwrap();
    fs::write(&binary, b"fixture").unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    let deadline = Deadline(std::time::Instant::now() + std::time::Duration::from_secs(3));
    let alias = deps.join("biner-ffeef1");
    fs::hard_link(&binary, &alias).unwrap();
    cargo_product(stage, &binary, deadline).unwrap();
    fs::hard_link(&binary, stage.join("unexpected")).unwrap();
    assert!(cargo_product(stage, &binary, deadline).is_err());
    fs::remove_file(alias).unwrap();
    assert!(cargo_product(stage, &binary, deadline).is_err());
}

fn create_assets(
    runner: &Runner,
    stage: &Path,
    binary: &Path,
    dest: &Path,
    status: &repo::Status,
    toolchain: &Value,
    d: Deadline,
) -> Outcome<(Artifact, Vec<Asset>)> {
    cargo_product(stage, binary, d)?;
    let mut cmd = runner.command(binary, dest, stage);
    cmd.args(["capabilities", "--json"]);
    let out = operation::capture(cmd, d, 1024 * 1024)?;
    let info: Value = operation::json(
        &out,
        "git_binary_identity",
        "The built binary did not report usable capabilities identity.",
    )?;
    let (schema, revision) = identity(&info["identity"], status, runner.target)?;
    let archive = format!("biner-v{}-{}.zip", status.package_version, runner.target);
    let archive_path = dest.join(&archive);
    let binary_sha256 = write_zip(&archive_path, binary, d)?;
    let artifact = Artifact {
        target: runner.target.into(),
        archive,
        archive_sha256: archive_fs::digest_file(&archive_path, d)?,
        binary_sha256,
        capability_schema_version: schema,
        capability_revision: revision,
    };
    write_json(
        &dest.join(MANIFEST),
        &json!({"schema_version":1,"repository":REPOSITORY,"tag":format!("v{}", status.package_version),"version":status.package_version,"revision":status.head,"artifacts":[artifact]}),
    )?;
    write_json(
        &dest.join(PROVENANCE),
        &json!({"schema_version":1,"repository":REPOSITORY,"revision":status.head,"version":status.package_version,"build_type":"release","clean_source":true,"checks":STEPS.iter().map(|(name, _)| *name).collect::<Vec<_>>(),"toolchain":toolchain,"compatibility":"Native macOS CLI executable. iOS operations additionally require the supported Xcode, simulator runtime and command-specific tools."}),
    )?;
    let mut sums = File::create_new(dest.join(SUMS))?;
    let mut assets = Vec::with_capacity(4);
    for name in [MANIFEST, PROVENANCE, artifact.archive.as_str()] {
        let asset = asset(dest, name, d)?;
        writeln!(sums, "{}  {}", asset.sha256, asset.name)?;
        assets.push(asset);
    }
    sums.flush()?;
    assets.push(asset(dest, SUMS, d)?);
    Ok((artifact, assets))
}

fn asset(dir: &Path, name: &str, d: Deadline) -> Outcome<Asset> {
    let path = dir.join(name);
    Ok(Asset {
        name: name.into(),
        sha256: archive_fs::digest_file(&path, d)?,
        size: fs::metadata(path)?.len(),
    })
}

pub(super) fn identity(value: &Value, status: &repo::Status, target: &str) -> Outcome<(u64, u64)> {
    if value["version"] != status.package_version
        || value["revision"] != status.head
        || value["target"] != target
        || value["dirty"] != false
        || value["build_type"] != "release"
    {
        return Err(proof_missing());
    }
    match (
        value["schema_version"].as_u64(),
        value["capability_revision"].as_u64(),
    ) {
        (Some(s), Some(r)) if s > 0 && r > 0 => Ok((s, r)),
        _ => Err(proof_missing()),
    }
}

fn write_json(path: &Path, value: &Value) -> Outcome {
    let mut f = File::create_new(path)?;
    serde_json::to_writer_pretty(&mut f, value).map_err(|_| proof_missing())?;
    f.write_all(b"\n")?;
    Ok(())
}

pub(super) fn write_zip(path: &Path, binary: &Path, d: Deadline) -> Outcome<String> {
    let mut zip = zip::ZipWriter::new(File::create_new(path)?);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o755);
    zip.start_file("biner", options)
        .map_err(|_| proof_missing())?;
    let mut binary = File::open(binary)?;
    let mut sha = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut remaining = MAX_BIN;
    loop {
        d.left()?;
        let n = binary.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        remaining = remaining.checked_sub(n as u64).ok_or_else(proof_missing)?;
        zip.write_all(&buffer[..n])?;
        sha.update(&buffer[..n]);
    }
    zip.finish().map_err(|_| proof_missing())?;
    Ok(archive_fs::hex(&sha.finalize()))
}
