//! Deployment orchestration: safety policy (protected environments, maintenance windows,
//! promotion), deployment lock, bounded-concurrency waves, resumable runs and history.

use crate::error::{BastionError, Exit, Result};
use crate::exec::{Executor, StepOutcome};
use crate::model::{MaintenanceWindow, TargetType};
use crate::plan::{Step, StepKind, TargetCtx};
use crate::state::{RunJournal, RunRecord, StateDir, StepRecord, StepStatus};
use crate::util::Utc;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// How to ask the operator (returns `None` when not interactive).
pub type Prompt<'a> = &'a (dyn Fn(&str) -> Option<String> + Sync);

/// Typed confirmation: `--confirm <env>` or the environment name typed at the prompt.
pub fn confirm_env(
    env: &str,
    confirm: Option<&str>,
    interactive: bool,
    prompt: Prompt,
    what: &str,
    code: &str,
) -> Result<()> {
    if let Some(c) = confirm {
        if c == env {
            return Ok(());
        }
        return Err(BastionError::policy(
            code,
            format!("--confirm '{c}' does not match environment '{env}'"),
        ));
    }
    if interactive {
        if let Some(answer) = prompt(&format!(
            "{what}\nType the environment name ({env}) to continue: "
        )) && answer.trim() == env
        {
            return Ok(());
        }
        return Err(BastionError::policy(
            code,
            format!("confirmation for '{env}' was not given"),
        ));
    }
    Err(
        BastionError::policy(code, format!("{what}: approval required"))
            .with_hint(format!("pass --confirm {env}")),
    )
}

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// Whether `now` (UTC) falls inside the window (windows may cross midnight).
pub fn within_window(mw: &MaintenanceWindow, now: Utc) -> bool {
    let Some((h, m)) = mw.start.split_once(':') else {
        return false;
    };
    let (Ok(h), Ok(m)) = (h.parse::<i64>(), m.parse::<i64>()) else {
        return false;
    };
    let start_min = h * 60 + m;
    let now_min = (now.hour * 60 + now.minute) as i64;
    let dur = mw.duration_minutes as i64;
    // today's window, or a window that started on a previous day and is still open
    for back in 0..=((start_min + dur) / 1440) {
        let day = (now.weekday as i64 - back).rem_euclid(7) as usize;
        if !mw.days.iter().any(|d| d == DAYS[day]) {
            continue;
        }
        let offset = now_min + back * 1440 - start_min;
        if offset >= 0 && offset < dur {
            return true;
        }
    }
    false
}

/// Options of one orchestrated run.
pub struct RunOptions {
    pub max_parallel: usize,
    pub halt_on_failure: bool,
    pub pause_between_waves: Duration,
    /// Whether this call finishes the enclosing run. Set to `false` for an intermediate phase
    /// (infrastructure planning before confirmation and apply): when every step of that phase
    /// succeeds, the saved run stays `running` with no `finishedAt`, so a crash or refused gate
    /// never persists a terminal `succeeded` run on disk.
    pub finalize: bool,
}

