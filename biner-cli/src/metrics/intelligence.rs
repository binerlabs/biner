//! Normalized aggregate evidence shared by metrics and portfolio. Never persist wire replies.
use super::{Amount, DAY, Provider, Source, Window, bundle, charts, date};
use crate::{
    build::BuildHost,
    config::{self, AutomationProject},
    operation::{Deadline, Failed, Outcome, Report},
    plan,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

mod storage;

const FRESH_SECONDS: u64 = 7 * DAY;
const SCHEMA: u8 = 1;

#[derive(clap::Args, Default)]
pub(super) struct Options {
    /// End the last complete UTC period this many days earlier (e.g. to allow for reporting delay).
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(0..=180))]
    lag_days: u64,
    /// Compare the immediately preceding equal period for the same app and metric scope.
    #[arg(long)]
    compare: bool,
    /// Flag material changes for review, subject to exact coverage and minimum samples.
    #[arg(long)]
    opportunities: bool,
    /// Require at least this many counts or cohort members in each period (default 30).
    #[arg(long, requires = "opportunities", value_parser = clap::value_parser!(u64).range(1..=1_000_000_000))]
    min_sample: Option<u64>,
    /// Minimum relative change, or percentage-point change for conversion (default 20).
    #[arg(long, requires = "opportunities", value_parser = clap::value_parser!(u64).range(1..=10_000))]
    min_change_percent: Option<u64>,
    /// Include native daily aggregate points where the provider returned them.
    #[arg(long)]
    daily: bool,
    /// Retain these aggregates in the private local Biner cache.
    #[arg(long, conflicts_with = "history")]
    snapshot: bool,
    /// Read retained aggregate snapshots only. Never call provider tools.
    #[arg(long)]
    history: bool,
    /// Create a private .json, .csv or .md export in an owned private directory outside the project.
    #[arg(long, value_name = "PATH")]
    export: Option<PathBuf>,
}

impl Options {
    pub(super) fn enabled(&self) -> bool {
        self.compare
            || self.opportunities
            || self.daily
            || self.snapshot
            || self.history
            || self.export.is_some()
    }

    pub(super) fn historical(&self) -> bool {
        self.history
    }

