//! Compare supplied semantic mappings only. No Figma access, visual verdict or version pin.
use crate::{identity, offline};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(clap::Args)]
#[command(
    after_help = r#"Example input (use semantic IDs and the actual file revision):
{
  "target_version":"draft-7",
  "requirements":[
    {"screen":"home","state":"ready","acceptance":["A1"],"components":["card"],"icons":["open"],"motion":["enter"],"os_exceptions":[]}
  ],
  "observations":[
    {"screen":"home","state":"ready","acceptance":["A1"],"components":["card"],"icons":["open"],"motion":["enter"],"os_exceptions":[],"node":"1:2","version":"draft-7"}
  ]
}
Use a distinct observed variant_node on each mapping that shares a node.
This checks supplied IDs offline, not visuals, playback, approval or the named version pin."#
)]
pub(crate) struct Args {
    /// JSON requirements and Figma MCP observations (regular file or - for stdin, max 4 MiB).
    #[arg(long, value_name = "FILE|-")]
    input: PathBuf,
    /// Compare all supplied screen/state mappings, including exceptions and revision drift.
    #[arg(long, value_parser = ["all"], default_value = "all")]
    scope: String,
    /// Emit compact JSON. A match is not visual review, approval or version pinning.
    #[arg(long)]
    json: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    target_version: String,
    requirements: Vec<Row>,
    observations: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    screen: String,
    state: String,
    acceptance: Vec<String>,
    components: Vec<String>,
    icons: Vec<String>,
    motion: Vec<String>,
    os_exceptions: Vec<String>,
    node: Option<String>,
    variant_node: Option<String>,
    version: Option<String>,
}

impl Row {
    fn groups(&self) -> [(&'static str, &[String]); 5] {
        [
            ("acceptance", &self.acceptance),
            ("components", &self.components),
            ("icons", &self.icons),
            ("motion", &self.motion),
            ("os_exceptions", &self.os_exceptions),
        ]
    }
}

const MAX_FINDINGS: usize = 200;

#[derive(Default)]
struct Findings {
    count: usize,
    items: Vec<Value>,
}

impl Findings {
    fn add(&mut self, code: &str, row: &Row, field: &str, id: Option<&str>) {
        self.count += 1;
        if self.items.len() < MAX_FINDINGS {
            self.items.push(
                json!({"code":code,"screen":row.screen,"state":row.state,"field":field,"id":id}),
            );
        }
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-;".contains(&b))
}

fn prepare(
    rows: &mut [Row],
    observations: bool,
    target: &str,
    issues: &mut Findings,
) -> Result<(), &'static str> {
    if rows.len() > 4096 {
        return Err("Limit each inventory to 4096 screen/state rows.");
    }
    let mut nodes = BTreeMap::<&str, BTreeSet<Option<&str>>>::new();
    for row in rows {
        if !valid_id(&row.screen) || !valid_id(&row.state) {
            return Err("Use nonempty, bounded screen and state IDs.");
        }
        if observations {
            if row.node.is_none() {
                issues.add("missing_node", row, "node", None);
            }
            if row.version.is_none() {
                issues.add("missing_version", row, "version", None);
            } else if row.version.as_deref() != Some(target) {
                issues.add("version_drift", row, "version", None);
            }
            if [
                row.node.as_deref(),
                row.variant_node.as_deref(),
                row.version.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|s| !valid_id(s))
            {
                return Err("Use bounded, nonempty node, variant_node and version IDs.");
            }
            if let Some(node) = row.node.as_deref() {
                let variants = nodes.entry(node).or_default();
                let variant = row.variant_node.as_deref();
                let ambiguous =
                    !variants.is_empty() && (variant.is_none() || variants.contains(&None));
                if !variants.insert(variant) || ambiguous || variant == Some(node) {
                    issues.add("ambiguous_node", row, "variant_node", None);
                }
            }
        } else if row.node.is_some()
            || row.variant_node.is_some()
            || row.version.is_some()
            || row.acceptance.is_empty()
        {
            return Err(
                "Each requirement needs acceptance IDs; node, variant_node and version belong only on observations.",
            );
        }
        for group in [
            &mut row.acceptance,
            &mut row.components,
            &mut row.icons,
            &mut row.motion,
            &mut row.os_exceptions,
        ] {
            if group.len() > 512 || group.iter().any(|s| !valid_id(s)) {
                return Err("Use at most 512 bounded, nonempty IDs per mapping array.");
            }
            group.sort_unstable();
        }
        for (field, group) in row.groups() {
            for pair in group.windows(2) {
                if pair[0] == pair[1] {
                    issues.add(
                        if observations {
                            "duplicate_observation_id"
                        } else {
                            "duplicate_requirement_id"
                        },
                        row,
                        field,
                        Some(&pair[0]),
                    );
                }
            }
        }
    }
    Ok(())
}

fn compare(mut input: Input) -> Result<Value, &'static str> {
    if !valid_id(&input.target_version) || input.requirements.is_empty() {
        return Err("Supply a target_version ID and a nonempty requirements inventory.");
    }
    let mut issues = Findings::default();
    prepare(
        &mut input.requirements,
        false,
        &input.target_version,
        &mut issues,
    )?;
    prepare(
        &mut input.observations,
        true,
        &input.target_version,
        &mut issues,
    )?;
    let mut pairs = BTreeMap::new();
    for row in &input.requirements {
        let (required, _) = pairs
            .entry((&row.screen, &row.state))
            .or_insert((None, None));
        if required.is_some() {
            issues.add("duplicate_requirement", row, "requirements", None);
        } else {
            *required = Some(row);
        }
    }
    for row in &input.observations {
        let (_, observed) = pairs
            .entry((&row.screen, &row.state))
            .or_insert((None, None));
        if observed.is_some() {
            issues.add("duplicate_observation", row, "observations", None);
        } else {
            *observed = Some(row);
        }
    }
    for (required, observed) in pairs.into_values() {
        match (required, observed) {
            (Some(row), None) => issues.add("missing_state", row, "observations", None),
            (None, Some(row)) => issues.add("orphan_state", row, "observations", None),
            (Some(row), Some(actual)) => {
                for ((field, expected), (_, found)) in row.groups().into_iter().zip(actual.groups())
                {
                    for (code, from, to) in [
                        ("missing_id", expected, found),
                        ("orphan_id", found, expected),
                    ] {
                        for id in from {
                            if to.binary_search(id).is_err() {
                                issues.add(code, row, field, Some(id));
                            }
                        }
                    }
                }
            }
            (None, None) => unreachable!(),
        }
    }
    Ok(json!({
        "schema_version":1, "scope":"all", "status":if issues.count == 0 {"MATCHED"} else {"BLOCKED"},
        "requirement_rows":input.requirements.len(), "observation_rows":input.observations.len(),
        "finding_count":issues.count, "truncated":issues.count > MAX_FINDINGS, "findings":issues.items,
        "limitations":"Supplied mappings only. Visual review, prototype playback, owner approval and version pinning remain separate."
    }))
}

