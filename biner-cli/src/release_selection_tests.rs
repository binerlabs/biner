use super::*;
use serde_json::json;
use std::os::unix::fs::symlink;

const GENERATOR: &str = r#"
name: Example
options:
  deploymentTarget:
    iOS: '17.0'
targets:
  Example:
    type: application
    platform: iOS
    configFiles:
      Debug: Config/Debug.xcconfig
      Release: Config/Release.xcconfig
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: org.example.fixture
        GENERATE_INFOPLIST_FILE: 'YES'
schemes:
  Example:
    build:
      targets:
        Example: all
    archive:
      config: Release
"#;

fn fixture() -> Value {
    let settings = json!({
        "SDKROOT": "iphoneos",
        "IPHONEOS_DEPLOYMENT_TARGET": "17.0",
        "PRODUCT_BUNDLE_IDENTIFIER": "org.example.fixture",
        "GENERATE_INFOPLIST_FILE": "YES"
    });
    json!({"rootObject":"P", "objects":{
        "P":{"isa":"PBXProject", "targets":["APP"], "buildConfigurationList":"PC",
            "projectDirPath":"", "projectRoot":"", "packageReferences":["PKG","OTHER"]},
        "APP":{"isa":"PBXNativeTarget", "name":"Example", "productType":"com.apple.product-type.application",
            "buildConfigurationList":"AC", "buildPhases":["SRCS","RSRCS"], "packageProductDependencies":["DEP"]},
        "PC":{"isa":"XCConfigurationList", "buildConfigurations":["PR","PD"]},
        "AC":{"isa":"XCConfigurationList", "buildConfigurations":["AR","AD"]},
        "PR":{"isa":"XCBuildConfiguration", "name":"Release", "buildSettings":{}},
        "PD":{"isa":"XCBuildConfiguration", "name":"Debug", "buildSettings":{}},
        "AR":{"isa":"XCBuildConfiguration", "name":"Release", "baseConfigurationReference":"RC", "buildSettings":settings},
        "AD":{"isa":"XCBuildConfiguration", "name":"Debug", "baseConfigurationReference":"DC", "buildSettings":settings},
        "ROOT":{"isa":"PBXGroup", "sourceTree":"<group>", "children":["CONFIG","SRCGROUP","PRIVACY"]},
        "CONFIG":{"isa":"PBXGroup", "sourceTree":"<group>", "path":"Config", "children":["RC","DC"]},
        "SRCGROUP":{"isa":"PBXGroup", "sourceTree":"<group>", "path":"Sources", "children":["SRC"]},
        "RC":{"isa":"PBXFileReference", "sourceTree":"<group>", "path":"Release.xcconfig"},
        "DC":{"isa":"PBXFileReference", "sourceTree":"<group>", "path":"Debug.xcconfig"},
        "SRCS":{"isa":"PBXSourcesBuildPhase", "files":["SRCBUILD"]},
        "RSRCS":{"isa":"PBXResourcesBuildPhase", "files":["PRIVACYBUILD"]},
        "SRCBUILD":{"isa":"PBXBuildFile", "fileRef":"SRC"},
        "PRIVACYBUILD":{"isa":"PBXBuildFile", "fileRef":"PRIVACY"},
        "SRC":{"isa":"PBXFileReference", "sourceTree":"<group>", "path":"App.swift"},
        "PRIVACY":{"isa":"PBXFileReference", "sourceTree":"SOURCE_ROOT", "path":"Sources/PrivacyInfo.xcprivacy"},
        "DEP":{"isa":"XCSwiftPackageProductDependency", "package":"PKG", "productName":"Fixture"},
        "PKG":{"isa":"XCRemoteSwiftPackageReference", "repositoryURL":"https://example.invalid/fixture.git",
            "requirement":{"kind":"exactVersion","version":"1.2.3"}},
        "OTHER":{"isa":"XCRemoteSwiftPackageReference", "repositoryURL":"https://example.invalid/unrelated.git",
            "requirement":{"kind":"branch","branch":"main"}}
    }})
}

