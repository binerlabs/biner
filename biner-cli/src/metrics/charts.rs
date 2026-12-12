//! rc v1.0.1 internal/{cli,api}/charts.go passes each --filter key=value as a
//! query parameter (first '=' only). The REST v2 charts-and-metrics schema
//! defines `filters` as JSON; using --filter app=... alone is not equivalent.
use super::{Amount, DAY, Metric, Window, empty, invalid, scope};
use crate::{
    config::AutomationProject,
    operation::{self, Deadline, Failed, Outcome},
    providers::revenuecat,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const CHARTS: [&str; 7] = [
    "trials",
    "trials_new",
    "actives",
    "actives_new",
    "revenue",
    "trial_conversion_rate",
    "conversion_to_paying",
];
const DELAY: &str =
    "Only complete daily chart points. Missing days excluded; store corrections can arrive later.";

pub(super) fn collect(p: &AutomationProject, w: &Window, d: Deadline) -> Outcome<Vec<Metric>> {
    // The same project/app reads as inspect, independent of ASC product access and SDK readiness.
    let app = revenuecat::binding(p, d)?;
    let mut metrics = vec![];
    for chart in CHARTS {
        let result = query(chart, &app, w, |args| revenuecat::read(p, args, d));
        match result {
            Ok(mut points) => metrics.append(&mut points),
            Err(e) => metrics.push(
                Metric::new(
                    chart,
                    "RevenueCat chart for the verified App Store app.",
                    "unavailable",
                    DELAY,
                )
                .finish(Err(e)),
            ),
        }
    }
    Ok(metrics)
}

fn unsupported() -> Failed {
    Failed::blocked(
        "unsupported_capability",
        "Check RevenueCat Charts access and daily resolution, exact App filter, measure labels and selectors for this chart.",
    )
}

fn query(
    chart: &'static str,
    app: &str,
    w: &Window,
    mut read: impl FnMut(&[&str]) -> Outcome<Value>,
) -> Outcome<Vec<Metric>> {
    let options = read(&["charts", "options", chart])?;
    if options["object"] != "chart_options"
        || !options["resolutions"].as_array().is_some_and(|list| {
            list.iter()
                .any(|v| v["id"] == "0" && v["display_name"] == "day")
        })
    {
        return Err(unsupported());
    }
    let mut filters = options["filters"]
        .as_array()
        .ok_or_else(unsupported)?
        .iter()
        .filter(|f| f["display_name"] == "App" && f["object"] == "chart_filter_option");
    let filter = filters.next().ok_or_else(unsupported)?;
    let key = filter["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(unsupported)?;
    if filters.next().is_some()
        || filter["options"]
            .as_array()
            .ok_or_else(unsupported)?
            .iter()
            .filter(|v| v["id"] == app)
            .count()
            != 1
    {
        return Err(scope());
    }
    let filter = format!("filters={}", json!([{"name":key,"values":[app]}]));
    let from = format!("start_date={}", w.start);
    let to = format!("end_date={}", w.dates.last().ok_or_else(invalid)?);
    let mut args = vec![
        "charts",
        "show",
        chart,
        "--filter",
        &filter,
        "--filter",
        "resolution=0",
        "--filter",
        &from,
        "--filter",
        &to,
    ];
    let selector = match chart {
        "revenue" => Some(("revenue_type", "revenue")),
        "conversion_to_paying" => Some(("conversion_timeframe", "7_days")),
        _ => None,
    };
    let selected;
    if let Some((key, value)) = selector {
        if !options["user_selectors"][key]["options"]
            .as_array()
            .is_some_and(|list| list.iter().any(|v| v["id"] == value))
        {
            return Err(unsupported());
        }
        selected = format!("selectors={}", json!({(key):value}));
        args.extend(["--filter", &selected]);
    }
    let data = read(&args)?;
    if data["object"] != "chart_data"
        || data["resolution"] != "day"
        || !data["unsupported_params"].is_null()
        || !(data["segments"].is_null() || data["segments"].as_array().is_some_and(Vec::is_empty))
        || selector.is_some_and(|(key, value)| data["user_selectors"][key] != value)
    {
        return Err(unsupported());
    }
    parse(chart, &data, w)
}

// CLI emits float64 as JSON numbers. Accept only its bounded decimal form;
// all subsequent sums use integer minor fractions, never binary floating point.
const SCALE: i128 = 100_000_000;
fn fixed(v: &Value) -> Outcome<i128> {
    let s = v.as_number().ok_or_else(invalid)?.to_string();
    let unsigned = s.strip_prefix('-').unwrap_or(&s);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if fraction.len() > 8
        || whole.len() + fraction.trim_end_matches('0').len() > 15
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let major = whole.parse::<i128>().map_err(|_| invalid())?;
    let minor = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<i128>().map_err(|_| invalid())? * 10_i128.pow(8 - fraction.len() as u32)
    };
    Ok((major * SCALE + minor) * if s.starts_with('-') { -1 } else { 1 })
}

fn decimal(total: i128) -> String {
    let abs = total.abs();
    let sign = if total < 0 { "-" } else { "" };
    format!("{sign}{}.{:08}", abs / SCALE, abs % SCALE)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .into()
}

struct Series<'a> {
    measures: &'a [Value],
    rows: BTreeMap<(u64, usize), Option<&'a Value>>,
    computed: Option<u64>,
}

