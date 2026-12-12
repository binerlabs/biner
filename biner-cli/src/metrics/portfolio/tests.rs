use super::*;
use crate::operation::Common;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    rc::Rc,
};

const PIN_ASC: &str = "asc_app_id = '11'\n";
const PIN_RC: &str =
    "revenuecat_project_id = 'proj_example'\nrevenuecat_apple_app_id = 'app_first'\n";
const PIN_SENTRY: &str = "sentry_project_id = '12'\nsentry_project_slug = 'fixture'\n";
const PIN_POSTHOG: &str =
    "posthog_org_id = '00000000-0000-4000-8000-000000000001'\nposthog_project_id = '13'\n";

#[test]
fn a_shared_event_name_does_not_merge_distinct_posthog_projects() {
    let (_temp, host) = studio();
    for (slug, id) in [("alpha", 13), ("beta", 14)] {
        app(
            &host.cwd,
            slug,
            &format!("org.example.{slug}"),
            &format!(
                "posthog_org_id='00000000-0000-4000-8000-000000000001'\nposthog_project_id='{id}'\n"
            ),
            "posthog=true",
            &["opened"],
        );
    }
    let mut fixture = Fixture::new();
    let (report, outcome) = fixture.run(&host, Some(Provider::Posthog), false, 5_000);
    outcome.unwrap();
    let opened: Vec<_> = report
        .result
        .coverage
        .iter()
        .filter(|r| r.event.as_deref() == Some("opened"))
        .collect();
    assert_eq!(opened.len(), 2);
    assert!(
        opened
            .iter()
            .all(|row| row.applicable_apps == 2 && row.contributing_apps == 1 && !row.complete)
    );
}

#[test]
fn comparison_paces_the_same_binding_and_reads_release_once() {
    let (_temp, host) = studio();
    app(
        &host.cwd,
        "alpha",
        "org.example.alpha",
        PIN_ASC,
        "app_store_connect=true",
        &[],
    );
    let mut fixture = Fixture::new();
    let deadline = Deadline(fixture.start + Duration::from_secs(60));
    let mut found = candidates(&host.cwd, &host, deadline).unwrap();
    let current = Window::new(1_709_251_200, 2).unwrap();
    let previous = Window::new(current.first_unix, 2).unwrap();
    let args = Args {
        common: Common {
            project: None,
            json: true,
            timeout: 60,
        },
        days: 2,
        service: Some(Provider::Asc),
        cli_session: false,
        advanced: Default::default(),
    };
    let clock = fixture.clock.clone();
    observe(
        &mut found,
        &current,
        &args,
        deadline,
        &mut fixture,
        clock,
        Some(&previous),
    );
    assert_eq!(found[0].app.sources.len(), 1);
    assert_eq!(found[0].previous_sources.len(), 1);
    assert_eq!(
        fixture.windows,
        [
            ("2024-02-28".to_owned(), "2024-03-01".to_owned()),
            ("2024-02-26".to_owned(), "2024-02-28".to_owned())
        ]
    );
    assert_eq!(
        fixture
            .calls
            .iter()
            .map(|c| (c.phase, c.elapsed.as_secs()))
            .collect::<Vec<_>>(),
        vec![("metrics", 0), ("metrics", 1), ("release", 2)]
    );
}
const STUDIO: &str = r#"schema_version=1
scope='studio'
[studio]
bundle_id_prefix='org.example'
apple_development_team='ABCDEFGH12'
sentry_org='fixture-org'
physical_device_policy='simulator_only'
manual_owner_app_testing=false
purchase_qa_mode='account_free_simulator'
apple_sandbox_purchase_testing='opt_in_only'
sandbox_apple_account_required=false
mandatory_testflight_distribution=false
simulator_limitations_policy='standing_owner_accepted_not_tested'
local_target_mode='simulator'
routine_max_booted_simulators=1
icloud_pair_max_booted_simulators=1
allowed_local_simulators='pinned_pair_only'
simulator_runtime_policy='existing_installed_runtimes_only'
routine_mobile_text_size='default'
routine_accessibility_size_matrix=false
xcode_parallel_testing=false
"#;

