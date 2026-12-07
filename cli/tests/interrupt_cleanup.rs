//! After an operator interrupt, ordinary commands are refused but cleanup commands
//! (`CommandSpec::after_interrupt`, used to release the Kubernetes Lease) still run. This binary
//! holds a single test because the interrupt state is process-wide.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ferrum_bastion::runner::{CommandSpec, RunError, Runner, SystemRunner};
use std::time::{Duration, Instant};

#[test]
fn cleanup_commands_run_after_an_interrupt_and_others_are_refused() {
    ferrum_bastion::runner::install_interrupt_handler();
    let me = rustix::process::getpid();
    rustix::process::kill_process(me, rustix::process::Signal::INT).unwrap();

    // The handler thread sets the flag asynchronously.
    let probe = CommandSpec::new("sh", ["-c", "exit 0"]).timeout(Duration::from_secs(10));
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        match SystemRunner.run(&probe) {
            Err(RunError::Interrupted(p)) => {
                assert_eq!(p, "sh");
                break;
            }
            Ok(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            other => panic!("the interrupt was never observed: {other:?}"),
        }
    }

    let cleanup = CommandSpec::new("sh", ["-c", "echo released"])
        .timeout(Duration::from_secs(10))
        .after_interrupt();
    let out = SystemRunner.run(&cleanup).unwrap();
    assert!(out.success(), "{out:?}");
    assert_eq!(out.stdout.trim(), "released");
}
