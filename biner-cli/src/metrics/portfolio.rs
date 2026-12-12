//! Studio-scoped provider observations. No local receipt is current provider evidence.
use super::{
    Amount, Collection, Metric, Provider, Read, Source, Window, bundle, charts, collect,
    event_names, intelligence,
};
use crate::{
    build::BuildHost,
    config::{self, AutomationProject, Service},
    operation::{self, Deadline, Failed, Outcome, Report},
    plan, status,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) use super::Args;

const MAX_ENTRIES: usize = 10_000;
const MAX_CANDIDATES: usize = 100;

#[derive(Default, Serialize)]
struct Fields {
    requested_window: Option<Window>,
    apps: Vec<App>,
    totals: Vec<Total>,
    coverage: Vec<Coverage>,
    partial: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    intelligence: Option<intelligence::Analysis>,
}

#[derive(Default, Serialize)]
struct App {
    slug: Option<String>,
    bundle_id: Option<String>,
    release_state: Option<ReleaseObservation>,
    sources: Vec<Source>,
    errors: Vec<Failed>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum DeliveryState {
    PubliclyAvailable,
    InReview,
    Approved,
    Submitted,
    Distributing,
    Rejected,
    Attached,
    Processing,
    Uploaded,
    Unknown,
}

impl DeliveryState {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::PubliclyAvailable => "publicly available",
            Self::InReview => "in review",
            Self::Approved => "approved",
            Self::Submitted => "submitted",
            Self::Distributing => "distributing",
            Self::Rejected => "rejected",
            Self::Attached => "attached",
            Self::Processing => "processing",
            Self::Uploaded => "uploaded",
            Self::Unknown => "unavailable",
        }
    }
}

#[derive(Serialize)]
pub(super) struct ReleaseObservation {
    pub(super) delivery_state: DeliveryState,
    pub(super) observed_at_unix: u64,
    blockers: Vec<String>,
}

struct Candidate {
    declared: Option<DeclaredIdentity>,
    project: Option<AutomationProject>,
    app: App,
    previous_sources: Vec<Source>,
}

struct DeclaredIdentity {
    root: PathBuf,
    asc: Option<String>,
    revenuecat: Option<(String, String)>,
}

impl Candidate {
    fn unavailable(error: Failed) -> Self {
        Self {
            declared: None,
            project: None,
            previous_sources: vec![],
            app: App {
                errors: vec![error],
                ..App::default()
            },
        }
    }

    fn declared(root: PathBuf, manifest: config::App) -> Self {
        let mut app = App {
            slug: manifest.slug,
            bundle_id: manifest.bundle_id,
            ..App::default()
        };
        if app.slug.is_none() || app.bundle_id.is_none() {
            app.errors.push(Failed::blocked(
                "app_identity_missing",
                "Declare app.slug and app.bundle_id in each app's versioned manifest.",
            ));
        }
        Self {
            declared: Some(DeclaredIdentity {
                root,
                asc: config::scalar_text(manifest.asc_app_id.as_ref()),
                revenuecat: manifest
                    .revenuecat_project_id
                    .zip(manifest.revenuecat_apple_app_id),
            }),
            project: None,
            previous_sources: vec![],
            app,
        }
    }

    fn matches(&self, project: &AutomationProject) -> bool {
        self.declared.as_ref().is_some_and(|declared| {
            declared.root == project.root
                && self.app.slug == project.app.slug
                && self.app.bundle_id.as_deref() == bundle(&project.app).ok()
                && declared.asc == project.asc_id()
                && declared
                    .revenuecat
                    .as_ref()
                    .map(|(p, a)| (p.as_str(), a.as_str()))
                    == project
                        .app
                        .revenuecat_project_id
                        .as_deref()
                        .zip(project.app.revenuecat_apple_app_id.as_deref())
        })
    }
}

fn scan_failed() -> Failed {
    Failed::new(
        "portfolio_scan_failed",
        "Use a readable, owned studio with at most 10,000 entries and 100 possible app directories.",
    )
}

fn unsafe_candidate() -> Failed {
    Failed::new(
        "unsafe_app",
        "Use an owned direct app directory and regular, singly linked biner.toml. App paths must not be links or writable by others.",
    )
}

fn invalid_candidate() -> Failed {
    Failed::new(
        "invalid_app",
        "Reconcile the versioned app manifest, automation declarations and nearest studio policy.",
    )
}