fn studio() -> (tempfile::TempDir, BuildHost) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("biner.toml"), STUDIO).unwrap();
    let local = root.join("biner.local.toml");
    fs::write(&local, "schema_version=1\nscope='local'\n[machine]\n").unwrap();
    fs::set_permissions(local, fs::Permissions::from_mode(0o600)).unwrap();
    let mut host = BuildHost::system().unwrap();
    host.home.clone_from(&root);
    host.cwd = root;
    (temp, host)
}

fn app(
    root: &Path,
    slug: &str,
    bundle: &str,
    pins: &str,
    toggles: &str,
    events: &[&str],
) -> PathBuf {
    let path = root.join(slug);
    fs::create_dir(&path).unwrap();
    let bundle = if bundle.is_empty() {
        String::new()
    } else {
        format!("bundle_id='{bundle}'\n")
    };
    fs::write(path.join("biner.toml"), format!(
        "schema_version=1\nscope='app'\n[app]\nname='Fixture'\nslug='{slug}'\n{bundle}{pins}[integrations]\n{toggles}\n"
    )).unwrap();
    let mut automation =
        "schema_version=1\nscope='app'\n[release]\nversion='1.0'\nbuild_number='4'\n".to_owned();
    if !events.is_empty() {
        automation.push_str(&format!("[metrics]\nposthog_events={}\n", json!(events)));
    }
    fs::write(path.join("biner.automation.toml"), automation).unwrap();
    path
}

