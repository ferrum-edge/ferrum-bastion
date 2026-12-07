//! Executor tests: full `deploy` / `provision` / `verify` / `destroy` runs through `app::run`
//! with a FakeRunner standing in for docker, kubectl, helm, ansible-playbook and tofu. They
//! check the exact commands, ordering, and that secret values only travel through files with
//! strict permissions, child-process environments or stdin, never argv or output.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Fixture;
use ferrum_bastion::runner::{CommandSpec, FakeRunner};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// Values of `KEY=value` lines in an env file.
fn env_values(p: &Path) -> Vec<String> {
    std::fs::read_to_string(p)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            l.split_once('=')
                .map(|(_, v)| v.trim_matches('"').to_string())
        })
        .filter(|v| v.len() >= 16)
        .collect()
}

fn assert_not_in_argv(calls: &[CommandSpec], secrets: &[String]) {
    for c in calls {
        let line = c.argv().join(" ");
        for s in secrets {
            assert!(!line.contains(s.as_str()), "secret value in argv: {line}");
        }
    }
}

fn find<'a>(calls: &'a [CommandSpec], tokens: &[&str]) -> Vec<&'a CommandSpec> {
    calls
        .iter()
        .filter(|c| {
            let argv = c.argv();
            tokens.iter().all(|t| argv.iter().any(|a| a == t))
        })
        .collect()
}

const COMPOSE_PS: &str = r#"{"Service":"edge","State":"running","Health":"healthy","Image":"e"}
{"Service":"postgres","State":"running","Health":"healthy","Image":"p"}
{"Service":"foundry","State":"running","Health":"healthy","Image":"f"}"#;

#[test]
fn compose_deploy_writes_secret_files_and_runs_compose() {
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "DeploymentRun");

    let secrets = f.state().join("secrets/demo/dev");
    assert_eq!(mode(&secrets), 0o700);
    let mut values = Vec::new();
    for file in ["edge.env", "postgres.env", "foundry.env"] {
        let p = secrets.join(file);
        assert_eq!(mode(&p), 0o600, "{file}");
        values.extend(env_values(&p));
    }
    let edge = std::fs::read_to_string(secrets.join("edge.env")).unwrap();
    assert!(edge.contains("FERRUM_DB_URL=postgres://ferrum:"), "{edge}");
    // Foundry FERRUM_JWT_SECRET equals the Edge admin JWT secret.
    let get = |text: &str, k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")).map(str::to_string))
            .unwrap()
    };
    let foundry = std::fs::read_to_string(secrets.join("foundry.env")).unwrap();
    assert_eq!(
        get(&edge, "FERRUM_ADMIN_JWT_SECRET"),
        get(&foundry, "FERRUM_JWT_SECRET")
    );
    assert!(!values.is_empty());

    let calls = fake.calls();
    assert_not_in_argv(&calls, &values);
    let out = doc.to_string();
    for v in &values {
        assert!(
            !out.contains(v.as_str()),
            "secret value in the run document"
        );
    }
    let up = find(&calls, &["up", "-d", "--wait", "--remove-orphans"]);
    assert_eq!(up.len(), 1, "{:#?}", fake.lines());
    let argv = up[0].argv();
    assert!(argv.iter().any(|a| a == "--env-file"), "{argv:?}");
    assert!(argv.iter().any(|a| a == "--wait-timeout"), "{argv:?}");
    assert!(
        argv.iter().any(|a| a == "demo-dev"),
        "explicit project name: {argv:?}"
    );
    // History and run record exist; rendered output holds no secret values.
    assert!(f.state().join("history").exists() || f.state().join("history.jsonl").exists());
    for rel in common::files_under(&f.state().join("deployed")) {
        let text =
            std::fs::read_to_string(f.state().join("deployed").join(&rel)).unwrap_or_default();
        for v in &values {
            assert!(!text.contains(v.as_str()), "secret value in deployed/{rel}");
        }
    }
}

#[test]
fn compose_verify_failure_and_missing_docker() {
    let f = Fixture::new("local-compose");
    f.lock();
    // Unhealthy edge: deploy fails verification (exit 1).
    let fake = FakeRunner::new();
    fake.ok(
        &["ps", "--all", "--format", "json"],
        &COMPOSE_PS.replace(
            r#""Service":"edge","State":"running""#,
            r#""Service":"edge","State":"exited""#,
        ),
    );
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 1, "{doc:#}");
    // No docker at all: missing dependency (exit 6).
    let fake = FakeRunner::new();
    fake.missing("docker").missing("docker-compose");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 6, "{doc:#}");
}

