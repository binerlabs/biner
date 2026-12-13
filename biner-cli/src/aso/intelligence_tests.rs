use super::*;
use std::os::unix::fs::PermissionsExt;

const UPDATED: &str = "2024-03-01T12:34:56.123Z";
const NOW: u64 = 1_709_296_600;
const APP: &str = "123456788";

fn keyword(term: &str, updated: Value, popularity: Value, difficulty: u8, apps: &[&str]) -> Value {
    json!({"term":term,"updated":updated,"popularity":popularity,"difficulty":difficulty,"results":apps.len(),"topApps":apps})
}

fn explore(country: &str, terms: &[&str], results: &[Value], failed: &[&str]) -> Exchange {
    call(
        "explore_keywords",
        json!({"country":country,"terms":terms,"refresh":false}),
        json!({"country":country,"keywords":results,"failed":failed.iter().map(|term|json!({"term":term,"error":"secret provider text"})).collect::<Vec<_>>()}),
    )
}

fn rank(country: &str, term: &str, updated: &str, apps: &[Value]) -> Exchange {
    call(
        "get_keyword_ranking",
        json!({"country":country,"term":term,"limit":25}),
        json!({
            "country":country,"term":term,"updated":updated,"stale":false,"popularity":50,"difficulty":0,"results":apps.len(),"apps":apps
        }),
    )
}

fn app(identity_country: &str, url_country: &str, price: &str) -> Value {
    json!({
        "id":APP,"country":identity_country,"unreleased":false,"name":"Review [Fixture]",
        "url":format!("https://apps.apple.com/{url_country}/app/example/id{APP}"),
        "rating":null,"ratingCount":0,"price":price,"released":"2024-02-28T00:00:00.000Z","updated":null,
        "description":"untrusted raw description", "reviews":"not a documented field"
    })
}

fn selected(f: &Fixture, flags: &[&str], report: &AsoReport) -> (Args, intelligence::Selection) {
    let args = parse(flags);
    let selection = intelligence::Selection::new(&args, &report.result.storefront, &f.p)
        .unwrap()
        .unwrap();
    (args, selection)
}

fn decoded(report: AsoReport) -> Value {
    serde_json::to_value(report.result).unwrap()
}

#[test]
fn partial_research_resumes_only_missing_terms_and_keeps_original_observation_time() {
    let mut f = Fixture::new();
    f.p.spec.aso.relevance.insert(
        "GB".into(),
        BTreeSet::from([("alpha".to_string(), 80), ("beta".to_string(), 100)])
            .into_iter()
            .collect(),
    );
    let mut first = handshake(catalog());
    first.push(explore(
        "GB",
        &["alpha", "beta"],
        &[keyword("alpha", json!(UPDATED), json!(50), 0, &[])],
        &["beta"],
    ));
    let mut second = handshake(catalog());
    second.push(explore(
        "GB",
        &["beta"],
        &[keyword("beta", Value::Null, Value::Null, 0, &[])],
        &[],
    ));
    first.extend(second);
    serve(first, |port| {
        let ctx = f.ctx(port);
        let mut initial = f.report();
        let (args, selection) = selected(&f, &["--opportunities"], &initial);
        let error =
            intelligence::run_with_clock(&ctx, &args, selection, &mut initial, || NOW).unwrap_err();
        assert_eq!(error.code, "openaso_partial");
        let first = decoded(initial);
        let first_alpha = &first["intelligence"]["storefronts"][0]["keywords"][0];
        assert_eq!(first_alpha["decision"]["base_score"], 73);
        assert_eq!(first_alpha["search_result_count"], 0);
        assert_eq!(
            first_alpha["decision"]["recommendation"],
            "validate_search_intent_no_results"
        );
        assert!(first["intelligence"]["storefronts"][0]["keywords"][1]["snapshot"].is_null());
        let mut resumed = f.report();
        let (args, selection) = selected(&f, &["--opportunities"], &resumed);
        let error = intelligence::run_with_clock(&ctx, &args, selection, &mut resumed, || NOW + 10)
            .unwrap_err();
        assert_eq!(error.code, "openaso_partial");
        let resumed = decoded(resumed);
        let store = &resumed["intelligence"]["storefronts"][0];
        assert_eq!(store["reused_terms"], 1);
        assert_eq!(store["scored_terms"], 1);
        let alpha = &store["keywords"][0];
        assert_eq!(alpha["snapshot"]["observed_at"], NOW);
        assert_eq!(
            alpha["snapshot"]["snapshot_sha256"],
            first_alpha["snapshot"]["snapshot_sha256"]
        );
        let beta = &store["keywords"][1];
        assert_eq!(beta["snapshot"]["freshness"], "undated");
        assert_eq!(beta["difficulty_estimate"], 0);
        assert!(beta["decision"]["base_score"].is_null());
        assert!(!resumed.to_string().contains("secret provider text"));
    });
}