    pub(super) fn list(&self, now: u64, days: u64) -> Outcome<(Window, Option<Window>)> {
        let window = Window::finished(now, days, self.lag_days, self.enabled())?;
        let before = (self.compare || self.opportunities)
            .then(|| Window::finished(now, days, self.lag_days + days, self.enabled()))
            .transpose()?;
        Ok((window, before))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Observed,
    Null,
    Unavailable,
    Provisional,
    Partial,
    Stale,
    // Apple does not identify which absent rows were withheld for privacy.
    MissingOrSuppressed,
}

#[derive(Clone)]
pub(super) struct Day {
    date: String,
    state: State,
    value: Option<Amount>,
    processing: Option<String>,
}

impl Day {
    pub(super) fn new(
        date: &str,
        state: State,
        value: Option<Amount>,
        processing: Option<&str>,
    ) -> Self {
        Self {
            date: date.into(),
            state,
            value,
            processing: processing.map(str::to_owned),
        }
    }
}

pub(super) fn day_label(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 10
        || !bytes.iter().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let Ok((year, month, day)) = s[..4]
        .parse::<u32>()
        .and_then(|y| Ok((y, s[5..7].parse::<u32>()?, s[8..10].parse::<u32>()?)))
    else {
        return false;
    };
    let max = match month {
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => return false,
    };
    year >= 1970 && (1..=max).contains(&day)
}

#[derive(Deserialize, Serialize, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Series {
    bundle_id: String,
    service: Provider,
    origin: String,
    namespace: String,
    metric: String,
    definition: String,
    event: Option<String>,
    unit: String,
    currency: Option<String>,
    timezone: String,
    kind: Kind,
    historical_source: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Flow,
    PointInTime,
    Cohort,
    Source,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Period {
    start: String,
    end_exclusive: String,
}

impl From<&Window> for Period {
    fn from(w: &Window) -> Self {
        Self {
            start: w.start.clone(),
            end_exclusive: w.end_exclusive.clone(),
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct Key {
    series: Series,
    period: Period,
    daily: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Row {
    key: Key,
    state: State,
    value: Option<Amount>,
    available_dates: Vec<String>,
    processing_dates: Vec<String>,
    observed_at_unix: u64,
    computed_at_unix_ms: Option<u64>,
    freshness: String,
    freshness_known: bool,
    failure_code: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Release {
    bundle_id: String,
    namespace: String,
    state: super::portfolio::DeliveryState,
    version: String,
    build_number: String,
    observed_at_unix: u64,
    #[serde(default)]
    stale: bool,
}

pub(super) struct Binding {
    service: Provider,
    bundle: String,
    namespace: String,
    vendor_namespace: Option<String>,
    origin: &'static str,
    events: Vec<String>,
}

impl Binding {
    pub(super) fn for_project(
        p: &AutomationProject,
        provider: Provider,
        session: bool,
    ) -> Option<Self> {
        let bundle = bundle(&p.app).ok()?;
        let origin = if session {
            "cli_session"
        } else {
            "scoped_credential"
        };
        let id = match provider {
            Provider::Asc => plan::digest(&(p.team()?, p.asc_id()?)),
            Provider::Revenuecat => plan::digest(&(
                &p.app.revenuecat_project_id.as_ref()?,
                &p.app.revenuecat_apple_app_id.as_ref()?,
            )),
            Provider::Sentry => plan::digest(&(
                &p.studio.sentry_org.as_ref()?,
                config::scalar_text(p.app.sentry_project_id.as_ref())?,
                &p.app.sentry_project_slug.as_ref()?,
            )),
            Provider::Posthog => plan::digest(&(
                p.app
                    .posthog_host_override
                    .as_ref()
                    .or(p.studio.posthog_host.as_ref()),
                p.app.posthog_org_id.as_ref()?,
                config::scalar_text(p.app.posthog_project_id.as_ref())?,
            )),
        }
        .ok()?;
        let vendor_namespace = (provider == Provider::Asc)
            .then(|| {
                let vendor = std::env::var("ASC_VENDOR_NUMBER").ok()?;
                (!vendor.is_empty() && vendor.bytes().all(|b| b.is_ascii_digit())).then_some(())?;
                plan::digest(&(&id, vendor, &p.app.sku)).ok()
            })
            .flatten();
        let events = if provider == Provider::Posthog
            && super::event_names(&p.spec.metrics.posthog_events).is_ok()
        {
            p.spec.metrics.posthog_events.clone()
        } else {
            vec![]
        };
        Some(Self {
            service: provider,
            bundle: bundle.into(),
            namespace: id,
            vendor_namespace,
            origin,
            events,
        })
    }

    fn namespace(&self, metric: &str) -> Option<&str> {
        if metric == "app_units" {
            self.vendor_namespace.as_deref()
        } else {
            Some(&self.namespace)
        }
    }

    fn permits(&self, series: &Series) -> bool {
        self.service == series.service
            && self.bundle == series.bundle_id
            && self.origin == series.origin
            && self.namespace(&series.metric) == Some(&series.namespace)
            && (series.service != Provider::Posthog
                || series.kind == Kind::Source
                || series
                    .event
                    .as_ref()
                    .is_some_and(|event| self.events.contains(event)))
    }
}

pub(super) fn release(
    binding: &Binding,
    value: &super::portfolio::ReleaseObservation,
    version: &str,
    build_number: &str,
) -> Release {
    Release {
        bundle_id: binding.bundle.clone(),
        namespace: binding.namespace.clone(),
        state: value.delivery_state,
        version: version.into(),
        build_number: build_number.into(),
        observed_at_unix: value.observed_at_unix,
        stale: false,
    }
}

pub(super) struct Evidence {
    bindings: Vec<Binding>,
    rows: Vec<Row>,
    releases: Vec<Release>,
    collect_days: bool,
}

impl Evidence {
    pub(super) fn new(bindings: Vec<Binding>, options: &Options) -> Self {
        Self {
            bindings,
            rows: vec![],
            releases: vec![],
            collect_days: options.daily || options.snapshot,
        }
    }

    pub(super) fn add_release(&mut self, release: Release) {
        self.releases.push(release);
    }

    pub(super) fn add(&mut self, source: &Source, bundle: &str, w: &Window) {
        let Some(binding) = self.bindings.iter().find(|b| {
            b.bundle == bundle && b.service == source.service && b.origin == source.origin
        }) else {
            return;
        };
        let period = Period::from(w);
        for m in source.metrics.iter().flatten() {
            let Some(namespace) = binding.namespace(m.metric) else {
                continue;
            };
            let kind = match (m.metric, m.unit) {
                ("trials" | "actives", _) => Kind::PointInTime,
                ("trial_conversion_rate" | "conversion_to_paying" | "expired_trials", _) => {
                    Kind::Cohort
                }
                _ => Kind::Flow,
            };
            let series = Series {
                bundle_id: bundle.into(),
                service: source.service,
                origin: source.origin.into(),
                namespace: namespace.into(),
                metric: m.metric.into(),
                definition: m.definition.into(),
                event: m.event.clone(),
                unit: m.unit.into(),
                currency: m.currency.clone(),
                timezone: m.timezone.into(),
                kind,
                historical_source: m.snapshot_series,
            };
            let freshness_known = match source.service {
                Provider::Revenuecat => m.computed_at_unix_ms.is_some(),
                Provider::Posthog => source.origin != "cli_session",
                _ => true,
            };
            let failure_code = m.failure.as_ref().map(|e| e.code.to_owned());
            let mut state = match &m.value {
                Some(_) if m.available_dates != w.dates => State::Partial,
                Some(_) if m.daily.iter().any(|d| d.state == State::Provisional) => {
                    State::Provisional
                }
                Some(_) => State::Observed,
                None if failure_code.as_deref() == Some("empty_cohort") => State::Null,
                None if m.daily.iter().any(|d| d.state == State::Provisional) => State::Provisional,
                None if !m.daily.is_empty()
                    && m.daily
                        .iter()
                        .all(|d| d.state == State::MissingOrSuppressed) =>
                {
                    State::MissingOrSuppressed
                }
                None => State::Unavailable,
            };
            if state == State::Observed
                && m.computed_at_unix.is_some_and(|computed| {
                    source.observed_at_unix.saturating_sub(computed) > FRESH_SECONDS
                })
            {
                state = State::Stale;
            }
            let row = |key, state, value, available_dates, processing_dates, failure_code| Row {
                key,
                state,
                value,
                available_dates,
                processing_dates,
                observed_at_unix: source.observed_at_unix,
                computed_at_unix_ms: m.computed_at_unix_ms,
                freshness: m.freshness.into(),
                freshness_known,
                failure_code,
            };
            self.rows.push(row(
                Key {
                    series: series.clone(),
                    period: period.clone(),
                    daily: false,
                },
                state,
                m.value.clone(),
                m.available_dates.clone(),
                m.processing_dates.clone(),
                failure_code,
            ));
            // Index by calendar label, not elapsed seconds: Sales and Trends points use Pacific dates.
            for day in m.daily.iter().filter(|_| self.collect_days) {
                let Ok(i) = w.dates.binary_search(&day.date) else {
                    continue;
                };
                let next = w.dates.get(i + 1).unwrap_or(&w.end_exclusive);
                let key = Key {
                    series: series.clone(),
                    period: Period {
                        start: day.date.clone(),
                        end_exclusive: next.clone(),
                    },
                    daily: true,
                };
                let state = if state == State::Stale && day.state == State::Observed {
                    State::Stale
                } else {
                    day.state
                };
                self.rows.push(row(
                    key,
                    state,
                    day.value.clone(),
                    day.value
                        .as_ref()
                        .map(|_| day.date.clone())
                        .into_iter()
                        .collect(),
                    day.processing.iter().cloned().collect(),
                    None,
                ));
            }
        }
        if let Some(failure) = &source.failure {
            self.rows.push(Row {
                key: Key {
                    series: Series {
                        bundle_id: bundle.into(),
                        service: source.service,
                        origin: source.origin.into(),
                        namespace: binding.namespace.clone(),
                        metric: "source".into(),
                        definition: "Provider aggregate read".into(),
                        event: None,
                        unit: "none".into(),
                        currency: None,
                        timezone: w.timezone.into(),
                        kind: Kind::Source,
                        historical_source: false,
                    },
                    period,
                    daily: false,
                },
                state: State::Unavailable,
                value: None,
                available_dates: vec![],
                processing_dates: vec![],
                observed_at_unix: source.observed_at_unix,
                computed_at_unix_ms: None,
                freshness: "Unavailable".into(),
                freshness_known: false,
                failure_code: Some(failure.code.into()),
            });
        }
    }
}

#[derive(Serialize)]
struct Comparison {
    current_index: Option<usize>,
    previous_index: Option<usize>,
    reason: Option<&'static str>,
    exact_delta: Option<Amount>,
    relative_change_percent: Option<f64>,
    percentage_point_change: Option<f64>,
    opportunity: Option<Opportunity>,
    opportunity_guard: Option<&'static str>,
}

#[derive(Serialize)]
struct Opportunity {
    direction: &'static str,
    review: &'static str,
}

impl Comparison {
    fn new(current_index: Option<usize>, previous_index: Option<usize>) -> Self {
        Self {
            current_index,
            previous_index,
            reason: None,
            exact_delta: None,
            relative_change_percent: None,
            percentage_point_change: None,
            opportunity: None,
            opportunity_guard: None,
        }
    }

    fn calculate(
        &mut self,
        a: &Row,
        b: &Row,
        current: &Window,
        previous: &Window,
        options: &Options,
    ) {
        if a.available_dates != current.dates || b.available_dates != previous.dates {
            self.reason = Some("incomplete_date_coverage");
            return;
        }
        if a.state != State::Observed || b.state != State::Observed {
            self.reason = Some("provisional_stale_or_unavailable");
            return;
        }
        if !a.freshness_known
            || !b.freshness_known
            || a.key.series.historical_source != b.key.series.historical_source
            || a.freshness != b.freshness
        {
            self.reason = Some("incompatible_or_unknown_freshness");
            return;
        }
        let (change, sample) = match (&a.value, &b.value) {
            (Some(Amount::Count(an)), Some(Amount::Count(bn))) => {
                let delta = i128::from(*an) - i128::from(*bn);
                self.exact_delta = Some(
                    i64::try_from(delta)
                        .map_or_else(|_| Amount::Decimal(delta.to_string()), Amount::Count),
                );
                self.relative_change_percent = (*bn > 0).then(|| delta as f64 * 100.0 / *bn as f64);
                (
                    self.relative_change_percent,
                    u64::try_from((*an).min(*bn)).ok(),
                )
            }
            (Some(Amount::Decimal(an)), Some(Amount::Decimal(bn))) => {
                let delta = charts::parse_fixed(an, None)
                    .ok()
                    .zip(charts::parse_fixed(bn, None).ok())
                    .and_then(|(a, b)| a.checked_sub(b).map(|delta| (delta, b)));
                let Some((delta, baseline)) = delta else {
                    self.reason = Some("incompatible_or_out_of_range_amounts");
                    return;
                };
                self.exact_delta = Some(Amount::Decimal(charts::decimal(delta)));
                self.relative_change_percent =
                    (baseline > 0).then(|| delta as f64 * 100.0 / baseline as f64);
                (self.relative_change_percent, None)
            }
            (
                Some(Amount::Conversion {
                    numerator: an,
                    denominator: ad,
                    ..
                }),
                Some(Amount::Conversion {
                    numerator: bn,
                    denominator: bd,
                    ..
                }),
            ) if *ad != 0 && *bd != 0 && an <= ad && bn <= bd => {
                let delta = (*an as f64 / *ad as f64 - *bn as f64 / *bd as f64) * 100.0;
                self.percentage_point_change = Some(delta);
                (Some(delta), Some((*ad).min(*bd)))
            }
            _ => {
                self.reason = Some("incompatible_or_out_of_range_amounts");
                return;
            }
        };
        if options.opportunities {
            self.opportunity_guard = if a.key.series.historical_source {
                Some("historical_provider_snapshot")
            } else if sample.is_none() {
                Some("sample_size_unavailable")
            } else if sample.is_some_and(|n| n < options.min_sample.unwrap_or(30)) {
                Some("insufficient_sample")
            } else if change.is_none() {
                Some("undefined_relative_change")
            } else if change
                .is_some_and(|n| n.abs() < options.min_change_percent.unwrap_or(20) as f64)
            {
                Some("threshold_not_met")
            } else {
                self.opportunity = Some(Opportunity {
                    direction: if change.is_some_and(|n| n > 0.0) {
                        "increase"
                    } else {
                        "decrease"
                    },
                    review: match a.key.series.metric.as_str() {
                        "first_time_downloads" => {
                            "Check acquisition and release timing; aggregate downloads do not identify a keyword or cause."
                        }
                        "errors" => {
                            "Review the corresponding Sentry error and release mix; errors are not crashes or impacted users."
                        }
                        "trials_new" | "trial_conversion_rate" | "conversion_to_paying" => {
                            "Check trial and purchase cohort maturity and acquisition mix before changing pricing or onboarding."
                        }
                        _ => {
                            "Inspect release timing, collection changes and comparable attribution before taking action."
                        }
                    },
                });
                None
            };
        }
    }
}

#[derive(Serialize)]
pub(super) struct Analysis {
    schema_version: u8,
    mode: &'static str,
    current_period: Period,
    previous_period: Option<Period>,
    stale_after_days: u64,
    minimum_sample: Option<u64>,
    minimum_change_percent: Option<u64>,
    pub(super) partial: bool,
    observations: Vec<Row>,
    release_observations: Vec<Release>,
    comparisons: Vec<Comparison>,
    daily_unsupported_sources: Vec<Provider>,
}

impl Analysis {
    fn make(
        mut evidence: Evidence,
        w: &Window,
        before: Option<&Window>,
        options: &Options,
        now: u64,
    ) -> Self {
        let period = Period::from(w);
        let previous = before.map(Period::from);
        evidence.rows.retain_mut(|row| {
            if row.key.daily {
                let within = |p: &Period| {
                    row.key.period.start >= p.start
                        && row.key.period.end_exclusive <= p.end_exclusive
                };
                if !options.daily || !(within(&period) || previous.as_ref().is_some_and(within)) {
                    return false;
                }
            } else if row.key.period != period && previous.as_ref() != Some(&row.key.period) {
                return false;
            }
            if options.history
                && row.value.is_some()
                && now.saturating_sub(row.observed_at_unix) > FRESH_SECONDS
            {
                row.state = State::Stale;
            }
            true
        });
        for release in &mut evidence.releases {
            release.stale =
                options.history && now.saturating_sub(release.observed_at_unix) > FRESH_SECONDS;
        }
        evidence.rows.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        let mut comparisons = vec![];
        if let Some((previous, before)) = previous.as_ref().zip(before) {
            let mut paired: BTreeMap<&Series, (Option<usize>, Option<usize>)> = BTreeMap::new();
            for (index, row) in evidence.rows.iter().enumerate() {
                if row.key.daily || row.key.series.kind == Kind::Source {
                    continue;
                }
                let pair = paired.entry(&row.key.series).or_default();
                if row.key.period == period {
                    pair.0 = Some(index);
                }
                if &row.key.period == previous {
                    pair.1 = Some(index);
                }
            }
            for (current, prior) in paired.into_values() {
                let mut result = Comparison::new(current, prior);
                if let Some((i, j)) = current.zip(prior) {
                    result.calculate(&evidence.rows[i], &evidence.rows[j], w, before, options);
                } else {
                    result.reason = Some("no_matching_period_definition_or_scope");
                }
                comparisons.push(result);
            }
        }
        let partial = evidence.bindings.is_empty()
            || evidence.bindings.iter().any(|binding| {
                !evidence.rows.iter().any(|r| {
                    !r.key.daily
                        && r.key.period == period
                        && r.value.is_some()
                        && binding.permits(&r.key.series)
                })
            })
            || evidence
                .rows
                .iter()
                .any(|r| !r.key.daily && r.state != State::Observed)
            || comparisons.iter().any(|c| c.reason.is_some())
            || evidence.releases.iter().any(|r| r.stale);
        let daily_unsupported_sources = [Provider::Sentry, Provider::Posthog]
            .into_iter()
            .filter(|provider| {
                options.daily && evidence.bindings.iter().any(|b| b.service == *provider)
            })
            .collect();
        Self {
            schema_version: SCHEMA,
            mode: if options.history { "history" } else { "live" },
            current_period: period,
            previous_period: previous,
            stale_after_days: FRESH_SECONDS / DAY,
            minimum_sample: options
                .opportunities
                .then(|| options.min_sample.unwrap_or(30)),
            minimum_change_percent: options
                .opportunities
                .then(|| options.min_change_percent.unwrap_or(20)),
            partial,
            observations: evidence.rows,
            release_observations: evidence.releases,
            comparisons,
            daily_unsupported_sources,
        }
    }

    fn available(&self) -> bool {
        self.observations.iter().any(|row| row.value.is_some())
            || self
                .release_observations
                .iter()
                .any(|r| r.state != super::portfolio::DeliveryState::Unknown)
    }

    fn text(&self, daily: bool) -> Vec<String> {
        let mut lines = vec![];
        if self.mode == "history" {
            lines.push("Local aggregate history only; no provider reads. Older observations are not current verification.".into());
        }
        for provider in &self.daily_unsupported_sources {
            lines.push(format!(
                "{}: scoped range aggregates only; daily values are not inferred.",
                provider.service().slug()
            ));
        }
        if daily || self.mode == "history" {
            lines.extend(
                self.observations
                    .iter()
                    .filter(|r| daily || !r.key.daily)
                    .map(|r| {
                        format!(
                            "{} {} {} {}..{} {}: {} ({:?}; {} covered; observed {})",
                            r.key.series.bundle_id,
                            r.key.series.service.service().slug(),
                            r.key.series.metric,
                            r.key.period.start,
                            r.key.period.end_exclusive,
                            r.key.series.timezone,
                            amount(r.value.as_ref()),
                            r.state,
                            r.available_dates.len(),
                            r.observed_at_unix,
                        )
                    }),
            );
        }
        for release in &self.release_observations {
            if self.mode == "history" {
                lines.push(format!(
                    "{} release {} ({}): {} (observed {})",
                    release.bundle_id,
                    release.version,
                    release.build_number,
                    release.state.label(),
                    release.observed_at_unix
                ));
            }
        }
        if let Some(period) = &self.previous_period {
            lines.push(format!(
                "Previous period: {} to {} (exclusive).",
                period.start, period.end_exclusive
            ));
        }
        for c in &self.comparisons {
            let Some(index) = c.current_index.or(c.previous_index) else {
                continue;
            };
            let s = &self.observations[index].key.series;
            let delta = c.reason.map(str::to_owned).unwrap_or_else(|| {
                c.percentage_point_change
                    .map(|n| format!("{n:+.2} pp"))
                    .unwrap_or_else(|| {
                        format!(
                            "delta {} {}",
                            amount(c.exact_delta.as_ref()),
                            s.currency.as_deref().unwrap_or(&s.unit)
                        )
                    })
            });
            let review = c
                .opportunity
                .as_ref()
                .map_or_else(|| c.opportunity_guard.unwrap_or(""), |o| o.review);
            lines.push(format!(
                "{} {} {} ({}): {delta} {review}",
                s.bundle_id,
                s.service.service().slug(),
                s.metric,
                s.event.as_deref().unwrap_or(&s.timezone)
            ));
        }
        if self.partial {
            lines.push("Incomplete or incompatible evidence is not zero. Inspect coverage, freshness and comparison guards.".into());
        }
        lines
    }
}

fn amount(value: Option<&Amount>) -> String {
    match value {
        Some(Amount::Count(value)) => value.to_string(),
        Some(Amount::Decimal(value)) => value.clone(),
        Some(Amount::Conversion {
            numerator,
            denominator,
            ..
        }) => format!("{numerator}/{denominator}"),
        None => String::new(),
    }
}

pub(super) struct Run<'a> {
    pub host: &'a BuildHost,
    pub root: &'a Path,
    pub command: &'static str,
    pub current: &'a Window,
    pub previous: Option<&'a Window>,
    pub options: &'a Options,
    pub now: u64,
    pub deadline: Deadline,
}

impl Run<'_> {
    pub(super) fn finish<T: Default + Serialize>(
        self,
        report: &mut Report<T>,
        mut evidence: Evidence,
    ) -> Outcome<Analysis> {
        let _phase = crate::profile::phase("metrics.intelligence");
        if self.options.history {
            storage::load(&self, &mut evidence)?;
        } else if self.options.snapshot {
            storage::save(&self, &evidence)?;
        }
        let output = Analysis::make(
            evidence,
            self.current,
            self.previous,
            self.options,
            self.now,
        );
        report.text.extend(output.text(self.options.daily));
        if self.options.history {
            report.stage = "history";
        }
        if let Some(path) = &self.options.export {
            let path = storage::export(&self, path, &output)?;
            report.artifact("aggregate_export", &path);
        }
        Ok(output)
    }
}

impl Analysis {
    pub(super) fn historical_outcome(&self) -> Outcome {
        if self.available() {
            Ok(())
        } else {
            Err(Failed::blocked(
                "metrics_history_unavailable",
                "No usable retained aggregates match the exact scope and requested dates. Capture them with --snapshot and the same provider mode.",
            ))
        }
    }
}

#[cfg(test)]
mod tests;
