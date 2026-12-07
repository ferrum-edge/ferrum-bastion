//! Command implementations. Each command returns a [`Report`]: one JSON document
//! (`apiVersion` + `kind`) for `-o json`, a human rendering and an exit status.

use crate::catalog::Catalog;
use crate::cli::{
    BuildCommand, CatalogSection, Cli, Command, DeployFlags, InitTarget, OutputFormat,
};
use crate::deploy::{self, Prompt, RunOptions};
use crate::error::{BastionError, Diagnostic, Exit, Result, exit_for};
use crate::exec::{self, Check, Executor};
use crate::load::{self, LoadedStack};
use crate::lock::{self, Lock, LockState};
use crate::model::{API_VERSION, Effective, Target, TargetType};
use crate::plan::{self, Step, StepKind, TargetCtx};
use crate::redact::Redactor;
use crate::render::{self, Context};
use crate::runner::{CommandOutput, CommandSpec, RunError, Runner};
use crate::secrets::Resolver;
use crate::state::{self, BuildRecord, DeployLock, RunRecord, StateDir};
use crate::util::{Utc, absolute, create_dir_mode, pretty_json, write_atomic};
use crate::validate;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Result of a command.
#[derive(Debug, Clone)]
pub struct Report {
    pub doc: Value,
    pub human: String,
    pub exit: Exit,
}

fn report(kind: &str, body: Value, human: String, exit: Exit) -> Report {
    let mut doc = json!({"apiVersion": API_VERSION, "kind": kind});
    if let (Some(d), Value::Object(b)) = (doc.as_object_mut(), body) {
        for (k, v) in b {
            d.insert(k, v);
        }
    }
    Report { doc, human, exit }
}

pub fn error_doc(e: &BastionError) -> Value {
    json!({
        "apiVersion": API_VERSION,
        "kind": "Error",
        "code": e.code,
        "message": e.message,
        "hint": e.hint,
        "exit": e.exit.code(),
        "diagnostics": e.diagnostics,
    })
}

pub fn error_human(e: &BastionError) -> String {
    let mut s = format!("error[{}]: {}\n", e.code, e.message);
    if let Some(h) = &e.hint {
        s.push_str(&format!("  hint: {h}\n"));
    }
    for d in &e.diagnostics {
        s.push_str(&format!("{d}\n"));
    }
    s
}

/// Process-wide context of one invocation.
pub struct Session<'a> {
    pub cli: &'a Cli,
    pub runner: &'a dyn Runner,
    pub interactive: bool,
    pub prompt: Prompt<'a>,
    pub redactor: Redactor,
    pub log: &'a (dyn Fn(&str) + Sync),
}

/// A validated environment with its lock.
pub struct Prepared {
    pub loaded: LoadedStack,
    pub catalog: Catalog,
    pub state: StateDir,
    pub eff: Effective,
    pub lock: Lock,
    pub warnings: Vec<Diagnostic>,
}

impl Prepared {
    pub fn ctx(&self) -> Context<'_> {
        Context {
            loaded: &self.loaded,
            catalog: &self.catalog,
            eff: &self.eff,
            lock: &self.lock,
            state: &self.state,
        }
    }
}

impl Session<'_> {
    fn g(&self) -> &crate::cli::Global {
        &self.cli.global
    }

    pub fn load(&self) -> Result<(LoadedStack, Catalog)> {
        let catalog = Catalog::load()?;
        let loaded = load::load(&self.g().stack)?;
        Ok((loaded, catalog))
    }

    pub fn env_name(&self) -> Result<String> {
        self.g().env.clone().ok_or_else(|| {
            BastionError::usage(
                "BST-1020",
                "--env <environment> is required for this command",
            )
        })
    }

    fn state_for(&self, loaded: &LoadedStack) -> StateDir {
        StateDir::for_stack(loaded, self.g().state_dir.as_deref())
    }

    /// Load, validate the environment and gate on the lock (`require_lock`), or compute the
    /// lock in memory (read-only commands).
    pub fn prepare(&self, update_lock: bool, require_lock: bool) -> Result<Prepared> {
        let (loaded, catalog) = self.load()?;
        let env = self.env_name()?;
        loaded.environment(&env)?;
        let diags = validate::validate_stack(&loaded, &catalog, Some(&env));
        if diags.iter().any(Diagnostic::is_error) {
            return Err(BastionError::from_diagnostics(
                format!(
                    "{} is not valid for environment {env}",
                    loaded.path.display()
                ),
                diags,
            ));
        }
        let eff = load::effective(&loaded, &catalog, &env)?;
        for t in &self.g().targets {
            if eff.env.target(t).is_none() {
                return Err(BastionError::usage(
                    "BST-1021",
                    format!("environment {env} has no target '{t}'"),
                ));
            }
        }
        let lock = if require_lock {
            lock::ensure(&loaded, &catalog, update_lock, eff.protected())?
        } else {
            match lock::state(&loaded, &catalog)? {
                LockState::Current(l) => l,
                _ => lock::compute(&loaded, &catalog)?,
            }
        };
        let state = self.state_for(&loaded);
        Ok(Prepared {
            loaded,
            catalog,
            state,
            eff,
            lock,
            warnings: diags,
        })
    }

    fn selected<'p>(&self, eff: &'p Effective) -> Vec<&'p Target> {
        eff.env
            .targets
            .iter()
            .filter(|t| self.g().targets.is_empty() || self.g().targets.contains(&t.name))
            .collect()
    }

    fn timeout(&self, eff: &Effective) -> Duration {
        let rollout = eff
            .env
            .rollout
            .as_ref()
            .and_then(|r| r.health_timeout_seconds);
        Duration::from_secs(rollout.unwrap_or(self.g().timeout).max(10))
    }

    fn compose_cmd(&self, eff: &Effective, required: bool) -> Result<Vec<String>> {
        if !self
            .selected(eff)
            .iter()
            .any(|t| t.kind == TargetType::Compose)
        {
            return Ok(vec!["docker".into(), "compose".into()]);
        }
        match exec::detect_compose(self.runner) {
            Ok(c) => Ok(c),
            Err(e) if required => Err(e),
            Err(_) => Ok(vec!["docker".into(), "compose".into()]),
        }
    }

    fn target_ctxs(&self, p: &Prepared, root: &Path, compose: &[String]) -> Result<Vec<TargetCtx>> {
        let ctx = p.ctx();
        let timeout = self.timeout(&p.eff);
        self.selected(&p.eff)
            .into_iter()
            .map(|t| plan::target_ctx(&ctx, t, root, compose, timeout))
            .collect()
    }
}

/// Logs each command line, then delegates.
struct TracingRunner<'a> {
    inner: &'a dyn Runner,
    log: &'a (dyn Fn(&str) + Sync),
}

impl Runner for TracingRunner<'_> {
    fn run(&self, spec: &CommandSpec) -> std::result::Result<CommandOutput, RunError> {
        (self.log)(&format!("+ {}", spec.display()));
        self.inner.run(spec)
    }
}

pub fn diag_lines(diags: &[Diagnostic]) -> String {
    diags.iter().map(|d| format!("{d}\n")).collect()
}

/// Run one CLI invocation and print its result. Returns the process exit code.
pub fn run(
    cli: &Cli,
    runner: &dyn Runner,
    out: &mut dyn Write,
    err: &mut (dyn Write + Send),
    interactive: bool,
    prompt: Prompt,
) -> u8 {
    // Progress lines go to `err`; deployment waves log from several threads.
    let err = std::sync::Mutex::new(err);
    let log = |m: &str| {
        if let Ok(mut e) = err.lock() {
            let _ = writeln!(e, "{m}");
        }
    };
    // `-v`: echo each external command (argv only: secret values never reach argv) before it runs.
    let traced = TracingRunner {
        inner: runner,
        log: &log,
    };
    let runner: &dyn Runner = if cli.global.verbose > 0 {
        &traced
    } else {
        runner
    };
    let session = Session {
        cli,
        runner,
        interactive,
        prompt,
        redactor: Redactor::new(),
        log: &log,
    };
    let json = cli.global.output == OutputFormat::Json;
    match dispatch(&session) {
        Ok(r) => {
            if json {
                let _ = out.write_all(pretty_json(&r.doc).as_bytes());
            } else {
                let _ = out.write_all(session.redactor.redact(&r.human).as_bytes());
            }
            r.exit.code()
        }
        Err(e) => {
            let e = BastionError {
                message: session.redactor.redact(&e.message),
                ..e
            };
            if json {
                let _ = out.write_all(pretty_json(&error_doc(&e)).as_bytes());
            } else if let Ok(mut err) = err.lock() {
                let _ = err.write_all(error_human(&e).as_bytes());
            }
            e.exit.code()
        }
    }
}

fn dispatch(s: &Session) -> Result<Report> {
    match &s.cli.command {
        Command::Init { profile, name, org } => {
            let target = match s.g().targets.as_slice() {
                [] => None,
                [t] => Some(match t.as_str() {
                    "compose" => InitTarget::Compose,
                    "kubernetes" => InitTarget::Kubernetes,
                    "vm" => InitTarget::Vm,
                    other => {
                        return Err(BastionError::usage(
                            "BST-8003",
                            format!(
                                "init --target must be compose, kubernetes or vm (got '{other}')"
                            ),
                        ));
                    }
                }),
                _ => {
                    return Err(BastionError::usage(
                        "BST-8003",
                        "init takes a single --target",
                    ));
                }
            };
            cmd_init(s, profile, target, name.as_deref(), org)
        }
        Command::Validate => cmd_validate(s),
        Command::Lock { check } => cmd_lock(s, *check),
        Command::Render { out, lock } => cmd_render(s, out.as_deref(), lock.update_lock),
        Command::Plan { lock } => cmd_plan(s, lock.update_lock),
        Command::Provision { flags, yes } => cmd_deploy(s, flags, Mode::Provision, *yes),
        Command::Deploy { flags } => cmd_deploy(s, flags, Mode::Deploy, false),
        Command::Apply { flags, yes } => cmd_deploy(s, flags, Mode::Apply, *yes),
        Command::Status { summary } => cmd_status(s, *summary),
        Command::Verify { allow_load_test } => cmd_verify(s, *allow_load_test),
        Command::Diff => cmd_diff(s),
        Command::Drift { fail_on_drift } => cmd_drift(s, *fail_on_drift),
        Command::Destroy {
            confirm,
            allow_protected,
            delete_data,
        } => cmd_destroy(s, confirm.as_deref(), *allow_protected, *delete_data),
        Command::Doctor => cmd_doctor(s),
        Command::Inventory => cmd_inventory(s),
        Command::Catalog { section } => cmd_catalog(*section),
        Command::History { limit } => cmd_history(s, *limit),
        Command::Build(BuildCommand::Nexus {
            tag,
            push,
            platform,
        }) => cmd_build_nexus(s, tag.as_deref(), push.as_deref(), platform.as_deref()),
    }
}

