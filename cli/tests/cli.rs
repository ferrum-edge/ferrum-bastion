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
