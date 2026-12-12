use super::*;
fn scope(root: &Path, submit: bool) -> Scope {
    Scope {
        inputs: Inputs {
            root: root.into(),
            identity: Identity {
                bundle_id: "org.example.delivery".into(),
                version: "1.0".into(),
                build_number: "8".into(),
                platform: archive::Platform::Ios,
            },
            team: "EXAMPLETEAM".into(),
            app: "123456".into(),
            scheme: "App".into(),
            target: "App".into(),
            mode: "automatic".into(),
            date: None,
            setup: "services".into(),
            qa: "source".into(),
            site: Some("web".into()),
            metadata: "content".into(),
        },
        actions: Actions::default(),
        submit,
    }
}
#[test]
fn ship_resumes_evidence_and_pending_without_duplicate_delivery() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let id = "run-0123456789abcdefghij";
    let dir = root.join(id);
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let file = dir.join("run.json");
    let scope = scope(&root, true);
    let mut run = Run::new(id.into(), scope.clone(), "submit".into());
    let mut seen = Vec::new();
    let mut counts = [0; 5];
    for pass in 0..=4 {
        let result = drive(&file, &mut run, |stage, run| {
            seen.push(stage);
            match stage {
                Build if run.candidate.is_none() => {
                    counts[0] += 1;
                    run.candidate = Some(root.join("candidate.json"))
                }
                Qa if pass == 0 => {
                    return Err(Failed::blocked(
                        "visual_qa_missing",
                        "review actual captures",
                    ));
                }
                Deploy if pass == 1 => {
                    run.remote["deployment_id"] = json!("v1");
                    return Err(Failed::blocked("pending_domain", "check TLS"));
                }
                Deploy => assert_eq!(run.remote["deployment_id"], "v1"),
                Archive if run.archive.is_none() => {
                    counts[1] += 1;
                    run.archive = Some(root.join("App.xcarchive"))
                }
                BindQa => {
                    assert!(run.archive.is_some());
                    assert!(run.candidate.is_some())
                }
                Release if pass == 2 => {
                    return Err(Failed::blocked("qa_evidence_missing", "attest"));
                }
                Release if pass == 3 => {
                    counts[2] += 1;
                    run.remote["upload_id"] = json!("upload");
                    return Err(Failed::blocked("asc_processing", "wait"));
                }
                Release => {
                    assert_eq!(run.remote["upload_id"], "upload");
                    counts[3] += 1
                }
                Submit => {
                    counts[4] += 1;
                    run.delivery = Some("SUBMITTED".into())
                }
                _ => (),
            }
            Ok(())
        });
        run = Run::load(&root, id).unwrap();
        run.check(&scope, "submit").unwrap();
        if pass < 4 {
            assert!(result.unwrap_err().blocked);
            assert_eq!(*seen.last().unwrap(), [Qa, Deploy, Release, Release][pass]);
            assert!(!seen.contains(&Submit));
        } else {
            result.unwrap();
            assert_eq!(seen, STEPS);
            assert_eq!(run.delivery.as_deref(), Some("SUBMITTED"));
        }
        seen.clear();
    }
    assert_eq!(counts, [1, 1, 1, 1, 1]);
}
#[test]
fn previously_verified_changes_cannot_run_again_after_interrupted_revalidation() {
    let digest = Some("approved".to_owned());
    let mut stage = Stage::new(Deploy);
    assert_eq!(options(&digest, &stage).apply.approve, digest);
    stage.set("PASS", "executed", None);
    stage.set("NOT_TESTED", "skipped", Some("earlier gate blocked"));
    stage.set("PENDING", "executed", None);
    assert!(options(&digest, &stage).apply.approve.is_none());
}
#[test]
fn ship_attach_cannot_escalate_or_resume_changed_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut host = plan::host().unwrap();
    host.home = root.clone();
    let app = root.join("app");
    fs::create_dir(&app).unwrap();
    let approved = scope(&app, false);
    let id = plan::authorize(&host, &app, Scope::command(false), &approved, None, false).unwrap();
    let mut run = Run::new(
        "run-0123456789abcdefghij".into(),
        approved.clone(),
        id.clone(),
    );
    let checked: Scope = plan::approved(&host, &app, Scope::command(false), &id).unwrap();
    assert_eq!(approved, checked);
    assert!(plan::approved::<Scope>(&host, &app, Scope::command(true), &id).is_err());
    let mut changed = approved.clone();
    changed.inputs.qa = "edited".into();
    assert!(run.check(&changed, &id).is_err());
    changed = approved.clone();
    changed.inputs.target = "foreign".into();
    assert!(run.check(&changed, &id).is_err());
    assert!(run.check(&scope(&app, true), &id).is_err());
    let mut visited = Vec::new();
    drive(&root.join("run.json"), &mut run, |step, _| {
        visited.push(step);
        Ok(())
    })
    .unwrap();
    assert!(!visited.contains(&Submit));
    assert!(visited.contains(&Release));
    assert!(run_id("../bad").is_err());
}