// --- validate / lock / render / plan -------------------------------------------------------

fn cmd_validate(s: &Session) -> Result<Report> {
    let catalog = Catalog::load()?;
    let loaded = match load::load(&s.g().stack) {
        Ok(l) => l,
        Err(e) if !e.diagnostics.is_empty() => {
            let n = e.diagnostics.len();
            return Ok(report(
                "ValidationReport",
                json!({"stack": Value::Null, "file": s.g().stack.display().to_string(), "valid": false, "errorCount": n, "warningCount": 0, "diagnostics": e.diagnostics}),
                format!(
                    "{} is invalid ({n} errors):\n{}",
                    s.g().stack.display(),
                    diag_lines(&e.diagnostics)
                ),
                e.exit,
            ));
        }
        Err(e) => return Err(e),
    };
    if let Some(env) = &s.g().env {
        loaded.environment(env)?;
    }
    let diags = validate::validate_stack(&loaded, &catalog, s.g().env.as_deref());
    let errors = diags.iter().filter(|d| d.is_error()).count();
    let warnings = diags.len() - errors;
    let exit = exit_for(&diags);
    let human = if errors == 0 {
        format!(
            "{} is valid ({} warnings)\n{}",
            loaded.path.display(),
            warnings,
            diag_lines(&diags)
        )
    } else {
        format!(
            "{} is invalid ({errors} errors, {warnings} warnings):\n{}",
            loaded.path.display(),
            diag_lines(&diags)
        )
    };
    Ok(report(
        "ValidationReport",
        json!({"stack": loaded.name(), "file": loaded.path.display().to_string(), "environment": s.g().env, "valid": errors == 0, "errorCount": errors, "warningCount": warnings, "diagnostics": diags}),
        human,
        exit,
    ))
}

fn cmd_lock(s: &Session, check: bool) -> Result<Report> {
    let (loaded, catalog) = s.load()?;
    let diags = validate::validate_stack(&loaded, &catalog, None);
    if diags.iter().any(Diagnostic::is_error) {
        return Err(BastionError::from_diagnostics(
            "the stack is invalid; fix it before locking",
            diags,
        ));
    }
    let path = lock::lock_path(&loaded);
    let st = lock::state(&loaded, &catalog)?;
    if check {
        let (status, reasons, exit, digest) = match &st {
            LockState::Missing => ("missing", vec![], Exit::Compatibility, None),
            LockState::Stale(r) => ("stale", r.clone(), Exit::Compatibility, None),
            LockState::Current(l) => ("current", vec![], Exit::Success, Some(l.digest())),
        };
        let human = match status {
            "current" => format!("{} is current\n", path.display()),
            "missing" => format!("{} is missing; run `ferrum-bastion lock`\n", path.display()),
            _ => format!(
                "{} is stale ({}); run `ferrum-bastion lock`\n",
                path.display(),
                reasons.join(", ")
            ),
        };
        return Ok(report(
            "LockResult",
            json!({"stack": loaded.name(), "path": path.display().to_string(), "status": status, "staleKeys": reasons, "digest": digest}),
            human,
            exit,
        ));
    }
    let (status, l) = match st {
        LockState::Current(l) => ("unchanged", l),
        _ => {
            let l = lock::compute(&loaded, &catalog)?;
            lock::write(&loaded, &l)?;
            ("written", l)
        }
    };
    Ok(report(
        "LockResult",
        json!({"stack": loaded.name(), "path": path.display().to_string(), "status": status, "digest": l.digest(), "suite": loaded.stack.spec.suite}),
        format!("{} {status} ({})\n", path.display(), l.digest()),
        Exit::Success,
    ))
}

fn cmd_render(s: &Session, out: Option<&Path>, update_lock: bool) -> Result<Report> {
    let p = s.prepare(update_lock, true)?;
    let ctx = p.ctx();
    let out = out
        .map(absolute)
        .unwrap_or_else(|| p.loaded.dir.join("rendered"));
    let mut targets = Vec::new();
    let mut diags = p.warnings.clone();
    let mut human = String::new();
    for t in s.selected(&p.eff) {
        let tr = render::render_target(&ctx, t)?;
        let dir = render::write_target(&out, ctx.stack(), ctx.env(), &tr)?;
        human.push_str(&format!(
            "{:<20} {:<11} {} files -> {}\n",
            t.name,
            t.kind.as_str(),
            tr.files.len(),
            dir.display()
        ));
        targets.push(json!({
            "name": t.name,
            "type": t.kind.as_str(),
            "dir": dir.display().to_string(),
            "files": tr.files.len(),
            "generated": tr.files.iter().filter(|f| f.generated).map(|f| f.path.clone()).collect::<Vec<_>>(),
        }));
        diags.extend(tr.diagnostics);
    }
    human.push_str(&diag_lines(&diags));
    Ok(report(
        "RenderResult",
        json!({"stack": ctx.stack(), "environment": ctx.env(), "lockDigest": p.lock.digest(), "outDir": out.display().to_string(), "targets": targets, "diagnostics": diags}),
        human,
        Exit::Success,
    ))
}

fn cmd_plan(s: &Session, update_lock: bool) -> Result<Report> {
    let p = s.prepare(update_lock, true)?;
    let ctx = p.ctx();
    let compose = s.compose_cmd(&p.eff, false)?;
    let root = p.state.deployed_dir(ctx.stack(), ctx.env());
    let tcs = s.target_ctxs(&p, &root, &compose)?;
    let mut steps = plan::build(&ctx, &tcs, &s.g().targets, true);
    // Paths below the stack directory are shown relative to it, so a plan approved in one
    // checkout compares equal to the same plan made in another (pipelines/scripts).
    let base = format!("{}/", p.loaded.dir.display());
    for st in &mut steps {
        st.command = st.command.replace(&base, "./");
    }
    let waves = plan::schedule(&p.eff, &s.g().targets);
    let render_digest = plan::render_digest(&ctx, &s.selected(&p.eff), &base)?;
    let mut human = format!(
        "Plan for {}/{} (lock {}, render {})\n",
        ctx.stack(),
        ctx.env(),
        p.lock.digest(),
        render_digest
    );
    for (i, st) in steps.iter().enumerate() {
        human.push_str(&format!(
            "{:>3}. [wave {}] {:<28} {:<10} {}\n",
            i + 1,
            st.wave + 1,
            st.id,
            st.tool,
            st.command
        ));
    }
    human.push_str(&diag_lines(&p.warnings));
    let mut doc = plan::plan_document(&ctx, &steps, &waves);
    doc["renderDigest"] = json!(render_digest);
    doc["diagnostics"] = json!(p.warnings);
    let body = doc
        .as_object()
        .cloned()
        .map(Value::Object)
        .unwrap_or(Value::Null);
    Ok(report("Plan", body, human, Exit::Success))
}

// --- provision / deploy / apply --------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Provision,
    Deploy,
    Apply,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Provision => "provision",
            Mode::Deploy => "deploy",
            Mode::Apply => "apply",
        }
    }
}

/// Policy gates shared by mutating commands.
fn policy_gates(s: &Session, p: &Prepared, flags: &DeployFlags, mode: Mode) -> Result<()> {
    let env = p.eff.env.name.clone();
    if p.eff.protected() {
        deploy::confirm_env(
            &env,
            flags.confirm.as_deref(),
            s.interactive,
            s.prompt,
            &format!("{} of protected environment {env}", mode.name()),
            "BST-5101",
        )?;
    }
    if let Some(mw) = &p.eff.env.maintenance_window
        && !flags.ignore_maintenance_window
        && !deploy::within_window(mw, Utc::now())
    {
        return Err(BastionError::policy(
            "BST-5102",
            format!(
                "outside the maintenance window of {env} ({} {} UTC for {} minutes)",
                mw.days.join(","),
                mw.start,
                mw.duration_minutes
            ),
        )
        .with_hint("wait for the window or pass --ignore-maintenance-window"));
    }
    if let Some(src) = &p.eff.env.promotes_from {
        let digest = p.lock.digest();
        match state::last_successful_lock(&p.state, p.eff.stack(), src)? {
            Some(d) if d == digest => {}
            Some(d) => {
                return Err(BastionError::policy("BST-5103", format!("{env} promotes from {src}, whose last successful deployment used lock {d}, not {digest}"))
                    .with_hint(format!("deploy this lock to {src} first")));
            }
            None => {
                return Err(BastionError::policy("BST-5103", format!("{env} promotes from {src}, which has no successful deployment recorded in {}", p.state.root.display()))
                    .with_hint(format!("deploy {src} first (with the same state directory)")));
            }
        }
    }
    Ok(())
}

/// Render every selected target into `<state>/deployed/<stack>-<env>/<target>`.
fn render_deployed(s: &Session, p: &Prepared) -> Result<(PathBuf, Vec<Diagnostic>)> {
    let ctx = p.ctx();
    let root = p.state.deployed_dir(ctx.stack(), ctx.env());
    let mut diags = Vec::new();
    for t in s.selected(&p.eff) {
        let tr = render::render_target(&ctx, t)?;
        render::write_target_dir(&root.join(&t.name), &tr)?;
        diags.extend(tr.diagnostics);
    }
    Ok((root, diags))
}

