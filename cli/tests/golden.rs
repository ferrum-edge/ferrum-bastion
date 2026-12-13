//! Golden render tests: the generated parameter files of the fixture stacks must match
//! `tests/golden/<stack>/<env>/<target>/...` byte for byte (after normalising the temporary
//! directory and the lock digest). Bundle files copied verbatim are not part of the golden set.
//!
//! Regenerate after an intended change: `BASTION_UPDATE_GOLDEN=1 cargo test --test golden`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Fixture, files_under};
use ferrum_bastion::runner::FakeRunner;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn golden_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// Replace run-specific values with stable placeholders.
fn normalize(text: &str, root: &Path, lock_digest: &str) -> String {
    text.replace(&root.display().to_string(), "<TMP>")
        .replace(lock_digest, "<LOCK_DIGEST>")
}

/// Render `env` of fixture `name`: (lock digest, [(target dir, generated relative paths)]).
fn render(f: &Fixture, env: &str, out: &Path) -> (String, Vec<(PathBuf, Vec<String>)>) {
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &["render", "--env", env, "--out", &out.display().to_string()],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "RenderResult");
    let mut res = Vec::new();
    for t in doc["targets"].as_array().unwrap() {
        let dir = PathBuf::from(t["dir"].as_str().unwrap());
        let generated = t["generated"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        res.push((dir, generated));
    }
    (doc["lockDigest"].as_str().unwrap().to_string(), res)
}

fn check_golden(name: &str, env: &str) {
    let f = Fixture::new(name);
    f.lock();
    let out = f.root().join("rendered");
    let update = std::env::var_os("BASTION_UPDATE_GOLDEN").is_some();
    let mut mismatches = Vec::new();
    let (digest, targets) = render(&f, env, &out);
    for (dir, generated) in targets {
        let target = dir.file_name().unwrap().to_string_lossy().to_string();
        let gdir = golden_root().join(name).join(env).join(&target);
        let mut expected_files: Vec<String> = Vec::new();
        for rel in &generated {
            let mut text = std::fs::read_to_string(dir.join(rel)).unwrap();
            if rel == "bastion.render.json" {
                // Keep the manifest minus per-file hashes (bundle bytes change independently).
                let mut v: Value = serde_json::from_str(&text).unwrap();
                v.as_object_mut().unwrap().remove("files");
                text = serde_json::to_string_pretty(&v).unwrap() + "\n";
            }
            let text = normalize(&text, &f.root(), &digest);
            let path = gdir.join(rel);
            expected_files.push(rel.clone());
            if update {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, &text).unwrap();
                continue;
            }
            match std::fs::read_to_string(&path) {
                Ok(g) if g == text => {}
                Ok(g) => mismatches.push(format!(
                    "{}:\n{}",
                    path.display(),
                    similar::TextDiff::from_lines(&g, &text)
                        .unified_diff()
                        .header("golden", "rendered")
                )),
                Err(_) => mismatches.push(format!("{} is missing", path.display())),
            }
        }
        if !update && gdir.is_dir() {
            for extra in files_under(&gdir) {
                if !expected_files.contains(&extra) {
                    mismatches.push(format!(
                        "{} is no longer generated",
                        gdir.join(extra).display()
                    ));
                }
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "golden mismatch (BASTION_UPDATE_GOLDEN=1 regenerates):\n{}",
        mismatches.join("\n")
    );
}

#[test]
fn golden_local_compose() {
    check_golden("local-compose", "dev");
}

#[test]
fn golden_kubernetes_api_management() {
    check_golden("kubernetes-api-management", "staging");
}

#[test]
fn golden_kubernetes_api_management_production() {
    check_golden("kubernetes-api-management", "production");
}

#[test]
fn golden_vm_gateway() {
    check_golden("vm-gateway", "staging");
}

#[test]
fn golden_aws_vm_fleet() {
    check_golden("aws-vm-fleet", "staging");
}

#[test]
fn golden_distributed_fleet() {
    check_golden("distributed-fleet", "production");
}

/// ServiceMonitor on Edge releases without Foundry/Nexus (issue #11): the admin Service is
/// enabled for the monitor. tests/e2e/kubernetes/static.sh renders these values with Helm.
#[test]
fn golden_kubernetes_gateway_monitoring() {
    check_golden("kubernetes-gateway-monitoring", "dev");
}

#[test]
fn golden_distributed_monitoring() {
    check_golden("distributed-monitoring", "production");
}

/// Rendering twice (different output directories) yields byte-identical trees, bundle copies
/// included.
#[test]
fn render_is_deterministic() {
    for (name, env) in [
        ("kubernetes-api-management", "staging"),
        ("vm-gateway", "staging"),
        ("local-compose", "dev"),
        ("aws-vm-fleet", "staging"),
    ] {
        let f = Fixture::new(name);
        f.lock();
        let a = f.root().join("a");
        let b = f.root().join("b");
        render(&f, env, &a);
        render(&f, env, &b);
        let fa = files_under(&a);
        assert_eq!(fa, files_under(&b), "{name}: file lists differ");
        for rel in &fa {
            let x = std::fs::read(a.join(rel)).unwrap();
            let y = std::fs::read(b.join(rel)).unwrap();
            assert!(x == y, "{name}: {rel} differs between renders");
        }
    }
}

/// Re-rendering into the same directory replaces Bastion's files and leaves foreign files
/// alone; a directory Bastion did not write is refused.
#[test]
fn render_refuses_foreign_directory() {
    let f = Fixture::new("local-compose");
    f.lock();
    let out = f.root().join("out");
    let target = out.join("demo/dev/local");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("notes.txt"), "mine").unwrap();
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &[
            "render",
            "--env",
            "dev",
            "--out",
            &out.display().to_string(),
        ],
    );
    assert_eq!(code, 2, "{doc:#}");
    assert_eq!(doc["kind"], "Error");
    assert!(doc.to_string().contains("BST-4101"), "{doc:#}");
}

