use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

type Result<T, E = &'static str> = std::result::Result<T, E>;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Subcommand)]
enum Action {
    /// Score one candidate and project first-payment economics offline (see docs/research.md).
    #[command(after_help = EXAMPLE)]
    Evaluate {
        /// Local JSON file or - for stdin; no project or provider access.
        #[arg(long, value_name = "FILE|-")]
        input: PathBuf,
        /// Last included calendar day for dated evidence.
        #[arg(long, value_name = "YYYY-MM-DD")]
        as_of: String,
        /// Emit a single line of JSON instead of indented JSON.
        #[arg(long)]
        json: bool,
    },
}

pub(crate) fn run(args: Args) -> u8 {
    let Action::Evaluate { input, as_of, json } = args.action;
    let result =
        day(&as_of).and_then(|today| evaluate(crate::offline::input(&input)?, &as_of, today));
    let (code, report) = match result {
        Ok(value) => (0, value),
        Err(error) => (
            2,
            json!({"schema_version":1, "status":"INVALID_INPUT", "error":error}),
        ),
    };
    if crate::identity::emit(&report, json) == 0 {
        code
    } else {
        1
    }
}

// TOML's date-only parser validates Gregorian month lengths, including leap days.
fn day(value: &str) -> Result<u32> {
    const INVALID: &str = "Expected a calendar date in YYYY-MM-DD form.";
    if value.len() != 10 {
        return Err(INVALID);
    }
    let date = value
        .parse::<toml::value::Datetime>()
        .map_err(|_| INVALID)?
        .date
        .ok_or(INVALID)?;
    let y = u32::from(date.year).checked_sub(1).ok_or(INVALID)?;
    let leap = date.year.is_multiple_of(4)
        && (!date.year.is_multiple_of(100) || date.year.is_multiple_of(400));
    let offset =
        [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334][usize::from(date.month) - 1];
    Ok(365 * y + y / 4 - y / 100
        + y / 400
        + offset
        + u32::from(date.day)
        + u32::from(leap && date.month > 2))
}

fn age(today: u32, date: &str) -> Result<u32> {
    today
        .checked_sub(day(date)?)
        .ok_or("Evidence cannot be later than --as-of.")
}

fn text(value: &str) -> Result<()> {
    if value.is_empty()
        || value.trim() != value
        || value.len() > 512
        || value.chars().any(char::is_control)
    {
        return Err(
            "Expected a nonempty, trimmed label of at most 512 bytes without control characters.",
        );
    }
    Ok(())
}

