//! Shared helpers for the integration tests: fixture copies, the CLI binary, and an in-process
//! runner that drives `app::run` with a `FakeRunner` (no Docker, Helm, kubectl, Ansible or tofu).
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use clap::Parser;
use ferrum_bastion::app;
use ferrum_bastion::cli::Cli;
use ferrum_bastion::runner::FakeRunner;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

pub fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples")
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        let dest = to.join(e.file_name());
        if p.is_dir() {
            copy_tree(&p, &dest);
        } else {
            std::fs::copy(&p, &dest).unwrap();
        }
    }
}

/// A fixture copied into a fresh temporary directory (canonical path, so macOS
/// `/var` -> `/private/var` aliasing cannot leak into golden output).
pub struct Fixture {
    pub tmp: tempfile::TempDir,
    pub dir: PathBuf,
}

impl Fixture {
    pub fn new(name: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dir = root.join(name);
        copy_tree(&fixtures_dir().join(name), &dir);
        Fixture { tmp, dir }
    }

    pub fn stack(&self) -> PathBuf {
        self.dir.join("ferrum-stack.yaml")
    }

    pub fn state(&self) -> PathBuf {
        self.dir.join(".state")
    }

    pub fn root(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap()
    }

    /// Base arguments: `--stack <fixture> --state-dir <fixture>/.state`.
    pub fn args(&self, rest: &[&str]) -> Vec<String> {
        let mut v = vec![
            "ferrum-bastion".to_string(),
            "--stack".into(),
            self.stack().display().to_string(),
            "--state-dir".into(),
            self.state().display().to_string(),
            "--non-interactive".into(),
        ];
        v.extend(rest.iter().map(|s| s.to_string()));
        v
    }

    /// Run the CLI in-process with `runner`; returns (exit code, stdout, stderr).
    pub fn run(&self, runner: &FakeRunner, rest: &[&str]) -> (u8, String, String) {
        run_args(runner, &self.args(rest))
    }

    /// `run` with `-o json`, parsing stdout.
    pub fn json(&self, runner: &FakeRunner, rest: &[&str]) -> (u8, Value) {
        let mut r: Vec<&str> = rest.to_vec();
        r.extend(["-o", "json"]);
        let (code, out, err) = self.run(runner, &r);
        let v: Value = serde_json::from_str(&out)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {out}\nstderr: {err}"));
        (code, v)
    }

    /// Run interactively (without `--non-interactive`) with a custom prompt callback and `-o json`.
    pub fn json_interactive(
        &self,
        runner: &FakeRunner,
        rest: &[&str],
        prompt: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> (u8, Value) {
        let mut args = vec![
            "ferrum-bastion".to_string(),
            "--stack".into(),
            self.stack().display().to_string(),
            "--state-dir".into(),
            self.state().display().to_string(),
        ];
        args.extend(rest.iter().map(|s| s.to_string()));
        args.extend(["-o".into(), "json".into()]);
        let cli = Cli::try_parse_from(&args).unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = app::run(&cli, runner, &mut out, &mut err, true, prompt);
        let out = String::from_utf8(out).unwrap();
        let err = String::from_utf8(err).unwrap();
        let v: Value = serde_json::from_str(&out)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {out}\nstderr: {err}"));
        (code, v)
    }

    pub fn lock(&self) {
        let (code, out, err) = self.run(&FakeRunner::new(), &["lock"]);
        assert_eq!(code, 0, "lock failed: {out}{err}");
    }
}

pub fn run_args(runner: &FakeRunner, args: &[String]) -> (u8, String, String) {
    let cli = Cli::try_parse_from(args).unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let prompt = |_: &str| -> Option<String> { None };
    let code = app::run(&cli, runner, &mut out, &mut err, false, &prompt);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

/// All files below `dir`, relative, sorted.
pub fn files_under(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, d: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.push(p.strip_prefix(base).unwrap().display().to_string());
            }
        }
    }
    let mut v = Vec::new();
    walk(dir, dir, &mut v);
    v.sort();
    v
}