fn run_doc(run: &RunRecord, extra: Value) -> Value {
    let mut v = serde_json::to_value(run).unwrap_or(Value::Null);
    if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
        o.remove("apiVersion");
        o.remove("kind");
        for (k, x) in e {
            o.insert(k, x);
        }
    }
    v
}

fn run_human(run: &RunRecord) -> String {
    let mut h = format!(
        "run {} ({} {}/{}): {}\n",
        run.run_id, run.command, run.stack, run.environment, run.status
    );
    for st in &run.steps {
        h.push_str(&format!(
            "  {:<10} {:<28} {}\n",
            st.status.as_str(),
            st.id,
            st.message
                .clone()
                .unwrap_or_default()
                .lines()
                .next()
                .unwrap_or("")
        ));
    }
    if run.status != "succeeded" {
        h.push_str(&format!(
            "resume with: ferrum-bastion {} --env {} --resume {}\n",
            run.command, run.environment, run.run_id
        ));
    }
    h
}

fn cmd_deploy(s: &Session, flags: &DeployFlags, mode: Mode, yes: bool) -> Result<Report> {
    let p = s.prepare(flags.lock.update_lock, true)?;
    policy_gates(s, &p, flags, mode)?;
    let ctx = p.ctx();
    let (stack, env) = (ctx.stack().to_string(), ctx.env().to_string());
    p.state.ensure()?;
    let run_id = match &flags.resume {
        Some(r) => r.clone(),
        None => state::new_run_id()?,
    };
    let dl = DeployLock::acquire(&p.state, &stack, &env, &state::holder(&run_id, mode.name()))?;
    if let Some(h) = &dl.recovered {
        (s.log)(&format!(
            "recovered the deployment lock left by run {} (pid {} on {})",
            h.run_id, h.pid, h.host
        ));
    }
    let run = match &flags.resume {
        Some(id) => {
            let r = RunRecord::load(&p.state, id)?;
            if r.stack != stack || r.environment != env {
                return Err(BastionError::usage(
                    "BST-5012",
                    format!("run {id} belongs to {}/{}", r.stack, r.environment),
                ));
            }
            if r.lock_digest != p.lock.digest() {
                return Err(BastionError::compat(
                    "BST-5012",
                    format!(
                        "run {id} used lock {}; the current lock is {}",
                        r.lock_digest,
                        p.lock.digest()
                    ),
                )
                .with_hint("start a new run instead of resuming"));
            }
            r
        }
        None => RunRecord::new(&run_id, mode.name(), &stack, &env, &p.lock.digest()),
    };
    let (root, rdiags) = render_deployed(s, &p)?;
    for d in &rdiags {
        (s.log)(&d.to_string());
    }
    let any_compose = mode != Mode::Provision
        && s.selected(&p.eff)
            .iter()
            .any(|t| t.kind == TargetType::Compose);
    let compose = s.compose_cmd(&p.eff, any_compose)?;
    let tcs = s.target_ctxs(&p, &root, &compose)?;
    let all = plan::build(&ctx, &tcs, &s.g().targets, mode != Mode::Deploy);
    let resolver = Resolver::new(
        s.runner,
        s.redactor.clone(),
        &p.loaded.dir,
        &p.state.secrets_dir(&stack, &env),
    );
    let exec = Executor {
        ctx: &ctx,
        runner: s.runner,
        resolver: &resolver,
        redactor: s.redactor.clone(),
        run_id: run_id.clone(),
        force_unlock: flags.force_unlock,
        allow_load_test: flags.allow_load_test,
        log: s.log,
    };
    let rollout = p.eff.env.rollout.clone().unwrap_or_default();
    let opts = RunOptions {
        max_parallel: s
            .g()
            .max_parallel
            .or(rollout.max_parallel)
            .unwrap_or(4)
            .max(1),
        halt_on_failure: rollout.halt_on_failure.unwrap_or(true),
        pause_between_waves: Duration::from_secs(rollout.pause_between_waves_seconds.unwrap_or(0)),
    };
    let infra_prep: Vec<Step> = all
        .iter()
        .filter(|st| matches!(st.kind, StepKind::InfraInit | StepKind::InfraPlan))
        .cloned()
        .collect();
    let mut run = run;
    if mode != Mode::Deploy && !infra_prep.is_empty() {
        let (r, exit) = deploy::execute(
            &exec,
            &p.state,
            &tcs,
            &infra_prep,
            run,
            &RunOptions {
                halt_on_failure: true,
                ..opts_clone(&opts)
            },
        );
        run = r;
        if exit != Exit::Success {
            return finish(s, &p, run, exit, &tcs);
        }
        let summaries: Vec<String> = run
            .steps
            .iter()
            .filter(|st| st.id.ends_with("/infra-plan"))
            .map(|st| format!("{}: {}", st.target, st.message.clone().unwrap_or_default()))
            .collect();
        let destroys = summaries.iter().any(|l| exec::plan_destroys(l));
        let text = format!(
            "Infrastructure plan for {stack}/{env}:\n  {}{}",
            summaries.join("\n  "),
            if destroys {
                "\n  WARNING: the plan destroys resources"
            } else {
                ""
            }
        );
        (s.log)(&text);
        if p.eff.protected() {
            // the protected confirmation was already given (--confirm or typed); never auto-approve
            if flags.confirm.as_deref() != Some(env.as_str()) && !s.interactive {
                return Err(BastionError::policy(
                    "BST-5104",
                    "applying infrastructure in a protected environment needs --confirm <env>",
                ));
            }
        } else if !yes {
            deploy::confirm_env(
                &env,
                flags.confirm.as_deref(),
                s.interactive,
                s.prompt,
                &text,
                "BST-5104",
            )
            .map_err(|e| {
                e.with_hint(format!(
                    "review the plan, then pass --yes (or --confirm {env})"
                ))
            })?;
        }
    } else if mode == Mode::Provision && infra_prep.is_empty() {
        return Ok(report(
            "DeploymentRun",
            json!({"runId": Value::Null, "command": "provision", "stack": stack, "environment": env, "status": "nothing-to-do", "steps": []}),
            "no target of this environment has managed infrastructure\n".into(),
            Exit::Success,
        ));
    }
    let rest: Vec<Step> = all
        .into_iter()
        .filter(|st| !matches!(st.kind, StepKind::InfraInit | StepKind::InfraPlan))
        .filter(|st| mode != Mode::Provision || st.is_infra())
        .collect();
    let (run, exit) = deploy::execute(&exec, &p.state, &tcs, &rest, run, &opts);
    drop(dl);
    finish(s, &p, run, exit, &tcs)
}

fn opts_clone(o: &RunOptions) -> RunOptions {
    RunOptions {
        max_parallel: o.max_parallel,
        halt_on_failure: o.halt_on_failure,
        pause_between_waves: Duration::ZERO,
    }
}

fn finish(
    _s: &Session,
    p: &Prepared,
    run: RunRecord,
    exit: Exit,
    tcs: &[TargetCtx],
) -> Result<Report> {
    let targets: Vec<String> = tcs.iter().map(|t| t.target.name.clone()).collect();
    state::append_history(
        &p.state,
        &run.stack,
        &run.environment,
        &state::history_entry(&run, &targets),
    )?;
    let human = run_human(&run);
    let doc = run_doc(
        &run,
        json!({"stateDir": p.state.root.display().to_string()}),
    );
    Ok(report("DeploymentRun", doc, human, exit))
}

// --- verify / status / diff / drift ----------------------------------------------------------

fn deployed_root(p: &Prepared) -> Result<PathBuf> {
    let root = p.state.deployed_dir(p.eff.stack(), &p.eff.env.name);
    if !root.is_dir() {
        return Err(BastionError::failure(
            "BST-7002",
            format!(
                "nothing has been deployed for {}/{} from {}",
                p.eff.stack(),
                p.eff.env.name,
                p.state.root.display()
            ),
        )
        .with_hint("run `ferrum-bastion deploy` first (or pass the --state-dir used for it)"));
    }
    Ok(root)
}

fn executor<'a>(
    s: &'a Session,
    ctx: &'a Context<'a>,
    resolver: &'a Resolver<'a>,
    allow_load_test: bool,
) -> Executor<'a> {
    Executor {
        ctx,
        runner: s.runner,
        resolver,
        redactor: s.redactor.clone(),
        run_id: format!("verify-{}", Utc::now().compact()),
        force_unlock: false,
        allow_load_test,
        log: s.log,
    }
}

fn cmd_verify(s: &Session, allow_load_test: bool) -> Result<Report> {
    let p = s.prepare(false, false)?;
    let ctx = p.ctx();
    let root = deployed_root(&p)?;
    let compose = s.compose_cmd(&p.eff, true)?;
    let tcs = s.target_ctxs(&p, &root, &compose)?;
    let resolver = Resolver::new(
        s.runner,
        s.redactor.clone(),
        &p.loaded.dir,
        &p.state.secrets_dir(ctx.stack(), ctx.env()),
    );
    let ex = executor(s, &ctx, &resolver, allow_load_test);
    let mut checks: Vec<Check> = Vec::new();
    for tc in &tcs {
        if !tc.dir.is_dir() {
            checks.push(Check {
                target: tc.target.name.clone(),
                name: "deployed".into(),
                ok: false,
                skipped: false,
                detail: "target was never deployed".into(),
            });
            continue;
        }
        checks.extend(ex.verify_target(tc)?);
    }
    let ok = !checks.iter().any(Check::failed);
    let mut human = String::new();
    for c in &checks {
        human.push_str(&format!(
            "{:<4} {:<16} {:<40} {}\n",
            c.label(),
            c.target,
            c.name,
            c.detail
        ));
    }
    Ok(report(
        "VerifyReport",
        json!({"stack": ctx.stack(), "environment": ctx.env(), "ok": ok, "checks": checks}),
        human,
        if ok { Exit::Success } else { Exit::Failure },
    ))
}

