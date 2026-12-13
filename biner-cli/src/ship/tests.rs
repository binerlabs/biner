use super::*;
use std::time::{Duration, Instant};

struct Fixture {
    _temp: tempfile::TempDir,
    selected: Selection,
    version_id: String,
    setup_diff: Option<String>,
    deploy_diff: Option<String>,
    metadata_diff: Option<String>,
    site: bool,
    pending_domain: bool,
    deployment: String,
    writes: Vec<&'static str>,
    asc: release::tests::Fixture,
    modes: Vec<release::Mode>,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("app");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("App.swift"), "struct FixtureApp {}").unwrap();
        Self {
            _temp: temp,
            selected: Selection {
                bundle: root.join("App.xcodeproj"),
                root,
                identity: Identity {
                    bundle_id: "test.example.app".into(),
                    version: "1.2.3".into(),
                    build_number: "42".into(),
                    platform: archive::Platform::Ios,
                },
                team: "TESTTEAM01".into(),
                app: "123456789".into(),
                scheme: "App".into(),
                target: "App".into(),
                mode: "manual".into(),
                date: None,
            },
            version_id: "version-1".into(),
            setup_diff: Some(plan::hash(b"setup")),
            deploy_diff: Some(plan::hash(b"deploy")),
            metadata_diff: Some(plan::hash(b"metadata")),
            site: true,
            pending_domain: false,
            deployment: "deployment-1".into(),
            writes: vec![],
            asc: release::tests::Fixture::new(),
            modes: vec![],
        }
    }

    fn host(&self) -> BuildHost {
        let mut host = plan::host().unwrap();
        host.home = self.selected.root.parent().unwrap().to_owned();
        host.cwd.clone_from(&self.selected.root);
        host
    }

    fn invoke(&mut self, args: &Args) -> (Outcome, Report<ResultFields>) {
        let host = self.host();
        let mut report: Report<ResultFields> = Report::new("ship");
        report.result.release_mode = Some(self.selected.mode.clone());
        let result = perform(
            &host,
            &host.cwd,
            Deadline(Instant::now() + Duration::from_secs(10)),
            args,
            &mut report,
            self,
        );
        (result, report)
    }

    fn plan(&mut self) -> (String, String) {
        let (result, report) = self.invoke(&args(None, false));
        result.unwrap();
        assert_eq!(report.status, "PLANNED");
        assert!(self.writes.is_empty() && self.asc.mutations().is_empty());
        assert!(!self.selected.root.join("candidate.json").exists());
        let attach = report.result.approval_digest.unwrap();
        let submit = report.result.submit_approval_digest.unwrap();
        assert_ne!(attach, submit);
        (attach, submit)
    }

    fn checkpoint(&self, id: &str) -> Run {
        let host = self.host();
        Run::load(&plan::dir(&host, &host.cwd, "runs").unwrap(), id).unwrap()
    }

    fn source(&self) -> String {
        plan::hash(&fs::read(self.selected.root.join("App.swift")).unwrap())
    }

    fn attest(&self, items: &[&str]) -> PathBuf {
        let path = self.selected.root.join("attestation.json");
        let evidence = json!({
            "schema_version": 1,
            "identity": self.selected.identity,
            "archive_sha256": self.asc.archive_sha256(),
            "source_lineage": self.source(),
            "simulator_tests": {"status":"PASS","evidence":"xcresult"},
            "visual_qa": {"status":"PASS","evidence":"visual"},
            "privacy_and_review_requirements": {"status":"PASS","evidence":"privacy"},
            "approved_release_mode": "manual",
            "approved_existing_review_item_ids": items,
        });
        operation::save_receipt(&path, &evidence).unwrap();
        path
    }
}

fn args(digest: Option<String>, submit: bool) -> Args {
    Args {
        common: Common {
            project: None,
            json: true,
            timeout: 10,
        },
        remote: Remote {
            auth: digest.is_none(),
            apply: Apply {
                execute: digest.is_some(),
                approve: digest,
                plan: false,
            },
        },
        submit,
        resume: None,
        visual_report: None,
        qa_evidence: None,
    }
}