#[test]
fn momentum_uses_matching_distinct_rank_windows_and_excludes_delayed_provider_data() {
    let mut f = Fixture::new();
    const OWN: &str = "123456789";
    f.p.app.asc_app_id = Some(config::Scalar::Text(OWN.into()));
    f.p.app.bundle_id = Some("org.example.aso-fixture".into());
    f.p.spec.aso.keywords = vec!["alpha".into()];
    f.p.spec
        .aso
        .relevance
        .insert("GB".into(), [("alpha".into(), 80)].into());
    let next_data = "2024-03-02T12:34:56.123Z";
    let day = research::DAY;
    let mut script = Vec::new();
    for (timestamp, placing) in [(UPDATED, 4), (next_data, 1), (UPDATED, 4)] {
        script.extend(handshake(catalog()));
        let mut kw = keyword(
            "alpha",
            json!(timestamp),
            json!(50),
            0,
            &["One", "Two", "Three", "Four"],
        );
        kw["position"] = json!(placing);
        script.push(call(
            "explore_keywords",
            json!({"app":OWN,"country":"GB","terms":["alpha"],"refresh":false}),
            json!({"app":{"id":OWN},"country":"GB","keywords":[kw]}),
        ));
        let ranking: Vec<_> = (1..=4)
            .map(|position| {
                let id = if position == placing {
                    OWN.to_string()
                } else {
                    (123456700 + position).to_string()
                };
                json!({"id":id,"name":format!("Ranked {position}"),"position":position})
            })
            .collect();
        script.push(rank("GB", "alpha", timestamp, &ranking));
    }
    serve(script, |port| {
        let ctx = f.ctx(port);
        for (elapsed, expected_momentum) in [(0, None), (day, Some(74)), (2 * day, None)] {
            let mut report = f.report();
            let (args, selection) = selected(&f, &["--opportunities", "--rankings"], &report);
            let status =
                intelligence::run_with_clock(&ctx, &args, selection, &mut report, || NOW + elapsed);
            if elapsed == 2 * day {
                assert_eq!(status.unwrap_err().code, "openaso_partial");
            } else {
                status.unwrap();
            }
            let result = decoded(report);
            let kw = &result["intelligence"]["storefronts"][0]["keywords"][0];
            assert_eq!(
                kw["decision"]["momentum_adjusted_score"],
                json!(expected_momentum)
            );
            if elapsed == day {
                assert_eq!(kw["decision"]["rank_change"]["delta"], 3);
                assert_eq!(kw["decision"]["base_score"], 73);
                assert_eq!(kw["rankings"].as_array().unwrap().len(), 4);
            }
            if elapsed == 2 * day {
                assert_eq!(kw["snapshot"]["freshness"], "stale");
                assert_eq!(
                    kw["decision"]["rank_change"]["reason"],
                    "regressive_provider_data"
                );
                assert!(kw["decision"]["base_score"].is_null());
            }
        }
    });
}

#[test]
fn storefront_comparison_preserves_foreign_currencies_and_withholds_stale_deltas() {
    let f = Fixture::new();
    let mut script = handshake(catalog());
    script.push(explore(
        "US",
        &["alpha", "beta"],
        &[
            keyword("alpha", json!(UPDATED), json!(50), 0, &["Example"]),
            keyword("beta", json!(UPDATED), json!(50), 0, &[]),
        ],
        &[],
    ));
    script.push(rank(
        "US",
        "alpha",
        UPDATED,
        &[json!({"id":APP,"name":"Example","position":1})],
    ));
    script.push(rank("US", "beta", UPDATED, &[]));
    script.push(call(
        "get_app",
        json!({"app":APP,"country":"US"}),
        app("US", "us", "$2.99"),
    ));
    script.push(explore(
        "ID",
        &["alpha", "beta"],
        &[
            keyword("alpha", json!(UPDATED), json!(50), 0, &[]),
            keyword("beta", json!("2024-02-01T12:34:56.123Z"), json!(50), 0, &[]),
        ],
        &[],
    ));
    script.push(rank("ID", "alpha", UPDATED, &[]));
    script.push(rank("ID", "beta", "2024-02-01T12:34:56.123Z", &[]));
    script.push(call(
        "get_app",
        json!({"app":APP,"country":"ID"}),
        app("ID", "id", "Rp 49.000"),
    ));
    serve(script, |port| {
        let ctx = f.ctx(port);
        let mut report = f.report();
        let (args, selection) = selected(
            &f,
            &[
                "--compare-storefronts",
                "US,ID",
                "--competitors",
                APP,
                "--export",
                "brief.json",
            ],
            &report,
        );
        assert_eq!(
            intelligence::run_with_clock(&ctx, &args, selection, &mut report, || NOW)
                .unwrap_err()
                .code,
            "openaso_partial"
        );
        let result = decoded(report);
        let brief = &result["intelligence"];
        let us = &brief["storefronts"][0];
        let id = &brief["storefronts"][1];
        assert_eq!(us["competitors"][0]["listing"]["price_display"], "$2.99");
        assert_eq!(
            id["competitors"][0]["listing"]["price_display"],
            "Rp 49.000"
        );
        assert_eq!(us["competitors"][0]["top_20"]["top_20_placements"], 1);
        assert_eq!(id["competitors"][0]["top_20"]["top_20_placements"], 0);
        assert_eq!(id["competitors"][0]["top_20"]["comparable_top_20_terms"], 1);
        assert!(id["competitors"][0]["non_brand_top_20"]["top_20_placements"].is_null());
        let comparisons = &brief["storefront_comparisons"][0]["provider_estimate_delta"];
        assert_eq!(comparisons[0]["popularity"], 0);
        assert_eq!(comparisons[1]["freshness"], "missing_or_stale_evidence");
        assert!(comparisons[1]["popularity"].is_null());
        assert!(!result.to_string().contains("untrusted raw description"));
        assert!(us["keywords"][0].get("rankings").is_none());
        let path = f.host.cwd.join("brief.json");
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
            *brief
        );
    });
}

