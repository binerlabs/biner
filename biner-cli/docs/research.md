# Offline research evaluation (0.21.0+)

Optional in Steps 01 and 03, before an app or project exists. One JSON object per candidate and research storefront. No sign-in, provider call, write, ranking decision, approval or spending authority. `aso --opportunities` uses a different rubric.

```sh
biner research evaluate --input - --as-of 2026-03-31 --json <<'JSON'
{
  "keyword":"job phrase", "storefront":"US",
  "search":{"phrase":"job phrase","date":"2026-03-31","direct_in_top_10":6},
  "phrase_used":{"date":"2026-03-31","source":"autocomplete","value":true},
  "secondaries":[{"phrase":"related phrase","date":"2026-03-31","direct_in_top_10":8}],
  "revenue":[{"app_id":"a","month":"2026-02","scope":"worldwide","metric":"gross_revenue_estimate","usd":{"date":"2026-03-31","source":"estimate","value":10000}}],
  "reviews":[{"app_id":"a","review_id":"r1","date":"2026-03-30"}],
  "demand":{"date":"2026-03-31","source":"90d vs 12mo comparison","value":"SUSTAINED"},
  "target_net_roas":2,"monthly_fixed_cost":30,
  "channels":[{"name":"Apple Ads primary","apple_keyword":"job phrase","monthly_spend_cap":50,
    "ad_tax":{"date":"2026-03-31","source":"invoice","value":0.1},
    "base":{"price":20,"included_tax":0,"refunds":0,"payout_fees":0,"install_to_paid":0.1,
      "variable_cost":0.1,"tap_to_install":0.5,"cpt":{"date":"2026-03-31","source":"benchmark","value":0.25}}}]
}
JSON
biner research evaluate --input "$PRIVATE_DIR/candidate.json" --as-of 2026-03-31 --json
```

## Evidence contract

Only `keyword` and two-letter `storefront` are required at the root. Omit unavailable fields or whole observations, not measured zeros. Dates are calendar days through `--as-of`. An observation is `{date,source,value}`; use short ledger references, not private data or review text. Keep citations, search results, ratings, themes, limitations, dates and assumptions in the existing ledger. Supply only checked, current evidence; the tool cannot verify provenance, freshness outside the review windows, same-job intent, independence, geographic scope or brand exclusions.

- `search` and each `secondaries` entry describe ten App Store results for a relevant generic phrase. A direct majority (6–10) and independent `phrase_used` evidence (boolean observation) each earn one search point. One or two additional majority phrases earn one cluster point; three or more earn two. Case and whitespace variants count once, excluding the primary. Latest snapshot wins; ties require agreement on majority.
- `revenue` accepts direct competitors only, with stable string IDs, latest available `month` (`YYYY-MM`), scope, `gross_revenue_estimate` or `verified_mrr`, and monthly USD observation. Two distinct apps at or above $10,000 each earn two points; any lesser nonempty evidence earns one. Latest month per app wins; same-month conflicts use the lower amount, never a sum. Exclude unrelated, bundle and brand revenue.
- `reviews` accepts dated written reviews of direct competitors in this storefront only. Use stable string IDs. Duplicate app/review pairs count once; conflicting dates are invalid. Output pairs are counts in the last 30 and 90 calendar days including `--as-of`. Two apps with at least three each in 30 days earn two; otherwise any in 90 days earns one. `[]` means checked and none found.
- `demand` is the researcher's dated last-90-days versus trailing-year classification: `RISING` or `SUSTAINED` earns two; `SEASONAL` earns two with root `launch_in_season:true`, otherwise one; explicit `UNVERIFIED` earns one; `DECLINING` earns zero. Missing demand earns zero with a gap. Confidence: 0–4 LOW, 5–7 MEDIUM, 8–10 HIGH. Keep weak candidates and identify the cheapest next check manually.

## First-payment projections

Use a single currency across economics, decimal rates (0–1), `target_net_roas` ≥2 (default 2), and total `monthly_fixed_cost` excluding income tax. Each uniquely named channel accepts `downside`, `base`, `upside` scenario objects and a monthly **effective** spend cap. Include a separate Apple channel per paid phrase. Missing scenarios and costs are gaps, not zero costs. Scenario fields:

- Required: `price`, `included_tax` (amount in price), expected `refunds` and `payout_fees` per payer, `install_to_paid` including trial conversion, and `variable_cost` per install across free and paid use. Proceeds apply 30% commission to tax-exclusive price, or 15% only for `verified_small_business:true`, then subtract refunds and fees. Both sensitivities are shown. Contribution = conversion × proceeds − variable cost. This equals break-even effective CPI; divide by target for maximum effective CPI. Nonpositive ceilings mean no affordable paid traffic.
- Apple: set channel `apple_keyword`; use `tap_to_install` and a dated `cpt` observation, not a bid. Platform CPI = CPT / tap-to-install. Break-even CPT = contribution × tap-to-install / (1 + net ad tax); divide by target for the affordable ceiling. Use the **base** `ASA_FIT`, `ASA_UNFIT` or `ASA_UNVERIFIED` for planning. Without cost evidence the ceiling is still calculated when possible.
- Other channels: supply a dated `reported_cpi` observation or a `cpm` observation with `ctr` and `click_to_install`. Platform CPI = CPM / (1000 × CTR × click-to-install). Channel `ad_tax` is a dated invoice-rate observation; count it unless `verified_tax_credit:true`. Unknown tax leaves effective CPI and ROAS unknown. Effective CPI includes tax; projected net ROAS = contribution / effective CPI. Review every base target miss and cap spend for downside below break-even.
- Base coverage assumes this channel alone funds all fixed costs. Divide fixed costs by contribution less effective CPI, round installs up, then derive expected payers and effective spend. Nonpositive margin cannot cover positive fixed costs. Do not sum independent coverage rows. Assess income tax, renewals, mixed budgets and actual post-launch cohorts separately.

Input limit 4 MiB, 128 channels, trimmed labels up to 512 bytes, amounts 0–1e12, positive paid costs and funnel denominators ≥1e-12, target ≤1e6. Unknown fields, future dates and malformed records are invalid (exit 2). `EVALUATED` (exit 0) means computed, even with gaps or an unfavorable projection. Read `signals`, `score`, `confidence`, `gaps` and nested `projection` channel/scenario gaps; `null` is not a failed threshold. `--json` emits one line; otherwise output is indented. If unavailable or evidence cannot be normalized safely, compute directly in the research ledger. Retain normal evidence refresh, pricing and owner review requirements.
