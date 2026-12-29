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
use ferrum_bastion::runner::{CommandOutput, FakeResponse, FakeRunner};
use serde_json::Value;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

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

/// One line per constraint, wherever in the schema it is: `<location> <keyword>=<value>`. Every
/// value of a set (`enum`, `required`, `type`) has its own line, so allowing more only adds lines.
fn schema_lines(at: &str, schema: &Value, lines: &mut Vec<String>) {
    let Value::Object(schema) = schema else {
        lines.push(format!("{at} schema={schema}"));
        return;
    };
    for (key, value) in schema {
        match (key.as_str(), value) {
            ("$schema" | "$id" | "title" | "description", _) => {}
            // Names chosen by the schema: a property or definition can be called `items` or `type`.
            ("properties" | "$defs", Value::Object(named)) => {
                for (name, sub) in named {
                    let at = match key.as_str() {
                        "$defs" => format!("#{name}"),
                        _ => format!("{at}/{name}"),
                    };
                    lines.push(at.clone());
                    schema_lines(&at, sub, lines);
                }
            }
            ("enum" | "required" | "type", Value::Array(set)) => {
                lines.extend(set.iter().map(|v| format!("{at} {key}={v}")));
            }
            ("oneOf" | "anyOf" | "allOf", Value::Array(subs)) => {
                for (i, sub) in subs.iter().enumerate() {
                    schema_lines(&format!("{at}({key} {i})"), sub, lines);
                }
            }
            (_, Value::Object(_)) => schema_lines(&format!("{at}({key})"), value, lines),
            _ => lines.push(format!("{at} {key}={value}")),
        }
    }
}

fn stack_schema() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../schemas/ferrum-stack.v1alpha1.schema.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn stack_schema_is_recorded() {
    let mut lines = Vec::new();
    schema_lines("", &stack_schema(), &mut lines);
    check_record("stack-schema.v1alpha1.txt", lines);
}

/// The record has every value of the schema: taking any one out of any set, or changing any other
/// constraint, changes it. Definitions (`size`) and array items (`maintenanceWindow.days`) included.
#[test]
fn every_schema_constraint_is_in_the_record() {
    fn record(schema: &Value) -> Vec<String> {
        let mut lines = Vec::new();
        schema_lines("", schema, &mut lines);
        lines.sort();
        lines
    }
    /// JSON pointers of every scalar below `at` that is not descriptive text.
    fn scalars(at: &str, value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(m) => {
                for (k, v) in m {
                    let text = v.is_string()
                        && matches!(k.as_str(), "$schema" | "$id" | "title" | "description");
                    if !text {
                        scalars(
                            &format!("{at}/{}", k.replace('~', "~0").replace('/', "~1")),
                            v,
                            out,
                        );
                    }
                }
            }
            Value::Array(a) => {
                for (i, v) in a.iter().enumerate() {
                    scalars(&format!("{at}/{i}"), v, out);
                }
            }
            _ => out.push(at.to_string()),
        }
    }
    let schema = stack_schema();
    let whole = record(&schema);
    let mut pointers = Vec::new();
    scalars("", &schema, &mut pointers);
    for (at, value) in [
        ("/$defs/size/enum/", "large"),
        (
            "/$defs/maintenanceWindow/properties/days/items/enum/",
            "sat",
        ),
    ] {
        assert!(
            pointers
                .iter()
                .any(|p| p.starts_with(at) && schema.pointer(p).unwrap() == value),
            "{at} has no {value}"
        );
    }
    for p in &pointers {
        let mut changed = schema.clone();
        *changed.pointer_mut(p).unwrap() = "changed".into();
        assert_ne!(record(&changed), whole, "{p} is not in the record");
    }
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