const SCHEME: &str = r#"<Scheme><BuildAction><BuildActionEntries>
<BuildActionEntry buildForArchiving="YES"><BuildableReference BlueprintIdentifier="APP" BlueprintName="Example"
ReferencedContainer="container:Example.xcodeproj"/></BuildActionEntry></BuildActionEntries></BuildAction>
<ArchiveAction buildConfiguration="Release"/></Scheme>"#;

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let fixture = Self { dir, root };
        for (path, content) in [
            (
                "Example.xcodeproj/xcshareddata/xcschemes/Example.xcscheme",
                SCHEME,
            ),
            ("Example.xcodeproj/project.pbxproj", "fixture"),
            (
                "Config/Debug.xcconfig",
                "#include \"Version.xcconfig\"\nSWIFT_ACTIVE_COMPILATION_CONDITIONS = DEBUG\n",
            ),
            ("Config/Release.xcconfig", "#include \"Version.xcconfig\"\n"),
            (
                "Config/Version.xcconfig",
                "/* Fixture\r\n   version pair */\r\nMARKETING_VERSION = 1.1.0 // literal\r\nCURRENT_PROJECT_VERSION = 041 /* preserve */\r\n",
            ),
            ("Sources/App.swift", "import SwiftUI\n"),
            ("Sources/PrivacyInfo.xcprivacy", "{}"),
        ] {
            fixture.write(path, content);
        }
        fixture
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(
        &self,
        data: Value,
        generator: Option<&str>,
        explicit: Option<&Path>,
        info: Option<Value>,
    ) -> Outcome<ReleaseInputs> {
        let app = App {
            bundle_id: Some("org.example.fixture".to_owned()),
            ..App::default()
        };
        let context = Context::default();
        let automation = crate::plan::Release {
            version: Some("1.1.0".to_owned()),
            build_number: Some("041".to_owned()),
            ..crate::plan::Release::default()
        };
        let generator =
            generator.map(|text| Generator::new(serde_yaml_ng::from_str(text).unwrap()).unwrap());
        let declaration = generator
            .as_ref()
            .map(Generator::selection)
            .unwrap_or_default();
        let mut plist = move |file: &Path| match file.file_name()?.to_str()? {
            "project.pbxproj" => Some(data.clone()),
            "Info.plist" => info.clone(),
            _ => None,
        };
        let native = native_selection(
            &self.root,
            explicit,
            &app,
            &declaration,
            NativeAction::StaticArchive,
            &mut plist,
        )
        .map_err(|err| Failed::new("fixture_selection", err))?;
        resolve(
            &self.root,
            &app,
            &context,
            &automation,
            generator.as_ref(),
            native,
            plist,
        )
    }
}

#[test]
fn release_selection_shared_source_and_target_membership() {
    let f = Fixture::new();
    let row = f.read(fixture(), Some(GENERATOR), None, None).unwrap();
    assert!(row.version_writable, "{:?}", row.issues);
    assert_eq!(row.configuration, "Release");
    assert_eq!(row.source_root.as_deref(), Some(f.root.as_path()));
    assert_eq!(
        row.version_file.as_deref(),
        Some(f.root.join("Config/Version.xcconfig").as_path())
    );
    assert_eq!(row.generated_version.as_deref(), Some("1.1.0"));
    assert_eq!(row.generated_build.as_deref(), Some("041"));
    assert_eq!(row.sources.unwrap(), [f.root.join("Sources/App.swift")]);
    assert_eq!(
        row.resources.unwrap(),
        [f.root.join("Sources/PrivacyInfo.xcprivacy")]
    );
    assert_eq!(
        row.release_config_files,
        [
            f.root.join("Config/Release.xcconfig"),
            f.root.join("Config/Version.xcconfig")
        ]
    );
    assert!(
        !row.release_settings
            .contains_key("SWIFT_ACTIVE_COMPILATION_CONDITIONS")
    );
    let mut data = fixture();
    data["objects"]["PR"]["buildSettings"]["OTHER_SWIFT_FLAGS"] = json!(["-D", "DEBUG"]);
    data["objects"]["AR"]["buildSettings"]["OTHER_SWIFT_FLAGS"] =
        json!("$(inherited) -whole-module-optimization");
    let inherited = f.read(data, Some(GENERATOR), None, None).unwrap();
    assert_eq!(
        inherited.release_settings["OTHER_SWIFT_FLAGS"],
        "-D DEBUG -whole-module-optimization"
    );
    let packages = row.packages.unwrap();
    let [package] = packages.as_slice() else {
        panic!("only selected target package is applicable")
    };
    assert!(matches!(&package.requirement, PackageRequirement::ExactVersion(v) if v == "1.2.3"));
    assert_eq!(package.location, "https://example.invalid/fixture.git");
}

