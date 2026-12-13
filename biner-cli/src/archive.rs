use crate::{
    archive_fs,
    build::{self, BuildHost, BuildReport, Xcode},
    build_process,
    build_report::Evidence,
    config::{self, DistributionSelection},
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    process,
    run::{mach_platform, single_component},
    runtime,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions, Permissions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) const RELEASE_CACHE: &str = "release-v1";
pub(crate) const RECEIPT: &str = "archive-receipt.json";
const ARCHIVE: &str = "App.xcarchive";
const DESTINATION: &str = "generic/platform=iOS";

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    pub identity: Option<Identity>,
    pub source_lineage: Option<String>,
    archive_sha256: Option<String>,
    archive_signing: Option<Signing>,
    ipa_sha256: Option<String>,
    ipa_signing: Option<Signing>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Identity {
    pub bundle_id: String,
    pub version: String,
    pub build_number: String,
    pub platform: Platform,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Platform {
    #[serde(rename = "IOS")]
    Ios,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Signing {
    Development,
    Distribution,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Binding {
    pub project: PathBuf,
    pub xcode_bundle: PathBuf,
    pub target: String,
    pub scheme: String,
    pub configuration: String,
    pub team: String,
    pub asc_app_id: Option<String>,
    pub asc_disabled: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub schema_version: u8,
    created_at_unix: u64,
    pub binding: Binding,
    pub identity: Identity,
    pub archive_sha256: String,
    archive_signing: Signing,
    pub ipa: Option<Ipa>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_lineage: Option<crate::lineage::Lineage>,
}

impl Receipt {
    /// Validate local metadata only. This does not read or verify the artifact.
    pub(crate) fn matches_upload(&self, identity: &Identity, app: &str) -> bool {
        use std::path::Component;

        let b = &self.binding;
        let literal = |s: &str| !s.is_empty() && s.trim() == s && !s.chars().any(char::is_control);
        let canonical_syntax = |p: &Path| {
            p.is_absolute()
                && p.components().collect::<PathBuf>().as_os_str() == p.as_os_str()
                && !p.components().any(|c| matches!(c, Component::ParentDir))
        };
        self.schema_version == 1
            && self.created_at_unix > 0
            && self.identity == *identity
            && identity.bundle_id.contains('.')
            && identity.bundle_id.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
            && canonical_syntax(&b.project)
            && canonical_syntax(&b.xcode_bundle)
            && b.xcode_bundle.starts_with(&b.project)
            && b.xcode_bundle != b.project
            && b.xcode_bundle
                .extension()
                .is_some_and(|ext| ext == "xcodeproj" || ext == "xcworkspace")
            && literal(&b.target)
            && literal(&b.scheme)
            && b.configuration == "Release"
            && b.team.len() == 10
            && b.team
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && !b.asc_disabled
            && b.asc_app_id.as_deref().is_none_or(|id| id == app)
            && self.ipa.as_ref().is_some_and(|ipa| {
                let path = &ipa.relative_path;
                if path.components().collect::<PathBuf>().as_os_str() != path.as_os_str() {
                    return false;
                }
                let mut parts = path.components();
                matches!((parts.next(), parts.next(), parts.next(), parts.next()),
                    (Some(Component::Normal(export)), Some(Component::Normal(output)), Some(Component::Normal(file)), None)
                        if export.to_str().and_then(|s| s.strip_prefix("export-"))
                            .is_some_and(|s| s.len() == 6 && s.bytes().all(|c| c.is_ascii_alphanumeric()))
                            && output == "output"
                            && Path::new(file).extension().is_some_and(|ext| ext == "ipa"))
            })
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Ipa {
    pub relative_path: PathBuf,
    pub sha256: String,
}

pub(crate) struct Context<'a> {
    pub host: &'a BuildHost,
    pub root: PathBuf,
    pub selected: DistributionSelection,
    xcode: Xcode,
    pub deadline: Deadline,
}

impl<'a> Context<'a> {
    pub fn resolve<T: Serialize>(
        host: &'a BuildHost,
        explicit: Option<&Path>,
        initialize: bool,
        report: &mut Report<T>,
        deadline: Deadline,
    ) -> Outcome<Self> {
        let (root, bundle) = config::build_scope(explicit, &host.cwd, &host.home)
            .map_err(|reason| Failed::new("invalid_project", reason))?;
        report.project_path = Some(build::path_text(&root));
        let selected =
            config::resolve_distribution(&root, bundle.as_deref(), &host.home, initialize, |p| {
                host.plist(p)
            })
            .map_err(|reason| Failed::blocked("release_project_unverified", reason))?;
        let xcode = host.xcode_for(&root, "iPhoneOS").ok_or_else(|| {
            Failed::blocked(
                "xcode_unavailable",
                "Select a trusted full Xcode with an iOS device SDK.",
            )
        })?;
        Ok(Self {
            host,
            root,
            selected,
            xcode,
            deadline,
        })
    }

    fn command(&self) -> Command {
        let mut cmd = self.xcode.project_command(
            &self.host.home,
            self.selected.kind,
            &self.selected.bundle,
            &self.selected.scheme,
        );
        cmd.args(["-configuration", "Release", "-destination", DESTINATION]);
        cmd
    }

    fn tool(&self, name: &str) -> Command {
        let mut cmd = build_process::command(
            &self.host.xcrun,
            &self.xcode.developer,
            Path::new(process::EMPTY),
        );
        cmd.arg(name);
        cmd
    }

    fn binding(&self) -> Binding {
        Binding {
            project: self.root.clone(),
            xcode_bundle: self.selected.bundle.clone(),
            target: self.selected.app_target.clone(),
            scheme: self.selected.scheme.clone(),
            configuration: "Release".into(),
            team: self.selected.team.clone(),
            asc_app_id: self.selected.asc_app_id.clone(),
            asc_disabled: self.selected.asc_disabled,
        }
    }

    fn xcode_build<T: Serialize + Default>(
        &self,
        cmd: Command,
        attempt: &Path,
        derived: &Path,
        log_name: &'static str,
        report: &mut Report<T>,
    ) -> Outcome {
        let path = attempt.join(log_name);
        let log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        build::private_file(&log)?;
        report.artifact("xcode_release_log", &path);
        let mut evidence = Evidence::new(
            &self.selected.app_target,
            &self.selected.app_project,
            derived,
        );
        let native = build_process::execute(cmd, self.deadline.left()?, log, &mut evidence);
        let mut recorded = BuildReport::new();
        recorded.record(evidence);
        for pin in self.selected.private_pins.iter().flatten() {
            recorded.redact_destination(pin);
        }
        for row in &mut recorded.diagnostics {
            row.map_text(|text| redact_signing(text, &self.selected.team));
        }
        report.logs_truncated |= recorded.log_truncated;
        report.diagnostics_truncated |= recorded.diagnostics_truncated
            || report.diagnostics.len() + recorded.diagnostics.len() > 100;
        report.diagnostics.extend(
            recorded
                .diagnostics
                .into_iter()
                .take(100 - report.diagnostics.len()),
        );
        if let Some(code) = native.failure {
            return Err((
                code,
                "Xcode distribution operation did not complete safely.".into(),
            )
                .into());
        }
        if !native.status.is_some_and(|s| s.success()) {
            return Err(Failed::new(
                "xcode_distribution_failed",
                "Check the private Xcode log for the signing, provisioning, compilation or export error. Biner did not update provisioning.",
            ));
        }
        Ok(())
    }
}

pub(crate) fn run(common: Common, export: bool) -> u8 {
    Report::<ResultFields>::perform("archive", &common, |report, deadline| {
        let host = runtime::system_host()?;
        execute(
            &host,
            common.project.as_deref(),
            export,
            true,
            report,
            deadline,
        )
        .map(|_| ())
    })
}

pub(crate) fn execute(
    host: &BuildHost,
    project: Option<&Path>,
    export: bool,
    initialize: bool,
    report: &mut Report<ResultFields>,
    deadline: Deadline,
) -> Outcome<PathBuf> {
    let ctx = Context::resolve(host, project, initialize, report, deadline)?;
    let _ = crate::lineage::repair_xcode_shared(&ctx.root);
    let before = match crate::lineage::fingerprint(&ctx.root, deadline) {
        Ok(lineage) => Some(lineage),
        Err(_) if initialize => None,
        Err(error) => return Err(error),
    };
    let release_cache = build::private_cache(&host.home, &ctx.root)?.join(RELEASE_CACHE);
    build::directory(&release_cache, 0o077)?;
    let attempt = private_attempt(&release_cache, "attempt-")?.keep();
    let derived = attempt.join("DerivedData");
    build::directory(&derived, 0o077)?;
    report.stage = "release_settings";
    let expected = effective_settings(&ctx, &derived)?;
    report.result.identity = Some(expected.clone());
    let archive = attempt.join(ARCHIVE);
    let mut cmd = ctx.command();
    cmd.arg("-derivedDataPath")
        .arg(&derived)
        .arg("-archivePath")
        .arg(&archive)
        .arg("archive");
    report.stage = "archiving";
    ctx.xcode_build(cmd, &attempt, &derived, "archive.log", report)?;
    report.stage = "archive_verification";
    let archive_signing = inspect_archive(&ctx, &attempt, &archive, &expected)?;
    let archive_sha256 = archive_fs::digest_tree(&archive, deadline)?;
    let source_lineage = before.filter(|first| {
        crate::lineage::fingerprint(&ctx.root, deadline).is_ok_and(|second| first == &second)
    });
    report.result.source_lineage = source_lineage
        .as_ref()
        .map(|l| format!("sha256:{}", l.sha256));
    if source_lineage.is_none() {
        report.text.push(
            "Source lineage is unavailable or changed; automatic QA binding is blocked.".into(),
        )
    }
    let mut receipt = Receipt {
        schema_version: 1,
        created_at_unix: operation::now(),
        binding: ctx.binding(),
        source_lineage,
        identity: expected,
        archive_sha256,
        archive_signing,
        ipa: None,
    };
    operation::save_receipt(&attempt.join(RECEIPT), &receipt)?;
    report.artifact("xcarchive", &archive);
    report.artifact("archive_receipt", &attempt.join(RECEIPT));
    report.result.archive_signing = Some(archive_signing);
    report.result.archive_sha256 = Some(receipt.archive_sha256.clone());
    report.stage = "archived";
    if export {
        report.stage = "exporting";
        let ipa = export_ipa(&ctx, &attempt, &archive, &mut receipt, report)?;
        report.result.ipa_sha256 = Some(ipa.sha256);
        report.result.ipa_signing = Some(Signing::Distribution);
        report.stage = "exported";
    }
    Ok(archive)
}

fn private_attempt(parent: &Path, prefix: &str) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(prefix)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)
}

#[derive(Deserialize)]
struct SettingsRow {
    target: Option<String>,
    #[serde(rename = "buildSettings")]
    settings: Value,
}

fn effective_settings(ctx: &Context<'_>, derived: &Path) -> Outcome<Identity> {
    let mut cmd = ctx.command();
    cmd.arg("-derivedDataPath")
        .arg(derived)
        .args(["-showBuildSettings", "-json", "archive"]);
    let rows: Vec<SettingsRow> = operation::json(
        &operation::capture(cmd, ctx.deadline, 4 * 1024 * 1024)?,
        "release_settings_unverified",
        "Could not read complete effective Xcode Release device settings.",
    )?;
    validate_settings(rows, &ctx.selected)
}

fn validate_settings(
    rows: Vec<SettingsRow>,
    selected: &DistributionSelection,
) -> Outcome<Identity> {
    let invalid = || {
        Failed::blocked(
            "release_settings_conflict",
            "Verify the intended target, bundle identifier, Apple team, signing, version and iPhoneOS Release settings.",
        )
    };
    let mut rows = rows
        .iter()
        .filter(|r| r.target.as_deref() == Some(selected.app_target.as_str()));
    let s = &rows.next().ok_or_else(invalid)?.settings;
    if rows.next().is_some()
        || s["CONFIGURATION"] != "Release"
        || s["PLATFORM_NAME"] != "iphoneos"
        || s["PRODUCT_TYPE"] != "com.apple.product-type.application"
        || s["PRODUCT_BUNDLE_IDENTIFIER"] != selected.bundle_id
        || s["DEVELOPMENT_TEAM"] != selected.team
        || s["CODE_SIGNING_ALLOWED"] != "YES"
        || s["SKIP_INSTALL"] != "NO"
        || s["PROJECT_FILE_PATH"].as_str().map(Path::new) != Some(&selected.app_project)
    {
        return Err(invalid());
    }
    Ok(Identity {
        bundle_id: selected.bundle_id.clone(),
        platform: Platform::Ios,
        version: number(&s["MARKETING_VERSION"]).ok_or_else(invalid)?.into(),
        build_number: number(&s["CURRENT_PROJECT_VERSION"])
            .ok_or_else(invalid)?
            .into(),
    })
}

pub(crate) fn valid_number(s: &str) -> bool {
    s.len() <= 32
        && s.split('.').count() <= 3
        && s.split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn number(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| valid_number(s))
}

pub(crate) fn reopen(ctx: &Context<'_>, supplied: &Path) -> Outcome<(PathBuf, Receipt)> {
    use std::path::Component;
    let archive: PathBuf = ctx.host.cwd.join(supplied).components().collect();
    let base = ctx
        .host
        .home
        .join("Library/Caches/biner")
        .join(RELEASE_CACHE);
    let attempt = archive.parent().ok_or_else(bad_archive)?;
    if supplied.components().any(|c| c == Component::ParentDir)
        || archive.file_name().is_none_or(|name| name != ARCHIVE)
        || attempt.parent() != Some(&base)
        || !attempt
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("attempt-"))
        || archive.canonicalize().ok().as_deref() != Some(&archive)
        || operation::owned_path(&ctx.host.home, attempt, true).is_err()
        || !attempt
            .symlink_metadata()
            .is_ok_and(|m| m.mode() & 0o077 == 0)
    {
        return Err(Failed::new(
            "archive_path_unverified",
            "Pass the exact xcarchive path from a Biner archive report.",
        ));
    }
    let receipt: Receipt =
        operation::read_receipt(&attempt.join(RECEIPT)).map_err(|_| bad_archive())?;
    if receipt.schema_version != 1
        || receipt.binding != ctx.binding()
        || receipt.identity.bundle_id != ctx.selected.bundle_id
        || inspect_archive(ctx, attempt, &archive, &receipt.identity)? != receipt.archive_signing
        || archive_fs::digest_tree(&archive, ctx.deadline)? != receipt.archive_sha256
    {
        return Err(Failed::new(
            "archive_receipt_mismatch",
            "The selected archive, its signing or SHA-256 no longer matches its private receipt and project.",
        ));
    }
    Ok((archive, receipt))
}

fn bad_archive() -> Failed {
    Failed::new(
        "archive_unverified",
        "Archive metadata or its Release iOS app payload does not match the selected bundle, team, version or build.",
    )
}

fn inspect_archive(
    ctx: &Context<'_>,
    base: &Path,
    archive: &Path,
    expected: &Identity,
) -> Outcome<Signing> {
    operation::owned_path(base, archive, true).map_err(|_| bad_archive())?;
    let plist = archive.join("Info.plist");
    operation::owned_path(archive, &plist, false).map_err(|_| bad_archive())?;
    let properties = archive_properties(&plist, ctx.deadline)?;
    let (app, signer) = archive_payload(archive, &properties, expected, &ctx.selected.team)?;
    let (signing, identity) = inspect_app(ctx, archive, &app, expected)?;
    if signer != identity {
        return Err(bad_archive());
    }
    Ok(signing)
}

fn archive_properties(path: &Path, deadline: Deadline) -> Outcome<Value> {
    // Archive CreationDate is a plist date; converting the whole Info.plist to JSON fails.
    operation::json(
        &extract_plist(path, "ApplicationProperties", "json", deadline)?,
        "archive_unverified",
        "The Xcode archive has no readable ApplicationProperties.",
    )
}

pub(crate) fn archive_payload<'a>(
    archive: &Path,
    m: &'a Value,
    expected: &Identity,
    team: &str,
) -> Outcome<(PathBuf, &'a str)> {
    if m["CFBundleIdentifier"] != expected.bundle_id
        || m["CFBundleShortVersionString"] != expected.version
        || m["CFBundleVersion"] != expected.build_number
        || m["Team"] != team
    {
        return Err(bad_archive());
    }
    let applications = archive.join("Products/Applications");
    operation::owned_path(archive, &applications, true).map_err(|_| bad_archive())?;
    let app = archive_fs::unique_payload(&applications, "app", true)?;
    if m["ApplicationPath"].as_str().map(Path::new)
        != Some(
            app.strip_prefix(archive.join("Products"))
                .map_err(|_| bad_archive())?,
        )
    {
        return Err(bad_archive());
    }
    let signer = m["SigningIdentity"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(bad_archive)?;
    Ok((app, signer))
}

fn inspect_app(
    ctx: &Context<'_>,
    base: &Path,
    app: &Path,
    expected: &Identity,
) -> Outcome<(Signing, String)> {
    operation::owned_path(base, app, true).map_err(|_| bad_archive())?;
    let plist = app.join("Info.plist");
    operation::owned_path(app, &plist, false).map_err(|_| bad_archive())?;
    let m = ctx.host.plist(&plist).ok_or_else(bad_archive)?;
    if m["CFBundlePackageType"] != "APPL"
        || m["CFBundleIdentifier"] != expected.bundle_id
        || m["CFBundleShortVersionString"] != expected.version
        || m["CFBundleVersion"] != expected.build_number
        || m["CFBundleSupportedPlatforms"]
            .as_array()
            .is_none_or(|platforms| platforms.as_slice() != ["iPhoneOS"])
    {
        return Err(bad_archive());
    }
    let exe = app.join(
        m["CFBundleExecutable"]
            .as_str()
            .filter(|s| single_component(s))
            .ok_or_else(bad_archive)?,
    );
    let meta = operation::owned_path(app, &exe, false).map_err(|_| bad_archive())?;
    if meta.mode() & 0o100 == 0 || meta.len() == 0 {
        return Err(bad_archive());
    }
    let mut architecture = ctx.tool("vtool");
    architecture
        .args(["-arch", "arm64", "-show-build"])
        .arg(exe);
    let output = operation::capture(architecture, ctx.deadline, 32 * 1024)?;
    if !output.status.success() || output.truncated || !mach_platform(&output.stdout, "IOS") {
        return Err(bad_archive());
    }
    verify_signing(ctx, app, expected)
}

fn check_signing() -> Failed {
    Failed::blocked(
        "signing_unverified",
        "The iOS app needs a valid Apple-issued signature from the declared team and, for export, an App Store distribution profile.",
    )
}

fn signing_requirement(bundle: &str, team: &str) -> String {
    // A leading '=' tells Apple's tools to parse a literal instead of opening a file.
    format!(
        "=anchor apple generic and identifier \"{bundle}\" and certificate leaf[subject.OU] = \"{team}\""
    )
}

fn verify_signing(
    ctx: &Context<'_>,
    app: &Path,
    expected: &Identity,
) -> Outcome<(Signing, String)> {
    let mut verify = Command::new("/usr/bin/codesign");
    let requirement = signing_requirement(&expected.bundle_id, &ctx.selected.team);
    verify
        .env_clear()
        .current_dir(process::EMPTY)
        .args(["--verify", "--deep", "--strict", "-R", &requirement, "--"])
        .arg(app);
    if !operation::capture(verify, ctx.deadline, 0)?
        .status
        .success()
    {
        return Err(check_signing());
    }
    let mut display = Command::new("/usr/bin/codesign");
    display
        .env_clear()
        .current_dir(process::EMPTY)
        .args(["--display", "--verbose=4", "--"])
        .arg(app);
    let out = operation::capture_with_stderr(display, ctx.deadline, 0, 64 * 1024)?;
    if !out.status.success() || out.truncated {
        return Err(check_signing());
    }
    signing_details(&out.stderr, &ctx.selected.team, &expected.bundle_id)
}

fn signing_details(details: &[u8], team: &str, bundle: &str) -> Outcome<(Signing, String)> {
    let text = std::str::from_utf8(details).map_err(|_| check_signing())?;
    let field = |prefix| text.lines().find_map(|row| row.strip_prefix(prefix));
    if field("TeamIdentifier=") != Some(team) || field("Identifier=") != Some(bundle) {
        return Err(check_signing());
    }
    let identity = field("Authority=").ok_or_else(check_signing)?;
    let class = if identity.starts_with("Apple Distribution:")
        || identity.starts_with("iPhone Distribution:")
    {
        Signing::Distribution
    } else if identity.starts_with("Apple Development:")
        || identity.starts_with("iPhone Developer:")
    {
        Signing::Development
    } else {
        return Err(check_signing());
    };
    Ok((class, identity.to_owned()))
}

pub(crate) fn export_ipa<T: Serialize + Default>(
    ctx: &Context<'_>,
    attempt: &Path,
    archive: &Path,
    receipt: &mut Receipt,
    report: &mut Report<T>,
) -> Outcome<Ipa> {
    let export = private_attempt(attempt, "export-")?.keep();
    let signing = if receipt.archive_signing == Signing::Distribution {
        let properties = archive_properties(&archive.join("Info.plist"), ctx.deadline)?;
        let (app, _) =
            archive_payload(archive, &properties, &receipt.identity, &ctx.selected.team)?;
        Some(export_signing(
            ctx,
            &export,
            &app,
            &receipt.identity.bundle_id,
        )?)
    } else {
        None
    };
    let opts = export.join("ExportOptions.plist");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&opts)?;
    write!(
        file,
        "{}",
        export_options(&ctx.selected.team, signing.as_ref())
    )?;
    file.sync_all()?;
    let output = export.join("output");
    let mut xcode = ctx.xcode.export_command(&ctx.host.home);
    xcode
        .arg("-exportArchive")
        .arg("-archivePath")
        .arg(archive)
        .arg("-exportOptionsPlist")
        .arg(opts)
        .arg("-exportPath")
        .arg(&output);
    ctx.xcode_build(xcode, &export, attempt, "export.log", report)?;
    operation::owned_path(attempt, &output, true)?;
    let path = archive_fs::unique_payload(&output, "ipa", false)?;
    let sha256 = verify_ipa(ctx, &export, &path, &receipt.identity)?;
    let ipa = Ipa {
        relative_path: path
            .strip_prefix(attempt)
            .map_err(|_| bad_archive())?
            .into(),
        sha256,
    };
    receipt.ipa = Some(ipa.clone());
    operation::save_receipt(&attempt.join(RECEIPT), receipt)?;
    report.artifact("app_store_ipa", &path);
    Ok(ipa)
}

