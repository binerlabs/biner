use super::{
    Args, AsoReport, Context, Failed, Outcome, evidence, history, live_id, mcp,
    research::{self, DAY, Observation, Observations},
    storefront, terms,
};
use crate::{
    build::BuildHost,
    config::AutomationProject,
    metadata,
    operation::{self, Deadline},
    plan,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    path::{Path, PathBuf},
};

const TOP: u32 = 20;
const MAX_COMPETITORS: usize = 10;
const MAX_STORES: usize = 3;
const PROVIDER: &str = "OpenASO 0.7.0 MCP / Apple public App Store";
const METHODOLOGY: &[&str] = &[
    "Popularity and difficulty are OpenASO estimates, not search volume, Apple Ads data or ranking forecasts. A shortlist is a review aid, not a ranking promise.",
    "Keyword base score = floor((popularity × popularity_weight + (100 − difficulty) × ease_weight + explicit relevance × relevance_weight) / sum of these weights). No score if a required input is missing or older than 24 hours. Top apps are search-intent evidence, not independent demand evidence.",
    "Optional momentum-adjusted score = clamp(base score + trunc(rank gain × momentum_points / 24), 0, 100). It uses two comparable exact-project top-25 positions, only when their latest provider timestamp matches the keyword observation. Base scores alone order the shortlist.",
    "Each storefront is assessed independently. The coverage denominator is the explicitly selected keyword sample, not the market. A zero placement count needs inspected comparable searches; a low or incomplete denominator does not establish absence.",
    "Listing details are observed from get_app, which may return cached data without source-fetch time. Displayed ratings/counts are not written reviews or user counts. Price is the storefront display label; currencies are not normalized or compared, and subscriptions and revenue cannot be inferred.",
    "A recent provider-reported listing release date plus observed top-20 coverage in the declared non-brand sample is a visibility signal, not evidence of adoption or commercial viability. Review search intent, brand/community dependence and monetization separately.",
];
const META_METHOD: &[&str] = &[
    "Uses the same approved local name, subtitle and keyword constraints as metadata planning. No ASC or OpenASO reads or writes.",
    "The locale/storefront pair is explicitly selected, not a claim of App Store display-language fallback. Token and exact phrase overlap is a local review aid, not Apple indexing, ranking or translation validation.",
];

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Scoring {
    popularity_weight: u8,
    ease_weight: u8,
    relevance_weight: u8,
    momentum_points: u8,
    minimum_non_brand_terms: u8,
    entrant_days: u16,
}

impl Default for Scoring {
    fn default() -> Self {
        Self {
            popularity_weight: 40,
            ease_weight: 25,
            relevance_weight: 35,
            momentum_points: 10,
            minimum_non_brand_terms: 3,
            entrant_days: 90,
        }
    }
}

impl Scoring {
    fn validate(self) -> Outcome {
        if [
            self.popularity_weight,
            self.ease_weight,
            self.relevance_weight,
        ]
        .iter()
        .any(|w| !(1..=100).contains(w))
            || self.momentum_points > 25
            || !(1..=100).contains(&self.minimum_non_brand_terms)
            || !(1..=365).contains(&self.entrant_days)
        {
            return Err(Failed::new(
                "aso_scoring",
                "Use scoring weights 1–100, momentum_points 0–25, minimum_non_brand_terms 1–100 and entrant_days 1–365.",
            ));
        }
        Ok(())
    }

    fn base(self, popularity: u8, difficulty: u8, relevance: u8) -> u8 {
        let [p, e, r] = [
            self.popularity_weight,
            self.ease_weight,
            self.relevance_weight,
        ]
        .map(u32::from);
        ((p * u32::from(popularity) + e * u32::from(100 - difficulty) + r * u32::from(relevance))
            / (p + e + r)) as u8
    }

    fn momentum(self, base: u8, delta: i32) -> u8 {
        (i32::from(base) + delta * i32::from(self.momentum_points) / (research::DEPTH as i32 - 1))
            .clamp(0, 100) as u8
    }
}

pub(super) struct Selection {
    stores: Vec<Scope>,
    competitors: Vec<String>,
    opportunities: bool,
    ranked: bool,
    scoring: Scoring,
}

struct Scope {
    country: String,
    relevance: BTreeMap<String, u8>,
    non_brand: BTreeSet<String>,
}