/// The JSON fields that `cli/README.md` ("JSON output") documents, as `<path> <type> [<when>]`; `[]`
/// is every item of an array, and `?` allows null. A field is in every document of its kind and in
/// every item, unless `<when>` says `optional`, or `if` or `unless` a field beside it has a value (and
/// is then absent otherwise). Every other field may change.
const DOCUMENTED: &[(&str, &[&str])] = &[
    (
        "ValidationReport",
        &[
            "valid bool",
            "diagnostics[] object",
            "diagnostics[].code string",
            "diagnostics[].severity string",
            "diagnostics[].category string",
            "diagnostics[].message string",
            "diagnostics[].path string? optional",
            "diagnostics[].target string? optional",
            "diagnostics[].hint string? optional",
        ],
    ),
    ("LockResult", &["status string"]),
    (
        "RenderResult",
        &[
            "lockDigest string",
            "outDir string",
            "targets[] object",
            "targets[].dir string",
            "targets[].generated[] string",
            "diagnostics[] object",
        ],
    ),
    ("Plan", &["diagnostics[] object"]),
    (
        "DeploymentRun",
        &[
            "runId string?",
            "status string",
            "targets[] string",
            "steps[] object",
            "steps[].status string",
            "code string optional",
            "message string if code=BST-6005",
        ],
    ),
    (
        "StatusReport",
        &[
            "targets[] object",
            "targets[].deployed bool",
            "targets[].dataKeptBy string optional",
            "targets[].pendingRun string optional",
        ],
    ),
    (
        "VerifyReport",
        &[
            "ok bool",
            "status string",
            "unverified[] object",
            "unverified[].target string",
            "unverified[].reason string",
            "checks[] object",
            "checks[].ok bool",
            "checks[].skipped bool optional",
            "targets[] object",
            "targets[].name string",
            "targets[].inStack bool",
            "targets[].baseline string",
            "targets[].runId string if baseline=available",
            "targets[].reason string unless baseline=available",
            "targets[].pendingRun string optional",
        ],
    ),
    ("DiffReport", &[]),
    (
        "DriftReport",
        &[
            "drifted bool",
            "notChecked number",
            "items[] object",
            "items[].status string",
            "message string optional",
            "targets[] object",
            "targets[].name string",
            "targets[].inStack bool",
            "targets[].baseline string",
            "targets[].runId string if baseline=available",
            "targets[].reason string unless baseline=available",
            "targets[].pendingRun string optional",
        ],
    ),
    (
        "DestroyResult",
        &[
            "status string",
            "actions[] object",
            "actions[].status string",
            "actions[].detail string",
        ],
    ),
    (
        "InitResult",
        &["files[] string", "ready bool", "diagnostics[] object"],
    ),
    (
        "DoctorReport",
        &[
            "ok bool",
            "stack string?",
            "tools[] object",
            "tools[].required bool",
            "tools[].found bool",
            "tools[].version string?",
            "tools[].minimum string?",
            "tools[].ok bool",
            "tools[].problem string?",
        ],
    ),
    (
        "Inventory",
        &[
            "environments[] object",
            "environments[].targets[] object",
            "environments[].waves[] array",
        ],
    ),
    ("Catalog", &[]),
    ("History", &[]),
    ("BuildResult", &[]),
    (
        "Error",
        &[
            "code string",
            "exit number",
            "message string",
            "hint string? optional",
            "diagnostics[] object optional",
        ],
    ),
];

/// The objects in `doc` that hold the last field of `path`, and that field's name.
fn holders<'a, 'p>(doc: &'a Value, path: &'p str) -> (Vec<&'a Value>, &'p str) {
    let (parents, name) = path.rsplit_once('.').unwrap_or(("", path));
    let mut found = vec![doc];
    for part in parents.split('.').filter(|p| !p.is_empty()) {
        found = found.into_iter().flat_map(|v| field(v, part)).collect();
    }
    (found, name)
}

/// The value of `name` in `holder`, or with `[]` every item of it; none when it is absent.
fn field<'a>(holder: &'a Value, name: &str) -> Vec<&'a Value> {
    let value = holder.get(name.trim_end_matches("[]"));
    match value {
        Some(v) if name.ends_with("[]") => v
            .as_array()
            .unwrap_or_else(|| panic!("{name}: {v} is no array"))
            .iter()
            .collect(),
        v => v.into_iter().collect(),
    }
}

/// Whether `holder` must have (`Some(true)`) or lack (`Some(false)`) a field with this `<when>`.
fn required(holder: &Value, when: &str) -> Option<bool> {
    let (word, condition) = when.split_once(' ').unwrap_or((when, ""));
    let holds = || {
        let (name, value) = condition.split_once('=').unwrap();
        holder[name] == value
    };
    match word {
        "" => Some(true),
        "optional" => None,
        "if" => Some(holds()),
        "unless" => Some(!holds()),
        _ => panic!("{when}"),
    }
}