struct ExportSigning {
    certificate: String,
    profiles: BTreeMap<String, String>,
}

fn export_signing(
    ctx: &Context<'_>,
    stage: &Path,
    app: &Path,
    bundle: &str,
) -> Outcome<ExportSigning> {
    let mut display = Command::new("/usr/bin/codesign");
    display
        .env_clear()
        .current_dir(stage)
        .args(["--display", "--extract-certificates", "--"])
        .arg(app);
    if !operation::capture(display, ctx.deadline, 0)?
        .status
        .success()
    {
        return Err(check_signing());
    }
    let leaf = stage.join("codesign0");
    operation::owned_path(stage, &leaf, false).map_err(|_| check_signing())?;
    let mut digest = Command::new("/usr/bin/shasum");
    digest
        .env_clear()
        .current_dir(process::EMPTY)
        .args(["-a", "1", "--"])
        .arg(leaf);
    let output = operation::capture(digest, ctx.deadline, 2048)?;
    let certificate = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|line| line.split_ascii_whitespace().next())
        .filter(|hash| {
            output.status.success()
                && !output.truncated
                && hash.len() == 40
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .ok_or_else(check_signing)?
        .to_owned();

    let mut profiles = BTreeMap::new();
    let mut bundles = vec![(app.to_path_buf(), bundle.to_owned())];
    while let Some((path, bundle)) = bundles.pop() {
        let plist = stage.join(format!("profile-{}.plist", profiles.len()));
        verify_distribution_profile(ctx, stage, &path, &bundle, &plist)?;
        let uuid = profile_field(&plist, "UUID", ctx.deadline)?
            .filter(|uuid| {
                uuid.len() == 36
                    && uuid.bytes().enumerate().all(|(i, byte)| {
                        if matches!(i, 8 | 13 | 18 | 23) {
                            byte == b'-'
                        } else {
                            byte.is_ascii_hexdigit()
                        }
                    })
            })
            .ok_or_else(check_signing)?;
        if profiles.insert(bundle, uuid).is_some() {
            return Err(check_signing());
        }
        for directory in ["PlugIns", "Extensions", "Watch", "AppClips"] {
            let directory = path.join(directory);
            if let Err(error) = directory.symlink_metadata()
                && error.kind() == io::ErrorKind::NotFound
            {
                continue;
            }
            operation::owned_path(&path, &directory, true).map_err(|_| check_signing())?;
            for entry in fs::read_dir(directory)? {
                let child = entry?.path();
                if !matches!(
                    child.extension().and_then(|e| e.to_str()),
                    Some("app" | "appex")
                ) {
                    continue;
                }
                operation::owned_path(&path, &child, true).map_err(|_| check_signing())?;
                let info = child.join("Info.plist");
                operation::owned_path(&child, &info, false).map_err(|_| check_signing())?;
                let id = profile_field(&info, "CFBundleIdentifier", ctx.deadline)?
                    .filter(|id| {
                        id.contains('.')
                            && id.split('.').all(|part| {
                                !part.is_empty()
                                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                            })
                    })
                    .ok_or_else(check_signing)?;
                bundles.push((child, id));
            }
        }
    }
    Ok(ExportSigning {
        certificate,
        profiles,
    })
}

fn export_options(team: &str, signing: Option<&ExportSigning>) -> String {
    use std::fmt::Write as _;
    let mut options = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>method</key><string>app-store-connect</string>
<key>destination</key><string>export</string>
<key>teamID</key><string>{team}</string>
<key>manageAppVersionAndBuildNumber</key><false/>
"#
    );
    if let Some(signing) = signing {
        writeln!(options, "<key>signingStyle</key><string>manual</string>").unwrap();
        writeln!(
            options,
            "<key>signingCertificate</key><string>{}</string>",
            signing.certificate
        )
        .unwrap();
        writeln!(options, "<key>provisioningProfiles</key><dict>").unwrap();
        for (bundle, profile) in &signing.profiles {
            writeln!(options, "<key>{bundle}</key><string>{profile}</string>").unwrap();
        }
        writeln!(options, "</dict>").unwrap();
    }
    options.push_str("</dict></plist>");
    options
}

