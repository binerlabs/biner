use super::*;
use crate::config::{Integration, Selection};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::symlink,
    time::{Duration, Instant},
};

const CATALOG: &str = "Sources/Localizable.xcstrings";
const DEFAULT_POLICY: &str = r#"
[localization]
catalogs = ["Sources/Localizable.xcstrings"]
locales = ["en", "fr"]
"#;

fn fixture(root: &Path, policy: &str, primary: Option<&str>) -> AutomationProject {
    let app = primary.map_or_else(Default::default, |locale| {
        toml::from_str(&format!("primary_locale = {locale:?}\n")).unwrap()
    });
    AutomationProject {
        root: root.canonicalize().unwrap(),
        explicit_bundle: None,
        app,
        studio: Default::default(),
        site: None,
        site_expected: false,
        spec: plan::Spec::parse(&format!("schema_version=1\nscope='app'\n{policy}")).unwrap(),
        integrations: std::array::from_fn(|_| Integration {
            selection: Selection::Disabled,
            binding: None,
            id: None,
            conflict: false,
        }),
        findings: Vec::new(),
    }
}

fn audit(p: &AutomationProject) -> ResultFields {
    let mut result = ResultFields::default();
    inspect(
        p,
        Deadline(Instant::now() + Duration::from_secs(30)),
        &mut result,
    );
    result
}

fn write_bytes(root: &Path, path: &str, bytes: &[u8]) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn write_json(root: &Path, path: &str, input: &Value) {
    write_bytes(root, path, &serde_json::to_vec(input).unwrap());
}

fn catalog(root: &Path, strings: Value) {
    write_json(
        root,
        CATALOG,
        &json!({"version":"1.0", "sourceLanguage":"en", "strings":strings}),
    );
}

fn unit(value: &str) -> Value {
    json!({"stringUnit":{"state":"translated","value":value}})
}

fn codes(result: &ResultFields) -> BTreeSet<&'static str> {
    result.findings.iter().map(|finding| finding.code).collect()
}

#[test]
fn native_indexes_star_width_precision_and_named_plural_counts_match() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(tmp.path(), DEFAULT_POLICY, None);
    let substitution = |reference: &str, other: &str| {
        json!({
            "stringUnit":{"state":"translated", "value":reference},
            "substitutions":{"birds":{"argNum":2,"formatSpecifier":"lld","variations":{"plural":{
                "one":unit("One bird"), "other":unit(other)
            }}}}
        })
    };
    catalog(
        &p.root,
        json!({
            "Raw %@: %*.*f %%": {"localizations":{"fr": unit("%4$*2$.*3$f — %1$@ %%")}},
            "Named": {"localizations":{
                "en": substitution("%1$@ saw %2$#@birds@", "%arg birds"),
                "fr": substitution("%2$#@birds@ : %1$@", "%lld oiseaux")
            }},
            "Progress %lld": {"localizations":{
                "en":{"variations":{"plural":{"one":unit("One item"),"other":unit("%lld items")}}},
                "fr":{"variations":{"plural":{"one":unit("Un élément"),"many":unit("Plusieurs éléments"),"other":unit("%1$lld éléments")}}}
            }},
            "Shared product name": {"localizations":{"fr":unit("Shared product name")}},
            "IGNORED_PRIVATE_SENTINEL":{"shouldTranslate":false,"localizations":{"fr":null}},
            "STALE_PRIVATE_SENTINEL":{"extractionState":"stale"}
        }),
    );
    let result = audit(&p);
    assert!(result.outcome().is_ok());
    assert!(result.coverage.native_catalogs.complete);
    assert_eq!(result.coverage.native_catalogs.checks_passed, 8);
    assert_eq!(codes(&result), BTreeSet::from(["catalog_entry_stale"]));
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("PRIVATE_SENTINEL")
    );
    assert!(!result.coverage.storefront_metadata.configured);
}

