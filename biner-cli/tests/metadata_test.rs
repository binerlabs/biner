use serde_json::Value;
use std::{fs, process::Command};

#[test]
fn local_inventory_pairs_locales_without_credentials_or_review_data_leaks() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("Notebook");
    let info = root.join("app-store/metadata/app-info");
    let release = root.join("app-store/metadata/version/1.2");
    fs::create_dir_all(&info).unwrap();
    fs::create_dir_all(&release).unwrap();
    fs::write(root.join("biner.toml"), "[integrations]\n").unwrap();
    let copy = r#"{"name":"Field Notes","subtitle":"On your device","privacyPolicyUrl":"https://example.org/privacy/"}"#;
    fs::write(info.join("en-US.json"), copy).unwrap();
    fs::write(info.join("id.json"), copy).unwrap();
    fs::write(release.join("id.json"), r#"{"description":"Notebook https://www.apple.com/legal/internet-services/itunes/dev/stdeula/","supportUrl":"https://example.org/support/","marketingUrl":"https://example.org/","promotionalText":"Keep notes together.","keywords":"notes,notebook"}"#).unwrap();
    let run = |code| {
        let output = Command::new(env!("CARGO_BIN_EXE_biner"))
            .current_dir(&root)
            .args(["metadata", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stderr.is_empty());
        assert_eq!(output.stdout.last(), Some(&b'\n'));
        assert_eq!(output.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let plan = run(0);
    assert_eq!(
        plan["result"]["inventory"]["locales"],
        serde_json::json!(["id"])
    );
    assert!(
        plan["result"]["blockers"]
            .to_string()
            .contains("en-US.json")
    );
    assert!(plan["result"]["approval_digest"].is_null());
    assert!(!release.join("en-US.json").exists());
    assert!(!root.join(".asc").exists());
    fs::write(info.join("id.json"), r#"{"name":"PRIVATE_SENTINEL"}"#).unwrap();
    let failure = run(1);
    assert_eq!(failure["failure"]["code"], "metadata_invalid");
    assert!(!failure.to_string().contains("PRIVATE_SENTINEL"));
}

#[test]
fn metadata_rejects_unapproved_command_shapes() {
    for args in [
        &["--plan", "--execute"][..],
        &["--event"],
        &["--approve", "digest"],
        &["--timeout", "0"],
        &["--timeout", "3601"],
        &["--submit"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_biner"))
            .args(["metadata", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
    }
}