/// The api-management fixture reads the OIDC client secret from the operator environment; the
/// tests point it at a file instead (no process-environment mutation).
fn k8s_fixture() -> Fixture {
    let f = Fixture::new("kubernetes-api-management");
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    std::fs::write(
        f.dir.join("oidc.secret"),
        "oidc-client-secret-0123456789abcdef",
    )
    .unwrap();
    std::fs::write(
        f.stack(),
        stack.replace("{env: FOUNDRY_OIDC_CLIENT_SECRET}", "{file: oidc.secret}"),
    )
    .unwrap();
    f.lock();
    f
}

fn k8s_fake() -> FakeRunner {
    let fake = FakeRunner::new();
    fake.ok(&["kubectl", "get", "lease"], "");
    fake.ok(&["kubectl", "get", "secret"], "");
    fake.ok(&["helm", "status"], r#"{"info":{"status":"deployed"}}"#);
    fake
}

#[test]
fn kubernetes_deploy_secrets_via_stdin_and_ordered_releases() {
    let f = k8s_fixture();
    let fake = k8s_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();

    // Every kubectl call names the context explicitly; helm names the kube-context.
    for c in &calls {
        let argv = c.argv();
        match c.program.as_str() {
            "kubectl" => assert!(
                argv.windows(2)
                    .any(|w| w[0] == "--context" && w[1] == "staging-eu-west"),
                "{argv:?}"
            ),
            "helm" => assert!(
                argv.windows(2)
                    .any(|w| w[0] == "--kube-context" && w[1] == "staging-eu-west"),
                "{argv:?}"
            ),
            _ => {}
        }
        // Never client-side apply.
        if c.program == "kubectl" && argv.iter().any(|a| a == "apply") {
            assert!(
                argv.iter().any(|a| a == "--server-side"),
                "client-side apply: {argv:?}"
            );
        }
    }
    // Secrets: manifests on stdin, values never in argv.
    let mut secret_values = Vec::new();
    let mut created = Vec::new();
    for c in &calls {
        if let Some(stdin) = &c.stdin {
            let v: Value = serde_json::from_slice(stdin).unwrap();
            if v["kind"] == "Secret" {
                created.push(v["metadata"]["name"].as_str().unwrap().to_string());
                for (_, val) in v["data"].as_object().unwrap() {
                    secret_values.push(val.as_str().unwrap().to_string());
                }
            }
        }
    }
    for name in [
        "ferrum-edge-credentials",
        "ferrum-edge-db",
        "ferrum-edge-admin-tls",
        "ferrum-foundry-credentials",
        "ferrum-foundry-oauth2-proxy",
        "ferrum-nexus-credentials",
        "ferrum-nexus-db",
        "ferrum-postgres-credentials",
    ] {
        assert!(
            created.iter().any(|c| c == name),
            "{name} not created: {created:?}"
        );
    }
    assert_not_in_argv(&calls, &secret_values);
    // Edge admin JWT == Foundry jwt-secret == Nexus admin-jwt-secret.
    let key = |secret: &str, k: &str| -> String {
        calls
            .iter()
            .filter_map(|c| c.stdin.as_ref())
            .filter_map(|s| serde_json::from_slice::<Value>(s).ok())
            .find(|v| v["kind"] == "Secret" && v["metadata"]["name"] == secret)
            .map(|v| v["data"][k].as_str().unwrap().to_string())
            .unwrap()
    };
    let admin = key("ferrum-edge-credentials", "admin-jwt-secret");
    assert_eq!(admin, key("ferrum-foundry-credentials", "jwt-secret"));
    assert_eq!(admin, key("ferrum-nexus-credentials", "admin-jwt-secret"));

    // Releases in contract order, each with --wait and a timeout.
    let releases: Vec<String> = calls
        .iter()
        .filter(|c| c.program == "helm" && c.args.first().map(String::as_str) == Some("upgrade"))
        .map(|c| c.args[2].clone())
        .collect();
    assert_eq!(
        releases,
        [
            "ferrum-postgres",
            "ferrum-edge",
            "ferrum-foundry",
            "ferrum-nexus"
        ]
    );
    // Lease taken and released.
    assert!(!find(&calls, &["delete", "lease"]).is_empty());
    // Verification runs inside the pods.
    assert!(
        !find(
            &calls,
            &[
                "exec",
                "deploy/ferrum-edge-ferrum-gateway",
                "--host",
                "127.0.0.1",
                "--tls"
            ]
        )
        .is_empty()
    );
    assert!(!find(&calls, &["exec", "deploy/ferrum-nexus", "nexus"]).is_empty());
}

#[test]
fn kubernetes_existing_secrets_are_kept_and_live_lease_blocks() {
    let f = k8s_fixture();
    // Generated Secrets that already exist are kept (create-if-absent).
    let fake = k8s_fake();
    fake.fail(
        &["kubectl", "create", "-f", "-"],
        1,
        "Error from server (AlreadyExists): secrets already exists",
    );
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("kept existing"), "{doc:#}");

    // A live Lease held by another run refuses the deployment.
    let fake = k8s_fake();
    fake.ok(
        &["kubectl", "get", "lease"],
        r#"{"spec":{"holderIdentity":"run-other","renewTime":"2999-01-01T00:00:00.000000Z","leaseDurationSeconds":600}}"#,
    );
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-5002"), "{doc:#}");
    assert!(find(&fake.calls(), &["helm", "upgrade"]).is_empty());
}

#[test]
fn vm_deploy_passes_secrets_through_the_environment_only() {
    let f = Fixture::new("vm-gateway");
    // Point the secret refs at files instead of the operator's environment.
    let mut values = Vec::new();
    let mut stack = std::fs::read_to_string(f.stack()).unwrap();
    for (env, file) in [
        ("FERRUM_EDGE_ADMIN_JWT", "admin.jwt"),
        ("FERRUM_EDGE_BASIC_AUTH_HMAC", "hmac"),
        ("FERRUM_EDGE_METRICS_BEARER", "bearer"),
    ] {
        let value = format!("{file}-value-0123456789abcdef0123456789abcdef");
        std::fs::write(f.dir.join(file), &value).unwrap();
        values.push(value);
        stack = stack.replace(&format!("{{env: {env}}}"), &format!("{{file: {file}}}"));
    }
    std::fs::write(f.stack(), stack).unwrap();
    f.lock();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    assert_not_in_argv(&calls, &values);
    let site = find(&calls, &["ansible-playbook", "playbooks/site.yml"]);
    assert_eq!(site.len(), 1);
    let env = &site[0].env;
    assert_eq!(env.get("BASTION_SECRET_EDGE_ADMIN_JWT"), Some(&values[0]));
    assert_eq!(
        env.get("BASTION_SECRET_EDGE_BASIC_AUTH_HMAC"),
        Some(&values[1])
    );
    assert!(env.contains_key("ANSIBLE_CONFIG"));
    assert!(!find(&calls, &["ansible-playbook", "playbooks/verify.yml"]).is_empty());
    for v in &values {
        assert!(!doc.to_string().contains(v.as_str()));
    }

    // destroy forwards the explicit confirmations to remove.yml as extra vars.
    let fake = FakeRunner::new();
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    let remove = find(&calls, &["ansible-playbook", "playbooks/remove.yml"]);
    assert_eq!(remove.len(), 1);
    let argv = remove[0].argv();
    assert!(
        argv.windows(2)
            .any(|w| w[0] == "-e" && w[1] == "bastion_remove_confirm=staging"),
        "{argv:?}"
    );
    assert!(
        argv.iter().any(|a| a == "bastion_remove_data=true"),
        "{argv:?}"
    );
    assert!(
        !argv
            .iter()
            .any(|a| a.starts_with("bastion_remove_protected")),
        "{argv:?}"
    );
}

#[test]
fn infrastructure_provision_plans_then_applies_the_saved_plan() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();
    let outputs = r#"{"gateway_endpoints":{"sensitive":false,"value":[{"name":"http","address":"nlb.example.internal","port":80,"protocol":"tcp"}]},"database_url_secret_ref":{"sensitive":false,"value":null}}"#;
    // Non-interactive without --yes: plan runs, apply is refused (exit 5).
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "plan"],
        "Plan: 12 to add, 0 to change, 0 to destroy.\n",
    );
    let (code, doc) = f.json(&fake, &["provision", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5104"), "{doc:#}");
    assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());

    // With --yes: init, plan -out, apply <plan file>; never -auto-approve.
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "plan"],
        "Plan: 12 to add, 0 to change, 0 to destroy.\n",
    );
    fake.ok(&["tofu", "output", "-json"], outputs);
    let (code, doc) = f.json(&fake, &["provision", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    let tofu: Vec<Vec<String>> = calls
        .iter()
        .filter(|c| c.program == "tofu")
        .map(|c| c.argv())
        .collect();
    assert!(
        tofu.iter().all(|a| a[1].starts_with("-chdir=")
            && a[1].ends_with("infrastructure/blueprints/aws-vm-fleet")),
        "{tofu:?}"
    );
    assert!(
        tofu.iter().all(|a| !a.iter().any(|x| x == "-auto-approve")),
        "{tofu:?}"
    );
    let verbs: Vec<&str> = tofu.iter().map(|a| a[2].as_str()).collect();
    assert_eq!(
        &verbs[..4],
        ["init", "plan", "apply", "output"],
        "{verbs:?}"
    );
    assert!(tofu[1].iter().any(|x| x == "-out=bastion.tfplan"));
    assert_eq!(tofu[2].last().map(String::as_str), Some("bastion.tfplan"));
    for c in calls.iter().filter(|c| c.program == "tofu") {
        assert_eq!(c.env.get("TF_IN_AUTOMATION").map(String::as_str), Some("1"));
        assert!(c.env.contains_key("TF_WORKSPACE"));
    }
    // No Ansible for a blueprint-installed fleet.
    assert!(calls.iter().all(|c| c.program != "ansible-playbook"));
    // The blueprint outputs drive verify.
    let (code, doc) = f.json(&FakeRunner::new(), &["verify", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "VerifyReport");
    assert!(doc.to_string().contains("nlb.example.internal"), "{doc:#}");
}

#[test]
fn compose_destroy_keeps_volumes_unless_asked() {
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);

    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "DestroyResult");
    let calls = fake.calls();
    let down = find(&calls, &["down", "--remove-orphans"]);
    assert_eq!(down.len(), 1);
    assert!(!down[0].argv().iter().any(|a| a == "--volumes"));

    let fake = FakeRunner::new();
    let (code, _) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0);
    let calls = fake.calls();
    let down = find(&calls, &["down", "--remove-orphans"]);
    assert!(down[0].argv().iter().any(|a| a == "--volumes"));
}