#[test]
fn top_level_plural_uses_a_numeric_value_not_a_width_or_character() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(tmp.path(), DEFAULT_POLICY, None);
    let plural = |other: &str| json!({"variations":{"plural":{"other": unit(other)}}});
    catalog(
        &p.root,
        json!({
            "Count %*lld": {"localizations":{"fr": plural("Éléments : %*lld")}},
            "Badge %*@": {"localizations":{"fr": plural("Insigne : %*@")}},
            "Shortcut %c": {"localizations":{"fr": plural("Raccourci : %c")}},
            "Charge 100%": {"localizations":{"fr": unit("Charge à 100 %")}},
            "Progress %lld": {"localizations":{"fr": {
                "variations":{"plural":{"one":unit("100%"), "other":unit("%lld éléments")}}
            }}},
        }),
    );
    let result = audit(&p);
    assert_eq!(result.coverage.native_catalogs.checks_passed, 7);
    assert_eq!(result.errors, 3);
    assert!(result.findings.iter().any(|finding| {
        finding.code == "catalog_printf_invalid" && finding.location == "entry/plural/one"
    }));
    for key in ["Badge %*@", "Shortcut %c"] {
        let hash = plan::hash(key.as_bytes());
        assert!(result.findings.iter().any(|finding| {
            finding.code == "catalog_argument_mismatch"
                && finding.key_sha256.as_deref() == Some(hash.as_str())
        }));
    }
}

#[test]
fn device_variants_can_reference_distinct_substitutions_for_the_same_argument() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(tmp.path(), DEFAULT_POLICY, None);
    let variant = |iphone: &str, mac: &str| {
        json!({
            "variations":{"device":{
                "iphone":unit("%#@phones@"), "mac":unit("%#@computers@"), "other":unit("%lld devices")
            }},
            "substitutions":{
                "phones":{"argNum":1,"formatSpecifier":"lld","variations":{"plural":{"other":unit(iphone)}}},
                "computers":{"argNum":1,"formatSpecifier":"lld","variations":{"plural":{"other":unit(mac)}}}
            }
        })
    };
    let source = variant("%arg phones", "%arg computers");
    let localized = variant("%arg téléphones", "%arg ordinateurs");
    catalog(
        &p.root,
        json!({"Devices":{"localizations":{"en":source, "fr":localized}}}),
    );
    assert!(audit(&p).outcome().is_ok());

    let mut localized = localized;
    localized["variations"]["device"]["mac"] = unit("%#@phones@");
    catalog(
        &p.root,
        json!({"Devices":{"localizations":{"en":source, "fr":localized}}}),
    );
    assert_eq!(
        codes(&audit(&p)),
        BTreeSet::from(["catalog_substitution_invalid"])
    );
}