/// Panics when a documented field is missing where it must be, or has another type, in one of
/// `docs`, or has no value in all of them.
fn check_documented(docs: &[Value]) {
    for (kind, fields) in DOCUMENTED {
        let docs: Vec<_> = docs.iter().filter(|d| d["kind"] == *kind).collect();
        assert!(!docs.is_empty(), "no {kind} document");
        for documented in *fields {
            let (path, rest) = documented.split_once(' ').unwrap();
            let (ty, when) = rest.split_once(' ').unwrap_or((rest, ""));
            let mut seen = false;
            for doc in &docs {
                let (holders, name) = holders(doc, path);
                for holder in holders {
                    let present = holder.get(name.trim_end_matches("[]")).is_some();
                    if let Some(required) = required(holder, when) {
                        assert_eq!(present, required, "{kind}.{path} ({when}) in {holder:#}");
                    }
                    for value in field(holder, name) {
                        let actual = match value {
                            Value::Null if ty.ends_with('?') => continue,
                            Value::Null => "null",
                            Value::Bool(_) => "bool",
                            Value::Number(_) => "number",
                            Value::String(_) => "string",
                            Value::Array(_) => "array",
                            Value::Object(_) => "object",
                        };
                        assert_eq!(actual, ty.trim_end_matches('?'), "{kind}.{path} is {value}");
                        seen = true;
                    }
                }
            }
            assert!(seen, "no {kind} document has a value at {path}");
        }
    }
}

const COMPOSE_PS: &str = r#"{"Service":"edge","State":"running","Health":"healthy","Image":"e"}
{"Service":"postgres","State":"running","Health":"healthy","Image":"p"}
{"Service":"foundry","State":"running","Health":"healthy","Image":"f"}"#;

fn compose_runner() -> FakeRunner {
    let r = FakeRunner::new();
    r.ok(
        &["docker", "compose", "version"],
        "Docker Compose version v2.30.0",
    )
    .ok(&["ps", "--all", "--format", "json"], COMPOSE_PS)
    .ok(&["docker", "info"], "daemon-1")
    .ok(&["docker", "version"], "29.1.3")
    .ok(
        &["bash"],
        r#"{"image":"nexus:x","id":"sha256:01","reference":"nexus@sha256:01"}"#,
    );
    r
}