fn key(value: &str) -> Result<String> {
    text(value)?;
    Ok(value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    keyword: String,
    storefront: String,
    search: Option<Search>,
    phrase_used: Option<Observation<bool>>,
    secondaries: Option<Vec<Search>>,
    revenue: Option<Vec<Revenue>>,
    reviews: Option<Vec<Review>>,
    demand: Option<Observation<Trend>>,
    launch_in_season: Option<bool>,
    target_net_roas: Option<f64>,
    monthly_fixed_cost: Option<f64>,
    #[serde(default)]
    channels: Vec<Channel>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    phrase: String,
    date: String,
    direct_in_top_10: u8,
}

impl Search {
    fn majority(&self, today: u32) -> Result<bool> {
        age(today, &self.date)?;
        if self.direct_in_top_10 > 10 {
            return Err("direct_in_top_10 must be 0 through 10.");
        }
        Ok(self.direct_in_top_10 > 5)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation<T> {
    date: String,
    source: String,
    value: T,
}

impl<T> Observation<T> {
    fn validate(&self, today: u32) -> Result<()> {
        age(today, &self.date)?;
        text(&self.source)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revenue {
    app_id: String,
    month: String,
    scope: String,
    #[serde(rename = "metric")]
    _metric: Metric,
    usd: Observation<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Metric {
    GrossRevenueEstimate,
    VerifiedMrr,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    app_id: String,
    review_id: String,
    date: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Trend {
    Rising,
    Sustained,
    Seasonal,
    Declining,
    Unverified,
}

fn paid_market(rows: &[Revenue], today: u32) -> Result<(u8, usize)> {
    let mut latest = BTreeMap::new();
    for row in rows {
        text(&row.app_id)?;
        text(&row.scope)?;
        row.usd.validate(today)?;
        money(row.usd.value)?;
        let month = day(&format!("{}-01", row.month))?;
        if month > day(&row.usd.date)? {
            return Err("Revenue month is later than the observation.");
        }
        // Never combine estimates and MRR, scopes or sources for the same app.
        let entry = latest.entry(&row.app_id).or_insert((month, row.usd.value));
        if month > entry.0 {
            *entry = (month, row.usd.value);
        } else if month == entry.0 {
            entry.1 = entry.1.min(row.usd.value);
        }
    }
    let qualifying = latest
        .values()
        .filter(|(_, amount)| *amount >= 10_000.0)
        .count();
    Ok((
        u8::from(!latest.is_empty()) + u8::from(qualifying >= 2),
        qualifying,
    ))
}

fn review_activity(rows: &[Review], today: u32) -> Result<(u8, Value)> {
    let mut seen = BTreeMap::new();
    let mut counts = BTreeMap::<_, [usize; 2]>::new();
    for row in rows {
        text(&row.app_id)?;
        text(&row.review_id)?;
        let days = age(today, &row.date)?;
        if let Some(previous) = seen.insert((&row.app_id, &row.review_id), days) {
            if previous != days {
                return Err("Conflicting dates for a written review.");
            }
            continue;
        }
        let count = counts.entry(&row.app_id).or_default();
        count[0] += usize::from(days < 30);
        count[1] += usize::from(days < 90);
    }
    let recent = counts.values().filter(|c| c[0] >= 3).count();
    let points = u8::from(counts.values().any(|c| c[1] > 0)) + u8::from(recent >= 2);
    Ok((points, json!(counts)))
}

fn evaluate(data: Input, as_of: &str, today: u32) -> Result<Value> {
    let primary = key(&data.keyword)?;
    if data.storefront.len() != 2 || !data.storefront.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err("Expected a two-letter storefront.");
    }
    let mut gaps = vec![];
    let mut search = 0;
    if let Some(row) = &data.search {
        if key(&row.phrase)? != primary {
            return Err("Primary search must match keyword.");
        }
        search += u8::from(row.majority(today)?);
    } else {
        gaps.push("search");
    }
    if let Some(row) = &data.phrase_used {
        row.validate(today)?;
        search += u8::from(row.value);
    } else {
        gaps.push("phrase_used");
    }
    let mut phrases = BTreeMap::new();
    if let Some(rows) = &data.secondaries {
        for row in rows {
            let phrase = key(&row.phrase)?;
            let majority = row.majority(today)?;
            if phrase == primary {
                continue;
            }
            let entry = phrases.entry(phrase).or_insert((&row.date, majority));
            if row.date > *entry.0 {
                *entry = (&row.date, majority);
            } else if row.date == *entry.0 {
                entry.1 &= majority;
            }
        }
    } else {
        gaps.push("secondaries");
    }
    let qualifying: Vec<_> = phrases
        .iter()
        .filter_map(|(phrase, (_, ok))| ok.then_some(phrase))
        .collect();
    let cluster = u8::from(!qualifying.is_empty()) + u8::from(qualifying.len() >= 3);
    let (paid, competitors) = paid_market(data.revenue.as_deref().unwrap_or_default(), today)?;
    if paid == 0 {
        gaps.push("revenue");
    }
    let (activity, counts) = review_activity(data.reviews.as_deref().unwrap_or_default(), today)?;
    if data.reviews.is_none() {
        gaps.push("reviews");
    }
    if data.launch_in_season.is_some()
        && !matches!(
            data.demand.as_ref().map(|d| &d.value),
            Some(Trend::Seasonal)
        )
    {
        return Err("launch_in_season applies only to SEASONAL demand.");
    }
    let demand = if let Some(row) = &data.demand {
        row.validate(today)?;
        match row.value {
            Trend::Rising | Trend::Sustained => 2,
            Trend::Seasonal => match data.launch_in_season {
                Some(true) => 2,
                Some(false) => 1,
                None => {
                    gaps.push("launch_in_season");
                    1
                }
            },
            Trend::Unverified => {
                gaps.push("demand_unverified");
                1
            }
            Trend::Declining => 0,
        }
    } else {
        gaps.push("demand");
        0
    };
    let score = search + cluster + paid + activity + demand;
    let confidence = match score {
        8.. => "HIGH",
        5.. => "MEDIUM",
        _ => "LOW",
    };
    let target = data.target_net_roas.unwrap_or(2.0);
    if !(2.0..=1e6).contains(&target) {
        return Err("target_net_roas must be between 2 and 1000000.");
    }
    if let Some(cost) = data.monthly_fixed_cost {
        money(cost)?;
    }
    if data.channels.len() > 128 {
        return Err("At most 128 channels per input.");
    }
    let mut channels = vec![];
    let mut seen = BTreeSet::new();
    let mut primary_ads = false;
    for channel in &data.channels {
        let name = key(&channel.name)?;
        if !seen.insert(name) {
            return Err("Duplicate channel name.");
        }
        if let Some(keyword) = &channel.apple_keyword {
            primary_ads |= key(keyword)? == primary;
        }
        channels.push(channel.project(today, target, data.monthly_fixed_cost)?);
    }
    let mut pricing_gaps = vec![];
    if !primary_ads {
        pricing_gaps.push("primary_apple_ads");
    }
    if data.monthly_fixed_cost.is_none() {
        pricing_gaps.push("monthly_fixed_cost");
    }
    if channels.is_empty() {
        pricing_gaps.push("channels");
    }
    Ok(json!({
        "schema_version":1, "cli_version":env!("CARGO_PKG_VERSION"), "status":"EVALUATED",
        "as_of":as_of,"keyword":data.keyword,"storefront":data.storefront,
        "signals":{"search_intent":search,"keyword_cluster":cluster,"paid_market":paid,"review_activity":activity,"current_demand":demand},
        "score":score,"confidence":confidence,"gaps":gaps,"qualifying_secondaries":qualifying,
        "competitors_at_threshold":competitors,"written_reviews_30d_90d":counts,
        "projection":{"payback":"first_payment","target_net_roas":target,"monthly_fixed_cost":data.monthly_fixed_cost,"gaps":pricing_gaps,"channels":channels}
    }))
}

const EXAMPLE: &str = r#"Example (one candidate; omit unavailable evidence, not observed zeros):
biner research evaluate --input - --as-of 2026-03-31 --json <<'JSON'
{
  "keyword":"job phrase","storefront":"US",
  "search":{"phrase":"job phrase","date":"2026-03-31","direct_in_top_10":6},
  "phrase_used":{"date":"2026-03-31","source":"autocomplete","value":true},
  "secondaries":[{"phrase":"related phrase","date":"2026-03-31","direct_in_top_10":7}],
  "revenue":[{"app_id":"a","month":"2026-02","scope":"worldwide","metric":"gross_revenue_estimate","usd":{"source":"estimate","date":"2026-03-31","value":10000}}],
  "reviews":[{"app_id":"a","review_id":"r","date":"2026-03-30"}],
  "demand":{"date":"2026-03-31","source":"90d vs 12mo","value":"SUSTAINED"},
  "monthly_fixed_cost":30,
  "channels":[{"name":"Apple Ads","apple_keyword":"job phrase",
    "ad_tax":{"date":"2026-03-31","source":"invoice","value":0.1},
    "base":{"price":20,"included_tax":0,"refunds":0,"payout_fees":0,"install_to_paid":0.1,
      "variable_cost":0.1,"tap_to_install":0.5,"cpt":{"date":"2026-03-31","source":"benchmark","value":0.25}}}]
}
JSON
Supply only dated same-job evidence from the stated storefront. Rates are fractions.
Projections are not approvals; see docs/research.md for optional fields and limits."#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Channel {
    name: String,
    apple_keyword: Option<String>,
    ad_tax: Option<Observation<f64>>,
    #[serde(default)]
    verified_tax_credit: bool,
    monthly_spend_cap: Option<f64>,
    downside: Option<Scenario>,
    base: Option<Scenario>,
    upside: Option<Scenario>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    price: f64,
    included_tax: f64,
    refunds: f64,
    payout_fees: f64,
    install_to_paid: f64,
    variable_cost: f64,
    #[serde(default)]
    verified_small_business: bool,
    reported_cpi: Option<Observation<f64>>,
    cpt: Option<Observation<f64>>,
    tap_to_install: Option<f64>,
    cpm: Option<Observation<f64>>,
    ctr: Option<f64>,
    click_to_install: Option<f64>,
}

fn money(value: f64) -> Result<()> {
    if !(0.0..=1e12).contains(&value) {
        return Err("Amounts must be between zero and 1e12.");
    }
    Ok(())
}

fn rate(value: f64) -> Result<()> {
    if !(0.0..=1.0).contains(&value) {
        return Err("Rates must be fractions between zero and one.");
    }
    Ok(())
}

impl Channel {
    fn project(&self, today: u32, target: f64, fixed: Option<f64>) -> Result<Value> {
        let mut gaps = vec![];
        let tax = if let Some(row) = &self.ad_tax {
            row.validate(today)?;
            rate(row.value)?;
            Some(if self.verified_tax_credit {
                0.0
            } else {
                row.value
            })
        } else {
            if self.verified_tax_credit {
                return Err("Tax credit requires invoice tax evidence.");
            }
            gaps.push("ad_tax");
            None
        };
        if let Some(cap) = self.monthly_spend_cap {
            money(cap)?;
        } else {
            gaps.push("monthly_spend_cap");
        }
        let mut scenarios = serde_json::Map::new();
        for (name, input) in [
            ("downside", &self.downside),
            ("base", &self.base),
            ("upside", &self.upside),
        ] {
            let Some(input) = input else {
                gaps.push(name);
                continue;
            };
            let scenario = input.project(
                today,
                target,
                tax,
                self.apple_keyword.is_some(),
                if name == "base" { fixed } else { None },
                self.monthly_spend_cap,
            )?;
            scenarios.insert(name.into(), scenario);
        }
        Ok(
            json!({"name":self.name,"apple_keyword":self.apple_keyword,"net_ad_tax_rate":tax,
            "gaps":gaps,"scenarios":scenarios}),
        )
    }
}

impl Scenario {
    fn platform_cpi(&self, today: u32, apple: bool) -> Result<Option<f64>> {
        for cost in [&self.reported_cpi, &self.cpt, &self.cpm]
            .into_iter()
            .flatten()
        {
            cost.validate(today)?;
            if !(1e-12..=1e12).contains(&cost.value) {
                return Err("Paid CPI, CPM and CPT must be positive (1e-12 to 1e12).");
            }
        }
        for value in [self.tap_to_install, self.ctr, self.click_to_install]
            .into_iter()
            .flatten()
        {
            if !(1e-12..=1.0).contains(&value) {
                return Err("Funnel denominators must be fractions from 1e-12 to 1.");
            }
        }
        if apple {
            if self.cpm.is_some()
                || self.reported_cpi.is_some()
                || self.ctr.is_some()
                || self.click_to_install.is_some()
            {
                return Err(
                    "Apple Ads uses CPT and tap_to_install, not reported CPI or CPM inputs.",
                );
            }
            return Ok(self
                .cpt
                .as_ref()
                .zip(self.tap_to_install)
                .map(|(cpt, rate)| cpt.value / rate));
        }
        if self.tap_to_install.is_some() || self.cpt.is_some() {
            return Err("CPT inputs require apple_keyword.");
        }
        if let Some(cost) = &self.reported_cpi {
            if self.cpm.is_some() || self.ctr.is_some() || self.click_to_install.is_some() {
                return Err("Choose reported_cpi or CPM inputs, not both.");
            }
            return Ok(Some(cost.value));
        }
        Ok(self
            .cpm
            .as_ref()
            .zip(self.ctr)
            .zip(self.click_to_install)
            .map(|((cpm, ctr), rate)| cpm.value / (1000.0 * ctr * rate)))
    }

    fn project(
        &self,
        today: u32,
        target: f64,
        tax: Option<f64>,
        apple: bool,
        fixed: Option<f64>,
        cap: Option<f64>,
    ) -> Result<Value> {
        for value in [
            self.price,
            self.included_tax,
            self.refunds,
            self.payout_fees,
            self.variable_cost,
        ] {
            money(value)?;
        }
        if self.price <= self.included_tax {
            return Err("Price excluding included tax must be positive.");
        }
        rate(self.install_to_paid)?;
        let platform = self.platform_cpi(today, apple)?;
        let effective = platform.zip(tax).map(|(cost, tax)| cost * (1.0 + tax));
        let net = |commission: f64| {
            (self.price - self.included_tax) * (1.0 - commission) - self.refunds - self.payout_fees
        };
        let commission = if self.verified_small_business {
            0.15
        } else {
            0.30
        };
        let proceeds = net(commission);
        let contribution = self.install_to_paid * proceeds - self.variable_cost;
        let roas = effective.map(|cost| contribution / cost);
        let break_even_cpt = self
            .tap_to_install
            .zip(tax)
            .map(|(rate, tax)| contribution * rate / (1.0 + tax));
        let max_cpt = break_even_cpt.map(|cost| cost / target);
        let fit = apple.then(|| match max_cpt.zip(self.cpt.as_ref()) {
            Some((limit, cost)) if limit >= cost.value => "ASA_FIT",
            Some(_) => "ASA_UNFIT",
            None => "ASA_UNVERIFIED",
        });
        let mut gaps = vec![];
        if apple && self.tap_to_install.is_none() {
            gaps.push("tap_to_install");
        }
        if apple && self.cpt.is_none() {
            gaps.push("cpt");
        }
        if !apple && platform.is_none() {
            gaps.push("reported_cpi_or_complete_cpm_funnel");
        }
        Ok(json!({
            "gaps":gaps, "commission":commission,"net_proceeds_per_payer":proceeds,
            "net_proceeds_at_15_percent":net(0.15),"net_proceeds_at_30_percent":net(0.30),
            "contribution_per_install":contribution,"break_even_cpi":contribution,
            "max_effective_cpi":contribution/target,"platform_cpi":platform,"effective_cpi":effective,
            "break_even_cpt":break_even_cpt,"max_affordable_cpt":max_cpt,"apple_ads_fit":fit,
            "net_roas":roas,"meets_target":roas.map(|value|value>=target),
            "below_break_even":roas.map(|value|value<1.0),
            "fixed_cost_coverage":fixed.zip(effective).map(|(cost,cpi)|coverage(cost,cpi,contribution,self.install_to_paid,cap))
        }))
    }
}

fn coverage(fixed: f64, cpi: f64, contribution: f64, conversion: f64, cap: Option<f64>) -> Value {
    let margin = contribution - cpi;
    if fixed > 0.0 && margin <= 0.0 {
        return json!({"reachable":false});
    }
    let installs = if fixed == 0.0 {
        0.0
    } else {
        (fixed / margin).ceil()
    };
    let spend = installs * cpi;
    if !spend.is_finite() || installs > 9_007_199_254_740_991.0 {
        return json!({"reachable":true,"gap":"volume_out_of_range"});
    }
    json!({"reachable":true,"monthly_installs":installs as u64,"expected_payers":installs*conversion,
       "effective_spend":spend,"within_cap":cap.map(|limit|spend<=limit)})
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODAY: &str = "2026-03-31";

    fn example() -> Value {
        let input = EXAMPLE
            .split_once("<<'JSON'\n")
            .unwrap()
            .1
            .split_once("\nJSON\n")
            .unwrap()
            .0;
        serde_json::from_str(input).unwrap()
    }

    fn score(input: Value) -> Result<Value> {
        let data = serde_json::from_value(input).map_err(|_| "schema")?;
        evaluate(data, TODAY, day(TODAY)?)
    }

    #[test]
    fn missing_data_is_not_observed_absence_or_unverified_class() {
        let mut input = json!({"keyword":"job","storefront":"us"});
        let empty = score(input.clone()).unwrap();
        assert_eq!(empty["score"], 0);
        assert_eq!(empty["confidence"], "LOW");
        assert_eq!(
            empty["gaps"],
            json!([
                "search",
                "phrase_used",
                "secondaries",
                "revenue",
                "reviews",
                "demand"
            ])
        );
        input["reviews"] = json!([]);
        input["demand"] = json!({"source":"comparison","date":TODAY,"value":"UNVERIFIED"});
        let result = score(input.clone()).unwrap();
        assert_eq!(result["score"], 1);
        assert_eq!(
            result["gaps"],
            json!([
                "search",
                "phrase_used",
                "secondaries",
                "revenue",
                "demand_unverified"
            ])
        );
        input["demand"]["value"] = json!("SEASONAL");
        input["launch_in_season"] = json!(false);
        assert_eq!(score(input.clone()).unwrap()["score"], 1);
        input["launch_in_season"] = json!(true);
        assert_eq!(score(input).unwrap()["score"], 2);
    }

    #[test]
    fn search_cluster_market_and_confidence_thresholds() {
        let mut input = example();
        let result = score(input.clone()).unwrap();
        assert_eq!(result["score"], 7);
        assert_eq!(result["confidence"], "MEDIUM");
        let rows = input["secondaries"].as_array_mut().unwrap();
        for phrase in ["Job Phrase", "ReLated  phrase", "second", "third"] {
            rows.push(json!({"phrase":phrase,"date":TODAY,"direct_in_top_10":6}));
        }
        let high = score(input.clone()).unwrap();
        assert_eq!(high["score"], 8);
        assert_eq!(high["confidence"], "HIGH");
        assert_eq!(
            high["qualifying_secondaries"],
            json!(["related phrase", "second", "third"])
        );
        let mut second = input["revenue"][0].clone();
        let rows = input["revenue"].as_array_mut().unwrap();
        rows.push(second.clone());
        second["app_id"] = json!("b");
        rows.push(second);
        assert_eq!(score(input.clone()).unwrap()["signals"]["paid_market"], 2);
        input["revenue"][2]["usd"]["value"] = json!(9999.99);
        input["search"]["direct_in_top_10"] = json!(5);
        input["demand"]["value"] = json!("DECLINING");
        let medium = score(input.clone()).unwrap();
        assert_eq!(medium["signals"]["paid_market"], 1);
        assert_eq!(medium["score"], 5);
        assert_eq!(medium["confidence"], "MEDIUM");
        input["phrase_used"]["value"] = json!(false);
        assert_eq!(score(input).unwrap()["confidence"], "LOW");
    }

    #[test]
    fn reviews_include_today_and_previous_29_or_89_days_once() {
        let mut input = example();
        let mut reviews = vec![];
        for app in ["a", "b"] {
            for id in ["1", "2", "3", "3"] {
                reviews.push(json!({"app_id":app,"review_id":id,"date":"2026-03-02"}));
            }
        }
        input["reviews"] = json!(reviews);
        assert_eq!(
            score(input.clone()).unwrap()["signals"]["review_activity"],
            2
        );
        input["reviews"][0]["date"] = json!("2026-03-01");
        let result = score(input.clone()).unwrap();
        assert_eq!(result["signals"]["review_activity"], 1);
        assert_eq!(result["written_reviews_30d_90d"]["a"], json!([2, 3]));
        input["reviews"] = json!([{"app_id":"a","review_id":"1","date":"2026-01-01"}]);
        assert_eq!(
            score(input.clone()).unwrap()["signals"]["review_activity"],
            1
        );
        input["reviews"][0]["date"] = json!("2025-12-31");
        assert_eq!(score(input).unwrap()["signals"]["review_activity"], 0);
        assert_eq!(age(day("2024-03-01").unwrap(), "2024-02-28"), Ok(2));
    }

    #[test]
    fn malformed_and_future_inputs_do_not_score() {
        for (path, bad) in [
            ("/reviews/0/date", json!("2026-02-29")),
            ("/reviews/0/date", json!("2026-04-01")),
            ("/search/direct_in_top_10", json!(11)),
            ("/revenue/0/month", json!("2026-04")),
            ("/channels/0/base/tap_to_install", json!(0)),
            ("/channels/0/base/install_to_paid", json!(1.1)),
            ("/channels/0/base/variable_cost", json!(-0.01)),
            ("/channels/0/base/cpt/source", json!("")),
        ] {
            let mut input = example();
            *input.pointer_mut(path).unwrap() = bad;
            assert!(score(input).is_err(), "{path}");
        }
        let mut input = example();
        input["target_net_roas"] = json!(1.99);
        assert!(score(input).is_err());
        assert!(score(json!({"keyword":"k","storefront":"us","ratings":20000})).is_err());
    }

    #[test]
    fn first_payment_tax_cpt_and_monthly_coverage() {
        let mut input = example();
        input["monthly_fixed_cost"] = json!(11);
        let channel = &mut input["channels"][0];
        channel["monthly_spend_cap"] = json!(10);
        channel["ad_tax"]["value"] = json!(0.25);
        let base = &mut channel["base"];
        base["price"] = json!(22);
        base["included_tax"] = json!(2);
        base["refunds"] = json!(1);
        base["payout_fees"] = json!(1);
        base["install_to_paid"] = json!(0.25);
        base["variable_cost"] = json!(0.5);
        base["cpt"]["value"] = json!(0.5);
        let report = score(input.clone()).unwrap();
        let result = &report["projection"]["channels"][0]["scenarios"]["base"];
        assert_eq!(result["net_proceeds_per_payer"], 12.0);
        assert_eq!(result["break_even_cpi"], 2.5);
        assert_eq!(result["break_even_cpt"], 1.0);
        assert_eq!(result["max_affordable_cpt"], 0.5);
        assert_eq!(result["apple_ads_fit"], "ASA_FIT");
        assert_eq!(result["net_roas"], 2.0);
        assert_eq!(result["fixed_cost_coverage"]["monthly_installs"], 9);
        assert_eq!(result["fixed_cost_coverage"]["effective_spend"], 11.25);
        assert_eq!(result["fixed_cost_coverage"]["within_cap"], false);
        input["channels"][0]["base"]["cpt"]["value"] = json!(1.0);
        let report = score(input.clone()).unwrap();
        let result = &report["projection"]["channels"][0]["scenarios"]["base"];
        assert_eq!(result["apple_ads_fit"], "ASA_UNFIT");
        assert_eq!(result["fixed_cost_coverage"]["reachable"], false);
        input["channels"][0]["base"]["cpt"] = Value::Null;
        let report = score(input).unwrap();
        let result = &report["projection"]["channels"][0]["scenarios"]["base"];
        assert_eq!(result["apple_ads_fit"], "ASA_UNVERIFIED");
        assert_eq!(result["max_affordable_cpt"], 0.5);
        assert!(result["net_roas"].is_null());
        assert!(result["meets_target"].is_null());
    }

    #[test]
    fn cpm_and_reported_cpi_omit_unknown_invoice_tax() {
        let mut input = example();
        let channel = &mut input["channels"][0];
        channel["apple_keyword"] = Value::Null;
        channel["ad_tax"] = Value::Null;
        let base = &mut channel["base"];
        base["tap_to_install"] = Value::Null;
        base["cpt"] = Value::Null;
        base["verified_small_business"] = json!(true);
        base["cpm"] = json!({"source":"benchmark","date":TODAY,"value":10});
        base["ctr"] = json!(0.02);
        base["click_to_install"] = json!(0.25);
        let report = score(input.clone()).unwrap();
        let result = &report["projection"]["channels"][0]["scenarios"]["base"];
        assert_eq!(result["platform_cpi"], 2.0);
        assert_eq!(result["net_proceeds_per_payer"], 17.0);
        assert!(result["effective_cpi"].is_null());
        let channel = &mut input["channels"][0];
        channel["verified_tax_credit"] = json!(true);
        channel["ad_tax"] = json!({"source":"invoice","date":TODAY,"value":0.1});
        let mut downside = channel["base"].clone();
        for field in ["ctr", "click_to_install", "cpm"] {
            downside[field] = Value::Null;
        }
        downside["reported_cpi"] = json!({"source":"report","date":TODAY,"value":3});
        channel["downside"] = downside;
        let report = score(input).unwrap();
        let result = &report["projection"]["channels"][0]["scenarios"]["downside"];
        assert_eq!(result["effective_cpi"], 3.0);
        assert_eq!(result["below_break_even"], true);
    }
}