#[test]
fn required_nested_device_branch_needs_specific_reviewed_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(
        tmp.path(),
        r#"
[localization]
catalogs = ["Sources/Localizable.xcstrings"]
locales = ["fr", "fr-CA"]
fallbacks = { "fr-CA" = "fr" }
"#,
        None,
    );
    let branches = |mac: Option<Value>, other: &str| {
        let mut device = json!({"other":unit(other)});
        if let Some(mac) = mac {
            device["mac"] = json!({"variations":{"plural":{"other":mac}}});
        }
        json!({"variations":{"device":device}})
    };
    let source = branches(
        Some(unit("Click to open %lld windows")),
        "Open %lld windows",
    );
    let reviewed = branches(
        Some(unit("Cliquez pour ouvrir %lld fenêtres")),
        "Ouvrez %lld fenêtres",
    );
    let missing = branches(None, "Ouvrir %lld fenêtres");
    catalog(
        &p.root,
        json!({"Open %lld windows":{"localizations":{"en":source, "fr":reviewed, "fr-CA":missing}}}),
    );
    let result = audit(&p);
    assert!(result.outcome().is_ok());
    assert_eq!(result.coverage.native_catalogs.fallbacks_used, 1);

    let draft = branches(
        Some(json!({"stringUnit":{"state":"needs_review","value":"Ouvrir %lld"}})),
        "Ouvrir %lld fenêtres",
    );
    catalog(
        &p.root,
        json!({"Open %lld windows":{"localizations":{"en":source, "fr":missing, "fr-CA":draft}}}),
    );
    let result = audit(&p);
    assert_eq!(
        codes(&result),
        BTreeSet::from(["catalog_device_missing", "catalog_value_needs_review"])
    );
    assert!(
        result
            .findings
            .iter()
            .any(|finding| finding.locale.as_deref() == Some("fr-CA")
                && finding.location == "entry/device/mac/plural/other"
                && finding.code == "catalog_value_needs_review")
    );

    let flat = json!({"variations":{"device":{
        "mac":unit("Cliquez pour ouvrir %lld fenêtres"),
        "other":unit("Ouvrez %lld fenêtres")
    }}});
    catalog(
        &p.root,
        json!({"Open %lld windows":{"localizations":{"en":source, "fr":flat, "fr-CA":draft}}}),
    );
    let result = audit(&p);
    assert_eq!(
        codes(&result),
        BTreeSet::from(["catalog_plural_missing", "catalog_value_needs_review"])
    );
}

#[test]
fn exact_locale_then_explicit_fallback_resolves_each_unreviewed_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(
        tmp.path(),
        r#"
[localization]
catalogs = ["Sources/Localizable.xcstrings"]
locales = ["fr", "fr-CA", "fr-Latn-CA"]
fallbacks = { "fr-CA" = "fr", "fr-Latn-CA" = "fr-CA" }
"#,
        None,
    );
    let french = json!({"variations":{"device":{"iphone":unit("iPhone"),"other":unit("App")}}});
    catalog(
        &p.root,
        json!({
            "Application": {"localizations":{
                "fr": french,
                "fr-CA": {"variations":{"device":{
                    "iphone":unit("iPhone"),
                    "ipad":{"stringUnit":{"state":"translated","value":"AUTOMATIC_TRANSLATION_SENTINEL", "isMachineTranslated":true}},
                    "other":{"stringUnit":{"state":"needs_review","value":""}}
                }}}
            }},
            "Extra": {"localizations":{"fr":unit("Autre"), "fr_Latn_CA":unit("Ignored nonexact spelling")}}
        }),
    );
    let result = audit(&p);
    assert!(result.outcome().is_ok());
    assert_eq!(result.coverage.native_catalogs.fallbacks_used, 4);
    assert_eq!(result.coverage.native_catalogs.checks_passed, 8);
    assert!(result.findings.is_empty());
}

#[test]
fn defects_are_distinct_and_never_echo_catalog_text_or_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(tmp.path(), DEFAULT_POLICY, None);
    catalog(
        &p.root,
        json!({
            "A SECRET_CATALOG_KEY %@": {"localizations":{"fr":unit("PRIVATE_FORMAT_SENTINEL %d")}},
            "B %@": {"localizations":{"fr":unit("%@ %1$d")}},
            "C %@": {"localizations":{"fr":unit("%@ 100%")}},
            "D %@": {"localizations":{"fr":unit("%1$#@missing@")}},
            "E %d": {"localizations":{"fr":{"variations":{"plural":{"one":unit("Un")}}}}},
            "F %d": {"localizations":{"fr":{"variations":{"plural":{"ttt":unit("Un"),"other":unit("%d")}}}}},
            "G": {"localizations":{"fr":{"stringUnit":{"state":"machine_translated","value":"PRIVATE_MACHINE_SENTINEL"}}}},
            "H": {"localizations":{"fr":{"stringUnit":{"state":"new","value":"Draft"}}}},
            "I": {"localizations":{"fr":{"stringUnit":{"state":"needs_review","value":"Draft"}}}},
            "J": {"localizations":{"fr":unit(" ")}},
            "K": {},
            "L": {"localizations":{"en": unit(" "), "fr": unit("Texte")}},
            "M": {"localizations":{"FR":unit("Texte"),"fr":unit("Texte")}}
        }),
    );
    let result = audit(&p);
    assert!(!result.outcome().unwrap_err().blocked);
    assert_eq!(
        codes(&result),
        BTreeSet::from([
            "catalog_argument_mismatch",
            "catalog_printf_invalid",
            "catalog_substitution_invalid",
            "catalog_variant_invalid",
            "catalog_value_machine",
            "catalog_value_new",
            "catalog_value_needs_review",
            "catalog_value_empty",
            "catalog_locale_missing",
            "catalog_source_missing",
            "catalog_locale_invalid",
        ])
    );
    let encoded = serde_json::to_string(&result).unwrap();
    assert!(!encoded.contains("SENTINEL"));
    assert!(!encoded.contains("SECRET_CATALOG_KEY"));
    assert!(encoded.contains(&plan::hash(b"A SECRET_CATALOG_KEY %@")));
    assert!(!result.coverage.native_catalogs.complete);
}

