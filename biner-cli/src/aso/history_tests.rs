use super::*;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

const APP: &str = "123456789";
const BUNDLE: &str = "org.example.fixture";
const EPOCH: u64 = 1_709_251_200; // 2024-03-01T00:00:00Z

fn bound() -> Fixture {
    let mut f = Fixture::new();
    f.p.app.asc_app_id = Some(config::Scalar::Text(APP.into()));
    f.p.app.bundle_id = Some(BUNDLE.into());
    f
}

fn apps(count: u32, position: Option<u32>) -> Vec<Value> {
    (1..=count)
        .map(|n| {
            let id = if position == Some(n) {
                APP.into()
            } else {
                (456_780_000 + n).to_string()
            };
            json!({"position":n,"id":id,"name":format!("Fixture {n}")})
        })
        .collect()
}

fn ranked(term: &str, time: Option<u64>, pos: Option<u32>, count: Option<u32>) -> Value {
    let list = apps(count.unwrap_or(10).min(25), pos);
    let top: Vec<_> = list.iter().take(5).map(|v| &v["name"]).collect();
    json!({
        "term":term,"data_at":time,"data_at_ms":time.map(|t| t * 1_000),
        "fresh_at_observation":time.map(|_| true),
        "popularity":20,"difficulty":40,"results":count,"snapshot_position":pos,
        "top_apps":top,"rankings":list,
    })
}

fn snapshot(at: u64, keywords: &[Value], failed: &[&str]) -> Value {
    let requested: BTreeSet<_> = keywords
        .iter()
        .map(|k| k["term"].as_str().unwrap())
        .chain(failed.iter().copied())
        .collect();
    json!({
        "schema_version":1,
        "origin":"OpenASO 0.7.0 MCP / Apple public search (24h provider cache); popularity and difficulty are OpenASO estimates",
        "observed_at":at,"storefront":"GB","app_id":APP,"keywords":keywords,"failed":failed,
        "binding":{"bundle_id":BUNDLE,"requested":requested},
    })
}

// Independent writer for hostile and cross-source fixtures. The network test
// below instead checks the real collect/store publication path.
fn local(f: &Fixture, data: &Value, version: &str) -> (PathBuf, PathBuf) {
    let mut bytes = serde_json::to_vec(data).unwrap();
    let hash = plan::hash(&bytes);
    let file = f.dir.join(format!("snapshot-{hash}.json"));
    evidence::persist(&f.dir, &file, &bytes).unwrap();
    let dir = f.dir.join("history");
    build::directory(&dir, 0o077).unwrap();
    let path = dir.join(format!("{hash}.json"));
    bytes.clear();
    serde_json::to_writer(&mut bytes, &json!({
        "schema_version":1,"bundle_id":data["binding"]["bundle_id"],"asc_app_id":data["app_id"],
        "storefront":data["storefront"],"source_version":version,"depth":25,"observed_at":data["observed_at"],
        "snapshot_sha256":hash,
    })).unwrap();
    evidence::persist(&f.dir, &path, &bytes).unwrap();
    (file, path)
}

fn show(f: &Fixture, requested: &str) -> (Outcome, Value) {
    let mut report = f.report();
    let result = perform(
        &f.host,
        &f.p,
        &parse(&["--history", "--storefront", "gb", "--keywords", requested]),
        deadline(),
        &mut report,
    );
    (result, serde_json::to_value(report.result).unwrap())
}

