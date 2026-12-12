//! On-demand aggregate reads. Keep provider data out of the report type.
use crate::{
    build,
    config::{self, AutomationProject, Service},
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    plan,
    providers::{posthog, sentry},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod apple;
mod charts;
mod intelligence;
pub(crate) mod portfolio;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) posthog_events: Vec<String>,
}

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    common: Common,
    /// Request 1–90 complete UTC days, excluding today.
    #[arg(long, default_value_t = 7, value_parser = clap::value_parser!(u64).range(1..=90))]
    days: u64,
    /// Read just this enabled service. Uses scoped credentials, never captures events.
    #[arg(long, value_enum)]
    service: Option<Provider>,
    /// Use existing CLI sessions for RevenueCat, Sentry and PostHog reads. Apple auth is unchanged.
    #[arg(long)]
    cli_session: bool,
    #[command(flatten)]
    advanced: intelligence::Options,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
enum Provider {
    Asc,
    Revenuecat,
    Sentry,
    Posthog,
}

impl Provider {
    const ALL: [Self; 4] = [Self::Asc, Self::Revenuecat, Self::Sentry, Self::Posthog];

    fn select(
        p: &AutomationProject,
        requested: Option<Self>,
    ) -> impl Iterator<Item = Self> + Clone {
        Self::ALL.into_iter().filter(move |&provider| {
            requested.map_or_else(|| p.enabled(provider.service()), |v| v == provider)
        })
    }

    fn session(self, requested: bool) -> bool {
        requested && self != Self::Asc
    }

    fn service(self) -> Service {
        match self {
            Self::Asc => Service::Asc,
            Self::Revenuecat => Service::RevenueCat,
            Self::Sentry => Service::Sentry,
            Self::Posthog => Service::PostHog,
        }
    }
}

const DAY: u64 = 86_400;

#[derive(Serialize)]
struct Window {
    start: String,
    end_exclusive: String,
    timezone: &'static str,
    #[serde(skip)]
    first_unix: u64,
    #[serde(skip)]
    end_unix: u64,
    #[serde(skip)]
    dates: Vec<String>,
    #[serde(skip)]
    as_of_unix: u64,
    #[serde(skip)]
    details: bool,
}

fn date(seconds: u64) -> Outcome<String> {
    let invalid = || Failed::new("invalid_date", "Check the system clock and report dates.");
    let seconds: libc::time_t = seconds.try_into().map_err(|_| invalid())?;
    let mut tm = std::mem::MaybeUninit::uninit();
    // gmtime_r initializes the caller's tm on success and never mutates process TZ.
    let tm = unsafe { libc::gmtime_r(&seconds, tm.as_mut_ptr()).as_ref() }.ok_or_else(invalid)?;
    if !(70..=8099).contains(&tm.tm_year) {
        return Err(invalid());
    }
    Ok(format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    ))
}

impl Window {
    #[cfg(test)]
    fn new(now: u64, days: u64) -> Outcome<Self> {
        Self::finished(now, days, 0, false)
    }

    fn finished(now: u64, days: u64, lag: u64, details: bool) -> Outcome<Self> {
        let as_of_unix = now - now % DAY;
        let end_unix = as_of_unix
            .checked_sub(lag * DAY)
            .ok_or_else(|| Failed::new("clock_invalid", "Check the system clock."))?;
        let first_unix = end_unix
            .checked_sub(days * DAY)
            .ok_or_else(|| Failed::new("clock_invalid", "Check the system clock."))?;
        let dates = (0..days)
            .map(|n| date(first_unix + n * DAY))
            .collect::<Outcome<Vec<_>>>()?;
        Ok(Self {
            start: date(first_unix)?,
            end_exclusive: date(end_unix)?,
            first_unix,
            end_unix,
            dates,
            timezone: "UTC",
            as_of_unix,
            details,
        })
    }
}

#[derive(Default, Serialize)]
struct Fields {
    bundle_id: Option<String>,
    requested_window: Option<Window>,
    partial: bool,
    sources: Vec<Source>,
    #[serde(skip_serializing_if = "Option::is_none")]
    intelligence: Option<intelligence::Analysis>,
}