// The adapters simulate external state. The actual ship planner, private
// approvals, stage driver, checkpoints and ASC release engine run unchanged.
fn apply(
    remote: &Remote,
    diff: &mut Option<String>,
    writes: &mut Vec<&'static str>,
    action: &'static str,
) -> Option<String> {
    if remote.apply.execute {
        assert_eq!(
            &remote.apply.approve, diff,
            "unexpected authority for {action}"
        );
        if let Some(digest) = diff.take() {
            writes.push(action);
            return Some(digest);
        }
    } else {
        assert!(remote.auth && remote.apply.approve.is_none());
    }
    diff.clone()
}

impl Operations for Fixture {
    fn preflight(&self) -> Outcome<Selection> {
        Ok(self.selected.clone())
    }

    fn site_requested(&self) -> bool {
        self.site
    }

    fn setup(&mut self, remote: &Remote, report: &mut Report<setup::ResultFields>) -> Outcome {
        report.result.fingerprint = plan::hash(b"services");
        report.result.approval_digest =
            apply(remote, &mut self.setup_diff, &mut self.writes, "setup");
        let pending = self.setup_diff.is_some();
        report.result.services.push(setup::Observation {
            stage: "asc",
            status: if pending { "BLOCKED" } else { "PASS" },
            freshness: "fresh",
            failure_category: pending.then_some("approval_required"),
            later_checks: &[],
            deferred: vec![],
            reconciled_actions: vec![],
            disposition: if remote.apply.execute {
                "executed"
            } else {
                "planned"
            },
            reason: None,
            next_action: None,
            artifacts: vec![],
            evidence: json!({"version":{"id":self.version_id}}),
            actions: if pending {
                vec![crate::providers::Change {
                    kind: "catalog".into(),
                    target: self.selected.app.clone(),
                    before: Value::Null,
                    after: json!("product"),
                }]
            } else {
                vec![]
            },
            observed_at: operation::now(),
        });
        Ok(())
    }

    fn qa(
        &mut self,
        report: &mut Report<qa::ResultFields>,
        planning: bool,
        candidate: Option<&Path>,
        visual: Option<&Path>,
    ) -> Outcome {
        let source = self.source();
        report.result.fingerprint.clone_from(&source);
        if planning {
            assert!(candidate.is_none() && visual.is_none());
            return Ok(());
        }
        let path = self.selected.root.join("candidate.json");
        if let Some(existing) = candidate {
            assert_eq!(existing, path);
            let saved: String = operation::read_receipt(existing)?;
            if saved != source {
                return Err(plan::stale());
            }
        } else {
            self.writes.push("build");
            operation::save_receipt(&path, &source)?;
            report.result.built = true;
        }
        report.result.candidate = Some(path);
        let review = self.selected.root.join("visual.json");
        if visual.is_some() {
            operation::save_receipt(&review, &source)?;
        }
        if !review.exists() {
            return Err(Failed::blocked("visual_qa_missing", "Review captures."));
        }
        Ok(())
    }

    fn deploy(&mut self, remote: &Remote, report: &mut Report<deploy::ResultFields>) -> Outcome {
        assert!(self.site);
        report.result.fingerprint = plan::hash(b"site");
        report.result.approval_digest =
            apply(remote, &mut self.deploy_diff, &mut self.writes, "deploy");
        if self.deploy_diff.is_none() {
            report.result.deployment_id = Some(self.deployment.clone());
            report.result.version_id = Some("worker-version".into());
            if self.pending_domain {
                report.result.state = "PENDING_DOMAIN";
                if remote.apply.execute {
                    return Err(Failed::blocked("pending_domain", "Check TLS."));
                }
                report.result.blockers.push("Check TLS.".into());
            } else {
                report.result.state = "LIVE_VERIFIED";
            }
        }
        Ok(())
    }

    fn metadata(
        &mut self,
        remote: &Remote,
        report: &mut Report<metadata::ResultFields>,
    ) -> Outcome {
        report.result.fingerprint = plan::hash(b"storefront");
        if self.asc.mutations().contains(&"submit") {
            assert!(!remote.apply.execute);
            report.result.blocked_reason = Some("metadata_not_editable");
            report
                .result
                .blockers
                .push("Version is not editable.".into());
            return Ok(());
        }
        report.result.version_id = Some(self.version_id.clone());
        report.result.approval_digest = apply(
            remote,
            &mut self.metadata_diff,
            &mut self.writes,
            "metadata",
        );
        Ok(())
    }

    fn archive(&mut self, existing: Option<&Path>, _: &Selection) -> Outcome<(PathBuf, String)> {
        let path = self.selected.root.join("App.xcarchive");
        if let Some(existing) = existing {
            assert_eq!(existing, path);
        } else {
            self.writes.push("archive");
            fs::create_dir(&path)?;
        }
        Ok((path, self.asc.archive_sha256().into()))
    }