#[test]
fn fresh_provider_fetch_publishes_one_private_reference_and_reuse_does_not() {
    let f = bound();
    let options = parse(&["--rankings"]);
    let utc = "2024-03-01T00:00:00.123Z";
    let ranks = apps(9, Some(9));
    let top: Vec<_> = ranks.iter().take(5).map(|a| &a["name"]).collect();
    let mut script = handshake(catalog());
    script.push(call("explore_keywords", json!({"app":APP,"country":"GB","terms":["alpha"],"refresh":false}), json!({
        "country":"GB","app":{"id":APP},"keywords":[{"term":"alpha","updated":utc,"topApps":top,"position":9,"results":9,"popularity":20,"difficulty":40}],
    })));
    script.push(call("get_keyword_ranking", json!({"term":"alpha","country":"GB","limit":25}), json!({
        "term":"alpha","country":"GB","updated":utc,"stale":false,"apps":ranks,"results":9,"popularity":20,"difficulty":40,
    })));
    serve(script, |port| {
        let ctx = f.ctx(port);
        let mut first = f.report();
        first.result.requested.truncate(1);
        research::collect_with_clock(&ctx, &options, &mut first, || EPOCH + 1).unwrap();
        let root = f.dir.join("history");
        let files: Vec<_> = root
            .read_dir()
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(root.metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].metadata().unwrap().mode() & 0o777, 0o600);
        let bytes = fs::read(&files[0]).unwrap();
        let reference: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reference["bundle_id"], BUNDLE);
        assert_eq!(reference["observed_at"], EPOCH + 1);

        let mut second = f.report();
        second.result.requested.truncate(1);
        research::collect_with_clock(&ctx, &options, &mut second, || EPOCH + 2).unwrap();
        assert!(second.result.reused);
        assert_eq!(root.read_dir().unwrap().count(), 1);
        assert_eq!(fs::read(&files[0]).unwrap(), bytes);
    });
    let (result, value) = show(&f, "alpha");
    assert_eq!(result.unwrap_err().code, "aso_history_unavailable");
    assert_eq!(value["history"][0]["current"]["rank"], 9);
    assert_eq!(
        value["history"][0]["reason"],
        "missing_previous_observation"
    );
}

#[test]
fn history_preserves_distinct_provider_milliseconds_within_one_second() {
    let f = bound();
    let options = parse(&["--rankings"]);
    let mut script = handshake(catalog());
    let mut second = handshake(catalog());
    for (script, updated, position, two_terms) in [
        (&mut script, "2024-03-01T00:00:00.123Z", 9, false),
        (&mut second, "2024-03-01T00:00:00.456Z", 4, true),
    ] {
        let ranks = apps(9, Some(position));
        let top: Vec<_> = ranks.iter().take(5).map(|a| &a["name"]).collect();
        let mut page = json!({
            "country":"GB","app":{"id":APP},"keywords":[
                {"term":"alpha","updated":updated,"topApps":top,"position":position,"results":9,"popularity":20,"difficulty":40}
            ],
        });
        let terms: &[_] = if two_terms {
            page["failed"] = json!([{"term":"beta","error":"fixture"}]);
            &["alpha", "beta"]
        } else {
            &["alpha"]
        };
        script.push(call(
            "explore_keywords",
            json!({"app":APP,"country":"GB","terms":terms,"refresh":false}),
            page,
        ));
        script.push(call(
            "get_keyword_ranking",
            json!({"term":"alpha","country":"GB","limit":25}),
            json!({"term":"alpha","country":"GB","updated":updated,"stale":false,"apps":ranks,"results":9,"popularity":20,"difficulty":40}),
        ));
    }
    script.extend(second);
    serve(script, |port| {
        let ctx = f.ctx(port);
        let mut first = f.report();
        first.result.requested.truncate(1);
        research::collect_with_clock(&ctx, &options, &mut first, || EPOCH + 1).unwrap();
        let e = research::collect_with_clock(&ctx, &options, &mut f.report(), || EPOCH + 2)
            .unwrap_err();
        assert_eq!(e.code, "openaso_partial");
    });
    let (outcome, report) = show(&f, "alpha");
    outcome.unwrap();
    let row = &report["history"][0];
    assert_eq!(row["change"], "moved");
    assert_eq!(row["delta"], 5);
    assert_eq!(row["previous"]["data_at"], EPOCH);
    assert_eq!(row["current"]["data_at"], EPOCH);
    assert_eq!(row["previous"]["data_at_ms"], EPOCH * 1_000 + 123);
    assert_eq!(row["current"]["data_at_ms"], EPOCH * 1_000 + 456);
}