/// HTTP/3 on Kubernetes: the container HTTPS listener equals the Service port (Edge advertises
/// `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"`), the non-root process may bind it, and the
/// frontend certificate Secret is mounted (values profile gateway-http3).
#[test]
fn kubernetes_http3_publishes_the_listener_port() {
    let f = Fixture::new("kubernetes-api-management");
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    assert!(stack.contains("    edge:\n"));
    std::fs::write(
        f.stack(),
        stack.replacen(
            "    edge:\n",
            "    edge:\n      http3: true\n      frontendTls: {mode: existing, kubernetesSecret: shop-edge-tls}\n",
            1,
        ),
    )
    .unwrap();
    f.lock();
    let out = f.root().join("rendered");
    let (_, targets) = render(&f, "staging", &out);
    let (dir, _) = &targets[0];
    let text = std::fs::read_to_string(dir.join("values/ferrum-edge.yaml")).unwrap();
    let v: Value = serde_norway::from_str(&text).unwrap();
    assert_eq!(v["ports"]["proxyHttps"], 443, "{text}");
    assert_eq!(
        v["service"]["httpsPort"], v["ports"]["proxyHttps"],
        "{text}"
    );
    assert_eq!(v["env"]["FERRUM_ENABLE_HTTP3"], "true");
    assert_eq!(
        v["podSecurityContext"]["sysctls"][0]["name"],
        "net.ipv4.ip_unprivileged_port_start"
    );
    assert_eq!(v["podSecurityContext"]["sysctls"][0]["value"], "443");
    assert_eq!(v["tls"]["frontend"]["secretName"], "shop-edge-tls");
    // Admin TLS keeps its own ports entry.
    assert_eq!(v["ports"]["adminHttp"], 0, "{text}");
}