pub(crate) fn verify_ipa(
    ctx: &Context<'_>,
    base: &Path,
    ipa: &Path,
    expected: &Identity,
) -> Outcome<String> {
    operation::owned_path(base, ipa, false)?;
    let stage = private_attempt(base, "inspect-")?;
    let app = archive_fs::unpack_app(ipa, stage.path(), ctx.deadline)?;
    let (class, _) = inspect_app(ctx, stage.path(), &app, expected)?;
    if class != Signing::Distribution {
        return Err(check_signing());
    }
    verify_distribution_profile(
        ctx,
        stage.path(),
        &app,
        &expected.bundle_id,
        &stage.path().join("profile.plist"),
    )?;
    archive_fs::digest_file(ipa, ctx.deadline)
}

fn verify_distribution_profile(
    ctx: &Context<'_>,
    stage: &Path,
    app: &Path,
    bundle: &str,
    output: &Path,
) -> Outcome {
    let profile = app.join("embedded.mobileprovision");
    operation::owned_path(app, &profile, false).map_err(|_| check_signing())?;
    let mut cms = Command::new("/usr/bin/security");
    cms.env_clear()
        .current_dir(process::EMPTY)
        .args(["cms", "-D", "-i"])
        .arg(profile)
        .arg("-o")
        .arg(output);
    if !operation::capture(cms, ctx.deadline, 0)?.status.success() {
        return Err(check_signing());
    }
    operation::owned_path(stage, output, false).map_err(|_| check_signing())?;
    let value = |key| profile_field(output, key, ctx.deadline);
    if value("TeamIdentifier.0")?.as_deref() != Some(ctx.selected.team.as_str())
        || value("TeamIdentifier.1")?.is_some()
        || !value("Entitlements.application-identifier")?
            .is_some_and(|v| v.split_once('.').is_some_and(|(_, id)| id == bundle))
        || value("Entitlements.get-task-allow")?
            .as_deref()
            .is_some_and(|v| v != "false")
        || value("ProvisionsAllDevices")?
            .as_deref()
            .is_some_and(|v| v != "false")
        || value("ProvisionedDevices.0")?.is_some()
        || !value("ExpirationDate")?.is_some_and(|date| profile_active(&date))
    {
        return Err(check_signing());
    }
    Ok(())
}

