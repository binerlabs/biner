use super::*;
use crate::operation::Failed;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    time::{Duration, Instant},
};

const NOW: u64 = 1_709_251_200; // 2024-03-01 00:00 UTC, including leap-day coverage.
const BUNDLE: &str = "org.example.reader";

fn binding(provider: Provider, namespace: &str) -> Binding {
    Binding {
        service: provider,
        bundle: BUNDLE.into(),
        origin: "scoped_credential",
        namespace: namespace.into(),
        vendor_namespace: None,
        events: vec!["opened".into()],
    }
}

fn source(
    service: Provider,
    w: &Window,
    metric: super::super::Metric,
    observed_at_unix: u64,
) -> Source {
    let mut source = Source::from_read(service, Ok(vec![metric]), w, false);
    source.observed_at_unix = observed_at_unix;
    source
}

fn metric(w: &Window, kind: &'static str, value: Amount) -> super::super::Metric {
    let mut metric = super::super::Metric::new(
        kind,
        "Verified fixture attribution",
        "count",
        "Daily provider compute",
    );
    metric.available_dates = w.dates.clone();
    metric.computed_at_unix_ms = Some(NOW * 1000);
    metric.finish(Ok(value))
}

fn ratio(numerator: u64, denominator: u64) -> Amount {
    Amount::Conversion {
        numerator,
        denominator,
        ratio: numerator as f64 / denominator as f64,
    }
}

#[test]
fn matching_windows_compare_exact_counts_and_guard_small_cohorts() {
    let options = Options {
        opportunities: true,
        lag_days: 2,
        ..Options::default()
    };
    let (current, Some(previous)) = options.list(NOW, 2).unwrap() else {
        panic!()
    };
    assert_eq!(current.end_exclusive, "2024-02-28");
    assert_eq!(previous.end_exclusive, current.start);
    let mut rows = Evidence::new(
        vec![binding(Provider::Revenuecat, "fixture-project")],
        &options,
    );
    for (w, count, conversions) in [(&current, 60, ratio(1, 2)), (&previous, 40, ratio(1, 4))] {
        rows.add(
            &source(
                Provider::Revenuecat,
                w,
                metric(w, "trials_new", Amount::Count(count)),
                NOW,
            ),
            BUNDLE,
            w,
        );
        rows.add(
            &source(
                Provider::Revenuecat,
                w,
                metric(w, "trial_conversion_rate", conversions),
                NOW,
            ),
            BUNDLE,
            w,
        );
    }
    let report = Analysis::make(rows, &current, Some(&previous), &options, NOW);
    let c = &report.comparisons;
    assert_eq!(c[0].percentage_point_change, Some(25.0));
    assert_eq!(c[0].opportunity_guard, Some("insufficient_sample"));
    assert!(c[0].opportunity.is_none());
    assert_eq!(c[1].exact_delta, Some(Amount::Count(20)));
    assert_eq!(c[1].relative_change_percent, Some(50.0));
    assert_eq!(c[1].opportunity.as_ref().unwrap().direction, "increase");
}

#[test]
fn unlike_currency_timezone_and_provider_namespace_never_pair() {
    let options = Options {
        compare: true,
        ..Options::default()
    };
    let (current, Some(previous)) = options.list(NOW, 1).unwrap() else {
        panic!()
    };
    for (old_namespace, old_currency, old_tz) in [
        ("old-project", "USD", "UTC"),
        ("active-project", "IDR", "UTC"),
        ("active-project", "USD", "America/Los_Angeles"),
    ] {
        let mut previous_row = metric(&previous, "revenue", Amount::Decimal("11.01".into()));
        previous_row.timezone = old_tz;
        previous_row.currency = Some(old_currency.into());
        let mut current_row = metric(&current, "revenue", Amount::Decimal("21.04".into()));
        current_row.currency = Some("USD".into());
        let mut rows = Evidence::new(vec![binding(Provider::Revenuecat, old_namespace)], &options);
        rows.add(
            &source(Provider::Revenuecat, &previous, previous_row, NOW),
            BUNDLE,
            &previous,
        );
        rows.bindings = vec![binding(Provider::Revenuecat, "active-project")];
        rows.add(
            &source(Provider::Revenuecat, &current, current_row, NOW),
            BUNDLE,
            &current,
        );
        let report = Analysis::make(rows, &current, Some(&previous), &options, NOW);
        assert_eq!(report.comparisons.len(), 2);
        assert!(
            report
                .comparisons
                .iter()
                .all(|c| c.reason == Some("no_matching_period_definition_or_scope"))
        );
    }
}

