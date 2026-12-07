//! The environment of the tools Bastion runs, through the real binary (unix): only an
//! allow-listed part of the caller's environment reaches them, and never a Compose setting.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Fixture;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

/// A fake `docker`/`docker-compose`: logs each call (`call <args>`) and the `COMPOSE_*`
/// variables it was given, answers version probes and succeeds with no output otherwise.
/// `@LOG@` is replaced by the log file (Bastion passes only an allow-listed environment to
/// tools, so the path is baked in).
const FAKE_DOCKER: &str = r#"#!/bin/sh
{ printf 'call %s\n' "$*"; env | grep '^COMPOSE_' || true; } >> "@LOG@"
for a in "$@"; do
  if [ "$a" = version ]; then echo "Docker Compose version v2.30.0"; exit 0; fi
done
exit 0
"#;

/// A `COMPOSE_FILE` (or any other Compose setting) in the caller's environment would take
/// precedence over the rendered `bastion.env`, so `docker compose` would load files the
/// ownership preflight never read (BST-5307): none reaches the tools.
#[test]
fn compose_settings_of_the_caller_never_reach_docker_compose() {
    let f = Fixture::new("local-compose");
    let bin_dir = f.root().join("fake-bin");
    let log = f.root().join("docker.log");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for name in ["docker", "docker-compose"] {
        let p = bin_dir.join(name);
        std::fs::write(&p, FAKE_DOCKER.replace("@LOG@", &log.display().to_string())).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());
    let run = |args: &[&str]| {
        Command::new(assert_cmd::cargo::cargo_bin("ferrum-bastion"))
            .arg("--stack")
            .arg(f.stack())
            .arg("--state-dir")
            .arg(f.state())
            .arg("--non-interactive")
            .args(args)
            .env("PATH", &path)
            .env_remove("CI")
            .env("COMPOSE_FILE", "/opt/other/compose.yaml")
            .env("COMPOSE_PROFILES", "other")
            .env("COMPOSE_PATH_SEPARATOR", ";")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let lock = run(&["lock"]);
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    // Whether the deployment then verifies does not matter here: only what the tools got.
    let out = run(&["deploy", "--env", "dev"]);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.lines()
            .any(|l| l.starts_with("call compose") && l.contains(" up ")),
        "docker compose up was not run:\n{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.lines().all(|l| l.starts_with("call ")),
        "a tool got a Compose setting of the caller:\n{text}"
    );
}

/// A fake `helm`/`kubectl`: logs each call (`call <program> <args>`) and the `HELM_*` variables
/// it was given, and prints an empty JSON list.
const FAKE_KUBE_TOOL: &str = r#"#!/bin/sh
{ printf 'call %s %s\n' "$(basename "$0")" "$*"; env | grep '^HELM_' || true; } >> "@LOG@"
echo '[]'
exit 0
"#;

/// Helm's Kubernetes connection overrides (`HELM_KUBE*`), `HELM_NAMESPACE` and `HELM_DRIVER` in
/// the caller's environment would make helm reach another API server, namespace or release
/// storage than kubectl with the same kubeconfig and context: none reaches helm. Other Helm
/// settings still do.
#[test]
fn helm_cluster_overrides_of_the_caller_never_reach_helm() {
    let f = Fixture::new("kubernetes-api-management");
    let bin_dir = f.root().join("fake-bin");
    let log = f.root().join("helm.log");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for name in ["helm", "kubectl"] {
        let p = bin_dir.join(name);
        std::fs::write(
            &p,
            FAKE_KUBE_TOOL.replace("@LOG@", &log.display().to_string()),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());
    let run = |args: &[&str]| {
        Command::new(assert_cmd::cargo::cargo_bin("ferrum-bastion"))
            .arg("--stack")
            .arg(f.stack())
            .arg("--state-dir")
            .arg(f.state())
            .arg("--non-interactive")
            .args(args)
            .env("PATH", &path)
            .env_remove("CI")
            .env("HELM_KUBEAPISERVER", "https://other.example:6443")
            .env("HELM_KUBETOKEN", "other-token")
            .env("HELM_KUBECONTEXT", "other")
            .env("HELM_NAMESPACE", "other")
            .env("HELM_DRIVER", "memory")
            .env("HELM_CACHE_HOME", "/tmp/helm-cache")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let lock = run(&["lock"]);
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    // `status` lists the releases of a deployed Kubernetes target with helm.
    std::fs::create_dir_all(f.state().join("deployed/shop/staging/eu-west")).unwrap();
    let out = run(&["status", "--env", "staging"]);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.lines().any(|l| l.starts_with("call helm list")),
        "helm list was not run:\n{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The control: a Helm setting that does not select the cluster still reaches helm.
    assert!(
        text.lines().any(|l| l == "HELM_CACHE_HOME=/tmp/helm-cache"),
        "{text}"
    );
    for l in text.lines().filter(|l| !l.starts_with("call ")) {
        assert!(
            !l.starts_with("HELM_KUBE")
                && !l.starts_with("HELM_NAMESPACE=")
                && !l.starts_with("HELM_DRIVER="),
            "helm got a cluster override of the caller: {l}\n{text}"
        );
    }
}
