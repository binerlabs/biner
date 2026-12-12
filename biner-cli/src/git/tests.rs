use super::*;
use crate::{
    archive_fs,
    git::{REMOTE, repo::Repo},
    operation::Deadline,
};
use std::{
    fs,
    io::Read,
    os::unix::fs::{PermissionsExt, symlink},
    time::{Duration, Instant},
};

fn deadline() -> Deadline {
    Deadline(Instant::now() + Duration::from_secs(30))
}

#[cfg(target_os = "macos")]
struct Fixture {
    _sandbox: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    host: crate::build::BuildHost,
}

#[cfg(target_os = "macos")]
impl Fixture {
    fn new() -> Self {
        let sandbox = tempfile::tempdir().unwrap();
        let base = sandbox.path().canonicalize().unwrap();
        let root = base.join("project");
        let home = base.join("home");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&home).unwrap();
        let mut host = crate::build::BuildHost::system().unwrap();
        host.cwd = root.clone();
        host.home = home.clone();
        let f = Self {
            _sandbox: sandbox,
            root,
            home,
            host,
        };
        f.git(&["init", "--quiet", "--initial-branch=main", "--template="]);
        f.git(&["remote", "add", "origin", REMOTE]);
        fs::create_dir(f.root.join("biner-cli")).unwrap();
        fs::write(
            f.root.join("biner-cli/Cargo.toml"),
            "[package]\nname='biner'\nversion='1.2.3'\n",
        )
        .unwrap();
        f.commit();
        f.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        f.git(&["branch", "--set-upstream-to=origin/main", "main"]);
        f
    }

    fn git(&self, args: &[&str]) {
        let out = repo::command(&self.root).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn commit(&self) {
        self.git(&["add", "--all"]);
        self.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "Synthetic fixture",
        ]);
    }

    fn context(&self) -> Context<'_> {
        let d = deadline();
        let repo = Repo::resolve(Some(&self.root), &self.root, d).unwrap();
        let status = repo.status(d).unwrap();
        Context {
            host: &self.host,
            repo,
            status,
            deadline: d,
        }
    }

    fn fake_github(&self, script: &str, responses: &[(&str, Value)]) -> GitHub {
        let cwd = self.home.join("github-fixture");
        fs::create_dir(&cwd).unwrap();
        for (name, value) in responses {
            fs::write(cwd.join(name), serde_json::to_vec(value).unwrap()).unwrap();
        }
        let executable = cwd.join("gh");
        let mut program = String::from(
            "#!/bin/sh\nset -eu\nheader() { printf 'HTTP/2.0 %s\nContent-Type: application/json\r\n\r\n' \"$1\"; }\nok() { header '200 OK'; /bin/cat \"$1\"; }\nmissing() { header '404 Not Found'; printf '%s' '{\"message\":\"Not Found\"}'; exit 1; }\n",
        );
        program.push_str(script);
        fs::write(&executable, program).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        GitHub::fixture(executable, cwd, deadline())
    }
}

#[test]
#[cfg(target_os = "macos")]
fn canonical_remote_dirty_index_and_divergence() {
    let f = Fixture::new();
    let initial = f.context();
    assert!(!initial.status.dirty);
    let baseline = initial.status.head.clone();
    assert!(Repo::resolve(Some(Path::new("biner-cli")), &f.root, deadline()).is_err());
    fs::write(f.root.join("new"), "not yet committed").unwrap();
    assert!(f.context().status.dirty);
    f.commit();
    let next = f.context();
    assert_eq!(
        next.repo
            .divergence(&next.status.head, &baseline, deadline())
            .unwrap(),
        (1, 0)
    );
    let reported = serde_json::to_value(&next.status).unwrap();
    assert_eq!(reported["upstream"]["ahead"], 1);
    assert_eq!(
        reported["upstream"]["evidence"],
        "local_tracking_ref_not_fetched"
    );
    f.git(&["update-index", "--assume-unchanged", "new"]);
    assert!(f.context().status.dirty);
    f.git(&[
        "config",
        "remote.origin.pushurl",
        "https://github.com/other/biner.git",
    ]);
    assert_eq!(
        Repo::resolve(Some(&f.root), &f.root, deadline())
            .err()
            .unwrap()
            .code,
        "git_identity_unverified"
    );
}