#[test]
fn narrow_non_brand_sample_and_unknown_competitor_fields_are_not_extrapolated() {
    let mut f = Fixture::new();
    f.p.spec
        .aso
        .non_brand_keywords
        .insert("GB".into(), vec!["alpha".into()]);
    let mut script = handshake(catalog());
    script.push(explore(
        "GB",
        &["alpha", "beta"],
        &[
            keyword("alpha", json!(UPDATED), json!(50), 0, &["Example"]),
            keyword("beta", json!(UPDATED), json!(50), 0, &[]),
        ],
        &[],
    ));
    script.push(rank(
        "GB",
        "alpha",
        UPDATED,
        &[json!({"id":APP,"name":"Example","position":1})],
    ));
    script.push(rank("GB", "beta", UPDATED, &[]));
    script.push(call(
        "get_app",
        json!({"app":APP,"country":"GB"}),
        app("GB", "gb", "£0.99"),
    ));
    serve(script, |port| {
        let ctx = f.ctx(port);
        let mut first = f.report();
        let (args, selection) = selected(&f, &["--competitors", APP], &first);
        intelligence::run_with_clock(&ctx, &args, selection, &mut first, || NOW).unwrap();
        let first = decoded(first);
        let c = &first["intelligence"]["storefronts"][0]["competitors"][0];
        assert_eq!(c["non_brand_top_20"]["top_20_placements"], 1);
        assert_eq!(
            c["recent_entrant_visibility"],
            "insufficient_comparable_non_brand_sample"
        );
        assert_eq!(c["rating_count_note"], "provider_zero_or_missing_count");
        assert_eq!(
            c["listing_source_freshness"],
            "provider_fetch_time_unreported"
        );
        for key in [
            "written_review_count",
            "latest_written_review_at",
            "written_reviews_7d",
            "written_reviews_30d",
            "monthly_active_users",
            "revenue",
            "brand_community_dependence",
        ] {
            assert!(c[key].is_null(), "{key}");
        }
        let mut repeated = f.report();
        let (args, selection) = selected(
            &f,
            &["--competitors", APP, "--export", "competition.md"],
            &repeated,
        );
        intelligence::run_with_clock(&ctx, &args, selection, &mut repeated, || NOW + 10).unwrap();
        let second = decoded(repeated);
        let store = &second["intelligence"]["storefronts"][0];
        assert_eq!(store["reused_terms"], 2);
        assert_eq!(store["competitors"][0]["listing_reused"], true);
        let md = fs::read_to_string(f.host.cwd.join("competition.md")).unwrap();
        assert!(md.contains("Review \\[Fixture\\]"));
        assert!(md.contains("Unknown: written-review count"));
        assert!(!md.contains("detailed rankings"));
    });
}

#[test]
fn research_refuses_incompatible_timestamp_instead_of_reusing_it_across_stores() {
    let f = Fixture::new();
    let mut script = handshake(catalog());
    script.push(explore(
        "US",
        &["alpha", "beta"],
        &[
            keyword(
                "alpha",
                json!("2024-03-01T13:34:56.123+01:00"),
                json!(50),
                0,
                &[],
            ),
            keyword("beta", json!(UPDATED), json!(50), 0, &[]),
        ],
        &[],
    ));
    serve(script, |port| {
        let mut report = f.report();
        let (args, selection) = selected(&f, &["--compare-storefronts", "US,ID"], &report);
        let error =
            intelligence::run_with_clock(&f.ctx(port), &args, selection, &mut report, || NOW)
                .unwrap_err();
        assert_eq!(error.code, "openaso_response");
        let result = decoded(report);
        let pair = &result["intelligence"]["storefront_comparisons"][0];
        assert!(pair["provider_estimate_delta"][0]["difficulty"].is_null());
        assert_eq!(
            pair["provider_estimate_delta"][0]["freshness"],
            "missing_or_stale_evidence"
        );
        assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 0);
    });
}