fn candidates(root: &Path, host: &BuildHost, d: Deadline) -> Outcome<Vec<Candidate>> {
    let meta = root.symlink_metadata().map_err(|_| scan_failed())?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err(scan_failed());
    }
    let mut paths = Vec::new();
    for (index, entry) in fs::read_dir(root).map_err(|_| scan_failed())?.enumerate() {
        d.left()?;
        if index == MAX_ENTRIES {
            return Err(scan_failed());
        }
        let entry = entry.map_err(|_| scan_failed())?;
        let kind = entry.file_type().map_err(|_| scan_failed())?;
        if !kind.is_symlink() && !kind.is_dir() {
            continue;
        }
        let child = entry.path();
        let manifest = child.join("biner.toml");
        let eligibility = if kind.is_symlink() {
            // We cannot distinguish a file link from an app alias without following it.
            Err(unsafe_candidate())
        } else {
            match operation::owned_path(root, &child, true) {
                Ok(m) if m.dev() == meta.dev() => {
                    match operation::owned_path(root, &manifest, false) {
                        Ok(m) if m.dev() == meta.dev() => Ok(()),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        _ => Err(unsafe_candidate()),
                    }
                }
                _ => Err(unsafe_candidate()),
            }
        };
        if paths.len() == MAX_CANDIDATES {
            return Err(scan_failed());
        }
        paths.push((child, eligibility));
    }
    paths.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut found = Vec::new();
    for (child, eligible) in paths {
        d.left()?;
        if let Err(e) = eligible {
            found.push(Candidate::unavailable(e));
            continue;
        }
        let manifest = child.join("biner.toml");
        if operation::owned_path(root, &manifest, false).is_err() {
            found.push(Candidate::unavailable(unsafe_candidate()));
            continue;
        }
        let app = match config::app_manifest_role(&child) {
            Some(None) => continue,
            None => {
                found.push(Candidate::unavailable(invalid_candidate()));
                continue;
            }
            Some(Some(app)) => app,
        };
        if config::studio_for(&child, &host.home).as_deref() != Some(root) {
            found.push(Candidate::unavailable(invalid_candidate()));
            continue;
        }
        let project = config::automation(Some(&child), host);
        let mut candidate = Candidate::declared(child, app);
        match project {
            Ok(project)
                if candidate.matches(&project)
                    && operation::owned_path(root, &manifest, false).is_ok() =>
            {
                candidate.project = Some(project);
            }
            _ => candidate.app.errors.push(invalid_candidate()),
        }
        found.push(candidate);
    }
    Ok(found)
}

fn asc_numeric(value: &str) -> Option<&str> {
    let trimmed = value.trim_start_matches('0');
    (!trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit())).then_some(trimmed)
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum IdentityKey<'a> {
    Root(&'a Path),
    Bundle(String),
    Asc(&'a str),
    Revenuecat(&'a str, &'a str),
}

fn reject_duplicates(candidates: &mut [Candidate]) {
    let mut seen = BTreeMap::new();
    let mut duplicates = BTreeSet::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let Some(declared) = &candidate.declared else {
            continue;
        };
        for key in [
            Some(IdentityKey::Root(&declared.root)),
            candidate
                .app
                .bundle_id
                .as_ref()
                .map(|id| IdentityKey::Bundle(id.to_ascii_lowercase())),
            declared
                .asc
                .as_deref()
                .and_then(asc_numeric)
                .map(IdentityKey::Asc),
            declared
                .revenuecat
                .as_ref()
                .map(|(project, app)| IdentityKey::Revenuecat(project, app)),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(other) = seen.insert(key, index) {
                duplicates.insert(other);
                duplicates.insert(index);
            }
        }
    }
    for index in duplicates {
        candidates[index].app.errors.push(Failed::new(
            "duplicate_app",
            "Use distinct app roots, bundle identifiers, ASC app IDs and RevenueCat project/app bindings.",
        ));
    }
}