#[derive(Serialize)]
struct Source {
    service: Provider,
    origin: &'static str,
    observed_at_unix: u64,
    status: &'static str,
    metrics: Option<Vec<Metric>>,
    failure: Option<Failed>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Amount {
    Count(i64),
    Decimal(String),
    Conversion {
        numerator: u64,
        denominator: u64,
        ratio: f64,
    },
}

#[derive(Serialize)]
struct Metric {
    metric: &'static str,
    definition: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<String>,
    unit: &'static str,
    currency: Option<String>,
    timezone: &'static str,
    available_dates: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    provisional_dates: Vec<String>,
    // Apple correction batches can have different vintages for each event date.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    processing_dates: Vec<String>,
    computed_at_unix: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    computed_at_unix_ms: Option<u64>,
    freshness: &'static str,
    #[serde(skip)]
    daily: Vec<intelligence::Day>,
    #[serde(skip)]
    snapshot_series: bool,
    value: Option<Amount>,
    failure: Option<Failed>,
}

impl Metric {
    fn new(
        metric: &'static str,
        definition: &'static str,
        unit: &'static str,
        freshness: &'static str,
    ) -> Self {
        Self {
            metric,
            definition,
            unit,
            freshness,
            event: None,
            currency: None,
            timezone: "UTC",
            available_dates: vec![],
            provisional_dates: vec![],
            processing_dates: vec![],
            computed_at_unix: None,
            computed_at_unix_ms: None,
            daily: vec![],
            snapshot_series: false,
            value: None,
            failure: None,
        }
    }

    fn finish(mut self, result: Outcome<Amount>) -> Self {
        match result {
            Ok(value) => self.value = Some(value),
            Err(error) => self.failure = Some(error),
        }
        self
    }
}

fn invalid() -> Failed {
    Failed::new(
        "invalid_aggregate",
        "Check the provider's aggregate response format, dates, completeness and numeric bounds.",
    )
}

fn scope() -> Failed {
    Failed::blocked(
        "metrics_binding_unverified",
        "Verify the app bundle and exact provider organization, project and app bindings with setup --plan --auth.",
    )
}

fn bundle(app: &config::App) -> Outcome<&str> {
    app.bundle_id
        .as_deref()
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        })
        .ok_or_else(scope)
}

fn empty() -> Failed {
    Failed::blocked(
        "metrics_unavailable",
        "No complete matching aggregate was reported. Check reporting delay, scope and access; missing data is not zero.",
    )
}

fn count(value: &Value) -> Outcome<i64> {
    value.as_i64().filter(|&v| v >= 0).ok_or_else(invalid)
}

fn verified(evidence: &Value, org: Option<&str>, project: Option<String>) -> Outcome {
    if evidence["bound"] != true
        || org.is_none()
        || project.is_none()
        || evidence["org"].as_str() != org
        || evidence["project_id"].as_str() != project.as_deref()
    {
        return Err(scope());
    }
    Ok(())
}

// Sentry Apple's default release name is CFBundleIdentifier@shortVersion+build.
// Project scope alone cannot establish which app emitted an error.
fn errors(
    w: &Window,
    target: &str,
    bundle: &str,
    read: impl FnOnce(&[&str]) -> Outcome<Value>,
) -> Outcome<Vec<Metric>> {
    let range = format!("{}T00:00:00Z..{}T00:00:00Z", w.start, w.end_exclusive);
    let filter = format!("release:{bundle}@*");
    let reply = read(&[
        "explore", target, "-F", "count()", "--period", &range, "-q", &filter, "--fresh", "--json",
    ])?;
    let rows = reply["data"].as_array().ok_or_else(invalid)?;
    let mut m = Metric::new(
        "errors",
        "Sentry errors in releases named <bundle>@… across environments; not unique users or crashes.",
        "events",
        "Fresh Explore query; ingestion delay unknown.",
    );
    let value = match rows.as_slice() {
        [] => Err(empty()),
        [row] => count(&row["count()"]).map(Amount::Count),
        _ => Err(invalid()),
    };
    if value.is_ok() {
        m.available_dates.clone_from(&w.dates);
    }
    Ok(vec![m.finish(value)])
}

fn event_names(names: &[String]) -> Outcome {
    if names.is_empty()
        || names.len() > 20
        || names.iter().enumerate().any(|(index, n)| {
            n.trim().is_empty()
                || n.len() > 100
                || names[..index].contains(n)
                || !n
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_$ .:-".contains(&b))
        })
    {
        return Err(Failed::blocked(
            "posthog_events_required",
            "Set metrics.posthog_events to 1–20 distinct nonempty event names (up to 100 ASCII letters, digits, spaces or _$.:-).",
        ));
    }
    Ok(())
}

