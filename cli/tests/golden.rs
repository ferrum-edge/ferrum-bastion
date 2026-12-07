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