#[test]
fn release_selection_a_direct_override_is_visible_but_not_writable() {
    let f = Fixture::new();
    let mut data = fixture();
    data["objects"]["AR"]["buildSettings"]["MARKETING_VERSION"] = json!("2.0.0");
    let row = f.read(data, Some(GENERATOR), None, None).unwrap();
    assert_eq!(row.source_version.as_deref(), Some("1.1.0"));
    assert_eq!(row.generated_version.as_deref(), Some("2.0.0"));
    assert!(row.issues.contains(&"release_version_conflict"));
    assert!(!row.version_writable);

    let yaml = GENERATOR.replace(
        "PRODUCT_BUNDLE_IDENTIFIER:",
        "MARKETING_VERSION: '1.1.0'\n        PRODUCT_BUNDLE_IDENTIFIER:",
    );
    let row = f.read(fixture(), Some(&yaml), None, None).unwrap();
    assert_eq!(row.generator_version.as_deref(), Some("1.1.0"));
    assert!(
        !row.version_writable,
        "an equal inline value would mask the edited source"
    );
}

#[test]
fn release_selection_missing_and_unsafe_inputs_do_not_qualify() {
    let f = Fixture::new();
    f.write("Config/Debug.xcconfig", "#include \"Release.xcconfig\"\n");
    f.write("Config/Release.xcconfig", "#include \"Debug.xcconfig\"\n");
    let row = f.read(fixture(), Some(GENERATOR), None, None).unwrap();
    assert!(!row.version_writable);
    assert!(!row.release_settings_complete);
    assert!(row.generated_build.is_none());

    f.write(
        "Config/Release.xcconfig",
        "#include \"Version.xcconfig\"\nMARKETING_VERSION[sdk=iphoneos*] = 2\n",
    );
    let row = f.read(fixture(), Some(GENERATOR), None, None).unwrap();
    assert!(!row.release_settings_complete);
    assert!(!row.version_writable);

    let config = f.root.join("Config/Release.xcconfig");
    fs::remove_file(&config).unwrap();
    symlink("Version.xcconfig", &config).unwrap();
    let row = f.read(fixture(), Some(GENERATOR), None, None).unwrap();
    assert!(row.target_base_config.is_none());
    assert!(!row.version_writable);
}

#[test]
fn release_selection_follows_optional_includes_like_xcode() {
    let f = Fixture::new();
    f.write(
        "Config/Release.xcconfig",
        "#include \"Version.xcconfig\"\n#include? \"Private.xcconfig\"\n",
    );
    let missing = f.read(fixture(), Some(GENERATOR), None, None).unwrap();
    assert!(missing.release_settings_complete, "{:?}", missing.issues);
    assert!(!missing.issues.contains(&"release_settings_unverified"));
    assert_eq!(missing.generated_version.as_deref(), Some("1.1.0"));
    assert_eq!(
        missing.release_config_files,
        [
            f.root.join("Config/Release.xcconfig"),
            f.root.join("Config/Version.xcconfig")
        ]
    );

    f.write(
        "Config/Private.xcconfig",
        "SDK_PUBLIC_KEY = fixture_public\n",
    );
    let present = f.read(fixture(), Some(GENERATOR), None, None).unwrap();
    assert!(present.release_settings_complete, "{:?}", present.issues);
    assert!(
        present
            .release_config_files
            .contains(&f.root.join("Config/Private.xcconfig"))
    );

    f.write(
        "Config/Private.xcconfig",
        "MARKETING_VERSION[sdk=iphoneos*] = 2\n",
    );
    let conditional = f.read(fixture(), Some(GENERATOR), None, None).unwrap();
    assert!(
        !conditional.release_settings_complete,
        "an existing optional include is still verified"
    );

    for include in [
        "../Outside.xcconfig",
        "/tmp/Private.xcconfig",
        "$(SRCROOT)/Private.xcconfig",
    ] {
        f.write(
            "Config/Release.xcconfig",
            &format!("#include \"Version.xcconfig\"\n#include? \"{include}\"\n"),
        );
        let unsafe_row = f.read(fixture(), Some(GENERATOR), None, None).unwrap();
        assert!(!unsafe_row.release_settings_complete, "{include}");
    }
}

