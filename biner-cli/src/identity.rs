use clap::{Command, CommandFactory};
use serde_json::{Value, json};
use std::io::{self, Write};

pub(crate) fn value() -> Value {
    let dirty = env!("BINER_DIRTY").parse::<bool>().ok();
    let revision = env!("BINER_REVISION");
    let build_type = match (revision, dirty, env!("BINER_PROFILE")) {
        ("unknown", _, _) | (_, None, _) => "unknown",
        (_, Some(false), "release") => "release",
        _ => "development",
    };
    json!({"version": env!("CARGO_PKG_VERSION"), "revision":revision, "dirty":dirty,
        "build_type":build_type,"verified_release":false,"target":env!("BINER_TARGET"),
        "schema_version":1,"capability_revision":10})
}

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Restrict the manifest to one top-level command.
    #[arg(long)]
    command: Option<String>,
    /// Include flag descriptions, value names, choices and required flags.
    #[arg(long)]
    details: bool,
    #[arg(long)]
    json: bool,
}

fn contract(cmd: &Command, details: bool) -> Value {
    let flags = cmd.get_arguments().filter(|a| !a.is_hide_set()).filter_map(|arg| {
        let flag = format!("--{}",arg.get_long()?);
        Some(if details {
            json!({"flag":flag,"help":arg.get_help().map(|t|t.to_string()),"required":arg.is_required_set(),
                "takes_value":arg.get_action().takes_values(),"values":arg.get_value_names().map(|v|v.iter().map(|s|s.as_str()).collect::<Vec<_>>()),
                "choices":arg.get_possible_values().iter().map(|v|v.get_name()).collect::<Vec<_>>()})
        } else { Value::String(flag) })
    }).collect::<Vec<_>>();
    let mut result = json!({"name":cmd.get_name(),"flags":flags});
    if details {
        result["about"] = json!(cmd.get_about().map(|t| t.to_string()));
    }
    if cmd.has_subcommands() {
        result["commands"] = json!(
            cmd.get_subcommands()
                .filter(|s| s.get_name() != "help")
                .map(|s| contract(s, details))
                .collect::<Vec<_>>()
        );
    }
    result
}

pub(crate) fn commands(filter: Option<&str>, details: bool) -> Vec<Value> {
    let mut cmd = crate::Cli::command();
    cmd.build();
    cmd.get_subcommands()
        .filter(|s| s.get_name() != "help" && filter.is_none_or(|n| n == s.get_name()))
        .map(|s| contract(s, details))
        .collect()
}

pub(crate) fn emit(value: &Value, json: bool) -> u8 {
    let mut out = io::BufWriter::new(io::stdout().lock());
    let result = if json {
        serde_json::to_writer(&mut out, value)
    } else {
        serde_json::to_writer_pretty(&mut out, value)
    };
    u8::from(result.is_err() || writeln!(out).is_err() || out.flush().is_err())
}

pub(crate) fn run(args: Args) -> u8 {
    let commands = commands(args.command.as_deref(), args.details);
    if commands.is_empty() {
        eprintln!("Unknown command. Use biner --help.");
        return 2;
    }
    let manifest = json!({"identity":value(), "commands":commands,
        "schemas":{"operation":1,"doctor":1,"build":1,"compact":1,"profile":1,"guide":1,"research":1,"brief":1,
            "workspace":1,"next":1,"sprint":1,"rules":1,"references":1,"quality":1,"web":1},
        "compact_commands":crate::compact::COMMANDS,
        "target_routing":{"flag":"--target","choices":["web","ios"],"commands":["doctor","build","run","test","qa","screenshot","logs","deploy"],"web_parser":"web"},
        "adapters":{"asc":"scoped resources and gated delivery", "cloudkit":"capability and container checks are separate from runtime sync", "posthog":"pinned project read; no implicit project switch", "revenuecat":"catalog is not runtime purchase proof", "sentry":"project and binding are not event evidence", "cloudflare":"static Worker; local build is not deployment", "openaso":"research and separately approved tracking"},
        "runtime_prerequisites":"not_checked", "provider_access":"not_checked", "scope":"compiled only; parser and command help govern flag combinations"});
    emit(&manifest, args.json)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manifest_covers_nested_and_global_arguments_without_asserting_access() {
        let mut cli = crate::Cli::command();
        cli.build();
        fn check(cmd: &Command, row: &Value) {
            for arg in cmd.get_arguments().filter(|a| !a.is_hide_set()) {
                if let Some(name) = arg.get_long() {
                    assert!(
                        row["flags"]
                            .as_array()
                            .unwrap()
                            .contains(&json!(format!("--{name}"))),
                        "{}: {name}",
                        cmd.get_name()
                    );
                }
            }
            for child in cmd.get_subcommands().filter(|s| s.get_name() != "help") {
                check(
                    child,
                    row["commands"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|v| v["name"] == child.get_name())
                        .unwrap(),
                );
            }
        }
        let all = commands(None, false);
        for cmd in cli.get_subcommands().filter(|s| s.get_name() != "help") {
            check(
                cmd,
                all.iter().find(|v| v["name"] == cmd.get_name()).unwrap(),
            );
        }
        assert_eq!(value()["verified_release"], false);
        if value()["dirty"] != false {
            assert_ne!(value()["build_type"], "release");
        }
        assert!(commands(Some("unknown"), true).is_empty());
    }
}