fn profile_active(date: &str) -> bool {
    let Ok(date) = std::ffi::CString::new(date) else {
        return false;
    };
    let mut utc: libc::tm = unsafe { std::mem::zeroed() };
    let end = unsafe { libc::strptime(date.as_ptr(), c"%Y-%m-%dT%H:%M:%SZ".as_ptr(), &mut utc) };
    !end.is_null()
        && unsafe { *end } == 0
        && u64::try_from(unsafe { libc::timegm(&mut utc) })
            .is_ok_and(|date| date > operation::now())
}

fn extract_plist(
    path: &Path,
    key: &str,
    format: &str,
    deadline: Deadline,
) -> Outcome<operation::Captured> {
    let mut cmd = Command::new("/usr/bin/plutil");
    cmd.env_clear()
        .current_dir(process::EMPTY)
        .args(["-extract", key, format, "-o", "-", "--"])
        .arg(path);
    operation::capture(cmd, deadline, 64 * 1024)
}

fn profile_field(path: &Path, key: &str, deadline: Deadline) -> Outcome<Option<String>> {
    let result = extract_plist(path, key, "raw", deadline)?;
    if result.truncated {
        return Err(check_signing());
    }
    if !result.status.success() {
        return Ok(None);
    }
    Ok(Some(
        std::str::from_utf8(&result.stdout)
            .map_err(|_| check_signing())?
            .trim()
            .to_owned(),
    ))
}