impl<'a> Series<'a> {
    fn read(data: &'a Value, w: &Window) -> Outcome<Self> {
        let measures = data["measures"].as_array().ok_or_else(unsupported)?;
        let computed = match &data["last_computed_at"] {
            Value::Null => None,
            v => Some(v.as_u64().ok_or_else(invalid)? / 1000),
        };
        if computed.is_some_and(|t| t > operation::now().saturating_add(300)) {
            return Err(invalid());
        }
        let mut rows = BTreeMap::new();
        let points = data["values"].as_array().ok_or_else(empty)?;
        if points.len() > 10_000 || measures.len() > 64 {
            return Err(invalid());
        }
        for point in points {
            let t = point["cohort"].as_u64().ok_or_else(invalid)?;
            let index = point["measure"].as_u64().ok_or_else(invalid)? as usize;
            if !t.is_multiple_of(DAY) || index >= measures.len() {
                return Err(invalid());
            }
            if !(w.first_unix..w.end_unix).contains(&t) {
                continue;
            }
            let incomplete = point["incomplete"].as_bool().ok_or_else(invalid)?;
            let value = (!incomplete
                && !point["value"].is_null()
                && computed.is_none_or(|at| at >= t + DAY))
            .then_some(&point["value"]);
            if rows.insert((t, index), value).is_some() {
                return Err(invalid());
            }
        }
        Ok(Self {
            measures,
            rows,
            computed,
        })
    }

    fn index(&self, labels: &[&str], unit: &str) -> Outcome<usize> {
        let mut candidates = self.measures.iter().enumerate().filter(|(_, m)| {
            m["unit"] == unit
                && m["display_name"]
                    .as_str()
                    .is_some_and(|name| labels.iter().any(|l| name.eq_ignore_ascii_case(l)))
        });
        let (i, _) = candidates.next().ok_or_else(unsupported)?;
        if candidates.next().is_some() {
            return Err(unsupported());
        }
        Ok(i)
    }