impl Selection {
    pub(super) fn new(
        args: &Args,
        default_country: &str,
        p: &AutomationProject,
    ) -> Outcome<Option<Self>> {
        if !args.opportunities && args.competitors.is_none() && args.compare_storefronts.is_none() {
            return Ok(None);
        }
        let countries = if let Some(csv) = &args.compare_storefronts {
            let countries = csv
                .split(',')
                .take(MAX_STORES + 1)
                .map(|code| storefront(code.trim()))
                .collect::<Outcome<Vec<_>>>()?;
            if !(2..=MAX_STORES).contains(&countries.len())
                || countries.iter().collect::<BTreeSet<_>>().len() != countries.len()
            {
                return Err(Failed::new(
                    "aso_storefronts",
                    "Select two or three distinct exact storefront codes.",
                ));
            }
            countries
        } else {
            vec![default_country.to_owned()]
        };
        let asc = p.asc_id();
        let competitors = if let Some(csv) = &args.competitors {
            let mut ids = csv
                .split(',')
                .take(MAX_COMPETITORS + 1)
                .map(str::trim)
                .collect::<Vec<_>>();
            ids.sort_unstable();
            if ids.len() > MAX_COMPETITORS
                || ids.windows(2).any(|pair| pair[0] == pair[1])
                || ids
                    .iter()
                    .any(|id| !live_id(id) || asc.as_deref() == Some(id))
            {
                return Err(Failed::new(
                    "aso_competitors",
                    "Select up to 10 distinct public numeric ASC competitor IDs, excluding this app.",
                ));
            }
            ids.into_iter().map(str::to_owned).collect()
        } else {
            Vec::new()
        };
        let config = &p.spec.aso;
        config.scoring.validate()?;
        for code in config
            .relevance
            .keys()
            .chain(config.non_brand_keywords.keys())
        {
            if storefront(code)?.as_str() != code {
                return Err(Failed::new(
                    "aso_policy_storefront",
                    "Use uppercase exact storefront codes in ASO policy.",
                ));
            }
        }
        let stores = countries.into_iter().map(|country| {
            let mut relevance = BTreeMap::new();
            if let Some(values) = config.relevance.get(&country) {
                if values.len() > 100 {
                    return Err(Failed::new("aso_relevance", "Declare relevance for at most 100 terms per storefront."));
                }
                for (raw, value) in values {
                    let mut canonical = terms(std::iter::once(raw.as_str()))?;
                    if *value > 100 || relevance.insert(canonical.remove(0), *value).is_some() {
                        return Err(Failed::new("aso_relevance", "Declare each normalized term once with an explicit relevance from 0 to 100."));
                    }
                }
            }
            let non_brand = match config.non_brand_keywords.get(&country) {
                Some(values) if !values.is_empty() => terms(values.iter().map(String::as_str))?.into_iter().collect(),
                _ => BTreeSet::new(),
            };
            Ok(Scope { country, relevance, non_brand })
        }).collect::<Outcome<Vec<_>>>()?;
        Ok(Some(Self {
            stores,
            ranked: args.rankings || !competitors.is_empty(),
            competitors,
            opportunities: args.opportunities || args.compare_storefronts.is_some(),
            scoring: config.scoring,
        }))
    }
}

#[derive(Serialize)]
pub(super) struct Brief {
    schema_version: u8,
    generated_at: u64,
    timestamp_unit: &'static str,
    source: &'static str,
    own_asc_app_id: Option<String>,
    methodology: &'static [&'static str],
    #[serde(skip_serializing_if = "Option::is_none")]
    scoring: Option<Scoring>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    storefronts: Vec<Store>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    storefront_comparisons: Vec<Comparison>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata_audit: Option<MetadataAudit>,
}

impl Brief {
    fn new(at: u64, scoring: Option<Scoring>) -> Self {
        let (source, methodology) = if scoring.is_some() {
            (PROVIDER, METHODOLOGY)
        } else {
            ("Approved local ASC metadata", META_METHOD)
        };
        Self {
            schema_version: 1,
            generated_at: at,
            timestamp_unit: "Unix seconds UTC (fields ending in _ms are Unix milliseconds UTC)",
            source,
            own_asc_app_id: None,
            methodology,
            scoring,
            storefronts: Vec::new(),
            storefront_comparisons: Vec::new(),
            metadata_audit: None,
        }
    }
}

#[derive(Serialize)]
struct Store {
    storefront: String,
    requested_terms: usize,
    fresh_terms: usize,
    reused_terms: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    scored_terms: Option<usize>,
    keywords: Vec<KeywordBrief>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    competitors: Vec<Scorecard>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    issues: Vec<&'static str>,
}

#[derive(Serialize)]
struct Comparison {
    baseline: String,
    compared: String,
    provider_estimate_delta: Vec<EstimateDelta>,
}

#[derive(Serialize)]
struct EstimateDelta {
    term: String,
    popularity: Option<i16>,
    difficulty: Option<i16>,
    freshness: &'static str,
}

fn compare(stores: &[Store]) -> Vec<Comparison> {
    let Some((first, others)) = stores.split_first() else {
        return Vec::new();
    };
    let baseline: BTreeMap<_, _> = first.keywords.iter().map(|row| (&row.term, row)).collect();
    others
        .iter()
        .map(|compared| {
            let mut deltas = Vec::with_capacity(baseline.len());
            for right in &compared.keywords {
                let Some(left) = baseline.get(&right.term) else {
                    continue;
                };
                let fresh = |row: &KeywordBrief| {
                    row.snapshot
                        .as_ref()
                        .is_some_and(|s| s.freshness == "fresh")
                };
                let comparable = fresh(left) && fresh(right);
                let delta = |left: Option<u8>, right: Option<u8>| {
                    if comparable {
                        Some(i16::from(right?) - i16::from(left?))
                    } else {
                        None
                    }
                };
                deltas.push(EstimateDelta {
                    term: right.term.clone(),
                    popularity: delta(left.popularity_estimate, right.popularity_estimate),
                    difficulty: delta(left.difficulty_estimate, right.difficulty_estimate),
                    freshness: if comparable {
                        "both_fresh"
                    } else {
                        "missing_or_stale_evidence"
                    },
                });
            }
            deltas.sort_unstable_by(|a, b| a.term.cmp(&b.term));
            Comparison {
                baseline: first.storefront.clone(),
                compared: compared.storefront.clone(),
                provider_estimate_delta: deltas,
            }
        })
        .collect()
}