// PostHog iOS sets $app_namespace from Bundle.main. Both interpolated strings are
// allowlisted literals, never query fragments; epoch comparisons ignore project TZ.
fn events(
    w: &Window,
    bundle: &str,
    names: &[String],
    mut query: impl FnMut(&Value) -> Outcome<Value>,
) -> Outcome<Vec<Metric>> {
    event_names(names)?;
    let mut metrics = Vec::with_capacity(names.len());
    for name in names {
        let sql = format!(
            "SELECT count() AS total FROM events WHERE properties.$app_namespace = '{bundle}' AND event = '{name}' AND toUnixTimestamp(timestamp) >= {} AND toUnixTimestamp(timestamp) < {}",
            w.first_unix, w.end_unix
        );
        let body = json!({"query":{"kind":"HogQLQuery", "query":sql}, "refresh":"force_blocking"});
        let result = query(&body).and_then(|reply| {
            if reply["is_cached"] == true
                || reply["query_status"]["complete"] == false
                || reply["hasMore"] == true
                || !reply["error"].is_null()
            {
                return Err(Failed::blocked(
                    "posthog_pending",
                    "Retry after a complete, uncached Query Read response is available.",
                ));
            }
            match reply["results"].as_array().ok_or_else(invalid)?.as_slice() {
                [] => Err(empty()),
                [row] if row.as_array().is_some_and(|r| r.len() == 1) => {
                    count(&row[0]).map(Amount::Count)
                }
                _ => Err(invalid()),
            }
        });
        let mut m = Metric::new(
            "event_count",
            "PostHog events matching this name and the iOS bundle namespace; not unique people.",
            "events",
            "Uncached query; ingestion delay unknown.",
        );
        m.event = Some(name.clone());
        if result.is_ok() {
            m.available_dates.clone_from(&w.dates);
        }
        metrics.push(m.finish(result));
    }
    Ok(metrics)
}

struct Read<'a> {
    project: &'a AutomationProject,
    provider: Provider,
    bundle: &'a str,
    window: &'a Window,
    deadline: Deadline,
    cli_session: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Collection {
    App,
    Portfolio,
    PortfolioAnalysis,
}

fn collect(
    request: Read<'_>,
    collection: Collection,
    mut pace_event: impl FnMut() -> Outcome,
) -> Outcome<Vec<Metric>> {
    let _phase = crate::profile::phase(match request.provider {
        Provider::Asc => "metrics.asc",
        Provider::Revenuecat => "metrics.revenuecat",
        Provider::Sentry => "metrics.sentry",
        Provider::Posthog => "metrics.posthog",
    });
    let Read {
        project: p,
        provider,
        bundle,
        window: w,
        deadline: d,
        cli_session,
    } = request;
    d.left()?;
    if !p.enabled(provider.service()) {
        return Err(Failed::blocked(
            "service_not_enabled",
            "Enable and bind the requested metrics integration first.",
        ));
    }
    match provider {
        Provider::Asc => apple::collect(p, bundle, w, d, collection),
        Provider::Revenuecat => charts::collect(p, w, d, cli_session, collection),
        Provider::Sentry => {
            let org = p.studio.sentry_org.as_deref().ok_or_else(scope)?;
            let slug = p.app.sentry_project_slug.as_deref().ok_or_else(scope)?;
            errors(w, &format!("{org}/{slug}"), bundle, |args| {
                sentry::read(p, args, d, cli_session)
            })
        }
        Provider::Posthog => {
            event_names(&p.spec.metrics.posthog_events)?;
            let inspection = if cli_session {
                posthog::session_status(p, d)?
            } else {
                posthog::inspect(p, d)?
            };
            verified(
                &inspection.evidence,
                p.app.posthog_org_id.as_deref(),
                config::scalar_text(p.app.posthog_project_id.as_ref()),
            )?;
            let mut metrics = events(w, bundle, &p.spec.metrics.posthog_events, |body| {
                pace_event()?;
                if cli_session {
                    posthog::session_query(p, body, d)
                } else {
                    posthog::query(p, body, d)
                }
            })?;
            if cli_session {
                for metric in &mut metrics {
                    metric.freshness =
                        "CLI aggregate; cache freshness and ingestion delay unknown.";
                }
            }
            Ok(metrics)
        }
    }
}