#[test]
#[cfg(target_os = "macos")]
fn exact_tag_and_commit_approval_cannot_be_reused_for_another_action() {
    let f = Fixture::new();
    let ctx = f.context();
    f.git(&["tag", "v1.2.30"]);
    assert!(!ctx.repo.has_tag("v1.2.3", ctx.deadline).unwrap());
    f.git(&["tag", "v1.2.3"]);
    assert!(ctx.repo.has_tag("v1.2.3", ctx.deadline).unwrap());
    let state = json!({"head":ctx.status.head,"branch":"main"});
    let digest = plan::authorize(ctx.host, &ctx.repo.root, RELEASE, &state, None, false).unwrap();
    let mut remote = Remote::default();
    remote.apply.execute = true;
    remote.apply.approve = Some(digest.clone());
    assert_eq!(
        existing_approval::<Value>(&ctx, &remote, RELEASE).unwrap(),
        Some(state)
    );
    assert_eq!(
        existing_approval::<Value>(&ctx, &remote, PR)
            .unwrap_err()
            .code,
        "stale_plan"
    );
    fs::write(f.root.join("changed"), "one commit later").unwrap();
    f.commit();
    assert_eq!(
        recheck(&ctx, BASE, &ctx.status.head).unwrap_err().code,
        "stale_plan"
    );
    assert_eq!(
        progress(&ctx, "approval", &digest).unwrap().1.approval,
        digest
    );
}

#[test]
fn release_archive_has_one_executable_and_hashes_the_exact_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let binary = temp.path().join("native");
    let archive = temp.path().join("biner-v1.2.3-aarch64-apple-darwin.zip");
    let bytes = b"synthetic executable bytes for the archive contract\n";
    fs::write(&binary, bytes).unwrap();
    let digest = checks::write_zip(&archive, &binary, deadline()).unwrap();
    assert_eq!(digest, plan::hash(bytes));
    let mut zip = zip::ZipArchive::new(fs::File::open(archive).unwrap()).unwrap();
    assert_eq!(zip.len(), 1);
    let mut entry = zip.by_name("biner").unwrap();
    assert_eq!(entry.unix_mode().unwrap() & 0o170777, 0o100755);
    let mut extracted = Vec::new();
    entry.read_to_end(&mut extracted).unwrap();
    assert_eq!(extracted, bytes);
}

#[test]
#[cfg(target_os = "macos")]
fn release_identity_and_notes_refuse_wrong_source_and_links() {
    let f = Fixture::new();
    let ctx = f.context();
    let target = "aarch64-apple-darwin";
    let mut identity = json!({"revision":ctx.status.head,"version":"1.2.3","target":target,"dirty":false,"build_type":"release","schema_version":1,"capability_revision":2});
    assert_eq!(
        checks::identity(&identity, &ctx.status, target).unwrap(),
        (1, 2)
    );
    identity["dirty"] = json!(true);
    assert!(checks::identity(&identity, &ctx.status, target).is_err());
    let content = f.home.join("release-notes.md");
    fs::write(&content, "Changelog\n").unwrap();
    let alias = f.home.join("alias");
    symlink(&content, &alias).unwrap();
    assert_eq!(
        repo::text_input(&alias, 1024).unwrap_err().code,
        "git_input_unverified"
    );
    assert_eq!(repo::text_input(&content, 1024).unwrap(), "Changelog\n");
}