    fn total(
        &self,
        w: &Window,
        m: &mut Metric,
        labels: &[&str],
        denominator: Option<&str>,
    ) -> Outcome<Amount> {
        let money = m.currency.is_some();
        let index = self.index(labels, if money { "$" } else { "#" })?;
        let base = denominator
            .map(|label| self.index(&[label], "#"))
            .transpose()?;
        let snapshot = matches!(m.metric, "trials" | "actives");
        let mut sum = 0;
        let mut n = 0;
        for (i, day) in w.dates.iter().enumerate() {
            let t = w.first_unix + i as u64 * DAY;
            let Some(Some(value)) = self.rows.get(&(t, index)) else {
                continue;
            };
            let amount = fixed(value)?;
            if !money && (amount < 0 || amount % SCALE != 0) {
                return Err(invalid());
            }
            if let Some(base) = base {
                let Some(Some(den)) = self.rows.get(&(t, base)) else {
                    continue;
                };
                let count = fixed(den)?;
                if count < amount || count % SCALE != 0 {
                    return Err(invalid());
                }
                if m.metric == "conversion_to_paying"
                    && t + 8 * DAY > self.computed.unwrap_or(w.end_unix).min(w.end_unix)
                {
                    continue;
                }
                n += count / SCALE;
            }
            sum = if snapshot { amount } else { sum + amount };
            m.available_dates.push(day.clone());
        }
        if m.available_dates.is_empty() {
            return Err(empty());
        }
        if money {
            return Ok(Amount::Decimal(decimal(sum)));
        }
        let count = (sum / SCALE) as i64;
        if base.is_none() {
            return Ok(Amount::Count(count));
        }
        if n == 0 {
            return Err(Failed::blocked(
                "empty_cohort",
                "No eligible denominator. Do not treat an undefined conversion as zero.",
            ));
        }
        Ok(Amount::Conversion {
            numerator: count as u64,
            denominator: n as u64,
            ratio: count as f64 / n as f64,
        })
    }
}