fn cmd_status(s: &Session, summary: bool) -> Result<Report> {
    let p = s.prepare(false, false)?;
    let ctx = p.ctx();
    let (stack, env) = (ctx.stack().to_string(), ctx.env().to_string());
    let root = p.state.deployed_dir(&stack, &env);
    let compose = s.compose_cmd(&p.eff, false)?;
    let tcs = s.target_ctxs(&p, &root, &compose)?;
    let resolver = Resolver::new(
        s.runner,
        s.redactor.clone(),
        &p.loaded.dir,
        &p.state.secrets_dir(&stack, &env),
    );
    let ex = executor(s, &ctx, &resolver, false);
    let history = state::read_history(&p.state, &stack, &env)?;
    let last = history.last().cloned();
    let mut targets = Vec::new();
    for tc in &tcs {
        let t = &tc.target;
        let mut entry =
            json!({"name": t.name, "type": t.kind.as_str(), "deployed": tc.dir.is_dir()});
        if tc.dir.is_dir() {
            match t.kind {
                TargetType::Compose => {
                    match ex.run_read(&tc.compose_cmd(&["ps", "--all", "--format", "json"])) {
                        Ok(o) => {
                            entry["services"] = json!(exec::parse_compose_ps(&o.stdout).iter().map(|c| json!({"service": c.service, "state": c.state, "health": c.health, "image": c.image})).collect::<Vec<_>>());
                        }
                        Err(e) => entry["error"] = json!(e.to_string()),
                    }
                }
                TargetType::Kubernetes => {
                    match ex.run_read(&tc.helm(&["list", "--output", "json"])) {
                        Ok(o) => {
                            let v: Value = serde_json::from_str(&o.stdout).unwrap_or(Value::Null);
                            let names: Vec<String> = tc
                                .layout
                                .as_ref()
                                .map(|l| l.releases.iter().map(|r| r.name.clone()).collect())
                                .unwrap_or_default();
                            let rel: Vec<Value> = v.as_array().into_iter().flatten().filter(|r| r.get("name").and_then(Value::as_str).is_some_and(|n| names.iter().any(|x| x == n))).map(|r| json!({"name": r.get("name"), "status": r.get("status"), "chart": r.get("chart"), "appVersion": r.get("app_version"), "revision": r.get("revision")})).collect();
                            entry["releases"] = json!(rel);
                            if let Some(l) = &tc.layout {
                                entry["context"] = json!(l.context);
                                entry["namespace"] = json!(l.namespace);
                            }
                        }
                        Err(e) => entry["error"] = json!(e.to_string()),
                    }
                }
                TargetType::Vm => {
                    entry["note"] =
                        json!("hosts are not queried by status; run `ferrum-bastion verify`");
                    entry["hosts"] = json!(
                        t.vm.as_ref()
                            .map(|v| v
                                .hosts
                                .iter()
                                .map(|h| h.address.clone())
                                .collect::<Vec<_>>())
                            .unwrap_or_default()
                    );
                }
            }
        }
        if let Some(url) = ex.proxy_url(tc) {
            entry["proxyUrl"] = json!(url);
        }
        let outputs = ex.outputs_file(&t.name);
        if let Ok(text) = std::fs::read_to_string(&outputs) {
            entry["infrastructureOutputs"] = serde_json::from_str(&text).unwrap_or(Value::Null);
        }
        targets.push(entry);
    }
    let credentials = credential_locations(&p);
    let mut doc = json!({"stack": stack, "environment": env, "lockDigest": p.lock.digest(), "lastRun": last, "targets": targets, "credentials": credentials});
    let mut human = format!("{stack}/{env}  lock {}\n", p.lock.digest());
    if let Some(l) = &last {
        human.push_str(&format!(
            "last run: {} {} {} at {}\n",
            l.get("runId").and_then(Value::as_str).unwrap_or("?"),
            l.get("command").and_then(Value::as_str).unwrap_or("?"),
            l.get("status").and_then(Value::as_str).unwrap_or("?"),
            l.get("finishedAt").and_then(Value::as_str).unwrap_or("?")
        ));
    }
    for t in doc["targets"].as_array().cloned().unwrap_or_default() {
        human.push_str(&format!(
            "- {} ({}) deployed={}\n",
            t["name"].as_str().unwrap_or(""),
            t["type"].as_str().unwrap_or(""),
            t["deployed"]
        ));
        for svc in t["services"].as_array().into_iter().flatten() {
            human.push_str(&format!(
                "    {} {} {}\n",
                svc["service"].as_str().unwrap_or(""),
                svc["state"].as_str().unwrap_or(""),
                svc["health"].as_str().unwrap_or("")
            ));
        }
        for r in t["releases"].as_array().into_iter().flatten() {
            human.push_str(&format!(
                "    {} {} {}\n",
                r["name"].as_str().unwrap_or(""),
                r["status"].as_str().unwrap_or(""),
                r["chart"].as_str().unwrap_or("")
            ));
        }
    }
    if summary {
        let md = summary_markdown(&p, &doc);
        let path = p.state.summary_file(&stack, &env);
        if let Some(parent) = path.parent() {
            create_dir_mode(parent, 0o700)?;
        }
        write_atomic(&path, s.redactor.redact(&md).as_bytes(), Some(0o644))?;
        doc["summaryFile"] = json!(path.display().to_string());
        human.push_str(&format!("summary written to {}\n", path.display()));
    }
    Ok(report("StatusReport", doc, human, Exit::Success))
}

/// Where credentials live (never their values).
fn credential_locations(p: &Prepared) -> Value {
    let eff = &p.eff;
    let mut out = Vec::new();
    for name in crate::secretplan::used_secrets(eff) {
        if let Some(r) = eff.secrets.get(name) {
            let at = match r {
                crate::model::SecretRef::Generate(_) => format!(
                    "generated by Bastion; stored in {} and in the target secret store",
                    p.state
                        .secrets_dir(eff.stack(), &eff.env.name)
                        .join(crate::secrets::GENERATED_FILE)
                        .display()
                ),
                other => other.describe(),
            };
            out.push(json!({"secret": name, "location": at}));
        }
    }
    if eff.has_target_type(TargetType::Kubernetes) {
        out.push(json!({"secret": "Kubernetes Secrets", "location": "ferrum-edge-credentials, ferrum-foundry-credentials, ferrum-nexus-credentials, ... in the target namespace (render contract 3.4)"}));
    }
    if eff.has_target_type(TargetType::Compose) {
        out.push(json!({"secret": "compose env files", "location": p.state.secrets_dir(eff.stack(), &eff.env.name).display().to_string()}));
    }
    Value::Array(out)
}

fn summary_markdown(p: &Prepared, doc: &Value) -> String {
    let eff = &p.eff;
    let mut md = format!(
        "# {} / {}\n\n- Suite: `{}` (profile `{}`)\n- Lock: `{}`\n- Protected: {}\n",
        eff.stack(),
        eff.env.name,
        eff.suite,
        eff.profile,
        p.lock.digest(),
        eff.protected()
    );
    if let Some(l) = doc.get("lastRun").filter(|v| !v.is_null()) {
        md.push_str(&format!(
            "- Last run: `{}` {} ({}), finished {}\n",
            l["runId"].as_str().unwrap_or("?"),
            l["command"].as_str().unwrap_or("?"),
            l["status"].as_str().unwrap_or("?"),
            l["finishedAt"].as_str().unwrap_or("?")
        ));
    }
    md.push_str("\n## Targets\n\n| Target | Type | Deployed | Details |\n|---|---|---|---|\n");
    for t in doc["targets"].as_array().into_iter().flatten() {
        let mut details = Vec::new();
        if let Some(u) = t["proxyUrl"].as_str() {
            details.push(format!("proxy {u}"));
        }
        if let (Some(c), Some(n)) = (t["context"].as_str(), t["namespace"].as_str()) {
            details.push(format!("context `{c}`, namespace `{n}`"));
        }
        for svc in t["services"].as_array().into_iter().flatten() {
            details.push(format!(
                "{} {}",
                svc["service"].as_str().unwrap_or(""),
                if svc["health"].as_str().unwrap_or("").is_empty() {
                    svc["state"].as_str().unwrap_or("")
                } else {
                    svc["health"].as_str().unwrap_or("")
                }
            ));
        }
        for r in t["releases"].as_array().into_iter().flatten() {
            details.push(format!(
                "{} {}",
                r["name"].as_str().unwrap_or(""),
                r["status"].as_str().unwrap_or("")
            ));
        }
        md.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            t["name"].as_str().unwrap_or(""),
            t["type"].as_str().unwrap_or(""),
            t["deployed"],
            details.join("; ")
        ));
    }
    md.push_str("\n## Where credentials live\n\nThis summary contains no credentials. They are kept here:\n\n");
    for c in doc["credentials"].as_array().into_iter().flatten() {
        md.push_str(&format!(
            "- `{}`: {}\n",
            c["secret"].as_str().unwrap_or(""),
            c["location"].as_str().unwrap_or("")
        ));
    }
    md
}

