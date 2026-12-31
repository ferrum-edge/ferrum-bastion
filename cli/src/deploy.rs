//! Deployment orchestration: safety policy (protected environments, maintenance windows,
//! promotion), deployment lock, bounded-concurrency waves, resumable runs and history.

use crate::error::{BastionError, Exit, Result};
use crate::exec::{Executor, StepOutcome};
use crate::model::{MaintenanceWindow, TargetType};
use crate::plan::{Step, StepKind, TargetCtx};
use crate::state::{RunJournal, RunRecord, StateDir, StepRecord, StepStatus};
use crate::util::Utc;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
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

/// How [`execute`] ended.
pub struct RunEnd {
    pub run: RunRecord,
    pub exit: Exit,
    pub stopped: Option<Stopped>,
}

/// Why a run stopped before it was done, other than a step that failed.
#[derive(Debug, Clone)]
pub enum Stopped {
    /// The operator interrupted it (BST-6005).
    Interrupted,
    /// Its record could not be saved (BST-5015).
    Unrecorded(BastionError),
}

/// Execute `steps` (already filtered) for `tcs`, updating and saving `run` as it goes.
/// Targets of one wave run concurrently (at most `max_parallel`); a failed step stops its
/// target; with `halt_on_failure` later waves do not start. An operator interrupt or a run
/// record that cannot be saved stops the run: steps already running end, no other step or
/// target starts, Leases are released, and the exit is [`Exit::Failure`].
pub fn execute(
    exec: &Executor,
    state: &StateDir,
    tcs: &[TargetCtx],
    steps: &[Step],
    run: RunRecord,
    opts: &RunOptions,
) -> RunEnd {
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
    // Fails: no step starts (see `stop`).
    let _ = journal.commit(1);
    let stop = || journal.failure().is_some() || exec.runner.interrupted();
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
        if halted || stop() {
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
        let wave_failed = !run_all(&targets, opts.max_parallel, &stop, |name| {
            run_target(exec, tcs, steps, name, &journal, &stop)
        });
        if wave_failed && opts.halt_on_failure {
            halted = true;
        }
    }
    let mut run = journal.read(Clone::clone);
    let phase_ok = steps.iter().all(|st| step_succeeded(&run, &st.id));
    let interrupted = exec.runner.interrupted();
    let exit = if !opts.finalize && phase_ok && !stop() {
        run.status = crate::state::RUN_STARTED.to_string();
        run.finished_at = None;
        Exit::Success
    } else {
        let (status, exit) = outcome(&run, opts.finalize);
        // Something of this run was not saved in time: it is no success, whatever is saved now.
        let status = if status == "succeeded" && journal.failure().is_some() {
            "failed"
        } else {
            status
        };
        run.status = status.to_string();
        run.finished_at = Some(Utc::now().rfc3339());
        exit
    };
    let last = journal.update(|r| *r = run.clone());
    let _ = journal.commit(last);
    if let Some(cause) = journal.failure() {
        if matches!(run.status.as_str(), "succeeded" | crate::state::RUN_STARTED) {
            run.status = "failed".into();
            run.finished_at = Some(Utc::now().rfc3339());
        }
        let error = unrecorded(&run, &cause, RunRecord::load(state, &run.run_id).ok());
        return RunEnd {
            run,
            exit: Exit::Failure,
            stopped: Some(Stopped::Unrecorded(error)),
        };
    }
    // Interrupted once everything was done, a run has succeeded all the same.
    if interrupted && run.status != "succeeded" {
        return RunEnd {
            run,
            exit: Exit::Failure,
            stopped: Some(Stopped::Interrupted),
        };
    }
    RunEnd {
        run,
        exit,
        stopped: None,
    }
}

/// Status and exit code of a run that has ended.
fn outcome(run: &RunRecord, finalize: bool) -> (&'static str, Exit) {
    let all_ok = run.steps.iter().all(|s| s.status == StepStatus::Succeeded);
    let failed = run.steps.iter().any(|s| s.status == StepStatus::Failed);
    // A skipped step is a verification in which no check passed: the target was deployed but
    // not verified, so the run is never `succeeded` (partial when nothing failed).
    let skipped = run.steps.iter().any(|s| s.status == StepStatus::Skipped);
    if finalize && all_ok {
        ("succeeded", Exit::Success)
    } else if targets_succeeded(run) > 0 || (skipped && !failed) {
        ("partial", Exit::Partial)
    } else {
        // A missing tool or policy refusal keeps its own exit code when nothing succeeded.
        let exit = run
            .steps
            .iter()
            .filter(|s| s.status == StepStatus::Failed)
            .find_map(|s| s.exit)
            .unwrap_or(Exit::Failure);
        (if failed { "failed" } else { "halted" }, exit)
    }
}