/// Documents of every kind, from situations in which each documented field has a value.
fn sample_documents() -> Vec<Value> {
    let mut docs = Vec::new();
    let mut run = |f: &Fixture, runner: &FakeRunner, args: &[&str], exit: u8| {
        let (code, doc) = f.json(runner, args);
        assert_eq!(code, exit, "{args:?}: {doc:#}");
        assert_eq!(
            doc["apiVersion"], "bastion.ferrumedge.com/v1alpha1",
            "{args:?}"
        );
        docs.push(doc);
    };
    let r = compose_runner();
    let f = Fixture::new("local-compose");
    run(&f, &r, &["plan", "--env", "dev"], 3);
    run(&f, &r, &["lock"], 0);
    run(&f, &r, &["validate"], 0);
    run(&f, &r, &["render", "--env", "dev"], 0);
    run(&f, &r, &["plan", "--env", "dev"], 0);
    // A failed deployment stays pending.
    let broken = compose_runner();
    broken.fail(&["docker", "compose", "up"], 1, "no space left on device");
    run(&f, &broken, &["deploy", "--env", "dev"], 1);
    run(&f, &r, &["verify", "--env", "dev"], 1);
    run(&f, &r, &["drift", "--env", "dev"], 0);
    // Interrupted, it says so.
    let interrupted = compose_runner();
    interrupted.on(&["docker", "compose", "up"], FakeResponse::Interrupted);
    run(&f, &interrupted, &["deploy", "--env", "dev"], 1);
    run(&f, &r, &["status", "--env", "dev"], 0);
    run(&f, &r, &["deploy", "--env", "dev"], 0);
    for command in ["status", "verify", "diff", "drift"] {
        run(&f, &r, &[command, "--env", "dev"], 0);
    }
    for args in [
        &["history"][..],
        &["inventory"],
        &["doctor"],
        &["build", "nexus"],
        &["catalog"],
    ] {
        run(&f, &r, args, 0);
    }
    run(&f, &r, &["destroy", "--env", "dev", "--confirm", "dev"], 0);
    // The database is kept.
    run(&f, &r, &["status", "--env", "dev"], 0);

    // Diagnostics, as a report and as an error, and warnings of a render.
    let f = Fixture::new("semantic-error");
    run(&f, &r, &["validate"], 2);
    run(&f, &r, &["plan", "--env", "dev"], 2);
    let f = Fixture::new("kubernetes-api-management");
    run(&f, &r, &["lock"], 0);
    run(&f, &r, &["render", "--env", "staging"], 0);
    run(&f, &r, &["plan", "--env", "staging"], 0);

    // A gateway this machine cannot reach: no check passes.
    let f = Fixture::new("aws-vm-fleet");
    run(&f, &r, &["lock"], 0);
    let cloud = FakeRunner::new();
    cloud
        .ok(&["tofu", "show", "-json"], r#"{"format_version":"1.2","resource_changes":[]}"#)
        .ok(
            &["tofu", "output", "-json"],
            r#"{"gateway_endpoints":{"sensitive":false,"value":[{"name":"http","address":"nlb.example.internal","port":80,"protocol":"tcp"}]}}"#,
        )
        .fail(&["curl"], 28, "curl: (28) Connection timed out");
    run(&f, &cloud, &["provision", "--env", "staging", "--yes"], 0);
    run(&f, &cloud, &["verify", "--env", "staging"], 4);

    // Drift does not inspect VM hosts, so it fails closed.
    run(
        &f,
        &cloud,
        &["drift", "--env", "staging", "--fail-on-drift"],
        1,
    );

    // A new stack that names what is still missing in `diagnostics`.
    let f = Fixture::new("local-compose");
    std::fs::remove_file(f.stack()).unwrap();
    run(
        &f,
        &r,
        &["init", "--profile", "enterprise", "--target", "kubernetes"],
        2,
    );
    docs
}

#[test]
fn documented_json_fields_keep_their_types() {
    let docs = sample_documents();
    check_documented(&docs);

    // The check itself: another type, or a missing field, in any one document of a kind fails.
    let fails = |docs: &[Value]| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check_documented(docs))).is_err()
    };
    let edit = |kind: &str, pointer: &str, value: Value| -> Vec<Value> {
        let mut docs = docs.clone();
        let doc = docs
            .iter_mut()
            .rfind(|d| d["kind"] == kind && d.pointer(pointer).is_some())
            .unwrap();
        *doc.pointer_mut(pointer).unwrap() = value;
        docs
    };
    assert!(fails(&edit("Error", "/exit", "3".into())));
    assert!(fails(&edit(
        "RenderResult",
        "/outDir",
        serde_json::json!([])
    )));
    assert!(fails(&edit("RenderResult", "/targets/0/dir", Value::Null)));
    // Missing in one item of one document, whichever has it otherwise.
    let without = |kind: &str, holder: &str, name: &str| -> Vec<Value> {
        let mut docs = docs.clone();
        let removed = docs
            .iter_mut()
            .filter(|d| d["kind"] == kind)
            .find_map(|d| d.pointer_mut(holder)?.as_object_mut()?.remove(name));
        assert!(removed.is_some(), "no {kind} has {holder}/{name}");
        docs
    };
    for (kind, holder, name) in [
        ("RenderResult", "/targets/0", "generated"),
        ("RenderResult", "", "diagnostics"),
        ("DeploymentRun", "/steps/1", "status"),
        ("DeploymentRun", "", "message"),
        ("VerifyReport", "/targets/0", "runId"),
        ("DriftReport", "/targets/0", "reason"),
        ("DoctorReport", "/tools/0", "minimum"),
    ] {
        assert!(fails(&without(kind, holder, name)), "{kind}{holder}/{name}");
    }
    // One that need not be there may be missing.
    assert!(!fails(&without(
        "ValidationReport",
        "/diagnostics/0",
        "path"
    )));
}