    fn bind(&mut self, candidate: &Path, archive: &Path, fingerprint: &str) -> Outcome {
        let source: String = operation::read_receipt(candidate)?;
        assert_eq!(source, fingerprint);
        assert!(archive.is_dir());
        operation::save_receipt(&candidate.with_file_name("bound-candidate.json"), &source)?;
        Ok(())
    }

    fn release(
        &mut self,
        archive: &Path,
        mode: release::Mode,
        evidence: &Path,
        approval: release::ShipApproval<'_>,
        report: &mut Report<release::ResultFields>,
    ) -> Outcome {
        assert!(archive.is_dir());
        assert!(self.selected.root.join("bound-candidate.json").is_file());
        self.modes.push(mode);
        self.asc.ship(mode, evidence, approval, report)
    }
}

#[test]
fn ship_resumes_visual_domain_evidence_processing_and_lost_submission_reply() {
    let mut f = Fixture::new();
    let (_, submit) = f.plan();
    let mut request = args(Some(submit), true);
    let (result, blocked) = f.invoke(&request);
    assert_eq!(result.unwrap_err().code, "visual_qa_missing");
    assert_eq!(blocked.result.stages[Qa as usize].status, "BLOCKED");
    assert_eq!(f.writes, ["setup", "build"]);
    assert!(f.modes.is_empty());
    let id = blocked.result.run_id.unwrap();
    let (result, replay) = f.invoke(&request);
    assert_eq!(result.unwrap_err().code, "ship_resume_required");
    assert_eq!(replay.result.run_id.as_ref(), Some(&id));
    request.resume = Some(id.clone());
    request.visual_report = Some("comparison.json".into());
    f.pending_domain = true;
    let (result, pending) = f.invoke(&request);
    assert_eq!(result.unwrap_err().code, "pending_domain");
    assert_eq!(pending.result.stages[Deploy as usize].status, "PENDING");
    assert_eq!(f.writes, ["setup", "build", "deploy"]);
    request.visual_report = None;
    let (result, waiting) = f.invoke(&request);
    assert_eq!(result.unwrap_err().code, "pending_domain");
    assert_eq!(waiting.result.stages[Deploy as usize].status, "PENDING");
    f.pending_domain = false;
    f.deployment = "foreign".into();
    assert_eq!(f.invoke(&request).0.unwrap_err().code, "stale_plan");
    f.deployment = "deployment-1".into();
    let (result, blocked) = f.invoke(&request);
    assert_eq!(result.unwrap_err().code, "qa_evidence_missing");
    assert_eq!(blocked.result.stages[BindQa as usize].status, "PASS");
    assert!(f.modes.is_empty());
    request.qa_evidence = Some(f.attest(&["foreign-item"]));
    assert_eq!(
        f.invoke(&request).0.unwrap_err().code,
        "asc_review_items_conflict"
    );
    assert!(f.asc.mutations().is_empty());
    request.qa_evidence = Some(f.attest(&[]));
    f.asc.processing(true);
    let (result, processing) = f.invoke(&request);
    assert_eq!(result.unwrap_err().code, "asc_processing");
    assert_eq!(
        processing.result.delivery_state.as_deref(),
        Some("PROCESSING")
    );
    assert_eq!(f.asc.mutations(), ["upload"]);
    let prior = f.checkpoint(&id);
    request.qa_evidence = None;
    assert_eq!(
        f.invoke(&request).0.unwrap_err().code,
        "qa_evidence_missing"
    );
    let still_pending = f.checkpoint(&id);
    assert_eq!(still_pending.remote.upload_id.as_deref(), Some("upload-1"));
    assert_eq!(still_pending.ipa_sha256, prior.ipa_sha256);
    request.qa_evidence = Some(f.attest(&[]));
    f.asc.processing(false);
    f.asc.interrupt_submit();
    let (result, interrupted) = f.invoke(&request);
    assert_eq!(result.unwrap_err().code, "cancelled");
    assert_eq!(interrupted.result.stages[Release as usize].status, "PASS");
    assert_eq!(interrupted.result.stages[Submit as usize].status, "FAIL");
    let (result, delivered) = f.invoke(&request);
    result.unwrap();
    assert_eq!(
        delivered.result.delivery_state.as_deref(),
        Some("SUBMITTED")
    );
    assert_eq!(
        delivered.result.stages[DeliveryState as usize].status,
        "PENDING"
    );
    assert_eq!(
        delivered.result.stages[Archive as usize].disposition,
        "reused"
    );
    f.invoke(&request).0.unwrap();
    assert_eq!(
        f.writes,
        ["setup", "build", "deploy", "metadata", "archive"]
    );
    assert_eq!(
        f.asc.mutations(),
        ["upload", "attach", "create_draft", "add_item", "submit"]
    );
    assert_eq!(
        f.modes
            .iter()
            .filter(|&&mode| mode == release::Mode::Submit)
            .count(),
        1
    );
}