#[test]
fn missing_or_wrong_app_required_check_cannot_use_local_proof() {
    let head = "abcd1234abcd1234abcd1234abcd1234abcd1234";
    let branch = json!({"protected":true,"protection":{"required_status_checks":{"enforcement_level":"off"}}});
    let requirements = github::requirements(&branch, &[json!({"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"build","integration_id":51}]}})]).unwrap();
    let mut checks = vec![
        json!({"name":"build","head_sha":head,"status":"completed","conclusion":"success","app":{"id":50}}),
    ];
    let statuses = vec![json!({"context":"build","state":"success"})];
    assert_eq!(
        github::verify_checks(head, &requirements, &checks, &statuses)
            .unwrap_err()
            .code,
        "github_required_checks_unverified"
    );
    checks[0]["app"]["id"] = json!(51);
    github::verify_checks(head, &requirements, &checks, &statuses).unwrap();
    checks[0]["head_sha"] = json!("other");
    assert!(github::verify_checks(head, &requirements, &checks, &statuses).is_err());
}

#[test]
fn release_assets_disallow_duplicate_missing_digests_or_wrong_bytes() {
    let expected = [checks::Asset {
        name: "biner-manifest.json".into(),
        size: 128,
        sha256: "9".repeat(64),
    }];
    assert_eq!(
        github::compare_assets(&expected, &[]).unwrap(),
        ["biner-manifest.json"]
    );
    let asset = json!({"name":"biner-manifest.json","state":"uploaded","size":128,"digest":format!("sha256:{}", "9".repeat(64))});
    assert!(
        github::compare_assets(&expected, std::slice::from_ref(&asset))
            .unwrap()
            .is_empty()
    );
    assert!(github::compare_assets(&expected, &[asset.clone(), asset.clone()]).is_err());
    let mut mismatch = asset;
    mismatch["digest"] = Value::Null;
    assert!(github::compare_assets(&expected, &[mismatch]).is_err());
}

fn repository_fixture() -> Value {
    json!({"id":99,"full_name":REPOSITORY,"owner":{"login":"binerlabs"},"default_branch":"main","private":true,"visibility":"private","permissions":{"push":true},"archived":false,"disabled":false,"fork":false})
}

#[test]
fn remote_target_requires_exact_actor_and_private_repository() {
    let user = json!({"id":42,"login":"reviewer"});
    assert!(github::identity(&user, &repository_fixture(), "other").is_err());
    let mut repository = repository_fixture();
    assert_eq!(
        github::identity(&user, &repository, "reviewer")
            .unwrap()
            .repository_id,
        99
    );
    repository["visibility"] = json!("public");
    assert!(github::identity(&user, &repository, "reviewer").is_err());
    repository["visibility"] = json!("private");
    repository["owner"]["login"] = json!("someone-else");
    assert!(github::identity(&user, &repository, "reviewer").is_err());
}

#[test]
#[cfg(target_os = "macos")]
fn pr_reconciles_lost_creation_reply_without_posting_again() {
    let f = Fixture::new();
    let base = f.context().status.head;
    f.git(&["checkout", "--quiet", "-b", "feat/reviewed"]);
    fs::write(f.root.join("new"), "reviewed change").unwrap();
    f.commit();
    let ctx = f.context();
    let head = ctx.status.head.clone();
    let payload = json!({"number":3,"state":"open","draft":false,"title":"Reviewed","body":"Notes","user":{"login":"reviewer","id":42},"head":{"ref":"feat/reviewed","sha":head,"repo":{"id":99}},"base":{"ref":"main","sha":base,"repo":{"id":99}}});
    let gh = f.fake_github(
        r#"
[ "$1" = api ] || exit 89
case "$6 $9" in
  'GET user') ok user.json ;;
  'GET repos/binerlabs/biner') ok repo.json ;;
  'GET repos/binerlabs/biner/git/ref/heads/main') ok base.json ;;
  'GET repos/binerlabs/biner/git/ref/heads/feat/reviewed') ok head.json ;;
  'GET repos/binerlabs/biner/pulls')
    if [ -f pr-created ]; then ok pulls.json; else header '200 OK'; printf '[]'; fi ;;
  'POST repos/binerlabs/biner/pulls')
    printf 'POST\n' >> writes; /usr/bin/touch pr-created; exit 1 ;;
  *) exit 88 ;;