#[derive(Serialize)]
struct KeywordBrief {
    term: String,
    snapshot: Option<KeywordSource>,
    popularity_estimate: Option<u8>,
    difficulty_estimate: Option<u8>,
    search_result_count: Option<u32>,
    app_position: Option<u32>,
    top_apps: Vec<TopApp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rankings: Option<Vec<TopApp>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<Decision>,
}

#[derive(Serialize)]
struct TopApp {
    id: Option<String>,
    name: String,
    position: u32,
}

#[derive(Serialize)]
struct KeywordSource {
    observed_at: u64,
    data_at: Option<u64>,
    data_at_ms: Option<u64>,
    freshness: &'static str,
    reused: bool,
    snapshot_sha256: String,
}

#[derive(Serialize)]
struct Decision {
    relevance: Option<u8>,
    base_score: Option<u8>,
    momentum_adjusted_score: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rank_change: Option<history::Row>,
    recommendation: &'static str,
}

impl KeywordBrief {
    fn new(term: &str, found: Option<Observation>, options: KeywordOptions) -> Self {
        let KeywordOptions {
            now,
            scoring,
            relevance,
            rank_change,
            expanded,
            opportunities,
        } = options;
        let mut report = Self {
            term: term.to_owned(),
            snapshot: None,
            popularity_estimate: None,
            difficulty_estimate: None,
            search_result_count: None,
            app_position: None,
            top_apps: Vec::new(),
            rankings: None,
            decision: None,
        };
        let mut recommendation = "collect_missing_observation";
        let mut base_score = None;
        let mut momentum_adjusted_score = None;
        if let Some(o) = found {
            let k = o.keyword;
            let fresh = k.fresh(o.observed_at, now);
            report.snapshot = Some(KeywordSource {
                observed_at: o.observed_at,
                data_at: k.data_at,
                data_at_ms: k.data_at_ms,
                freshness: if fresh {
                    "fresh"
                } else if k.data_at.is_none() {
                    "undated"
                } else {
                    "stale"
                },
                reused: o.reused,
                snapshot_sha256: o.snapshot_sha256,
            });
            report.popularity_estimate = k.popularity;
            report.difficulty_estimate = k.difficulty;
            report.search_result_count = k.results;
            report.app_position = k.snapshot_position;
            if let Some(apps) = &k.rankings {
                let row = |a: &research::Competitor| TopApp {
                    id: Some(a.id.clone()),
                    name: a.name.clone(),
                    position: a.position,
                };
                report.top_apps = apps.iter().take(5).map(row).collect();
                if expanded {
                    report.rankings = Some(apps.iter().map(row).collect());
                }
            } else {
                report.top_apps = k
                    .top_apps
                    .into_iter()
                    .enumerate()
                    .map(|(i, name)| TopApp {
                        id: None,
                        name,
                        position: i as u32 + 1,
                    })
                    .collect();
            }
            recommendation = match (fresh, relevance, k.popularity, k.difficulty) {
                (false, _, _, _) => "refresh_stale_or_undated_observation",
                (true, None, _, _) => "classify_relevance_before_scoring",
                (true, Some(r), Some(p), Some(d)) => {
                    let base = scoring.base(p, d, r);
                    base_score = Some(base);
                    if scoring.momentum_points != 0 {
                        momentum_adjusted_score = rank_change
                            .as_ref()
                            .and_then(|c| c.matching_delta(k.data_at_ms))
                            .map(|delta| scoring.momentum(base, delta));
                    }
                    if r == 0 {
                        "not_relevant_to_approved_scope"
                    } else if k.results == Some(0) {
                        "validate_search_intent_no_results"
                    } else if report.top_apps.is_empty() {
                        "review_missing_search_intent_evidence"
                    } else {
                        "review_search_intent_and_listing_fit"
                    }
                }
                _ => "missing_provider_estimate",
            };
        }
        if opportunities {
            report.decision = Some(Decision {
                relevance,
                base_score,
                momentum_adjusted_score,
                rank_change,
                recommendation,
            });
        }
        report
    }
}

struct KeywordOptions {
    now: u64,
    scoring: Scoring,
    relevance: Option<u8>,
    rank_change: Option<history::Row>,
    expanded: bool,
    opportunities: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    observed_at: u64,
    storefront: String,
    id: String,
    name: String,
    rating: Option<f64>,
    provider_rating_count: Option<u64>,
    price_display: Option<String>,
    release_at: Option<u64>,
    version_release_at: Option<u64>,
    url: String,
}