/// BST-5015: `run` was stopped because its record could not be saved. `saved` is what is on disk,
/// which is what `--resume` starts from.
fn unrecorded(run: &RunRecord, cause: &BastionError, saved: Option<RunRecord>) -> BastionError {
    let id = &run.run_id;
    let stopped = format!(
        "run {id} was stopped: its record could not be saved ({})",
        cause.message
    );
    let Some(saved) = saved else {
        return BastionError::failure(
            "BST-5015",
            format!("{stopped}; no readable record of it is in the state directory"),
        )
        .with_hint(
            "make the state directory writable (free space, permissions). If the run's record is there again, check the targets and pass --resume; otherwise start a new run",
        );
    };
    let succeeded = saved
        .steps
        .iter()
        .filter(|s| s.status == StepStatus::Succeeded)
        .count();
    // What the record does not say, or no longer says rightly.
    let differ: Vec<String> = run
        .steps
        .iter()
        .filter_map(|s| {
            let on_disk = saved
                .steps
                .iter()
                .find(|o| o.id == s.id)
                .map_or("missing", |o| o.status.as_str());
            (on_disk != s.status.as_str() || s.status == StepStatus::Running)
                .then(|| format!("{} is {} (saved as {on_disk})", s.id, s.status.as_str()))
        })
        .collect();
    let differ = if differ.is_empty() {
        "every step's outcome is saved".to_string()
    } else {
        format!("not saved: {}", differ.join(", "))
    };
    BastionError::failure(
        "BST-5015",
        format!(
            "{stopped}; last saved state: {}, {succeeded} of {} steps succeeded; {differ}",
            saved.status,
            saved.steps.len()
        ),
    )
    .with_hint(format!(
        "make the state directory writable (free space, permissions) and check on the targets what the steps that are not saved did; --resume {id} (same command and targets) then runs every step again that is not saved as succeeded"
    ))
}