/// Render the gateway-monitoring fixture with `edit` applied to its stack: (render document,
/// parsed `values/ferrum-edge.yaml`).
fn gateway_monitoring_values(edit: impl Fn(&str) -> String) -> (Value, Value) {
    let f = Fixture::new("kubernetes-gateway-monitoring");
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    let edited = edit(&stack);
    assert_ne!(stack, edited, "the edit must change the stack");
    std::fs::write(f.stack(), edited).unwrap();
    f.lock();
    let out = f.root().join("rendered");
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &[
            "render",
            "--env",
            "dev",
            "--out",
            &out.display().to_string(),
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let dir = PathBuf::from(doc["targets"][0]["dir"].as_str().unwrap());
    let text = std::fs::read_to_string(dir.join("values/ferrum-edge.yaml")).unwrap();
    (doc, serde_norway::from_str(&text).unwrap())
}

/// Issue #11: the admin Service is enabled for a ServiceMonitor only. Without a requested monitor
/// the standalone gateway keeps its loopback admin listener and no admin Service.
#[test]
fn standalone_edge_exposes_admin_only_for_a_requested_service_monitor() {
    let (doc, v) = gateway_monitoring_values(|s| {
        s.replace(
            "{enabled: true, serviceMonitor: true}",
            "{enabled: true, serviceMonitor: false}",
        )
    });
    assert_eq!(v["metrics"]["serviceMonitor"]["enabled"], false, "{v:#}");
    assert!(v["admin"].get("service").is_none(), "{v:#}");
    assert!(v["admin"].get("bindAddress").is_none(), "{v:#}");
    assert!(!doc.to_string().contains("BST-4106"), "{doc:#}");
}

/// Without admin TLS a standalone Edge never exposes its plaintext admin listener for a monitor:
/// the ServiceMonitor is disabled with BST-4106 rather than rendered into values Helm refuses.
#[test]
fn standalone_edge_without_admin_tls_disables_the_service_monitor() {
    let (doc, v) = gateway_monitoring_values(|s| {
        s.replace("      admin:\n        tls: {mode: generated}\n", "")
    });
    assert_eq!(v["metrics"]["serviceMonitor"]["enabled"], false, "{v:#}");
    assert!(v["admin"].get("service").is_none(), "{v:#}");
    assert!(v["admin"].get("bindAddress").is_none(), "{v:#}");
    assert!(v["admin"].get("allowInsecureHttp").is_none(), "{v:#}");
    assert!(doc.to_string().contains("BST-4106"), "{doc:#}");
}

/// The same without a metrics bearer token (the custom profile generates none; Prometheus is
/// authorized by `allowedCidrs`): the chart would scrape plaintext admin, which a standalone Edge
/// never exposes for a monitor, so the ServiceMonitor is disabled with BST-4106, not rendered
/// without the admin Service it needs.
#[test]
fn standalone_edge_without_admin_tls_or_bearer_disables_the_service_monitor() {
    let (doc, v) = gateway_monitoring_values(|s| {
        s.replace("profile: gateway ", "profile: custom  ")
            .replace(
                "    edge:\n      configFile:",
                "    edge:\n      enabled: true\n      mode: file\n      configFile:",
            )
            .replace("      admin:\n        tls: {mode: generated}\n", "")
            .replace(
                "{enabled: true, serviceMonitor: true}",
                "{enabled: true, serviceMonitor: true, allowedCidrs: [10.0.0.0/8]}",
            )
    });
    assert!(v["metrics"].get("bearerToken").is_none(), "{v:#}");
    assert_eq!(v["metrics"]["allowedCidrs"], "10.0.0.0/8", "{v:#}");
    assert_eq!(v["metrics"]["serviceMonitor"]["enabled"], false, "{v:#}");
    assert!(v["admin"].get("service").is_none(), "{v:#}");
    assert!(v["admin"].get("bindAddress").is_none(), "{v:#}");
    assert!(v["admin"].get("allowInsecureHttp").is_none(), "{v:#}");
    assert!(doc.to_string().contains("BST-4106"), "{doc:#}");
}

/// Every `bastion.env` key a compose target renders is read by the bundle (`${KEY` in a compose
/// file), except Compose's own `COMPOSE_*` settings: a setting the bundle ignored would be accepted
/// by validation and silently not applied.
fn assert_bastion_env_is_consumed(dir: &Path) -> Vec<(String, String)> {
    let env = std::fs::read_to_string(dir.join("bastion.env")).unwrap();
    let mut bundle = String::new();
    for name in [
        "compose.yaml",
        "compose.http3.yaml",
        "compose.production.yaml",
    ] {
        bundle.push_str(&std::fs::read_to_string(dir.join(name)).unwrap());
    }
    let mut pairs = Vec::new();
    for line in env.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (k, v) = line.split_once('=').unwrap();
        if !k.starts_with("COMPOSE_") {
            assert!(
                bundle.contains(&format!("${{{k}")),
                "bastion.env sets {k}, which no compose file reads"
            );
        }
        pairs.push((k.to_string(), v.to_string()));
    }
    pairs
}