fn cmd_diff(s: &Session) -> Result<Report> {
    let p = s.prepare(false, false)?;
    let ctx = p.ctx();
    let deployed = p.state.deployed_dir(ctx.stack(), ctx.env());
    let mut items = Vec::new();
    let mut human = String::new();
    let mut changed_any = false;
    for t in s.selected(&p.eff) {
        let tr = render::render_target(&ctx, t)?;
        let dir = deployed.join(&t.name);
        let old: Vec<String> = render::previous_files(&dir).unwrap_or_default();
        let mut added = Vec::new();
        let mut changed = Vec::new();
        let mut text = String::new();
        for f in &tr.files {
            let p_old = dir.join(&f.path);
            match std::fs::read(&p_old) {
                Ok(bytes) if bytes == f.contents => {}
                Ok(bytes) => {
                    changed.push(f.path.clone());
                    if f.path != render::MANIFEST_FILE {
                        let a = String::from_utf8_lossy(&bytes).into_owned();
                        let b = String::from_utf8_lossy(&f.contents).into_owned();
                        let d = similar::TextDiff::from_lines(&a, &b);
                        text.push_str(
                            &d.unified_diff()
                                .header(
                                    &format!("deployed/{}", f.path),
                                    &format!("rendered/{}", f.path),
                                )
                                .to_string(),
                        );
                    }
                }
                Err(_) => added.push(f.path.clone()),
            }
        }
        let removed: Vec<String> = old
            .into_iter()
            .filter(|o| !tr.files.iter().any(|f| &f.path == o))
            .collect();
        let has = !added.is_empty() || !changed.is_empty() || !removed.is_empty();
        changed_any |= has;
        human.push_str(&format!(
            "{}: {}\n",
            t.name,
            if !dir.is_dir() {
                "never deployed".to_string()
            } else if has {
                format!(
                    "{} changed, {} added, {} removed",
                    changed.len(),
                    added.len(),
                    removed.len()
                )
            } else {
                "no changes".into()
            }
        ));
        human.push_str(&s.redactor.redact(&text));
        items.push(json!({"target": t.name, "deployed": dir.is_dir(), "added": added, "changed": changed, "removed": removed, "diff": s.redactor.redact(&text)}));
    }
    Ok(report(
        "DiffReport",
        json!({"stack": ctx.stack(), "environment": ctx.env(), "hasChanges": changed_any, "targets": items}),
        human,
        Exit::Success,
    ))
}

fn cmd_drift(s: &Session, fail: bool) -> Result<Report> {
    let p = s.prepare(false, false)?;
    let ctx = p.ctx();
    let root = deployed_root(&p)?;
    let compose = s.compose_cmd(&p.eff, true)?;
    let tcs = s.target_ctxs(&p, &root, &compose)?;
    let resolver = Resolver::new(
        s.runner,
        s.redactor.clone(),
        &p.loaded.dir,
        &p.state.secrets_dir(ctx.stack(), ctx.env()),
    );
    let ex = executor(s, &ctx, &resolver, false);
    let mut items = Vec::new();
    let mut item = |target: &str, resource: &str, status: &str, detail: String| {
        items.push(
            json!({"target": target, "resource": resource, "status": status, "detail": detail}),
        );
    };
    for tc in &tcs {
        let t = &tc.target;
        if !tc.dir.is_dir() {
            item(
                &t.name,
                "deployment",
                "not-checked",
                "never deployed".into(),
            );
            continue;
        }
        match t.kind {
            TargetType::Compose => {
                let env_text = std::fs::read_to_string(tc.dir.join(render::compose::ENV_FILE))
                    .unwrap_or_default();
                let want = |k: &str| {
                    env_text
                        .lines()
                        .find_map(|l| l.strip_prefix(&format!("{k}=")))
                        .map(|v| v.trim_matches('\'').to_string())
                };
                let o = ex.run_read(&tc.compose_cmd(&["ps", "--all", "--format", "json"]))?;
                let ps = exec::parse_compose_ps(&o.stdout);
                for (svc, key) in [
                    ("edge", "FERRUM_EDGE_IMAGE"),
                    ("foundry", "FERRUM_FOUNDRY_IMAGE"),
                    ("nexus", "FERRUM_NEXUS_IMAGE"),
                    ("postgres", "POSTGRES_IMAGE"),
                ] {
                    if !render::compose::services(&p.eff).contains(&svc) {
                        continue;
                    }
                    let expected = want(key).unwrap_or_default();
                    match ps.iter().find(|c| c.service == svc) {
                        None => item(
                            &t.name,
                            &format!("service {svc}"),
                            "drifted",
                            "container missing".into(),
                        ),
                        Some(c) if c.image != expected => item(
                            &t.name,
                            &format!("service {svc}"),
                            "drifted",
                            format!("image {} (expected {expected})", c.image),
                        ),
                        Some(c) if c.state != "running" => item(
                            &t.name,
                            &format!("service {svc}"),
                            "drifted",
                            format!("state {}", c.state),
                        ),
                        Some(_) => item(&t.name, &format!("service {svc}"), "in-sync", expected),
                    }
                }
            }
            TargetType::Kubernetes => {
                if let Some(l) = &tc.layout {
                    for r in &l.releases {
                        let o = ex
                            .probe_pub(&tc.helm(&["get", "values", &r.name, "--output", "json"]))?;
                        if !o.success() {
                            item(
                                &t.name,
                                &format!("release {}", r.name),
                                "drifted",
                                "release not found".into(),
                            );
                            continue;
                        }
                        let live: Value = serde_json::from_str(&o.stdout).unwrap_or(Value::Null);
                        let text =
                            std::fs::read_to_string(tc.dir.join(&r.values)).unwrap_or_default();
                        let want = crate::util::parse_yaml(&text, &r.values).unwrap_or(Value::Null);
                        if crate::util::sorted(&live) == crate::util::sorted(&want) {
                            item(
                                &t.name,
                                &format!("release {}", r.name),
                                "in-sync",
                                "values match".into(),
                            );
                        } else {
                            item(
                                &t.name,
                                &format!("release {}", r.name),
                                "drifted",
                                "live Helm values differ from the deployed render".into(),
                            );
                        }
                    }
                }
            }
            TargetType::Vm => item(
                &t.name,
                "hosts",
                "not-checked",
                "VM drift is not inspected; run `ferrum-bastion verify`".into(),
            ),
        }
        if t.managed_infra().is_some()
            && let Some(spec) =
                tc.tofu(&["plan", "-input=false", "-lock=false", "-detailed-exitcode"])
        {
            let o = ex.probe_pub(&spec)?;
            match o.status {
                Some(0) => item(&t.name, "infrastructure", "in-sync", "no changes".into()),
                Some(2) => item(
                    &t.name,
                    "infrastructure",
                    "drifted",
                    exec::plan_summary(&o.stdout),
                ),
                _ => item(
                    &t.name,
                    "infrastructure",
                    "not-checked",
                    format!(
                        "plan failed: {}",
                        s.redactor.redact(o.stderr.lines().last().unwrap_or(""))
                    ),
                ),
            }
        }
    }
    let drifted = items.iter().any(|i| i["status"] == "drifted");
    let mut human = String::new();
    for i in &items {
        human.push_str(&format!(
            "{:<12} {:<16} {:<24} {}\n",
            i["status"].as_str().unwrap_or(""),
            i["target"].as_str().unwrap_or(""),
            i["resource"].as_str().unwrap_or(""),
            i["detail"].as_str().unwrap_or("")
        ));
    }
    Ok(report(
        "DriftReport",
        json!({"stack": ctx.stack(), "environment": ctx.env(), "drifted": drifted, "items": items}),
        human,
        if drifted && fail {
            Exit::Failure
        } else {
            Exit::Success
        },
    ))
}

// --- destroy -----------------------------------------------------------------------------

fn cmd_destroy(
    s: &Session,
    confirm: Option<&str>,
    allow_protected: bool,
    delete_data: bool,
) -> Result<Report> {
    let p = s.prepare(false, false)?;
    let ctx = p.ctx();
    let (stack, env) = (ctx.stack().to_string(), ctx.env().to_string());
    if p.eff.protected() && !allow_protected {
        return Err(BastionError::policy(
            "BST-5201",
            format!("{env} is protected; destroy also needs --allow-protected"),
        ));
    }
    let what = format!(
        "destroy the Bastion-managed deployment of {stack}/{env} ({}){}",
        s.selected(&p.eff)
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        if delete_data {
            " INCLUDING DATA (volumes, PVCs, Bastion-created namespace)"
        } else {
            ""
        }
    );
    deploy::confirm_env(&env, confirm, s.interactive, s.prompt, &what, "BST-5202")?;
    p.state.ensure()?;
    let run_id = state::new_run_id()?;
    let _dl = DeployLock::acquire(&p.state, &stack, &env, &state::holder(&run_id, "destroy"))?;
    let root = p.state.deployed_dir(&stack, &env);
    if !root.is_dir() {
        render_deployed(s, &p)?;
    }
    let any_compose = s
        .selected(&p.eff)
        .iter()
        .any(|t| t.kind == TargetType::Compose);
    let compose = s.compose_cmd(&p.eff, any_compose)?;
    let tcs = s.target_ctxs(&p, &root, &compose)?;
    let resolver = Resolver::new(
        s.runner,
        s.redactor.clone(),
        &p.loaded.dir,
        &p.state.secrets_dir(&stack, &env),
    );
    let ex = executor(s, &ctx, &resolver, false);
    let actions = destroy_targets(&ex, &tcs, delete_data, allow_protected);
    let failed = actions.iter().filter(|a| a["status"] == "failed").count();
    let ok = actions.len() - failed;
    let exit = if failed == 0 {
        Exit::Success
    } else if ok > 0 {
        Exit::Partial
    } else {
        Exit::Failure
    };
    let mut run = RunRecord::new(&run_id, "destroy", &stack, &env, &p.lock.digest());
    run.status = if failed == 0 {
        "succeeded"
    } else if ok > 0 {
        "partial"
    } else {
        "failed"
    }
    .into();
    run.finished_at = Some(Utc::now().rfc3339());
    let names: Vec<String> = tcs.iter().map(|t| t.target.name.clone()).collect();
    state::append_history(&p.state, &stack, &env, &state::history_entry(&run, &names))?;
    if failed == 0 && s.g().targets.is_empty() {
        let _ = std::fs::remove_dir_all(&root);
    }
    let mut human = String::new();
    for a in &actions {
        human.push_str(&format!(
            "{:<8} {:<16} {}\n",
            a["status"].as_str().unwrap_or(""),
            a["target"].as_str().unwrap_or(""),
            a["action"].as_str().unwrap_or("")
        ));
    }
    Ok(report(
        "DestroyResult",
        json!({"stack": stack, "environment": env, "runId": run_id, "deleteData": delete_data, "status": run.status, "actions": actions}),
        human,
        exit,
    ))
}