#[test]
fn duplicates_at_any_depth_and_unsupported_versions_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(tmp.path(), DEFAULT_POLICY, None);
    for data in [
        r#"{"version":"1.0","version":"1.0","sourceLanguage":"en","strings":{}}"#,
        r#"{"version":"1.0","sourceLanguage":"en","strings":{
            "secret-duplicate":{"localizations":{"fr":{"stringUnit":{"state":"translated","value":"a","value":"b"}}}}
        }}"#,
        r#"{"version":"1.0","sourceLanguage":"en","strings":{"a":{},"\u0061":{}}}"#,
    ] {
        write_bytes(&p.root, CATALOG, data.as_bytes());
        let result = audit(&p);
        assert_eq!(codes(&result), BTreeSet::from(["catalog_json_invalid"]));
        assert!(result.findings[0].line.is_some());
        assert!(
            !serde_json::to_string(&result)
                .unwrap()
                .contains("secret-duplicate")
        );
    }
    write_json(
        &p.root,
        CATALOG,
        &json!({"version":"2.0","sourceLanguage":"en","strings":{}}),
    );
    assert_eq!(
        codes(&audit(&p)),
        BTreeSet::from(["catalog_schema_invalid"])
    );
}

#[test]
fn policy_aliases_cycles_and_invalid_targets_fail_before_reading_catalogs() {
    let tmp = tempfile::tempdir().unwrap();
    for (catalog_paths, locales, fallbacks, expected) in [
        (
            r#"["Sources/Localizable.xcstrings"]"#,
            r#"["FR-ca", "fr_CA"]"#,
            "{}",
            "catalog_locale_duplicate",
        ),
        (
            r#"["Sources/Localizable.xcstrings"]"#,
            r#"["fr", "en"]"#,
            r#"{fr="en", en="fr"}"#,
            "catalog_fallback_cycle",
        ),
        (
            r#"["Sources/Localizable.xcstrings"]"#,
            r#"["fr", "en"]"#,
            r#"{fr="fr-CA"}"#,
            "catalog_fallback_invalid",
        ),
        (
            r#"["Sources//Localizable.xcstrings"]"#,
            r#"["fr", "en"]"#,
            "{}",
            "catalog_path_invalid",
        ),
        (
            r#"["Sources/Localizable.xcstrings","sources/localizable.xcstrings"]"#,
            r#"["fr", "en"]"#,
            "{}",
            "catalog_path_invalid",
        ),
        (
            r#"["Sources/Localizable.xcstrings"]"#,
            "[]",
            "{}",
            "catalog_policy_limits",
        ),
    ] {
        let p = fixture(
            tmp.path(),
            &format!(
                "[localization]\ncatalogs={catalog_paths}\nlocales={locales}\nfallbacks={fallbacks}\n"
            ),
            None,
        );
        let result = audit(&p);
        assert_eq!(codes(&result), BTreeSet::from([expected]));
        assert_eq!(result.coverage.native_catalogs.files_read, 0);
    }
    assert!(
        plan::Spec::parse("schema_version=1\nscope='app'\n[localization]\ncatalog=[]").is_err()
    );
}