fn preflight(p: &AutomationProject, provider: Provider) -> Outcome {
    let fields = match provider {
        Provider::Asc
            if p.team().is_none() || p.asc_id().as_deref().and_then(asc_numeric).is_none() =>
        {
            "Declare the exact numeric ASC app ID and Apple team."
        }
        Provider::Revenuecat
            if p.app.revenuecat_project_id.is_none() || p.app.revenuecat_apple_app_id.is_none() =>
        {
            "Declare the RevenueCat project and Apple app bindings."
        }
        Provider::Sentry
            if p.studio.sentry_org.is_none()
                || p.app.sentry_project_id.is_none()
                || p.app.sentry_project_slug.is_none() =>
        {
            "Declare the Sentry organization, numeric project ID and project slug."
        }
        Provider::Posthog
            if p.app.posthog_org_id.is_none() || p.app.posthog_project_id.is_none() =>
        {
            "Declare the exact PostHog organization and project bindings."
        }
        Provider::Posthog => return event_names(&p.spec.metrics.posthog_events),
        _ => return Ok(()),
    };
    Err(Failed::blocked("portfolio_binding_missing", fields))
}

pub(super) trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&mut self, duration: Duration);
}

pub(super) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

pub(super) struct Pacer<C> {
    clock: C,
    previous: [Option<Instant>; Provider::ALL.len()],
}

impl<C: Clock> Pacer<C> {
    pub(super) fn new(clock: C) -> Self {
        Self {
            clock,
            previous: [None; Provider::ALL.len()],
        }
    }

    pub(super) fn start(&mut self, provider: Provider, deadline: Deadline) -> Outcome {
        let previous = &mut self.previous[provider as usize];
        let interval = Duration::from_millis(match provider {
            Provider::Asc | Provider::Revenuecat => 1_000,
            Provider::Sentry | Provider::Posthog => 500,
        });
        let mut now = self.clock.now();
        if let Some(earliest) = previous.map(|start| start + interval)
            && let Some(wait) = earliest.checked_duration_since(now)
            && !wait.is_zero()
            && earliest < deadline.0
        {
            self.clock.sleep(wait);
            now = self.clock.now();
        }
        if now >= deadline.0 || previous.is_some_and(|start| now < start + interval) {
            return Err(Failed::new(
                "timeout",
                "The operation deadline did not allow another paced provider read.",
            ));
        }
        *previous = Some(now);
        Ok(())
    }
}

trait Reader {
    fn metrics(
        &mut self,
        request: Read<'_>,
        pace_event: &mut dyn FnMut() -> Outcome,
    ) -> Outcome<Vec<Metric>>;
    fn release(
        &mut self,
        project: &AutomationProject,
        deadline: Deadline,
    ) -> Outcome<ReleaseObservation>;
}

struct Live<'a>(&'a BuildHost);

impl Reader for Live<'_> {
    fn metrics(
        &mut self,
        request: Read<'_>,
        pace_event: &mut dyn FnMut() -> Outcome,
    ) -> Outcome<Vec<Metric>> {
        let collection = if request.window.details {
            Collection::PortfolioAnalysis
        } else {
            Collection::Portfolio
        };
        collect(request, collection, pace_event)
    }

    fn release(
        &mut self,
        project: &AutomationProject,
        deadline: Deadline,
    ) -> Outcome<ReleaseObservation> {
        let observation = status::observe(self.0, project, Service::Asc, deadline, false)?;
        let delivery_state = DeliveryState::deserialize(&observation.evidence["delivery_state"])
            .map_err(|_| {
                Failed::new(
                    "release_state_invalid",
                    "ASC status did not provide a recognized release observation.",
                )
            })?;
        Ok(ReleaseObservation {
            delivery_state,
            observed_at_unix: operation::now(),
            blockers: observation.blockers,
        })
    }
}