/// Destroy actions per target, in reverse rollout order. Only managed resources are touched.
/// Remove managed resources of `tcs`. The caller has already obtained the environment
/// confirmation (and `--allow-protected` for protected environments); those decisions are
/// forwarded to the VM remove playbook as its explicit confirmation variables.
pub fn destroy_targets(
    ex: &Executor,
    tcs: &[TargetCtx],
    delete_data: bool,
    allow_protected: bool,
) -> Vec<Value> {
    let mut actions = Vec::new();
    let mut act = |target: &str, action: String, r: Result<()>| {
        let (status, detail) = match r {
            Ok(()) => ("done", String::new()),
            Err(e) => ("failed", ex.redactor.redact(&e.to_string())),
        };
        actions
            .push(json!({"target": target, "action": action, "status": status, "detail": detail}));
    };
    for tc in tcs.iter().rev() {
        let t = &tc.target;
        match t.kind {
            TargetType::Compose => {
                let mut args = vec!["down", "--remove-orphans"];
                if delete_data {
                    args.push("--volumes");
                }
                let spec = tc.compose_cmd(&args);
                act(&t.name, spec.display(), ex.run(&spec).map(|_| ()));
            }
            TargetType::Kubernetes => {
                if let Some(l) = &tc.layout {
                    for r in l.releases.iter().rev() {
                        let spec = tc.helm(&[
                            "uninstall",
                            &r.name,
                            "--ignore-not-found",
                            "--wait",
                            "--timeout",
                            &format!("{}s", tc.timeout.as_secs()),
                        ]);
                        act(&t.name, spec.display(), ex.run(&spec).map(|_| ()));
                    }
                    let mut names: Vec<String> = l
                        .secrets
                        .iter()
                        .filter(|x| x.mode == crate::secretplan::K8sSecretMode::Managed)
                        .map(|x| x.name.to_string())
                        .collect();
                    for g in &l.generated_tls {
                        names.push(g.name.clone());
                        if let Some(ca) = &g.ca_secret {
                            names.push(ca.clone());
                        }
                    }
                    if !names.is_empty() {
                        let mut args: Vec<&str> = vec!["delete", "secret", "--ignore-not-found"];
                        args.extend(names.iter().map(String::as_str));
                        let spec = tc.kubectl(&args);
                        act(&t.name, spec.display(), ex.run(&spec).map(|_| ()));
                    }
                    if l.config_file.is_some() {
                        let spec = tc.kubectl(&[
                            "delete",
                            "configmap",
                            render::kubernetes::CONFIG_MAP,
                            "--ignore-not-found",
                        ]);
                        act(&t.name, spec.display(), ex.run(&spec).map(|_| ()));
                    }
                    let spec =
                        tc.kubectl(&["delete", "lease", &ex.lease_name(), "--ignore-not-found"]);
                    act(&t.name, spec.display(), ex.run(&spec).map(|_| ()));
                    if delete_data {
                        let spec = tc.kubectl(&[
                            "delete",
                            "pvc",
                            "--ignore-not-found",
                            "-l",
                            "app.kubernetes.io/instance in (ferrum-postgres,ferrum-nexus)",
                        ]);
                        act(&t.name, spec.display(), ex.run(&spec).map(|_| ()));
                        if l.create_namespace {
                            let spec = CommandSpec::new("kubectl", {
                                let mut a = vec!["--context".to_string(), l.context.clone()];
                                if let Some(k) = &l.kubeconfig {
                                    a.extend(["--kubeconfig".to_string(), k.clone()]);
                                }
                                a.extend([
                                    "delete".to_string(),
                                    "namespace".into(),
                                    l.namespace.clone(),
                                    "--ignore-not-found".into(),
                                    "-l".into(),
                                    "bastion.ferrumedge.com/ownership=managed".into(),
                                ]);
                                a
                            })
                            .timeout(tc.timeout);
                            act(&t.name, spec.display(), ex.run(&spec).map(|_| ()));
                        }
                    }
                }
            }
            // Instances created by the blueprint go with `tofu destroy` below.
            TargetType::Vm if render::vm::blueprint_installed(t) => {}
            TargetType::Vm => {
                if !tc.dir.join(render::vm::REMOVE_PLAYBOOK).is_file() {
                    act(
                        &t.name,
                        "ansible-playbook playbooks/remove.yml".into(),
                        Err(BastionError::missing(
                            "BST-6120",
                            "the Ansible bundle is not part of this build",
                        )),
                    );
                } else {
                    let env_name = ex.ctx.env().to_string();
                    let mut extra: Vec<(&str, &str)> =
                        vec![("bastion_remove_confirm", env_name.as_str())];
                    if delete_data {
                        extra.push(("bastion_remove_data", "true"));
                    }
                    if allow_protected {
                        extra.push(("bastion_remove_protected", "true"));
                    }
                    let spec = tc.ansible_with(ex.ctx, render::vm::REMOVE_PLAYBOOK, &extra);
                    act(&t.name, spec.display(), ex.run(&spec).map(|_| ()));
                }
            }
        }
        if t.managed_infra().is_some() {
            let plan = tc.tofu(&[
                "plan",
                "-destroy",
                "-input=false",
                "-out=bastion-destroy.tfplan",
            ]);
            let apply = tc.tofu(&["apply", "-input=false", "bastion-destroy.tfplan"]);
            if let (Some(pl), Some(ap)) = (plan, apply) {
                let init = tc.tofu(&["init", "-input=false"]);
                let r = init
                    .map(|i| ex.run(&i).map(|_| ()))
                    .unwrap_or(Ok(()))
                    .and_then(|_| ex.run(&pl).map(|_| ()))
                    .and_then(|_| ex.run(&ap).map(|_| ()));
                act(&t.name, format!("{}; {}", pl.display(), ap.display()), r);
            }
        } else if let Some(i) = &t.infrastructure {
            act(
                &t.name,
                format!(
                    "infrastructure ({}) has ownership existing: not touched",
                    i.provider
                ),
                Ok(()),
            );
        }
    }
    actions
}

// --- doctor / inventory / catalog / history ----------------------------------------------

fn version_of(text: &str) -> Option<String> {
    text.split(|c: char| c.is_whitespace() || c == ',' || c == '"' || c == '[' || c == ']')
        .map(|w| w.trim_start_matches('v'))
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()) && w.contains('.'))
        .map(|w| {
            w.trim_end_matches(|c: char| !c.is_ascii_digit())
                .to_string()
        })
}