pub(crate) fn run(args: Args) -> u8 {
    let (output, exit) = match offline::input(&args.input).and_then(compare) {
        Ok(report) => {
            let exit = if report["finding_count"] == 0 { 0 } else { 3 };
            (report, exit)
        }
        Err(message) => (
            json!({"schema_version":1,"scope":args.scope,"status":"INVALID_INPUT","failure":{"message":message}}),
            2,
        ),
    };
    if identity::emit(&output, args.json) == 0 {
        exit
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        let mut row = json!({"screen":"mobile.library","state":"empty","acceptance":["AC2","AC1"],"components":["button.primary"],"icons":["plus"],"motion":["appear"],"os_exceptions":["system.keyboard"]});
        let required = row.clone();
        row["node"] = json!("1:2");
        row["version"] = json!("rev-4");
        row["acceptance"] = json!(["AC1", "AC2"]);
        json!({"target_version":"rev-4","requirements":[required],"observations":[row]})
    }

    fn report(value: Value) -> Value {
        compare(serde_json::from_value(value).unwrap()).unwrap()
    }

    #[test]
    fn mappings_are_sets_per_state_not_global_asset_lists() {
        let mut data = fixture();
        assert_eq!(report(data.clone())["status"], "MATCHED");
        for side in ["requirements", "observations"] {
            let mut row = data[side][0].clone();
            row["state"] = json!("filled");
            if side == "observations" {
                row["variant_node"] = json!("1:3");
            }
            row["icons"] = json!(["remove"]);
            data[side].as_array_mut().unwrap().push(row);
        }
        assert_eq!(
            report(data.clone())["findings"][0]["code"],
            "ambiguous_node"
        );
        data["observations"][0]["variant_node"] = json!("1:3");
        assert_eq!(
            report(data.clone())["findings"][0]["code"],
            "ambiguous_node"
        );
        data["observations"][0]["variant_node"] = json!("1:4");
        assert_eq!(report(data.clone())["status"], "MATCHED");
        data["observations"][0]["icons"] = json!(["remove"]);
        data["observations"][1]["icons"] = json!(["plus"]);
        let result = report(data);
        assert_eq!(result["finding_count"], 4);
        assert_eq!(result["findings"][0]["id"], "plus");
        assert_eq!(result["findings"][1]["code"], "orphan_id");
    }

    #[test]
    fn exceptions_do_not_waive_missing_evidence_or_version_drift() {
        let mut data = fixture();
        let row = &mut data["observations"][0];
        row["node"] = Value::Null;
        row["version"] = json!("rev-3");
        row["os_exceptions"] = json!(["other"]);
        for field in ["acceptance", "components", "motion"] {
            row[field] = json!([]);
        }
        let result = report(data);
        assert_eq!(result["status"], "BLOCKED");
        assert_eq!(result["finding_count"], 8);
        assert_eq!(result["findings"][0]["code"], "missing_node");
        assert_eq!(result["findings"][1]["code"], "version_drift");
    }

    #[test]
    fn duplicates_and_wrong_state_are_not_coverage() {
        let mut data = fixture();
        data["observations"][0]["state"] = json!("loading");
        for side in ["requirements", "observations"] {
            let duplicate = data[side][0].clone();
            data[side].as_array_mut().unwrap().push(duplicate);
        }
        data["requirements"][0]["icons"] = json!(["plus", "plus"]);
        let result = report(data);
        let codes: Vec<_> = result["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["code"].as_str().unwrap())
            .collect();
        assert_eq!(
            codes,
            [
                "duplicate_requirement_id",
                "ambiguous_node",
                "duplicate_requirement",
                "duplicate_observation",
                "missing_state",
                "orphan_state"
            ]
        );
    }

    #[test]
    fn rejects_empty_baseline_and_bounds_gap_report() {
        let mut data = fixture();
        data["observations"] = json!([]);
        data["requirements"] = json!([]);
        assert!(compare(serde_json::from_value(data.clone()).unwrap()).is_err());
        let mut row = fixture()["requirements"][0].take();
        for i in 0..=MAX_FINDINGS {
            row["screen"] = json!(format!("screen-{i}"));
            data["requirements"]
                .as_array_mut()
                .unwrap()
                .push(row.clone());
        }
        let result = report(data);
        assert_eq!(result["truncated"], true);
        assert_eq!(result["finding_count"], MAX_FINDINGS + 1);
        assert_eq!(result["findings"].as_array().unwrap().len(), MAX_FINDINGS);
    }
}