#[test]
fn a_rejected_ranking_read_preserves_the_batch_and_blocks_comparison_for_that_term() {
    let f = bound();
    for (t, pos) in [(EPOCH - 2, 9), (EPOCH - 1, 8)] {
        let terms = [
            ranked("alpha", Some(t), Some(pos), Some(9)),
            ranked("beta", Some(t), Some(pos), Some(9)),
        ];
        local(&f, &snapshot(t, &terms, &[]), "0.7.0");
    }
    let updated = "2024-03-01T00:00:00.456Z";
    let ranks = apps(9, Some(4));
    let top: Vec<_> = ranks.iter().take(5).map(|a| &a["name"]).collect();
    let mut script = handshake(catalog());
    script.push(call(
        "explore_keywords",
        json!({"app":APP,"country":"GB","terms":["alpha","beta"],"refresh":false}),
        json!({"country":"GB","app":{"id":APP},"keywords":[
            {"term":"alpha","updated":updated,"topApps":top,"position":4,"results":9,"popularity":20,"difficulty":40},
            {"term":"beta","updated":updated,"topApps":top,"position":4,"results":9,"popularity":20,"difficulty":40},
        ]}),
    ));
    script.push(call(
        "get_keyword_ranking",
        json!({"term":"alpha","country":"GB","limit":25}),
        json!({"term":"alpha","country":"GB","updated":updated,"stale":false,"apps":ranks,"results":9,"popularity":20,"difficulty":40}),
    ));
    let mut failed = call(
        "get_keyword_ranking",
        json!({"term":"beta","country":"GB","limit":25}),
        json!({"error":"private fixture detail"}),
    );
    failed.result["isError"] = json!(true);
    script.push(failed);
    serve(script, |port| {
        let mut report = f.report();
        let e = research::collect_with_clock(
            &f.ctx(port),
            &parse(&["--rankings"]),
            &mut report,
            || EPOCH + 1,
        )
        .unwrap_err();
        assert_eq!(e.code, "openaso_partial");
        let report = serde_json::to_value(report).unwrap();
        assert_eq!(report["result"]["research"]["failed"], json!(["beta"]));
        assert!(!report.to_string().contains("private fixture detail"));
    });
    let (outcome, report) = show(&f, "alpha,beta");
    outcome.unwrap();
    assert_eq!(report["partial"], true);
    assert_eq!(report["history"][0]["delta"], 4);
    assert_eq!(report["history"][1]["reason"], "failed_observation");
    assert!(report["history"][1]["current"]["rank"].is_null());
}

#[test]
fn explicit_failure_reports_cannot_publish_fabricated_ranks() {
    let f = bound();
    let mut script = handshake(catalog());
    script.push(call(
        "explore_keywords",
        json!({"app":APP,"country":"GB","terms":["alpha","beta"],"refresh":false}),
        json!({
            "country":"GB","app":{"id":APP},"keywords":[],
            "failed":[{"term":"alpha","error":"redact me"},{"term":"beta","error":"redact me"}],
        }),
    ));
    serve(script, |port| {
        let mut report = f.report();
        let e = research::collect_with_clock(
            &f.ctx(port),
            &parse(&["--rankings"]),
            &mut report,
            || EPOCH,
        )
        .unwrap_err();
        assert_eq!(e.code, "openaso_partial");
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains("redact me")
        );
    });
    let (outcome, report) = show(&f, "alpha,beta");
    assert_eq!(outcome.unwrap_err().code, "aso_history_unavailable");
    for row in report["history"].as_array().unwrap() {
        assert_eq!(row["reason"], "failed_observation");
        assert!(row["current"]["rank"].is_null());
        assert!(row["current"]["data_at"].is_null());
    }
}