/// Execute `steps` (already filtered) for `tcs`, updating and saving `run` as it goes.
/// Targets of one wave run concurrently (at most `max_parallel`); a failed step stops its
/// target; with `halt_on_failure` later waves do not start.
pub fn execute(
    exec: &Executor,
    state: &StateDir,
    tcs: &[TargetCtx],
    steps: &[Step],
    run: RunRecord,
    opts: &RunOptions,
) -> (RunRecord, Exit) {
    let mut run = run;
    // Running until this call finalizes it (a resumed run carries its earlier outcome).
    run.status = crate::state::RUN_STARTED.into();
    run.finished_at = None;
    for s in steps {
        match run.step_mut(&s.id) {
            Some(r) if r.status == StepStatus::Succeeded => {}
            Some(r) => r.status = StepStatus::Pending,
            None => run.steps.push(StepRecord {
                id: s.id.clone(),
                target: s.target.clone(),
                action: s.action.clone(),
                status: StepStatus::Pending,
                attempts: 0,
                started_at: None,
                finished_at: None,
                message: None,
                code: None,
                identity: None,
                exit: None,
            }),
        }
    }
    let journal = RunJournal::new(state, run);
    let _ = journal.commit(1);
    let max_wave = steps.iter().map(|s| s.wave).max().unwrap_or(0);
    let mut halted = false;
    for wave in 0..=max_wave {
        let mut targets: Vec<&str> = Vec::new();
        for s in steps.iter().filter(|s| s.wave == wave) {
            if !targets.contains(&s.target.as_str()) {
                targets.push(&s.target);
            }
        }
        if targets.is_empty() {
            continue;
        }
        if halted {
            break;
        }
        if wave > 0 {
            if !opts.pause_between_waves.is_zero() {
                (exec.log)(&format!(
                    "pausing {}s before wave {}",
                    opts.pause_between_waves.as_secs(),
                    wave + 1
                ));
            }
            if exec.runner.poll_sleep(opts.pause_between_waves) {
                (exec.log)("interrupted during pause between waves; halting rollout");
                break;
            }
        }
        let wave_failed = !run_all(&targets, opts.max_parallel, |name| {
            run_target(exec, tcs, steps, name, &journal)
        });
        if wave_failed && opts.halt_on_failure {
            halted = true;
        }
    }
    let mut run = journal.into_record();
    let phase_ok = steps.iter().all(|st| {
        run.steps
            .iter()
            .any(|r| r.id == st.id && r.status == StepStatus::Succeeded)
    });
    if !opts.finalize && phase_ok {
        run.status = crate::state::RUN_STARTED.to_string();
        run.finished_at = None;
        let _ = run.save(state);
        return (run, Exit::Success);
    }
    let total = run.steps.len();
    let ok = run
        .steps
        .iter()
        .filter(|s| s.status == StepStatus::Succeeded)
        .count();
    let failed = run.steps.iter().any(|s| s.status == StepStatus::Failed);
    // A skipped step is a verification in which no check passed: the target was deployed but
    // not verified, so the run is never `succeeded` (partial when nothing failed).
    let skipped = run.steps.iter().any(|s| s.status == StepStatus::Skipped);
    let targets_ok = targets_succeeded(&run);
    let (status, exit) = if opts.finalize && ok == total {
        ("succeeded", Exit::Success)
    } else if targets_ok > 0 || (skipped && !failed) {
        ("partial", Exit::Partial)
    } else if failed {
        ("failed", Exit::Failure)
    } else {
        ("halted", Exit::Failure)
    };
    // A missing tool or policy refusal keeps its own exit code when nothing succeeded.
    let exit = if exit == Exit::Failure {
        run.steps
            .iter()
            .filter(|s| s.status == StepStatus::Failed)
            .find_map(|s| s.exit)
            .unwrap_or(Exit::Failure)
    } else {
        exit
    };
    run.status = status.to_string();
    run.finished_at = Some(Utc::now().rfc3339());
    let _ = run.save(state);
    (run, exit)
}

/// Run `job` for every target of a wave, in order, at most `max_parallel` at a time: the next
/// target starts as soon as one ends. Returns once all of them ended, true when every one
/// succeeded; a job that panics counts as failed and does not keep the others from running.
fn run_all(targets: &[&str], max_parallel: usize, job: impl Fn(&str) -> bool + Sync) -> bool {
    let next = AtomicUsize::new(0);
    let all_ok = AtomicBool::new(true);
    std::thread::scope(|scope| {
        for _ in 0..max_parallel.clamp(1, targets.len().max(1)) {
            scope.spawn(|| {
                while let Some(name) = targets.get(next.fetch_add(1, Ordering::SeqCst)) {
                    let ok = catch_unwind(AssertUnwindSafe(|| job(name))).unwrap_or(false);
                    if !ok {
                        all_ok.store(false, Ordering::SeqCst);
                    }
                }
            });
        }
    });
    all_ok.load(Ordering::SeqCst)
}

fn step_succeeded(run: &RunRecord, id: &str) -> bool {
    run.steps
        .iter()
        .any(|r| r.id == id && r.status == StepStatus::Succeeded)
}

/// Whether `target`'s infrastructure apply step succeeded in `run`.
fn infra_apply_succeeded(run: &RunRecord, target: &str) -> bool {
    step_succeeded(run, &format!("{target}/infra-apply"))
}

