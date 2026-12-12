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

/// The standalone `deploy.sh` rendered for Kubernetes targets strips the same Helm connection,
/// namespace and storage overrides so `kubectl` and `helm` cannot target different clusters when
/// an operator runs `deploy.sh` directly.
#[test]
fn standalone_k8s_deploy_script_strips_helm_overrides() {
    let f = Fixture::new("kubernetes-api-management");
    let bin_dir = f.root().join("fake-bin");
    let log = f.root().join("deploy-sh.log");
    let render_dir = f.root().join("rendered");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let fake_deploy_tool = r#"#!/bin/sh
{ printf 'call %s %s\n' "$(basename "$0")" "$*"; env | grep '^HELM_' || true; } >> "@LOG@"
case "$(basename "$0") $*" in
  *"create -f -"*)
    body=$(cat)
    case "$body" in
      *"ferrum-bastion-target"*) printf '1' > "@LOG@.bound" ;;
    esac
    ;;
  *"get configmap ferrum-bastion-target"*)
    if [ -f "@LOG@.bound" ]; then
      printf 'ferrum-bastion-target|shop/staging/managed|eu-west\n'
    fi
    ;;
esac
exit 0
"#;
    for name in ["helm", "kubectl"] {
        let p = bin_dir.join(name);
        std::fs::write(
            &p,
            fake_deploy_tool.replace("@LOG@", &log.display().to_string()),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());
    let run_cli = |args: &[&str]| {
        Command::new(assert_cmd::cargo::cargo_bin("ferrum-bastion"))
            .arg("--stack")
            .arg(f.stack())
            .arg("--state-dir")
            .arg(f.state())
            .arg("--non-interactive")
            .args(args)
            .env("PATH", &path)
            .env_remove("CI")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    assert!(run_cli(&["lock"]).status.success());
    let rendered = run_cli(&[
        "render",
        "--env",
        "staging",
        "--out",
        &render_dir.display().to_string(),
    ]);
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let script = render_dir.join("shop/staging/eu-west/deploy.sh");
    assert!(script.is_file(), "missing {}", script.display());
    let out = Command::new("bash")
        .arg(&script)
        .current_dir(script.parent().unwrap())
        .env("PATH", &path)
        .env("HELM_KUBEAPISERVER", "https://other.example:6443")
        .env("HELM_KUBETOKEN", "other-token")
        .env("HELM_KUBECONTEXT", "other")
        .env("HELM_NAMESPACE", "other")
        .env("HELM_DRIVER", "memory")
        .env("HELM_DRIVER_SQL_CONNECTION_STRING", "postgres://other")
        .env("HELM_CACHE_HOME", "/tmp/helm-cache")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.lines().any(|l| l.starts_with("call helm ")),
        "deploy.sh did not invoke helm:\n{text}\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        text.lines().any(|l| l == "HELM_CACHE_HOME=/tmp/helm-cache"),
        "{text}"
    );
    for l in text.lines().filter(|l| !l.starts_with("call ")) {
        assert!(
            !l.starts_with("HELM_KUBE")
                && !l.starts_with("HELM_NAMESPACE=")
                && !l.starts_with("HELM_DRIVER"),
            "deploy.sh passed a Helm override to helm: {l}\n{text}"
        );
    }
}

/// A fake `tofu`: logs each call (`call <args>`) and all `TF_*` variables it received.
const FAKE_TOFU: &str = r#"#!/bin/sh
{ printf 'call %s\n' "$*"; env | grep '^TF_' || true; } >> "@LOG@"
exit 0
"#;

/// Inherited `TF_CLI_ARGS*`, `TF_WORKSPACE` and `TF_DATA_DIR` never reach `tofu` (a stray
/// `-target` filter could narrow a full destroy into a partial destroy and discard state), while
/// `TF_VAR_*` still passes through.
#[test]
fn opentofu_cli_args_and_state_overrides_never_reach_tofu() {
    let f = Fixture::new("aws-vm-fleet");
    let bin_dir = f.root().join("fake-bin");
    let log = f.root().join("tofu.log");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let tofu = bin_dir.join("tofu");
    std::fs::write(
        &tofu,
        FAKE_TOFU.replace("@LOG@", &log.display().to_string()),
    )
    .unwrap();
    std::fs::set_permissions(&tofu, std::fs::Permissions::from_mode(0o755)).unwrap();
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
            .env("TF_CLI_ARGS", "-target=aws_instance.only_one")
            .env("TF_CLI_ARGS_plan", "-target=aws_instance.only_one")
            .env("TF_WORKSPACE", "other")
            .env("TF_DATA_DIR", "/tmp/other-tf")
            .env("TF_VAR_example_passthrough", "kept")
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
    let _ = run(&[
        "provision",
        "--env",
        "staging",
        "--yes",
        "--allow-experimental",
    ]);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.lines()
            .any(|l| l.starts_with("call ") && l.contains(" init -input=false")),
        "tofu init was not run:\n{text}"
    );
    assert!(
        text.lines().any(|l| l == "TF_VAR_example_passthrough=kept"),
        "{text}"
    );
    for l in text.lines().filter(|l| !l.starts_with("call ")) {
        assert!(
            !l.starts_with("TF_CLI_ARGS")
                && l != "TF_WORKSPACE=other"
                && !l.starts_with("TF_DATA_DIR="),
            "tofu got a forbidden TF override: {l}\n{text}"
        );
    }
}