impl Listing {
    fn from_mcp(row: &Value, country: &str, id: &str, now: u64) -> Outcome<Self> {
        if row["id"] != id || row["country"] != country || row["unreleased"] != false {
            return Err(listing_scope());
        }
        let name = listing_text(row, "name")?.ok_or_else(mcp::invalid)?;
        let url = row["url"].as_str().ok_or_else(listing_scope)?.to_owned();
        let rating = Option::<f64>::deserialize(row.get("rating").ok_or_else(mcp::invalid)?)
            .map_err(|_| mcp::invalid())?;
        let provider_rating_count =
            Option::<u64>::deserialize(row.get("ratingCount").ok_or_else(mcp::invalid)?)
                .map_err(|_| mcp::invalid())?;
        let result = Self {
            observed_at: now,
            storefront: country.to_owned(),
            id: id.to_owned(),
            name,
            rating,
            provider_rating_count,
            price_display: listing_text(row, "price")?,
            release_at: research::timestamp(row, "released")?.map(|t| t / 1_000),
            version_release_at: research::timestamp(row, "updated")?.map(|t| t / 1_000),
            url,
        };
        result.validate(country, id, now)?;
        Ok(result)
    }

    fn validate(&self, country: &str, id: &str, now: u64) -> Outcome {
        let prefix = format!(
            "https://apps.apple.com/{}/app/",
            country.to_ascii_lowercase()
        );
        // OpenASO 0.7.0 may serve cached cross-country metadata on lookup failure,
        // and get_app may switch a tracked app to its default storefront. Require
        // public listing URL evidence in addition to the echoed country.
        if self.storefront != country
            || self.id != id
            || self.url.len() > 2048
            || !self.url.is_ascii()
            || self
                .url
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
            || self.url.contains(['?', '#', '\\'])
            || self
                .url
                .strip_prefix(&prefix)
                .and_then(|rest| rest.rsplit('/').next())
                .and_then(|tail| tail.strip_prefix("id"))
                != Some(id)
        {
            return Err(listing_scope());
        }
        if !(1..=now).contains(&self.observed_at)
            || !research::valid_name(&self.name)
            || self
                .rating
                .is_some_and(|n| !n.is_finite() || !(0.0..=5.0).contains(&n))
            || self
                .price_display
                .as_deref()
                .is_some_and(|s| !research::valid_name(s))
        {
            return Err(mcp::invalid());
        }
        Ok(())
    }
}

fn listing_text(row: &Value, field: &str) -> Outcome<Option<String>> {
    match row.get(field) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if research::valid_name(value) => Ok(Some(value.clone())),
        _ => Err(mcp::invalid()),
    }
}

fn listing_scope() -> Failed {
    Failed::blocked(
        "aso_listing_scope",
        "OpenASO did not establish the exact public app ID and storefront for these details.",
    )
}

