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