fn parse(chart: &'static str, data: &Value, w: &Window) -> Outcome<Vec<Metric>> {
    let series = Series::read(data, w)?;
    let mut metrics = vec![];
    let mut add =
        |name, definition, labels: &[&str], denominator: Option<&str>, currency: Option<String>| {
            let unit = if denominator.is_some() {
                "ratio"
            } else if currency.is_some() {
                "amount"
            } else {
                "count"
            };
            let mut metric = Metric::new(name, definition, unit, DELAY);
            metric.computed_at_unix = series.computed;
            metric.currency = currency;
            let result = series.total(w, &mut metric, labels, denominator);
            metrics.push(metric.finish(result));
        };
    match chart {
        "trials" => add(
            chart,
            "Active free trials at the end of the last available day; not paid purchases.",
            &["Active Trials"],
            None,
            None,
        ),
        "trials_new" => add(
            chart,
            "Free trial starts including repeat trials; not payments.",
            &["New Trials"],
            None,
            None,
        ),
        "actives" => add(
            chart,
            "Active paid subscriptions at the end of the last available day.",
            &["Active Subscriptions"],
            None,
            None,
        ),
        "actives_new" => {
            for (key, label) in [
                ("paid_trial_conversions", "Trial Conversions"),
                ("paid_intro_offers", "Intro Offers"),
                ("direct_subscriptions", "Direct Subscriptions"),
                ("paid_product_changes", "Product Changes"),
                ("resubscriptions", "Resubscriptions"),
            ] {
                add(key, label, &[label], None, None);
            }
        }
        "revenue" => {
            let currency = data["yaxis_currency"]
                .as_str()
                .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase()))
                .ok_or_else(unsupported)?;
            add(
                chart,
                "Revenue after refunds and downward adjustments, before taxes and commission; not proceeds or recognized revenue.",
                &["Revenue"],
                None,
                Some(currency.to_owned()),
            );
        }
        "trial_conversion_rate" => {
            add(
                chart,
                "Paid conversions divided by trial starts in the same complete trial-start cohorts.",
                &["Conversions"],
                Some("Trial Starts"),
                None,
            );
            add(
                "expired_trials",
                "Trials that expired without converting; not paid subscriptions or cancellation events.",
                &["Expirations"],
                None,
                None,
            );
        }
        "conversion_to_paying" => add(
            chart,
            "Paying customers net of first purchase refunds divided by new customers, same mature first-seen/purchase cohorts and 7-day timeframe.",
            &["Paying Customers"],
            Some("New Customers"),
            None,
        ),
        _ => return Err(unsupported()),
    }
    Ok(metrics)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sanitized chart wire shapes: rc v1.0.1 internal/api/testdata/v2/
    // projects_PROJ_charts_mrr{,_options}.json. Labels from the chart definitions.
    fn options() -> Value {
        json!({"object":"chart_options","resolutions":[{"id":"0","display_name":"day"}],
            "filters":[{"object":"chart_filter_option","id":"app","display_name":"App","options":[{"id":"app_x"}]}]})
    }

    fn point(day: u64, measure: u32, value: u32) -> Value {
        json!({"cohort":day,"incomplete":false,"measure":measure,"value":value})
    }

    #[test]
    fn scopes_by_app_and_uses_the_latest_trial_snapshot_not_sum() {
        let w = Window::new(1_709_251_200, 7).unwrap();
        let mut calls = 0;
        let result = query("trials","app_x",&w,|args| {
            calls += 1;
            if calls == 1 {
                assert_eq!(args,["charts","options","trials"]);
                return Ok(options());
            }
            assert_eq!(args,["charts","show","trials","--filter",r#"filters=[{"name":"app","values":["app_x"]}]"#,"--filter","resolution=0","--filter","start_date=2024-02-23","--filter","end_date=2024-02-29"]);
            Ok(json!({"object":"chart_data","resolution":"day","measures":[{"unit":"#","display_name":"Active Trials"}],
                  "values":[point(w.end_unix - DAY,0,1),point(w.first_unix,0,3),point(w.end_unix,0,7)]}))
        }).unwrap();
        assert!(matches!(result[0].value, Some(Amount::Count(1))));
        assert_eq!(result[0].available_dates, ["2024-02-23", "2024-02-29"]);
        assert!(
            query("trials", "other", &w, |args| {
                assert_eq!(args[1], "options");
                Ok(options())
            })
            .is_err()
        );
    }

    #[test]
    fn conversion_requires_same_complete_cohorts_and_positive_denominator() {
        let w = Window::new(1_709_251_200, 7).unwrap();
        let start = w.first_unix;
        let mut data = json!({"measures":[{"unit":"#","display_name":"Conversions"},{"unit":"#","display_name":"Trial Starts"}],
            "values":[point(start,0,1),point(start+DAY,1,4)]});
        let conversion = |data: &Value| {
            parse("trial_conversion_rate", data, &w)
                .unwrap()
                .remove(0)
                .value
        };
        assert!(conversion(&data).is_none());
        data["values"] = json!([point(start, 0, 0), point(start, 1, 0)]);
        assert!(conversion(&data).is_none());
        data["values"] = json!([
            point(start, 0, 1),
            point(start, 1, 2),
            point(start + DAY, 0, 2),
            point(start + DAY, 1, 8)
        ]);
        assert!(matches!(
            conversion(&data),
            Some(Amount::Conversion {
                numerator: 3,
                denominator: 10,
                ..
            })
        ));
        data["values"][3]["incomplete"] = json!(true);
        assert!(matches!(
            conversion(&data),
            Some(Amount::Conversion {
                numerator: 1,
                denominator: 2,
                ..
            })
        ));
    }

    #[test]
    fn decimals_are_exact_and_currency_is_never_inferred() {
        let w = Window::new(1_709_251_200, 7).unwrap();
        let mut data = json!({"measures":[{"unit":"$","display_name":"Revenue"}],"values":[point(w.first_unix,0,0),point(w.first_unix+DAY,0,0)]});
        data["values"][0]["value"] = json!(0.1);
        data["values"][1]["value"] = json!(0.2);
        assert!(parse("revenue", &data, &w).is_err());
        for currency in ["EUR", "USD"] {
            data["yaxis_currency"] = json!(currency);
            let result = parse("revenue", &data, &w).unwrap();
            assert_eq!(result[0].currency.as_deref(), Some(currency));
            assert!(matches!(&result[0].value,Some(Amount::Decimal(v)) if v == "0.3"));
        }
        data["values"][1]["cohort"] = json!(w.first_unix);
        assert!(parse("revenue", &data, &w).is_err());
    }
}
