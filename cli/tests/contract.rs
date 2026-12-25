//! The public interface that `docs/support-policy.md` promises to keep within a major version:
//! commands and flags, exit codes, JSON documents, the stack schema and the lockfile rules.
//!
//! `tests/contract/*.txt` records the command line and the stack schema. A change to either must
//! show there. Record an *addition* with `BASTION_UPDATE_CONTRACT=1 cargo test --test contract`; a
//! removed or changed line breaks users and needs the deprecation the policy describes.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use clap::{ArgAction, Command, CommandFactory};
use common::Fixture;
use ferrum_bastion::cli::Cli;
use ferrum_bastion::error::Exit;
use ferrum_bastion::runner::FakeRunner;
use serde_json::Value;
use std::path::Path;

fn check_record(name: &str, mut lines: Vec<String>) {
    lines.sort();
    let text = lines.join("\n") + "\n";
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/contract")
        .join(name);
    if std::env::var_os("BASTION_UPDATE_CONTRACT").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &text).unwrap();
        return;
    }
    let recorded = std::fs::read_to_string(&path).unwrap();
    assert!(
        recorded == text,
        "the public interface changed (docs/support-policy.md). `-` lines were promised to users; \
         record pure additions with BASTION_UPDATE_CONTRACT=1:\n{}",
        similar::TextDiff::from_lines(&recorded, &text).unified_diff()
    );
}

fn describe(cmd: &Command, path: &str, lines: &mut Vec<String>) {
    for arg in cmd.get_arguments() {
        let id = arg.get_id().as_str();
        if matches!(id, "help" | "version") {
            continue;
        }
        let mut line = match (arg.get_short(), arg.get_long()) {
            (Some(s), Some(l)) => format!("{path} -{s}, --{l}"),
            (None, Some(l)) => format!("{path} --{l}"),
            _ => format!("{path} <{id}>"),
        };
        if matches!(arg.get_action(), ArgAction::Set | ArgAction::Append) {
            line.push_str(" <value>");
        }
        if matches!(arg.get_action(), ArgAction::Append | ArgAction::Count) {
            line.push_str(" repeatable");
        }
        if arg.is_required_set() {
            line.push_str(" required");
        }
        if matches!(arg.get_action(), ArgAction::Set) {
            let values: Vec<_> = arg
                .get_possible_values()
                .iter()
                .map(|v| v.get_name().to_string())
                .collect();
            if !values.is_empty() {
                line.push_str(&format!(" one of {}", values.join("|")));
            }
            for d in arg.get_default_values() {
                line.push_str(&format!(" default {}", d.to_string_lossy()));
            }
        }
        lines.push(line);
    }
    for sub in cmd.get_subcommands() {
        let path = format!("{path} {}", sub.get_name());
        lines.push(path.clone());
        describe(sub, &path, lines);
    }
}

#[test]
fn commands_and_flags_are_recorded() {
    let mut lines = Vec::new();
    describe(&Cli::command(), "ferrum-bastion", &mut lines);
    check_record("cli.txt", lines);
}

/// One line per property: where it is, whether it is required, and the values it takes.
fn schema_lines(at: &str, schema: &Value, lines: &mut Vec<String>) {
    match schema {
        Value::Object(m) => {
            if let Some(Value::Object(props)) = m.get("properties") {
                let required = m.get("required").and_then(Value::as_array);
                for (name, p) in props {
                    let mut line = format!("{at}/{name}");
                    if required.is_some_and(|r| r.iter().any(|v| v == name.as_str())) {
                        line.push_str(" required");
                    }
                    for key in ["const", "enum", "type", "$ref", "pattern"] {
                        if let Some(v) = p.get(key) {
                            line.push_str(&format!(" {key}={v}"));
                        }
                    }
                    lines.push(line);
                }
            }
            for (key, v) in m {
                let at = match key.as_str() {
                    "properties" | "$defs" => at.to_string(),
                    _ => format!("{at}/{key}"),
                };
                schema_lines(&at, v, lines);
            }
        }
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                schema_lines(&format!("{at}/{i}"), v, lines);
            }
        }
        _ => {}
    }
}

#[test]
fn stack_schema_is_recorded() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../schemas/ferrum-stack.v1alpha1.schema.json");
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut lines = Vec::new();
    schema_lines("", &schema, &mut lines);
    check_record("stack-schema.v1alpha1.txt", lines);
}

#[test]
fn exit_codes_keep_their_numbers() {
    let table = [
        (Exit::Success, 0),
        (Exit::Failure, 1),
        (Exit::Usage, 2),
        (Exit::Compatibility, 3),
        (Exit::Partial, 4),
        (Exit::Policy, 5),
        (Exit::MissingDependency, 6),
    ];
    for (exit, code) in table {
        assert_eq!(exit.code(), code, "{exit:?}");
    }
}

/// The documents a script can get without any tool, with the fields `cli/README.md` documents.
/// `tests/executor.rs` covers the documents of commands that run tools.
#[test]
fn json_documents_keep_their_kind_and_fields() {
    let f = Fixture::new("local-compose");
    let cases: &[(&[&str], u8, &str, &[&str])] = &[
        (
            &["validate"],
            0,
            "ValidationReport",
            &["valid", "diagnostics"],
        ),
        (&["lock", "--check"], 3, "LockResult", &[]),
        (
            &["plan", "--env", "dev"],
            3,
            "Error",
            &["code", "exit", "message"],
        ),
        (&["lock"], 0, "LockResult", &[]),
        (
            &["render", "--env", "dev"],
            0,
            "RenderResult",
            &["lockDigest", "outDir", "targets", "diagnostics"],
        ),
        (
            &["plan", "--env", "dev"],
            0,
            "Plan",
            &["steps", "lockDigest", "renderDigest"],
        ),
        (&["inventory"], 0, "Inventory", &[]),
        (&["catalog"], 0, "Catalog", &[]),
        (&["history"], 0, "History", &[]),
    ];
    for (args, want, kind, fields) in cases {
        let (code, doc) = f.json(&FakeRunner::new(), args);
        assert_eq!(code, *want, "{args:?}: {doc:#}");
        assert_eq!(
            doc["apiVersion"], "bastion.ferrumedge.com/v1alpha1",
            "{args:?}"
        );
        assert_eq!(doc["kind"], *kind, "{args:?}");
        for field in *fields {
            assert!(doc.get(field).is_some(), "{kind} lacks {field}: {doc:#}");
        }
    }
}

/// The lockfile rule: another CLI version alone never makes a lock stale, and a lock the CLI does
/// not understand is refused and left alone, never reinterpreted.
#[test]
fn a_lock_from_another_release_is_accepted_or_refused_never_rewritten() {
    let f = Fixture::new("local-compose");
    f.lock();
    let path = f.dir.join("ferrum-stack.lock");
    let lock: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();

    let mut other = lock.clone();
    other["bastionVersion"] = "1.99.0".into();
    std::fs::write(&path, other.to_string()).unwrap();
    let (code, doc) = f.json(&FakeRunner::new(), &["plan", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");

    for (key, value) in [
        ("apiVersion", "bastion.ferrumedge.com/v2"),
        ("addedLater", "x"),
    ] {
        let mut other = lock.clone();
        other[key] = value.into();
        let text = other.to_string();
        std::fs::write(&path, &text).unwrap();
        for args in [
            &["lock", "--check"][..],
            &["plan", "--env", "dev"],
            &["deploy", "--env", "dev"],
        ] {
            let (code, doc) = f.json(&FakeRunner::new(), args);
            assert_eq!(code, 3, "{key} {args:?}: {doc:#}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "{key}");
    }
}