impl Source {
    fn from_read(
        service: Provider,
        read: Outcome<Vec<Metric>>,
        window: &Window,
        cli_session: bool,
    ) -> Self {
        let (metrics, failure, status) = match read {
            Err(e) => {
                let status = if e.blocked { "BLOCKED" } else { "FAIL" };
                (None, Some(e), status)
            }
            Ok(metrics) => {
                let status = if metrics.iter().any(|m| m.value.is_some()) {
                    if metrics.iter().any(|m| {
                        m.failure.is_some()
                            || !m.provisional_dates.is_empty()
                            || m.available_dates.len() < window.dates.len()
                    }) {
                        "PARTIAL"
                    } else {
                        "PASS"
                    }
                } else if metrics
                    .iter()
                    .any(|m| m.failure.as_ref().is_some_and(|e| !e.blocked))
                {
                    "FAIL"
                } else {
                    "BLOCKED"
                };
                (Some(metrics), None, status)
            }
        };
        Self {
            service,
            origin: if cli_session {
                "cli_session"
            } else {
                "scoped_credential"
            },
            observed_at_unix: operation::now(),
            status,
            metrics,
            failure,
        }
    }
}

fn summarize(report: &mut Report<Fields>, window: &Window) -> Outcome {
    let mut available = false;
    let mut failed = false;
    for source in &report.result.sources {
        let label = source.service.service().slug();
        available |= matches!(source.status, "PASS" | "PARTIAL");
        failed |= source.status == "FAIL";
        report.result.partial |= source.status != "PASS";
        report.text.push(format!("{label}: {}", source.status));
        if let Some(e) = &source.failure {
            report.text.push(format!("{}: {}", e.code, e.message));
        }
        for m in source.metrics.iter().flatten() {
            let value = match &m.value {
                Some(Amount::Count(n)) => n.to_string(),
                Some(Amount::Decimal(amount)) => amount.clone(),
                Some(Amount::Conversion {
                    numerator,
                    denominator,
                    ..
                }) => format!("{numerator}/{denominator}"),
                None => "unavailable".into(),
            };
            report.text.push(format!(
                "  {}: {value} {} ({}/{} days, {}; observed {}). {} {}",
                m.event.as_deref().unwrap_or(m.metric),
                m.currency.as_deref().unwrap_or(m.unit),
                m.available_dates.len(),
                window.dates.len(),
                m.timezone,
                source.observed_at_unix,
                m.definition,
                m.freshness
            ));
            if let Some(e) = &m.failure {
                report.text.push(format!("  {}: {}", e.code, e.message));
            }
        }
    }
    if available {
        Ok(())
    } else if failed {
        Err(Failed::new(
            "metrics_failed",
            "No aggregates returned. Resolve the source failures above.",
        ))
    } else {
        Err(Failed::blocked(
            "metrics_unavailable",
            "No available aggregates. Check enabled services, app bindings, read permissions and reporting delays.",
        ))
    }
}