/// [`DOCUMENTED`] has every kind and every field that the CLI reference names, and no other.
#[test]
fn the_cli_reference_and_the_json_contract_name_the_same_fields() {
    // Status values and the like, which the reference also sets in code style.
    const VALUES: &[&str] = &[
        "succeeded",
        "partial",
        "failed",
        "halted",
        "skipped",
        "pending",
        "drifted",
        "done",
        "false",
        "null",
        "current",
        "missing",
        "stale",
        "unchanged",
        "written",
    ];
    let reference = include_str!("../README.md");
    let table = reference.split("\n## JSON output\n").nth(1).unwrap();
    let rows: Vec<(&str, &str)> = table
        .lines()
        .skip_while(|l| *l != "| Kind | Command |")
        .skip(2)
        .take_while(|l| l.starts_with('|'))
        .map(|l| l.trim_start_matches("| `").split_once('`').unwrap())
        .collect();
    let kinds: Vec<_> = rows.iter().map(|(kind, _)| *kind).collect();
    let documented: Vec<_> = DOCUMENTED.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, documented);
    for ((kind, row), (_, fields)) in rows.iter().zip(DOCUMENTED) {
        let named: std::collections::BTreeSet<&str> = row
            .split('`')
            .skip(1)
            .step_by(2)
            .map(|code| code.split(':').next().unwrap().trim_end_matches("[]"))
            .filter(|w| w.chars().all(char::is_alphanumeric))
            .collect();
        let listed: std::collections::BTreeSet<&str> = fields
            .iter()
            .flat_map(|f| f.split(' ').next().unwrap().split('.'))
            .map(|part| part.trim_end_matches("[]"))
            .collect();
        for name in &listed {
            assert!(
                named.contains(name),
                "the reference does not name {kind}.{name}"
            );
        }
        for name in named.difference(&listed) {
            assert!(
                VALUES.contains(name),
                "{kind}.{name} is documented but not checked"
            );
        }
    }
}