#[derive(Clone)]
struct FakeClock(Rc<Cell<Instant>>);

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        self.0.get()
    }
    fn sleep(&mut self, d: Duration) {
        self.0.set(self.now() + d);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Call {
    slug: String,
    provider: Provider,
    phase: &'static str,
    session: bool,
    elapsed: Duration,
}

struct Fixture {
    clock: FakeClock,
    start: Instant,
    calls: Vec<Call>,
    windows: Vec<(String, String)>,
}

impl Fixture {
    fn new() -> Self {
        let start = Instant::now();
        Self {
            clock: FakeClock(Rc::new(Cell::new(start))),
            start,
            calls: vec![],
            windows: vec![],
        }
    }

    fn record(
        &mut self,
        project: &AutomationProject,
        provider: Provider,
        phase: &'static str,
        session: bool,
    ) {
        self.calls.push(Call {
            slug: project.app.slug.clone().unwrap(),
            provider,
            phase,
            session,
            elapsed: self.clock.now() - self.start,
        });
    }

    fn run(
        &mut self,
        host: &BuildHost,
        service: Option<Provider>,
        cli_session: bool,
        limit_ms: u64,
    ) -> (Report<Fields>, Outcome) {
        let args = Args {
            common: Common {
                project: None,
                json: true,
                timeout: 60,
            },
            days: 2,
            service,
            cli_session,
            advanced: Default::default(),
        };
        let window = Window::new(1_709_251_200, args.days).unwrap();
        let deadline = Deadline(self.start + Duration::from_millis(limit_ms));
        let root = config::automation_studio(&host.cwd, &host.home).unwrap();
        let found = candidates(
            &root,
            host,
            Deadline(Instant::now() + Duration::from_secs(60)),
        )
        .unwrap();
        let mut report = Report::new("portfolio");
        let clock = self.clock.clone();
        let outcome = evaluate(
            found,
            window,
            &args,
            deadline,
            (self, clock),
            &mut report,
            None,
        );
        assert!(
            self.windows
                .iter()
                .all(|(start, end)| start == "2024-02-28" && end == "2024-03-01")
        );
        (report, outcome)
    }
}

fn measured(key: &'static str, value: Amount, dates: &[String]) -> Metric {
    let mut metric =
        Metric::new(key, "Fixture definition", "count", "Fixture freshness").finish(Ok(value));
    metric.available_dates = dates.to_vec();
    metric
}

impl Reader for Fixture {
    fn metrics(
        &mut self,
        req: Read<'_>,
        pace_event: &mut dyn FnMut() -> Outcome,
    ) -> Outcome<Vec<Metric>> {
        self.record(req.project, req.provider, "metrics", req.cli_session);
        self.windows
            .push((req.window.start.clone(), req.window.end_exclusive.clone()));
        assert!(self.clock.now() < req.deadline.0);
        let slug = req.project.app.slug.as_deref().unwrap();
        let full = &req.window.dates;
        let observed = if slug == "charlie" {
            &full[..1]
        } else {
            full.as_slice()
        };
        let count = |key, value| measured(key, Amount::Count(value), observed);
        match req.provider {
            Provider::Asc => {
                let mut m = count("first_time_downloads", 10);
                m.processing_dates = if slug == "alpha" {
                    vec!["2024-02-29".into(), "2024-03-01".into()]
                } else {
                    vec!["2024-03-01".into(); 2]
                };
                Ok(vec![m, count("app_units", 30)])
            }
            Provider::Revenuecat => {
                let (revenue, currency) = match slug {
                    "alpha" => ("999999999999999.12345678", "USD"),
                    "bravo" => ("0.87654322", "USD"),
                    "charlie" => ("1.2", "EUR"),
                    _ => ("-0.01", "USD"),
                };
                let mut m = measured("revenue", Amount::Decimal(revenue.into()), observed);
                m.unit = "amount";
                m.currency = Some(currency.into());
                let timestamp = |metric: &mut Metric, ms| {
                    if !slug.starts_with("undated-") {
                        metric.computed_at_unix = Some(ms / 1000);
                        metric.computed_at_unix_ms = Some(ms);
                    }
                };
                timestamp(
                    &mut m,
                    if slug == "delta" {
                        1_709_251_300_999
                    } else {
                        1_709_251_300_111
                    },
                );
                let snapshot_or_flow = |key, value| {
                    let mut metric = count(key, value);
                    timestamp(&mut metric, 1_709_251_300_111);
                    metric
                };
                Ok(vec![
                    m,
                    snapshot_or_flow("trials", if slug == "charlie" { 7 } else { 1 }),
                    snapshot_or_flow("actives", 4),
                    snapshot_or_flow("trials_new", 2),
                    measured(
                        "trial_conversion_rate",
                        Amount::Conversion {
                            numerator: 1,
                            denominator: 2,
                            ratio: 0.5,
                        },
                        observed,
                    ),
                ])
            }
            Provider::Sentry => match slug {
                "bravo" => Err(Failed::blocked(
                    "provider_access_denied",
                    "Check read access.",
                )),
                "overflow" => Ok(vec![count("errors", i64::MAX)]),
                "overflow-one" => Ok(vec![count("errors", 1)]),
                "timeout" => Err(Failed::new("timeout", "Read did not finish.")),
                _ => Ok(vec![count("errors", 0)]),
            },
            Provider::Posthog => {
                let mut queries = 0;
                super::super::events(
                    req.window,
                    req.bundle,
                    &req.project.spec.metrics.posthog_events,
                    |query| {
                        pace_event()?;
                        self.record(req.project, req.provider, "event", req.cli_session);
                        let sql = query["query"]["query"].as_str().unwrap();
                        assert!(sql.contains(&format!("$app_namespace = '{}'", req.bundle)));
                        queries += 1;
                        if queries == 2 {
                            return Err(Failed::blocked(
                                "provider_rate_limited",
                                "Wait before requesting fresh evidence.",
                            ));
                        }
                        Ok(json!({"results":[[0]],"private":"SENTINEL_PROVIDER_DETAIL"}))
                    },
                )
            }
        }
    }

    fn release(&mut self, p: &AutomationProject, _: Deadline) -> Outcome<ReleaseObservation> {
        self.record(p, Provider::Asc, "release", false);
        let (delivery_state, blockers) = if p.app.slug.as_deref() == Some("bravo") {
            (
                DeliveryState::Unknown,
                vec!["The exact app and version were not confirmed by the storefront.".into()],
            )
        } else {
            (DeliveryState::InReview, vec![])
        };
        Ok(ReleaseObservation {
            delivery_state,
            observed_at_unix: 1_709_251_250,
            blockers,
        })
    }
}

#[test]
fn portfolio_compares_only_matching_dates_currencies_and_vintages() {
    let (_temp, host) = studio();
    let root = &host.cwd;
    let all = "app_store_connect=true\nrevenuecat=true\nsentry=true\nposthog=true";
    app(
        root,
        "delta",
        "org.example.delta",
        &PIN_RC.replace("app_first", "app_delta"),
        "revenuecat=true",
        &[],
    );
    app(
        root,
        "bravo",
        "org.example.bravo",
        &format!(
            "{}{}{PIN_SENTRY}{PIN_POSTHOG}",
            PIN_ASC.replace("11", "22"),
            PIN_RC.replace("app_first", "app_bravo")
        ),
        all,
        &["opened"],
    );
    app(
        root,
        "charlie",
        "org.example.charlie",
        &PIN_RC.replace("app_first", "app_charlie"),
        "revenuecat=true\nposthog=true",
        &["opened"],
    );
    app(
        root,
        "alpha",
        "org.example.alpha",
        &format!("{PIN_ASC}{PIN_RC}{PIN_SENTRY}{PIN_POSTHOG}"),
        all,
        &["opened", "paused"],
    );

    let mut f = Fixture::new();
    let (report, outcome) = f.run(&host, None, true, 20_000);
    outcome.unwrap();
    let r = serde_json::to_value(&report.result).unwrap();
    let apps = r["apps"].as_array().unwrap();
    let totals = r["totals"].as_array().unwrap();
    let coverage = r["coverage"].as_array().unwrap();
    assert_eq!(
        apps.iter()
            .map(|a| a["slug"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["alpha", "bravo", "charlie", "delta"]
    );
    assert_eq!(apps[0]["release_state"]["delivery_state"], "IN_REVIEW");
    assert_eq!(apps[1]["release_state"]["delivery_state"], "UNKNOWN");
    assert_eq!(
        apps[1]["sources"][2]["failure"]["code"],
        "provider_access_denied"
    );
    assert_eq!(
        apps[2]["sources"][1]["failure"]["code"],
        "portfolio_binding_missing"
    );
    assert!(apps[2]["release_state"].is_null());
    assert_eq!(r["partial"], true);
    let get =
        |key: &str| -> Vec<&Value> { totals.iter().filter(|row| row["metric"] == key).collect() };
    let revenue = get("revenue");
    assert_eq!(revenue.len(), 3);
    assert!(
        revenue
            .iter()
            .any(|m| m["currency"] == "USD" && m["value"] == "1000000000000000")
    );
    assert!(
        revenue
            .iter()
            .any(|m| m["currency"] == "USD" && m["value"] == "-0.01")
    );
    assert!(revenue.iter().any(|m| m["currency"] == "EUR"
        && m["value"] == "1.2"
        && m["available_dates"] == json!(["2024-02-28"])));
    let trials = get("trials");
    assert_eq!(trials.len(), 2);
    assert!(
        trials.iter().any(|m| m["kind"] == "snapshot"
            && m["value"] == 7
            && m["snapshot_date"] == "2024-02-28")
    );
    assert!(
        trials.iter().any(|m| m["kind"] == "snapshot"
            && m["value"] == 3
            && m["snapshot_date"] == "2024-02-29")
    );
    assert!(
        get("trials_new")
            .iter()
            .all(|m| m["kind"] == "flow" && m["snapshot_date"].is_null())
    );
    let downloads = get("first_time_downloads");
    assert_eq!(downloads.len(), 2);
    assert_eq!(
        downloads[0]["processing_dates"],
        json!(["2024-02-29", "2024-03-01"])
    );
    assert_eq!(downloads[1]["value"], 10);
    assert!(get("app_units").is_empty());
    assert!(get("trial_conversion_rate").is_empty());
    let opened: Vec<_> = coverage
        .iter()
        .filter(|row| row["event"] == "opened")
        .collect();
    assert_eq!(opened.len(), 2);
    for row in opened {
        assert_eq!(row["applicable_apps"], 3);
        assert_eq!(row["contributing_apps"], 1);
        assert_eq!(
            totals[row["total_index"].as_u64().unwrap() as usize]["value"],
            0
        );
    }
    let paused = coverage
        .iter()
        .find(|row| row["event"] == "paused")
        .unwrap();
    assert_eq!(paused["contributing_apps"], 0);
    assert!(paused["total_index"].is_null());
    assert!(
        report
            .text
            .iter()
            .any(|line| line.contains("Sentry errors 0") && line.contains("paused unavailable"))
    );
    assert!(
        report
            .text
            .iter()
            .any(|line| { line.starts_with("charlie ") && line.contains("opened unavailable") })
    );
    assert!(!report.text.iter().any(|line| line.contains("crash")));
    assert!(!r.to_string().contains("SENTINEL_PROVIDER_DETAIL"));
    assert!(!r.to_string().contains("fixture-org"));
    assert!(!r.to_string().contains(root.to_str().unwrap()));

    for provider in Provider::ALL {
        let calls: Vec<_> = f.calls.iter().filter(|c| c.provider == provider).collect();
        let interval = if matches!(provider, Provider::Asc | Provider::Revenuecat) {
            1_000
        } else {
            500
        };
        assert!(
            calls
                .windows(2)
                .all(|pair| pair[1].elapsed - pair[0].elapsed >= Duration::from_millis(interval))
        );
        assert!(
            calls
                .iter()
                .all(|c| c.session == (provider != Provider::Asc))
        );
    }
    assert_eq!(f.calls.iter().filter(|c| c.phase == "release").count(), 2);
    assert_eq!(f.calls.iter().filter(|c| c.phase == "event").count(), 3);
}

#[test]
fn portfolio_never_observes_any_duplicate_and_honors_service_selection() {
    let (_temp, host) = studio();
    let root = &host.cwd;
    for (slug, bundle, pins, toggles) in [
        ("case-a", "org.example.Same", "", ""),
        ("case-b", "org.example.same", "", ""),
        (
            "asc-a",
            "org.example.aa",
            "asc_app_id='000123'\n",
            "app_store_connect=true",
        ),
        (
            "asc-b",
            "org.example.ab",
            "asc_app_id='123'\n",
            "app_store_connect=true",
        ),
        ("rc-a", "org.example.ra", PIN_RC, "revenuecat=true"),
        ("rc-b", "org.example.rb", PIN_RC, "revenuecat=true"),
        (
            "valid",
            "org.example.valid",
            PIN_ASC,
            "app_store_connect=true",
        ),
    ] {
        app(
            root,
            slug,
            bundle,
            &format!("{pins}{PIN_SENTRY}"),
            &format!("sentry=true\n{toggles}"),
            &[],
        );
    }
    let mut f = Fixture::new();
    let (report, outcome) = f.run(&host, Some(Provider::Sentry), false, 20_000);
    outcome.unwrap();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(f.calls[0].slug, "valid");
    assert_eq!(f.calls[0].provider, Provider::Sentry);
    assert!(!f.calls[0].session);
    for row in &report.result.apps[..6] {
        assert_eq!(row.errors[0].code, "duplicate_app");
        assert!(row.sources.is_empty());
    }
    let coverage = &report.result.coverage[0];
    assert_eq!(coverage.applicable_apps, 7);
    assert_eq!(coverage.contributing_apps, 1);

    // Identical canonical roots invalidate both rows even with differing identities.
    let project = |slug| config::automation(Some(&root.join(slug)), &host).unwrap();
    let first = project("valid");
    let other = project("case-a");
    let mut found = [
        Candidate::declared(other.root.clone(), first.app),
        Candidate::declared(other.root, other.app),
    ];
    reject_duplicates(&mut found);
    assert!(
        found
            .iter()
            .all(|c| c.app.errors[0].code == "duplicate_app")
    );
}

#[test]
fn portfolio_rejects_both_duplicates_even_when_one_automation_file_is_invalid() {
    let (_temp, host) = studio();
    let root = &host.cwd;
    for slug in ["valid", "broken"] {
        let child = app(
            root,
            slug,
            "org.example.same",
            PIN_SENTRY,
            "sentry=true",
            &[],
        );
        if slug == "broken" {
            fs::write(child.join("biner.automation.toml"), "[release").unwrap();
        }
    }
    let mut f = Fixture::new();
    let (report, outcome) = f.run(&host, Some(Provider::Sentry), false, 20_000);
    assert_eq!(outcome.unwrap_err().code, "portfolio_failed");
    assert!(f.calls.is_empty());
    assert!(report.result.totals.is_empty());
    for row in &report.result.apps {
        assert!(row.errors.iter().any(|e| e.code == "duplicate_app"));
    }
    assert!(
        report.result.apps[0]
            .errors
            .iter()
            .any(|e| e.code == "invalid_app")
    );
}

#[test]
fn portfolio_keeps_undated_charts_separate_and_combines_uncached_event_reads() {
    let (_temp, host) = studio();
    for (slug, pin) in [
        ("undated-alpha", PIN_RC.to_owned()),
        ("undated-bravo", PIN_RC.replace("app_first", "app_second")),
    ] {
        app(
            &host.cwd,
            slug,
            &format!("org.example.{slug}"),
            &format!("{pin}{PIN_POSTHOG}"),
            "revenuecat=true\nposthog=true",
            &["opened"],
        );
    }
    let (report, outcome) = Fixture::new().run(&host, None, false, 20_000);
    outcome.unwrap();
    assert!(report.result.partial);
    let totals = &report.result.totals;
    let revenue = totals
        .iter()
        .filter(|row| row.metric == "revenue")
        .collect::<Vec<_>>();
    assert_eq!(revenue.len(), 2);
    assert!(
        revenue
            .iter()
            .all(|row| matches!(&row.value, Some(Amount::Decimal(amount)) if amount == "-0.01"))
    );
    let coverage = &report.result.coverage;
    let event = coverage
        .iter()
        .find(|row| row.event.as_deref() == Some("opened"))
        .unwrap();
    assert!(event.complete);
    assert_eq!(event.contributing_apps, 2);
    assert!(matches!(
        totals[event.total_index.unwrap()].value,
        Some(Amount::Count(0))
    ));
}

#[test]
fn portfolio_does_not_hide_remaining_rows_or_events_at_deadline() {
    let (_temp, host) = studio();
    for (slug, pin) in [
        ("alpha", PIN_ASC.to_owned()),
        ("bravo", PIN_ASC.replace("11", "22")),
    ] {
        app(
            &host.cwd,
            slug,
            &format!("org.example.{slug}"),
            &format!("{pin}{PIN_POSTHOG}"),
            "app_store_connect=true\nposthog=true",
            &["opened", "paused"],
        );
    }
    let mut f = Fixture::new();
    let (report, outcome) = f.run(&host, None, false, 750);
    outcome.unwrap();
    assert_eq!(
        f.calls
            .iter()
            .map(|c| (c.provider, c.phase, c.elapsed.as_millis()))
            .collect::<Vec<_>>(),
        [
            (Provider::Asc, "metrics", 0),
            (Provider::Posthog, "metrics", 0),
            (Provider::Posthog, "event", 500),
        ]
    );
    let a = &report.result.apps[0];
    assert_eq!(a.errors[0].code, "timeout");
    assert_eq!(
        a.sources[1].metrics.as_ref().unwrap()[1]
            .failure
            .as_ref()
            .unwrap()
            .code,
        "timeout"
    );
    let b = &report.result.apps[1];
    assert_eq!(b.sources.len(), 2);
    assert!(
        b.sources
            .iter()
            .all(|s| s.failure.as_ref().unwrap().code == "timeout")
    );
    assert!(report.result.partial);
}

#[test]
fn portfolio_does_not_round_large_decimals_or_wrap_counts() {
    for n in [
        i128::MIN,
        i128::MAX,
        123_456_789_012_345_678_901_234_567_895,
    ] {
        let s = charts::decimal(n);
        assert_eq!(charts::parse_fixed(&s, None).unwrap(), n);
    }
    assert!(charts::parse_fixed("1000000000000000000000000000000000000", None).is_err());
    assert!(Sum::Decimal(i128::MAX).add(Sum::Decimal(1)).is_none());
    let (_temp, host) = studio();
    for slug in ["overflow-one", "overflow"] {
        app(
            &host.cwd,
            slug,
            &format!("org.example.{slug}"),
            PIN_SENTRY,
            "sentry=true",
            &[],
        );
    }
    let (report, outcome) = Fixture::new().run(&host, Some(Provider::Sentry), false, 20_000);
    outcome.unwrap();
    let total = &report.result.totals[0];
    assert!(total.value.is_none());
    assert_eq!(
        total.failure.as_ref().unwrap().code,
        "portfolio_total_invalid"
    );
    assert!(report.result.partial);
}

#[test]
fn portfolio_discards_links_legacy_manifests_and_nested_subtrees() {
    let (_temp, host) = studio();
    let root = &host.cwd;
    let nested = root.join("nested-studio");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("biner.toml"), STUDIO).unwrap();
    app(
        &nested,
        "ignored",
        "org.example.ignored",
        PIN_SENTRY,
        "sentry=true",
        &[],
    );
    fs::create_dir(root.join("unrelated")).unwrap();
    let valid = app(
        root,
        "valid",
        "org.example.valid",
        PIN_SENTRY,
        "sentry=true",
        &[],
    );
    let invalid = root.join("invalid");
    fs::create_dir(&invalid).unwrap();
    fs::write(invalid.join("biner.toml"), "SECRET_SENTINEL = [").unwrap();
    let legacy = root.join("legacy");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("biner.toml"), "[integrations]\nsentry=true").unwrap();
    symlink(&valid, root.join("alias")).unwrap();
    let target = app(
        root,
        "hardlinked",
        "org.example.hardlinked",
        PIN_SENTRY,
        "sentry=true",
        &[],
    );
    fs::hard_link(target.join("biner.toml"), root.join("second-link")).unwrap();
    let linked = root.join("linked-manifest");
    fs::create_dir(&linked).unwrap();
    symlink(valid.join("biner.toml"), linked.join("biner.toml")).unwrap();
    let writable = app(
        root,
        "writable",
        "org.example.writable",
        PIN_SENTRY,
        "sentry=true",
        &[],
    );
    fs::set_permissions(writable, fs::Permissions::from_mode(0o775)).unwrap();
    app(root, "missing-bundle", "", PIN_SENTRY, "sentry=true", &[]);

    let mut f = Fixture::new();
    let (report, outcome) = f.run(&host, None, false, 20_000);
    outcome.unwrap();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(f.calls[0].slug, "valid");
    assert_eq!(report.result.apps.len(), 8);
    let errors = report
        .result
        .apps
        .iter()
        .flat_map(|a| &a.errors)
        .map(|f| f.code)
        .collect::<Vec<_>>();
    assert_eq!(
        errors,
        [
            "unsafe_app",
            "unsafe_app",
            "invalid_app",
            "invalid_app",
            "unsafe_app",
            "app_identity_missing",
            "unsafe_app"
        ]
    );
    let output = serde_json::to_string(&report).unwrap();
    assert!(!output.contains("SECRET_SENTINEL"));
    assert!(!output.contains("org.example.ignored"));
    assert!(!output.contains("org.example.hardlinked"));
}

#[test]
fn portfolio_distinguishes_empty_unavailable_and_failed() {
    let (_temp, host) = studio();
    let mut f = Fixture::new();
    let (_, outcome) = f.run(&host, None, false, 20_000);
    let failure = outcome.unwrap_err();
    assert!(failure.blocked);
    assert_eq!(failure.code, "portfolio_empty");
    app(
        &host.cwd,
        "bravo",
        "org.example.bravo",
        PIN_SENTRY,
        "sentry=true",
        &[],
    );
    let (unrequested, outcome) = f.run(&host, Some(Provider::Posthog), false, 20_000);
    assert_eq!(outcome.unwrap_err().code, "portfolio_unavailable");
    assert!(unrequested.result.coverage.is_empty());
    assert!(!unrequested.result.partial);
    assert!(f.calls.is_empty());
    let (denied, outcome) = f.run(&host, Some(Provider::Sentry), false, 20_000);
    assert!(outcome.unwrap_err().blocked);
    assert!(denied.result.partial);
    app(
        &host.cwd,
        "timeout",
        "org.example.timeout",
        PIN_SENTRY,
        "sentry=true",
        &[],
    );
    let (_, outcome) = f.run(&host, Some(Provider::Sentry), false, 20_000);
    let failure = outcome.unwrap_err();
    assert!(!failure.blocked);
    assert_eq!(failure.code, "portfolio_failed");
}

#[test]
fn portfolio_rejects_over_limit_preflight_without_provider_work() {
    let (_temp, host) = studio();
    for i in 0..=MAX_CANDIDATES {
        symlink("missing", host.cwd.join(format!("alias-{i}"))).unwrap();
    }
    let error = candidates(
        &host.cwd,
        &host,
        Deadline(Instant::now() + Duration::from_secs(10)),
    )
    .err()
    .unwrap();
    assert_eq!(error.code, "portfolio_scan_failed");
}