#[test]
fn compares_terms_across_batches_and_never_assigns_rank_outside_depth() {
    let f = bound();
    for (i, time) in [EPOCH + 100, EPOCH + 200, EPOCH + 300]
        .into_iter()
        .enumerate()
    {
        let t = Some(if i == 2 { EPOCH + 200 } else { time });
        let mut unknown_total = ranked("unknown full", t, None, None);
        unknown_total["rankings"] = json!(apps(25, None));
        let mut rows = vec![
            unknown_total,
            ranked("moved", t, Some(if i == 0 { 9 } else { 4 }), Some(30)),
            ranked("entered", t, Some(if i == 0 { 27 } else { 25 }), Some(30)),
            ranked("exited", t, if i == 0 { Some(1) } else { None }, Some(2)),
            ranked("outside", t, Some(30), Some(30)),
            ranked("same", t, Some(1), Some(1)),
            ranked("unknown", t, None, None),
        ];
        if i != 1 {
            rows.push(ranked("another", t, None, Some(0)));
        }
        local(&f, &snapshot(time + 1, &rows, &[]), "0.7.0");
    }
    for (field, value) in [
        ("storefront", "US"),
        ("app_id", "987654321"),
        ("bundle_id", "org.example.other"),
        ("origin", "0.8.0"),
    ] {
        let mut foreign = snapshot(
            EPOCH + 500,
            &[ranked("moved", Some(EPOCH + 450), Some(2), Some(25))],
            &[],
        );
        let mut version = "0.7.0";
        match field {
            "app_id" => {
                foreign["app_id"] = json!(value);
                foreign["keywords"][0]["rankings"][1]["id"] = json!(value);
            }
            "bundle_id" => foreign["binding"]["bundle_id"] = json!(value),
            "origin" => {
                foreign["origin"] =
                    json!(foreign["origin"].as_str().unwrap().replace("0.7.0", value));
                version = value;
            }
            _ => foreign[field] = json!(value),
        }
        local(&f, &foreign, version);
    }
    let (result, report) = show(
        &f,
        " Unknown , UnKnown FULL, same, outside,exited,Entered, MOVED ,missing",
    );
    result.unwrap();
    assert_eq!(report["partial"], true);
    let rows = report["history"].as_array().unwrap();
    let row = |term: &str| rows.iter().find(|row| row["term"] == term).unwrap();
    let moved = row("moved");
    assert_eq!(moved["change"], "moved");
    assert_eq!(moved["delta"], 5);
    assert_eq!(moved["previous"]["rank"], 9);
    assert_eq!(moved["current"]["rank"], 4);
    assert_eq!(moved["current"]["data_at"], EPOCH + 200);
    assert_eq!(moved["current"]["observed_at"], EPOCH + 301);
    let entered = row("entered");
    assert_eq!(entered["change"], "entered");
    assert!(entered["previous"]["rank"].is_null());
    assert_eq!(entered["current"]["rank"], 25);
    let exited = row("exited");
    assert_eq!(exited["change"], "exited");
    assert!(exited["delta"].is_null() && exited["current"]["rank"].is_null());
    assert_eq!(row("outside")["change"], "outside_depth");
    assert_eq!(row("same")["delta"], 0);
    assert_eq!(row("unknown")["reason"], "incomplete_depth");
    assert_eq!(row("unknown full")["change"], "outside_depth");
    assert_eq!(row("missing")["reason"], "missing_history");
}

#[test]
fn latest_invalid_observations_and_ambiguous_times_are_not_silently_skipped() {
    let f = bound();
    let names = ["stale", "undated", "failed", "tied", "dup", "regressive"];
    for t in [EPOCH + 1, EPOCH + 2] {
        let rows: Vec<_> = names
            .iter()
            .map(|term| ranked(term, Some(t), Some(3), Some(8)))
            .collect();
        local(&f, &snapshot(t, &rows, &[]), "0.7.0");
    }
    let mut stale = ranked("stale", Some(EPOCH + 3), Some(2), Some(8));
    stale["fresh_at_observation"] = json!(false);
    let rows = [
        stale,
        ranked("undated", None, Some(2), Some(8)),
        ranked("tied", Some(EPOCH + 3), Some(2), Some(8)),
        ranked("dup", Some(EPOCH + 2), Some(2), Some(8)),
        ranked("regressive", Some(EPOCH + 1), Some(2), Some(8)),
    ];
    local(&f, &snapshot(EPOCH + 4, &rows, &["failed"]), "0.7.0");
    local(
        &f,
        &snapshot(
            EPOCH + 4,
            &[ranked("tied", Some(EPOCH + 4), Some(1), Some(8))],
            &[],
        ),
        "0.7.0",
    );
    let (result, report) = show(&f, &names.join(","));
    assert_eq!(result.unwrap_err().code, "aso_history_unavailable");
    for (name, reason) in [
        ("stale", "stale_at_observation"),
        ("undated", "undated_observation"),
        ("failed", "failed_observation"),
        ("tied", "ambiguous_observation_time"),
        ("dup", "conflicting_provider_data"),
        ("regressive", "regressive_provider_data"),
    ] {
        let row = report["history"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["term"] == name)
            .unwrap();
        assert_eq!(row["change"], "unavailable");
        assert_eq!(row["reason"], reason);
        assert!(row["delta"].is_null());
    }
}