fn observe(
    candidates: &mut [Candidate],
    window: &Window,
    args: &Args,
    deadline: Deadline,
    reader: &mut impl Reader,
    clock: impl Clock,
    previous: Option<&Window>,
) {
    let mut pacer = Pacer::new(clock);
    let mut slots = 0;
    if previous.is_some() {
        slots = candidates
            .iter()
            .filter(|c| c.app.errors.is_empty())
            .filter_map(|c| c.project.as_ref())
            .flat_map(|p| applicable(p, args.service))
            .map(|p| if p == Provider::Asc { 3 } else { 2 })
            .sum::<u32>();
    }
    let mut next_budget = || {
        if slots == 0 {
            return deadline;
        }
        let budget = deadline.capped(deadline.left().unwrap_or_default() / slots);
        slots -= 1;
        budget
    };
    for candidate in candidates {
        if !candidate.app.errors.is_empty() {
            continue;
        }
        let (Some(p), Some(bundle)) = (&candidate.project, candidate.app.bundle_id.as_deref())
        else {
            continue;
        };
        for provider in applicable(p, args.service) {
            let cli_session = provider.session(args.cli_session);
            let binding = preflight(p, provider);
            for (window, sources) in std::iter::once((window, &mut candidate.app.sources))
                .chain(previous.zip(Some(&mut candidate.previous_sources)))
            {
                let deadline = next_budget();
                let read = binding.clone().and_then(|()| {
                    pacer.start(provider, deadline)?;
                    reader.metrics(
                        Read {
                            project: p,
                            provider,
                            bundle,
                            window,
                            deadline,
                            cli_session,
                        },
                        &mut || pacer.start(provider, deadline),
                    )
                });
                sources.push(Source::from_read(provider, read, window, cli_session));
            }
            if provider == Provider::Asc {
                let deadline = next_budget();
                let release = binding.and_then(|()| {
                    let _phase = crate::profile::phase("portfolio.release");
                    p.identity()?;
                    pacer.start(provider, deadline)?;
                    reader.release(p, deadline)
                });
                match release {
                    Ok(release) => candidate.app.release_state = Some(release),
                    Err(e) => candidate.app.errors.push(e),
                }
            }
        }
    }
}

fn applicable(
    p: &AutomationProject,
    requested: Option<Provider>,
) -> impl Iterator<Item = Provider> {
    Provider::select(p, requested).filter(|&provider| p.enabled(provider.service()))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Family<'a> {
    service: Provider,
    metric: &'static str,
    event: Option<&'a str>,
}

