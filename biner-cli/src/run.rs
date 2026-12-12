use crate::{
    archive_fs,
    build::{self, BuildHost, BuildReport, Cache},
    operation::{self, Common, Deadline, Failed, Outcome, Report, Role},
    runtime::{self, Runtime},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

#[derive(Serialize)]
struct BuildSummary {
    scheme: String,
    configuration: &'static str,
    passed: bool,
    xcodebuild_exit_code: Option<i32>,
    warning_count: usize,
    error_count: usize,
}

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    simulator_role: Role,
    bundle_id: Option<String>,
    app_path: Option<String>,
    build_disposition: Option<&'static str>,
    build: Option<BuildSummary>,
    installed: bool,
    launched: bool,
    pid: Option<u32>,
}

pub(crate) fn parse_launch_arg(value: &str) -> Result<String, &'static str> {
    if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        return Err("app launch arguments must be 1–512 bytes and contain no control characters");
    }
    Ok(value.to_owned())
}

pub(crate) fn run(common: Common, role: Role, no_build: bool, launch_args: &[String]) -> u8 {
    Report::perform("run", &common, |report, deadline| {
        let host = runtime::system_host()?;
        execute(
            &host,
            common.project.as_deref(),
            role,
            no_build,
            launch_args,
            report,
            deadline,
        )
    })
}

pub(crate) fn execute(
    host: &BuildHost,
    project: Option<&Path>,
    role: Role,
    no_build: bool,
    launch_args: &[String],
    report: &mut Report<ResultFields>,
    deadline: Deadline,
) -> Outcome {
    report.result.simulator_role = role;
    if launch_args.len() > 32 {
        return Err(Failed::new(
            "too_many_launch_arguments",
            "Pass at most 32 app launch arguments.",
        ));
    }
    let rt = Runtime::resolve(host, project, role, !no_build, report, deadline)?;
    rt.bundle_id()?;
    rt.preflight()?;
    let cache = rt.cache()?;
    launch(&rt, &cache, no_build, launch_args, report).map(|_| ())
}

pub(crate) struct Product {
    pub path: PathBuf,
    pub sha256: String,
}

pub(crate) fn launch(
    rt: &Runtime<'_>,
    cache: &Cache,
    no_build: bool,
    launch_args: &[String],
    report: &mut Report<ResultFields>,
) -> Outcome<Product> {
    let bundle = rt.bundle_id()?;
    report.result.bundle_id = Some(bundle.to_owned());
    report.result.simulator_role = rt.role;
    let receipt_path = cache.slot.join("run-product.json");
    report.stage = "product";
    let verified = if no_build {
        let old: Receipt = operation::read_receipt(&receipt_path).map_err(|_| reuse_error())?;
        let current = verify(rt, cache, old.app.clone(), None).map_err(|_| reuse_error())?;
        if !current.matches(&old) {
            return Err(reuse_error());
        }
        report.result.build_disposition = Some("reused_verified");
        current
    } else {
        report.stage = "build";
        let mut built = BuildReport::new();
        let compiled = build::compile(
            &rt.xcode,
            &rt.host.home,
            &rt.selected,
            rt.pin(),
            cache,
            rt.deadline.left()?,
            &mut built,
        );
        built.redact_destination(&rt.selected.primary_udid);
        if let Some(peer) = &rt.selected.cloudkit_peer {
            built.redact_destination(peer);
        }
        if let Some(path) = &built.log_path {
            report.artifact("build_log", Path::new(path));
        }
        report.result.build = Some(BuildSummary {
            scheme: rt.selected.scheme.clone(),
            configuration: "Debug",
            passed: compiled.is_ok(),
            xcodebuild_exit_code: built.xcodebuild_exit_code,
            warning_count: built.warning_count,
            error_count: built.error_count,
        });
        report.diagnostics = built.diagnostics;
        report.diagnostics_truncated = built.diagnostics_truncated;
        report.logs_truncated = built.log_truncated;
        compiled?;
        report.result.build_disposition = Some("incremental_build");
        report.stage = "product";
        let (app, expected_executable) = match built.app_path {
            Some(path) => (PathBuf::from(path), None),
            None => {
                let (app, executable) = effective_product(rt, cache)?;
                (app, Some(executable))
            }
        };
        let verified = verify(rt, cache, app, expected_executable.as_deref())?;
        operation::save_receipt(&receipt_path, &verified)?;
        verified
    };
    report.artifact("build_product_receipt", &receipt_path);
    report.artifact("simulator_app", &verified.app);
    report.result.app_path = Some(build::path_text(&verified.app));

    report.stage = "simulator_ready";
    rt.ready()?;
    report.stage = "install";
    rt.sim_success(
        &[
            std::ffi::OsStr::new("install"),
            rt.pin().as_ref(),
            verified.app.as_os_str(),
        ],
        "install_failed",
    )?;
    report.result.installed = true;
    rt.require_active()?;
    report.stage = "launch";
    let base = ["launch", "--terminate-running-process", rt.pin(), bundle];
    let launch = if launch_args.is_empty() {
        rt.sim_success(&base, "launch_failed")?
    } else {
        let mut argv = Vec::with_capacity(base.len() + launch_args.len());
        argv.extend(base);
        argv.extend(launch_args.iter().map(String::as_str));
        rt.sim_success(&argv, "launch_failed")?
    };
    report.result.pid = launch_pid(&launch.stdout, bundle);
    if launch.truncated || report.result.pid.is_none() {
        return Err(Failed::new(
            "launch_unverified",
            "simctl did not return the expected app identifier and process ID.",
        ));
    }
    rt.require_active()?;
    report.stage = "launched";
    report.result.launched = true;
    Ok(Product {
        path: verified.app,
        sha256: verified.product_sha256,
    })
}