#[test]
fn release_selection_stale_generator_and_non_release_scheme() {
    let f = Fixture::new();
    let generator = GENERATOR.replace(
        "Debug: Config/Debug.xcconfig",
        "Debug: Config/Release.xcconfig",
    );
    let row = f.read(fixture(), Some(&generator), None, None).unwrap();
    assert!(!row.version_writable);
    assert_eq!(row.generated_version.as_deref(), Some("1.1.0"));
    assert!(!row.issues.contains(&"release_generator_unverified"));

    let generator = GENERATOR.replace("config: Release", "config: Debug");
    let row = f.read(fixture(), Some(&generator), None, None).unwrap();
    assert!(!row.version_writable);
    assert!(row.issues.contains(&"release_scheme_conflict"));

    f.write(
        "Example.xcodeproj/xcshareddata/xcschemes/Example.xcscheme",
        &SCHEME.replace(
            "buildConfiguration=\"Release\"",
            "buildConfiguration=\"Debug\"",
        ),
    );
    let err = f
        .read(fixture(), Some(GENERATOR), None, None)
        .err()
        .unwrap();
    assert_eq!(err.message, ARCHIVE_CONFIGURATION_MISMATCH);
}

#[test]
fn release_selection_requires_plist_variables_for_version_changes() {
    let f = Fixture::new();
    f.write("Info.plist", "{}\n");
    let mut data = fixture();
    for config in ["AD", "AR"] {
        data["objects"][config]["buildSettings"]["GENERATE_INFOPLIST_FILE"] = json!("NO");
        data["objects"][config]["buildSettings"]["INFOPLIST_FILE"] = json!("Info.plist");
    }
    let generator = GENERATOR.replace("'YES'", "'NO'");
    let mut plist = json!({"CFBundleShortVersionString":"$(MARKETING_VERSION)",
        "CFBundleVersion":"${CURRENT_PROJECT_VERSION}", "CFBundleIdentifier":"$(PRODUCT_BUNDLE_IDENTIFIER)"});
    let row = f
        .read(data.clone(), Some(&generator), None, Some(plist.clone()))
        .unwrap();
    assert!(row.version_writable, "{:?}", row.issues);
    assert_eq!(row.plist_file, Some(f.root.join("Info.plist")));
    let mut dynamic = data.clone();
    dynamic["objects"]["AR"]["buildSettings"]["GENERATE_INFOPLIST_FILE"] =
        json!("$(GENERATE_FOR_ARCHIVE)");
    let row = f.read(dynamic, None, None, Some(plist.clone())).unwrap();
    assert!(row.issues.contains(&"release_info_plist_unverified"));
    assert!(!row.version_writable);
    plist["CFBundleVersion"] = json!("42");
    let row = f.read(data, Some(&generator), None, Some(plist)).unwrap();
    assert!(!row.version_writable);
    assert!(row.issues.contains(&"release_version_conflict"));
}

#[test]
fn release_selection_rejects_linked_workspace_members_and_scheme() {
    let f = Fixture::new();
    let workspace = f.root.join("Example.xcworkspace");
    f.write(
        "Example.xcworkspace/contents.xcworkspacedata",
        r#"<Workspace><FileRef location="group:Example.xcodeproj"/></Workspace>"#,
    );
    assert!(
        f.read(fixture(), Some(GENERATOR), Some(&workspace), None)
            .is_ok()
    );
    let embedded = "Example.xcodeproj/project.xcworkspace";
    let contents = format!("{embedded}/contents.xcworkspacedata");
    let embedded = f.root.join(embedded);
    f.write(
        &contents,
        r#"<Workspace><FileRef location="self:"/></Workspace>"#,
    );
    assert!(
        f.read(fixture(), Some(GENERATOR), Some(&embedded), None)
            .is_ok()
    );
    f.write(
        &contents,
        r#"<Workspace><FileRef location="self:"/><FileRef location="self:"/></Workspace>"#,
    );
    assert!(
        f.read(fixture(), Some(GENERATOR), Some(&embedded), None)
            .is_err()
    );
    symlink("Example.xcodeproj", f.root.join("Alias.xcodeproj")).unwrap();
    f.write(
        "Example.xcworkspace/contents.xcworkspacedata",
        r#"<Workspace><FileRef location="group:Alias.xcodeproj"/></Workspace>"#,
    );
    assert!(
        f.read(fixture(), Some(GENERATOR), Some(&workspace), None)
            .is_err()
    );

    let scheme = f
        .root
        .join("Example.xcodeproj/xcshareddata/xcschemes/Example.xcscheme");
    fs::rename(&scheme, scheme.with_extension("xml")).unwrap();
    symlink("Example.xml", scheme).unwrap();
    assert!(f.read(fixture(), Some(GENERATOR), None, None).is_err());
}

