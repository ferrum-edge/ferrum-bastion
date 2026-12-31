//! End-to-end CLI tests through the real binary (assert_cmd): exit codes and JSON documents.
//! None of these invoke Docker, Helm, kubectl, Ansible or tofu.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use assert_cmd::Command;
use common::{Fixture, examples_dir};
use ferrum_bastion::runner::FakeRunner;
use serde_json::Value;

const API: &str = "bastion.ferrumedge.com/v1alpha1";

fn bin() -> Command {
    let mut c = Command::cargo_bin("ferrum-bastion").unwrap();
    c.env_remove("CI").env("NO_COLOR", "1");
    c
}

/// Run with `-o json` in a fixture; returns (exit code, document).
fn json(f: &Fixture, args: &[&str]) -> (i32, Value) {
    let out = bin()
        .arg("--stack")
        .arg(f.stack())
        .arg("--state-dir")
        .arg(f.state())
        .args(["--non-interactive", "-o", "json"])
        .args(args)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap_or_else(|e| {
        panic!(
            "not one JSON document ({e}): {text}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert_eq!(doc["apiVersion"], API, "{doc:#}");
    (out.status.code().unwrap(), doc)
}

#[test]
fn help_documents_exit_codes() {
    let out = bin().arg("--help").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    for needle in [
        "Exit codes:",
        "0  success",
        "2  usage or validation error",
        "3  compatibility error",
        "4  partial failure",
        "5  safety policy",
        "6  missing dependency",
        "kind Error when the command could not run",
        "print nothing to stdout",
    ] {
        assert!(text.contains(needle), "--help lacks {needle:?}");
    }
    for cmd in [
        "init",
        "validate",
        "lock",
        "render",
        "plan",
        "provision",
        "deploy",
        "apply",
        "status",
        "verify",
        "diff",
        "drift",
        "destroy",
        "doctor",
        "inventory",
        "catalog",
        "history",
        "build",
    ] {
        assert!(text.contains(cmd), "--help lacks command {cmd}");
    }
    // Lifecycle commands deliberately not offered yet.
    for absent in [
        "upgrade", "rollback", "backup", "restore", "migrate", "adopt", "scale",
    ] {
        let out = bin().arg(absent).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{absent} should not exist");
    }
}

/// `init` writes no resources file for a profile that keeps resources in a database.
#[test]
fn init_help_says_when_the_resources_file_is_written() {
    let out = bin().args(["init", "--help"]).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "when the profile runs Edge in file mode",
        "the file does not exist, gateway/resources.yaml",
    ] {
        assert!(
            text.contains(needle),
            "init --help lacks {needle:?}: {text}"
        );
    }
}

/// Issue #30: a `--timeout` below the 10 s minimum is a usage error instead of being raised to it
/// silently.
#[test]
fn a_timeout_below_the_minimum_is_a_usage_error() {
    let out = bin().args(["--timeout", "5", "catalog"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--timeout"), "{err}");
    let out = bin().args(["--timeout", "10", "--help"]).output().unwrap();
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("rollout.healthTimeoutSeconds"), "{help}");
}

#[test]
fn every_example_validates() {
    for name in [
        "local-compose",
        "kubernetes-api-management",
        "vm-gateway",
        "aws-vm-fleet",
        "distributed-fleet",
    ] {
        let stack = examples_dir().join(name).join("ferrum-stack.yaml");
        let out = bin()
            .arg("--stack")
            .arg(&stack)
            .args(["validate", "-o", "json"])
            .output()
            .unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(0), "{name}: {doc:#}");
        assert_eq!(doc["kind"], "ValidationReport");
        assert_eq!(doc["valid"], true, "{name}: {doc:#}");
    }
}

#[test]
fn fixtures_match_examples() {
    // The polished examples and the test fixtures are the same stacks. Only the suite may differ:
    // `suite-release.py promote` moves the examples to the new one, the fixtures stay on theirs.
    let without_suite = |text: String| {
        let (suite, rest): (Vec<_>, Vec<_>) = text
            .lines()
            .map(str::to_string)
            .partition(|l| l.starts_with("  suite: "));
        assert_eq!(suite.len(), 1, "{suite:?}");
        rest
    };
    for name in [
        "local-compose",
        "kubernetes-api-management",
        "vm-gateway",
        "aws-vm-fleet",
        "distributed-fleet",
    ] {
        let a =
            std::fs::read_to_string(examples_dir().join(name).join("ferrum-stack.yaml")).unwrap();
        let b =
            std::fs::read_to_string(common::fixtures_dir().join(name).join("ferrum-stack.yaml"))
                .unwrap();
        assert_eq!(
            without_suite(a),
            without_suite(b),
            "{name}: examples/ and tests/fixtures/ diverged"
        );
    }
}

#[test]
fn validate_exit_codes() {
    let (code, doc) = json(&Fixture::new("local-compose"), &["validate"]);
    assert_eq!(code, 0);
    assert_eq!(doc["kind"], "ValidationReport");

    let (code, doc) = json(&Fixture::new("invalid-schema"), &["validate"]);
    assert_eq!(code, 2, "{doc:#}");
    assert_eq!(doc["valid"], false);
    let codes = doc.to_string();
    assert!(codes.contains("BST-1001"), "{doc:#}");

    let (code, doc) = json(&Fixture::new("semantic-error"), &["validate"]);
    assert_eq!(code, 2, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-3064"), "{doc:#}");

    // Missing stack file: usage error with an Error document.
    let out = bin()
        .args([
            "--stack",
            "/nonexistent/ferrum-stack.yaml",
            "validate",
            "-o",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["kind"], "Error");
    assert_eq!(doc["apiVersion"], API);
}

#[test]
fn lock_check_and_staleness() {
    let f = Fixture::new("local-compose");
    let (code, doc) = json(&f, &["lock", "--check"]);
    assert_eq!(
        code, 3,
        "missing lock must be a compatibility error: {doc:#}"
    );
    let (code, doc) = json(&f, &["lock"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "LockResult");
    let first = std::fs::read(f.dir.join("ferrum-stack.lock")).unwrap();
    // Locking again is byte-identical (deterministic, sorted keys).
    let (code, _) = json(&f, &["lock"]);
    assert_eq!(code, 0);
    assert_eq!(
        first,
        std::fs::read(f.dir.join("ferrum-stack.lock")).unwrap()
    );
    let (code, _) = json(&f, &["lock", "--check"]);
    assert_eq!(code, 0);
    // Editing the stack makes the lock stale: render refuses without --update-lock.
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    std::fs::write(f.stack(), stack.replace("name: demo", "name: demo2")).unwrap();
    let (code, doc) = json(&f, &["lock", "--check"]);
    assert_eq!(code, 3, "{doc:#}");
    let (code, doc) = json(&f, &["render", "--env", "dev"]);
    assert_eq!(code, 3, "{doc:#}");
    assert_eq!(doc["kind"], "Error");
    let (code, doc) = json(&f, &["render", "--env", "dev", "--update-lock"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "RenderResult");
}

/// A lock with merge conflict markers pins nothing: no command that needs it takes one of its
/// sides, and none replaces the file, which holds both.
#[test]
fn a_lock_that_cannot_be_read_stops_lock_render_plan_and_deploy_and_is_kept() {
    let f = Fixture::new("local-compose");
    assert_eq!(json(&f, &["lock"]).0, 0);
    let path = f.dir.join("ferrum-stack.lock");
    let lock = std::fs::read_to_string(&path).unwrap();
    let conflict = format!("<<<<<<< HEAD\n{lock}=======\n{lock}>>>>>>> update\n");
    for broken in [conflict.as_str(), &lock[..lock.len() / 2], ""] {
        std::fs::write(&path, broken).unwrap();
        for args in [
            &["lock", "--check"][..],
            &["lock"],
            &["render", "--env", "dev"],
            &["render", "--env", "dev", "--update-lock"],
            &["plan", "--env", "dev"],
            &["deploy", "--env", "dev", "--confirm", "dev"],
        ] {
            let (code, doc) = json(&f, args);
            assert_eq!(code, 3, "{args:?}: {doc:#}");
            assert!(doc.to_string().contains("BST-4002"), "{args:?}: {doc:#}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), broken, "{args:?}");
        }
    }
}

#[test]
fn protected_environments_refuse_update_lock_even_with_a_current_lock() {
    let f = Fixture::new("kubernetes-api-management");
    json(&f, &["lock"]);
    let before = std::fs::read(f.dir.join("ferrum-stack.lock")).unwrap();
    for cmd in ["render", "plan"] {
        let (code, doc) = json(&f, &[cmd, "--env", "production", "--update-lock"]);
        assert_eq!(code, 5, "{cmd}: {doc:#}");
        assert!(doc.to_string().contains("BST-4003"), "{cmd}: {doc:#}");
    }
    assert_eq!(
        before,
        std::fs::read(f.dir.join("ferrum-stack.lock")).unwrap()
    );
    // The same flag is accepted outside protected environments.
    let (code, doc) = json(&f, &["render", "--env", "staging", "--update-lock"]);
    assert_eq!(code, 0, "{doc:#}");
}

#[test]
fn render_and_plan_documents() {
    let f = Fixture::new("kubernetes-api-management");
    json(&f, &["lock"]);
    let (code, doc) = json(&f, &["render", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "RenderResult");
    assert_eq!(doc["targets"][0]["type"], "kubernetes");

    let (code, plan) = json(&f, &["plan", "--env", "staging"]);
    assert_eq!(code, 0, "{plan:#}");
    assert_eq!(plan["kind"], "Plan");
    for s in plan["steps"].as_array().unwrap() {
        for k in [
            "id",
            "target",
            "action",
            "tool",
            "command",
            "dependsOn",
            "ownership",
            "destructive",
        ] {
            assert!(s.get(k).is_some(), "step lacks {k}: {s:#}");
        }
    }
    // Plans carry commands, never secret values.
    let text = plan.to_string();
    assert!(!text.contains("BEGIN"), "{text}");
}

/// A plan shows what `render` warns about for the selected targets, in text and JSON.
#[test]
fn plan_shows_the_render_diagnostics() {
    let mut codes = std::collections::BTreeSet::new();
    for (fixture, env) in [
        ("distributed-monitoring", "production"),
        ("kubernetes-gateway-monitoring", "dev"),
        ("kubernetes-api-management", "staging"),
    ] {
        let f = Fixture::new(fixture);
        json(&f, &["lock"]);
        let (_, inventory) = json(&f, &["inventory", "--env", env]);
        let targets: Vec<String> = inventory["environments"][0]["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        let mut selections = vec![vec!["--env", env]];
        selections.extend(targets.iter().map(|t| vec!["--env", env, "--target", t]));
        for sel in &selections {
            let (code, render) = json(&f, &[&["render"][..], sel].concat());
            assert_eq!(code, 0, "{render:#}");
            let (code, plan) = json(&f, &[&["plan"][..], sel].concat());
            assert_eq!(code, 0, "{plan:#}");
            assert_eq!(plan["diagnostics"], render["diagnostics"], "{sel:?}");
            let out = bin()
                .args(["--stack", f.stack().to_str().unwrap()])
                .args(["--state-dir", f.state().to_str().unwrap()])
                .arg("plan")
                .args(sel)
                .output()
                .unwrap();
            let text = String::from_utf8(out.stdout).unwrap();
            for d in plan["diagnostics"].as_array().unwrap() {
                let (code, message) = (d["code"].as_str().unwrap(), d["message"].as_str().unwrap());
                assert!(
                    text.contains(code) && text.contains(message),
                    "{d:#}\n{text}"
                );
                codes.insert(code.to_string());
            }
        }
    }
    assert!(
        codes.contains("BST-4106") && codes.contains("BST-4107"),
        "{codes:?}"
    );
}

/// `build nexus` works in a directory without a stack, for the current suite; naming a stack that
/// is not there, even the default one, is an error.
#[test]
fn build_nexus_takes_the_current_suite_only_without_a_stack() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    let (bash, called) = (tools.path().join("bash"), tools.path().join("called"));
    let script = format!("#!/bin/sh\necho called > '{}'\nexit 1\n", called.display());
    std::fs::write(&bash, script).unwrap();
    std::fs::set_permissions(&bash, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", tools.path().display());
    let build = |args: &[&str]| {
        let out = bin()
            .current_dir(dir.path())
            .env("PATH", &path)
            .args(["-o", "json", "build", "nexus"])
            .args(args)
            .output()
            .unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let doc = build(&["--stack", "ferrum-stack.yaml"]);
    assert_eq!(doc["code"], "BST-1004", "{doc:#}");
    assert!(!called.exists(), "{doc:#}");
    // An environment of which stack?
    let doc = build(&["--env", "dev"]);
    assert_eq!(doc["code"], "BST-1004", "{doc:#}");
    assert!(!called.exists(), "{doc:#}");
    let doc = build(&[]);
    assert_ne!(doc["code"], "BST-1004", "{doc:#}");
    assert!(called.exists(), "{doc:#}");
}

/// `run-acceptance.sh` runs from a directory of its own and sees only the variables Bastion hands
/// on: a load test gets the caller's document, and without one it says what is missing.
#[test]
fn a_load_test_uses_the_openapi_document_of_the_caller() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("local-compose");
    edit(
        &f,
        "  products:\n",
        "  products:\n    anvil: {acceptance: true, load: {enabled: true}}\n",
    );
    json(&f, &["lock"]);
    let tools = f.dir.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let services: String = ["edge", "postgres", "foundry"]
        .iter()
        .map(|s| {
            format!(r#"{{"Service":"{s}","State":"running","Health":"healthy","Image":"{s}"}}"#)
                + "\n"
        })
        .collect();
    std::fs::write(tools.join("services"), services).unwrap();
    let log = tools.join("anvil.log");
    for (tool, script) in [
        (
            "docker",
            format!(
                "#!/bin/sh\ncase \"$*\" in *'ps --all --format json'*) cat '{}/services' ;; esac\n",
                tools.display()
            ),
        ),
        // Refuses its first command, so the script stops there: only what it was handed counts.
        (
            "anvil",
            format!(
                "#!/bin/sh\nexec >> '{}'\necho \"$BASTION_ANVIL_OPENAPI\"\ncat \"$BASTION_ANVIL_OPENAPI\"\nexit 3\n",
                log.display()
            ),
        ),
    ] {
        let path = tools.join(tool);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(f.dir.join("routes.yaml"), "openapi: 3.0.3\n").unwrap();
    let deploy = |document: Option<&str>| {
        let mut c = bin();
        c.current_dir(&f.dir)
            .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
            .env_remove("BASTION_ANVIL_OPENAPI")
            .args(["--stack", "ferrum-stack.yaml", "--non-interactive"])
            .args(["-o", "json", "deploy", "--env", "dev", "--allow-load-test"]);
        if let Some(d) = document {
            c.env("BASTION_ANVIL_OPENAPI", d);
        }
        let out = c.output().unwrap();
        serde_json::from_slice::<Value>(&out.stdout)
            .unwrap()
            .to_string()
    };
    let doc = deploy(None);
    assert!(
        doc.contains("the load test needs BASTION_ANVIL_OPENAPI"),
        "{doc}"
    );
    assert!(!log.exists(), "{doc}");
    let doc = deploy(Some("routes.yaml"));
    let seen = std::fs::read_to_string(&log).unwrap_or_else(|_| panic!("{doc}"));
    // A copy of Bastion's own, for this run only: the caller's file can change after the check.
    let (first, content) = seen.split_once('\n').unwrap();
    assert!(std::path::Path::new(first).is_absolute(), "{first}");
    assert!(!first.ends_with("/routes.yaml"), "{first}");
    assert!(content.starts_with("openapi: 3.0.3\n"), "{content}");
    assert!(!std::path::Path::new(first).exists(), "{first}");
    // Refused before Anvil starts: a file that is not there, and documents whose requests would go
    // to another server than the gateway.
    std::fs::remove_file(&log).unwrap();
    let other = "servers: [{url: 'https://other.example.com'}]";
    for (name, item, why) in [
        ("missing.yaml", None, "is not a readable file: "),
        (
            "path.yaml",
            Some(format!("{{{other}, get: {{}}}}")),
            "the path /orders (/paths/~1orders/servers)",
        ),
        (
            "operation.yaml",
            Some(format!("{{get: {{{other}}}}}")),
            "the path /orders (/paths/~1orders/get/servers)",
        ),
    ] {
        if let Some(item) = item {
            let text = format!("openapi: 3.0.3\npaths: {{/orders: {item}}}\n");
            std::fs::write(f.dir.join(name), text).unwrap();
        }
        let doc = deploy(Some(name));
        assert!(doc.contains("BASTION_ANVIL_OPENAPI "), "{doc}");
        assert!(doc.contains(why), "{doc}");
        assert!(!log.exists(), "{doc}");
    }
}

/// Edge and Nexus keep their databases on one PostgreSQL volume: Edge's size wins, and that of Nexus
/// counts when Edge's has none.
#[test]
fn one_size_applies_to_the_shared_postgres_volume() {
    let size = |edge: &str| {
        let f = Fixture::new("kubernetes-api-management");
        let managed = "engine: postgres, ownership: managed";
        edit(
            &f,
            "  products:\n",
            &format!(
                "  databases:\n    edge: {{{managed}{edge}}}\n    nexus: {{{managed}, storageSize: 20Gi}}\n  products:\n"
            ),
        );
        json(&f, &["lock"]);
        let out = f.dir.join("out");
        let dir = out.display().to_string();
        let (code, doc) = json(&f, &["render", "--env", "staging", "--out", &dir]);
        assert_eq!(code, 0, "{doc:#}");
        let values = common::files_under(&out)
            .into_iter()
            .find(|p| p.ends_with("values/ferrum-postgres.yaml"))
            .unwrap();
        let text = std::fs::read_to_string(out.join(values)).unwrap();
        let line = text.lines().find(|l| l.trim().starts_with("size:"));
        line.unwrap().trim().to_string()
    };
    assert_eq!(size(", storageSize: 5Gi"), "size: 5Gi");
    assert_eq!(size(""), "size: 20Gi");
}

#[test]
fn missing_env_and_unknown_target_are_usage_errors() {
    let f = Fixture::new("kubernetes-api-management");
    json(&f, &["lock"]);
    let (code, doc) = json(&f, &["plan"]);
    assert_eq!(code, 2);
    assert_eq!(doc["kind"], "Error");
    assert!(doc.to_string().contains("BST-1020"), "{doc:#}");
    let (code, doc) = json(&f, &["plan", "--env", "nope"]);
    assert_eq!(code, 2, "{doc:#}");
    let (code, doc) = json(&f, &["plan", "--env", "staging", "--target", "nope"]);
    assert_eq!(code, 2);
    assert!(doc.to_string().contains("BST-1021"), "{doc:#}");
}

#[test]
fn init_writes_starter_and_refuses_overwrite() {
    let tmp = tempfile::tempdir().unwrap();
    let stack = tmp.path().join("ferrum-stack.yaml");
    let out = bin()
        .arg("--stack")
        .arg(&stack)
        .args([
            "init",
            "--profile",
            "gateway",
            "--name",
            "edge",
            "--target",
            "kubernetes",
            "-o",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["kind"], "InitResult");
    assert!(stack.is_file());
    assert!(tmp.path().join("gateway/resources.yaml").is_file());
    // The starter validates as written.
    bin()
        .arg("--stack")
        .arg(&stack)
        .arg("validate")
        .assert()
        .success();
    // Second init refuses to overwrite.
    let out = bin()
        .arg("--stack")
        .arg(&stack)
        .args(["init", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["kind"], "Error");
    assert!(doc.to_string().contains("BST-8001"));
}

fn mode_of(p: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn chmod(p: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn init_keeps_the_mode_of_an_existing_directory() {
    let init = |stack: &std::path::Path| {
        let out = bin()
            .arg("--stack")
            .arg(stack)
            .args(["init", "--profile", "gateway", "--name", "edge"])
            .args(["--target", "kubernetes", "-o", "json"])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(stack.is_file());
    };
    let tmp = tempfile::tempdir().unwrap();
    for mode in [0o700, 0o750, 0o755] {
        let dir = tmp.path().join(format!("stack-{mode:o}"));
        let gateway = dir.join("gateway");
        std::fs::create_dir_all(&gateway).unwrap();
        chmod(&gateway, 0o700);
        chmod(&dir, mode);
        init(&dir.join("ferrum-stack.yaml"));
        assert!(gateway.join("resources.yaml").is_file());
        assert_eq!(mode_of(&dir), mode, "{}", dir.display());
        assert_eq!(mode_of(&gateway), 0o700);
    }
    // A directory that does not exist yet is created, with its parents.
    init(&tmp.path().join("new/nested/ferrum-stack.yaml"));
}

#[test]
fn render_keeps_the_mode_of_an_existing_target_directory() {
    let f = Fixture::new("local-compose");
    let (code, doc) = json(&f, &["render", "--env", "dev", "--update-lock"]);
    assert_eq!(code, 0, "{doc:#}");
    let targets: Vec<std::path::PathBuf> = doc["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["dir"].as_str().unwrap().into())
        .collect();
    assert!(!targets.is_empty());
    for t in &targets {
        chmod(t, 0o700);
    }
    let (code, doc) = json(&f, &["render", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    for t in &targets {
        assert!(t.join("bastion.render.json").is_file());
        assert_eq!(mode_of(t), 0o700, "{}", t.display());
    }
}

#[test]
fn init_starters_validate_or_say_they_are_not_ready() {
    // Issue #46: for every profile/target pair init accepts, the starter either passes validate
    // (init exits 0 and says `next: ferrum-bastion validate ...`) or init says it is not ready,
    // lists the errors and exits as validate does. A managed database on a VM target is refused
    // by validate (BST-3069), not first by render.
    let profiles = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../profiles");
    let mut pairs = Vec::new();
    for entry in std::fs::read_dir(&profiles).unwrap() {
        let file = entry.unwrap().path().join("profile.yaml");
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let doc: Value = serde_norway::from_str(&text).unwrap();
        if doc["metadata"]["status"] == "planned" {
            continue;
        }
        let id = doc["metadata"]["id"].as_str().unwrap().to_string();
        for t in doc["spec"]["supportedTargets"].as_array().unwrap() {
            pairs.push((id.clone(), t.as_str().unwrap().to_string()));
        }
    }
    assert!(pairs.len() > 10, "{pairs:?}");
    let mut not_ready = Vec::new();
    for (profile, target) in &pairs {
        let tmp = tempfile::tempdir().unwrap();
        let stack = tmp.path().join("ferrum-stack.yaml");
        let init = |format: &str| {
            bin()
                .arg("--stack")
                .arg(&stack)
                .args([
                    "init",
                    "--profile",
                    profile,
                    "--target",
                    target,
                    "-o",
                    format,
                ])
                .output()
                .unwrap()
        };
        let out = init("json");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["kind"], "InitResult", "{profile}/{target}: {doc:#}");
        let validate = bin()
            .arg("--stack")
            .arg(&stack)
            .args(["validate", "-o", "json"])
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&validate.stdout).unwrap();
        let ready = doc["ready"].as_bool().unwrap();
        assert_eq!(
            ready,
            report["valid"] == true,
            "{profile}/{target}: {doc:#}\n{report:#}"
        );
        assert_eq!(
            out.status.code(),
            validate.status.code(),
            "{profile}/{target}: init and validate disagree\n{doc:#}\n{report:#}"
        );
        // The human output only points at validate when it would pass.
        std::fs::remove_file(&stack).unwrap();
        let human = String::from_utf8(init("human").stdout).unwrap();
        assert_eq!(
            human.contains("next: ferrum-bastion validate"),
            ready,
            "{profile}/{target}: {human}"
        );
        assert_eq!(
            human.contains("not ready:"),
            !ready,
            "{profile}/{target}: {human}"
        );
        if !ready {
            not_ready.push(format!("{profile}/{target}"));
        }
        if profile == "ai-gateway" && target == "vm" {
            assert!(!ready, "{doc:#}");
            assert!(doc.to_string().contains("BST-3069"), "{doc:#}");
        }
    }
    // Pairs the issue showed working keep working.
    for ok in [
        "local/compose",
        "gateway/compose",
        "gateway/kubernetes",
        "gateway/vm",
    ] {
        assert!(!not_ready.iter().any(|p| p == ok), "{ok}: {not_ready:?}");
    }
}

#[test]
fn catalog_inventory_history_documents() {
    let f = Fixture::new("distributed-fleet");
    let (code, doc) = json(&f, &["catalog"]);
    assert_eq!(code, 0);
    assert_eq!(doc["kind"], "Catalog");
    let (code, doc) = json(&f, &["inventory"]);
    assert_eq!(code, 0);
    assert_eq!(doc["kind"], "Inventory");
    assert!(doc.to_string().contains("ap-south"));
    let (code, doc) = json(&f, &["history", "--env", "production"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "History");
}

/// Issue #108: `inventory` applies `--env` and `--target` as documented and shows the waves.
#[test]
fn inventory_selects_targets_and_shows_waves() {
    let f = Fixture::new("distributed-fleet");
    let names = |doc: &Value| -> Vec<String> {
        doc["environments"][0]["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };
    let (code, doc) = json(&f, &["inventory", "--env", "production"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(names(&doc), ["eu-west", "us-east", "ap-south"], "{doc:#}");
    assert_eq!(
        doc["environments"][0]["waves"],
        serde_json::json!([["eu-west"], ["us-east", "ap-south"]]),
        "{doc:#}"
    );
    let (code, doc) = json(
        &f,
        &["inventory", "--env", "production", "--target", "us-east"],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(names(&doc), ["us-east"], "{doc:#}");
    assert_eq!(
        doc["environments"][0]["waves"],
        serde_json::json!([["us-east"]]),
        "{doc:#}"
    );
    let repeated = ["inventory", "--target", "ap-south", "--target", "eu-west"];
    let (code, doc) = json(&f, &repeated);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(names(&doc), ["eu-west", "ap-south"], "{doc:#}");
    assert_eq!(
        doc["environments"][0]["waves"],
        serde_json::json!([["eu-west"], ["ap-south"]]),
        "{doc:#}"
    );
    // One unknown name refuses the whole selection, with or without --env.
    for (args, error) in [
        (
            &["inventory", "--env", "production", "--target", "wrong"][..],
            "BST-1021",
        ),
        (
            &["inventory", "--target", "us-east", "--target", "wrong"][..],
            "BST-1021",
        ),
        (&["inventory", "--env", "wrong"][..], "BST-1010"),
    ] {
        let (code, doc) = json(&f, args);
        assert_eq!(code, 2, "{args:?}: {doc:#}");
        assert_eq!(doc["kind"], "Error", "{args:?}: {doc:#}");
        assert_eq!(doc["code"], error, "{args:?}: {doc:#}");
    }
    let out = bin()
        .arg("--stack")
        .arg(f.stack())
        .arg("inventory")
        .output()
        .unwrap();
    let human = String::from_utf8(out.stdout).unwrap();
    assert!(human.contains("  wave 1: eu-west\n"), "{human}");
    assert!(human.contains("  wave 2: us-east, ap-south\n"), "{human}");
}

/// A target name that only some environments have selects those environments.
#[test]
fn inventory_target_without_env_selects_the_environments_that_have_it() {
    let f = Fixture::new("vm-gateway");
    let (_, all) = json(&f, &["inventory"]);
    let envs = all["environments"].as_array().unwrap();
    assert!(envs.len() > 1, "{all:#}");
    let has = |e: &Value, t: &str| {
        e["targets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == t)
    };
    let want: Vec<&Value> = envs
        .iter()
        .filter(|e| has(e, "dc2"))
        .map(|e| &e["name"])
        .collect();
    assert!(want.len() < envs.len(), "{all:#}");
    let (code, doc) = json(&f, &["inventory", "--target", "dc2"]);
    assert_eq!(code, 0, "{doc:#}");
    let got: Vec<&Value> = doc["environments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| &e["name"])
        .collect();
    assert_eq!(got, want, "{doc:#}");
}

/// Issue #109: names that are YAML literals stay strings in the starter.
#[test]
fn init_writes_names_as_strings() {
    let load = |stack: &std::path::Path| -> Value {
        serde_norway::from_str(&std::fs::read_to_string(stack).unwrap()).unwrap()
    };
    let init = |stack: &std::path::Path, args: &[&str]| {
        let out = bin()
            .arg("--stack")
            .arg(stack)
            .args(["init", "--profile", "gateway", "--target", "compose"])
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(out.status.code(), Some(0), "{args:?}: {text}");
    };
    let tmp = tempfile::tempdir().unwrap();
    for name in [
        "false", "true", "null", "no", "yes", "on", "off", "y", "edge",
    ] {
        let stack = tmp.path().join(format!("given-{name}/ferrum-stack.yaml"));
        init(&stack, &["--name", name, "--org", name]);
        let doc = load(&stack);
        assert_eq!(doc["metadata"]["name"], name, "{doc:#}");
        assert_eq!(doc["metadata"]["organization"], name, "{doc:#}");
        // Quoted, because YAML 1.1 readers take `no` or `on` for a boolean too.
        let text = std::fs::read_to_string(&stack).unwrap();
        assert!(text.contains(&format!("  name: \"{name}\"\n")), "{text}");
        // The default name is the directory's.
        let stack = tmp.path().join(name).join("ferrum-stack.yaml");
        init(&stack, &[]);
        assert_eq!(load(&stack)["metadata"]["name"], name);
    }
}

/// Issue #106: what each kind of nonzero exit prints with `-o json`.
#[test]
fn json_output_of_nonzero_exits() {
    let f = Fixture::new("vm-gateway");
    let empty = tempfile::tempdir().unwrap();
    // The command line itself is wrong: text on stderr, nothing on stdout.
    for args in [
        &["validate", "-o", "json", "--timeout", "1"][..],
        &["upgrade", "-o", "json"][..],
        &["-o", "json"][..],
    ] {
        let out = bin().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(!out.stderr.is_empty(), "{args:?}");
    }
    // A command that could not run: an Error object.
    let (code, doc) = json(&f, &["plan", "--env", "nope"]);
    assert_eq!((code, &doc["kind"]), (2, &Value::from("Error")), "{doc:#}");
    assert_eq!(doc["exit"], 2, "{doc:#}");
    // A command that ran and found a problem: its own report.
    let (code, doc) = json(&f, &["lock", "--check"]);
    assert_eq!(
        (code, &doc["kind"]),
        (3, &Value::from("LockResult")),
        "{doc:#}"
    );
    let invalid = Fixture::new("invalid-schema");
    let (code, doc) = json(&invalid, &["validate"]);
    assert_eq!(
        (code, &doc["kind"]),
        (2, &Value::from("ValidationReport")),
        "{doc:#}"
    );
    let out = bin()
        .env("PATH", empty.path())
        .arg("--stack")
        .arg(f.stack())
        .args(["doctor", "--env", "staging", "-o", "json"])
        .output()
        .unwrap();
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(6), "{doc:#}");
    assert_eq!(doc["kind"], "DoctorReport", "{doc:#}");
    assert_eq!(doc["ok"], false, "{doc:#}");
}

/// A credential written where a reference belongs is reported by its path, never by its value.
#[test]
fn a_literal_secret_is_never_printed() {
    let f = Fixture::new("local-compose");
    let literal = "literal-credential-0123456789abcdef";
    edit(
        &f,
        "  environments:\n",
        &format!("  secrets:\n    edgeAdminJwt: {literal}\n  environments:\n"),
    );
    for args in [
        &["validate"][..],
        &["lock"][..],
        &["plan", "--env", "dev"][..],
        &["render", "--env", "dev"][..],
        &["deploy", "--env", "dev"][..],
        &["status", "--env", "dev"][..],
        &["doctor"][..],
        &["inventory"][..],
    ] {
        for format in ["human", "json"] {
            let out = bin()
                .arg("--stack")
                .arg(f.stack())
                .args(["--non-interactive", "-o", format])
                .args(args)
                .output()
                .unwrap();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(out.status.code(), Some(2), "{args:?} {format}: {text}");
            assert!(!text.contains(literal), "{args:?} {format}: {text}");
            assert!(
                text.contains("/spec/secrets/edgeAdminJwt") && text.contains("is not of type"),
                "{args:?} {format}: {text}"
            );
        }
    }
    // The same for a value that only the merge with an environment's overrides makes invalid.
    let f = Fixture::new("local-compose");
    edit(
        &f,
        "    - name: dev\n",
        &format!(
            "    - name: dev\n      overrides:\n        secrets:\n          edgeAdminJwt: {literal}\n"
        ),
    );
    for args in [&["validate"][..], &["doctor"][..]] {
        let (code, doc) = json(&f, args);
        assert_eq!(code, 2, "{doc:#}");
        assert!(!doc.to_string().contains(literal), "{doc:#}");
    }
}

/// clap keeps only the later value of a global option given on both sides of the command: a
/// selection split that way is refused, so none is lost.
#[test]
fn a_selection_split_around_the_command_is_refused() {
    let f = Fixture::new("distributed-fleet");
    let stack = f.stack().display().to_string();
    let run = |args: &[&str]| {
        let out = bin()
            .current_dir(f.stack().parent().unwrap())
            .args(args)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    for (args, option) in [
        (
            &["--target", "wrong", "inventory", "--target", "us-east"][..],
            "--target",
        ),
        (
            &["--target=us-east", "doctor", "--target=us-east"][..],
            "--target",
        ),
        (
            &["--env", "a", "deploy", "--confirm", "b", "-e", "b"][..],
            "--env",
        ),
        (&["-ea", "-ojson", "inventory", "-eb"][..], "--env"),
        (&["--stack", "a", "validate", "--stack", "b"][..], "--stack"),
        (
            &["--stack", "a", "build", "nexus", "--stack", "b"][..],
            "--stack",
        ),
        (
            &["build", "--target", "a", "nexus", "--target", "b"][..],
            "--target",
        ),
    ] {
        let (code, stdout, stderr) = run(args);
        assert_eq!(code, Some(2), "{args:?}: {stderr}");
        assert_eq!(stdout, "", "{args:?}");
        assert!(
            stderr.contains(&format!(
                "{option} is given both before and after the command"
            )),
            "{args:?}: {stderr}"
        );
    }
    // On one side, every target counts, and an unknown one is still an error.
    let selected = |args: &[&str]| -> Vec<String> {
        let (code, stdout, stderr) = run(args);
        assert_eq!(code, Some(0), "{args:?}: {stderr}");
        let doc: Value = serde_json::from_str(&stdout).unwrap();
        doc["environments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|e| e["targets"].as_array().unwrap())
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };
    let all = selected(&["inventory", "-o", "json"]);
    let (a, b) = (all[0].as_str(), all[1].as_str());
    let two = selected(&["inventory", "-o", "json", "--target", a, "--target", b]);
    assert!(two.contains(&a.to_string()) && two.contains(&b.to_string()));
    assert_eq!(
        selected(&[
            "--target",
            a,
            "--target",
            b,
            "--stack",
            &stack,
            "inventory",
            "-o",
            "json"
        ]),
        two
    );
    let (code, _, stderr) = run(&["--target", "wrong", "--target", a, "inventory"]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("BST-1021"), "{stderr}");
}

/// A string that YAML 1.1 reads as a time, with a tab in it, reaches the generated files as it is.
#[test]
fn a_timestamp_with_a_tab_is_rendered_unchanged() {
    let f = Fixture::new("kubernetes-api-management");
    edit(
        &f,
        "        tls: {mode: generated}",
        "        jwtAudience: \"2026-12-25\\t10:00:00Z\"\n        tls: {mode: generated}",
    );
    json(&f, &["lock"]);
    let out = f.root().join("out");
    let (code, doc) = json(
        &f,
        &["render", "--env", "staging", "--out", out.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{doc:#}");
    let mut seen = 0;
    for rel in common::files_under(&out) {
        let text = std::fs::read_to_string(out.join(&rel)).unwrap_or_default();
        assert!(!text.contains(": quote "), "{rel}: {text}");
        if rel.ends_with(".yaml") && text.contains(r#""2026-12-25\t10:00:00Z""#) {
            seen += 1;
        }
    }
    assert!(seen > 0, "the audience is in no generated file");
}

/// `doctor` without any stack is a tool inventory; a stack that was asked for must exist.
#[test]
fn doctor_without_a_stack_requires_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let doctor = |args: &[&str]| {
        let out = bin()
            .current_dir(dir.path())
            .env("PATH", dir.path())
            .args(args)
            .args(["doctor", "-o", "json"])
            .output()
            .unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code().unwrap(), doc)
    };
    let (code, doc) = doctor(&[]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "DoctorReport", "{doc:#}");
    assert_eq!(doc["stack"], Value::Null, "{doc:#}");
    for t in doc["tools"].as_array().unwrap() {
        assert_eq!(t["required"], false, "{doc:#}");
    }
    // Naming the default path, an environment or a target asks for the stack.
    for args in [
        &["--stack", "ferrum-stack.yaml"][..],
        &["--env", "staging"][..],
        &["--target", "dc1"][..],
    ] {
        let (code, doc) = doctor(args);
        assert_eq!(code, 2, "{args:?}: {doc:#}");
        assert_eq!(doc["code"], "BST-1004", "{args:?}: {doc:#}");
    }
    // `--stack` after the command counts too.
    let out = bin()
        .current_dir(dir.path())
        .args(["doctor", "--stack", "ferrum-stack.yaml"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    // A file at the default path is read, and a broken one is not ignored.
    std::fs::write(dir.path().join("ferrum-stack.yaml"), "not: [yaml\n").unwrap();
    let (code, doc) = doctor(&[]);
    assert_eq!(code, 2, "{doc:#}");
    assert_eq!(doc["code"], "BST-1003", "{doc:#}");
}

#[test]
fn destroy_refusals() {
    // Protected environment without --allow-protected: policy refusal (5), before any tool runs.
    let f = Fixture::new("distributed-fleet");
    json(&f, &["lock"]);
    let (code, doc) = json(
        &f,
        &["destroy", "--env", "production", "--confirm", "production"],
    );
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5201"), "{doc:#}");
    // Non-interactive without --confirm: refused (5).
    let f = Fixture::new("local-compose");
    json(&f, &["lock"]);
    let (code, doc) = json(&f, &["destroy", "--env", "dev"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5202"), "{doc:#}");
    // Wrong confirmation value: refused.
    let (code, _) = json(&f, &["destroy", "--env", "dev", "--confirm", "prod"]);
    assert_eq!(code, 5);
}

#[test]
fn protected_deploy_needs_confirmation() {
    let f = Fixture::new("distributed-fleet");
    json(&f, &["lock"]);
    let (code, doc) = json(&f, &["deploy", "--env", "production"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5101"), "{doc:#}");
}

fn step_ids(plan: &Value) -> Vec<String> {
    plan["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn plan_is_portable_and_pins_the_render() {
    // The same stack in two checkouts plans identically (pipelines compare an approved plan with
    // a fresh one made elsewhere), with no absolute path of the checkout in it.
    let (a, b) = (Fixture::new("local-compose"), Fixture::new("local-compose"));
    // File mode: the resources document is mounted, so it is part of the render.
    for f in [&a, &b] {
        edit(f, LOCAL_COMPOSE_DATABASE_MODE, "      mode: file\n");
    }
    json(&a, &["lock"]);
    json(&b, &["lock"]);
    let (code, pa) = json(&a, &["plan", "--env", "dev"]);
    assert_eq!(code, 0, "{pa:#}");
    let (_, pb) = json(&b, &["plan", "--env", "dev"]);
    assert_eq!(pa, pb);
    let text = pa.to_string();
    assert!(!text.contains(a.dir.to_str().unwrap()), "{pa:#}");
    let digest = pa["renderDigest"].as_str().unwrap();
    assert!(
        digest.starts_with("sha256:") && digest.len() == 71,
        "{digest}"
    );
    // A change to the mounted resources document changes the digest (lock unchanged).
    let res = b.dir.join("gateway/resources.yaml");
    let mut body = std::fs::read_to_string(&res).unwrap();
    body.push_str("# reviewed change\n");
    std::fs::write(&res, body).unwrap();
    let (code, pb) = json(&b, &["plan", "--env", "dev"]);
    assert_eq!(code, 0, "{pb:#}");
    assert_eq!(pa["lockDigest"], pb["lockDigest"]);
    assert_ne!(pa["renderDigest"], pb["renderDigest"]);
}

const LOCAL_COMPOSE_DATABASE_MODE: &str = "      mode: database          # file mode (the profile default) needs no database\n      database: edge\n";

fn edit(f: &Fixture, from: &str, to: &str) {
    let text = std::fs::read_to_string(f.stack()).unwrap();
    assert!(text.contains(from), "{from} not in the stack");
    std::fs::write(f.stack(), text.replacen(from, to, 1)).unwrap();
}

/// Issue #32: the `local` profile supplies `configFile: gateway/resources.yaml`, which a database
/// mode stack never mounts. Its plan neither reads nor hashes that file: identical with the file
/// present, changed or absent.
#[test]
fn database_mode_plan_ignores_the_profiles_resources_document() {
    let f = Fixture::new("local-compose");
    assert!(
        std::fs::read_to_string(f.stack())
            .unwrap()
            .contains(LOCAL_COMPOSE_DATABASE_MODE)
    );
    json(&f, &["lock"]);
    let (code, before) = json(&f, &["plan", "--env", "dev"]);
    assert_eq!(code, 0, "{before:#}");
    let res = f.dir.join("gateway/resources.yaml");
    let mut body = std::fs::read_to_string(&res).unwrap();
    body.push_str("# reviewed change\n");
    std::fs::write(&res, body).unwrap();
    let (code, changed) = json(&f, &["plan", "--env", "dev"]);
    assert_eq!(code, 0, "{changed:#}");
    assert_eq!(before, changed);
    std::fs::remove_dir_all(f.dir.join("gateway")).unwrap();
    let (code, absent) = json(&f, &["plan", "--env", "dev"]);
    assert_eq!(code, 0, "{absent:#}");
    assert_eq!(before, absent);
    assert!(!absent.to_string().contains("BST-9001"), "{absent:#}");
}

#[test]
fn plan_orders_steps_by_contract_and_waves() {
    // One cluster: ownership preflight (read-only) -> namespace -> lease -> secrets -> database
    // -> edge -> foundry -> nexus -> verify, each step depending on the previous one.
    let f = Fixture::new("kubernetes-api-management");
    json(&f, &["lock"]);
    let (code, plan) = json(&f, &["plan", "--env", "staging"]);
    assert_eq!(code, 0, "{plan:#}");
    let ids = step_ids(&plan);
    assert_eq!(
        ids,
        [
            "eu-west/preflight",
            "eu-west/namespace",
            "eu-west/lease",
            "eu-west/secrets",
            "eu-west/database",
            "eu-west/edge",
            "eu-west/foundry",
            "eu-west/nexus",
            "eu-west/verify"
        ]
    );
    for (i, s) in plan["steps"].as_array().unwrap().iter().enumerate().skip(1) {
        assert_eq!(s["dependsOn"], serde_json::json!([ids[i - 1]]), "{s:#}");
    }

    // Fleet: wave 0 (eu-west) completes and verifies before wave 1 (us-east, ap-south) starts;
    // within a cluster the control plane precedes the data plane.
    let f = Fixture::new("distributed-fleet");
    json(&f, &["lock"]);
    let (code, plan) = json(&f, &["plan", "--env", "production"]);
    assert_eq!(code, 0, "{plan:#}");
    let ids = step_ids(&plan);
    let pos = |id: &str| {
        ids.iter()
            .position(|x| x == id)
            .unwrap_or_else(|| panic!("{id} missing: {ids:?}"))
    };
    for t in ["us-east", "ap-south"] {
        assert!(pos("eu-west/verify") < pos(&format!("{t}/preflight")));
        assert!(pos(&format!("{t}/preflight")) < pos(&format!("{t}/namespace")));
        assert!(pos(&format!("{t}/edge-cp")) < pos(&format!("{t}/edge-dp")));
        let first = plan["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == format!("{t}/preflight"))
            .unwrap();
        assert_eq!(first["dependsOn"], serde_json::json!(["eu-west/verify"]));
        assert_eq!(first["wave"], 1);
    }
    assert!(pos("eu-west/edge-cp") < pos("eu-west/edge-dp"));
    // Plans never contain destructive steps for a deployment.
    assert!(
        plan["steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["destructive"] == false)
    );
}

/// A `local`-profile stack with Nexus enabled on one target (`target` is the YAML of its body).
fn local_nexus_stack(f: &Fixture, nexus_extra: &str, target: &str) {
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    let suite = stack
        .lines()
        .find_map(|l| l.trim().strip_prefix("suite: "))
        .unwrap()
        .trim_matches('"')
        .to_string();
    std::fs::write(
        f.stack(),
        format!(
            "apiVersion: {API}\nkind: FerrumStack\nmetadata: {{name: demo, organization: example}}\nspec:\n  suite: \"{suite}\"\n  profile: local\n  products:\n    edge: {{enabled: true}}\n    nexus:\n      enabled: true\n      image: {{reference: \"registry.example/ferrum-nexus@sha256:0000000000000000000000000000000000000000000000000000000000000000\"}}\n{nexus_extra}  environments:\n    - name: dev\n      targets:\n        - name: local\n{target}"
        ),
    )
    .unwrap();
}

/// Render `dev` of `f` and return the text of `rel` in the `local` target's directory.
fn render_local(f: &Fixture, rel: &str) -> String {
    let (code, doc) = json(f, &["render", "--env", "dev", "--update-lock"]);
    assert_eq!(code, 0, "{doc:#}");
    let dir = doc["targets"][0]["dir"].as_str().unwrap();
    std::fs::read_to_string(std::path::Path::new(dir).join(rel)).unwrap()
}

#[test]
fn local_compose_nexus_public_url_follows_the_published_port() {
    // Issue #48: the `local` profile pinned publicUrl to 127.0.0.1:8787, so moving Nexus to
    // another host port left NEXUS_PUBLIC_URL (e-mail links) pointing at a closed port.
    let compose = |ports: &str| {
        format!("          type: compose\n          compose:\n            ports: {ports}\n")
    };
    let f = Fixture::new("local-compose");
    local_nexus_stack(&f, "", &compose("{nexus: 18787}"));
    let env = render_local(&f, "bastion.env");
    assert!(env.contains("\nFERRUM_NEXUS_PORT=18787\n"), "{env}");
    assert!(
        env.contains("\nFERRUM_NEXUS_PUBLIC_URL=http://127.0.0.1:18787\n"),
        "{env}"
    );

    let f = Fixture::new("local-compose");
    local_nexus_stack(&f, "", &compose("{}"));
    let env = render_local(&f, "bastion.env");
    assert!(
        env.contains("\nFERRUM_NEXUS_PUBLIC_URL=http://127.0.0.1:8787\n"),
        "{env}"
    );

    // An explicit publicUrl (or hostname) still wins over the port-derived origin.
    let f = Fixture::new("local-compose");
    local_nexus_stack(
        &f,
        "      publicUrl: https://portal.example.com\n",
        &compose("{nexus: 18787}"),
    );
    let env = render_local(&f, "bastion.env");
    assert!(
        env.contains("\nFERRUM_NEXUS_PUBLIC_URL=https://portal.example.com\n"),
        "{env}"
    );
    let f = Fixture::new("local-compose");
    local_nexus_stack(
        &f,
        "      hostname: portal.example.com\n",
        &compose("{nexus: 18787}"),
    );
    let env = render_local(&f, "bastion.env");
    assert!(
        env.contains("\nFERRUM_NEXUS_PUBLIC_URL=https://portal.example.com\n"),
        "{env}"
    );
}

#[test]
fn local_kubernetes_nexus_keeps_the_loopback_public_url() {
    // Without the profile's publicUrl, the local profile on Kubernetes still renders the loopback
    // origin it had (the chart refuses an empty publicUrl); an explicit value wins.
    let k8s = "          type: kubernetes\n          kubernetes: {context: kind-test, namespace: ferrum}\n";
    let f = Fixture::new("local-compose");
    local_nexus_stack(&f, "", k8s);
    let values = render_local(&f, "values/ferrum-nexus.yaml");
    assert!(
        values.contains("\npublicUrl: http://127.0.0.1:8787\n"),
        "{values}"
    );
    let f = Fixture::new("local-compose");
    local_nexus_stack(&f, "      publicUrl: https://portal.example.com\n", k8s);
    let values = render_local(&f, "values/ferrum-nexus.yaml");
    assert!(
        values.contains("\npublicUrl: https://portal.example.com\n"),
        "{values}"
    );
}

/// A recorded build shows that the stack's Nexus image came from another commit than the suite
/// pins: every command that would lock or ship it refuses, and `destroy` stays usable.
#[test]
fn a_nexus_image_of_another_commit_is_refused_until_it_is_replaced() {
    let f = Fixture::new("kubernetes-api-management");
    let lock = f.dir.join("ferrum-stack.lock");
    f.lock();
    let before = std::fs::read(&lock).unwrap();
    let builds = f.state().join("builds");
    std::fs::create_dir_all(&builds).unwrap();
    let record = |commit: &str| {
        std::fs::write(
            builds.join("nexus-0.9.0.json"),
            serde_json::json!({
                "product": "nexus",
                "version": "0.9.0",
                "commit": commit,
                "reference": format!("registry.example.com/ferrum/ferrum-nexus@sha256:{}", "0".repeat(64)),
                "builtAt": "2026-12-07T00:00:00Z"
            })
            .to_string(),
        )
        .unwrap();
    };
    record(&"b".repeat(40));
    let locking: &[&[&str]] = &[
        &["lock"],
        &["lock", "--check"],
        &["render", "--env", "staging"],
        &["plan", "--env", "staging"],
        &["deploy", "--env", "staging"],
    ];
    for args in locking {
        let (code, out, err) = f.run(&FakeRunner::new(), args);
        assert_eq!(code, 3, "{args:?}: {out}{err}");
        assert!(err.contains("BST-2006"), "{args:?}: {err}");
        assert!(err.contains("build nexus --push"), "{args:?}: {err}");
    }
    assert_eq!(std::fs::read(&lock).unwrap(), before);
    let (_, out, err) = f.run(
        &FakeRunner::new(),
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert!(!format!("{out}{err}").contains("BST-2006"), "{out}{err}");
    // the same digest recorded for the pinned commit is accepted
    let pinned: serde_json::Value = serde_json::from_slice(&before).unwrap();
    record(pinned["products"]["nexus"]["commit"].as_str().unwrap());
    let (code, out, err) = f.run(&FakeRunner::new(), &["lock", "--check"]);
    assert_eq!(code, 0, "{out}{err}");
}