#[test]
fn catalog_accounting_blocks_missing_oversized_or_linked_inputs_and_bounds_findings() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(tmp.path(), DEFAULT_POLICY, None);
    let result = audit(&p);
    assert!(result.outcome().unwrap_err().blocked);
    assert_eq!(codes(&result), BTreeSet::from(["catalog_missing"]));
    assert_eq!(fs::read_dir(&p.root).unwrap().count(), 0);
    write_bytes(&p.root, CATALOG, &[]);
    let path = p.root.join(CATALOG);
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(MAX_FILE + 1)
        .unwrap();
    let result = audit(&p);
    assert!(result.outcome().unwrap_err().blocked);
    assert_eq!(codes(&result), BTreeSet::from(["catalog_byte_limit"]));
    let extra = p.root.join("other.xcstrings");
    fs::rename(&path, &extra).unwrap();
    symlink(&extra, &path).unwrap();
    assert_eq!(codes(&audit(&p)), BTreeSet::from(["catalog_unsafe"]));
    fs::remove_file(&path).unwrap();
    fs::hard_link(&extra, &path).unwrap();
    assert_eq!(codes(&audit(&p)), BTreeSet::from(["catalog_unsafe"]));
    fs::remove_file(&path).unwrap();
    let external = tempfile::tempdir().unwrap();
    fs::rename(p.root.join("Sources"), external.path().join("Sources")).unwrap();
    symlink(external.path().join("Sources"), p.root.join("Sources")).unwrap();
    assert_eq!(codes(&audit(&p)), BTreeSet::from(["catalog_unsafe"]));
    fs::remove_file(p.root.join("Sources")).unwrap();
    let strings = (0..MAX_FINDINGS + 2)
        .map(|i| (format!("String {i}"), json!({})))
        .collect();
    catalog(&p.root, Value::Object(strings));
    let result = audit(&p);
    assert_eq!(result.errors, MAX_FINDINGS + 2);
    assert_eq!(result.findings.len(), MAX_FINDINGS);
    assert!(result.findings_truncated);
    assert!(!result.outcome().unwrap_err().blocked);
}

const INFO: &str = "app-store/metadata/app-info/en-US.json";
const COPY: &str = "app-store/metadata/version/1.2.0/en-US.json";

fn valid_store(root: &Path, eula: &str) {
    write_json(
        root,
        INFO,
        &json!({"name":"Example", "subtitle":"Field guide", "privacyPolicyUrl":"https://example.invalid/privacy"}),
    );
    write_json(
        root,
        COPY,
        &json!({"description":format!("Example text. {eula}"), "keywords":"notebook,writing", "marketingUrl":"https://example.invalid/", "supportUrl":"https://example.invalid/help", "promotionalText":"Example storefront copy"}),
    );
}