#[test]
fn release_selection_verifies_project_dir_path_for_relative_settings() {
    let f = Fixture::new();
    let native = f.root.join("Native");
    fs::create_dir(&native).unwrap();
    for directory in ["Config", "Sources"] {
        fs::rename(f.root.join(directory), native.join(directory)).unwrap();
    }
    let mut data = fixture();
    data["objects"]["P"]["projectDirPath"] = json!("Native");
    let row = f.read(data.clone(), None, None, None).unwrap();
    assert!(row.version_writable);
    assert_eq!(row.source_root.as_deref(), Some(native.as_path()));
    assert_eq!(row.sources.unwrap(), [native.join("Sources/App.swift")]);

    fs::rename(&native, f.root.join("Actual")).unwrap();
    symlink("Actual", &native).unwrap();
    let row = f.read(data, None, None, None).unwrap();
    assert!(row.source_root.is_none());
    assert!(!row.version_writable);
    assert!(row.sources.is_none());
}

#[test]
fn release_selection_does_not_verify_conditional_preprocessor_settings() {
    let f = Fixture::new();
    f.write(
        "Config/Release.xcconfig",
        "#include \"Version.xcconfig\"\nGCC_PREPROCESSOR_DEFINITIONS_NOT_USED_IN_PRECOMPS[sdk=iphoneos*] = DEBUG\n",
    );
    let row = f.read(fixture(), Some(GENERATOR), None, None).unwrap();
    assert!(!row.release_settings_complete);
    assert!(!row.version_writable);
}

#[test]
fn release_selection_requires_verifiable_device_platform_settings() {
    let f = Fixture::new();
    for (key, value) in [
        ("SDKROOT", json!(["iphoneos"])),
        ("SUPPORTED_PLATFORMS", json!(true)),
        ("SUPPORTED_PLATFORMS", json!("iphoneos $(EXTRA_PLATFORMS)")),
    ] {
        let mut data = fixture();
        data["objects"]["AR"]["buildSettings"]["SUPPORTED_PLATFORMS"] = json!("iphoneos");
        data["objects"]["AR"]["buildSettings"][key] = value;
        let row = f.read(data, Some(GENERATOR), None, None).unwrap();
        assert!(row.issues.contains(&"release_platform_unverified"), "{key}");
        assert!(!row.version_writable);
    }
}

#[test]
fn release_selection_reconciles_generated_plist_identity() {
    let f = Fixture::new();
    f.write("Info.plist", "{}\n");
    let mut data = fixture();
    for config in ["AD", "AR"] {
        data["objects"][config]["buildSettings"]["INFOPLIST_FILE"] = json!("Info.plist");
        data["objects"][config]["buildSettings"]["GENERATE_INFOPLIST_FILE"] = json!("NO");
    }
    let info = json!({
        "CFBundleShortVersionString": "$(MARKETING_VERSION)",
        "CFBundleVersion": "$(CURRENT_PROJECT_VERSION)",
        "CFBundleIdentifier": "$(PRODUCT_BUNDLE_IDENTIFIER)"
    });
    let generator = GENERATOR.replace("'YES'", "'NO'").replace(
        "    configFiles:",
        "    info:\n      path: Info.plist\n      properties:\n        CFBundleVersion: '$(CURRENT_PROJECT_VERSION)'\n    configFiles:",
    );
    let row = f
        .read(data.clone(), Some(&generator), None, Some(info.clone()))
        .unwrap();
    assert!(row.version_writable, "{:?}", row.issues);

    let stale = generator.replace("$(CURRENT_PROJECT_VERSION)", "099");
    let row = f
        .read(data.clone(), Some(&stale), None, Some(info.clone()))
        .unwrap();
    assert!(row.issues.contains(&"release_generator_unverified"));
    assert!(!row.version_writable);

    f.write("Other.plist", "{}\n");
    let stale = generator.replace("path: Info.plist", "path: Other.plist");
    let row = f.read(data, Some(&stale), None, Some(info)).unwrap();
    assert!(row.issues.contains(&"release_generator_unverified"));
    assert!(!row.version_writable);
}