#[test]
fn missing_history_reads_defaults_without_creating_cache_or_requiring_mcp() {
    let mut f = bound();
    f.host.home = f.host.home.join("unused-home");
    fs::create_dir(&f.host.home).unwrap();
    let mut report = AsoReport::new("aso");
    let result = perform(
        &f.host,
        &f.p,
        &parse(&["--history"]),
        deadline(),
        &mut report,
    );
    assert_eq!(result.unwrap_err().code, "aso_history_unavailable");
    let output = serde_json::to_value(report.result).unwrap();
    assert_eq!(output["history"][0]["term"], "alpha");
    assert_eq!(output["history"][1]["reason"], "missing_history");
    assert!(!f.host.home.join("Library").exists());
    f.p.app.bundle_id = None;
    let (_, output) = show(&f, "alpha");
    assert_eq!(output["history"][0]["reason"], "missing_identity");
}

#[test]
fn history_reads_verified_snapshots_larger_than_a_small_receipt() {
    let f = bound();
    for time in [EPOCH + 10, EPOCH + 20] {
        let rows: Vec<_> = (0..6)
            .map(|i| {
                let mut k = ranked(&format!("term{i}"), Some(time), Some(3), Some(25));
                for app in k["rankings"].as_array_mut().unwrap() {
                    app["name"] = json!("a".repeat(500));
                }
                k
            })
            .collect();
        let (path, _) = local(&f, &snapshot(time + 1, &rows, &[]), "0.7.0");
        assert!(path.metadata().unwrap().len() > 64 * 1024);
    }
    let (outcome, output) = show(&f, "term5");
    outcome.unwrap();
    assert_eq!(output["history"][0]["change"], "unchanged");
}

#[test]
fn rejects_private_evidence_tampering_even_for_expired_or_foreign_records() {
    for kind in [
        "snapshot_hash",
        "hidden_by_binding",
        "gap",
        "duplicate",
        "numeric_alias",
        "inconsistent_time",
        "omitted",
        "symlink",
        "hardlink",
        "mode",
        "oversize",
        "future",
    ] {
        let f = bound();
        let mut data = snapshot(
            EPOCH + 2,
            &[ranked("alpha", Some(EPOCH + 1), Some(4), Some(9))],
            &[],
        );
        match kind {
            "gap" => data["keywords"][0]["rankings"][2]["position"] = json!(4),
            "duplicate" => data["keywords"][0]["rankings"][2]["id"] = json!("456780001"),
            "numeric_alias" => data["keywords"][0]["rankings"][2]["id"] = json!("0456780001"),
            "inconsistent_time" => data["keywords"][0]["data_at_ms"] = json!(EPOCH * 1_000),
            "omitted" => data["binding"]["requested"] = json!(["alpha", "other"]),
            "future" => data["observed_at"] = json!(253_402_300_799u64),
            _ => (),
        }
        let (snap, reference) = local(&f, &data, "0.7.0");
        match kind {
            "snapshot_hash" => fs::write(&snap, b"private-tampered-value").unwrap(),
            "hidden_by_binding" => {
                let mut r: Value = serde_json::from_slice(&fs::read(&reference).unwrap()).unwrap();
                r["bundle_id"] = json!("org.example.other");
                fs::write(reference, r.to_string()).unwrap();
            }
            "symlink" => {
                let moved = f.dir.join("outside.json");
                fs::rename(&reference, &moved).unwrap();
                symlink(moved, reference).unwrap();
            }
            "hardlink" => fs::hard_link(reference, f.dir.join("linked.json")).unwrap(),
            "mode" => fs::set_permissions(reference, fs::Permissions::from_mode(0o644)).unwrap(),
            "oversize" => fs::OpenOptions::new()
                .write(true)
                .open(&snap)
                .unwrap()
                .set_len(2 * 1024 * 1024 + 1)
                .unwrap(),
            _ => (),
        }
        let (result, output) = show(&f, "alpha");
        let error = result.unwrap_err();
        assert_eq!(error.code, "aso_history_invalid", "{kind}");
        assert!(!error.blocked);
        assert!(!output.to_string().contains("private-tampered-value"));
    }
}