fn launch_pid(stdout: &[u8], bundle: &str) -> Option<u32> {
    let (actual, pid) = std::str::from_utf8(stdout).ok()?.trim().split_once(": ")?;
    if actual != bundle {
        return None;
    }
    pid.parse::<u32>().ok().filter(|p| *p > 0)
}

fn reuse_error() -> Failed {
    Failed::new(
        "unverified_build",
        "Use biner run alone to build and launch. A separate biner build or test invalidates the prior run receipt.",
    )
}

fn product_error() -> Failed {
    Failed::new(
        "product_unverified",
        "Verify the intended target's simulator app, bundle ID and executable stay inside Biner DerivedData.",
    )
}

fn effective_product(rt: &Runtime<'_>, cache: &Cache) -> Outcome<(PathBuf, String)> {
    let mut command = rt.project_command();
    command
        .args([
            "-configuration",
            "Debug",
            "-destination",
            &build::destination(rt.pin()),
            "-derivedDataPath",
        ])
        .arg(&cache.derived)
        // The successful build just resolved this scheme's packages. Never
        // update the dependency graph while locating that exact product.
        .args([
            "-showBuildSettings",
            "-json",
            "-skipPackageUpdates",
            "-disableAutomaticPackageResolution",
        ]);
    let rows: Vec<SettingsRow> = operation::json(
        &operation::capture(command, rt.deadline, 4 * 1024 * 1024)?,
        "build_settings_unverified",
        "Could not read complete target-specific Xcode Debug build settings.",
    )?;
    product_from_settings(
        rows,
        rt.bundle_id()?,
        &rt.selected.app_target,
        &rt.selected.app_project,
    )
}

#[derive(Deserialize)]
struct SettingsRow {
    target: Option<String>,
    #[serde(rename = "buildSettings")]
    settings: Value,
}

fn product_from_settings(
    rows: Vec<SettingsRow>,
    bundle_id: &str,
    app_target: &str,
    app_project: &Path,
) -> Outcome<(PathBuf, String)> {
    let mut matches = rows
        .iter()
        .filter(|r| r.target.as_deref() == Some(app_target));
    let settings = &matches.next().ok_or_else(product_error)?.settings;
    if matches.next().is_some()
        || settings["CONFIGURATION"] != "Debug"
        || settings["PLATFORM_NAME"] != "iphonesimulator"
        || settings["PRODUCT_BUNDLE_IDENTIFIER"] != bundle_id
        || settings["PRODUCT_TYPE"] != "com.apple.product-type.application"
        || settings["PROJECT_FILE_PATH"].as_str().map(Path::new) != Some(app_project)
    {
        return Err(product_error());
    }
    let dir = settings["TARGET_BUILD_DIR"]
        .as_str()
        .ok_or_else(product_error)?;
    let name = settings["FULL_PRODUCT_NAME"]
        .as_str()
        .filter(|n| single_component(n) && n.ends_with(".app"))
        .ok_or_else(product_error)?;
    let (product, executable) = settings["EXECUTABLE_PATH"]
        .as_str()
        .and_then(|p| p.split_once('/'))
        .ok_or_else(product_error)?;
    if product != name || !single_component(executable) {
        return Err(product_error());
    }
    Ok((Path::new(dir).join(name), executable.to_owned()))
}

pub(crate) fn single_component(part: &str) -> bool {
    !part.is_empty()
        && !matches!(part, "." | "..")
        && !part.contains(['/', '\\'])
        && !part.chars().any(char::is_control)
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    schema_version: u8,
    created_at_unix: u64,
    root: PathBuf,
    target: String,
    scheme: String,
    configuration: String,
    developer: PathBuf,
    arch: String,
    destination: String,
    bundle_id: String,
    app: PathBuf,
    product_sha256: String,
}

impl Receipt {
    fn matches(&self, old: &Self) -> bool {
        old.schema_version == self.schema_version
            && old.root == self.root
            && old.target == self.target
            && old.scheme == self.scheme
            && old.configuration == self.configuration
            && old.developer == self.developer
            && old.arch == self.arch
            && old.destination.eq_ignore_ascii_case(&self.destination)
            && old.bundle_id == self.bundle_id
            && old.app == self.app
            && old.product_sha256 == self.product_sha256
    }
}