#[test]
fn attach_cannot_be_promoted_and_never_submits_even_on_replay() {
    let mut f = Fixture::new();
    f.site = false;
    let (attach, submit) = f.plan();
    let mut request = args(Some(attach), true);
    assert_eq!(f.invoke(&request).0.unwrap_err().code, "stale_plan");
    assert!(f.writes.is_empty());
    request.submit = false;
    request.visual_report = Some("comparison.json".into());
    request.qa_evidence = Some(f.attest(&[]));
    let (result, attached) = f.invoke(&request);
    result.unwrap();
    assert_eq!(
        attached.result.delivery_state.as_deref(),
        Some("BUILD_ATTACHED")
    );
    assert_eq!(attached.result.stages[Submit as usize].status, "SKIPPED");
    assert_eq!(attached.result.stages[Deploy as usize].status, "SKIPPED");
    request.resume = attached.result.run_id;
    f.invoke(&request).0.unwrap();
    request.submit = true;
    request.remote.apply.approve = Some(submit);
    assert_eq!(f.invoke(&request).0.unwrap_err().code, "stale_plan");
    assert_eq!(f.asc.mutations(), ["upload", "attach"]);
    assert_eq!(f.modes, [release::Mode::Attach, release::Mode::Attach]);
}

#[test]
fn changed_source_target_or_reappearing_diff_cannot_reuse_authority() {
    let mut f = Fixture::new();
    let (attach, _) = f.plan();
    let mut request = args(Some(attach), false);
    let (result, blocked) = f.invoke(&request);
    assert_eq!(result.unwrap_err().code, "visual_qa_missing");
    request.resume = blocked.result.run_id;
    request.visual_report = Some("comparison.json".into());
    let source = f.selected.root.join("App.swift");
    let original = fs::read(&source).unwrap();
    fs::write(&source, "struct OtherApp {}").unwrap();
    assert_eq!(f.invoke(&request).0.unwrap_err().code, "stale_plan");
    fs::write(source, original).unwrap();
    f.selected.target = "Other".into();
    assert_eq!(f.invoke(&request).0.unwrap_err().code, "stale_plan");
    f.selected.target = "App".into();
    f.version_id = "replacement-version".into();
    assert_eq!(f.invoke(&request).0.unwrap_err().code, "stale_plan");
    f.version_id = "version-1".into();
    f.setup_diff = Some(plan::hash(b"setup"));
    assert_eq!(f.invoke(&request).0.unwrap_err().code, "stale_plan");
    f.setup_diff = None;
    f.metadata_diff = Some(plan::hash(b"unapproved metadata"));
    assert_eq!(f.invoke(&request).0.unwrap_err().code, "stale_plan");
    assert_eq!(f.writes, ["setup", "build"]);
    assert!(f.asc.mutations().is_empty());
}

#[test]
fn missing_release_journal_blocks_even_if_server_forgot_the_prior_upload() {
    let mut f = Fixture::new();
    let (attach, _) = f.plan();
    let mut request = args(Some(attach), false);
    request.visual_report = Some("comparison.json".into());
    request.qa_evidence = Some(f.attest(&[]));
    f.asc.processing(true);
    let (result, pending) = f.invoke(&request);
    assert_eq!(result.unwrap_err().code, "asc_processing");
    request.resume = pending.result.run_id;
    let saved = f.checkpoint(request.resume.as_deref().unwrap());
    fs::remove_file(saved.remote.release_receipt.unwrap()).unwrap();
    f.asc.lose_upload_visibility();
    assert_eq!(
        f.invoke(&request).0.unwrap_err().code,
        "asc_mutation_unconfirmed"
    );
    assert_eq!(f.asc.mutations(), ["upload"]);
}