esac
"#,
        &[
            ("user.json", json!({"id":42,"login":"reviewer"})),
            ("repo.json", repository_fixture()),
            (
                "base.json",
                json!({"ref":"refs/heads/main","object":{"type":"commit","sha":base}}),
            ),
            (
                "head.json",
                json!({"ref":"refs/heads/feat/reviewed","object":{"type":"commit","sha":head}}),
            ),
            ("pulls.json", json!([payload])),
        ],
    );
    let p = PrPlan {
        identity: github::Identity {
            repository_id: 99,
            actor_id: 42,
            actor: "reviewer".into(),
        },
        branch: "feat/reviewed".into(),
        base: BASE.into(),
        base_head: base,
        head: head.clone(),
        previous_head: Some(head.clone()),
        title: "Reviewed".into(),
        body: "Notes".into(),
        diff_summary: "1 file changed".into(),
        ahead: 1,
        behind: 0,
        actions: vec!["open_pr_without_merging".into()],
    };
    let mut r = GitReport::new("git pr");
    for _ in 0..2 {
        execute_pr(&ctx, &mut r, &gh, &p, &"c".repeat(64), Some(&head)).unwrap();
        assert_eq!(r.result["readback"]["number"], 3);
    }
    assert_eq!(
        fs::read_to_string(f.home.join("github-fixture/writes")).unwrap(),
        "POST\n"
    );
}

#[test]
#[cfg(target_os = "macos")]
fn release_reconciles_partial_upload_and_lost_publish_reply() {
    let f = Fixture::new();
    let ctx = f.context();
    let head = ctx.status.head.clone();
    let files = [
        "biner-manifest.json",
        "biner-provenance.json",
        "biner-v1.2.3-aarch64-apple-darwin.zip",
        "SHA256SUMS",
    ];
    let bundle = f.home.join("bundle");
    fs::create_dir(&bundle).unwrap();
    let assets = files
        .iter()
        .map(|name| {
            let path = bundle.join(name);
            fs::write(&path, name).unwrap();
            checks::Asset {
                name: (*name).into(),
                size: name.len() as u64,
                sha256: archive_fs::digest_file(&path, ctx.deadline).unwrap(),
            }
        })
        .collect::<Vec<_>>();
    let artifact = &assets[2];
    let receipt: checks::Receipt = serde_json::from_value(json!({"schema_version":1,"revision":head,"version":"1.2.3","toolchain":"fixture","steps":["format","lint","test","build"],"bundle":"bundle-fixture","assets":assets,"artifact":{"target":"aarch64-apple-darwin","archive":artifact.name,"archive_sha256":artifact.sha256,"binary_sha256":"fixture","capability_schema_version":1,"capability_revision":2}})).unwrap();
    let plan = ReleasePlan {
        identity: github::Identity {
            repository_id: 99,
            actor_id: 42,
            actor: "reviewer".into(),
        },
        branch: BASE.into(),
        head: head.clone(),
        version: "1.2.3".into(),
        tag: "v1.2.3".into(),
        notes: "Exact changelog".into(),
        assets,
        required_checks: vec![],
        actions: vec![],
    };
    let draft = json!({"id":5,"tag_name":plan.tag,"name":plan.tag,"target_commitish":head,"body":plan.notes,"draft":true,"prerelease":false,"author":{"id":42,"login":"reviewer"}});
    let mut published = draft.clone();
    published["draft"] = json!(false);
    let observed = plan.assets.iter().map(|asset| json!({"name":asset.name,"size":asset.size,"state":"uploaded","digest":format!("sha256:{}", asset.sha256)})).collect::<Vec<_>>();
    let gh = f.fake_github(r#"
if [ "$1" = release ]; then
  case "$2" in
    create)
      [ "$3" = v1.2.3 ] && [ "$4" = --repo ] && [ "$5" = github.com/binerlabs/biner ] && [ "$6" = --target ] && [ "$7" = "$(/bin/cat expected-sha)" ] || exit 87
      printf 'draft\n' >> writes; /usr/bin/touch draft; exit 1 ;;
    upload)
      [ "$#" = 6 ] && [ "${6##*/}" = SHA256SUMS ] || exit 86
      printf 'upload\n' >> writes; /usr/bin/touch uploaded; exit 1 ;;
    *) exit 89 ;;
  esac