/// Compose honours the Edge egress policy and the Nexus private-upstream setting: both are
/// rendered into `bastion.env` when the stack sets them and read by the bundle; unset, the bundle
/// keeps its evaluation defaults (Edge `both`, Nexus private upstreams allowed).
#[test]
fn compose_renders_the_egress_policy() {
    let f = Fixture::new("local-compose");
    f.lock();
    let out = f.root().join("rendered");
    let (_, targets) = render(&f, "dev", &out);
    let (dir, _) = &targets[0];
    let pairs = assert_bastion_env_is_consumed(dir);
    assert!(
        !pairs
            .iter()
            .any(|(k, _)| k == "FERRUM_EDGE_BACKEND_ALLOW_IPS"),
        "{pairs:?}"
    );
    let compose = std::fs::read_to_string(dir.join("compose.yaml")).unwrap();
    assert!(compose.contains("FERRUM_BACKEND_ALLOW_IPS: ${FERRUM_EDGE_BACKEND_ALLOW_IPS:-both}"));
    assert!(
        compose.contains(
            "NEXUS_ALLOW_PRIVATE_UPSTREAMS: ${FERRUM_NEXUS_ALLOW_PRIVATE_UPSTREAMS:-true}"
        )
    );

    let stack = std::fs::read_to_string(f.stack()).unwrap();
    let digest = "a".repeat(64);
    let stack = stack
        .replacen(
            "      database: edge\n",
            "      database: edge\n      backendAllowIps: public\n",
            1,
        )
        .replacen(
            "    # nexus:\n",
            &format!(
                "    nexus:\n      enabled: true\n      database: nexus\n      allowPrivateUpstreams: false\n      image: {{reference: \"registry.example.com/ferrum/nexus@sha256:{digest}\"}}\n    # nexus:\n"
            ),
            1,
        )
        .replacen(
            "  databases:\n",
            "  secrets:\n    nexusSecretKey: {generate: {}}\n    edgeBasicAuthHmac: {generate: {}}\n    nexusBootstrapToken: {generate: {}}\n  databases:\n    nexus: {engine: sqlite, ownership: managed}\n",
            1,
        );
    assert!(stack.contains("allowPrivateUpstreams: false") && stack.contains("nexus: {engine"));
    std::fs::write(f.stack(), stack).unwrap();
    f.lock();
    let out = f.root().join("rendered-egress");
    let (_, targets) = render(&f, "dev", &out);
    let (dir, _) = &targets[0];
    let pairs = assert_bastion_env_is_consumed(dir);
    let get = |key: &str| {
        pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(
        get("FERRUM_EDGE_BACKEND_ALLOW_IPS"),
        Some("public"),
        "{pairs:?}"
    );
    assert_eq!(
        get("FERRUM_NEXUS_ALLOW_PRIVATE_UPSTREAMS"),
        Some("false"),
        "{pairs:?}"
    );
}