fn listing(
    ctx: &Context<'_>,
    country: &str,
    id: &str,
    client: &mut research::Session,
    now: &impl Fn() -> u64,
) -> Outcome<(Listing, bool)> {
    let _phase = crate::profile::phase("aso.competitor_listing");
    let key = plan::digest(&(1, mcp::VERSION, ctx.port, country, id))?;
    let name = format!("listing-v1-{key}.json");
    let dir = evidence::open_dir(ctx.dir, 0o077)?;
    match evidence::read_private(&dir, &name, 8 * 1024) {
        Ok(bytes) => {
            let row: Listing = serde_json::from_slice(&bytes).map_err(|_| mcp::invalid())?;
            let now = now();
            row.validate(country, id, now)?;
            if research::fresh(row.observed_at, now) {
                crate::profile::cache(true);
                return Ok((row, true));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    crate::profile::cache(false);
    let response = client.fetch(ctx, |c| {
        c.call(mcp::Tool::App, json!({"app":id,"country":country}))
    })?;
    let result = Listing::from_mcp(&response, country, id, now())?;
    operation::save_receipt(&ctx.dir.join(name), &result)?;
    Ok((result, false))
}

#[derive(Default, Serialize)]
struct Coverage {
    selected_terms: usize,
    comparable_top_20_terms: usize,
    top_20_placements: Option<usize>,
}

impl Coverage {
    fn record(&mut self, checked: bool, placed: bool) {
        self.selected_terms += 1;
        if checked {
            self.comparable_top_20_terms += 1;
            *self.top_20_placements.get_or_insert(0) += usize::from(placed);
        }
    }
}

#[derive(Serialize)]
struct Scorecard {
    id: String,
    listing: Option<Listing>,
    listing_reused: bool,
    listing_source_freshness: &'static str,
    rating_count_note: &'static str,
    listing_issue: Option<&'static str>,
    top_20: Coverage,
    non_brand_top_20: Coverage,
    placements: Vec<Placement>,
    recent_entrant_visibility: &'static str,
    written_review_count: Option<u64>,
    latest_written_review_at: Option<u64>,
    written_reviews_7d: Option<u64>,
    written_reviews_30d: Option<u64>,
    monthly_active_users: Option<u64>,
    revenue: Option<u64>,
    brand_community_dependence: Option<&'static str>,
    review_separately: &'static [&'static str],
}

#[derive(Serialize)]
struct Placement {
    term: String,
    position: u32,
    explicitly_non_brand: bool,
}

impl Scorecard {
    fn from_evidence(
        id: &str,
        requested: &[String],
        scope: &Scope,
        observed: &Observations,
        scoring: Scoring,
        now: u64,
        listing: Outcome<(Listing, bool)>,
    ) -> (Self, Option<Failed>) {
        let (listing, listing_reused, error) = match listing {
            Ok((row, reused)) => (Some(row), reused, None),
            Err(error) => (None, false, Some(error)),
        };
        let mut top_20 = Coverage::default();
        let mut non_brand_top_20 = Coverage::default();
        let mut placements = Vec::new();
        for term in requested {
            let non_brand = scope.non_brand.contains(term);
            let data = observed
                .rows
                .get(term)
                .filter(|o| o.keyword.fresh(o.observed_at, now) && o.keyword.complete_top(TOP));
            let position = data
                .and_then(|o| o.keyword.rankings.as_ref())
                .and_then(|apps| apps.iter().take(TOP as usize).find(|a| a.id == id))
                .map(|app| app.position);
            top_20.record(data.is_some(), position.is_some());
            if non_brand {
                non_brand_top_20.record(data.is_some(), position.is_some());
            }
            if let Some(position) = position {
                placements.push(Placement {
                    term: term.clone(),
                    position,
                    explicitly_non_brand: non_brand,
                });
            }
        }
        let entrant = match listing
            .as_ref()
            .and_then(|a| a.release_at.filter(|t| *t <= a.observed_at))
        {
            None => "unknown_release_date",
            Some(t)
                if now
                    .checked_sub(t)
                    .is_none_or(|age| age >= u64::from(scoring.entrant_days) * DAY) =>
            {
                "outside_recent_release_window"
            }
            Some(_)
                if non_brand_top_20.comparable_top_20_terms
                    < usize::from(scoring.minimum_non_brand_terms) =>
            {
                "insufficient_comparable_non_brand_sample"
            }
            Some(_) if non_brand_top_20.top_20_placements.is_some_and(|n| n > 0) => {
                "recent_listing_visible_in_sample"
            }
            Some(_)
                if non_brand_top_20.comparable_top_20_terms < non_brand_top_20.selected_terms =>
            {
                "no_observed_top_20_placement_in_partial_sample"
            }
            Some(_) => "no_top_20_placement_in_sample",
        };
        let rating_count_note = match listing.as_ref().and_then(|a| a.provider_rating_count) {
            None => "unavailable",
            Some(0) => "provider_zero_or_missing_count",
            Some(_) => "displayed_rating_count_not_written_reviews",
        };
        (
            Self {
                id: id.to_owned(),
                listing_reused,
                listing_source_freshness: if listing.is_some() {
                    "provider_fetch_time_unreported"
                } else {
                    "unavailable"
                },
                listing,
                listing_issue: error.as_ref().map(|e| e.code),
                rating_count_note,
                top_20,
                non_brand_top_20,
                placements,
                recent_entrant_visibility: entrant,
                written_review_count: None,
                latest_written_review_at: None,
                written_reviews_7d: None,
                written_reviews_30d: None,
                monthly_active_users: None,
                revenue: None,
                brand_community_dependence: None,
                review_separately: &[
                    "search_intent",
                    "brand_community_dependence",
                    "in_app_purchases_and_subscriptions",
                    "entrant_viability",
                ],
            },
            error,
        )
    }
}

pub(super) fn run(
    ctx: &Context<'_>,
    args: &Args,
    selection: Selection,
    report: &mut AsoReport,
) -> Outcome {
    run_with_clock(ctx, args, selection, report, operation::now)
}

pub(super) fn run_with_clock(
    ctx: &Context<'_>,
    args: &Args,
    selection: Selection,
    report: &mut AsoReport,
    now: impl Fn() -> u64,
) -> Outcome {
    report.stage = "aso_intelligence";
    let path = export_path(&ctx.host.cwd, args)?;
    let mut brief = Brief::new(now(), Some(selection.scoring));
    brief.own_asc_app_id = ctx.p.asc_id();
    let mut client = research::Session::default();
    let mut failure = None;
    if let Some(first) = selection.stores.first() {
        report.result.storefront.clone_from(&first.country);
    }
    let mut reused = 0;
    let requested = report.result.requested.clone();
    for scope in selection.stores {
        let mut issues = BTreeSet::new();
        let mut observed = match research::observations(
            ctx,
            &scope.country,
            &requested,
            selection.ranked,
            &mut client,
            &now,
        ) {
            Ok(data) => data,
            Err(error) => Observations {
                rows: Default::default(),
                errors: vec![error],
            },
        };
        let mut note = |e: Failed| {
            issues.insert(e.code);
            if failure
                .as_ref()
                .is_none_or(|prior: &Failed| prior.blocked && !e.blocked)
            {
                failure = Some(e);
            }
        };
        for error in observed.errors.drain(..) {
            note(error);
        }
        let (changes, history_error) = if selection.opportunities {
            history::rank_rows(ctx.host, ctx.p, &scope.country, &requested, now(), ctx.d)
        } else {
            (Vec::new(), None)
        };
        if let Some(error) = history_error {
            note(error);
        }
        let mut listings = Vec::new();
        for id in &selection.competitors {
            listings.push(listing(ctx, &scope.country, id, &mut client, &now));
        }
        let stamp = now();
        let _phase = crate::profile::phase("aso.compose_intelligence");
        let mut competitors = Vec::new();
        for (id, listing) in selection.competitors.iter().zip(listings) {
            let (scorecard, error) = Scorecard::from_evidence(
                id,
                &requested,
                &scope,
                &observed,
                selection.scoring,
                stamp,
                listing,
            );
            if let Some(error) = error {
                note(error);
            }
            competitors.push(scorecard);
        }
        let fresh_terms = observed
            .rows
            .values()
            .filter(|o| o.keyword.fresh(o.observed_at, stamp))
            .count();
        if fresh_terms != requested.len() {
            note(Failed::blocked(
                "openaso_partial",
                "Some selected keyword observations are stale, undated or unavailable. Inspect the per-storefront report before deciding.",
            ));
        }
        let reused_terms = observed.rows.values().filter(|o| o.reused).count();
        reused += reused_terms;
        let mut changes = changes.into_iter();
        let mut keywords: Vec<_> = requested
            .iter()
            .map(|term| {
                KeywordBrief::new(
                    term,
                    observed.rows.remove(term),
                    KeywordOptions {
                        now: stamp,
                        scoring: selection.scoring,
                        relevance: scope.relevance.get(term).copied(),
                        rank_change: changes.next(),
                        expanded: args.rankings,
                        opportunities: selection.opportunities,
                    },
                )
            })
            .collect();
        keywords.sort_by(|a, b| {
            let score = |k: &KeywordBrief| {
                k.decision
                    .as_ref()
                    .and_then(|d| d.base_score.filter(|_| d.relevance != Some(0)))
            };
            score(b).cmp(&score(a)).then_with(|| a.term.cmp(&b.term))
        });
        brief.storefronts.push(Store {
            storefront: scope.country,
            requested_terms: requested.len(),
            fresh_terms,
            reused_terms,
            scored_terms: selection.opportunities.then(|| {
                keywords
                    .iter()
                    .filter(|k| k.decision.as_ref().is_some_and(|d| d.base_score.is_some()))
                    .count()
            }),
            keywords,
            competitors,
            issues: issues.into_iter().collect(),
        });
    }
    if brief.storefronts.len() > 1 {
        brief.storefront_comparisons = compare(&brief.storefronts);
    }
    brief.generated_at = now();
    report.result.reused = reused > 0;
    finish(report, brief, path.as_deref(), failure)
}

#[derive(Serialize)]
struct MetadataAudit {
    locale: String,
    storefront: String,
    validation_issue: Option<&'static str>,
    source_paths: Vec<PathBuf>,
    keyword_bytes: Option<usize>,
    duplicate_keyword_tokens: Vec<String>,
    keyword_tokens_already_in_title: Vec<String>,
    exact_phrase_fit: Vec<Fit>,
}

#[derive(Serialize)]
struct Fit {
    term: String,
    fields: Vec<&'static str>,
    finding: &'static str,
}

fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect()
}

impl MetadataAudit {
    fn inspect(&mut self, doc: metadata::AsoText, requested: &[String]) {
        self.source_paths = Vec::from(doc.sources);
        self.keyword_bytes = Some(doc.keywords.len());
        let name = tokens(&doc.name);
        let subtitle = tokens(&doc.subtitle);
        let keyword_fields: Vec<_> = doc.keywords.split(',').map(tokens).collect();
        let mut seen = BTreeSet::new();
        let mut duplicate = BTreeSet::new();
        for word in keyword_fields.iter().flatten() {
            if !seen.insert(word.as_str()) {
                duplicate.insert(word.clone());
            }
        }
        self.duplicate_keyword_tokens = duplicate.into_iter().collect();
        self.keyword_tokens_already_in_title = seen
            .into_iter()
            .filter(|word| name.iter().chain(&subtitle).any(|t| t == word))
            .map(str::to_owned)
            .collect();
        let field_words: [(&'static str, Vec<&String>); 3] = [
            ("name", name.iter().collect()),
            ("subtitle", subtitle.iter().collect()),
            ("keywords", keyword_fields.iter().flatten().collect()),
        ];
        for term in requested {
            let phrase = tokens(term);
            let includes = |words: &[String]| {
                !phrase.is_empty()
                    && words
                        .windows(phrase.len())
                        .any(|window| window == phrase.as_slice())
            };
            let mut fields = Vec::new();
            if includes(&name) {
                fields.push("name");
            }
            if includes(&subtitle) {
                fields.push("subtitle");
            }
            if keyword_fields.iter().any(|entry| includes(entry)) {
                fields.push("keywords");
            }
            // Apple combines words across these fields, so a split phrase can still be covered.
            let combined = fields.is_empty()
                && !phrase.is_empty()
                && phrase
                    .iter()
                    .all(|word| field_words.iter().any(|(_, words)| words.contains(&word)));
            if combined {
                fields.extend(
                    field_words
                        .iter()
                        .filter(|(_, words)| phrase.iter().any(|word| words.contains(&word)))
                        .map(|(field, _)| *field),
                );
            }
            let finding = if phrase.is_empty() {
                "manual_review_tokenization"
            } else if combined {
                "tokens_across_fields"
            } else if fields.is_empty() {
                "potential_keyword_fit_gap"
            } else if fields.len() > 1 {
                "review_redundancy"
            } else {
                "exact_phrase_present"
            };
            self.exact_phrase_fit.push(Fit {
                term: term.clone(),
                fields,
                finding,
            });
        }
    }
}

pub(super) fn metadata(
    host: &BuildHost,
    p: &AutomationProject,
    locale: &str,
    args: &Args,
    d: Deadline,
    report: &mut AsoReport,
) -> Outcome {
    report.stage = "aso_metadata_audit";
    let _phase = crate::profile::phase("aso.metadata_audit");
    let path = export_path(&host.cwd, args)?;
    let mut audit = MetadataAudit {
        locale: locale.to_owned(),
        storefront: report.result.storefront.clone(),
        source_paths: Vec::new(),
        keyword_bytes: None,
        validation_issue: None,
        duplicate_keyword_tokens: Vec::new(),
        keyword_tokens_already_in_title: Vec::new(),
        exact_phrase_fit: Vec::new(),
    };
    let failure = match metadata::aso_text(p, locale, d) {
        Ok(doc) => {
            audit.inspect(doc, &report.result.requested);
            None
        }
        Err(error) => {
            audit.validation_issue = Some(error.code);
            Some(error)
        }
    };
    let mut brief = Brief::new(operation::now(), None);
    brief.own_asc_app_id = p.asc_id();
    brief.metadata_audit = Some(audit);
    finish(report, brief, path.as_deref(), failure)
}

fn export_path(cwd: &Path, args: &Args) -> Outcome<Option<PathBuf>> {
    args.export
        .as_deref()
        .map(|path| research::destination(cwd, path, true))
        .transpose()
}

fn finish(
    report: &mut AsoReport,
    brief: Brief,
    export: Option<&Path>,
    failure: Option<Failed>,
) -> Outcome {
    report.result.partial = Some(failure.is_some());
    let mut lines = Vec::new();
    brief.describe(|line| lines.push(line));
    report.text.extend(lines);
    report.result.intelligence = Some(brief);
    if let Some(path) = export {
        let brief = report.result.intelligence.as_ref().unwrap();
        research::export_new(path, |file| {
            if path.extension().is_some_and(|ext| ext == "md") {
                brief.write_markdown(file)?;
            } else {
                serde_json::to_writer(file, brief).map_err(|_| mcp::invalid())?;
            }
            Ok(())
        })?;
        report.artifact("aso_research_report", path);
    }
    failure.map_or(Ok(()), Err)
}

fn md(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for c in text.chars().filter(|c| !c.is_control()) {
        if matches!(
            c,
            '\\' | '`'
                | '*'
                | '_'
                | '{'
                | '}'
                | '['
                | ']'
                | '<'
                | '>'
                | '#'
                | '|'
                | '&'
                | '~'
                | '@'
        ) {
            plain.push('\\');
        }
        plain.push(c);
    }
    plain
}

fn opt<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "unknown".into(), |v| v.to_string())
}