fn verify(
    rt: &Runtime<'_>,
    cache: &Cache,
    app: PathBuf,
    expected_executable: Option<&str>,
) -> Outcome<Receipt> {
    let dir = cache.derived.join("Build/Products/Debug-iphonesimulator");
    if app.parent() != Some(&dir)
        || app.extension().is_none_or(|ext| ext != "app")
        || !app.is_absolute()
        || app
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(product_error());
    }
    let info = app.join("Info.plist");
    operation::owned_path(&cache.derived, &app, true).map_err(|_| product_error())?;
    operation::owned_path(&app, &info, false).map_err(|_| product_error())?;
    let plist = rt.host.plist(&info).ok_or_else(product_error)?;
    let bundle = rt.bundle_id()?;
    if plist["CFBundleIdentifier"] != bundle
        || plist["CFBundlePackageType"] != "APPL"
        || plist["CFBundleSupportedPlatforms"]
            .as_array()
            .is_none_or(|p| p.as_slice() != ["iPhoneSimulator"])
    {
        return Err(product_error());
    }
    let name = plist["CFBundleExecutable"]
        .as_str()
        .filter(|n| single_component(n))
        .ok_or_else(product_error)?;
    if expected_executable.is_some_and(|expected| expected != name) {
        return Err(product_error());
    }
    let executable = app.join(name);
    let binary = operation::owned_path(&app, &executable, false).map_err(|_| product_error())?;
    if binary.mode() & 0o100 == 0 || binary.len() == 0 {
        return Err(product_error());
    }
    let mut vtool = rt.tool("vtool");
    vtool
        .args(["-arch", &rt.arch, "-show-build"])
        .arg(&executable);
    let inspection = operation::capture(vtool, rt.deadline, 32 * 1024)?;
    if !inspection.status.success()
        || inspection.truncated
        || !mach_platform(&inspection.stdout, "IOSSIMULATOR")
    {
        return Err(product_error());
    }
    let product_sha256 = archive_fs::digest_tree(&app, rt.deadline)?;
    Ok(Receipt {
        schema_version: 1,
        created_at_unix: operation::now(),
        root: rt.root.clone(),
        target: rt.selected.app_target.clone(),
        scheme: rt.selected.scheme.clone(),
        configuration: "Debug".into(),
        developer: rt.xcode.developer.clone(),
        arch: rt.arch.clone(),
        destination: rt.pin().to_owned(),
        bundle_id: bundle.to_owned(),
        app,
        product_sha256,
    })
}

pub(crate) fn mach_platform(stdout: &[u8], expected: &str) -> bool {
    let Ok(text) = std::str::from_utf8(stdout) else {
        return false;
    };
    let mut platforms = text.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        (fields.next()? == "platform")
            .then(|| fields.next())
            .flatten()
    });
    platforms.next() == Some(expected) && platforms.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn incremental_resolution_requires_the_exact_target_and_project() {
        let row = json!({"target":"App", "buildSettings": {
            "CONFIGURATION":"Debug", "PLATFORM_NAME":"iphonesimulator", "PRODUCT_BUNDLE_IDENTIFIER":"test.example.app",
            "PRODUCT_TYPE":"com.apple.product-type.application", "PROJECT_FILE_PATH":"/fixture/App.xcodeproj",
            "TARGET_BUILD_DIR":"/Derived/Build/Products/Debug-iphonesimulator", "FULL_PRODUCT_NAME":"Fixture App.app", "EXECUTABLE_PATH":"Fixture App.app/Fixture App"
        }});
        let resolve = |rows| {
            product_from_settings(
                serde_json::from_value(rows).unwrap(),
                "test.example.app",
                "App",
                Path::new("/fixture/App.xcodeproj"),
            )
        };
        assert_eq!(
            resolve(json!([row])).unwrap(),
            (
                PathBuf::from("/Derived/Build/Products/Debug-iphonesimulator/Fixture App.app"),
                String::from("Fixture App"),
            )
        );
        assert!(resolve(json!([row, row])).is_err());
        let mut wrong = row;
        wrong["buildSettings"]["PLATFORM_NAME"] = json!("iphoneos");
        assert!(resolve(json!([wrong])).is_err());
    }

    #[test]
    fn launch_pid_cannot_be_attributed_to_a_different_app() {
        assert_eq!(
            launch_pid(b"test.example.app: 42\n", "test.example.app"),
            Some(42)
        );
        for wrong in [
            b"test.example.other: 42".as_slice(),
            b"test.example.app: 0",
            b"success",
            b"test.example.app: 42\nother: 43",
        ] {
            assert_eq!(launch_pid(wrong, "test.example.app"), None);
        }
        assert!(mach_platform(
            b"      cmd LC_BUILD_VERSION\n platform IOSSIMULATOR\n",
            "IOSSIMULATOR"
        ));
        assert!(!mach_platform(b"platform IOS\n", "IOSSIMULATOR"));
    }
}