fn cmd_doctor(s: &Session) -> Result<Report> {
    let catalog = Catalog::load()?;
    let stack = load::load(&s.g().stack).ok();
    let effs: Vec<Effective> = stack
        .as_ref()
        .map(|l| {
            l.stack
                .spec
                .environments
                .iter()
                .filter(|e| s.g().env.as_deref().is_none_or(|x| x == e.name))
                .filter_map(|e| load::effective(l, &catalog, &e.name).ok())
                .collect()
        })
        .unwrap_or_default();
    let uses = |t: TargetType| effs.iter().any(|e| e.has_target_type(t));
    let infra_tools: Vec<String> = effs
        .iter()
        .flat_map(|e| {
            e.env
                .targets
                .iter()
                .filter_map(|t| t.managed_infra().map(|i| i.tool().to_string()))
        })
        .collect();
    let secret_kinds: Vec<&str> = effs
        .iter()
        .flat_map(|e| e.secrets.values().map(|r| r.kind()))
        .collect();
    let tools: Vec<(&str, &str, Vec<&str>, bool)> = vec![
        (
            "docker",
            "docker",
            // The Engine (server) version: the compose bundle needs Docker Engine 25+.
            vec!["version", "--format", "{{.Server.Version}}"],
            uses(TargetType::Compose),
        ),
        (
            "helm",
            "helm",
            vec!["version", "--short"],
            uses(TargetType::Kubernetes),
        ),
        (
            "kubectl",
            "kubectl",
            vec!["version", "--client", "-o", "json"],
            uses(TargetType::Kubernetes),
        ),
        (
            "ansible-core",
            "ansible-playbook",
            vec!["--version"],
            uses(TargetType::Vm),
        ),
        (
            "tofu",
            "tofu",
            vec!["version"],
            infra_tools.iter().any(|t| t == "tofu"),
        ),
        (
            "terraform",
            "terraform",
            vec!["version"],
            infra_tools.iter().any(|t| t == "terraform"),
        ),
        (
            "aws",
            "aws",
            vec!["--version"],
            secret_kinds.contains(&"aws"),
        ),
        ("az", "az", vec!["version"], secret_kinds.contains(&"azure")),
        (
            "gcloud",
            "gcloud",
            vec!["--version"],
            secret_kinds.contains(&"gcp"),
        ),
        (
            "vault",
            "vault",
            vec!["version"],
            secret_kinds.contains(&"vault"),
        ),
        (
            "sops",
            "sops",
            vec!["--version"],
            secret_kinds.contains(&"sops"),
        ),
        (
            "anvil",
            "anvil",
            vec!["--version"],
            effs.iter()
                .any(|e| e.products.anvil.acceptance.unwrap_or(false)),
        ),
    ];
    let mut rows = Vec::new();
    let mut fail = false;
    for (id, prog, args, required) in tools {
        let o = s
            .runner
            .run(&CommandSpec::new(prog, args.iter().copied()).timeout(Duration::from_secs(20)));
        let (found, version) = match &o {
            Ok(out) if out.success() => {
                let text = if id == "kubectl" {
                    serde_json::from_str::<Value>(&out.stdout)
                        .ok()
                        .and_then(|v| {
                            v.pointer("/clientVersion/gitVersion")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .unwrap_or_default()
                } else {
                    format!("{} {}", out.stdout, out.stderr)
                };
                (true, version_of(&text))
            }
            Ok(_) => (true, None),
            Err(_) => (false, None),
        };
        // `docker version` fails when the Engine is unreachable: the tool is unusable.
        let engine_down = id == "docker" && found && !o.as_ref().is_ok_and(|x| x.success());
        let minimum = catalog.tool_minimum(id).map(str::to_string);
        let ok = found
            && !engine_down
            && match (&version, &minimum) {
                (Some(v), Some(m)) => crate::util::version_at_least(v, m),
                _ => true,
            };
        if required && !ok {
            fail = true;
        }
        rows.push(json!({"tool": id, "program": prog, "required": required, "found": found, "version": version, "minimum": minimum, "ok": ok}));
    }
    let compose = if uses(TargetType::Compose) || stack.is_none() {
        exec::detect_compose(s.runner).ok()
    } else {
        None
    };
    if uses(TargetType::Compose) && compose.is_none() {
        fail = true;
    }
    let mut human = String::new();
    for r in &rows {
        human.push_str(&format!(
            "{:<4} {:<14} {:<10} {:<12} min {:<8} {}\n",
            if r["ok"] == true {
                "ok"
            } else if r["found"] == true {
                "OLD"
            } else {
                "--"
            },
            r["tool"].as_str().unwrap_or(""),
            if r["required"] == true {
                "required"
            } else {
                "optional"
            },
            r["version"]
                .as_str()
                .unwrap_or(if r["found"] == true { "?" } else { "missing" }),
            r["minimum"].as_str().unwrap_or("-"),
            r["program"].as_str().unwrap_or("")
        ));
    }
    human.push_str(&format!(
        "compose: {}\n",
        compose
            .as_ref()
            .map(|c| c.join(" "))
            .unwrap_or_else(|| "not found".into())
    ));
    Ok(report(
        "DoctorReport",
        json!({"stack": stack.as_ref().map(|l| l.name().to_string()), "ok": !fail, "compose": compose.map(|c| c.join(" ")), "tools": rows}),
        human,
        if fail {
            Exit::MissingDependency
        } else {
            Exit::Success
        },
    ))
}

fn cmd_inventory(s: &Session) -> Result<Report> {
    let (loaded, catalog) = s.load()?;
    let mut envs = Vec::new();
    let mut human = String::new();
    for e in &loaded.stack.spec.environments {
        if s.g().env.as_deref().is_some_and(|x| x != e.name) {
            continue;
        }
        let eff = load::effective(&loaded, &catalog, &e.name)?;
        human.push_str(&format!(
            "{}{}\n",
            e.name,
            if eff.protected() { " (protected)" } else { "" }
        ));
        let mut targets = Vec::new();
        for t in &eff.env.targets {
            let mut d = json!({"name": t.name, "type": t.kind.as_str(), "role": t.role().as_str(), "region": t.region});
            match t.kind {
                TargetType::Compose => {
                    let c = t.compose.clone().unwrap_or_default();
                    d["project"] = json!(render::compose::project_name(&eff, t));
                    d["bindAddress"] = json!(c.bind_address.unwrap_or_else(|| "127.0.0.1".into()));
                }
                TargetType::Kubernetes => {
                    if let Some(k) = &t.kubernetes {
                        d["context"] = json!(k.context);
                        d["namespace"] = json!(k.namespace);
                    }
                }
                TargetType::Vm => {
                    if let Some(v) = &t.vm {
                        d["hosts"] = json!(v.hosts.iter().map(|h| json!({"name": h.name, "address": h.address, "groups": render::vm::host_groups(&eff, t, &h.groups)})).collect::<Vec<_>>());
                        d["inventoryFile"] = json!(v.inventory_file);
                    }
                }
            }
            if let Some(i) = &t.infrastructure {
                d["infrastructure"] = json!({"provider": i.provider, "ownership": match i.ownership { crate::model::InfraOwnership::Managed => "managed", crate::model::InfraOwnership::Existing => "existing" }, "blueprint": i.blueprint, "tool": i.tool()});
            }
            human.push_str(&format!(
                "  - {:<16} {:<11} role={}\n",
                t.name,
                t.kind.as_str(),
                t.role().as_str()
            ));
            targets.push(d);
        }
        envs.push(json!({"name": e.name, "protected": eff.protected(), "promotesFrom": eff.env.promotes_from, "targets": targets}));
    }
    Ok(report(
        "Inventory",
        json!({"stack": loaded.name(), "suite": loaded.stack.spec.suite, "profile": loaded.stack.spec.profile, "environments": envs}),
        human,
        Exit::Success,
    ))
}

fn cmd_catalog(section: CatalogSection) -> Result<Report> {
    let c = Catalog::load()?;
    let all = section == CatalogSection::All;
    let mut body = json!({});
    let mut human = String::new();
    if all || section == CatalogSection::Suites {
        body["suites"] = json!(c.suites.values().map(|s| json!({"id": s.metadata.id, "channel": s.metadata.channel, "supportStatus": s.spec.support_status, "products": s.spec.products})).collect::<Vec<_>>());
        for s in c.suites.values() {
            human.push_str(&format!(
                "suite {} ({}): {}\n",
                s.metadata.id,
                s.spec.support_status.clone().unwrap_or_default(),
                s.spec
                    .products
                    .iter()
                    .map(|(k, v)| format!("{k} {v}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    if all || section == CatalogSection::Products {
        body["products"] = json!(c.products.values().map(|p| json!({"id": p.metadata.id, "name": p.metadata.name, "role": p.spec.role, "deployable": p.spec.deployable, "versions": p.spec.versions.iter().map(|v| v.version.clone()).collect::<Vec<_>>()})).collect::<Vec<_>>());
        for p in c.products.values() {
            human.push_str(&format!(
                "product {:<12} {:<10} versions {}\n",
                p.metadata.id,
                p.spec.role,
                p.spec
                    .versions
                    .iter()
                    .map(|v| v.version.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    if all || section == CatalogSection::Profiles {
        body["profiles"] = json!(c.profiles.values().map(|p| json!({"id": p.metadata.id, "title": p.metadata.title, "status": p.metadata.status, "supportedTargets": p.spec.supported_targets, "products": p.spec.products, "summary": p.spec.summary})).collect::<Vec<_>>());
        for p in c.profiles.values() {
            human.push_str(&format!(
                "profile {:<22} {:<13} targets {}\n",
                p.metadata.id,
                p.metadata.status,
                p.spec.supported_targets.join(",")
            ));
        }
    }
    if all || section == CatalogSection::Providers {
        let entry = |e: &crate::catalog::ProviderEntry| json!({"id": e.id, "name": e.name, "status": e.status, "tools": e.tools, "blueprints": e.blueprints});
        body["providers"] = json!({
            "targets": c.providers.targets.iter().map(entry).collect::<Vec<_>>(),
            "infrastructure": c.providers.infrastructure.iter().map(entry).collect::<Vec<_>>(),
            "localClusters": c.providers.local_clusters.iter().map(entry).collect::<Vec<_>>(),
        });
        for e in c
            .providers
            .targets
            .iter()
            .chain(&c.providers.infrastructure)
            .chain(&c.providers.local_clusters)
        {
            human.push_str(&format!("provider {:<14} {}\n", e.id, e.status));
        }
    }
    Ok(report("Catalog", body, human, Exit::Success))
}

fn cmd_history(s: &Session, limit: usize) -> Result<Report> {
    let (loaded, _) = s.load()?;
    let st = s.state_for(&loaded);
    let mut entries = Vec::new();
    for e in &loaded.stack.spec.environments {
        if s.g().env.as_deref().is_some_and(|x| x != e.name) {
            continue;
        }
        entries.extend(state::read_history(&st, loaded.name(), &e.name)?);
    }
    entries.sort_by(|a, b| {
        a.get("startedAt")
            .and_then(Value::as_str)
            .cmp(&b.get("startedAt").and_then(Value::as_str))
    });
    let skip = entries.len().saturating_sub(limit);
    let entries: Vec<Value> = entries.into_iter().skip(skip).collect();
    let mut human = String::new();
    for e in &entries {
        human.push_str(&format!(
            "{} {:<26} {:<10} {:<10} {:<10} {}\n",
            e.get("startedAt").and_then(Value::as_str).unwrap_or(""),
            e.get("runId").and_then(Value::as_str).unwrap_or(""),
            e.get("environment").and_then(Value::as_str).unwrap_or(""),
            e.get("command").and_then(Value::as_str).unwrap_or(""),
            e.get("status").and_then(Value::as_str).unwrap_or(""),
            e.get("lockDigest").and_then(Value::as_str).unwrap_or("")
        ));
    }
    if entries.is_empty() {
        human.push_str("no deployments recorded\n");
    }
    Ok(report(
        "History",
        json!({"stack": loaded.name(), "environment": s.g().env, "entries": entries}),
        human,
        Exit::Success,
    ))
}

// --- build -------------------------------------------------------------------------------

fn cmd_build_nexus(
    s: &Session,
    tag: Option<&str>,
    push: Option<&str>,
    platform: Option<&str>,
) -> Result<Report> {
    let catalog = Catalog::load()?;
    let loaded = load::load(&s.g().stack).ok();
    let suite_id = loaded
        .as_ref()
        .map(|l| l.stack.spec.suite.clone())
        .or_else(|| catalog.suites.keys().next_back().cloned())
        .ok_or_else(|| BastionError::compat("BST-2001", "the catalog has no suite release"))?;
    let suite = catalog.suite(&suite_id).ok_or_else(|| {
        BastionError::compat(
            "BST-2001",
            format!("suite {suite_id} is not in the catalog"),
        )
    })?;
    let pv = catalog.product_version(suite, "nexus").ok_or_else(|| {
        BastionError::compat(
            "BST-2002",
            format!("suite {suite_id} pins no Nexus version"),
        )
    })?;
    let script = crate::embedded::get("scripts/build-nexus-image.sh").ok_or_else(|| {
        BastionError::missing(
            "BST-6130",
            "scripts/build-nexus-image.sh is not part of this ferrum-bastion build",
        )
    })?;
    let st = match &loaded {
        Some(l) => s.state_for(l),
        None => StateDir::new(
            s.g()
                .state_dir
                .clone()
                .unwrap_or_else(|| PathBuf::from(".bastion")),
        ),
    };
    st.ensure()?;
    let short: String = pv.commit.chars().take(7).collect();
    let tag = tag
        .map(str::to_string)
        .unwrap_or_else(|| format!("ferrum-bastion/nexus:{}-{short}", pv.version));
    let dir = st
        .runtime_dir()
        .join(format!("build-{}", crate::util::random_hex(4)?));
    let path = exec::runtime_file(&dir, "build-nexus-image.sh", script.contents, 0o700)?;
    let mut args = vec![
        "--commit".to_string(),
        pv.commit.clone(),
        "--tag".into(),
        tag.clone(),
    ];
    if let Some(r) = push {
        args.extend(["--push".to_string(), r.to_string()]);
    }
    if let Some(p) = platform {
        args.extend(["--platform".to_string(), p.to_string()]);
    }
    (s.log)(&format!(
        "building Nexus {} from commit {} as {tag} (this can take several minutes)",
        pv.version, pv.commit
    ));
    let spec = CommandSpec::new(
        "bash",
        std::iter::once(path.display().to_string()).chain(args),
    )
    .timeout(Duration::from_secs(s.g().timeout.max(3600)));
    let res = s.runner.run(&spec);
    let _ = std::fs::remove_dir_all(&dir);
    let out = res.map_err(|e| match e {
        crate::runner::RunError::NotFound(_) => BastionError::missing(
            "BST-6131",
            "bash is required to run scripts/build-nexus-image.sh",
        ),
        crate::runner::RunError::Io(m) => BastionError::failure("BST-6132", m),
    })?;
    if !out.success() {
        let exit = if out.status == Some(6) {
            Exit::MissingDependency
        } else {
            Exit::Failure
        };
        return Err(BastionError::new(
            exit,
            "BST-6133",
            format!(
                "build-nexus-image.sh failed (exit {:?}): {}",
                out.status,
                s.redactor.redact(out.stderr.lines().last().unwrap_or(""))
            ),
        ));
    }
    let rec_json = out
        .stdout
        .lines()
        .rev()
        .find_map(|l| {
            serde_json::from_str::<Value>(l.trim())
                .ok()
                .filter(Value::is_object)
        })
        .ok_or_else(|| {
            BastionError::failure(
                "BST-6134",
                "build-nexus-image.sh printed no JSON result line",
            )
        })?;
    let rec = BuildRecord {
        image: rec_json
            .get("image")
            .and_then(Value::as_str)
            .map(str::to_string),
        id: rec_json
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string),
        reference: rec_json
            .get("reference")
            .and_then(Value::as_str)
            .map(str::to_string),
        commit: Some(pv.commit.clone()),
    };
    let file = st.write_nexus_build(&pv.version, &rec)?;
    Ok(report(
        "BuildResult",
        json!({"product": "nexus", "version": pv.version, "commit": pv.commit, "image": rec.image, "id": rec.id, "reference": rec.reference, "record": file.display().to_string()}),
        format!(
            "Nexus {} built: {}\nrecorded in {}\n",
            pv.version,
            rec.reference
                .clone()
                .or(rec.image.clone())
                .unwrap_or_default(),
            file.display()
        ),
        Exit::Success,
    ))
}

// --- init --------------------------------------------------------------------------------

const STARTER_RESOURCES: &str = r#"# Ferrum Edge file-mode resources document (gateway configuration). It belongs to you or to
# GitForgeOps, never to Bastion (ADR-0005): Bastion only mounts this file.
# Format: ferrum-edge docs/configuration.md "File Mode Configuration Format".
# Validate before use:  ferrum-edge validate --mode file --spec gateway/resources.yaml
version: "1"
resource_counts:
  proxies: 0
  consumers: 0
  plugin_configs: 0
  upstreams: 0
proxies: []
# Example proxy (trimmed from the upstream documentation):
#  - id: "my-api"
#    name: "My Backend API"
#    listen_path: "/api/v1"
#    backend_scheme: http
#    backend_host: "backend-service"
#    backend_port: 3000
#    strip_listen_path: true
#    auth_mode: single
consumers: []
plugin_configs: []
upstreams: []
"#;

fn dns_label(s: &str) -> String {
    let mut out: String = s
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    let out: String = out.trim_matches('-').chars().take(40).collect();
    let out = out.trim_matches('-').to_string();
    if out.is_empty() || !out.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        "my-stack".into()
    } else {
        out
    }
}

fn starter_stack(
    name: &str,
    org: &str,
    suite: &str,
    profile: &str,
    target: InitTarget,
    file_mode: bool,
    secrets: &[&str],
) -> String {
    let mut s = format!(
        r#"# Ferrum Bastion stack. Reference: schemas/ferrum-stack.v1alpha1.schema.json and
# docs/architecture/render-contract.md. Values not set here come from the profile defaults
# (profiles/{profile}/profile.yaml); environment `overrides` win over both (ADR-0003).
#
#   ferrum-bastion validate              # schema + semantic checks
#   ferrum-bastion lock                  # pin exact artifacts in ferrum-stack.lock
#   ferrum-bastion render --env dev      # parameter files for the native bundles
#   ferrum-bastion deploy --env dev      # run them
apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: {name}
  organization: {org}
spec:
  suite: "{suite}"          # catalog/releases/{suite}.yaml pins every product version
  profile: {profile}
  products:
    edge:
      enabled: true
"#
    );
    if file_mode {
        s.push_str("      # Gateway resources stay yours (ADR-0005); Bastion only mounts this file.\n      configFile: gateway/resources.yaml\n");
    }
    if !secrets.is_empty() {
        s.push_str("  # Secrets are references, never values (ADR-0006). `generate` values are created once and\n  # kept in .bastion/secrets/ (mode 0600); use env/file/kubernetes/aws/azure/gcp/vault/sops refs\n  # for anything shared or protected.\n  secrets:\n");
        for n in secrets {
            s.push_str(&format!("    {n}: {{generate: {{}}}}\n"));
        }
    }
    s.push_str("  environments:\n    - name: dev\n      targets:\n");
    match target {
        InitTarget::Compose => s.push_str(
            "        - name: local\n          type: compose\n          # compose:\n          #   bindAddress: 127.0.0.1          # host address for published ports\n          #   ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000}\n",
        ),
        InitTarget::Kubernetes => s.push_str(
            "        - name: cluster\n          type: kubernetes\n          kubernetes:\n            context: kind-ferrum            # explicit kube context: Bastion never uses the current one\n            namespace: ferrum\n",
        ),
        InitTarget::Vm => s.push_str(
            "        - name: hosts\n          type: vm\n          vm:\n            hosts:\n              - name: edge-1\n                address: 192.0.2.10         # documentation address: replace with your host\n                user: ubuntu\n",
        ),
    }
    s
}

fn cmd_init(
    s: &Session,
    profile: &str,
    target: Option<InitTarget>,
    name: Option<&str>,
    org: &str,
) -> Result<Report> {
    let catalog = Catalog::load()?;
    let p = catalog.profiles.get(profile).ok_or_else(|| {
        BastionError::usage("BST-8002", format!("unknown profile '{profile}'")).with_hint(format!(
            "profiles: {}",
            catalog
                .profiles
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;
    if p.metadata.status == "planned" {
        return Err(BastionError::compat(
            "BST-2010",
            format!("profile {profile} is planned, not available yet"),
        ));
    }
    let target = match target {
        Some(t) => t,
        None => match p.spec.supported_targets.first().map(String::as_str) {
            Some("kubernetes") => InitTarget::Kubernetes,
            Some("vm") => InitTarget::Vm,
            _ => InitTarget::Compose,
        },
    };
    let tname = match target {
        InitTarget::Compose => "compose",
        InitTarget::Kubernetes => "kubernetes",
        InitTarget::Vm => "vm",
    };
    if !p.spec.supported_targets.iter().any(|t| t == tname) {
        return Err(BastionError::usage(
            "BST-2012",
            format!(
                "profile {profile} does not support {tname} targets (supported: {})",
                p.spec.supported_targets.join(", ")
            ),
        ));
    }
    let path = absolute(&s.g().stack);
    if path.exists() {
        return Err(BastionError::usage(
            "BST-8001",
            format!("{} already exists; init never overwrites", path.display()),
        ));
    }
    let dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let name = dns_label(
        name.map(str::to_string)
            .unwrap_or_else(|| {
                dir.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .as_str(),
    );
    let org = dns_label(org);
    let suite = catalog
        .suites
        .keys()
        .next_back()
        .cloned()
        .ok_or_else(|| BastionError::compat("BST-2001", "the catalog has no suite release"))?;
    // Two passes: find the secrets and file mode the effective configuration needs.
    let draft = starter_stack(&name, &org, &suite, profile, target, true, &[]);
    let draft_loaded = load::parse_document(&draft, &path)?;
    let eff = load::effective(&draft_loaded, &catalog, "dev")?;
    let file_mode = eff.products.edge.mode() == crate::model::EdgeMode::File;
    let missing: Vec<&str> = crate::secretplan::requirements(&eff)
        .into_iter()
        .filter(|r| r.required && !eff.secrets.contains_key(r.name))
        .map(|r| r.name)
        .collect();
    let text = starter_stack(&name, &org, &suite, profile, target, file_mode, &missing);
    load::parse_document(&text, &path)?;
    create_dir_mode(&dir, 0o755)?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| BastionError::io(path.display(), e))?;
    f.write_all(text.as_bytes())
        .map_err(|e| BastionError::io(path.display(), e))?;
    let mut written = vec![path.display().to_string()];
    let res = dir.join("gateway/resources.yaml");
    if file_mode && !res.exists() {
        write_atomic(&res, STARTER_RESOURCES.as_bytes(), Some(0o644))?;
        written.push(res.display().to_string());
    }
    let loaded = load::parse_document(&text, &path)?;
    let diags = validate::validate_stack(&loaded, &catalog, None);
    let mut human = format!(
        "wrote {}\nnext: ferrum-bastion validate && ferrum-bastion lock && ferrum-bastion render --env dev\n",
        written.join(", ")
    );
    human.push_str(&diag_lines(&diags));
    Ok(report(
        "InitResult",
        json!({"stack": name, "profile": profile, "target": tname, "suite": suite, "files": written, "diagnostics": diags}),
        human,
        Exit::Success,
    ))
}