impl Brief {
    fn describe(&self, mut line: impl FnMut(String)) {
        line(format!(
            "{} · generated at {} UTC (Unix seconds)",
            self.source, self.generated_at
        ));
        if let Some(audit) = &self.metadata_audit {
            line(format!(
                "{} / {} · {} bytes of keywords · validation: {}",
                audit.locale,
                audit.storefront,
                opt(audit.keyword_bytes),
                audit.validation_issue.unwrap_or("passed")
            ));
            if !audit.duplicate_keyword_tokens.is_empty() {
                line(format!(
                    "Duplicate keyword tokens: {}",
                    audit.duplicate_keyword_tokens.join(", ")
                ));
            }
            if !audit.keyword_tokens_already_in_title.is_empty() {
                line(format!(
                    "Keywords already in name or subtitle: {}",
                    audit.keyword_tokens_already_in_title.join(", ")
                ));
            }
            if audit.exact_phrase_fit.is_empty() && audit.validation_issue.is_none() {
                line("No approved research terms selected for phrase-fit review.".into());
            }
            for fit in &audit.exact_phrase_fit {
                line(format!(
                    "{}: {}{}",
                    fit.term,
                    fit.finding,
                    if fit.fields.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", fit.fields.join(", "))
                    }
                ));
            }
        }
        if let Some(s) = self.scoring {
            line(format!(
                "Weights: popularity {}, ease {}, relevance {}; momentum up to {} points; recent window {} days; minimum non-brand denominator {}.",
                s.popularity_weight,
                s.ease_weight,
                s.relevance_weight,
                s.momentum_points,
                s.entrant_days,
                s.minimum_non_brand_terms
            ));
        }
        for store in &self.storefronts {
            let scored = store
                .scored_terms
                .map_or_else(String::new, |count| format!(", {count} scored"));
            line(format!(
                "{} · {}/{} fresh terms, {} reused{scored}",
                store.storefront, store.fresh_terms, store.requested_terms, store.reused_terms
            ));
            if !store.issues.is_empty() {
                line(format!("Evidence issues: {}", store.issues.join(", ")));
            }
            for k in &store.keywords {
                let evidence = k.snapshot.as_ref().map_or_else(
                    || "no snapshot".into(),
                    |s| {
                        format!(
                            "{}; observed {}; provider time {}; snapshot {}",
                            s.freshness,
                            s.observed_at,
                            opt(s.data_at),
                            &s.snapshot_sha256[..12]
                        )
                    },
                );
                let leading = k
                    .top_apps
                    .iter()
                    .take(3)
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let score = k.decision.as_ref().map_or_else(String::new, |d| {
                    format!(
                        "; relevance {}; score {}; momentum adjusted {}; rank change {}; {}",
                        opt(d.relevance),
                        opt(d.base_score),
                        opt(d.momentum_adjusted_score),
                        d.rank_change.as_ref().map_or("unknown".into(), |r| r
                            .delta
                            .map_or_else(|| r.change.into(), |d| format!("{d:+}"))),
                        d.recommendation
                    )
                });
                line(format!(
                    "{}: popularity {}, difficulty {}, results {}, own position {}; {}{}{}",
                    k.term,
                    opt(k.popularity_estimate),
                    opt(k.difficulty_estimate),
                    opt(k.search_result_count),
                    opt(k.app_position),
                    evidence,
                    if leading.is_empty() {
                        String::new()
                    } else {
                        format!("; leading apps: {leading}")
                    },
                    score
                ));
            }
            for c in &store.competitors {
                let listing = c.listing.as_ref().map_or_else(|| format!("listing unknown ({})", c.listing_issue.unwrap_or("unavailable")), |l| format!("{}; rating {} from {} provider rating count ({}); price {}; release {}; listing observed {}{}, provider fetch time unknown", l.name, opt(l.rating), opt(l.provider_rating_count), c.rating_count_note, l.price_display.as_deref().unwrap_or("unknown"), opt(l.release_at), l.observed_at, if c.listing_reused { " (reused)" } else { "" }));
                line(format!(
                    "ASC {}: {listing}; top-20 {} / {} comparable ({} selected); non-brand top-20 {} / {} comparable ({} selected); {}",
                    c.id,
                    opt(c.top_20.top_20_placements),
                    c.top_20.comparable_top_20_terms,
                    c.top_20.selected_terms,
                    opt(c.non_brand_top_20.top_20_placements),
                    c.non_brand_top_20.comparable_top_20_terms,
                    c.non_brand_top_20.selected_terms,
                    c.recent_entrant_visibility
                ));
            }
            if !store.competitors.is_empty() {
                line("Unknown: written-review count, recency and 7/30-day velocity, monthly active users, revenue and brand/community dependence.".into());
            }
        }
        for pair in &self.storefront_comparisons {
            let comparable = pair
                .provider_estimate_delta
                .iter()
                .filter(|delta| delta.freshness == "both_fresh")
                .count();
            line(format!(
                "{} → {}: {comparable}/{} terms fresh in both storefronts. Compare market-specific estimates, not demand or rank.",
                pair.baseline,
                pair.compared,
                pair.provider_estimate_delta.len()
            ));
        }
    }

    fn write_markdown(&self, mut out: impl Write) -> io::Result<()> {
        writeln!(out, "# App Store research report\n")?;
        let mut result = Ok(());
        self.describe(|line| {
            if result.is_ok() {
                result = writeln!(out, "- {}", md(&line));
            }
        });
        result?;
        writeln!(out, "\n## Methodology\n")?;
        for method in self.methodology {
            writeln!(out, "- {method}")?;
        }
        for store in &self.storefronts {
            if store
                .keywords
                .iter()
                .all(|keyword| keyword.rankings.is_none())
            {
                continue;
            }
            writeln!(out, "\n## {} detailed rankings\n", store.storefront)?;
            for keyword in &store.keywords {
                if let Some(apps) = &keyword.rankings {
                    writeln!(out, "### {}\n", md(&keyword.term))?;
                    for app in apps {
                        writeln!(
                            out,
                            "{}. {} ({})",
                            app.position,
                            md(&app.name),
                            app.id.as_deref().unwrap_or("unknown ID")
                        )?;
                    }
                    writeln!(out)?;
                }
            }
        }
        Ok(())
    }
}
