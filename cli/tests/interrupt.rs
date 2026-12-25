//! Operator interrupts (unix): every command runs in its own process group, so Bastion must
//! forward SIGINT to it, stop the run, and exit with BST-6005 instead of leaving the tool running.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Fixture;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// A fake `docker`/`docker-compose`. Version probes answer at once; any other invocation records
/// its start and any SIGINT it receives (`@ON_INT@` decides what it then does), then waits until
/// it is interrupted. The start is recorded once the trap is set: a test may interrupt from then on. `@MARKS@` is replaced by a directory (Bastion passes only an allow-listed
/// environment to tools, so the path is baked in).
const FAKE_TOOL: &str = r#"#!/bin/sh
for a in "$@"; do
  if [ "$a" = version ]; then echo "Docker Compose version v2.30.0"; exit 0; fi
done
trap 'echo sigint >> "@MARKS@/sigint"; @ON_INT@' INT
echo started >> "@MARKS@/started"
i=0
while [ "$i" -lt 300 ]; do sleep 0.1; i=$((i + 1)); done
exit 0
"#;

fn wait_for(path: &std::path::Path, within: Duration) -> bool {
    let end = Instant::now() + within;
    while Instant::now() < end {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// A locked local-compose fixture whose `docker` is [`FAKE_TOOL`]; `on_int` is the tool's
/// reaction to SIGINT (`exit 130`, or `:` to ignore it).
struct Setup {
    f: Fixture,
    marks: PathBuf,
    path: String,
}

impl Setup {
    fn new(on_int: &str) -> Self {
        let f = Fixture::new("local-compose");
        let bin_dir = f.root().join("fake-bin");
        let marks = f.root().join("marks");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&marks).unwrap();
        for name in ["docker", "docker-compose"] {
            let p = bin_dir.join(name);
            std::fs::write(
                &p,
                FAKE_TOOL
                    .replace("@MARKS@", &marks.display().to_string())
                    .replace("@ON_INT@", on_int),
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!("{}:/usr/bin:/bin", bin_dir.display());
        let lock = Command::new(assert_cmd::cargo::cargo_bin("ferrum-bastion"))
            .arg("--stack")
            .arg(f.stack())
            .arg("lock")
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(
            lock.status.success(),
            "{}",
            String::from_utf8_lossy(&lock.stderr)
        );
        Setup { f, marks, path }
    }

    /// Start `deploy` and wait until the fake tool runs.
    fn deploy(&self) -> Child {
        let child = Command::new(assert_cmd::cargo::cargo_bin("ferrum-bastion"))
            .arg("--stack")
            .arg(self.f.stack())
            .arg("--state-dir")
            .arg(self.f.state())
            .args(["deploy", "--env", "dev", "--non-interactive"])
            .env("PATH", &self.path)
            .env_remove("CI")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        assert!(
            wait_for(&self.marks.join("started"), Duration::from_secs(20)),
            "the fake tool was never started"
        );
        child
    }

    fn mark(&self, name: &str) -> String {
        std::fs::read_to_string(self.marks.join(name)).unwrap_or_default()
    }
}

fn signal(child: &Child, sig: rustix::process::Signal) {
    let pid = rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
    rustix::process::kill_process(pid, sig).unwrap();
}

/// Wait for `child` to exit within `within`, killing it (and failing) otherwise.
fn exit_within(child: &mut Child, within: Duration, what: &str) -> ExitStatus {
    let deadline = Instant::now() + within;
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            return st;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("ferrum-bastion did not stop within {within:?} of {what}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// SIGINT and SIGHUP (the terminal closed) are forwarded the same way: the tool gets one SIGINT,
/// the run stops with BST-6005, and no command starts afterwards.
#[test]
fn sigint_and_sighup_are_forwarded_to_the_running_tool_and_stop_the_run() {
    for sig in [rustix::process::Signal::INT, rustix::process::Signal::HUP] {
        let s = Setup::new("exit 130");
        let mut child = s.deploy();
        let interrupted_at = Instant::now();
        signal(&child, sig);
        let status = exit_within(&mut child, Duration::from_secs(20), "the signal");
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !s.mark("sigint").is_empty(),
            "{sig:?}: the running tool never received SIGINT\n{stderr}"
        );
        assert_eq!(
            status.code(),
            Some(1),
            "{sig:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            format!("{stdout}{stderr}").contains("BST-6005"),
            "{sig:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(interrupted_at.elapsed() < Duration::from_secs(15));
        // Nothing was started after the interrupt, and the tool got exactly one SIGINT.
        assert_eq!(s.mark("started").lines().count(), 1, "{sig:?}");
        assert_eq!(s.mark("sigint").lines().count(), 1, "{sig:?}");
    }
}

/// The signal thread survives a stderr that is gone (as after SIGHUP): writing its notice fails,
/// yet a second interrupt still kills the command and exits with status 130 at once.
#[test]
fn a_second_interrupt_works_when_stderr_is_gone() {
    // The tool ignores SIGINT (it only records it), so the run waits for it.
    let s = Setup::new(":");
    let mut child = s.deploy();
    // Close the read end: every later write to Bastion's stderr fails (EPIPE).
    drop(child.stderr.take());
    signal(&child, rustix::process::Signal::INT);
    assert!(
        wait_for(&s.marks.join("sigint"), Duration::from_secs(10)),
        "the running tool never received SIGINT"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        child.try_wait().unwrap().is_none(),
        "exited after one interrupt"
    );
    signal(&child, rustix::process::Signal::INT);
    let status = exit_within(&mut child, Duration::from_secs(15), "the second SIGINT");
    assert_eq!(status.code(), Some(130));
}