pub(crate) fn run(args: Args) -> u8 {
    Report::<Fields>::perform("metrics", &args.common, |report, d| {
        let (host, p) = {
            let _phase = crate::profile::phase("metrics.scope");
            let host = plan::host()?;
            let p = config::automation(args.common.project.as_deref(), &host)?;
            (host, p)
        };
        report.project_path = Some(build::path_text(&p.root));
        let bundle = bundle(&p.app)?;
        report.result.bundle_id = Some(bundle.to_owned());
        let now = operation::now();
        let (w, previous) = args.advanced.list(now, args.days)?;
        report.text.push(format!(
            "UTC days: {} to {} (exclusive).",
            w.start, w.end_exclusive
        ));
        report.stage = "metrics";
        let mut previous_sources = vec![];
        let historical = args.advanced.historical();
        if !historical {
            let providers = Provider::select(&p, args.service);
            let mut slots = if previous.is_some() {
                2 * providers.clone().count() as u32
            } else {
                0
            };
            let mut pacer = portfolio::Pacer::new(portfolio::SystemClock);
            for service in providers {
                let session = service.session(args.cli_session);
                for (window, sources) in std::iter::once((&w, &mut report.result.sources))
                    .chain(previous.as_ref().zip(Some(&mut previous_sources)))
                {
                    let budget = if slots == 0 {
                        d
                    } else {
                        let budget = d.capped(d.left().unwrap_or_default() / slots);
                        slots -= 1;
                        budget
                    };
                    let result = (|| {
                        if previous.is_some() {
                            pacer.start(service, budget)?;
                        }
                        collect(
                            Read {
                                project: &p,
                                provider: service,
                                bundle,
                                window,
                                deadline: budget,
                                cli_session: session,
                            },
                            Collection::App,
                            || {
                                if previous.is_some() {
                                    pacer.start(service, budget)
                                } else {
                                    Ok(())
                                }
                            },
                        )
                    })();
                    sources.push(Source::from_read(service, result, window, session));
                }
            }
        }
        let status = if historical {
            Ok(())
        } else {
            summarize(report, &w)
        };
        let result = if args.advanced.enabled() {
            let mut evidence = intelligence::Evidence::new(
                Provider::select(&p, args.service)
                    .filter(|provider| p.enabled(provider.service()))
                    .filter_map(|provider| {
                        intelligence::Binding::for_project(
                            &p,
                            provider,
                            provider.session(args.cli_session),
                        )
                    })
                    .collect(),
                &args.advanced,
            );
            for source in &report.result.sources {
                evidence.add(source, bundle, &w);
            }
            if let Some(before) = &previous {
                for source in &previous_sources {
                    evidence.add(source, bundle, before);
                }
            }
            let output = intelligence::Run {
                host: &host,
                root: &p.root,
                command: "metrics",
                current: &w,
                previous: previous.as_ref(),
                options: &args.advanced,
                now,
                deadline: d,
            }
            .finish(report, evidence);
            output.and_then(|analysis| {
                report.result.partial |= analysis.partial;
                let outcome = if historical {
                    analysis.historical_outcome()
                } else {
                    status
                };
                report.result.intelligence = Some(analysis);
                outcome
            })
        } else {
            status
        };
        report.result.requested_window = Some(w);
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_utc_days_ignore_current_partial_day() {
        let seven = Window::new(1_709_251_200 + 86_399, 7).unwrap();
        assert_eq!(seven.start, "2024-02-23");
        assert_eq!(seven.end_exclusive, "2024-03-01");
        let month = Window::new(1_709_251_200, 30).unwrap();
        assert_eq!(month.start, "2024-01-31");
        assert_eq!(month.dates.last().unwrap(), "2024-02-29");
    }

    #[test]
    fn exact_scope_and_sentry_explore_table() {
        let evidence = json!({"org":"test","project_id":"12","bound":true,"sdk_verified":false});
        assert!(verified(&evidence, Some("test"), Some("12".into())).is_ok());
        assert!(verified(&evidence, Some("test"), Some("2".into())).is_err());
        let w = Window::new(1_709_251_200, 7).unwrap();
        // Sentry Explore events API, table data[]; sentry 4.7.0 explore --help.
        let rows = errors(&w, "test/reader", "example.reader", |args| {
            assert_eq!(
                args,
                [
                    "explore",
                    "test/reader",
                    "-F",
                    "count()",
                    "--period",
                    "2024-02-23T00:00:00Z..2024-03-01T00:00:00Z",
                    "-q",
                    "release:example.reader@*",
                    "--fresh",
                    "--json"
                ]
            );
            Ok(json!({"data":[{"count()":0}],"context":"SECRET_RESPONSE"}))
        })
        .unwrap();
        assert!(matches!(rows[0].value, Some(Amount::Count(0))));
        assert!(
            !serde_json::to_string(&rows)
                .unwrap()
                .contains("SECRET_RESPONSE")
        );
        let rows = errors(&w, "test/reader", "example.reader", |_| {
            Ok(json!({"data":[]}))
        })
        .unwrap();
        assert!(rows[0].value.is_none());
    }

    #[test]
    fn posthog_queries_are_aggregate_only_and_preserve_partial_results() {
        let w = Window::new(1_709_251_200, 1).unwrap();
        assert!(
            events(
                &w,
                "example.reader",
                &["x' OR true".into()],
                |_| unreachable!()
            )
            .is_err()
        );
        let mut calls = 0;
        let names = ["opened".into(), "paused".into(), "resumed".into()];
        let rows = events(&w,"example.reader",&names,|body| {
            let event = &names[calls];
            calls += 1;
            assert_eq!(body, &json!({"refresh":"force_blocking","query":{"kind":"HogQLQuery","query":format!("SELECT count() AS total FROM events WHERE properties.$app_namespace = 'example.reader' AND event = '{event}' AND toUnixTimestamp(timestamp) >= 1709164800 AND toUnixTimestamp(timestamp) < 1709251200")}}));
            match calls {
                1 => Ok(json!({"results":[[0]]})),
                2 => Ok(json!({"results":[[9]],"is_cached":true})),
                _ => Err(Failed::blocked("access_denied", "Check Query Read.")),
            }
        }).unwrap();
        assert!(matches!(rows[0].value, Some(Amount::Count(0))));
        assert!(rows[1].value.is_none());
        assert_eq!(rows[2].failure.as_ref().unwrap().code, "access_denied");
        let mut report = Report::<Fields>::new("metrics");
        report
            .result
            .sources
            .push(Source::from_read(Provider::Posthog, Ok(rows), &w, false));
        summarize(&mut report, &w).unwrap();
        assert!(report.result.partial);
    }
}