/// `--timeout` and `--max-parallel` have no default in the command definition; these are the ones
/// the CLI reference documents, seen in what a deployment does.
#[test]
fn effective_defaults_of_timeout_and_parallelism() {
    let f = Fixture::new("local-compose");
    let targets: String = (0..6)
        .map(|i| {
            format!(
                "        - name: t{i}\n          type: compose\n          compose:\n            projectName: p{i}\n            ports: {{proxyHttp: {}, proxyHttps: {}, admin: {}}}\n",
                8000 + i,
                8400 + i,
                9000 + i
            )
        })
        .collect();
    std::fs::write(
        f.stack(),
        format!(
            "apiVersion: bastion.ferrumedge.com/v1alpha1\nkind: FerrumStack\nmetadata: {{name: many, organization: example}}\nspec:\n  suite: \"2026.12.0\"\n  profile: local\n  products:\n    edge: {{enabled: true, mode: file}}\n    foundry: {{enabled: false}}\n  environments:\n    - name: dev\n      targets:\n{targets}"
        ),
    )
    .unwrap();
    f.lock();
    // (running now, most at once). Each `up` waits until four run, then a little longer for a fifth.
    let seen = Arc::new((Mutex::new((0usize, 0usize)), Condvar::new()));
    let r = compose_runner();
    let state = seen.clone();
    r.on_fn(&["docker", "compose", "up"], move |_| {
        let (lock, changed) = &*state;
        let mut n = lock.lock().unwrap();
        n.0 += 1;
        n.1 = n.1.max(n.0);
        changed.notify_all();
        let wait = Duration::from_secs(5);
        let (n, _) = changed.wait_timeout_while(n, wait, |n| n.1 < 4).unwrap();
        drop(n);
        std::thread::sleep(Duration::from_millis(200));
        lock.lock().unwrap().0 -= 1;
        CommandOutput::ok("")
    });
    let (code, doc) = f.json(&r, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(seen.0.lock().unwrap().1, 4, "targets deployed at once");
    let waits: Vec<String> = r
        .calls()
        .iter()
        .map(|c| c.argv())
        .filter_map(|argv| {
            let i = argv.iter().position(|a| a == "--wait-timeout")?;
            Some(argv[i + 1].clone())
        })
        .collect();
    assert_eq!(waits, vec!["600"; 6]);
}

/// `docs/support-policy.md`, "The lockfile".
#[test]
fn a_lock_from_another_release_is_enforced_as_documented() {
    let f = Fixture::new("local-compose");
    f.lock();
    let r = compose_runner();
    let path = f.dir.join("ferrum-stack.lock");
    let read = || std::fs::read_to_string(&path).unwrap();
    let current = read();
    let with = |key: &str, value: &str| {
        let mut lock: Value = serde_json::from_str(&current).unwrap();
        lock[key] = value.into();
        lock.to_string()
    };

    // Another CLI version alone is no difference, and does not rewrite the file.
    let text = with("bastionVersion", "1.99.0");
    std::fs::write(&path, &text).unwrap();
    for args in [
        &["lock", "--check"][..],
        &["plan", "--env", "dev"],
        &["plan", "--env", "dev", "--update-lock"],
    ] {
        let (code, doc) = f.json(&r, args);
        assert_eq!(code, 0, "{args:?}: {doc:#}");
    }
    assert_eq!(read(), text);

    for text in [
        with("apiVersion", "bastion.ferrumedge.com/v2"),
        with("addedLater", "x"),
        "not JSON".to_string(),
    ] {
        let json = text != "not JSON";
        std::fs::write(&path, &text).unwrap();
        for args in [
            &["lock", "--check"][..],
            &["render"],
            &["plan"],
            &["provision"],
            &["deploy"],
            &["apply"],
        ] {
            let args: Vec<&str> = args.iter().copied().chain(["--env", "dev"]).collect();
            let (code, doc) = f.json(&r, &args);
            assert_eq!(code, 3, "{args:?}: {doc:#}");
        }
        for command in ["status", "verify", "diff", "drift", "destroy"] {
            let mut args = vec![command, "--env", "dev"];
            if command == "destroy" {
                args.extend(["--confirm", "dev"]);
            }
            let (code, doc) = f.json(&r, &args);
            assert_eq!(code == 3, !json, "{args:?}: {doc:#}");
        }
        assert_eq!(read(), text, "only `lock` and --update-lock write the file");

        // On request the file is replaced whole; what is not JSON is refused even then.
        for args in [&["lock"][..], &["plan", "--env", "dev", "--update-lock"]] {
            std::fs::write(&path, &text).unwrap();
            let (code, doc) = f.json(&r, args);
            assert_eq!(code, if json { 0 } else { 3 }, "{args:?}: {doc:#}");
            assert_eq!(
                read(),
                if json { current.clone() } else { text.clone() },
                "{args:?}"
            );
        }
    }
}

#[test]
fn update_lock_is_refused_in_a_protected_environment() {
    let f = Fixture::new("kubernetes-api-management");
    f.lock();
    let path = f.dir.join("ferrum-stack.lock");
    let before = std::fs::read_to_string(&path).unwrap();
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &["plan", "--env", "production", "--update-lock"],
    );
    assert_eq!((code, &doc["code"]), (5, &"BST-4003".into()), "{doc:#}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

/// The diagnostics table of the reference has a row for every code the CLI can print, and no other.
#[test]
fn the_cli_reference_lists_every_diagnostic_code() {
    fn codes(text: &str, before: &str) -> std::collections::BTreeSet<String> {
        text.split(before)
            .skip(1)
            .filter_map(|rest| rest.get(..4))
            .filter(|code| code.bytes().all(|b| b.is_ascii_digit()))
            .map(String::from)
            .collect()
    }
    let mut used = std::collections::BTreeSet::new();
    let mut dirs = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("tests.rs") {
                used.extend(codes(&std::fs::read_to_string(&path).unwrap(), "\"BST-"));
            }
        }
    }
    let reference = include_str!("../README.md");
    let table = reference.split("\n## Diagnostics\n").nth(1).unwrap();
    let listed: std::collections::BTreeSet<String> = table
        .lines()
        .take_while(|l| !l.starts_with("## "))
        .filter_map(|l| l.strip_prefix("| BST-")?.split(" | ").next())
        .flat_map(|cell| cell.split(" / ").map(String::from))
        .collect();
    let missing: Vec<_> = used.difference(&listed).collect();
    let unknown: Vec<_> = listed.difference(&used).collect();
    assert!(
        missing.is_empty() && unknown.is_empty(),
        "codes without a row in cli/README.md: {missing:?}; rows without a code: {unknown:?}"
    );
}