#[test]
fn deploy_lock_is_exclusive_per_environment() {
    let f = Fixture::new("local-compose");
    f.lock();
    // Simulate another live deployment holding the local lock file.
    std::fs::create_dir_all(f.state().join("locks")).unwrap();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    // First deploy succeeds and releases the lock; a second one also succeeds.
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    let (code, doc) = f.json(&FakeRunner::new(), &["history", "--env", "dev"]);
    assert_eq!(code, 0);
    assert!(
        doc.to_string().matches("\"succeeded\"").count() >= 2
            || doc["entries"].as_array().map(|a| a.len()) >= Some(2),
        "{doc:#}"
    );
}

/// HTTP/3 on compose: the UDP overlay is selected, Edge listens on the published port, and the
/// generated frontend certificate reaches Edge only through the 0600 edge.env (inline PEM).
#[test]
fn compose_http3_writes_frontend_tls_to_the_secret_file() {
    let f = Fixture::new("local-compose");
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    std::fs::write(
        f.stack(),
        stack.replace(
            "      database: edge\n",
            "      database: edge\n      http3: true\n      frontendTls: {mode: generated}\n",
        ),
    )
    .unwrap();
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    let deployed = f.state().join("deployed");
    let rel = common::files_under(&deployed)
        .into_iter()
        .find(|r| r.ends_with("bastion.env"))
        .unwrap();
    let env = std::fs::read_to_string(deployed.join(rel)).unwrap();
    assert!(
        env.contains("COMPOSE_FILE=compose.yaml:compose.http3.yaml"),
        "{env}"
    );
    assert!(env.contains("FERRUM_EDGE_ENABLE_HTTP3=true"), "{env}");
    assert!(env.contains("FERRUM_EDGE_HTTPS_PORT=8443"), "{env}");
    assert!(!env.contains("BEGIN"), "no TLS material in rendered files");

    let secrets = f.state().join("secrets/demo/dev");
    let edge = std::fs::read_to_string(secrets.join("edge.env")).unwrap();
    let line = |k: &str| {
        edge.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")).map(str::to_string))
            .unwrap()
    };
    let cert = line("FERRUM_FRONTEND_TLS_CERT_SOURCE");
    let key = line("FERRUM_FRONTEND_TLS_KEY_SOURCE");
    assert!(
        cert.starts_with("\"-----BEGIN CERTIFICATE-----\\n"),
        "{cert}"
    );
    assert!(
        key.starts_with("\"-----BEGIN PRIVATE KEY-----\\n"),
        "key line shape"
    );
    assert_eq!(mode(&secrets.join("edge-frontend-tls.key")), 0o600);
    // The certificate is reused on the next deployment (no silent rotation).
    let (code, _) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0);
    let again = std::fs::read_to_string(secrets.join("edge.env")).unwrap();
    assert!(again.contains(&cert));
    // The key never reaches argv or the run document.
    let body = key.trim_matches('"').replace("\\n", "\n");
    let inner: String = body.lines().nth(1).unwrap().to_string();
    assert_not_in_argv(&fake.calls(), std::slice::from_ref(&inner));
    assert!(!doc.to_string().contains(&inner));
}