fn families<'a>(
    project: &'a AutomationProject,
    service: Provider,
    mut add: impl FnMut(Family<'a>),
) {
    let names = match service {
        Provider::Asc => &["first_time_downloads"][..],
        Provider::Revenuecat => charts::PORTFOLIO_CHARTS,
        Provider::Sentry => &["errors"],
        Provider::Posthog => {
            let events = &project.spec.metrics.posthog_events;
            if event_names(events).is_ok() {
                for name in events {
                    add(Family {
                        service,
                        metric: "event_count",
                        event: Some(name),
                    });
                }
                return;
            }
            &["event_count"]
        }
    };
    for &metric in names {
        add(Family {
            service,
            metric,
            event: None,
        });
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Group<'a> {
    family: Family<'a>,
    definition: &'static str,
    unit: &'static str,
    currency: Option<&'a str>,
    timezone: &'static str,
    available_dates: &'a [String],
    processing_dates: &'a [String],
    freshness: &'static str,
    computed_at_unix: Option<u64>,
    computed_at_unix_ms: Option<u64>,
    provider_scope: Option<String>,
    origin: &'static str,
    provisional_dates: &'a [String],
    // These replies don't establish a shared data vintage across apps.
    unverified_vintage_app: Option<usize>,
}

#[derive(Serialize)]
struct Total {
    service: Provider,
    metric: &'static str,
    event: Option<String>,
    definition: &'static str,
    unit: &'static str,
    currency: Option<String>,
    timezone: &'static str,
    available_dates: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    processing_dates: Vec<String>,
    freshness: &'static str,
    computed_at_unix: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    computed_at_unix_ms: Option<u64>,
    origin: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    provisional_dates: Vec<String>,
    kind: &'static str,
    snapshot_date: Option<String>,
    value: Option<Amount>,
    failure: Option<Failed>,
}

#[derive(Serialize)]
struct Coverage {
    service: Provider,
    metric: &'static str,
    event: Option<String>,
    total_index: Option<usize>,
    contributing_apps: usize,
    applicable_apps: usize,
    available_dates: Vec<String>,
    complete: bool,
}

#[derive(Clone, Copy)]
enum Sum {
    Count(i64),
    Decimal(i128),
}

impl Sum {
    fn new(value: &Amount) -> Option<Self> {
        match value {
            Amount::Count(n) if *n >= 0 => Some(Self::Count(*n)),
            Amount::Decimal(s) => charts::parse_fixed(s, None).ok().map(Self::Decimal),
            _ => None,
        }
    }

    fn add(self, rhs: Self) -> Option<Self> {
        match (self, rhs) {
            (Self::Count(a), Self::Count(b)) => a.checked_add(b).map(Self::Count),
            (Self::Decimal(a), Self::Decimal(b)) => a.checked_add(b).map(Self::Decimal),
            _ => None,
        }
    }

    fn finish(self) -> Amount {
        match self {
            Self::Count(n) => Amount::Count(n),
            Self::Decimal(n) => Amount::Decimal(charts::decimal(n)),
        }
    }
}

struct Accumulation {
    rows: usize,
    sum: Option<Sum>,
}

fn attribution_scope(p: &AutomationProject, provider: Provider) -> Option<String> {
    match provider {
        Provider::Asc => plan::digest(&p.team()?),
        Provider::Revenuecat => plan::digest(&p.app.revenuecat_project_id.as_ref()?),
        Provider::Sentry => plan::digest(&(
            p.studio.sentry_org.as_ref()?,
            config::scalar_text(p.app.sentry_project_id.as_ref())?,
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
    .ok()
}

fn summarize(
    candidates: &[Candidate],
    window: &Window,
    selected: Option<Provider>,
    result: &mut Fields,
) {
    let mut applicability = BTreeMap::<Family<'_>, usize>::new();
    let mut observations = BTreeMap::<Group<'_>, Accumulation>::new();
    for (app_index, candidate) in candidates.iter().enumerate() {
        if let Some(project) = &candidate.project {
            for provider in applicable(project, selected) {
                families(project, provider, |key| {
                    *applicability.entry(key).or_default() += 1
                });
            }
        }
        for source in &candidate.app.sources {
            let provider_scope = candidate
                .project
                .as_ref()
                .and_then(|p| attribution_scope(p, source.service));
            for metric in source.metrics.iter().flatten() {
                let family = Family {
                    service: source.service,
                    metric: metric.metric,
                    event: metric.event.as_deref(),
                };
                let Some(value) = &metric.value else { continue };
                if !applicability.contains_key(&family) {
                    continue;
                }
                let unverified_vintage = match source.service {
                    Provider::Revenuecat => metric.computed_at_unix_ms.is_none(),
                    Provider::Posthog => source.origin == "cli_session",
                    _ => false,
                };
                let group = Group {
                    family,
                    definition: metric.definition,
                    unit: metric.unit,
                    currency: metric.currency.as_deref(),
                    timezone: metric.timezone,
                    available_dates: &metric.available_dates,
                    processing_dates: &metric.processing_dates,
                    freshness: metric.freshness,
                    computed_at_unix: metric.computed_at_unix,
                    computed_at_unix_ms: metric.computed_at_unix_ms,
                    provider_scope: provider_scope.clone(),
                    origin: source.origin,
                    provisional_dates: &metric.provisional_dates,
                    unverified_vintage_app: (unverified_vintage || provider_scope.is_none())
                        .then_some(app_index),
                };
                let sum = Sum::new(value);
                observations
                    .entry(group)
                    .and_modify(|total| {
                        total.rows += 1;
                        total.sum = total.sum.zip(sum).and_then(|(a, b)| a.add(b));
                    })
                    .or_insert(Accumulation { rows: 1, sum });
            }
        }
    }
    // A command uses exactly one requested window. It is reported once; each
    // group's actual dates and provider freshness are independent evidence.
    let mut seen = BTreeSet::new();
    for (group, accumulation) in observations {
        let family = group.family;
        let applicable = applicability[&family];
        let value = accumulation.sum.map(Sum::finish);
        let complete = value.is_some()
            && accumulation.rows == applicable
            && group.available_dates == window.dates.as_slice()
            && group.provisional_dates.is_empty();
        result.partial |= !complete;
        result.coverage.push(Coverage {
            service: family.service,
            metric: family.metric,
            event: family.event.map(str::to_owned),
            total_index: Some(result.totals.len()),
            contributing_apps: accumulation.rows,
            applicable_apps: applicable,
            available_dates: group.available_dates.to_vec(),
            complete,
        });
        let snapshot = matches!(family.metric, "trials" | "actives");
        result.totals.push(Total {
            service: family.service,
            metric: family.metric,
            event: family.event.map(str::to_owned),
            definition: group.definition,
            unit: group.unit,
            currency: group.currency.map(str::to_owned),
            timezone: group.timezone,
            available_dates: group.available_dates.to_vec(),
            processing_dates: group.processing_dates.to_vec(),
            freshness: group.freshness,
            computed_at_unix: group.computed_at_unix,
            computed_at_unix_ms: group.computed_at_unix_ms,
            origin: group.origin,
            provisional_dates: group.provisional_dates.to_vec(),
            kind: if snapshot { "snapshot" } else { "flow" },
            snapshot_date: if snapshot {
                group.available_dates.last().cloned()
            } else {
                None
            },
            failure: value.is_none().then(|| {
                Failed::new(
                    "portfolio_total_invalid",
                    "Comparable amounts could not be summed within exact numeric bounds.",
                )
            }),
            value,
        });
        seen.insert(family);
    }
    for (family, applicable_apps) in applicability {
        if !seen.contains(&family) {
            result.partial = true;
            result.coverage.push(Coverage {
                service: family.service,
                metric: family.metric,
                event: family.event.map(str::to_owned),
                total_index: None,
                contributing_apps: 0,
                applicable_apps,
                available_dates: vec![],
                complete: false,
            });
        }
    }
}

fn text(candidate: &Candidate, window: &Window) -> String {
    use std::fmt::Write as _;
    let app = &candidate.app;
    let mut line = format!(
        "{} ({})",
        app.slug.as_deref().unwrap_or("unidentified app"),
        app.bundle_id.as_deref().unwrap_or("bundle unavailable")
    );
    if let Some(release) = &app.release_state {
        let _ = write!(line, " · release {}", release.delivery_state.label());
    } else if app.sources.iter().any(|s| s.service == Provider::Asc) {
        line.push_str(" · release unavailable");
    }
    if let Some(project) = &candidate.project {
        for source in &app.sources {
            families(project, source.service, |family| {
                let label = match family.metric {
                    "first_time_downloads" => "first-time downloads",
                    "trials_new" => "new trials",
                    "trials" => "active trials",
                    "actives" => "active paid",
                    "errors" => "Sentry errors",
                    "event_count" => family.event.unwrap_or("PostHog events"),
                    key => key,
                };
                let _ = write!(line, " · {label} ");
                let metric = source
                    .metrics
                    .iter()
                    .flatten()
                    .find(|m| m.metric == family.metric && m.event.as_deref() == family.event);
                match metric.and_then(|m| m.value.as_ref().map(|value| (m, value))) {
                    Some((m, Amount::Count(n))) => {
                        let _ = write!(
                            line,
                            "{n} [{}/{} days]",
                            m.available_dates.len(),
                            window.dates.len()
                        );
                    }
                    Some((m, Amount::Decimal(n))) => {
                        let _ = write!(
                            line,
                            "{n} {} [{}/{} days]",
                            m.currency.as_deref().unwrap_or(m.unit),
                            m.available_dates.len(),
                            window.dates.len()
                        );
                    }
                    _ => line.push_str("unavailable"),
                }
            });
            let _ = write!(
                line,
                " [{}; observed {}]",
                source.status, source.observed_at_unix
            );
            if let Some(e) = &source.failure {
                let _ = write!(line, " ({})", e.code);
            }
        }
    }
    for e in &app.errors {
        let _ = write!(line, " · {}", e.code);
    }
    line
}

fn render(report: &mut Report<Fields>) -> Outcome {
    let mut available = false;
    let mut failed = false;
    for app in &report.result.apps {
        report.result.partial |= !app.errors.is_empty();
        failed |= app.errors.iter().any(|e| !e.blocked);
        for source in &app.sources {
            available |= matches!(source.status, "PASS" | "PARTIAL");
            failed |= source.status == "FAIL";
            report.result.partial |= source.status != "PASS";
        }
        if let Some(release) = &app.release_state {
            let known = release.delivery_state != DeliveryState::Unknown;
            available |= known;
            report.result.partial |= !known || !release.blockers.is_empty();
        }
    }
    if report.result.partial {
        report
            .text
            .push("Partial coverage; unavailable observations are not zero.".into());
    }
    if available {
        Ok(())
    } else if failed {
        Err(Failed::new(
            "portfolio_failed",
            "No usable studio observations. Resolve the app or provider failures above.",
        ))
    } else {
        Err(Failed::blocked(
            "portfolio_unavailable",
            "No usable studio observations. Check selected integrations, bindings, access and reporting delays.",
        ))
    }
}

struct Review<'a> {
    host: &'a BuildHost,
    root: &'a Path,
    now: u64,
    previous: Option<Window>,
}

fn evaluate(
    mut found: Vec<Candidate>,
    window: Window,
    args: &Args,
    deadline: Deadline,
    (reader, clock): (&mut impl Reader, impl Clock),
    report: &mut Report<Fields>,
    review: Option<Review<'_>>,
) -> Outcome {
    report.text.push(format!(
        "UTC days: {} to {} (exclusive).",
        window.start, window.end_exclusive
    ));
    report.stage = "portfolio";
    if found.is_empty() {
        report.result.requested_window = Some(window);
        return Err(Failed::blocked(
            "portfolio_empty",
            "Add a versioned app manifest in an owned direct child of the selected studio.",
        ));
    }
    reject_duplicates(&mut found);
    let historical = args.advanced.historical();
    let previous = review.as_ref().and_then(|r| r.previous.as_ref());
    if !historical {
        observe(&mut found, &window, args, deadline, reader, clock, previous);
        summarize(&found, &window, args.service, &mut report.result);
        report
            .text
            .extend(found.iter().map(|candidate| text(candidate, &window)));
    }
    let output = review.filter(|_| args.advanced.enabled()).map(|review| {
        let valid = || {
            found.iter().filter(|candidate| {
                !candidate.app.errors.iter().any(|e| {
                    matches!(
                        e.code,
                        "duplicate_app" | "invalid_app" | "app_identity_missing"
                    )
                })
            })
        };
        let mut evidence = intelligence::Evidence::new(
            valid()
                .filter_map(|candidate| candidate.project.as_ref())
                .flat_map(|p| {
                    applicable(p, args.service).filter_map(move |provider| {
                        intelligence::Binding::for_project(
                            p,
                            provider,
                            provider.session(args.cli_session),
                        )
                    })
                })
                .collect(),
            &args.advanced,
        );
        for candidate in valid() {
            let Some(bundle) = candidate.app.bundle_id.as_deref() else {
                continue;
            };
            for source in &candidate.app.sources {
                evidence.add(source, bundle, &window);
            }
            if let Some(prior) = &review.previous {
                for source in &candidate.previous_sources {
                    evidence.add(source, bundle, prior);
                }
            }
            if let Some((release, project)) = candidate
                .app
                .release_state
                .as_ref()
                .zip(candidate.project.as_ref())
                && let Some(binding) =
                    intelligence::Binding::for_project(project, Provider::Asc, false)
                && let (Some(version), Some(build)) = (
                    &project.spec.release.version,
                    &project.spec.release.build_number,
                )
            {
                evidence.add_release(intelligence::release(&binding, release, version, build));
            }
        }
        intelligence::Run {
            host: review.host,
            root: review.root,
            command: "portfolio",
            current: &window,
            previous: review.previous.as_ref(),
            options: &args.advanced,
            now: review.now,
            deadline,
        }
        .finish(report, evidence)
    });
    report.result.requested_window = Some(window);
    report.result.apps = found.into_iter().map(|candidate| candidate.app).collect();
    report.result.partial |= report.result.apps.iter().any(|app| !app.errors.is_empty());
    if let Some(output) = output {
        let analysis = output?;
        report.result.partial |= analysis.partial;
        let outcome = analysis.historical_outcome();
        report.result.intelligence = Some(analysis);
        if historical {
            return outcome;
        }
    }
    render(report)
}

pub(crate) fn run(args: Args) -> u8 {
    Report::<Fields>::perform("portfolio", &args.common, |report, deadline| {
        let host = plan::host()?;
        config::check_project_input(args.common.project.as_deref(), &host)?;
        let root = config::automation_studio(
            args.common.project.as_deref().unwrap_or(&host.cwd),
            &host.home,
        )?;
        let now = operation::now();
        let (window, previous) = args.advanced.list(now, args.days)?;
        let found = {
            let _phase = crate::profile::phase("portfolio.scan");
            candidates(&root, &host, deadline)?
        };
        evaluate(
            found,
            window,
            &args,
            deadline,
            (&mut Live(&host), SystemClock),
            report,
            Some(Review {
                host: &host,
                root: &root,
                now,
                previous,
            }),
        )
    })
}

#[cfg(test)]
mod tests;