#[test]
fn storefront_checks_paired_locales_and_eula_without_release_or_provider_gates() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(
        tmp.path(),
        r#"
[release]
version = "1.2.0"
[metadata]
locales = ["en-US", "fr-FR"]
eula_url = "https://example.invalid/eula"
review_file = "/must-not-read-review.json"
"#,
        Some("en-US"),
    );
    valid_store(&p.root, "https://example.invalid/eula");
    let result = audit(&p);
    assert!(!result.coverage.native_catalogs.configured);
    assert_eq!(result.coverage.storefront_metadata.checks_passed, 1);
    assert_eq!(result.coverage.storefront_metadata.checks_expected, 2);
    assert_eq!(result.unavailable, 2);
    assert!(result.outcome().unwrap_err().blocked);
    let french_info = INFO.replace("en-US", "fr-FR");
    let french_copy = COPY.replace("en-US", "fr-FR");
    fs::copy(p.root.join(INFO), p.root.join(&french_info)).unwrap();
    fs::copy(p.root.join(COPY), p.root.join(&french_copy)).unwrap();
    assert!(audit(&p).outcome().is_ok());
    valid_store(&p.root, "https://example.invalid/PRIVATE_STORE_SENTINEL");
    let result = audit(&p);
    assert_eq!(codes(&result), BTreeSet::from(["storefront_eula_missing"]));
    assert!(!result.outcome().unwrap_err().blocked);
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("PRIVATE_STORE_SENTINEL")
    );
}

#[test]
fn storefront_audit_reads_only_the_selected_version_and_accepts_exact_custom_eula() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(
        tmp.path(),
        r#"
[release]
version = "1.2.0"
[metadata]
eula_url = "https://example.invalid/eula?terms=(en)"
"#,
        Some("en-US"),
    );
    valid_store(&p.root, "https://example.invalid/eula?terms=(en)");
    symlink("1.2.0", p.root.join("app-store/metadata/version/0.9")).unwrap();
    let result = audit(&p);
    assert!(result.outcome().is_ok());
    assert_eq!(result.coverage.storefront_metadata.files_read, 2);
    valid_store(&p.root, "https://example.invalid/eula?terms=(en-US)");
    assert_eq!(
        codes(&audit(&p)),
        BTreeSet::from(["storefront_eula_missing"])
    );
    valid_store(&p.root, "https://example.invalid/eula?terms=(en)");
    write_bytes(
        &p.root,
        INFO,
        br#"{"name":"Example","subtitle":"Field guide","privacyPolicyUrl":"https://example.invalid/private-duplicate","privacyPolicyUrl":"https://example.invalid/privacy"}"#,
    );
    let result = audit(&p);
    assert_eq!(codes(&result), BTreeSet::from(["storefront_json_invalid"]));
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("private-duplicate")
    );
}

#[test]
fn storefront_discovery_selects_unambiguous_version_without_inventing_native_requirements() {
    let tmp = tempfile::tempdir().unwrap();
    let p = fixture(tmp.path(), "", Some("en-US"));
    assert_eq!(
        audit(&p).outcome().unwrap_err().code,
        "localization_missing"
    );
    let invalid_version_path = "app-store/metadata/version/private-invalid-version";
    write_json(
        &p.root,
        &format!("{invalid_version_path}/en-US.json"),
        &json!({}),
    );
    let result = audit(&p);
    assert!(!result.outcome().unwrap_err().blocked);
    assert!(codes(&result).contains("storefront_version_invalid"));
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("private-invalid-version")
    );
    fs::remove_dir_all(p.root.join(invalid_version_path)).unwrap();
    valid_store(
        &p.root,
        "https://www.apple.com/legal/internet-services/itunes/dev/stdeula/",
    );
    assert!(audit(&p).outcome().is_ok());
    let other = COPY.replace("1.2.0", "2.0.0");
    write_json(&p.root, &other, &json!({}));
    let result = audit(&p);
    assert_eq!(
        codes(&result),
        BTreeSet::from(["storefront_version_missing"])
    );
    assert!(result.outcome().unwrap_err().blocked);
    fs::remove_dir_all(p.root.join("app-store/metadata/version/2.0.0")).unwrap();
    let p = fixture(tmp.path(), "", None);
    assert_eq!(
        codes(&audit(&p)),
        BTreeSet::from(["storefront_primary_missing"])
    );
    let p = fixture(
        tmp.path(),
        "[metadata]\nlocales=['en-US','en-us']",
        Some("en-US"),
    );
    assert_eq!(
        codes(&audit(&p)),
        BTreeSet::from(["storefront_locale_invalid"])
    );
}