fn targets_succeeded(run: &RunRecord) -> usize {
    let mut names: Vec<&str> = run.steps.iter().map(|s| s.target.as_str()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter(|n| {
            run.steps
                .iter()
                .filter(|s| s.target == *n)
                .all(|s| s.status == StepStatus::Succeeded)
        })
        .count()
}

/// Execute the steps of one target. On disk (`journal`), a step is `running` before anything of it
/// is done, and its outcome is there before the next step does anything: the end of a step is
/// written together with the start of the next one, or alone when none follows. A run killed in
/// between finds the finished step still `running`, as one killed while it ran, and `--resume`
/// executes it again.
fn run_target(
    exec: &Executor,
    tcs: &[TargetCtx],
    steps: &[Step],
    name: &str,
    journal: &RunJournal,
) -> bool {
    let Some(tc) = tcs.iter().find(|t| t.target.name == name) else {
        return false;
    };
    let k8s = tc.target.kind == TargetType::Kubernetes;
    // The Lease step was attempted (its `kubectl create` may have succeeded server-side even
    // when the step failed or was interrupted) / it succeeded (later steps renew it first).
    let mut lease_attempted = false;
    let mut lease_held = false;
    let mut ok = true;
    // The end of the previous step (version, progress line), reported once it is durable.
    let mut ended: Option<(u64, String)> = None;
    for s in steps.iter().filter(|s| s.target == name) {
        // A resumed run re-checks ownership and re-acquires the cluster lock, and plans its
        // infrastructure again so the caller gates the plan it applies.
        let done = journal.read(|run| {
            step_succeeded(run, &s.id)
                && !matches!(s.kind, StepKind::K8sLease | StepKind::K8sPreflight)
                && !(matches!(s.kind, StepKind::InfraInit | StepKind::InfraPlan)
                    && !infra_apply_succeeded(run, name))
        });
        if done {
            continue;
        }
        let started = journal.update(|run| {
            if let Some(r) = run.step_mut(&s.id) {
                r.status = StepStatus::Running;
                r.attempts += 1;
                r.started_at = Some(Utc::now().rfc3339());
            }
        });
        // Includes the end of the previous step, an earlier version.
        let _ = journal.commit(started);
        if let Some((_, line)) = ended.take() {
            (exec.log)(&line);
        }
        (exec.log)(&format!("[{}] {} ...", s.id, s.action));
        if s.kind == StepKind::K8sLease {
            lease_attempted = true;
        }
        // Another run may have taken an expired Lease while this one worked: re-check and renew
        // it before every later step, and stop (BST-5002) once it is lost.
        let res = if lease_held && k8s {
            exec.k8s_renew_lease(tc)
                .and_then(|()| exec.run_step(tc, s, journal))
        } else {
            exec.run_step(tc, s, journal)
        };
        if s.kind == StepKind::K8sLease && res.is_ok() {
            lease_held = true;
        }
        let remapped = exec
            .remapped_nexus_eso
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(name);
        let (status, message, error) = match &res {
            Ok(StepOutcome::Done(m)) => (StepStatus::Succeeded, exec.redactor.redact(m), None),
            Ok(StepOutcome::Skipped(m)) => (StepStatus::Skipped, exec.redactor.redact(m), None),
            Err(e) => (
                StepStatus::Failed,
                exec.redactor.redact(&step_error(e)),
                Some(e),
            ),
        };
        let line = match status {
            StepStatus::Succeeded => format!("[{}] ok: {message}", s.id),
            StepStatus::Skipped => format!("[{}] SKIPPED: {message}", s.id),
            _ => format!("[{}] FAILED: {message}", s.id),
        };
        let version = journal.update(|run| {
            if remapped {
                run.remapped_nexus_eso_targets.insert(name.to_string());
            }
            if let Some(r) = run.step_mut(&s.id) {
                r.finished_at = Some(Utc::now().rfc3339());
                r.status = status;
                r.message = Some(message);
                r.code = error.map(|e| e.code.clone());
                r.exit = error.map(|e| e.exit);
            }
        });
        ended = Some((version, line));
        match status {
            StepStatus::Succeeded => {}
            // Not verified: reported, and the target does not count as succeeded (with
            // `rollout.haltOnFailure`, later waves do not start).
            StepStatus::Skipped => ok = false,
            _ => {
                ok = false;
                break;
            }
        }
    }
    if let Some((version, line)) = ended {
        let _ = journal.commit(version);
        (exec.log)(&line);
    }
    // Holder-checked: a Lease this run never got, or lost, is left in place.
    if lease_attempted && k8s {
        let _ = exec.k8s_release_lease(tc);
    }
    ok
}

/// A failed step's message: the error and, when it has one, its hint (the step record has no
/// separate hint field).
fn step_error(e: &crate::error::BastionError) -> String {
    match &e.hint {
        Some(h) => format!("{e} (hint: {h})"),
        None => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn mw(days: &[&str], start: &str, dur: u32) -> MaintenanceWindow {
        MaintenanceWindow {
            days: days.iter().map(|d| d.to_string()).collect(),
            start: start.into(),
            duration_minutes: dur,
            timezone: None,
        }
    }

    #[test]
    fn maintenance_windows() {
        // 2026-12-06 is a Sunday; 18:30:15 UTC
        let now = Utc::from_epoch(1_796_581_815, 0);
        assert_eq!(now.weekday, 6);
        assert!(within_window(&mw(&["sun"], "18:00", 60), now));
        assert!(!within_window(&mw(&["sun"], "19:00", 60), now));
        assert!(!within_window(&mw(&["sat"], "18:00", 60), now));
        // window opened Saturday 22:00 for 24h: still open Sunday 18:30
        assert!(within_window(&mw(&["sat"], "22:00", 1440), now));
        assert!(!within_window(&mw(&["sat"], "22:00", 60), now));
    }

    #[test]
    fn a_free_slot_takes_the_next_target_at_once() {
        use std::sync::mpsc;
        // Two slots: `a` ends only once `c` has started, which needs the slot `b` leaves.
        let (c_started, wait_for_c) = mpsc::channel();
        let wait_for_c = Mutex::new(wait_for_c);
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let order = Mutex::new(Vec::new());
        let ok = run_all(&["a", "b", "c", "d"], 2, |name| {
            peak.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            order.lock().unwrap().push(name.to_string());
            let ok = match name {
                "a" => wait_for_c
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(20))
                    .is_ok(),
                "c" => c_started.send(()).is_ok(),
                _ => true,
            };
            running.fetch_sub(1, Ordering::SeqCst);
            ok
        });
        assert!(ok, "c did not start while a was running");
        assert!(peak.load(Ordering::SeqCst) <= 2);
        let mut order = order.into_inner().unwrap();
        assert_eq!(order[2..], ["c", "d"]);
        order.sort();
        assert_eq!(order, ["a", "b", "c", "d"]);
    }

    #[test]
    fn a_failed_or_panicking_target_leaves_the_others_running() {
        for slots in [0, 1, 3, 64] {
            let ran = AtomicUsize::new(0);
            let ok = run_all(&["a", "b", "c", "d"], slots, |name| {
                ran.fetch_add(1, Ordering::SeqCst);
                assert_ne!(name, "b", "b panics");
                name != "c"
            });
            assert!(!ok);
            assert_eq!(ran.load(Ordering::SeqCst), 4, "{slots} slots");
        }
        assert!(run_all(&[], 4, |_| false));
    }

    #[test]
    fn confirmation_rules() {
        let no: Prompt = &|_| None;
        let yes: Prompt = &|_| Some("prod\n".to_string());
        assert!(confirm_env("prod", Some("prod"), false, no, "deploy", "BST-5101").is_ok());
        let e = confirm_env("prod", Some("staging"), false, no, "deploy", "BST-5101").unwrap_err();
        assert_eq!(e.exit, Exit::Policy);
        let e = confirm_env("prod", None, false, no, "deploy", "BST-5101").unwrap_err();
        assert_eq!(e.exit, Exit::Policy);
        assert!(confirm_env("prod", None, true, yes, "deploy", "BST-5101").is_ok());
        assert!(confirm_env("prod", None, true, no, "deploy", "BST-5101").is_err());
    }
}