#[test]
fn provider_listing_of_different_storefront_cannot_supply_monetization() {
    let f = Fixture::new();
    let mut script = handshake(catalog());
    script.push(explore("GB", &["alpha", "beta"], &[], &["alpha", "beta"]));
    script.push(call(
        "get_app",
        json!({"app":APP,"country":"GB"}),
        app("GB", "us", "$2.99"),
    ));
    serve(script, |port| {
        let mut report = f.report();
        let (args, selection) = selected(&f, &["--competitors", APP], &report);
        assert!(
            intelligence::run_with_clock(&f.ctx(port), &args, selection, &mut report, || NOW)
                .is_err()
        );
        let result = decoded(report);
        let c = &result["intelligence"]["storefronts"][0]["competitors"][0];
        assert!(c["listing"].is_null());
        assert_eq!(c["listing_issue"], "aso_listing_scope");
        assert!(c["top_20"]["top_20_placements"].is_null());
        assert!(!result.to_string().contains("$2.99"));
    });
}

#[test]
fn local_metadata_audit_uses_asc_limits_and_never_rewrites_approved_copy() {
    let mut f = Fixture::new();
    f.p.spec.release.version = Some("1.0".into());
    f.p.spec.metadata = serde_json::from_value(json!({"locales":["en-GB"]})).unwrap();
    let dir = f.p.root.join("app-store/metadata");
    fs::create_dir_all(dir.join("app-info")).unwrap();
    fs::create_dir_all(dir.join("version/1.0")).unwrap();
    let info = dir.join("app-info/en-GB.json");
    fs::write(&info, r#"{"name":"Alpha Kitchen","subtitle":"Meal Plan","privacyPolicyUrl":"https://example.com/privacy"}"#).unwrap();
    let version = dir.join("version/1.0/en-GB.json");
    let mut copy = json!({"description":"Read https://www.apple.com/legal/internet-services/itunes/dev/stdeula/", "keywords":"alpha,meal plan,meal planner", "supportUrl":"https://example.com/support", "marketingUrl":"https://example.com/", "promotionalText":"Approved copy"});
    let original = copy.to_string();
    fs::write(&version, &original).unwrap();
    let args = parse(&[
        "--metadata-audit",
        "en-GB",
        "--storefront",
        "GB",
        "--keywords",
        "alpha,beta,meal plan,plan kitchen",
        "--export",
        "metadata.md",
    ]);
    let mut report = f.report();
    perform(&f.host, &f.p, &args, deadline(), &mut report).unwrap();
    let result = decoded(report);
    let audit = &result["intelligence"]["metadata_audit"];
    assert_eq!(audit["locale"], "en-GB");
    assert_eq!(audit["duplicate_keyword_tokens"], json!(["meal"]));
    assert_eq!(
        audit["keyword_tokens_already_in_title"],
        json!(["alpha", "meal", "plan"])
    );
    assert_eq!(
        audit["exact_phrase_fit"][1]["finding"],
        "potential_keyword_fit_gap"
    );
    assert_eq!(
        audit["exact_phrase_fit"][2]["fields"],
        json!(["subtitle", "keywords"])
    );
    assert_eq!(
        audit["exact_phrase_fit"][3]["finding"],
        "tokens_across_fields"
    );
    assert_eq!(
        audit["exact_phrase_fit"][3]["fields"],
        json!(["name", "subtitle", "keywords"])
    );
    assert_eq!(fs::read_to_string(&version).unwrap(), original);
    let export = f.host.cwd.join("metadata.md");
    let saved = fs::read(&export).unwrap();
    assert!(perform(&f.host, &f.p, &args, deadline(), &mut f.report()).is_err());
    assert_eq!(fs::read(&export).unwrap(), saved);
    copy["keywords"] = json!("é".repeat(51));
    fs::write(&version, copy.to_string()).unwrap();
    let mut report = f.report();
    let bad = parse(&["--metadata-audit", "en-GB", "--storefront", "GB"]);
    assert_eq!(
        perform(&f.host, &f.p, &bad, deadline(), &mut report)
            .unwrap_err()
            .code,
        "metadata_invalid"
    );
    let result = decoded(report);
    assert!(result["intelligence"]["metadata_audit"]["keyword_bytes"].is_null());
    assert_eq!(result["partial"], true);
}