fn redact_signing(line: &str, team: &str) -> String {
    let mut output = line.replace(team, "[private team]");
    let mut start = 0;
    while let Some(i) = output[start..].find('@').map(|i| start + i) {
        let in_token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_');
        let left = output[..i].rfind(|c| !in_token(c)).map_or(0, |j| j + 1);
        let right = output[i + 1..]
            .find(|c| !in_token(c))
            .map_or(output.len(), |j| i + 1 + j);
        if left < i && output[i + 1..right].contains('.') && output.is_char_boundary(left) {
            const REDACTED: &str = "[private account]";
            output.replace_range(left..right, REDACTED);
            start = left + REDACTED.len();
        } else {
            start = i + 1;
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(target_os = "macos")]
    #[test]
    fn apple_tools_parse_the_inline_signing_requirement() {
        let requirement = signing_requirement("test.example.app", "TESTTEAM01");
        let result = Command::new("/usr/bin/csreq")
            .env_clear()
            .current_dir(process::EMPTY)
            .args(["-r", &requirement, "-t"])
            .output()
            .unwrap();

        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(text.contains("anchor apple generic"));
        assert!(text.contains("test.example.app"));
        assert!(text.contains("TESTTEAM01"));
    }

    #[test]
    fn release_settings_and_export_refuse_platform_or_signing_substitution() {
        let selection = DistributionSelection {
            bundle: "App.xcodeproj".into(),
            kind: config::BundleKind::Project,
            scheme: "App".into(),
            app_project: "/fixture/App.xcodeproj".into(),
            app_target: "App".into(),
            bundle_id: "test.example.app".into(),
            team: "TESTTEAM01".into(),
            asc_app_id: None,
            asc_disabled: false,
            purchase_qa: false,
            cloudkit_qa: false,
            entitlements_file: None,
            private_pins: [None, None],
        };
        let config = json!({"target":"App","buildSettings":{"CONFIGURATION":"Release","PLATFORM_NAME":"iphoneos","PRODUCT_TYPE":"com.apple.product-type.application","PRODUCT_BUNDLE_IDENTIFIER":"test.example.app","DEVELOPMENT_TEAM":"TESTTEAM01","CODE_SIGNING_ALLOWED":"YES","SKIP_INSTALL":"NO","PROJECT_FILE_PATH":"/fixture/App.xcodeproj","MARKETING_VERSION":"1.2.0","CURRENT_PROJECT_VERSION":"71"}});
        let check = |rows| validate_settings(serde_json::from_value(rows).unwrap(), &selection);
        assert_eq!(check(json!([config])).unwrap().build_number, "71");
        assert!(check(json!([config, config])).is_err());
        for (key, value) in [
            ("CONFIGURATION", "Debug"),
            ("PLATFORM_NAME", "iphonesimulator"),
            ("DEVELOPMENT_TEAM", "WRONGTEAM1"),
            ("CODE_SIGNING_ALLOWED", "NO"),
            ("MARKETING_VERSION", "$(VERSION)"),
        ] {
            let mut altered = config.clone();
            altered["buildSettings"][key] = json!(value);
            assert!(check(json!([altered])).is_err(), "accepted {key}");
        }
        let options = export_options(&selection.team, None);
        assert!(options.contains("<key>destination</key><string>export</string>"));
        assert!(!options.contains("upload") && !options.contains("provisioning"));

        let signing = ExportSigning {
            certificate: "0123456789abcdef0123456789abcdef01234567".into(),
            profiles: BTreeMap::from([
                (
                    selection.bundle_id.clone(),
                    "12345678-1234-1234-1234-1234567890ab".into(),
                ),
                (
                    "test.example.app.widget".into(),
                    "23456789-1234-1234-1234-1234567890ab".into(),
                ),
            ]),
        };
        let options = export_options(&selection.team, Some(&signing));
        assert!(options.contains("<key>destination</key><string>export</string>"));
        assert!(options.contains("<key>manageAppVersionAndBuildNumber</key><false/>"));
        assert!(options.contains("<key>signingStyle</key><string>manual</string>"));
        assert!(options.contains(&format!(
            "<key>signingCertificate</key><string>{}</string>",
            signing.certificate
        )));
        for (id, profile) in signing.profiles {
            assert!(options.contains(&format!("<key>{id}</key><string>{profile}</string>")));
        }
        assert!(!options.contains("upload"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_xcode_application_properties_without_converting_the_archive_date() {
        use std::{
            fs,
            time::{Duration, Instant},
        };
        let tmp = tempfile::tempdir().unwrap();
        let info = tmp.path().join("Info.plist");
        fs::write(
            &info,
            r#"<plist version="1.0"><dict>
<key>CreationDate</key><date>2026-01-01T12:00:00Z</date>
<key>ApplicationProperties</key><dict><key>CFBundleVersion</key><string>71</string></dict>
</dict></plist>"#,
        )
        .unwrap();
        let properties =
            archive_properties(&info, Deadline(Instant::now() + Duration::from_secs(5))).unwrap();
        assert_eq!(properties["CFBundleVersion"], "71");
        assert!(properties.get("CreationDate").is_none());
    }

    #[test]
    fn signature_evidence_distinguishes_development_from_distribution() {
        let detail = b"Identifier=test.example.app\nTeamIdentifier=TESTTEAM01\nAuthority=Apple Development: Example\nAuthority=Apple Root CA\n";
        assert_eq!(
            signing_details(detail, "TESTTEAM01", "test.example.app")
                .unwrap()
                .0,
            Signing::Development
        );
        assert!(signing_details(detail, "WRONGTEAM1", "test.example.app").is_err());
        assert!(
            !redact_signing("account dev@example.test for TESTTEAM01", "TESTTEAM01")
                .contains("example.test")
        );
    }
}