fi
[ "$1" = api ] || exit 88
case "$6 $9" in
  'GET user') ok user.json ;;
  'GET repos/binerlabs/biner') ok repo.json ;;
  'GET repos/binerlabs/biner/git/ref/heads/main') ok base.json ;;
  'GET repos/binerlabs/biner/branches/main') ok branch.json ;;
  'GET repos/binerlabs/biner/rules/branches/main') ok empty.json ;;
  'GET repos/binerlabs/biner/git/ref/tags/v1.2.3')
    if [ -f published ]; then ok tag.json; else missing; fi ;;
  'GET repos/binerlabs/biner/releases')
    if [ -f published ]; then ok published.json; elif [ -f draft ]; then ok draft.json; else ok empty.json; fi ;;
  'GET repos/binerlabs/biner/releases/5/assets')
    if [ -f uploaded ]; then ok assets.json; else ok partial.json; fi ;;
  'PATCH repos/binerlabs/biner/releases/5')
    [ -f uploaded ] || exit 85
    printf 'publish\n' >> writes; /usr/bin/touch published; exit 1 ;;
  *) exit 89 ;;
esac
"#, &[
        ("user.json", json!({"id":42,"login":"reviewer"})), ("repo.json", repository_fixture()),
        ("base.json", json!({"ref":"refs/heads/main","object":{"type":"commit","sha":head}})),
        ("branch.json", json!({"name":"main","commit":{"sha":head},"protected":false})),
        ("tag.json", json!({"ref":"refs/tags/v1.2.3","object":{"type":"commit","sha":head}})),
        ("empty.json", json!([])), ("draft.json", json!([draft])), ("published.json", json!([published])),
        ("partial.json", json!(observed[..3])), ("assets.json", json!(observed)),
    ]);
    let fake_dir = f.home.join("github-fixture");
    fs::write(fake_dir.join("expected-sha"), &head).unwrap();
    let mut r = GitReport::new("git release");
    execute_release(
        &ctx,
        &mut r,
        &gh,
        &plan,
        ReleaseInputs {
            receipt: &receipt,
            bundle: &bundle,
            approval: &"c".repeat(64),
            observed: None,
        },
    )
    .unwrap();
    assert_eq!(r.result["readback"]["tag_commit"], head);
    assert_eq!(r.result["readback"]["published"], true);
    assert_eq!(
        fs::read_to_string(fake_dir.join("writes")).unwrap(),
        "draft\nupload\npublish\n"
    );
    assert_eq!(
        finish_release(&mut r, &gh, &plan, &published, Some(&"0".repeat(40)))
            .unwrap_err()
            .code,
        "mutation_unresolved"
    );
    let staged = f.home.join("staged");
    fs::create_dir(&staged).unwrap();
    fs::write(
        bundle.join("biner-manifest.json"),
        b"changed after approval",
    )
    .unwrap();
    assert_eq!(
        checks::stage_release_assets(&receipt, &bundle, &staged, ctx.deadline)
            .unwrap_err()
            .code,
        "git_check_proof_missing"
    );
}

#[test]
fn workflow_is_manual_read_only_and_checks_source_without_a_simulator() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/workflows/biner-local-checks.yml");
    let yaml: serde_yaml_ng::Value =
        serde_yaml_ng::from_reader(fs::File::open(path).unwrap()).unwrap();
    let on = yaml["on"].as_mapping().unwrap();
    assert_eq!(on.len(), 1);
    assert!(on.contains_key("workflow_dispatch"));
    assert_eq!(yaml["permissions"].as_mapping().unwrap().len(), 1);
    assert_eq!(yaml["permissions"]["contents"].as_str(), Some("read"));
    assert_eq!(
        yaml["concurrency"]["cancel-in-progress"].as_bool(),
        Some(true)
    );
    let jobs = yaml["jobs"].as_mapping().unwrap();
    assert_eq!(jobs.len(), 1);
    let job = &yaml["jobs"]["linux-source"];
    assert_eq!(job["runs-on"].as_str(), Some("ubuntu-24.04"));
    assert_eq!(
        job["if"].as_str(),
        Some("github.repository == 'binerlabs/biner' && github.ref == 'refs/heads/main'")
    );
    let checkout = &job["steps"][0];
    let pin = checkout["uses"]
        .as_str()
        .unwrap()
        .strip_prefix("actions/checkout@")
        .unwrap();
    assert!(repo::parse_sha(pin).is_ok());
    assert_eq!(
        checkout["with"]["persist-credentials"].as_bool(),
        Some(false)
    );
}