/// Run `job` for every target of a wave, in order, at most `max_parallel` at a time: the next
/// target starts as soon as one ends, unless `stop` says that none may. Returns once all that
/// started have ended, true when every target ran and succeeded; a job that panics counts as
/// failed and does not keep the others from running.
fn run_all(
    targets: &[&str],
    max_parallel: usize,
    stop: &(dyn Fn() -> bool + Sync),
    job: impl Fn(&str) -> bool + Sync,
) -> bool {
    let next = AtomicUsize::new(0);
    let succeeded = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..max_parallel.clamp(1, targets.len().max(1)) {
            scope.spawn(|| {
                while !stop()
                    && let Some(name) = targets.get(next.fetch_add(1, Ordering::SeqCst))
                {
                    if catch_unwind(AssertUnwindSafe(|| job(name))).unwrap_or(false) {
                        succeeded.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
    });
    succeeded.load(Ordering::SeqCst) == targets.len()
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
/// executes it again. No step starts once `stop` says so, nor when its start cannot be saved.
fn run_target(
    exec: &Executor,
    tcs: &[TargetCtx],
    steps: &[Step],
    name: &str,
    journal: &RunJournal,
    stop: &(dyn Fn() -> bool + Sync),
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
        if stop() {
            ok = false;
            break;
        }
        let mut before = None;
        let started = journal.update(|run| {
            if let Some(r) = run.step_mut(&s.id) {
                before = Some(r.clone());
                r.status = StepStatus::Running;
                r.attempts += 1;
                r.started_at = Some(Utc::now().rfc3339());
            }
        });
        // Includes the end of the previous step, an earlier version.
        if journal.commit(started).is_err() || stop() {
            // Not started after all; the run's last save says so.
            journal.update(|run| {
                if let (Some(r), Some(b)) = (run.step_mut(&s.id), before) {
                    *r = b;
                }
            });
            ok = false;
            break;
        }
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
        let unsaved = if journal.commit(version).is_err() {
            " (not saved in the run record)"
        } else {
            ""
        };
        (exec.log)(&format!("{line}{unsaved}"));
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

    const GO_ON: &(dyn Fn() -> bool + Sync) = &|| false;

    #[test]
    fn a_free_slot_takes_the_next_target_at_once() {
        use std::sync::{Barrier, mpsc};
        // Two slots. `a` and `b` meet, so each holds one; `a` ends only once `c` has started,
        // which needs the slot `b` leaves. `d` can then only come after `c`.
        let both = Barrier::new(2);
        let (c_started, wait_for_c) = mpsc::channel();
        let wait_for_c = Mutex::new(wait_for_c);
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let order = Mutex::new(Vec::new());
        let ok = run_all(&["a", "b", "c", "d"], 2, GO_ON, |name| {
            peak.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            order.lock().unwrap().push(name.to_string());
            let ok = match name {
                "a" => {
                    both.wait();
                    wait_for_c.lock().unwrap().recv().is_ok()
                }
                "b" => {
                    both.wait();
                    true
                }
                "c" => c_started.send(()).is_ok(),
                _ => true,
            };
            running.fetch_sub(1, Ordering::SeqCst);
            ok
        });
        assert!(ok);
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        let mut order = order.into_inner().unwrap();
        assert_eq!(order[2..], ["c", "d"]);
        order.sort();
        assert_eq!(order, ["a", "b", "c", "d"]);
    }

    #[test]
    fn a_failed_or_panicking_target_leaves_the_others_running() {
        for slots in [0, 1, 3, 64] {
            let ran = AtomicUsize::new(0);
            let ok = run_all(&["a", "b", "c", "d"], slots, GO_ON, |name| {
                ran.fetch_add(1, Ordering::SeqCst);
                assert_ne!(name, "b", "b panics");
                name != "c"
            });
            assert!(!ok);
            assert_eq!(ran.load(Ordering::SeqCst), 4, "{slots} slots");
        }
        assert!(run_all(&[], 4, GO_ON, |_| false));
    }

    #[test]
    fn no_target_starts_once_the_run_must_stop() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;
        // `a` and `b` run when the run must stop: both end, neither slot takes `c`.
        let both = Barrier::new(2);
        let stopped = AtomicBool::new(false);
        let ran = Mutex::new(Vec::new());
        let ok = run_all(
            &["a", "b", "c"],
            2,
            &|| stopped.load(Ordering::SeqCst),
            |name| {
                both.wait();
                stopped.store(true, Ordering::SeqCst);
                ran.lock().unwrap().push(name.to_string());
                true
            },
        );
        assert!(!ok, "c did not run");
        let mut ran = ran.into_inner().unwrap();
        ran.sort();
        assert_eq!(ran, ["a", "b"]);
    }

    #[test]
    fn an_unrecorded_run_names_what_is_saved_and_what_is_not() {
        let step = |id: &str, status| StepRecord {
            id: id.into(),
            target: "t".into(),
            action: "x".into(),
            status,
            attempts: 1,
            started_at: None,
            finished_at: None,
            message: None,
            code: None,
            identity: None,
            exit: None,
        };
        let mut run = RunRecord::new("r1", "deploy", "s", "dev", "sha256:x");
        run.steps = vec![
            step("t/a", StepStatus::Succeeded),
            step("t/b", StepStatus::Succeeded),
            step("t/c", StepStatus::Pending),
        ];
        let mut saved = run.clone();
        saved.steps[1].status = StepStatus::Running;
        let cause = BastionError::failure("BST-9001", "no space left");
        let e = unrecorded(&run, &cause, Some(saved));
        assert_eq!((e.exit, e.code.as_str()), (Exit::Failure, "BST-5015"));
        for part in [
            "run r1 was stopped",
            "no space left",
            "last saved state: running, 1 of 3 steps succeeded",
            "not saved: t/b is succeeded (saved as running)",
        ] {
            assert!(e.message.contains(part), "{part}: {}", e.message);
        }
        assert!(!e.message.contains("t/c"), "{}", e.message);
        assert!(e.hint.unwrap().contains("--resume r1"));
        let e = unrecorded(&run, &cause, None);
        assert!(e.message.contains("no readable record"), "{}", e.message);
        assert!(e.hint.unwrap().contains("start a new run"));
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

    #[test]
    fn a_window_that_runs_past_midnight_closes_on_time_on_the_next_day() {
        // 2026-12-07 is a Monday, the first day of the week here: Sunday is the last.
        let monday = |h: i64, m: i64| Utc::from_epoch(1_796_601_600 + h * 3600 + m * 60, 0);
        assert_eq!(monday(0, 0).weekday, 0);
        let night = mw(&["sun"], "23:30", 120);
        assert!(!within_window(&night, monday(-1, 29)));
        assert!(within_window(&night, monday(-1, 30)));
        assert!(within_window(&night, monday(0, 0)));
        assert!(within_window(&night, monday(1, 29)));
        assert!(!within_window(&night, monday(1, 30)), "the end is outside");
        // It opened on Sunday; Monday evening is not in it.
        assert!(!within_window(&night, monday(23, 45)));
        // A start that is not a time opens nothing.
        for start in ["", "2330", "23:xx"] {
            assert!(!within_window(&mw(&["sun"], start, 1440), monday(0, 0)));
        }
    }
}