#[test]
fn release_selection_reconciles_generated_entitlements_path() {
    let f = Fixture::new();
    f.write("Example.entitlements", "{}");
    let generator = GENERATOR.replace(
        "    configFiles:",
        "    entitlements:\n      path: Example.entitlements\n    configFiles:",
    );
    let mut data = fixture();
    for config in ["AD", "AR"] {
        data["objects"][config]["buildSettings"]["CODE_SIGN_ENTITLEMENTS"] =
            json!("Old.entitlements");
    }
    let row = f.read(data.clone(), Some(&generator), None, None).unwrap();
    assert!(row.issues.contains(&"release_generator_unverified"));
    assert_eq!(
        row.generator_release_settings["CODE_SIGN_ENTITLEMENTS"],
        "Example.entitlements"
    );

    for config in ["AD", "AR"] {
        data["objects"][config]["buildSettings"]["CODE_SIGN_ENTITLEMENTS"] =
            json!("Example.entitlements");
    }
    let row = f.read(data, Some(&generator), None, None).unwrap();
    assert!(row.version_writable, "{:?}", row.issues);
}

#[test]
fn release_selection_reconciles_generator_configuration_profiles() {
    let f = Fixture::new();
    let yaml = GENERATOR.replace(
        "options:",
        "configs:\n  Debug: release\n  Release: debug\noptions:",
    );
    let row = f.read(fixture(), Some(&yaml), None, None).unwrap();
    assert!(row.issues.contains(&"release_generator_unverified"));
    assert!(!row.version_writable);

    let yaml = GENERATOR.replace(
        "options:",
        "configs:\n  Debug: debug\n  Release: release\n  Production: release\noptions:",
    );
    let row = f.read(fixture(), Some(&yaml), None, None).unwrap();
    assert!(row.version_writable, "{:?}", row.issues);

    let yaml = yaml.replace("    archive:\n      config: Release\n", "");
    let row = f.read(fixture(), Some(&yaml), None, None).unwrap();
    assert!(row.issues.contains(&"release_scheme_conflict"));
    assert!(!row.version_writable);
}

#[test]
fn release_selection_does_not_trust_private_namespace_case_aliases() {
    let f = Fixture::new();
    f.write(
        ".GIT/Settings.xcconfig",
        "MARKETING_VERSION = 1.1.0\nCURRENT_PROJECT_VERSION = 041\n",
    );
    let mut data = fixture();
    data["objects"]["RC"]["sourceTree"] = json!("SOURCE_ROOT");
    data["objects"]["RC"]["path"] = json!(".GIT/Settings.xcconfig");
    let row = f.read(data, None, None, None).unwrap();
    assert!(row.target_base_config.is_none());
    assert!(!row.release_settings_complete);
}

#[test]
fn release_selection_rejects_unresolved_membership_without_hiding_version() {
    let f = Fixture::new();
    let mut data = fixture();
    data["objects"]["APP"]["fileSystemSynchronizedGroups"] = json!(["SYNC"]);
    data["objects"]["PKG"]["requirement"] =
        json!({"kind":"upToNextMajorVersion","minimumVersion":"1.2.3"});
    let row = f.read(data, Some(GENERATOR), None, None).unwrap();
    assert!(row.version_writable);
    assert!(row.sources.is_none() && row.resources.is_none());
    assert!(matches!(
        row.packages.unwrap().as_slice(),
        [ReleasePackage {
            requirement: PackageRequirement::Unsupported,
            ..
        }]
    ));
}