#[test]
fn provisional_partial_stale_and_zero_are_not_interchangeable() {
    let options = Options {
        compare: true,
        daily: true,
        ..Options::default()
    };
    let (current, Some(previous)) = options.list(NOW, 2).unwrap() else {
        panic!()
    };
    for (partial, state, observed, guard) in [
        (
            false,
            State::Provisional,
            NOW,
            Some("provisional_stale_or_unavailable"),
        ),
        (true, State::Observed, NOW, Some("incomplete_date_coverage")),
        (
            false,
            State::Observed,
            NOW - FRESH_SECONDS - 1,
            Some("provisional_stale_or_unavailable"),
        ),
        (false, State::Observed, NOW, None),
    ] {
        let mut rows = Evidence::new(vec![binding(Provider::Asc, "fixture-team")], &options);
        let mut current_row = metric(&current, "first_time_downloads", Amount::Count(0));
        if partial {
            current_row.available_dates.pop();
        }
        current_row.daily = vec![
            Day::new(
                &current.dates[0],
                state,
                Some(Amount::Count(0)),
                Some(&current.end_exclusive),
            ),
            if partial {
                Day::new(&current.dates[1], State::MissingOrSuppressed, None, None)
            } else {
                Day::new(
                    &current.dates[1],
                    State::Observed,
                    Some(Amount::Count(0)),
                    Some(&current.end_exclusive),
                )
            },
        ];
        rows.add(
            &source(Provider::Asc, &current, current_row, observed),
            BUNDLE,
            &current,
        );
        rows.add(
            &source(
                Provider::Asc,
                &previous,
                metric(&previous, "first_time_downloads", Amount::Count(1)),
                NOW,
            ),
            BUNDLE,
            &previous,
        );
        let mut settings = Options {
            history: observed != NOW,
            ..Options::default()
        };
        settings.daily = true;
        let report = Analysis::make(rows, &current, Some(&previous), &settings, NOW);
        assert_eq!(report.comparisons[0].reason, guard);
        assert_eq!(
            report.observations.iter().any(|row| row.key.daily
                && row.state == State::MissingOrSuppressed
                && row.value.is_none()),
            partial
        );
        if guard.is_none() {
            assert_eq!(report.comparisons[0].exact_delta, Some(Amount::Count(-1)));
        }
    }
}

#[test]
fn delayed_apple_refresh_replaces_only_newer_matching_daily_vintage() {
    let opts = Options {
        snapshot: true,
        ..Options::default()
    };
    let (w, _) = opts.list(NOW, 3).unwrap();
    let row = |value, vintage: &str, observed| {
        let mut m = metric(&w, "first_time_downloads", Amount::Count(value));
        m.daily = vec![Day::new(
            &w.dates[0],
            State::Observed,
            Some(Amount::Count(value)),
            Some(vintage),
        )];
        let mut evidence = Evidence::new(vec![binding(Provider::Asc, "fixture-team")], &opts);
        evidence.add(&source(Provider::Asc, &w, m, observed), BUNDLE, &w);
        evidence.rows
    };
    let older = row(10, "2024-02-28", NOW + DAY);
    let corrected = row(12, "2024-02-29", NOW);
    let updated = storage::reconciled(&corrected, &older, "2024-02-01");
    let daily: Vec<_> = updated.iter().filter(|r| r.key.daily).collect();
    assert_eq!(daily.len(), 1);
    assert_eq!(daily[0].value, Some(Amount::Count(12)));
    assert!(storage::reconciled(&corrected, &older, "2024-03-01").is_empty());
}

#[test]
fn history_never_reuses_another_namespace_or_event_and_exports_no_raw_values() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let root = home.join("app");
    let out = home.join("private-exports");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&out).unwrap();
    fs::set_permissions(&out, fs::Permissions::from_mode(0o700)).unwrap();
    let mut host = BuildHost::system().unwrap();
    host.home = home;
    host.cwd = root.clone();
    let opts = Options {
        snapshot: true,
        ..Options::default()
    };
    let (w, _) = opts.list(NOW, 1).unwrap();
    let command = "metrics";
    let deadline = Deadline(Instant::now() + Duration::from_secs(10));
    let mut input = Evidence::new(vec![binding(Provider::Posthog, "fixture-project")], &opts);
    let mut count = metric(&w, "event_count", Amount::Count(0));
    count.event = Some("opened".into());
    input.add(&source(Provider::Posthog, &w, count, NOW), BUNDLE, &w);
    let mut fail = Source::from_read(
        Provider::Posthog,
        Err(Failed::new("denied", "PRIVATE_SENTINEL")),
        &w,
        false,
    );
    fail.observed_at_unix = NOW;
    input.add(&fail, BUNDLE, &w);
    storage::save(
        &Run {
            host: &host,
            root: &root,
            command,
            current: &w,
            previous: None,
            options: &opts,
            now: NOW,
            deadline,
        },
        &input,
    )
    .unwrap();
    let history = Options {
        history: true,
        ..Options::default()
    };
    let run = Run {
        host: &host,
        root: &root,
        command,
        current: &w,
        previous: None,
        options: &history,
        now: NOW,
        deadline,
    };
    let mut changed = Evidence::new(vec![binding(Provider::Posthog, "other-project")], &history);
    storage::load(&run, &mut changed).unwrap();
    assert!(changed.rows.is_empty());
    let mut changed_event = binding(Provider::Posthog, "fixture-project");
    changed_event.events = vec!["saved".into()];
    let mut changed = Evidence::new(vec![changed_event], &history);
    storage::load(&run, &mut changed).unwrap();
    assert!(!changed.rows.iter().any(|r| r.value.is_some()));
    let mut retained = Evidence::new(
        vec![binding(Provider::Posthog, "fixture-project")],
        &history,
    );
    storage::load(&run, &mut retained).unwrap();
    let report = Analysis::make(retained, &w, None, &history, NOW);
    assert!(report.available());
    for name in ["snapshot.json", "snapshot.csv", "snapshot.md"] {
        let destination = out.join(name);
        storage::export(&run, &destination, &report).unwrap();
        let bytes = fs::read(&destination).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("PRIVATE_SENTINEL"));
        assert!(String::from_utf8_lossy(&bytes).contains("opened"));
        assert_eq!(destination.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(storage::export(&run, &destination, &report).is_err());
        assert_eq!(fs::read(&destination).unwrap(), bytes);
    }
    let aliased = out.join("alias.json");
    symlink(out.join("snapshot.json"), &aliased).unwrap();
    assert!(storage::export(&run, &aliased, &report).is_err());
    assert!(storage::export(&run, &root.join("forbidden.json"), &report).is_err());
    let value = serde_json::to_value(report).unwrap();
    assert!(
        value["observations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["value"] == json!(0))
    );
}
