//! Command implementations. Each command returns a [`Report`]: one JSON document
//! (`apiVersion` + `kind`) for `-o json`, a human rendering and an exit status.

use crate::baseline::{self, Baseline, TargetBaseline};
use crate::catalog::Catalog;
use crate::cli::{
    BuildCommand, CatalogSection, Cli, Command, DeployFlags, InitTarget, OutputFormat,
};
use crate::deploy::{self, Prompt, RunEnd, RunOptions, Stopped};
use crate::error::{BastionError, Diagnostic, Exit, Result, exit_for};
use crate::exec::{self, Check, Executor};
use crate::load::{self, LoadedStack};
use crate::lock::{self, Lock, LockState};
use crate::model::{API_VERSION, Effective, Target, TargetType};
use crate::plan::{self, Step, StepKind, TargetCtx};
use crate::redact::Redactor;
use crate::render::{self, Context};
use crate::runner::{CommandOutput, CommandSpec, RunError, Runner};
use crate::secretplan;
use crate::secrets::Resolver;
use crate::state::{self, BuildRecord, DeployLock, RunRecord, StateDir, StepStatus};
use crate::util::{Utc, absolute, create_dir, create_dir_mode, pretty_json, write_atomic};
use crate::validate;
use crate::yaml;
use serde_json::{Value, json};
use std::collections::BTreeMap;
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
            portable_state_display: false,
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
        self.prepare_with_opts(update_lock, require_lock, false)
    }

    fn prepare_with_opts(
        &self,
        update_lock: bool,
        require_lock: bool,
        for_destroy: bool,
    ) -> Result<Prepared> {
        let (loaded, catalog) = self.load()?;
        let env = self.env_name()?;
        loaded.environment(&env)?;
        let mut effectives = load::Effectives::new(&loaded, &catalog);
        let diags = validate::validate_stack_with(&loaded, &catalog, Some(&env), &mut effectives);
        // Teardown tolerates rules that refuse deploying a stack but not removing what an
        // earlier release deployed from it: duplicate Nexus writers (BST-3076), Foundry/Nexus
        // hosts without Edge (BST-3079), gRPC TLS on a VM control plane (BST-3088, refused
        // since no release could deliver it), a managed database on a VM target (BST-3069,
        // whose infrastructure `provision` may have created before `validate` refused it), and
        // a missing data-plane admin key, or one its targets cannot use (BST-3040, BST-3031 and
        // BST-3041 for edgeDpAdminJwt), which teardown never needs and which stacks deployed
        // before data planes had their own key do not declare; also admin.allowedCidrs on a
        // Compose target (BST-3110, accepted and ignored by earlier releases) and a repeated
        // host name in `vm.hosts` (BST-1012, of which the inventory has the last address).
        let tolerated_for_destroy = |d: &Diagnostic| {
            matches!(
                d.code.as_ref(),
                "BST-3076" | "BST-3079" | "BST-3088" | "BST-3069" | "BST-3110"
            ) || (matches!(d.code.as_ref(), "BST-3040" | "BST-3031" | "BST-3041")
                && d.path
                    .as_deref()
                    .and_then(|p| p.strip_prefix("/spec/secrets/"))
                    == Some(crate::secretplan::EDGE_DP_ADMIN_JWT))
                || (d.code == "BST-1012"
                    && d.path.as_deref().is_some_and(|p| p.contains("/vm/hosts/")))
        };
        let blocking = diags
            .iter()
            .any(|d| d.is_error() && !(for_destroy && tolerated_for_destroy(d)));
        if blocking {
            return Err(BastionError::from_diagnostics(
                format!(
                    "{} is not valid for environment {env}",
                    loaded.path.display()
                ),
                diags,
            ));
        }
        let eff = effectives.take(&env)?;
        for t in &self.g().targets {
            if eff.env.target(t).is_none() {
                return Err(BastionError::usage(
                    "BST-1021",
                    format!("environment {env} has no target '{t}'"),
                ));
            }
        }
        let lock = if require_lock {
            lock::ensure(
                &loaded,
                &catalog,
                &self.state_for(&loaded),
                update_lock,
                eff.protected(),
            )?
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

    /// The effective environments `--env` selects (all without it) that hold a target `--target`
    /// selects. An unknown environment (BST-1010) or target (BST-1021) is an error.
    fn environments(
        &self,
        loaded: &LoadedStack,
        effectives: &mut load::Effectives,
    ) -> Result<Vec<Effective>> {
        let env = self.g().env.as_deref();
        if let Some(env) = env {
            loaded.environment(env)?;
        }
        let mut effs = Vec::new();
        for e in &loaded.stack.spec.environments {
            if env.is_none_or(|x| x == e.name) {
                effs.push(effectives.take(&e.name)?);
            }
        }
        for t in &self.g().targets {
            if !effs.iter().any(|e| e.env.target(t).is_some()) {
                return Err(BastionError::usage(
                    "BST-1021",
                    match env {
                        Some(env) => format!("environment {env} has no target '{t}'"),
                        None => format!("no environment has a target '{t}'"),
                    },
                ));
            }
        }
        if !self.g().targets.is_empty() {
            effs.retain(|e| !self.selected(e).is_empty());
        }
        Ok(effs)
    }

    /// Per-command timeout of this run's targets ([`plan::command_timeout`]): `--timeout` when
    /// given, else the environment's `rollout.healthTimeoutSeconds`, else the default.
    fn timeout(&self, eff: &Effective) -> Duration {
        let rollout = eff
            .env
            .rollout
            .as_ref()
            .and_then(|r| r.health_timeout_seconds);
        plan::command_timeout(self.g().timeout, rollout)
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
            Err(e) if required || e.code == "BST-6005" => Err(e),
            Err(_) => Ok(vec!["docker".into(), "compose".into()]),
        }
    }

    fn target_ctxs(&self, p: &Prepared, root: &Path, compose: &[String]) -> Result<Vec<TargetCtx>> {
        let ctx = p.ctx();
        self.target_ctxs_with_ctx(&ctx, p, root, compose)
    }

    fn target_ctxs_with_ctx(
        &self,
        ctx: &Context,
        p: &Prepared,
        root: &Path,
        compose: &[String],
    ) -> Result<Vec<TargetCtx>> {
        let timeout = self.timeout(&p.eff);
        let infra_timeout = plan::infra_timeout(self.g().timeout, timeout);
        self.selected(&p.eff)
            .into_iter()
            .map(|t| {
                let mut tc = plan::target_ctx(ctx, t, root, compose, timeout, infra_timeout)?;
                tc.had_prior_state = has_prior_app_state(&p.state, &p.eff, t, &tc.dir)?;
                Ok(tc)
            })
            .collect()
    }
}

/// True iff this state directory holds application deployment evidence matching `t`'s current
/// destination (excluding pure `infra_only` records from `provision` and preserving that exclusion
/// across failed application attempts via `app_never_deployed`, verifying matching application
/// identity, and accepting a pending/uncompleted application attempt ONLY when its `RunRecord`
/// succeeded on an explicit application mutation step).
fn has_prior_app_state(state: &StateDir, eff: &Effective, t: &Target, dir: &Path) -> Result<bool> {
    let current_app_id = application_identity(&render::identity(eff, t));
    let allow_empty_app_id = t.kind == TargetType::Vm && !render::vm::blueprint_installed(t);
    if !allow_empty_app_id && current_app_id.as_object().is_none_or(|m| m.is_empty()) {
        return Ok(false);
    }
    let prev = state::DeploymentRecord::load(state, eff.stack(), &eff.env.name, &t.name)?;
    match prev.as_ref() {
        Some(r) => {
            if r.infra_only {
                return Ok(false);
            }
            let rec_app_id = application_identity(&r.identity);
            if rec_app_id != current_app_id {
                return Ok(false);
            }
            if allow_empty_app_id && r.vm_hosts.is_empty() {
                return Ok(false);
            }
            if !never_deployed(r) && !r.app_never_deployed {
                return Ok(true);
            }
            // A genuine legacy first deployment that mutated the cluster/host before failing
            // later (e.g. during verify) has at least one succeeded application mutation step in
            // its pending RunRecord; a failed preflight (`check-ownership`) or infrastructure
            // provisioning step (`init`/`plan`/`apply`) never qualifies.
            let Some(run_id) = r.pending_run.as_deref() else {
                return Ok(false);
            };
            let Ok(run) = state::RunRecord::load(state, run_id) else {
                return Ok(false);
            };
            Ok(run.steps.iter().any(|s| {
                s.target == t.name
                    && s.status == state::StepStatus::Succeeded
                    && is_app_mutation_step(&s.id, &s.action)
            }))
        }
        None => {
            if !render::has_application_render(dir) {
                return Ok(false);
            }
            match render::recorded_identity(dir) {
                Some(id) => Ok(application_identity(&id) == current_app_id),
                None => Ok(true),
            }
        }
    }
}

/// Explicit allowlist of application mutation steps in a `RunRecord` (never read-only
/// `check-ownership`/`verify-secrets`/`resolve-secrets` and never OpenTofu infrastructure steps).
fn is_app_mutation_step(id: &str, action: &str) -> bool {
    let suffix = id.rsplit_once('/').map_or(id, |(_, s)| s);
    matches!(
        (suffix, action),
        ("namespace", "apply")
            | ("lease", "lock")
            | ("secrets", "create-secrets")
            | ("manifests", "apply")
            | ("config", "apply")
            | (
                "database" | "edge" | "edge-cp" | "edge-dp" | "foundry" | "nexus",
                "deploy"
            )
            | ("compose", "up")
            | ("deploy", "deploy")
    )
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

    fn poll_sleep(&self, dur: Duration) -> bool {
        self.inner.poll_sleep(dur)
    }

    fn interrupted(&self) -> bool {
        self.inner.interrupted()
    }

    fn simulated_clock(&self) -> bool {
        self.inner.simulated_clock()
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
    // Every resolved secret value is registered here; everything printed (progress, reports,
    // errors, hints, diagnostics, human and JSON alike) passes through it last.
    let redactor = Redactor::new();
    // The GitHub Actions OIDC request token may reach Azure OpenTofu commands (plan.rs,
    // azure_oidc_request_env): never print it, wherever a tool echoes it.
    if let Ok(t) = std::env::var("ACTIONS_ID_TOKEN_REQUEST_TOKEN") {
        redactor.add(&t);
    }
    // Progress lines go to `err`; deployment waves log from several threads.
    let err = std::sync::Mutex::new(err);
    let log = |m: &str| {
        if let Ok(mut e) = err.lock() {
            let _ = writeln!(e, "{}", redactor.redact(m));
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
        redactor: redactor.clone(),
        log: &log,
    };
    let json = cli.global.output == OutputFormat::Json;
    let json_text = |v: &Value| redactor.redact(&pretty_json(&redactor.redact_value(v)));
    match dispatch(&session) {
        Ok(r) => {
            if json {
                let _ = out.write_all(json_text(&r.doc).as_bytes());
            } else {
                let _ = out.write_all(redactor.redact(&r.human).as_bytes());
            }
            r.exit.code()
        }
        Err(e) => {
            if json {
                let _ = out.write_all(json_text(&error_doc(&e)).as_bytes());
            } else if let Ok(mut err) = err.lock() {
                let _ = err.write_all(redactor.redact(&error_human(&e)).as_bytes());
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
        Command::Provision {
            flags,
            yes,
            allow_destroy,
        } => cmd_deploy(s, flags, Mode::Provision, *yes, *allow_destroy),
        Command::Deploy { flags } => cmd_deploy(s, flags, Mode::Deploy, false, false),
        Command::Apply {
            flags,
            yes,
            allow_destroy,
        } => cmd_deploy(s, flags, Mode::Apply, *yes, *allow_destroy),
        Command::Status { summary } => cmd_status(s, *summary),
        Command::Verify { allow_load_test } => cmd_verify(s, *allow_load_test),
        Command::Diff => cmd_diff(s),
        Command::Drift { fail_on_drift } => cmd_drift(s, *fail_on_drift),
        Command::Destroy {
            confirm,
            allow_protected,
            delete_data,
            retire_vm_host,
            accept_vm_host_id,
        } => cmd_destroy(
            s,
            confirm.as_deref(),
            *allow_protected,
            *delete_data,
            retire_vm_host,
            accept_vm_host_id,
        ),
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
    let state = s.state_for(&loaded);
    if let LockState::Current(l) = &st {
        lock::check_nexus_image(&loaded, &catalog, l, &state)?;
    }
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
        _ => ("written", lock::update_lock(&loaded, &catalog, &state)?),
    };
    // Name a newer current suite the stack can move to (ADR-0012); never move it.
    let newer = catalog
        .current_suite()
        .filter(|c| {
            crate::catalog::suite_order(&c.metadata.id)
                > crate::catalog::suite_order(&loaded.stack.spec.suite)
        })
        .map(|c| {
            json!({"id": c.metadata.id, "upgradesFromThisSuite": c.spec.upgrade_from.contains(&loaded.stack.spec.suite)})
        });
    let mut human = format!("{} {status} ({})\n", path.display(), l.digest());
    if let Some(n) = &newer {
        human.push_str(&format!(
            "suite {} is available; see docs/guides/upgrading.md\n",
            n["id"].as_str().unwrap_or_default()
        ));
    }
    Ok(report(
        "LockResult",
        json!({"stack": loaded.name(), "path": path.display().to_string(), "status": status, "digest": l.digest(), "suite": loaded.stack.spec.suite, "newerSuite": newer}),
        human,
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
    // Keep the REAL `p.state` in `portable_ctx` for artifact lookups (such as
    // `<state>/builds/nexus-<v>.json`) while formatting state-derived paths with a literal
    // `./.bastion/...` display prefix (never absolutized against cwd, never quoting spaces in
    // `--state-dir`) so approved plan comparisons match across checkouts, cwds, and mount paths.
    let portable_ctx = Context {
        portable_state_display: true,
        ..ctx
    };
    let root = PathBuf::from(format!("./.bastion/deployed/{}/{}", ctx.stack(), ctx.env()));
    let tcs = s.target_ctxs_with_ctx(&portable_ctx, &p, &root, &compose)?;
    let mut steps = plan::build(&portable_ctx, &tcs, &s.g().targets, true);
    // Paths below the stack directory are normalized (and unquoted if only `base` needed quoting)
    // so a plan approved in one checkout compares equal to the same plan in another.
    let base = format!("{}/", p.loaded.dir.display());
    for st in &mut steps {
        st.command = plan::normalize_portable_base(&st.command, &base);
    }
    let waves = plan::schedule(&p.eff, &s.g().targets);
    let (render_digest, rendered) = plan::render_digest(&ctx, &s.selected(&p.eff), &base)?;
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
    // What `render` reports: findings about the stack, then those of rendering each target.
    let mut diags = p.warnings.clone();
    diags.extend(rendered);
    human.push_str(&diag_lines(&diags));
    let mut doc = plan::plan_document(&ctx, &steps, &waves);
    doc["renderDigest"] = json!(render_digest);
    doc["diagnostics"] = json!(diags);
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

    fn render_scope(self) -> render::RenderScope {
        match self {
            Mode::Provision => render::RenderScope::Infra,
            Mode::Deploy => render::RenderScope::App,
            Mode::Apply => render::RenderScope::Full,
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
    if p.eff.protected() && !flags.allow_experimental {
        let found = experimental_components(&p.catalog, &p.eff, &s.selected(&p.eff), mode);
        if !found.is_empty() {
            return Err(BastionError::policy(
                "BST-5106",
                format!(
                    "protected environment {env} uses experimental components (ADR-0009: static validation only, never applied by the project): {}",
                    found.join(", ")
                ),
            )
            .with_hint("pass --allow-experimental to deploy them anyway"));
        }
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
        // Evidence covers every target of the source environment (a `--target` subset is not
        // enough), each deployed and verified under this lock by the latest run that changed it.
        let digest = p.lock.digest();
        let source = load::effective(&p.loaded, &p.catalog, src)?;
        let targets: Vec<state::PromotionSource> = source
            .env
            .targets
            .iter()
            .map(|t| state::PromotionSource {
                name: t.name.clone(),
                installed_by_infra: crate::render::vm::blueprint_installed(t),
            })
            .collect();
        let gaps = state::promotion_gaps(&p.state, p.eff.stack(), src, &targets, &digest)?;
        if !gaps.is_empty() {
            let detail: Vec<String> = gaps
                .iter()
                .map(|g| match g {
                    state::PromotionGap::NeverDeployed(t) => {
                        format!("target {t} has no successful deployment recorded")
                    }
                    state::PromotionGap::OtherLock(t, d) => {
                        format!("target {t} was last deployed with lock {d}")
                    }
                    state::PromotionGap::Unverified(t, run) => format!(
                        "the last run that changed target {t} ({run}) records no succeeded deployment and verification of it"
                    ),
                    state::PromotionGap::Superseded(t, run, command) => format!(
                        "target {t} was changed by {command} run {run} after its last deployment, and not deployed and verified since"
                    ),
                    state::PromotionGap::Unfinished(t, run, command) => format!(
                        "{command} run {run} started on target {t} and never recorded its end, so what the target runs is unknown"
                    ),
                })
                .collect();
            return Err(BastionError::policy(
                "BST-5103",
                format!(
                    "{env} promotes from {src}, but {src} has not been deployed and verified with lock {digest} on every target: {}",
                    detail.join("; ")
                ),
            )
            .with_hint(format!(
                "deploy this lock to every target of {src} first (with the same state directory, {})",
                p.state.root.display()
            )));
        }
    }
    Ok(())
}

/// Experimental components a mutating command would act on (ADR-0009): the stack's profile,
/// the selected target types and, when infrastructure is applied, the providers (and so the
/// blueprints) of managed infrastructure.
fn experimental_components(
    catalog: &Catalog,
    eff: &Effective,
    targets: &[&Target],
    mode: Mode,
) -> Vec<String> {
    let mut out = Vec::new();
    if catalog
        .profiles
        .get(&eff.profile)
        .is_some_and(|p| p.metadata.status == "experimental")
    {
        out.push(format!("profile {}", eff.profile));
    }
    for t in targets {
        if mode != Mode::Provision
            && catalog
                .target_status(t.kind.as_str())
                .is_some_and(|x| x.status == "experimental")
        {
            let s = format!("target type {}", t.kind.as_str());
            if !out.contains(&s) {
                out.push(s);
            }
        }
        if mode != Mode::Deploy
            && let Some(i) = t.managed_infra()
            && catalog
                .infra_status(&i.provider)
                .is_some_and(|x| x.status == "experimental")
        {
            let s = format!(
                "infrastructure provider {} (blueprint {})",
                i.provider,
                i.blueprint.as_deref().unwrap_or("?")
            );
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

/// Render every selected target `mode` acts on into `<state>/deployed/<stack>/<env>/<target>`,
/// scoped to what `mode` deploys: `provision` updates only `infrastructure/` (preserving any
/// deployed application render such as a VM target's `inventory.yml`, and skipping targets
/// without managed infrastructure), `deploy` updates only the application render (preserving
/// any provisioned `infrastructure/`), and `apply` writes both.
fn render_deployed(s: &Session, p: &Prepared, mode: Mode) -> Result<(PathBuf, Vec<Diagnostic>)> {
    let ctx = p.ctx();
    let root = p.state.deployed_dir(ctx.stack(), ctx.env());
    let mut diags = Vec::new();
    for t in s.selected(&p.eff) {
        if !acts_on(mode, t) {
            continue;
        }
        let dir = root.join(&t.name);
        let d = render::write_target_scoped(&dir, &ctx, t, mode.render_scope())?;
        diags.extend(d);
    }
    Ok((root, diags))
}

/// Whether a `mode` run acts on `t`: `provision` only on targets with managed infrastructure.
fn acts_on(mode: Mode, t: &Target) -> bool {
    mode != Mode::Provision || t.managed_infra().is_some()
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

/// `limited`: the run was started with `--target`, which a resume must repeat.
fn run_human(run: &RunRecord, limited: bool) -> String {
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
        let targets: String = if limited {
            run.targets
                .iter()
                .map(|t| format!(" --target {t}"))
                .collect()
        } else {
            String::new()
        };
        h.push_str(&format!(
            "resume with: ferrum-bastion {} --env {}{targets} --resume {}\n",
            run.command, run.environment, run.run_id
        ));
    }
    h
}

fn cmd_deploy(
    s: &Session,
    flags: &DeployFlags,
    mode: Mode,
    yes: bool,
    allow_destroy: bool,
) -> Result<Report> {
    if mode == Mode::Provision
        && (!flags.retire_vm_host.is_empty() || !flags.accept_vm_host_id.is_empty())
    {
        return Err(BastionError::usage(
            "BST-5014",
            "--retire-vm-host and --accept-vm-host-id cannot be used with `provision`",
        )
        .with_hint(
            "pass --retire-vm-host or --accept-vm-host-id to `deploy`, `apply`, or `destroy`",
        ));
    }
    let p = s.prepare(flags.lock.update_lock, true)?;
    validate_retire_vm_hosts_inline(&s.selected(&p.eff), &flags.retire_vm_host, false)?;
    validate_accept_vm_host_ids(&s.selected(&p.eff), &flags.accept_vm_host_id)?;
    policy_gates(s, &p, flags, mode)?;
    check_deploy_identity(s, &p, mode)?;
    let ctx = p.ctx();
    let (stack, env) = (ctx.stack().to_string(), ctx.env().to_string());
    p.state.ensure()?;
    let run_id = match &flags.resume {
        Some(r) => r.clone(),
        None => state::new_run_id()?,
    };
    let mut dl = DeployLock::acquire(&p.state, &stack, &env, &state::holder(&run_id, mode.name()))?;
    if let Some(h) = &dl.recovered {
        (s.log)(&format!(
            "recovered the deployment lock left by run {} (pid {} on {})",
            h.run_id, h.pid, h.host
        ));
    }
    let selected_targets = s.selected(&p.eff);
    let selected: Vec<String> = selected_targets.iter().map(|t| t.name.clone()).collect();
    let base = format!("{}/", p.loaded.dir.display());
    let (render_digest, _) =
        plan::render_digest_for_scope(&ctx, &selected_targets, &base, mode.render_scope())?;
    let run = match &flags.resume {
        Some(id) => {
            // A deployment lock left by another run means that run was cut off after this one:
            // it may have changed what this run's succeeded steps did. Leaving `dl` unconsumed
            // restores the recovered holder on drop so retries still refuse.
            if let Some(h) = dl.recovered.as_ref().filter(|h| &h.run_id != id) {
                return Err(BastionError::usage(
                    "BST-5012",
                    format!(
                        "run {} ({}) was cut off after run {id} and left the deployment lock; the succeeded steps of {id} may no longer hold",
                        h.run_id, h.command
                    ),
                )
                .with_hint("start a new run"));
            }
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
            // A resumed run records its steps and targets under the saved command: another
            // command or target selection would credit steps the run never planned.
            if r.command != mode.name() {
                return Err(BastionError::usage(
                    "BST-5012",
                    format!(
                        "run {id} is a {} run; it cannot be resumed with {}",
                        r.command,
                        mode.name()
                    ),
                )
                .with_hint(format!(
                    "resume it with ferrum-bastion {} --resume {id}, or start a new run",
                    r.command
                )));
            }
            let mut had = r.targets.clone();
            had.sort();
            let mut want = selected.clone();
            want.sort();
            if had != want {
                return Err(BastionError::usage(
                    "BST-5012",
                    format!(
                        "run {id} selected the targets [{}]; this invocation selects [{}]",
                        had.join(", "),
                        want.join(", ")
                    ),
                )
                .with_hint("resume with the run's own --target selection, or start a new run"));
            }
            match r.render_digest.as_deref() {
                Some(prev) if prev == render_digest => {}
                Some(prev) => {
                    return Err(BastionError::compat(
                        "BST-5012",
                        format!(
                            "run {id} used render digest {prev}; the current deployment inputs produce {render_digest} (for example, the Edge resources document changed)"
                        ),
                    )
                    .with_hint("start a new run instead of resuming"));
                }
                None => {
                    return Err(BastionError::compat(
                        "BST-5012",
                        format!(
                            "run {id} did not record its render digest; resume cannot verify that external deployment inputs (such as the Edge resources document) have not changed"
                        ),
                    )
                    .with_hint("start a new run instead of resuming"));
                }
            }
            // A succeeded run has nothing left to do, and a run followed by another may have had
            // its succeeded steps undone or changed: resuming either would record old results
            // as a new success (and as promotion evidence) without running anything.
            if r.status == "succeeded" {
                return Err(BastionError::usage(
                    "BST-5012",
                    format!("run {id} already succeeded; there is nothing to resume"),
                )
                .with_hint("start a new run"));
            }
            if let Some((later, command)) = state::later_run(&p.state, &r)? {
                return Err(BastionError::usage(
                    "BST-5012",
                    format!(
                        "run {id} was followed by {command} run {later} in {stack}/{env}; its succeeded steps may no longer hold"
                    ),
                )
                .with_hint("start a new run"));
            }
            r
        }
        None => {
            let mut r = RunRecord::new(&run_id, mode.name(), &stack, &env, &p.lock.digest());
            r.targets = selected;
            r.render_digest = Some(render_digest);
            r
        }
    };
    // Re-check deployment identity under the lock: another invocation may have deployed the
    // environment between the pre-lock check (or interactive prompt) and acquiring the lock.
    check_deploy_identity(s, &p, mode)?;
    let root = p.state.deployed_dir(&stack, &env);
    let any_compose = mode != Mode::Provision
        && s.selected(&p.eff)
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
    let mut exec = Executor {
        ctx: &ctx,
        runner: s.runner,
        resolver: &resolver,
        redactor: s.redactor.clone(),
        run_id: run_id.clone(),
        force_unlock: flags.force_unlock,
        allow_load_test: flags.allow_load_test,
        accept_vm_host_ids: flags.accept_vm_host_id.iter().cloned().collect(),
        remapped_nexus_eso: std::sync::Mutex::new(run.remapped_nexus_eso_targets.clone()),
        required_vm_groups: BTreeMap::new(),
        allowed_vm_nexus_hosts: BTreeMap::new(),
        checked: None,
        log: s.log,
    };
    let clusters = check_deploy_cluster(s, &p, &exec, &tcs, mode)?;
    validate_retire_vm_hosts(&exec, &tcs, &flags.retire_vm_host, false)?;
    validate_accept_vm_host_ids(&selected_targets, &flags.accept_vm_host_id)?;
    let (required_vm_groups, allowed_vm_nexus_hosts) =
        validate_external_vm_product_groups(&exec, &tcs, &p.eff, mode, &flags.retire_vm_host)?;
    exec.required_vm_groups = required_vm_groups;
    exec.allowed_vm_nexus_hosts = allowed_vm_nexus_hosts;
    let all = plan::build(&ctx, &tcs, &s.g().targets, mode != Mode::Deploy);
    let infra_prep: Vec<Step> = all
        .iter()
        .filter(|st| matches!(st.kind, StepKind::InfraInit | StepKind::InfraPlan))
        .cloned()
        .collect();
    if mode == Mode::Provision && infra_prep.is_empty() {
        return Ok(report(
            "DeploymentRun",
            json!({"runId": Value::Null, "command": "provision", "stack": stack, "environment": env, "status": "nothing-to-do", "targets": [], "steps": []}),
            "no target of this environment has managed infrastructure\n".into(),
            Exit::Success,
        ));
    }
    // Before `render_deployed` replaces application files, capture any legacy render inventory
    // and identity (for targets without a DeploymentRecord or whose record lacks kubernetes while
    // a legacy app render exists) and persist it durably to the target's DeploymentRecord. That
    // way, even if `render_deployed` fails partway through a multi-target environment after
    // overwriting an earlier target's render directory, its legacy inventory and identity remain
    // safely on disk.
    let mut legacy_k8s: BTreeMap<String, state::KubernetesRecord> = BTreeMap::new();
    if mode != Mode::Provision {
        for tc in &tcs {
            if !acts_on(mode, &tc.target) {
                continue;
            }
            let has_app = render::has_application_render(&tc.dir);
            let has_infra = render::has_infra_render(&tc.dir);
            let prev = state::DeploymentRecord::load(&p.state, &stack, &env, &tc.target.name)?;
            let needs_legacy_nexus_storage = prev.as_ref().is_some_and(|r| {
                r.kubernetes.as_ref().is_some_and(|k| {
                    k.all_nexus_storages().is_empty()
                        && !k.nexus_storage_pending
                        && (k.helm_releases.iter().any(|rel| rel.name == "ferrum-nexus")
                            || k.secrets.iter().any(|s| s == "ferrum-nexus-credentials"))
                })
            });
            if !has_app && !has_infra && !needs_legacy_nexus_storage {
                continue;
            }
            let inv = if has_app
                && (prev.as_ref().is_none_or(|r| r.kubernetes.is_none())
                    || needs_legacy_nexus_storage)
                && let Some(l) = &tc.layout
            {
                render::kubernetes::deployed_inventory(&tc.dir, &l.namespace)?
            } else {
                None
            };
            if let Some(i) = inv.clone() {
                legacy_k8s.insert(tc.target.name.clone(), i);
            }
            match prev {
                None => {
                    if let Some(legacy_id) = render::recorded_identity(&tc.dir) {
                        let mut rec =
                            state::DeploymentRecord::new(&run, &tc.target.name, legacy_id);
                        rec.kubernetes = inv;
                        rec.infra_only = !has_app;
                        rec.pending_run = Some(run.run_id.clone());
                        rec.save(&p.state)?;
                    }
                }
                Some(mut rec) if rec.kubernetes.is_none() && inv.is_some() => {
                    rec.identity = effective_record_identity(&rec, &tc.dir);
                    rec.kubernetes = inv;
                    rec.infra_only = false;
                    rec.save(&p.state)?;
                }
                Some(mut rec) if needs_legacy_nexus_storage => {
                    if let Some(k) = rec.kubernetes.as_mut() {
                        let inferred = inv
                            .as_ref()
                            .map(state::KubernetesRecord::all_nexus_storages)
                            .unwrap_or_default();
                        if inferred.is_empty() {
                            k.add_nexus_storage("unknown-legacy");
                        } else {
                            for mode in inferred {
                                k.add_nexus_storage(&mode);
                            }
                        }
                        rec.save(&p.state)?;
                    }
                }
                _ => {}
            }
        }
    }
    // Before `render_deployed` writes candidate files into `deployed/`, preserve any legacy
    // pre-`baseline/` succeeded deployment render into `baseline/` ONLY when positive provenance
    // links the on-disk files and render manifest to the last successful run's `renderDigest`.
    for tc in &tcs {
        if !acts_on(mode, &tc.target) {
            continue;
        }
        let baseline_target = p.state.baseline_dir(&stack, &env).join(&tc.target.name);
        if !baseline_target.is_dir() && tc.dir.join(render::MANIFEST_FILE).is_file() {
            let prev = state::DeploymentRecord::load(&p.state, &stack, &env, &tc.target.name)?;
            if prev
                .as_ref()
                .is_some_and(|r| legacy_deployed_baseline_verified(&p, r, &tc.target.name))
            {
                snapshot_render_baseline(&tc.dir, &baseline_target)?;
            }
        }
    }
    let (_, rdiags) = render_deployed(s, &p, mode)?;
    for d in &rdiags {
        (s.log)(&d.to_string());
    }
    // Before the first step: what this run may create is recorded, whatever happens next.
    record_attempts(
        &exec,
        &p,
        &run,
        &tcs,
        mode,
        &clusters,
        &legacy_k8s,
        &flags.retire_vm_host,
    )?;
    // Only clear any `.bastion-destroy-synthesized` marker AFTER `record_attempts` has durably
    // persisted the replacement deployment attempt (including `unknown-legacy` for any prior
    // storage-less Nexus record).
    if mode.render_scope() != render::RenderScope::Infra {
        for tc in &tcs {
            if acts_on(mode, &tc.target) {
                render::clear_destroy_synthesized(&tc.dir);
            }
        }
    }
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
        finalize: true,
    };
    let mut run = run;
    if mode != Mode::Deploy && !infra_prep.is_empty() {
        // `finalize: false` keeps the saved run `running` (with no `finishedAt`) when every
        // planning step passes, so a crash before confirmation or apply never leaves a terminal
        // `succeeded` run on disk.
        let prep = deploy::execute(
            &exec,
            &p.state,
            &tcs,
            &infra_prep,
            run,
            &RunOptions {
                halt_on_failure: true,
                finalize: false,
                ..opts_clone(&opts)
            },
        );
        run = prep.run.clone();
        // Judge this phase by its own steps: a resumed run still records the step that failed
        // before (an apply, say), which this run is about to retry.
        let prepared = infra_prep.iter().all(|st| {
            run.steps
                .iter()
                .any(|r| r.id == st.id && r.status == StepStatus::Succeeded)
        });
        if !prepared || prep.stopped.is_some() {
            let exit = if prep.exit == Exit::Success {
                Exit::Failure
            } else {
                prep.exit
            };
            dl.consume_recovered();
            return finish(s, &p, RunEnd { exit, ..prep }, &tcs);
        }
        // The plans this run just saved (a resumed run plans again; a target whose apply already
        // succeeded has nothing left to gate).
        let applied: Vec<String> = run
            .steps
            .iter()
            .filter(|st| st.id.ends_with("/infra-apply") && st.status == StepStatus::Succeeded)
            .map(|st| st.target.clone())
            .collect();
        let summaries: Vec<String> = run
            .steps
            .iter()
            .filter(|st| st.id.ends_with("/infra-plan") && !applied.contains(&st.target))
            .map(|st| format!("{}: {}", st.target, st.message.clone().unwrap_or_default()))
            .collect();
        let destroys = summaries.iter().any(|l| exec::plan_destroys(l));
        // A summary that cannot be read may hide a destroy: protected environments treat it as one.
        let unreadable = summaries.iter().any(|l| !exec::plan_summary_known(l));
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
        if p.eff.protected() && (destroys || unreadable) {
            // Gate on the saved plan itself: the environment confirmation was given before it existed.
            let what = if destroys {
                "destroys or replaces resources"
            } else {
                "has no readable summary (it may destroy resources)"
            };
            if allow_destroy {
                (s.log)(&format!(
                    "--allow-destroy: applying a plan that {what} in protected environment {env}"
                ));
            } else if s.interactive {
                deploy::confirm_env(
                    &env,
                    None,
                    true,
                    s.prompt,
                    &format!("{text}\nThe plan {what} in protected environment {env}."),
                    "BST-5105",
                )?;
            } else {
                return Err(BastionError::policy(
                    "BST-5105",
                    format!(
                        "the infrastructure plan for protected environment {env} {what}: {}",
                        summaries.join("; ")
                    ),
                )
                .with_hint(
                    "review the saved plan, then rerun with --allow-destroy (or confirm it interactively)",
                ));
            }
        } else if p.eff.protected() {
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
    }
    let rest: Vec<Step> = all
        .into_iter()
        .filter(|st| !matches!(st.kind, StepKind::InfraInit | StepKind::InfraPlan))
        .filter(|st| mode != Mode::Provision || st.is_infra())
        .collect();
    // Journal the start under the deployment lock before anything changes: a run cut off before
    // its final entry then still counts as a change of its targets (promotion evidence, BST-5103)
    // and as a later run (resume, BST-5012).
    dl.consume_recovered();
    let mut started = run.clone();
    started.status = state::RUN_STARTED.into();
    started.finished_at = None;
    let names: Vec<String> = tcs.iter().map(|t| t.target.name.clone()).collect();
    state::append_history(
        &p.state,
        &stack,
        &env,
        &state::history_entry(&started, &names),
    )?;
    let end = deploy::execute(&exec, &p.state, &tcs, &rest, run, &opts);
    // Still under the deployment lock: what this run left running, for a later destroy, and
    // its final history entry.
    let recorded = record_deployments(
        &exec,
        &p,
        &end.run,
        &tcs,
        mode,
        &clusters,
        &legacy_k8s,
        &flags.retire_vm_host,
    );
    let (id, status) = (end.run.run_id.clone(), end.run.status.clone());
    let report = finish(s, &p, end, &tcs);
    drop(dl);
    if let Err(e) = recorded {
        (s.log)(&format!(
            "run {id} finished ({status}), but the record of what it deployed could not be written: {e}"
        ));
        // A run that already ends in an error keeps it.
        return report.and(Err(e));
    }
    report
}

/// Before `run`'s first step, record for each target it acts on what it may create
/// ([`state::DeploymentRecord`], marked [`state::DeploymentRecord::pending_run`]): the identity
/// it deploys under, a Kubernetes target's releases, Secrets and objects (added to what earlier
/// runs recorded there) and its cluster. A run that fails or is cut off at any step, its
/// preflight included, has then left a record of what it may have created: a later deployment
/// under other names is refused (BST-5207) and destroy finds it. What the record said of an
/// earlier successful deployment (its run, lock and time) and of data a destroy kept stays
/// until this run succeeds for the target ([`record_deployments`]); a record of attempts only
/// names this run. A target that `run`, now resumed, has already deployed is no attempt: its
/// steps are done, and the record keeps saying so, also when the resumed run is cut off again.
#[allow(clippy::too_many_arguments)]
fn record_attempts(
    ex: &Executor,
    p: &Prepared,
    run: &RunRecord,
    tcs: &[TargetCtx],
    mode: Mode,
    clusters: &BTreeMap<String, String>,
    legacy_k8s: &BTreeMap<String, state::KubernetesRecord>,
    retire_vm_host: &[String],
) -> Result<()> {
    let (stack, env) = (run.stack.as_str(), run.environment.as_str());
    for tc in tcs {
        let t = &tc.target;
        if !acts_on(mode, t) {
            continue;
        }
        let previous = state::DeploymentRecord::load(&p.state, stack, env, &t.name)?;
        let (identity, kubernetes, infra_only) = record_parts(
            ex,
            p,
            tc,
            mode,
            clusters.get(&t.name).cloned(),
            previous.as_ref(),
            legacy_k8s.get(&t.name),
            false,
        )?;
        let vm_hosts = merged_vm_hosts(t, previous.as_ref(), retire_vm_host);
        // Keep existing `vmHostIds` intact until `identify.yml` actually succeeds and observes
        // replacement identities; a failed `--accept-vm-host-id` attempt must never erase a
        // previous machine-identity binding.
        let vm_host_ids = merged_vm_host_ids(previous.as_ref(), retire_vm_host);
        let vm_verified_host_ids = (t.kind == TargetType::Vm)
            .then(|| merged_vm_verified_host_ids(previous.as_ref(), retire_vm_host));
        let nexus_key_fingerprint = previous
            .as_ref()
            .and_then(|r| r.nexus_key_fingerprint.clone());
        let mut nexus_storages = previous
            .as_ref()
            .map(|r| r.nexus_storages.clone())
            .unwrap_or_default();
        if nexus_key_fingerprint.is_some() && nexus_storages.is_empty() {
            nexus_storages.push("unknown-legacy".to_string());
        }
        let compose_postgres_created = previous
            .as_ref()
            .is_some_and(|r| r.compose_postgres_created);
        let compose_daemon_id = previous.as_ref().and_then(|r| r.compose_daemon_id.clone());
        let prior_app_completed = previous.as_ref().is_some_and(|prev| {
            !never_deployed(prev) && !prev.infra_only && !prev.app_never_deployed
        });
        let app_never_deployed = !prior_app_completed;
        let retired_all_vm_nexus = previous.as_ref().is_some_and(|r| {
            !r.vm_nexus_hosts.is_empty()
                && r.vm_nexus_hosts.iter().all(|h| retire_vm_host.contains(h))
        });
        let this_attempt_nexus = mode != Mode::Provision
            && p.eff.nexus_enabled()
            && target_may_deploy_nexus(&p.eff, t, &ex.allowed_vm_nexus_hosts);
        let prior_unresolved = !retired_all_vm_nexus
            && previous
                .as_ref()
                .is_some_and(|r| has_unresolved_nexus(&p.state, r));
        let prior_live_nexus = !retired_all_vm_nexus
            && previous
                .as_ref()
                .is_some_and(|r| r.nexus_attempted == Some(true));
        let nexus_attempted = if mode == Mode::Provision {
            if retired_all_vm_nexus {
                Some(false)
            } else {
                previous.as_ref().and_then(|r| r.nexus_attempted)
            }
        } else {
            Some(this_attempt_nexus || prior_live_nexus)
        };
        let deployed_by_this_run = previous
            .as_ref()
            .is_some_and(|r| r.run_id == run.run_id && r.pending_run.is_none());
        let nexus_unresolved = (this_attempt_nexus && !deployed_by_this_run) || prior_unresolved;
        let vm_nexus_hosts = merged_vm_nexus_hosts(
            &p.eff,
            t,
            previous.as_ref(),
            &ex.allowed_vm_nexus_hosts,
            retire_vm_host,
            mode,
        );
        let mut record = match previous {
            Some(prev) if !never_deployed(&prev) => state::DeploymentRecord {
                identity,
                kubernetes,
                vm_hosts,
                vm_host_ids,
                vm_verified_host_ids,
                nexus_key_fingerprint,
                nexus_storages,
                compose_postgres_created,
                infra_only,
                app_never_deployed,
                compose_daemon_id,
                nexus_attempted,
                nexus_unresolved,
                vm_nexus_hosts,
                ..prev
            },
            _ => {
                let mut r = state::DeploymentRecord::new(run, &t.name, identity);
                r.kubernetes = kubernetes;
                r.vm_hosts = vm_hosts;
                r.vm_host_ids = vm_host_ids;
                r.vm_verified_host_ids = vm_verified_host_ids;
                r.nexus_key_fingerprint = nexus_key_fingerprint;
                r.nexus_storages = nexus_storages;
                r.compose_postgres_created = compose_postgres_created;
                r.infra_only = infra_only;
                r.app_never_deployed = app_never_deployed;
                r.compose_daemon_id = compose_daemon_id;
                r.nexus_attempted = nexus_attempted;
                r.nexus_unresolved = nexus_unresolved;
                r.vm_nexus_hosts = vm_nexus_hosts;
                r
            }
        };
        record.pending_run = (!deployed_by_this_run).then(|| run.run_id.clone());
        record.save(&p.state)?;
    }
    Ok(())
}

/// Union of previously recorded VM hostnames (minus any explicitly retired via
/// `--retire-vm-host`) and any inline `vm.hosts` names declared by `t`.
fn merged_vm_hosts(
    t: &crate::model::Target,
    previous: Option<&state::DeploymentRecord>,
    retire_vm_host: &[String],
) -> Vec<String> {
    let mut set: std::collections::BTreeSet<String> = previous
        .map(|r| r.vm_hosts.iter().cloned().collect())
        .unwrap_or_default();
    for h in retire_vm_host {
        set.remove(h);
    }
    if let Some(vm) = &t.vm {
        for h in &vm.hosts {
            set.insert(h.name.clone());
        }
    }
    set.into_iter().collect()
}

/// Fast pre-confirmation validation for `--retire-vm-host`: reject blank names, require at least
/// one selected VM target (on `deploy`/`apply`, an Ansible-managed target; on `destroy`, any VM
/// target so recorded Ansible hosts can still be retired even if inline `vm.hosts` was removed),
/// and refuse retiring any host still declared in inline `vm.hosts`.
fn validate_retire_vm_hosts_inline(
    targets: &[&Target],
    retire_vm_host: &[String],
    is_destroy: bool,
) -> Result<()> {
    if retire_vm_host.is_empty() {
        return Ok(());
    }
    for h in retire_vm_host {
        if h.trim().is_empty() || h.chars().any(char::is_whitespace) {
            return Err(BastionError::usage(
                "BST-5014",
                format!("--retire-vm-host value '{h}' is not a valid inventory hostname"),
            ));
        }
    }
    let vm_targets: Vec<&Target> = targets
        .iter()
        .copied()
        .filter(|t| t.kind == TargetType::Vm && (is_destroy || !render::vm::blueprint_installed(t)))
        .collect();
    if vm_targets.is_empty() {
        return Err(BastionError::usage(
            "BST-5014",
            "--retire-vm-host requires a selected Ansible-managed VM target",
        ));
    }
    for t in vm_targets {
        if let Some(vm) = &t.vm {
            let active: Vec<&str> = retire_vm_host
                .iter()
                .filter(|r| vm.hosts.iter().any(|h| h.name == **r))
                .map(String::as_str)
                .collect();
            if !active.is_empty() {
                return Err(BastionError::policy(
                    "BST-5014",
                    format!(
                        "cannot retire VM host(s) {} while still declared in target {} (`vm.hosts`)",
                        active.join(", "),
                        t.name
                    ),
                )
                .with_hint("remove the decommissioned host(s) from vm.hosts before retiring them (or pass --accept-vm-host-id <host> if the VM was rebuilt under the same alias)"));
            }
        }
    }
    Ok(())
}

/// Validate `--accept-vm-host-id`: reject blank names and require a selected Ansible-managed VM target.
fn validate_accept_vm_host_ids(targets: &[&Target], accept_vm_host_id: &[String]) -> Result<()> {
    if accept_vm_host_id.is_empty() {
        return Ok(());
    }
    for h in accept_vm_host_id {
        if h.trim().is_empty() || h.chars().any(char::is_whitespace) {
            return Err(BastionError::usage(
                "BST-5014",
                format!("--accept-vm-host-id value '{h}' is not a valid inventory hostname"),
            ));
        }
    }
    if !targets
        .iter()
        .any(|t| t.kind == TargetType::Vm && !render::vm::blueprint_installed(t))
    {
        return Err(BastionError::usage(
            "BST-5014",
            "--accept-vm-host-id requires a selected Ansible-managed VM target",
        ));
    }
    Ok(())
}

/// Recorded VM machine identities minus any hosts explicitly retired via `--retire-vm-host`.
fn merged_vm_host_ids(
    previous: Option<&state::DeploymentRecord>,
    retire_vm_host: &[String],
) -> BTreeMap<String, String> {
    let mut ids = previous.map(|r| r.vm_host_ids.clone()).unwrap_or_default();
    for h in retire_vm_host {
        ids.remove(h);
    }
    ids
}

/// Verified VM host machine identities from SUCCEEDED `site.yml` converges (never populated by
/// `identify.yml` alone or failed attempts). Delegates to
/// [`state::DeploymentRecord::resolved_vm_verified_host_ids`], which distinguishes an explicitly
/// tracked empty set (`Some({})`) from a pre-field legacy record (`None`).
fn merged_vm_verified_host_ids(
    previous: Option<&state::DeploymentRecord>,
    retire_vm_host: &[String],
) -> BTreeMap<String, String> {
    let mut ids = previous
        .map(state::DeploymentRecord::resolved_vm_verified_host_ids)
        .unwrap_or_default();
    for h in retire_vm_host {
        ids.remove(h);
    }
    ids
}

/// Verify before `render_deployed` or any mutation that when Foundry or Nexus is enabled and the
/// environment relies on external Ansible inventory target(s) (`vm.inventoryFile`) to deploy it
/// (no Compose, Kubernetes control-plane, or inline VM target satisfies the group, and no
/// unselected external VM target remains outside `tcs`), at least one resolved external inventory
/// contains a host in `ferrum_foundry` / `ferrum_nexus` (`BST-3075`). Probes in a scratch
/// directory with the candidate embedded `ansible.cfg` so `.bastion/deployed` is never modified on
/// failure, and returns per-target required product groups so execution re-verifies them and
/// requires `BASTION_PRODUCT_COMPLETE` evidence from `site.yml`.
/// Whether `rec` carries an unresolved Nexus application attempt — either recorded explicitly via
/// `nexus_unresolved` or inferred from a legacy record whose positive `nexus_attempted` coexists
/// with an unfinished non-`provision` `pending_run`, a never-completed first deploy
/// (`app_never_deployed`), or a failed redeploy after keep-data teardown (`data_kept_by`) even if
/// a subsequent `provision` cleared `pending_run`.
fn has_unresolved_nexus(state: &state::StateDir, rec: &state::DeploymentRecord) -> bool {
    if rec.nexus_unresolved {
        return true;
    }
    if rec.nexus_attempted != Some(true) {
        return false;
    }
    let pending_app_run = rec.pending_run.as_deref().is_some_and(|run_id| {
        state::RunRecord::load(state, run_id)
            .map(|run| run.command != "provision")
            .unwrap_or(true)
    });
    pending_app_run || rec.app_never_deployed || rec.data_kept_by.is_some()
}

/// VM hostnames that would deploy `ferrum_nexus` for target `t` in this run.
fn vm_target_nexus_hosts(
    eff: &crate::model::Effective,
    t: &Target,
    allowed_vm_nexus_hosts: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    if !eff.nexus_enabled()
        || !t.runs_cp()
        || t.kind != TargetType::Vm
        || render::vm::blueprint_installed(t)
    {
        return Vec::new();
    }
    if let Some(approved) = allowed_vm_nexus_hosts.get(&t.name) {
        return approved.clone();
    }
    t.vm.as_ref()
        .map(|v| {
            if v.inventory_file.is_some() {
                return Vec::new();
            }
            let mut hs: Vec<String> = v
                .hosts
                .iter()
                .filter(|h| {
                    render::vm::host_groups(eff, t, &h.groups)
                        .iter()
                        .any(|g| g == "ferrum_nexus")
                })
                .map(|h| h.name.clone())
                .collect();
            hs.sort();
            hs.dedup();
            hs
        })
        .unwrap_or_default()
}

/// Union of previously recorded VM Nexus hostnames (minus any explicitly retired via
/// `--retire-vm-host`) and the Nexus hostnames of this run (when not `Mode::Provision`).
fn merged_vm_nexus_hosts(
    eff: &crate::model::Effective,
    t: &Target,
    previous: Option<&state::DeploymentRecord>,
    allowed_vm_nexus_hosts: &BTreeMap<String, Vec<String>>,
    retire_vm_host: &[String],
    mode: Mode,
) -> Vec<String> {
    let mut set: std::collections::BTreeSet<String> = previous
        .map(|r| r.vm_nexus_hosts.iter().cloned().collect())
        .unwrap_or_default();
    for h in retire_vm_host {
        set.remove(h);
    }
    if mode != Mode::Provision {
        for h in vm_target_nexus_hosts(eff, t, allowed_vm_nexus_hosts) {
            set.insert(h);
        }
    }
    set.into_iter().collect()
}

/// Whether `t` would deploy Nexus in this environment given preflight-resolved VM Nexus hosts.
fn target_may_deploy_nexus(
    eff: &crate::model::Effective,
    t: &Target,
    allowed_vm_nexus_hosts: &BTreeMap<String, Vec<String>>,
) -> bool {
    if !eff.nexus_enabled() || !t.runs_cp() {
        return false;
    }
    match t.kind {
        TargetType::Compose | TargetType::Kubernetes => true,
        TargetType::Vm => !vm_target_nexus_hosts(eff, t, allowed_vm_nexus_hosts).is_empty(),
    }
}

/// Before rendering or mutating any target, verify external Ansible inventories (`vm.inventoryFile`)
/// satisfy enabled product coverage (`BST-3075`) and Nexus single-writer rules (`BST-3076`).
/// Returns `(required_vm_groups, allowed_vm_nexus_hosts)` so execution-time `deploy_vm` and
/// `playbooks/site.yml` enforce exact product coverage and exact approved `ferrum_nexus` host
/// membership even against dynamic inventories.
#[allow(clippy::type_complexity)]
fn validate_external_vm_product_groups(
    ex: &Executor,
    tcs: &[TargetCtx],
    eff: &crate::model::Effective,
    mode: Mode,
    retire_vm_host: &[String],
) -> Result<(BTreeMap<String, Vec<String>>, BTreeMap<String, Vec<String>>)> {
    if mode == Mode::Provision {
        return Ok((BTreeMap::new(), BTreeMap::new()));
    }
    let selected_names: std::collections::BTreeSet<&str> =
        tcs.iter().map(|tc| tc.target.name.as_str()).collect();
    let is_external_vm = |t: &Target| -> bool {
        t.kind == TargetType::Vm
            && !render::vm::blueprint_installed(t)
            && t.vm
                .as_ref()
                .and_then(|v| v.inventory_file.as_ref())
                .is_some()
    };
    let is_external_cp_vm = |t: &Target| -> bool { is_external_vm(t) && t.runs_cp() };
    let is_definite_nexus_target = |t: &Target| -> bool {
        if !t.runs_cp() {
            return false;
        }
        match t.kind {
            TargetType::Compose | TargetType::Kubernetes => true,
            TargetType::Vm => {
                !render::vm::blueprint_installed(t)
                    && t.vm.as_ref().is_some_and(|v| {
                        v.inventory_file.is_none()
                            && v.hosts.iter().any(|h| {
                                render::vm::host_groups(eff, t, &h.groups)
                                    .iter()
                                    .any(|g| g == "ferrum_nexus")
                            })
                    })
            }
        }
    };
    let nexus_referenced_db = validate::nexus_referenced_shared_db(eff);
    let has_unselected_external_vm = eff
        .env
        .targets
        .iter()
        .any(|t| is_external_cp_vm(t) && !selected_names.contains(t.name.as_str()));
    let mut needed: Vec<(&str, &str)> = Vec::new();
    if !has_unselected_external_vm {
        for (product, vm_group, enabled) in [
            ("Foundry", "ferrum_foundry", eff.foundry_enabled()),
            ("Nexus", "ferrum_nexus", eff.nexus_enabled()),
        ] {
            if !enabled {
                continue;
            }
            let covered_without_external = eff.env.targets.iter().any(|t| {
                if !t.runs_cp() {
                    return false;
                }
                match t.kind {
                    TargetType::Compose | TargetType::Kubernetes => true,
                    TargetType::Vm => {
                        if render::vm::blueprint_installed(t) {
                            return false;
                        }
                        t.vm.as_ref().is_some_and(|v| {
                            v.inventory_file.is_none()
                                && v.hosts.iter().any(|h| {
                                    render::vm::host_groups(eff, t, &h.groups)
                                        .iter()
                                        .any(|g| g == vm_group)
                                })
                        })
                    }
                }
            });
            if !covered_without_external {
                needed.push((product, vm_group));
            }
        }
    }
    let need_probe_external = !needed.is_empty() || eff.nexus_enabled();
    let mut resolved_groups = std::collections::BTreeSet::new();
    let mut per_target_members: Vec<(
        String,
        BTreeMap<String, std::collections::BTreeSet<String>>,
    )> = Vec::new();
    let mut allowed_nexus_by_target: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if eff.nexus_enabled() {
        for tc in tcs {
            if tc.target.kind == TargetType::Vm
                && !render::vm::blueprint_installed(&tc.target)
                && !is_external_vm(&tc.target)
            {
                let mut hosts: Vec<String> = if tc.target.runs_cp() {
                    tc.target
                        .vm
                        .as_ref()
                        .map(|v| {
                            v.hosts
                                .iter()
                                .filter(|h| {
                                    render::vm::host_groups(eff, &tc.target, &h.groups)
                                        .iter()
                                        .any(|g| g == "ferrum_nexus")
                                })
                                .map(|h| h.name.clone())
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                hosts.sort();
                hosts.dedup();
                allowed_nexus_by_target.insert(tc.target.name.clone(), hosts);
            }
        }
    }
    if need_probe_external {
        for tc in tcs {
            if is_external_vm(&tc.target) {
                let (_, members) = ex.resolve_external_vm_group_members_scratch(tc, false)?;
                if eff.nexus_enabled() {
                    if let Some(nh) = members.get("ferrum_nexus") {
                        let list: Vec<&str> = nh.iter().map(String::as_str).collect();
                        if !tc.target.runs_cp() {
                            return Err(BastionError::failure(
                                "BST-3076",
                                format!(
                                    "Nexus cannot run on data-plane VM target '{}', but its external inventory places host(s) in `ferrum_nexus` ({})",
                                    tc.target.name,
                                    list.join(", ")
                                ),
                            )
                            .with_hint("remove `ferrum_nexus` hosts from data-plane VM inventories or change the target role"));
                        }
                        if nh.len() > 1 {
                            return Err(BastionError::failure(
                                "BST-3076",
                                format!(
                                    "Nexus allows only one active writer, but external VM target '{}' places {} hosts in `ferrum_nexus` ({})",
                                    tc.target.name,
                                    nh.len(),
                                    list.join(", ")
                                ),
                            )
                            .with_hint("assign at most one host to `ferrum_nexus` in the external Ansible inventory"));
                        }
                        allowed_nexus_by_target
                            .insert(tc.target.name.clone(), nh.iter().cloned().collect());
                    } else {
                        allowed_nexus_by_target.insert(tc.target.name.clone(), Vec::new());
                    }
                }
                if tc.target.runs_cp() {
                    resolved_groups.extend(members.keys().cloned());
                    per_target_members.push((tc.target.name.clone(), members));
                }
            }
        }
    }
    for (product, vm_group) in &needed {
        if !resolved_groups.contains(*vm_group) {
            return Err(BastionError::failure(
                "BST-3075",
                format!(
                    "{product} is enabled, but none of the resolved external VM inventories in environment '{}' define any host in group `{vm_group}`",
                    eff.env.name
                ),
            )
            .with_hint(format!(
                "assign at least one host to `{vm_group}` in the external Ansible inventory, add an eligible Compose/Kubernetes target, or disable {product}"
            )));
        }
    }
    // Single-writer guard for VM targets moving `ferrum_nexus` from one host to another within
    // the same target: `site.yml` only runs on current `ferrum_nexus` members and never stops an
    // earlier writer host whose group changed.
    for tc in tcs {
        let current_nexus = vm_target_nexus_hosts(eff, &tc.target, &allowed_nexus_by_target);
        if !current_nexus.is_empty()
            && let Some(rec) = state::DeploymentRecord::load(
                ex.ctx.state,
                ex.ctx.stack(),
                ex.ctx.env(),
                &tc.target.name,
            )?
        {
            let prior_nexus: Vec<String> = if !rec.vm_nexus_hosts.is_empty() {
                rec.vm_nexus_hosts
                    .iter()
                    .filter(|h| !retire_vm_host.contains(*h) && !current_nexus.contains(*h))
                    .cloned()
                    .collect()
            } else {
                let legacy_live_nexus = rec.data_kept_by.is_none()
                    && rec.nexus_attempted != Some(false)
                    && (rec.nexus_attempted == Some(true)
                        || rec.nexus_key_fingerprint.is_some()
                        || rec
                            .nexus_storages
                            .iter()
                            .any(|s| s == "referenced" || s == "unknown-legacy"));
                let unretired: Vec<String> = rec
                    .vm_hosts
                    .iter()
                    .filter(|h| !retire_vm_host.contains(*h))
                    .cloned()
                    .collect();
                if legacy_live_nexus
                    && !unretired.is_empty()
                    && !unretired.iter().any(|h| current_nexus.contains(h))
                {
                    unretired
                } else {
                    Vec::new()
                }
            };
            if !prior_nexus.is_empty() {
                return Err(BastionError::failure(
                    "BST-3076",
                    format!(
                        "Nexus allows only one active writer, but VM target '{}' previously deployed or attempted Nexus on host(s) {} and would now start Nexus on {}",
                        tc.target.name,
                        prior_nexus.join(", "),
                        current_nexus.join(", ")
                    ),
                )
                .with_hint(
                    "destroy the target or remove the previous Nexus host from inventory and pass --retire-vm-host <host> after stopping Nexus on it before moving `ferrum_nexus` to another host",
                ));
            }
        }
    }
    // Single-writer guard for shared external (`ownership: referenced`, non-SQLite) Nexus
    // databases: reject any deployment that would run >1 active Nexus instance across selected
    // targets, mixed target types (including probed external VM inventories), or live/pending
    // sibling targets (including failed first attempts or failed redeploys after keep-data
    // teardown or subsequent infrastructure-only provisions that may have left Nexus running).
    if let Some(db_name) = nexus_referenced_db {
        let mut selected_nexus: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for tc in tcs {
            if is_definite_nexus_target(&tc.target) {
                selected_nexus.insert(tc.target.name.clone());
            }
        }
        for (target_name, members) in &per_target_members {
            if members.contains_key("ferrum_nexus") {
                selected_nexus.insert(target_name.clone());
            }
        }
        if !selected_nexus.is_empty() {
            let mut active_nexus: std::collections::BTreeSet<String> = selected_nexus.clone();
            for t in &eff.env.targets {
                if is_definite_nexus_target(t) {
                    active_nexus.insert(t.name.clone());
                }
            }
            for rec_target in state::recorded_targets(ex.ctx.state, ex.ctx.stack(), ex.ctx.env())? {
                if selected_nexus.contains(rec_target.as_str()) {
                    continue;
                }
                let Some(rec) = state::DeploymentRecord::load(
                    ex.ctx.state,
                    ex.ctx.stack(),
                    ex.ctx.env(),
                    &rec_target,
                )?
                else {
                    continue;
                };
                let unresolved_nexus = has_unresolved_nexus(ex.ctx.state, &rec);
                // Provision-only targets have never run an application deploy; cleanly torn-down
                // targets (`data_kept_by` with no unfinished `pending_run`) and records without
                // any completed or unresolved application attempt cannot hold a running Nexus writer.
                if rec.infra_only && !unresolved_nexus {
                    continue;
                }
                if rec.pending_run.is_none()
                    && !unresolved_nexus
                    && (rec.data_kept_by.is_some() || rec.app_never_deployed)
                {
                    continue;
                }
                let confirmed_no_live_nexus = rec.nexus_attempted == Some(false)
                    && !unresolved_nexus
                    && rec.vm_nexus_hosts.is_empty()
                    && rec
                        .kubernetes
                        .as_ref()
                        .is_none_or(|k| !k.helm_releases.iter().any(|r| r.name == "ferrum-nexus"));
                let has_active_nexus = if confirmed_no_live_nexus {
                    // Confirmed clean teardown (or fresh Edge-only deploy) with no live Nexus
                    // writer, even if historical key/storage metadata is retained for recovery.
                    false
                } else if let Some(k) = rec.kubernetes.as_ref() {
                    let storages = k.all_nexus_storages();
                    let has_shared_or_unknown = storages.is_empty()
                        || k.nexus_storage_pending
                        || storages
                            .iter()
                            .any(|s| s == "referenced" || s == "unknown-legacy");
                    let k8s_completed_shared =
                        (k.helm_releases.iter().any(|r| r.name == "ferrum-nexus")
                            && has_shared_or_unknown)
                            || storages
                                .iter()
                                .any(|s| s == "referenced" || s == "unknown-legacy");
                    k8s_completed_shared || unresolved_nexus
                } else {
                    let non_k8s_shared_or_unknown = if rec.nexus_storages.is_empty() {
                        rec.nexus_key_fingerprint.is_some()
                    } else {
                        rec.nexus_storages
                            .iter()
                            .any(|s| s == "referenced" || s == "unknown-legacy")
                    };
                    non_k8s_shared_or_unknown || unresolved_nexus
                };
                let pending_render_nexus = if rec.pending_run.is_some()
                    && !has_active_nexus
                    && rec.nexus_attempted.is_none()
                {
                    let deployed = ex
                        .ctx
                        .state
                        .deployed_dir(ex.ctx.stack(), ex.ctx.env())
                        .join(&rec_target);
                    let compose_env = deployed.join("bastion.env");
                    let vm_vars = deployed.join("group_vars/all/bastion.yml");
                    let ext_vm_vars = deployed.join("playbooks/group_vars/all/bastion.yml");
                    std::fs::read_to_string(&compose_env)
                        .ok()
                        .is_some_and(|s| s.contains("FERRUM_NEXUS_IMAGE="))
                        || std::fs::read_to_string(&vm_vars)
                            .ok()
                            .is_some_and(|s| s.contains("ferrum_nexus_image:"))
                        || std::fs::read_to_string(&ext_vm_vars)
                            .ok()
                            .is_some_and(|s| s.contains("ferrum_nexus_image:"))
                } else {
                    false
                };
                if has_active_nexus || pending_render_nexus {
                    active_nexus.insert(rec_target);
                }
            }
            if active_nexus.len() > 1 {
                let list: Vec<&str> = active_nexus.iter().map(String::as_str).collect();
                return Err(BastionError::failure(
                    "BST-3076",
                    format!(
                        "Nexus allows only one active writer against referenced database '{db_name}', but environment '{}' would have multiple active Nexus targets ({})",
                        eff.env.name,
                        list.join(", ")
                    ),
                )
                .with_hint("destroy the existing Nexus target before deploying Nexus to another target, or keep Nexus on a single control-plane target"));
            }
        }
    }
    let mut required_by_target: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (target_name, members) in per_target_members {
        let mut req: Vec<String> = needed
            .iter()
            .filter_map(|(_, vm_group)| {
                members
                    .contains_key(*vm_group)
                    .then_some((*vm_group).to_string())
            })
            .collect();
        req.sort();
        req.dedup();
        if !req.is_empty() {
            required_by_target.insert(target_name, req);
        }
    }
    Ok((required_by_target, allowed_nexus_by_target))
}

/// Full validation for `--retire-vm-host` under lock: enforces inline checks and also refuses
/// retiring any host still present in an external Ansible inventory (`vm.inventoryFile`).
/// On `destroy`, an empty external inventory is permitted ONLY when a non-empty recorded host set
/// is fully accounted for by `retire_vm_host` (allowing retirement of the last external VM host).
fn validate_retire_vm_hosts(
    ex: &Executor,
    tcs: &[TargetCtx],
    retire_vm_host: &[String],
    is_destroy: bool,
) -> Result<()> {
    if retire_vm_host.is_empty() {
        return Ok(());
    }
    let targets: Vec<&Target> = tcs.iter().map(|tc| &tc.target).collect();
    validate_retire_vm_hosts_inline(&targets, retire_vm_host, is_destroy)?;
    for tc in tcs {
        let t = &tc.target;
        if t.kind != TargetType::Vm || render::vm::blueprint_installed(t) {
            continue;
        }
        if t.vm
            .as_ref()
            .and_then(|v| v.inventory_file.as_ref())
            .is_some()
        {
            let allow_empty = is_destroy
                && state::DeploymentRecord::load(
                    ex.ctx.state,
                    ex.ctx.stack(),
                    ex.ctx.env(),
                    &t.name,
                )?
                .is_some_and(|r| {
                    !r.vm_hosts.is_empty() && r.vm_hosts.iter().all(|h| retire_vm_host.contains(h))
                });
            let resolved = ex.resolve_external_vm_hosts(tc, allow_empty)?;
            let active: Vec<&str> = retire_vm_host
                .iter()
                .filter(|r| resolved.contains(*r))
                .map(String::as_str)
                .collect();
            if !active.is_empty() {
                return Err(BastionError::policy(
                    "BST-5014",
                    format!(
                        "cannot retire VM host(s) {} while still present in target {}'s external inventory",
                        active.join(", "),
                        t.name
                    ),
                )
                .with_hint("remove the decommissioned host(s) from the external inventory before retiring them (or pass --accept-vm-host-id <host> if the VM was rebuilt under the same alias)"));
            }
        }
    }
    Ok(())
}

/// Compute `(identity, kubernetes, infra_only)` for a target's [`state::DeploymentRecord`].
/// Preserves the other half from `bastion.render.json` when upgrading a legacy state directory
/// without a record (in both `provision` and `deploy` directions) or repairing a previously
/// miswritten `infraOnly` record that coexists with an application render on disk.
#[allow(clippy::too_many_arguments)]
fn record_parts(
    ex: &Executor,
    p: &Prepared,
    tc: &TargetCtx,
    mode: Mode,
    cluster: Option<String>,
    previous: Option<&state::DeploymentRecord>,
    legacy_k8s: Option<&state::KubernetesRecord>,
    include_nexus_storage: bool,
) -> Result<(Value, Option<state::KubernetesRecord>, bool)> {
    let t = &tc.target;
    let has_app = render::has_application_render(&tc.dir);
    let has_infra = render::has_infra_render(&tc.dir);
    let legacy_app = mode == Mode::Provision && previous.is_none() && has_app;
    let legacy_infra = mode == Mode::Deploy && previous.is_none() && has_infra;
    let miswritten_infra_only = previous.is_some_and(|r| r.infra_only && has_app);
    let prev_identity = match previous {
        Some(r) => Some(effective_record_identity(r, &tc.dir)),
        None if legacy_app || legacy_infra => render::recorded_identity(&tc.dir),
        None => None,
    };
    let identity = deployed_identity(mode, render::identity(&p.eff, t), prev_identity.as_ref());
    let mut kubernetes = next_kubernetes_record(
        ex,
        tc,
        mode,
        cluster,
        previous,
        &identity,
        include_nexus_storage,
    )?;
    if (legacy_app || miswritten_infra_only)
        && kubernetes.is_none()
        && let Some(l) = &tc.layout
    {
        kubernetes = render::kubernetes::deployed_inventory(&tc.dir, &l.namespace)?;
    }
    if let (Some(k), Some(legacy)) = (kubernetes.as_mut(), legacy_k8s) {
        k.keep(legacy);
    }
    let infra_only = mode == Mode::Provision
        && !has_app
        && previous
            .as_ref()
            .is_none_or(|r| r.infra_only && r.data_kept_by.is_none());
    Ok((identity, kubernetes, infra_only))
}

/// Effective identity of a deployment record, filling any missing half from a preserved render
/// on disk (so a miswritten `infraOnly` record beside a live application render still guards
/// the deployed application destination, and a record missing `infrastructure` beside rendered
/// infrastructure still guards it).
fn effective_record_identity(rec: &state::DeploymentRecord, dir: &Path) -> Value {
    let mut id = rec.identity.clone();
    let Some(rendered) = render::recorded_identity(dir) else {
        return id;
    };
    if let Some(m) = id.as_object_mut() {
        let app_empty = application_identity(&rec.identity)
            .as_object()
            .is_none_or(|a| a.is_empty());
        if app_empty
            && render::has_application_render(dir)
            && let Some(app_obj) = application_identity(&rendered).as_object()
        {
            for (k, v) in app_obj {
                m.insert(k.clone(), v.clone());
            }
        }
        if !m.contains_key("infrastructure")
            && render::has_infra_render(dir)
            && let Some(i) = rendered.get("infrastructure")
        {
            m.insert("infrastructure".into(), i.clone());
        }
    }
    id
}

/// The Kubernetes part of a target's record for a `mode` run: `provision` keeps the previous
/// one; `deploy` and `apply` record what the layout installs and the cluster (`cluster`, read
/// before the run), and keep what earlier runs recorded in the same place (a deployment never
/// removes what the stack dropped).
fn next_kubernetes_record(
    ex: &Executor,
    tc: &TargetCtx,
    mode: Mode,
    cluster: Option<String>,
    previous: Option<&state::DeploymentRecord>,
    identity: &Value,
    include_nexus_storage: bool,
) -> Result<Option<state::KubernetesRecord>> {
    if mode == Mode::Provision {
        return Ok(previous.and_then(|r| r.kubernetes.clone()));
    }
    let mut k = kubernetes_record(ex, tc, cluster, include_nexus_storage)?;
    if let (Some(k), Some(prev)) = (k.as_mut(), previous)
        && let Some(earlier) = &prev.kubernetes
        && application_identity(&prev.identity) == application_identity(identity)
    {
        k.keep(earlier);
    }
    Ok(k)
}

/// Record what each target of `run` whose steps all succeeded now runs
/// ([`state::DeploymentRecord`]), replacing what [`record_attempts`] wrote before the first
/// step: a target with a failed, pending or interrupted step keeps that record. A verification
/// in which no check passed (`skipped`) does not undo what the target's other steps deployed.
/// The run cannot be resumed once it succeeded, so a target that cannot be recorded does not keep
/// the others from it: the errors are returned together at the end.
#[allow(clippy::too_many_arguments)]
fn record_deployments(
    ex: &Executor,
    p: &Prepared,
    run: &RunRecord,
    tcs: &[TargetCtx],
    mode: Mode,
    clusters: &BTreeMap<String, String>,
    legacy_k8s: &BTreeMap<String, state::KubernetesRecord>,
    retire_vm_host: &[String],
) -> Result<()> {
    let mut errors = Vec::new();
    for tc in tcs {
        let t = &tc.target;
        let steps: Vec<&state::StepRecord> =
            run.steps.iter().filter(|st| st.target == t.name).collect();
        if steps.is_empty()
            || !steps
                .iter()
                .all(|st| matches!(st.status, StepStatus::Succeeded | StepStatus::Skipped))
        {
            continue;
        }
        if let Err(e) =
            record_deployment(ex, p, run, tc, mode, clusters, legacy_k8s, retire_vm_host)
        {
            errors.push((&t.name, e));
        }
    }
    if errors.len() < 2 {
        return errors.pop().map_or(Ok(()), |(_, e)| Err(e));
    }
    let all: Vec<String> = errors
        .iter()
        .map(|(name, e)| format!("{name}: {e}"))
        .collect();
    let (_, first) = errors.swap_remove(0);
    Err(BastionError {
        message: all.join("; "),
        ..first
    })
}

/// [`record_deployments`] of one target.
#[allow(clippy::too_many_arguments)]
fn record_deployment(
    ex: &Executor,
    p: &Prepared,
    run: &RunRecord,
    tc: &TargetCtx,
    mode: Mode,
    clusters: &BTreeMap<String, String>,
    legacy_k8s: &BTreeMap<String, state::KubernetesRecord>,
    retire_vm_host: &[String],
) -> Result<()> {
    let (stack, env) = (run.stack.as_str(), run.environment.as_str());
    let t = &tc.target;
    let previous = state::DeploymentRecord::load(&p.state, stack, env, &t.name)?;
    let (identity, kubernetes, infra_only) = record_parts(
        ex,
        p,
        tc,
        mode,
        clusters.get(&t.name).cloned(),
        previous.as_ref(),
        legacy_k8s.get(&t.name),
        true,
    )?;
    let vm_hosts = merged_vm_hosts(t, previous.as_ref(), retire_vm_host);
    // `identify.yml` / `site.yml` already persisted the new host_id for any host accepted via
    // `--accept-vm-host-id` into `previous.vm_host_ids`, so preserve them here.
    let vm_host_ids = merged_vm_host_ids(previous.as_ref(), retire_vm_host);
    let vm_verified_host_ids = (t.kind == TargetType::Vm)
        .then(|| merged_vm_verified_host_ids(previous.as_ref(), retire_vm_host));
    let nexus_key_fingerprint = previous
        .as_ref()
        .and_then(|r| r.nexus_key_fingerprint.clone());
    let mut nexus_storages = previous
        .as_ref()
        .map(|r| r.nexus_storages.clone())
        .unwrap_or_default();
    if nexus_key_fingerprint.is_some() && nexus_storages.is_empty() {
        nexus_storages.push("unknown-legacy".to_string());
    }
    let compose_postgres_created = previous
        .as_ref()
        .is_some_and(|r| r.compose_postgres_created);
    let compose_daemon_id = previous.as_ref().and_then(|r| r.compose_daemon_id.clone());
    let mut record = state::DeploymentRecord::new(run, &t.name, identity);
    record.kubernetes = kubernetes;
    record.vm_hosts = vm_hosts;
    record.vm_host_ids = vm_host_ids;
    record.vm_verified_host_ids = vm_verified_host_ids;
    record.nexus_key_fingerprint = nexus_key_fingerprint;
    record.nexus_storages = nexus_storages;
    record.compose_postgres_created = compose_postgres_created;
    record.compose_daemon_id = compose_daemon_id;
    // `record_attempts` already resolved any legacy unresolved attempt (and cleared prior
    // writer state if `--retire-vm-host` retired every recorded VM Nexus host) before setting
    // this run's `pending_run`, so read the persisted flags directly here.
    let retired_all_vm_nexus = previous.as_ref().is_some_and(|r| {
        !r.vm_nexus_hosts.is_empty() && r.vm_nexus_hosts.iter().all(|h| retire_vm_host.contains(h))
    });
    let prior_unresolved =
        !retired_all_vm_nexus && previous.as_ref().is_some_and(|r| r.nexus_unresolved);
    let deployed_nexus =
        mode != Mode::Provision && target_may_deploy_nexus(&p.eff, t, &ex.allowed_vm_nexus_hosts);
    let prior_live_nexus = !retired_all_vm_nexus
        && previous
            .as_ref()
            .is_some_and(|r| r.nexus_attempted == Some(true));
    record.nexus_attempted = if mode == Mode::Provision {
        if retired_all_vm_nexus {
            Some(false)
        } else {
            previous.as_ref().and_then(|r| r.nexus_attempted)
        }
    } else {
        Some(deployed_nexus || prior_live_nexus)
    };
    record.nexus_unresolved = if deployed_nexus {
        false
    } else {
        prior_unresolved
    };
    record.vm_nexus_hosts = merged_vm_nexus_hosts(
        &p.eff,
        t,
        previous.as_ref(),
        &ex.allowed_vm_nexus_hosts,
        retire_vm_host,
        mode,
    );
    record.vm_hosts_retired = if mode == Mode::Provision {
        previous.as_ref().is_some_and(|r| r.vm_hosts_retired)
    } else {
        false
    };
    let prior_app_completed = previous
        .as_ref()
        .is_some_and(|prev| !never_deployed(prev) && !prev.infra_only && !prev.app_never_deployed);
    record.infra_only = infra_only;
    record.app_never_deployed = mode == Mode::Provision && !prior_app_completed;
    // A provision deploys no application: data a destroy kept is still only kept data.
    if mode == Mode::Provision {
        record.data_kept_by = previous.as_ref().and_then(|r| r.data_kept_by.clone());
    }
    // Before the record that names it. Without a baseline the record is still what destroy needs.
    let written = baseline::write(&p.ctx(), t, mode.render_scope(), &record, previous.as_ref());
    record.baseline_digest = written.as_ref().ok().cloned();
    record.save(&p.state)?;
    written.map(|_| ())
}

/// Positively verify that a legacy pre-`baseline/` `deployed/` directory on disk matches the last
/// succeeded run recorded on `rec`: requires `pending_run.is_none()`, `!never_deployed(rec)`, a
/// matching succeeded [`state::RunRecord`] with `renderDigest`, intact per-file SHA-256 hashes in
/// `bastion.render.json`, and a recomputed portable render digest across `run.targets` matching
/// `run.render_digest`. Fails closed (`false`) if an interrupted pre-`record_attempts` render
/// overwrote any target's files or if linkage cannot be verified.
fn legacy_deployed_baseline_verified(
    p: &Prepared,
    rec: &state::DeploymentRecord,
    target_name: &str,
) -> bool {
    use sha2::{Digest, Sha256};

    if rec.pending_run.is_some() || never_deployed(rec) {
        return false;
    }
    let Ok(run) = state::RunRecord::load(&p.state, &rec.run_id) else {
        return false;
    };
    if run.status != "succeeded"
        || run.lock_digest != rec.lock_digest
        || !run.targets.iter().any(|t| t == target_name)
    {
        return false;
    }
    let Some(expected_rd) = run.render_digest.as_deref() else {
        return false;
    };
    let scope = match run.command.as_str() {
        "provision" => render::RenderScope::Infra,
        "deploy" => render::RenderScope::App,
        "apply" => render::RenderScope::Full,
        _ => return false,
    };
    let ctx = p.ctx();
    let deployed_root = p.state.deployed_dir(ctx.stack(), ctx.env());
    let target_dir = deployed_root.join(target_name);
    let Ok(tm_text) = std::fs::read_to_string(target_dir.join(render::MANIFEST_FILE)) else {
        return false;
    };
    let Ok(tm_val) = serde_json::from_str::<Value>(&tm_text) else {
        return false;
    };
    let Some(gen_ver) = tm_val
        .get("generator")
        .and_then(|g| g.get("version"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    let base = format!("{}/", p.loaded.dir.display());
    let state_root = p.state.root.display().to_string();
    let default_state_root = p.loaded.dir.join(".bastion").display().to_string();
    let mut h = Sha256::new();
    for part in [gen_ver, rec.lock_digest.as_str()] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    for rt in &run.targets {
        let rt_dir = deployed_root.join(rt);
        if render::is_destroy_synthesized(&rt_dir) {
            return false;
        }
        let Ok(m_text) = std::fs::read_to_string(rt_dir.join(render::MANIFEST_FILE)) else {
            return false;
        };
        let Ok(m_val) = serde_json::from_str::<Value>(&m_text) else {
            return false;
        };
        if m_val.get("stack").and_then(Value::as_str) != Some(ctx.stack())
            || m_val.get("environment").and_then(Value::as_str) != Some(ctx.env())
            || m_val.get("target").and_then(Value::as_str) != Some(rt.as_str())
            || m_val.get("lockDigest").and_then(Value::as_str) != Some(rec.lock_digest.as_str())
        {
            return false;
        }
        let Some(files_map) = m_val.get("files").and_then(Value::as_object) else {
            return false;
        };
        let has_infra = files_map.keys().any(|k| k.starts_with("infrastructure/"));
        let has_app = files_map.keys().any(|k| {
            k != render::MANIFEST_FILE && k != "README.md" && !k.starts_with("infrastructure/")
        });
        // A scoped run (`deploy` or `provision`) only authenticates its own scope: if the target's
        // legacy `deployed/` directory also holds files from the other scope (for example unverified
        // `infrastructure/` candidates left by a failed `provision`), refuse to certify the mixed
        // directory as a whole baseline.
        if rt == target_name
            && ((scope == render::RenderScope::App && has_infra)
                || (scope == render::RenderScope::Infra && has_app))
        {
            return false;
        }
        let mut entries: Vec<(&str, &str)> = Vec::new();
        for (path, val) in files_map {
            if path == render::MANIFEST_FILE {
                continue;
            }
            let include = match scope {
                render::RenderScope::Full => true,
                render::RenderScope::App => !path.starts_with("infrastructure/"),
                render::RenderScope::Infra => {
                    has_infra && (path.starts_with("infrastructure/") || path == "README.md")
                }
            };
            if !include {
                continue;
            }
            let Some(sha) = val.as_str() else {
                return false;
            };
            entries.push((path.as_str(), sha));
        }
        entries.sort_by(|a, b| a.0.cmp(b.0));
        let rel_paths: Vec<String> = p
            .eff
            .env
            .targets
            .iter()
            .find(|t| &t.name == rt)
            .map(|t| {
                let mut rels = Vec::new();
                if let Some(inv) = t.vm.as_ref().and_then(|v| v.inventory_file.as_ref()) {
                    rels.push(inv.clone());
                }
                if let Some(kc) = t.kubernetes.as_ref().and_then(|k| k.kubeconfig.as_ref()) {
                    rels.push(kc.clone());
                }
                if let Some(cf) = p.eff.products.edge.config_file.as_ref() {
                    rels.push(cf.clone());
                }
                rels
            })
            .unwrap_or_default();
        for (path, expected_sha) in entries {
            let Ok(raw) = std::fs::read(rt_dir.join(path)) else {
                return false;
            };
            if format!("sha256:{}", crate::util::sha256_hex(&raw)) != expected_sha {
                return false;
            }
            let contents = match std::str::from_utf8(&raw) {
                Ok(text) => {
                    let mut norm = text.to_string();
                    if state_root != default_state_root {
                        norm = norm.replace(&state_root, "./.bastion");
                    }
                    for rel in &rel_paths {
                        if !std::path::Path::new(rel).is_absolute() {
                            let resolved = p.loaded.resolve(rel).display().to_string();
                            norm = norm.replace(&resolved, rel);
                        }
                    }
                    plan::normalize_portable_base(&norm, &base).into_bytes()
                }
                Err(_) => raw,
            };
            for part in [rt.as_bytes(), path.as_bytes(), &contents] {
                h.update((part.len() as u64).to_be_bytes());
                h.update(part);
            }
        }
    }
    if scope != render::RenderScope::Infra
        && let Some(path) = ctx.edge_config_path()
    {
        let Ok(bytes) = std::fs::read(&path) else {
            return false;
        };
        h.update(b"edge-config");
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(&bytes);
    }
    format!("sha256:{}", hex::encode(h.finalize())) == expected_rd
}

/// Copy the tracked rendered files (and `bastion.render.json`) of a prior succeeded deployment
/// from `src` (`deployed/<target>`) into `dst` (`baseline/<target>`) before candidate files
/// overwrite `deployed/<target>`. Never copies `.terraform/`, state files, or secrets.
fn snapshot_render_baseline(src: &Path, dst: &Path) -> Result<()> {
    let files = render::previous_files(src).unwrap_or_default();
    std::fs::create_dir_all(dst).map_err(|e| BastionError::io(dst.display(), e))?;
    for rel in files
        .into_iter()
        .chain(std::iter::once(render::MANIFEST_FILE.to_string()))
    {
        let from = src.join(&rel);
        if !from.is_file() {
            continue;
        }
        let to = dst.join(&rel);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| BastionError::io(parent.display(), e))?;
        }
        std::fs::copy(&from, &to).map_err(|e| BastionError::io(to.display(), e))?;
    }
    Ok(())
}

/// What a deployment of a Kubernetes target installed: its layout's releases, the Secrets
/// Bastion creates, the Edge resources ConfigMap, a namespace it creates, and the objects of
/// the rendered `manifests/` it applied; and the cluster it went to ([`read_cluster_uid`]).
fn kubernetes_record(
    ex: &Executor,
    tc: &TargetCtx,
    cluster_uid: Option<String>,
    include_nexus_storage: bool,
) -> Result<Option<state::KubernetesRecord>> {
    let Some(l) = &tc.layout else {
        return Ok(None);
    };
    let objects = ex
        .deployed_manifests(tc)
        .and_then(|files| ex.rendered_objects(tc, &files))?;
    let has_nexus = l.releases.iter().any(|r| r.product == "nexus");
    let nexus_storage = if include_nexus_storage {
        exec::nexus_storage_mode(ex.ctx.eff, l).map(str::to_string)
    } else {
        None
    };
    Ok(Some(state::KubernetesRecord {
        helm_releases: l
            .releases
            .iter()
            .map(|r| state::RecordedRelease {
                name: r.name.clone(),
                product: r.product.to_string(),
            })
            .collect(),
        secrets: exec::managed_secret_names(l),
        secret_keys: BTreeMap::new(),
        secret_fingerprints: BTreeMap::new(),
        external_nexus_key_fingerprint: None,
        external_nexus_eso_ref: None,
        config_map: l.config_file.is_some(),
        namespace_created: l.create_namespace,
        manifest_objects: objects
            .into_iter()
            .map(|o| state::RecordedObject {
                kind: o.kind,
                resource: o.resource,
                name: o.name,
                produces: o.produces,
            })
            .collect(),
        cluster_uid,
        nexus_storages: nexus_storage.iter().cloned().collect(),
        nexus_storage,
        nexus_storage_pending: !include_nexus_storage && has_nexus,
        postgres_pvc_uid: None,
    }))
}

/// `kubectl get namespace kube-system`, for its uid: the identity of the cluster a kube
/// context and kubeconfig select. The namespace is created with the cluster and cannot be
/// deleted, so its uid stays while the context name, which another kubeconfig may give to
/// another cluster, proves nothing.
const CLUSTER_UID: &[&str] = &[
    "get",
    "namespace",
    "kube-system",
    "-o",
    "jsonpath={.metadata.uid}",
];

/// The uid of the cluster `tc`'s kube context selects ([`CLUSTER_UID`]), or why it could not
/// be read. `required`: retried like other reads; otherwise one attempt (a context whose RBAC
/// does not allow reading namespaces then costs no retries).
fn read_cluster_uid(
    ex: &Executor,
    tc: &TargetCtx,
    required: bool,
) -> std::result::Result<String, String> {
    if required {
        return live_cluster_uid(ex, tc).map_err(|e| e.message);
    }
    let spec = tc.kubectl(CLUSTER_UID);
    let out = {
        let o = ex.probe_pub(&spec).map_err(|e| e.message)?;
        if o.timed_out || !o.success() {
            let why = o.stderr.trim();
            return Err(if why.is_empty() {
                "kubectl get namespace kube-system failed".to_string()
            } else {
                ex.redactor.redact(why)
            });
        }
        o
    };
    printed_cluster_uid(&out.stdout).map_err(|e| e.message)
}

/// [`read_cluster_uid`] with the retries of other reads, and the error of the command itself.
fn live_cluster_uid(ex: &Executor, tc: &TargetCtx) -> Result<String> {
    printed_cluster_uid(&ex.run_read(&tc.kubectl(CLUSTER_UID))?.stdout)
}

fn printed_cluster_uid(stdout: &str) -> Result<String> {
    let uid = stdout.trim();
    if uid.is_empty() || uid.chars().any(char::is_whitespace) {
        return Err(BastionError::failure(
            "BST-6013",
            "kubectl get namespace kube-system printed no uid",
        ));
    }
    Ok(uid.to_string())
}

/// The hint of a refusal for another cluster than the recorded one.
fn cluster_hint(p: &Prepared, tc: &TargetCtx, then: &str) -> String {
    format!(
        "select the cluster the target was deployed to (the kubeconfig: kubernetes.kubeconfig or KUBECONFIG), then {then}; if that cluster no longer exists, remove {}",
        p.state
            .deployment_record_file(p.eff.stack(), &p.eff.env.name, &tc.target.name)
            .display()
    )
}

/// Before a deployment changes anything (`deploy`, `apply`): each selected Kubernetes target
/// whose record names a cluster ([`state::KubernetesRecord::cluster_uid`]) must still reach
/// that cluster through its kube context and kubeconfig. Another cluster (the same context name
/// in another kubeconfig), or one whose identity cannot be read, is refused (BST-5207): the
/// deployment would start beside the recorded one, whose record it would then replace. Returns
/// the cluster uid of each Kubernetes target that could be read, for its new record; a target
/// without a recorded uid whose cluster cannot be read is deployed and recorded without one
/// (noted in the progress output).
///
/// Two targets whose kube contexts (two names for one cluster) reach the same namespace of the
/// same cluster are refused too (BST-5210): they would install the same releases and Secrets,
/// and a destroy of either would remove the other's. That covers the selected targets and the
/// records of the environment's other targets (a `--target` run included). Two targets with the
/// same namespace whose clusters cannot be proven distinct are refused as well.
fn check_deploy_cluster(
    s: &Session,
    p: &Prepared,
    ex: &Executor,
    tcs: &[TargetCtx],
    mode: Mode,
) -> Result<BTreeMap<String, String>> {
    let mut uids = BTreeMap::new();
    if mode == Mode::Provision {
        return Ok(uids);
    }
    let (stack, env) = (p.eff.stack(), p.eff.env.name.as_str());
    for tc in tcs {
        let (Some(l), name) = (&tc.layout, tc.target.name.as_str()) else {
            continue;
        };
        let want = state::DeploymentRecord::load(&p.state, stack, env, name)?
            .and_then(|r| r.kubernetes)
            .and_then(|k| k.cluster_uid);
        let required = want.is_some();
        match (want, read_cluster_uid(ex, tc, required)) {
            (Some(want), Ok(got)) if want == got => {
                uids.insert(name.to_string(), got);
            }
            (Some(want), Ok(got)) => {
                return Err(BastionError::policy(
                    "BST-5207",
                    format!(
                        "target {name} was deployed to the cluster whose kube-system namespace has uid {want}, but kube context {} now selects another one (uid {got}): {} would start a second deployment there and leave the first running with nothing that tracks it; nothing was changed",
                        l.context,
                        mode.name()
                    ),
                )
                .with_hint(cluster_hint(p, tc, mode.name())));
            }
            (Some(want), Err(why)) => {
                return Err(BastionError::policy(
                    "BST-5207",
                    format!(
                        "target {name} was deployed to the cluster whose kube-system namespace has uid {want}, and which cluster kube context {} selects now cannot be read ({why}); nothing was changed",
                        l.context
                    ),
                )
                .with_hint(cluster_hint(p, tc, mode.name())));
            }
            (None, Ok(got)) => {
                uids.insert(name.to_string(), got);
            }
            (None, Err(why)) => (s.log)(&format!(
                "note: the cluster of target {name} cannot be identified ({why}): its deployment record names kube context {} only",
                l.context
            )),
        }
    }
    check_shared_namespaces(p, tcs, &uids)?;
    Ok(uids)
}

/// BST-5210 ([`check_deploy_cluster`]): no two targets of the environment may reach the same
/// namespace of the same cluster (`uids`: the cluster of each selected Kubernetes target that
/// could be identified). Fails closed when two targets share a namespace and cluster identity
/// (`kube-system` UID) cannot be proven distinct (including namespace-scoped RBAC where `kube-system`
/// is unreadable, and legacy deployed renders lacking a `DeploymentRecord`).
fn check_shared_namespaces(
    p: &Prepared,
    tcs: &[TargetCtx],
    uids: &BTreeMap<String, String>,
) -> Result<()> {
    let (stack, env) = (p.eff.stack(), p.eff.env.name.as_str());
    let root = p.state.deployed_dir(stack, env);
    // (target, kube context, namespace, optional cluster uid) of the selected targets ...
    let mut places: Vec<(String, String, String, Option<String>)> = Vec::new();
    for tc in tcs {
        if let Some(l) = &tc.layout {
            places.push((
                tc.target.name.clone(),
                l.context.clone(),
                l.namespace.clone(),
                uids.get(&tc.target.name).cloned(),
            ));
        }
    }
    let selected = places.len();
    if selected == 0 {
        return Ok(());
    }
    // ... and of the environment's other targets (records and legacy deployed renders).
    let mut sibling_names: Vec<String> = state::recorded_targets(&p.state, stack, env)?;
    if root.is_dir() {
        for e in std::fs::read_dir(&root)
            .map_err(|e| BastionError::io(root.display(), e))?
            .flatten()
        {
            if e.path().join(render::MANIFEST_FILE).is_file() {
                let n = e.file_name().to_string_lossy().to_string();
                if !sibling_names.contains(&n) {
                    sibling_names.push(n);
                }
            }
        }
    }
    for name in sibling_names {
        if places[..selected].iter().any(|(n, ..)| *n == name) {
            continue;
        }
        let dir = root.join(&name);
        let rec = state::DeploymentRecord::load(&p.state, stack, env, &name)?;
        if is_infra_only(rec.as_ref(), &dir) {
            continue;
        }
        let id = match &rec {
            Some(r) => effective_record_identity(r, &dir),
            None => match render::recorded_identity(&dir) {
                Some(i) => i,
                None => continue,
            },
        };
        let field = |k: &str| id.get(k).and_then(Value::as_str).map(str::to_string);
        if let Some(ns) = field("namespace") {
            let ctx = field("context").unwrap_or_default();
            let uid = rec
                .as_ref()
                .and_then(|r| r.kubernetes.as_ref())
                .and_then(|k| k.cluster_uid.clone());
            places.push((name, ctx, ns, uid));
        }
    }
    for (i, (a, actx, ns, auid)) in places.iter().enumerate().take(selected) {
        for (j, (b, bctx, bns, buid)) in places.iter().enumerate() {
            if j == i || b == a || bns != ns {
                continue;
            }
            if let (Some(u1), Some(u2)) = (auid.as_deref(), buid.as_deref()) {
                if u1 != u2 {
                    continue;
                }
                return Err(BastionError::policy(
                    "BST-5210",
                    format!(
                        "targets {a} (kube context {actx}) and {b} (kube context {bctx}) reach the same namespace {ns} of the same cluster (its kube-system namespace has uid {u1}): they would install the same releases and Secrets, and a destroy of either would remove the other's; nothing was changed"
                    ),
                )
                .with_hint(format!(
                    "give each target its own namespace (or cluster), or keep one of them; if {b} no longer runs there, destroy it first, or remove its record {}",
                    p.state.deployment_record_file(stack, env, b).display()
                )));
            }
            return Err(BastionError::policy(
                "BST-5210",
                format!(
                    "targets {a} (kube context {actx}) and {b} (kube context {bctx}) both target namespace {ns} and could not be proven on different clusters (kube-system uid unavailable): refusing to overwrite another target's releases and Secrets; nothing was changed"
                ),
            )
            .with_hint(format!(
                "give each target its own namespace (or grant read access to kube-system so distinct clusters can be verified); if {b} no longer runs there, destroy it first, or remove its record {}",
                p.state.deployment_record_file(stack, env, b).display()
            )));
        }
    }
    Ok(())
}

/// Before a deployment changes anything: a target whose record (its last deployment, or an
/// attempt that did not succeed: [`record_attempts`]) names other names than the stack now
/// gives (Compose project, kube context or namespace, inventory file; or, when infrastructure is
/// provisioned, its provider or blueprint) is refused (BST-5207). Deploying it would start a
/// second deployment beside the first, and the record would then name only the new one: the
/// first would keep running with nothing that tracks it, and no destroy would reach it. Only the
/// parts the mode changes are compared, and only a part the record holds.
///
/// A target without a record in a state directory written before records were kept for
/// attempts is compared with the render of its last attempt, written before that attempt's
/// first step: the render is then the only trace of it, and this run is about to overwrite it as
/// a whole, so any difference refuses (BST-5207). A render that records no identity (an older
/// build) cannot be compared and is not.
fn check_deploy_identity(s: &Session, p: &Prepared, mode: Mode) -> Result<()> {
    let ctx = p.ctx();
    let (stack, env) = (ctx.stack(), ctx.env());
    let root = p.state.deployed_dir(stack, env);
    for t in s.selected(&p.eff) {
        let current = render::identity(&p.eff, t);
        let Some(record) = state::DeploymentRecord::load(&p.state, stack, env, &t.name)? else {
            let dir = root.join(&t.name);
            if let Some(rendered) = render::recorded_identity(&dir)
                && identity_differs(&rendered, &current)
            {
                return Err(BastionError::policy(
                    "BST-5207",
                    format!(
                        "no deployment of target {} has succeeded, but its last attempt was rendered for {} and may have created something there before it failed; the stack now names {}: {} would overwrite that render, the only trace of the attempt, and leave what it created with nothing that tracks it; nothing was changed",
                        t.name,
                        show_identity(&rendered),
                        show_identity(&current),
                        mode.name()
                    ),
                )
                .with_hint(format!(
                    "destroy the target first with the stack as that attempt rendered it, then {} the new names; if the attempt created nothing (it failed at its preflight, say), remove {}",
                    mode.name(),
                    dir.display()
                )));
            }
            continue;
        };
        let dir = root.join(&t.name);
        let rec_id = effective_record_identity(&record, &dir);
        let app = |id: &Value| application_identity(id);
        let infra = |id: &Value| id.get("infrastructure").cloned();
        let app_moved = mode != Mode::Provision
            && app(&rec_id).as_object().is_some_and(|m| !m.is_empty())
            && app(&rec_id) != app(&current);
        let infra_moved =
            mode != Mode::Deploy && infra(&rec_id).is_some() && infra(&rec_id) != infra(&current);
        if !(app_moved || infra_moved) {
            continue;
        }
        let file = p.state.deployment_record_file(stack, env, &t.name);
        // Without the record, the render of the attempt is compared instead: both go.
        let leftovers = if dir.is_dir() {
            format!("{} and {}", file.display(), dir.display())
        } else {
            file.display().to_string()
        };
        let e = match &record.data_kept_by {
            Some(d) => BastionError::policy(
                "BST-5207",
                format!(
                    "target {} holds data that destroy run {d} kept at {}, but the stack now names {}: {} would start a new deployment beside that data and leave it with nothing that tracks it; nothing was changed",
                    t.name,
                    show_identity(&record.identity),
                    show_identity(&current),
                    mode.name()
                ),
            )
            .with_hint(format!(
                "remove the kept data first (destroy --delete-data with the stack as it was deployed), then {} the new names; to leave that data in place untracked, remove {}",
                mode.name(),
                file.display()
            )),
            None if never_deployed(&record) => BastionError::policy(
                "BST-5207",
                format!(
                    "no deployment of target {} has succeeded, but run {} set out to deploy it at {} and may have created something there before it failed; the stack now names {}: {} would leave what that run created with nothing that tracks it; nothing was changed",
                    t.name,
                    record.run_id,
                    show_identity(&record.identity),
                    show_identity(&current),
                    mode.name()
                ),
            )
            .with_hint(format!(
                "destroy the target first with the stack as that run had it, then {} the new names; if that run created nothing (it failed at its preflight, say), remove {leftovers}",
                mode.name(),
            )),
            None => BastionError::policy(
                "BST-5207",
                format!(
                    "target {} runs at {} (run {}), but the stack now names {}: {} would start a second deployment and leave the first running with nothing that tracks it; nothing was changed",
                    t.name,
                    show_identity(&record.identity),
                    record.run_id,
                    show_identity(&current),
                    mode.name()
                ),
            )
            .with_hint(format!(
                "destroy the target first with the stack as it was deployed, then {} the new names; if that deployment no longer exists, remove {}",
                mode.name(),
                file.display()
            )),
        };
        return Err(e);
    }
    if mode != Mode::Provision {
        check_compose_project_collisions(s, p)?;
    }
    Ok(())
}

/// Refuse a Compose deploy or destroy when a selected target's Compose project name collides with
/// another target's recorded or preserved Compose project in the same stack environment (including
/// targets removed from `ferrum-stack.yaml`), so a targeted deploy/destroy of a replacement target
/// can never mutate or delete a sibling target's containers, networks, or volumes (BST-5210).
fn check_compose_project_collisions(s: &Session, p: &Prepared) -> Result<()> {
    let ctx = p.ctx();
    let (stack, env) = (ctx.stack(), ctx.env());
    let selected: Vec<(&str, String)> = s
        .selected(&p.eff)
        .into_iter()
        .filter(|t| t.kind == TargetType::Compose)
        .map(|t| (t.name.as_str(), render::compose::project_name(&p.eff, t)))
        .collect();
    if selected.is_empty() {
        return Ok(());
    }
    // Check for collisions among selected targets themselves.
    for (i, (name_a, proj_a)) in selected.iter().enumerate() {
        for (name_b, proj_b) in selected.iter().skip(i + 1) {
            if proj_a == proj_b {
                return Err(BastionError::policy(
                    "BST-5210",
                    format!(
                        "Compose targets {name_a} and {name_b} in {stack}/{env} resolve to the same Compose project '{proj_a}'; refusing to collide"
                    ),
                )
                .with_hint(
                    "set a distinct compose.projectName on each Compose target in the environment",
                ));
            }
        }
    }
    let mut recorded_projects: Vec<(String, String)> = Vec::new();
    let dep_records_dir = p.state.deployments_dir(stack, env);
    match std::fs::read_dir(&dep_records_dir) {
        Ok(entries) => {
            for entry in entries {
                let e = entry.map_err(|err| BastionError::io(dep_records_dir.display(), err))?;
                let path = e.path();
                if path.extension().and_then(|s| s.to_str()) == Some("json")
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                    && let Some(r) = state::DeploymentRecord::load(&p.state, stack, env, stem)?
                    && let Some(proj) = r.identity.get("composeProject").and_then(Value::as_str)
                {
                    recorded_projects.push((stem.to_string(), proj.to_string()));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(BastionError::io(dep_records_dir.display(), e)),
    }
    let root = p.state.deployed_dir(stack, env);
    match std::fs::read_dir(&root) {
        Ok(entries) => {
            for entry in entries {
                let e = entry.map_err(|err| BastionError::io(root.display(), err))?;
                let path = e.path();
                if !path.is_dir() {
                    continue;
                }
                let Some(dir_name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Some(proj) = render::recorded_identity(&path).and_then(|id| {
                    id.get("composeProject")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                }) {
                    recorded_projects.push((dir_name.to_string(), proj));
                    continue;
                }
                let env_file = path.join(render::compose::ENV_FILE);
                if env_file.is_file() {
                    let text = std::fs::read_to_string(&env_file)
                        .map_err(|err| BastionError::io(env_file.display(), err))?;
                    if let Some(proj) = text.lines().find_map(|l| {
                        l.strip_prefix("COMPOSE_PROJECT_NAME=")
                            .map(|v| v.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
                            .filter(|v| !v.is_empty())
                    }) {
                        recorded_projects.push((dir_name.to_string(), proj));
                    }
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(BastionError::io(root.display(), e)),
    }
    for (sel_name, sel_proj) in &selected {
        for (other_name, other_proj) in &recorded_projects {
            if other_name != sel_name && other_proj == sel_proj {
                return Err(BastionError::policy(
                    "BST-5210",
                    format!(
                        "Compose target {sel_name} uses project '{sel_proj}', which is already recorded for target {other_name} in {stack}/{env}: refusing to collide with another target's containers, networks, or volumes"
                    ),
                )
                .with_hint(format!(
                    "set a distinct compose.projectName on target {sel_name} or destroy target {other_name} first"
                )));
            }
        }
    }
    Ok(())
}

/// Whether a record describes only an attempt: the run that started it set out to deploy the
/// target and no run has deployed it successfully since ([`record_attempts`]).
pub(crate) fn never_deployed(r: &state::DeploymentRecord) -> bool {
    r.pending_run.as_deref() == Some(r.run_id.as_str()) && r.data_kept_by.is_none()
}

/// An identity without its infrastructure part.
fn application_identity(id: &Value) -> Value {
    let mut m = id.as_object().cloned().unwrap_or_default();
    m.remove("infrastructure");
    Value::Object(m)
}

/// Whether `recorded` names an application or infrastructure identity that differs from
/// `current`. Only parts recorded in `recorded` are compared (`provision` records only
/// `infrastructure`; `deploy` records only the application part).
fn identity_differs(recorded: &Value, current: &Value) -> bool {
    let app_rec = application_identity(recorded);
    let app_moved = app_rec.as_object().is_some_and(|m| !m.is_empty())
        && app_rec != application_identity(current);
    let infra_rec = recorded.get("infrastructure");
    let infra_moved = infra_rec.is_some() && infra_rec != current.get("infrastructure");
    app_moved || infra_moved
}

/// The identity a successful run leaves running: `provision` changes only the infrastructure,
/// `deploy` only the application (on infrastructure provisioned before), `apply` both. When no
/// previous record exists, `provision` records only `infrastructure` and `deploy` records only
/// the application part.
fn deployed_identity(mode: Mode, current: Value, previous: Option<&Value>) -> Value {
    const INFRA: &str = "infrastructure";
    match mode {
        Mode::Apply => current,
        Mode::Provision => {
            let mut id = previous
                .map(application_identity)
                .unwrap_or_else(|| json!({}));
            if let (Some(m), Some(i)) = (id.as_object_mut(), current.get(INFRA)) {
                m.insert(INFRA.into(), i.clone());
            }
            id
        }
        Mode::Deploy => {
            let mut id = application_identity(&current);
            if let (Some(m), Some(i)) = (id.as_object_mut(), previous.and_then(|p| p.get(INFRA))) {
                m.insert(INFRA.into(), i.clone());
            }
            id
        }
    }
}

fn opts_clone(o: &RunOptions) -> RunOptions {
    RunOptions {
        max_parallel: o.max_parallel,
        halt_on_failure: o.halt_on_failure,
        pause_between_waves: Duration::ZERO,
        finalize: o.finalize,
    }
}

fn finish(s: &Session, p: &Prepared, end: RunEnd, tcs: &[TargetCtx]) -> Result<Report> {
    let RunEnd { run, exit, stopped } = end;
    let targets: Vec<String> = tcs.iter().map(|t| t.target.name.clone()).collect();
    let journaled = state::append_history(
        &p.state,
        &run.stack,
        &run.environment,
        &state::history_entry(&run, &targets),
    );
    if let Some(Stopped::Unrecorded(e)) = stopped {
        if let Err(h) = journaled {
            (s.log)(&format!(
                "the end of run {} is not in the history either: {h}",
                run.run_id
            ));
        }
        return Err(e);
    }
    journaled?;
    let mut human = run_human(&run, !s.g().targets.is_empty());
    let mut extra = json!({"stateDir": p.state.root.display().to_string()});
    if let Some(Stopped::Interrupted) = stopped {
        let message = "interrupted by the operator: no further step was started";
        human.push_str(&format!("[BST-6005] {message}\n"));
        extra["code"] = json!("BST-6005");
        extra["message"] = json!(message);
    }
    let doc = run_doc(&run, extra);
    Ok(report("DeploymentRun", doc, human, exit))
}

// --- verify / status / diff / drift ----------------------------------------------------------

/// A target `verify` or `drift` reports on; `tc` when its baseline is available.
struct CheckedTarget {
    base: TargetBaseline,
    tc: Option<TargetCtx>,
}

impl CheckedTarget {
    /// The deployment to check and how to reach it, or why there is none (`Err`).
    fn deployed(&self) -> std::result::Result<(&baseline::Deployed, &TargetCtx), &str> {
        match (&self.base.baseline, &self.tc) {
            (Baseline::Available(d), Some(tc)) => Ok((d, tc)),
            (Baseline::Available(_), None) => Err("the target cannot be reached"),
            (Baseline::NotDeployed(why) | Baseline::Unavailable(why), _) => Err(why),
        }
    }

    /// `targets[]` of the report: which deployment the target was checked against.
    fn doc(&self) -> Value {
        let b = &self.base;
        let mut v = json!({"name": b.name, "inStack": b.in_stack});
        v["baseline"] = json!(match &b.baseline {
            Baseline::Available(_) => "available",
            Baseline::NotDeployed(_) => "not-deployed",
            Baseline::Unavailable(_) => "unavailable",
        });
        match &b.baseline {
            Baseline::Available(d) => v["runId"] = json!(d.run_id),
            Baseline::NotDeployed(why) | Baseline::Unavailable(why) => v["reason"] = json!(why),
        }
        if let Some(run) = &b.pending_run {
            v["pendingRun"] = json!(run);
        }
        v
    }

    /// What a reader of the results must know about the deployment they are about.
    fn notes(&self) -> String {
        let b = &self.base;
        let mut out = String::new();
        if !b.in_stack {
            out.push_str(&format!("note: {} is no longer in the stack\n", b.name));
        }
        if let (Baseline::Available(d), Some(run)) = (&b.baseline, &b.pending_run) {
            out.push_str(&format!(
                "note: {} is checked against run {}; the later run {run} has not succeeded and may have changed it\n",
                b.name, d.run_id
            ));
        }
        out
    }
}

/// [`Session::prepare`] for `verify` and `drift`: an environment or target the stack no longer has
/// is still an error, but one that tells when this state directory has a deployment of it.
fn prepare_deployed(s: &Session) -> Result<Prepared> {
    s.prepare(false, false).map_err(|e| {
        if !matches!(e.code.as_str(), "BST-1010" | "BST-1021") {
            return e;
        }
        let Ok((loaded, env)) = load::load(&s.g().stack).and_then(|l| Ok((l, s.env_name()?)))
        else {
            return e;
        };
        let recorded = state::recorded_targets(&s.state_for(&loaded), loaded.name(), &env)
            .unwrap_or_default();
        let hint = if e.code == "BST-1010" && !recorded.is_empty() {
            format!(
                "the state directory has a deployment of environment {env} (targets {}): restore the environment in the stack to check or destroy it",
                recorded.join(", ")
            )
        } else if e.code == "BST-1021" && s.g().targets.iter().any(|t| recorded.contains(t)) {
            "the state directory has a deployment of it: without --target, targets the stack no longer has are checked too".to_string()
        } else {
            return e;
        };
        let hint = match &e.hint {
            Some(h) => format!("{h}; {hint}"),
            None => hint,
        };
        e.with_hint(hint)
    })
}

/// The targets `verify` and `drift` report on: the selected ones and, without `--target`, those
/// this state directory has a deployment of and the stack no longer has. Each is checked as its
/// last successful run deployed it, not as the stack describes it now.
fn checked_targets(s: &Session, p: &Prepared) -> Result<Vec<CheckedTarget>> {
    let (stack, env) = (p.eff.stack(), p.eff.env.name.as_str());
    // A state directory that cannot be read is not one without deployments.
    if let Err(e) = std::fs::read_dir(&p.state.root)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(BastionError::io(p.state.root.display(), e));
    }
    let found = baseline::targets(
        &p.state,
        stack,
        env,
        &s.selected(&p.eff),
        s.g().targets.is_empty(),
    )?;
    if found
        .iter()
        .all(|b| matches!(b.baseline, Baseline::NotDeployed(_)))
        && !p.state.deployed_dir(stack, env).is_dir()
    {
        return Err(BastionError::failure(
            "BST-7002",
            format!(
                "nothing has been deployed for {stack}/{env} from {}",
                p.state.root.display()
            ),
        )
        .with_hint("run `ferrum-bastion deploy` first (or pass the --state-dir used for it)"));
    }
    let root = p.state.baseline_dir(stack, env);
    let timeout = s.timeout(&p.eff);
    let infra_timeout = plan::infra_timeout(s.g().timeout, timeout);
    let mut out = Vec::new();
    for mut base in found {
        let mut tc = None;
        if let Baseline::Available(d) = &mut base.baseline {
            // Anvil is how to check, not something that was deployed.
            d.eff.products.anvil = p.eff.products.anvil.clone();
            let ctx = Context {
                eff: &d.eff,
                ..p.ctx()
            };
            let built = plan::target_ctx(&ctx, &d.target, &root, &[], timeout, infra_timeout)
                .map_err(|e| e.message)
                .and_then(|tc| {
                    if d.application {
                        baseline::check_layout(d, tc.layout.as_ref())?;
                    }
                    Ok(tc)
                });
            match built {
                Ok(x) => tc = Some(x),
                Err(why) => base.baseline = Baseline::Unavailable(why),
            }
        }
        out.push(CheckedTarget { base, tc });
    }
    // Infrastructure alone is checked without Docker.
    let uses_compose = |c: &CheckedTarget| {
        c.deployed()
            .is_ok_and(|(d, tc)| d.application && tc.target.kind == TargetType::Compose)
    };
    if out.iter().any(uses_compose) {
        let compose = exec::detect_compose(s.runner)?;
        for tc in out.iter_mut().filter_map(|c| c.tc.as_mut()) {
            tc.compose = compose.clone();
        }
    }
    Ok(out)
}

/// Whether the cluster or Docker daemon `tc` reaches now is the one `d` was deployed to, as far as
/// that run could record it; otherwise why nothing may be concluded from what is there (`Some`).
/// Like the checks of `deploy` (BST-5207) and `destroy` (BST-5206), an identity that cannot be read
/// is not taken for the recorded one.
fn elsewhere(ex: &Executor, d: &baseline::Deployed, tc: &TargetCtx) -> Result<Option<String>> {
    let (what, want, live, select) = if let Some(want) = &d.place.cluster_uid {
        let live = match live_cluster_uid(ex, tc) {
            Ok(uid) => Ok(uid),
            // No kubectl, or an interrupt: the command cannot go on.
            Err(e) if e.exit == Exit::MissingDependency || e.code == "BST-6005" => return Err(e),
            Err(e) => Err(e.message),
        };
        let context = tc.layout.as_ref().map_or("", |l| l.context.as_str());
        (
            "the cluster whose kube-system namespace has uid",
            want,
            live,
            format!("kube context {context}"),
        )
    } else if let Some(want) = &d.place.compose_daemon_id {
        let live = ex
            .docker_daemon_id()?
            .ok_or_else(|| "docker info printed no daemon ID".to_string());
        ("Docker daemon", want, live, "the Docker client".to_string())
    } else {
        return Ok(None);
    };
    Ok(match live {
        Ok(got) if &got == want => None,
        Ok(got) => Some(format!(
            "run {} deployed it to {what} {want}, but {select} now selects {got}: nothing was checked there",
            d.run_id
        )),
        Err(why) => Some(format!(
            "run {} deployed it to {what} {want}, and which one {select} selects now cannot be read ({why}): nothing was checked there",
            d.run_id
        )),
    })
}

/// The deployment was replaced, or a run set out to, while `verify` or `drift` inspected it.
const CHANGED_MEANWHILE: &str = "another run changed the deployment or its record while it was inspected: the results were discarded; run the command again when that run has finished";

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
        accept_vm_host_ids: std::collections::BTreeSet::new(),
        remapped_nexus_eso: std::sync::Mutex::new(std::collections::BTreeSet::new()),
        required_vm_groups: BTreeMap::new(),
        allowed_vm_nexus_hosts: BTreeMap::new(),
        checked: None,
        log: s.log,
    }
}

/// A target with infrastructure from `provision` and no `deploy` or `apply` yet.
const ONLY_PROVISIONED: &str =
    "only its infrastructure was provisioned; no run has deployed the application";

/// The results of inspecting `t`, or why they say nothing about its baseline (`Err`).
fn settled<T>(
    t: &CheckedTarget,
    p: &Prepared,
    results: Result<T>,
) -> Result<std::result::Result<T, String>> {
    match results {
        // An interrupt ends the command, whatever else happened.
        Err(e) if e.code == "BST-6005" => Err(e),
        _ if !t.base.unchanged(&p.state, p.eff.stack(), &p.eff.env.name) => {
            Ok(Err(CHANGED_MEANWHILE.into()))
        }
        r => r.map(Ok),
    }
}

fn cmd_verify(s: &Session, allow_load_test: bool) -> Result<Report> {
    let p = prepare_deployed(s)?;
    let ctx = p.ctx();
    let mut targets = checked_targets(s, &p)?;
    let resolver = Resolver::new(
        s.runner,
        s.redactor.clone(),
        &p.loaded.dir,
        &p.state.secrets_dir(ctx.stack(), ctx.env()),
    );
    let mut checks: Vec<Check> = Vec::new();
    // Targets in which no check passed and none failed: not verified (never `ok`).
    let mut unverified: Vec<(String, String)> = Vec::new();
    for t in &mut targets {
        let name = t.base.name.clone();
        let not_checked = |check: &str, skipped: bool, detail: String| Check {
            target: name.clone(),
            name: check.into(),
            ok: false,
            skipped,
            detail,
        };
        let inspected = match t.deployed() {
            Ok((d, tc)) => {
                let ctx = Context {
                    eff: &d.eff,
                    ..p.ctx()
                };
                let ex = Executor {
                    checked: Some(d),
                    ..executor(s, &ctx, &resolver, allow_load_test)
                };
                let fleet = render::vm::blueprint_installed(&tc.target);
                match &d.infrastructure_unknown {
                    Some(why) if fleet => Ok(vec![not_checked("baseline", true, why.clone())]),
                    _ if !d.application && !fleet => Ok(vec![not_checked(
                        "deployed",
                        false,
                        ONLY_PROVISIONED.into(),
                    )]),
                    _ => match elsewhere(&ex, d, tc)? {
                        Some(why) => Err(why),
                        None => settled(t, &p, ex.verify_target(tc))?,
                    },
                }
            }
            Err(why) if matches!(t.base.baseline, Baseline::NotDeployed(_)) => {
                Ok(vec![not_checked("deployed", false, why.to_string())])
            }
            Err(why) => Err(why.to_string()),
        };
        // Without a deployment there is nothing healthy; without its baseline nobody knows.
        let found = inspected.unwrap_or_else(|why| {
            t.base.baseline = Baseline::Unavailable(why.clone());
            vec![not_checked("baseline", true, why)]
        });
        if let Some(why) = exec::unverified(&found) {
            unverified.push((name, why));
        }
        checks.extend(found);
    }
    let failed = checks.iter().any(Check::failed);
    let ok = !failed && unverified.is_empty();
    let (status, exit) = if failed {
        ("failed", Exit::Failure)
    } else if !unverified.is_empty() {
        ("skipped", Exit::Partial)
    } else {
        ("succeeded", Exit::Success)
    };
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
    for (target, why) in &unverified {
        human.push_str(&format!(
            "{:<4} {:<16} {:<40} {}\n",
            "SKIP", target, "verification", why
        ));
    }
    for t in &targets {
        human.push_str(&t.notes());
    }
    Ok(report(
        "VerifyReport",
        json!({"stack": ctx.stack(), "environment": ctx.env(), "ok": ok, "status": status,
               "unverified": unverified.iter().map(|(t, r)| json!({"target": t, "reason": r})).collect::<Vec<_>>(),
               "targets": targets.iter().map(CheckedTarget::doc).collect::<Vec<_>>(),
               "checks": checks}),
        human,
        exit,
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
    let last = state::last_history_entry(&p.state, &stack, &env)?;
    let mut targets = Vec::new();
    for tc in &tcs {
        let t = &tc.target;
        let mut entry =
            json!({"name": t.name, "type": t.kind.as_str(), "deployed": tc.dir.is_dir()});
        if let Ok(Some(r)) = state::DeploymentRecord::load(&p.state, &stack, &env, &t.name) {
            // Data a destroy without --delete-data kept, not yet taken up by a deployment.
            if let Some(d) = r.data_kept_by {
                entry["dataKeptBy"] = json!(d);
            }
            // A run that set out to deploy the target and has not succeeded.
            if let Some(run) = r.pending_run {
                entry["pendingRun"] = json!(run);
            }
        }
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
        if let Ok(url) = ex.proxy_url(tc) {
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
    let baseline = p.state.baseline_dir(ctx.stack(), ctx.env());
    let mut items = Vec::new();
    let mut human = String::new();
    let mut changed_any = false;
    for t in s.selected(&p.eff) {
        let tr = render::render_target(&ctx, t)?;
        let baseline_target = baseline.join(&t.name);
        let dir = if baseline_target.is_dir() {
            baseline_target
        } else {
            let prev = state::DeploymentRecord::load(&p.state, ctx.stack(), ctx.env(), &t.name)?;
            let legacy_dir = deployed.join(&t.name);
            if prev.as_ref().is_some_and(never_deployed) || (prev.is_none() && !legacy_dir.is_dir())
            {
                baseline_target
            } else if prev
                .as_ref()
                .is_some_and(|r| legacy_deployed_baseline_verified(&p, r, &t.name))
            {
                legacy_dir
            } else {
                changed_any = true;
                let reason = match prev.as_ref().and_then(|r| r.pending_run.as_deref()) {
                    Some(pending) => format!(
                        "last attempt '{pending}' did not succeed before baseline tracking was established; run deploy to establish a baseline"
                    ),
                    None => "legacy deployed files could not be verified against the last successful run; run deploy to establish a baseline".to_string(),
                };
                human.push_str(&format!("{}: baseline unavailable ({reason})\n", t.name));
                items.push(json!({
                    "target": t.name,
                    "deployed": true,
                    "baselineUnavailable": true,
                    "added": [],
                    "changed": [],
                    "removed": [],
                    "diff": ""
                }));
                continue;
            }
        };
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

/// The live values of a Helm release, as far as they are known.
enum LiveValues {
    Found(Value),
    /// Helm answered that there is no such release.
    NoRelease,
    /// The call failed or printed something else: nothing is known about the release.
    Unread(String),
}

fn live_release_values(ex: &Executor, tc: &TargetCtx, release: &str) -> Result<LiveValues> {
    let what = format!("helm get values {release}");
    let o = match ex.probe_pub(
        &tc.helm(&["get", "values", release, "--output", "json"])
            .env("HELM_DEBUG", "false"),
    ) {
        Ok(o) => o,
        // No helm at all, or an interrupt: the command cannot go on.
        Err(e) if e.exit == Exit::MissingDependency || e.code == "BST-6005" => return Err(e),
        Err(e) => return Ok(LiveValues::Unread(format!("{what}: {}", e.message))),
    };
    if o.timed_out {
        return Ok(LiveValues::Unread(format!(
            "{what} timed out after {}s",
            tc.timeout.as_secs()
        )));
    }
    if !o.success() {
        return Ok(if exec::helm_release_not_found(&o.stderr) {
            LiveValues::NoRelease
        } else {
            LiveValues::Unread(format!(
                "{what} failed: {}",
                exec::tail(&ex.redactor, &o.stderr, 3)
            ))
        });
    }
    Ok(match serde_json::from_str::<Value>(&o.stdout) {
        // `null`: a release installed or upgraded without any values.
        Ok(Value::Null) => LiveValues::Found(json!({})),
        Ok(v) if v.is_object() => LiveValues::Found(v),
        Ok(_) => LiveValues::Unread(format!("{what} printed no JSON object")),
        Err(e) => LiveValues::Unread(format!("{what} printed no JSON: {e}")),
    })
}

/// `items[]` of a [`cmd_drift`] report for one target with an available baseline.
fn target_drift(
    s: &Session,
    p: &Prepared,
    ex: &Executor,
    d: &baseline::Deployed,
    tc: &TargetCtx,
) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut item = |target: &str, resource: &str, status: &str, detail: String| {
        items.push(
            json!({"target": target, "resource": resource, "status": status, "detail": detail}),
        );
    };
    let (eff, t) = (&d.eff, &tc.target);
    let ctx = ex.ctx;
    match t.kind {
        _ if !d.application && !render::vm::blueprint_installed(t) => item(
            &t.name,
            "deployment",
            "not-checked",
            ONLY_PROVISIONED.into(),
        ),
        TargetType::Compose => {
            let env_text =
                std::fs::read_to_string(tc.dir.join(render::compose::ENV_FILE)).unwrap_or_default();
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
                if !render::compose::services(eff).contains(&svc) {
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
                let mut live_workloads = exec::LiveWorkloads::default();
                for r in &l.releases {
                    let release = format!("release {}", r.name);
                    // Why the values cannot be compared, if so. The workloads still are.
                    let mut unknown: Option<String> = None;
                    let live = match live_release_values(ex, tc, &r.name)? {
                        LiveValues::Found(v) => v,
                        LiveValues::NoRelease => {
                            item(&t.name, &release, "drifted", "release not found".into());
                            continue;
                        }
                        LiveValues::Unread(why) => {
                            unknown = Some(why);
                            Value::Null
                        }
                    };
                    let file = tc.dir.join(&r.values);
                    let mut want = match std::fs::read_to_string(&file)
                        .map_err(|e| e.to_string())
                        .and_then(|text| {
                            crate::util::parse_yaml(&text, &r.values).map_err(|e| e.message)
                        }) {
                        Ok(v) if v.is_object() => v,
                        Ok(_) => {
                            unknown = Some(format!("{} holds no Helm values", file.display()));
                            Value::Null
                        }
                        Err(e) => {
                            unknown = Some(format!("{}: {e}", file.display()));
                            Value::Null
                        }
                    };
                    // An ESO-backed Nexus deploy pins NEXUS_SECRET_KEY to the immutable Secret
                    // named after the verified key's fingerprint (`--set secretKeySecret=...`):
                    // that value is part of what was deployed, so expect it (issue #26). A
                    // different live reference still differs. Without a fingerprint (a deployment
                    // record of an ESO deploy, else ConfigMap ferrum-bastion-target) the release
                    // is not checked. A record without its ESO mapping proves no pin: a `file:`
                    // or `env:` Nexus key records a fingerprint too, and deploys without one.
                    if unknown.is_none()
                        && r.product == "nexus"
                        && exec::nexus_eso_ref(eff).is_some()
                        && let Some(o) = want.as_object_mut()
                    {
                        let recorded = state::DeploymentRecord::load(
                            &p.state,
                            ctx.stack(),
                            ctx.env(),
                            &t.name,
                        )?
                        .and_then(|rec| rec.kubernetes)
                        .filter(|k| k.external_nexus_eso_ref.is_some())
                        .and_then(|k| k.external_nexus_key_fingerprint);
                        let fingerprint = match recorded {
                            Some(fp) => Ok(Some(fp)),
                            None => ex.target_binding_eso_metadata(tc).map(|m| m.fingerprint),
                        };
                        match fingerprint
                            .map(|fp| fp.as_deref().and_then(exec::nexus_pinned_key_secret_name))
                        {
                            Ok(Some(pinned)) => {
                                o.insert("secretKeySecret".into(), json!(pinned));
                            }
                            Ok(None) => {
                                unknown = Some(
                                        "the pinned ESO Nexus key Secret is unknown: neither the deployment record nor ConfigMap ferrum-bastion-target records the key fingerprint".into(),
                                    );
                            }
                            Err(e) if e.code == "BST-6005" => return Err(e),
                            Err(e) => {
                                unknown = Some(format!(
                                    "could not read the ESO Nexus key fingerprint: {}",
                                    e.message
                                ));
                            }
                        }
                    }
                    if let Some(why) = unknown {
                        item(&t.name, &release, "not-checked", why);
                    } else if crate::util::sorted(&live) == crate::util::sorted(&want) {
                        item(&t.name, &release, "in-sync", "values match".into());
                    } else {
                        item(
                            &t.name,
                            &release,
                            "drifted",
                            "live Helm values differ from the deployed render".into(),
                        );
                    }
                    // Hand edits bypass Helm (`kubectl scale`, `kubectl set image`): compare
                    // the live workloads with the release's rendered manifest too.
                    match ex.workload_drift(tc, &r.name, &mut live_workloads) {
                        Ok(found) => {
                            for (resource, status, detail) in found {
                                item(&t.name, &resource, status, detail);
                            }
                        }
                        Err(e) if e.code == "BST-6005" => return Err(e),
                        Err(e) => item(
                            &t.name,
                            &format!("release {} workloads", r.name),
                            "not-checked",
                            e.message,
                        ),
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
    // The infrastructure is planned where it was applied (provider plugins, a local state).
    let deployed = TargetCtx {
        dir: p
            .state
            .deployed_dir(eff.stack(), &eff.env.name)
            .join(&t.name),
        ..tc.clone()
    };
    if let Some(why) = &d.infrastructure_unknown {
        item(&t.name, "infrastructure", "not-checked", why.clone());
    } else if t.managed_infra().is_some() && !d.infrastructure {
        item(
            &t.name,
            "infrastructure",
            "not-checked",
            "never provisioned from this state directory".into(),
        );
    } else if d.infrastructure
        && let Some(why) = baseline::infrastructure_replaced(&tc.dir, &deployed.dir)
    {
        item(&t.name, "infrastructure", "not-checked", why);
    } else if d.infrastructure
        && let Some(spec) =
            deployed.tofu(&["plan", "-input=false", "-lock=false", "-detailed-exitcode"])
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
    Ok(items)
}

fn cmd_drift(s: &Session, fail: bool) -> Result<Report> {
    let p = prepare_deployed(s)?;
    let ctx = p.ctx();
    let mut targets = checked_targets(s, &p)?;
    let resolver = Resolver::new(
        s.runner,
        s.redactor.clone(),
        &p.loaded.dir,
        &p.state.secrets_dir(ctx.stack(), ctx.env()),
    );
    let mut items = Vec::new();
    for t in &mut targets {
        let name = t.base.name.clone();
        let inspected = match t.deployed() {
            Ok((d, tc)) => {
                let ctx = Context {
                    eff: &d.eff,
                    ..p.ctx()
                };
                let ex = Executor {
                    checked: Some(d),
                    ..executor(s, &ctx, &resolver, false)
                };
                let other_place = if d.application {
                    elsewhere(&ex, d, tc)?
                } else {
                    None
                };
                match other_place {
                    Some(why) => Err(("baseline", why)),
                    None => settled(t, &p, target_drift(s, &p, &ex, d, tc))?
                        .map_err(|why| ("baseline", why)),
                }
            }
            Err(why) if matches!(t.base.baseline, Baseline::NotDeployed(_)) => {
                Err(("deployment", why.to_string()))
            }
            Err(why) => Err(("baseline", why.to_string())),
        };
        match inspected {
            Ok(found) => items.extend(found),
            Err((resource, why)) => {
                items.push(json!({"target": name, "resource": resource, "status": "not-checked", "detail": why}));
                if resource == "baseline" {
                    t.base.baseline = Baseline::Unavailable(why);
                }
            }
        }
    }
    let drifted = items.iter().any(|i| i["status"] == "drifted");
    let not_checked: Vec<String> = items
        .iter()
        .filter(|i| i["status"] == "not-checked")
        .map(|i| {
            format!(
                "{} {}",
                i["target"].as_str().unwrap_or(""),
                i["resource"].as_str().unwrap_or("")
            )
        })
        .collect();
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
    for t in &targets {
        human.push_str(&t.notes());
    }
    let mut doc = json!({"stack": ctx.stack(), "environment": ctx.env(), "drifted": drifted, "notChecked": not_checked.len(),
        "targets": targets.iter().map(CheckedTarget::doc).collect::<Vec<_>>(), "items": items});
    // --fail-on-drift fails closed: what could not be checked may have drifted.
    if fail && !not_checked.is_empty() {
        let msg = format!(
            "--fail-on-drift: {} item(s) could not be checked and may have drifted: {}",
            not_checked.len(),
            not_checked.join(", ")
        );
        human.push_str(&msg);
        human.push('\n');
        doc["message"] = json!(msg);
    }
    Ok(report(
        "DriftReport",
        doc,
        human,
        if fail && (drifted || !not_checked.is_empty()) {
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
    retire_vm_host: &[String],
    accept_vm_host_id: &[String],
) -> Result<Report> {
    // Allow ownership-checked teardown of existing stacks that violate BST-3076, BST-3079,
    // BST-3088 or BST-3069 so operators can destroy duplicate Nexus writers, Foundry/Nexus hosts
    // placed without Edge, VM control planes deployed with gRPC TLS, or infrastructure provisioned
    // for a VM stack with a managed database, and of cp-dp stacks that predate the required
    // data-plane admin key (BST-3040, BST-3031 and BST-3041 for edgeDpAdminJwt), without first
    // editing the stack or bypassing identity checks.
    let p = s.prepare_with_opts(false, false, true)?;
    let ctx = p.ctx();
    let (stack, env) = (ctx.stack().to_string(), ctx.env().to_string());
    let selected_targets = s.selected(&p.eff);
    validate_retire_vm_hosts_inline(&selected_targets, retire_vm_host, true)?;
    validate_accept_vm_host_ids(&selected_targets, accept_vm_host_id)?;
    if p.eff.protected() && !allow_protected {
        return Err(BastionError::policy(
            "BST-5201",
            format!("{env} is protected; destroy also needs --allow-protected"),
        ));
    }
    // `tofu destroy` removes a blueprint as a whole, including any database, disks and
    // load balancer it created: there is no data-keeping variant, so it needs --delete-data.
    let infra: Vec<&str> = s
        .selected(&p.eff)
        .iter()
        .filter(|t| t.managed_infra().is_some())
        .map(|t| t.name.as_str())
        .collect();
    if !delete_data && !infra.is_empty() {
        return Err(BastionError::policy(
            "BST-5203",
            format!(
                "{} has managed infrastructure: destroying it removes the whole blueprint, including any database and disks it holds, so destroy needs --delete-data; nothing was removed",
                infra.join(", ")
            ),
        )
        .with_hint(
            "pass --delete-data to destroy the blueprint, or --target to destroy only other targets",
        ));
    }
    check_destroy_identity(s, &p)?;
    let what = format!(
        "destroy the Bastion-managed deployment of {stack}/{env} ({}){}",
        s.selected(&p.eff)
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        if delete_data {
            " INCLUDING DATA (volumes, PVCs, Bastion-created namespace, managed infrastructure and its databases)"
        } else {
            ""
        }
    );
    deploy::confirm_env(&env, confirm, s.interactive, s.prompt, &what, "BST-5202")?;
    p.state.ensure()?;
    let run_id = state::new_run_id()?;
    let mut dl = DeployLock::acquire(&p.state, &stack, &env, &state::holder(&run_id, "destroy"))?;
    // Re-check identity and deployment evidence under the lock: another invocation may have
    // deployed the environment while an interactive destroy waited at its confirmation prompt.
    check_destroy_identity(s, &p)?;
    check_something_deployed(s, &p)?;
    let root = p.state.deployed_dir(&stack, &env);
    let any_compose = s
        .selected(&p.eff)
        .iter()
        .any(|t| t.kind == TargetType::Compose);
    let compose = s.compose_cmd(&p.eff, any_compose)?;
    let mut tcs = s.target_ctxs(&p, &root, &compose)?;
    let resolver = Resolver::new(
        s.runner,
        s.redactor.clone(),
        &p.loaded.dir,
        &p.state.secrets_dir(&stack, &env),
    );
    let mut ex = executor(s, &ctx, &resolver, false);
    // The destroy run holds the Kubernetes Lease under its own id (destroy never forces it).
    ex.run_id = run_id.clone();
    // Before rendering or removing anything: refuse two Kubernetes targets (selected or
    // recorded) whose kube contexts reach the same namespace of the same cluster (BST-5210),
    // and refuse retiring any VM host still present in an inline or external inventory (BST-5014).
    check_destroy_shared_namespaces(&p, &ex, &tcs)?;
    validate_retire_vm_hosts(&ex, &tcs, retire_vm_host, true)?;
    validate_accept_vm_host_ids(&selected_targets, accept_vm_host_id)?;
    // A selected target without a rendered directory (never deployed from this state
    // directory, or its directory is gone) is staged OUTSIDE `deployed/` in a throwaway per-run
    // directory that is removed on exit, so a failed destroy never leaves a synthesized render
    // behind to be mistaken for prior deployment history on retry. When a directory already exists
    // in `deployed/` and needs an application render synthesized (stale or infra-only), persist
    // `DESTROY_SYNTHESIZED_MARKER` BEFORE writing any application files so retries also refuse to
    // read it as deployment history.
    struct DestroyStageGuard(PathBuf);
    impl Drop for DestroyStageGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
            if let Some(parent) = self.0.parent() {
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
    let destroy_stage =
        DestroyStageGuard(p.state.root.join("tmp").join(format!("destroy-{run_id}")));
    let mut rendered_here: Vec<String> = Vec::new();
    for tc in &mut tcs {
        let t = &tc.target;
        let dir = root.join(&t.name);
        let rec = state::DeploymentRecord::load(&p.state, &stack, &env, &t.name)?;
        let infra_only = is_infra_only(rec.as_ref(), &dir);
        let local_infra_backend = t
            .managed_infra()
            .is_some_and(|i| i.backend.as_ref().is_none_or(|b| b.kind == "local"));
        let stale = dir.is_dir()
            && rec.is_some()
            && render::recorded_identity(&dir)
                .is_none_or(|id| identity_differs(&id, &render::identity(&p.eff, t)));
        if !dir.is_dir() {
            rendered_here.push(t.name.clone());
            if local_infra_backend {
                // Keep the original deployed working directory for local OpenTofu backends so a
                // relative `backend.config.path` resolves to the exact same state file that
                // `provision` used. When application files are also synthesized, persist
                // `DESTROY_SYNTHESIZED_MARKER` first so retries and subsequent deploys never read
                // them as deployment history.
                if infra_only {
                    render::write_target_scoped(&dir, &ctx, t, render::RenderScope::Infra)?;
                } else {
                    render::mark_destroy_synthesized(&dir)?;
                    render::write_target_dir(&dir, &render::render_target(&ctx, t)?)?;
                }
            } else {
                let staged = destroy_stage.0.join(&t.name);
                if infra_only {
                    render::write_target_scoped(&staged, &ctx, t, render::RenderScope::Infra)?;
                } else {
                    render::write_target_dir(&staged, &render::render_target(&ctx, t)?)?;
                }
                tc.dir = staged;
            }
        } else if stale {
            rendered_here.push(t.name.clone());
            render::mark_destroy_synthesized(&dir)?;
            render::write_target_dir(&dir, &render::render_target(&ctx, t)?)?;
        } else {
            if render::is_destroy_synthesized(&dir) {
                rendered_here.push(t.name.clone());
            }
            if !infra_only && !render::has_application_render(&dir) {
                if !rendered_here.iter().any(|n| n == &t.name) {
                    rendered_here.push(t.name.clone());
                }
                render::mark_destroy_synthesized(&dir)?;
                render::write_target_scoped(&dir, &ctx, t, render::RenderScope::App)?;
            }
            if t.managed_infra().is_some() && !render::has_infra_render(&dir) {
                render::write_target_scoped(&dir, &ctx, t, render::RenderScope::Infra)?;
            }
        }
    }
    let names: Vec<String> = tcs.iter().map(|t| t.target.name.clone()).collect();
    let mut run = RunRecord::new(&run_id, "destroy", &stack, &env, &p.lock.digest());
    // Journaled before anything is removed (see cmd_deploy).
    dl.consume_recovered();
    state::append_history(&p.state, &stack, &env, &state::history_entry(&run, &names))?;
    let DestroyOutcome {
        actions,
        infra,
        vm_host_ids: observed_vm_host_ids,
        kept_k8s_secrets,
        kept_k8s_data,
    } = destroy_targets(
        &ex,
        &run,
        &tcs,
        delete_data,
        allow_protected,
        retire_vm_host,
        accept_vm_host_id,
        &rendered_here,
    );
    let failed = actions.iter().filter(|a| a["status"] == "failed").count();
    let ok = actions.len() - failed;
    let exit = if failed == 0 {
        Exit::Success
    } else if ok > 0 {
        Exit::Partial
    } else {
        Exit::Failure
    };
    run.status = if failed == 0 {
        "succeeded"
    } else if ok > 0 {
        "partial"
    } else {
        "failed"
    }
    .into();
    run.finished_at = Some(Utc::now().rfc3339());
    // Which infrastructure this destroy removed (and whether tofu apply of the destroy plan
    // succeeded even if post-apply state verification failed), also when partial or failed.
    run.steps = infra
        .into_iter()
        .map(|(target, action, status, identity)| state::StepRecord {
            id: format!("{target}/{action}"),
            target,
            action: action.into(),
            status,
            attempts: 1,
            started_at: None,
            finished_at: None,
            message: None,
            code: None,
            identity,
            exit: None,
        })
        .collect();
    state::append_history(&p.state, &stack, &env, &state::history_entry(&run, &names))?;
    // A target this destroy removed without a failure no longer runs what its deployed render
    // holds: the render goes, so a later destroy, status, drift or diff never takes it for a
    // running deployment (a whole-environment destroy would otherwise refuse it as a target the
    // stack no longer has, BST-5206). Its record goes with `--delete-data`; without it the
    // record stays, marked as describing the data this destroy kept, which a later
    // `destroy --delete-data` finds through it.
    for tc in &tcs {
        let name = tc.target.name.as_str();
        if actions
            .iter()
            .any(|a| a["target"] == name && a["status"] == "failed")
        {
            continue;
        }
        let k8s_external_nexus_db_survived = delete_data
            && tc.target.kind == TargetType::Kubernetes
            && !kept_k8s_data.contains(name)
            && state::DeploymentRecord::load(&p.state, &stack, &env, name)?
                .and_then(|r| r.kubernetes)
                .is_some_and(|k| {
                    k.external_nexus_key_fingerprint.is_some()
                        && k.all_nexus_storages()
                            .iter()
                            .any(|s| s == "referenced" || s == "unknown-legacy")
                });
        let non_k8s_nexus_data_survived = delete_data
            && tc.target.kind != TargetType::Kubernetes
            && state::DeploymentRecord::load(&p.state, &stack, &env, name)?
                .is_some_and(|r| r.retains_nexus_key_after_delete_data());
        let data_survived_delete = delete_data
            && (kept_k8s_data.contains(name)
                || k8s_external_nexus_db_survived
                || non_k8s_nexus_data_survived);
        if delete_data && !data_survived_delete {
            let f = p.state.deployment_record_file(&stack, &env, name);
            match std::fs::remove_file(&f) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(BastionError::io(f.display(), e)),
            }
        } else {
            record_kept_data(
                &ex,
                &p,
                &run,
                tc,
                rendered_here.iter().any(|n| n == name),
                retire_vm_host,
                observed_vm_host_ids.get(name),
                kept_k8s_secrets.get(name),
                non_k8s_nexus_data_survived,
                k8s_external_nexus_db_survived,
            )?;
        }
        if delete_data && tc.target.kind == TargetType::Compose {
            // Remove `.bastion/secrets/<stack>/<env>/nexus.env` once no sibling Compose target in
            // this environment still needs it (i.e. holds a Nexus key/storage binding, a deployed
            // Compose render enabling the `nexus` profile, or unreadable state/render files).
            // Referenced external DBs stay protected via the retained
            // `DeploymentRecord.nexusKeyFingerprint`.
            // Enumerate all sibling Compose targets in this environment — BOTH targets named in the
            // current stack AND any deployed siblings (records under `deployments/<stack>/<env>/`
            // or preserved renders under `deployed/<stack>/<env>/`) that were removed from
            // `ferrum-stack.yaml` before a targeted destroy.
            let mut compose_siblings: std::collections::BTreeSet<String> = p
                .eff
                .env
                .targets
                .iter()
                .filter(|other| other.kind == TargetType::Compose && other.name != name)
                .map(|other| other.name.clone())
                .collect();
            let mut sibling_scan_error = false;
            let dep_records_dir = p.state.deployments_dir(&stack, &env);
            match std::fs::read_dir(&dep_records_dir) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(e) => {
                                let path = e.path();
                                if path.extension().and_then(|s| s.to_str()) == Some("json")
                                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                                    && stem != name
                                {
                                    match state::DeploymentRecord::load(
                                        &p.state, &stack, &env, stem,
                                    ) {
                                        Ok(Some(r)) => {
                                            if r.identity
                                                .get("composeProject")
                                                .and_then(Value::as_str)
                                                .is_some()
                                            {
                                                compose_siblings.insert(stem.to_string());
                                            }
                                        }
                                        Ok(None) => {}
                                        Err(_) => sibling_scan_error = true,
                                    }
                                }
                            }
                            Err(_) => sibling_scan_error = true,
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => sibling_scan_error = true,
            }
            match std::fs::read_dir(&root) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(e) => {
                                let path = e.path();
                                if path.is_dir()
                                    && let Some(dir_name) =
                                        path.file_name().and_then(|s| s.to_str())
                                    && dir_name != name
                                {
                                    let is_compose_dir = render::recorded_identity(&path)
                                        .and_then(|id| {
                                            id.get("composeProject")
                                                .and_then(Value::as_str)
                                                .map(str::to_string)
                                        })
                                        .is_some()
                                        || path.join(render::compose::ENV_FILE).is_file()
                                        || path.join("compose.yaml").is_file();
                                    if is_compose_dir {
                                        compose_siblings.insert(dir_name.to_string());
                                    }
                                }
                            }
                            Err(_) => sibling_scan_error = true,
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => sibling_scan_error = true,
            }
            let other_compose_needs_nexus_env = sibling_scan_error
                || compose_siblings.iter().any(|other_name| {
                    let check_deployed_render = || {
                        let dep_dir = root.join(other_name);
                        if !dep_dir.exists() {
                            return false;
                        }
                        let env_file = dep_dir.join(render::compose::ENV_FILE);
                        match std::fs::read_to_string(&env_file) {
                            Ok(text) => text.lines().any(|l| {
                                l.strip_prefix("COMPOSE_PROFILES=").is_some_and(|v| {
                                    v.trim_matches(|c| c == '"' || c == '\'')
                                        .split(',')
                                        .any(|p| p.trim() == "nexus")
                                })
                            }),
                            Err(_) => true,
                        }
                    };
                    match state::DeploymentRecord::load(&p.state, &stack, &env, other_name) {
                        Err(_) => true,
                        Ok(None) => check_deployed_render(),
                        Ok(Some(r)) => {
                            if r.nexus_key_fingerprint.is_some() || !r.nexus_storages.is_empty() {
                                return true;
                            }
                            check_deployed_render()
                        }
                    }
                });
            if !other_compose_needs_nexus_env {
                let nexus_env = render::compose::secrets_dir(ex.ctx).join("nexus.env");
                match std::fs::remove_file(&nexus_env) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(BastionError::io(nexus_env.display(), e)),
                }
            }
        }
        remove_deployed_render(&root.join(name))?;
        remove_deployed_render(&p.state.baseline_dir(&stack, &env).join(name))?;
        if tc.dir != root.join(name) {
            remove_deployed_render(&tc.dir)?;
        }
    }
    if failed == 0 && s.g().targets.is_empty() {
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(p.state.baseline_dir(&stack, &env));
    }
    // An environment none of whose targets keeps a render.
    let _ = std::fs::remove_dir(&root);
    let _ = std::fs::remove_dir(p.state.baseline_dir(&stack, &env));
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

/// After a destroy without `--delete-data` removed the application of `tc`: its record stays,
/// marked as the data this destroy kept, so the later `destroy --delete-data` that removes the
/// data still finds what held it (the releases of the PersistentVolumeClaims, a namespace
/// Bastion created), whatever the stack names by then. What the deployed render (about to go)
/// installs is added to it, and so is the cluster when the record names none and it can be
/// read. A target without a record (a state directory written before attempts were recorded)
/// gets one from its deployed render, which is what the failed attempt deployed; unless this
/// destroy rendered the target itself (nothing was deployed from this state directory).
#[allow(clippy::too_many_arguments)]
fn record_kept_data(
    ex: &Executor,
    p: &Prepared,
    run: &RunRecord,
    tc: &TargetCtx,
    rendered_here: bool,
    retire_vm_host: &[String],
    observed_vm_host_ids: Option<&BTreeMap<String, String>>,
    kept_k8s_secrets: Option<&std::collections::BTreeSet<String>>,
    delete_data_non_k8s: bool,
    delete_data_k8s_external_nexus: bool,
) -> Result<()> {
    let t = &tc.target;
    let (stack, env) = (run.stack.as_str(), run.environment.as_str());
    let previous = state::DeploymentRecord::load(&p.state, stack, env, &t.name)?;
    if previous.is_none() && rendered_here {
        return Ok(());
    }
    // The cluster, unless the record names it (checked before anything was removed).
    let named = previous
        .as_ref()
        .and_then(|r| r.kubernetes.as_ref())
        .is_some_and(|k| k.cluster_uid.is_some());
    let cluster = (tc.layout.is_some() && !named)
        .then(|| read_cluster_uid(ex, tc, false).ok())
        .flatten();
    // What the preserved deployed render installs (values/*.yaml, README.md, manifests/),
    // merged with the current layout: covers legacy state directories written before
    // per-attempt records when the stack changed before destroy.
    let from_render = |cluster_uid: Option<String>,
                       earlier: Option<&state::KubernetesRecord>|
     -> Result<Option<state::KubernetesRecord>> {
        let Some(l) = &tc.layout else {
            return Ok(None);
        };
        // Destroy never deploys the current stack layout: never promote an undeployed stack edit
        // into Nexus storage history.
        let mut k = kubernetes_record(ex, tc, cluster_uid, false)?.unwrap_or_default();
        let inv = if rendered_here {
            None
        } else {
            render::kubernetes::deployed_inventory(&tc.dir, &l.namespace)?
        };
        if let Some(mut inv) = inv {
            // Do not let a render-inferred `unknown-legacy` downgrade a modern
            // DeploymentRecord's explicit Nexus storage mode(s) or inject storage into a pending
            // first-time attempt whose render came from that unexecuted attempt.
            if let Some(earlier) = earlier
                && (!earlier.all_nexus_storages().is_empty() || earlier.nexus_storage_pending)
            {
                inv.nexus_storage = earlier.nexus_storage.clone();
                inv.nexus_storages = earlier.nexus_storages.clone();
                inv.nexus_storage_pending = earlier.nexus_storage_pending;
            }
            k.keep(&inv);
        }
        Ok(Some(k))
    };
    let mut record = match previous {
        Some(mut r) => {
            // What the deployed render installs: the record of a deployment never removes what
            // a later, failed attempt in the same place added.
            if !rendered_here
                && let Some(mut k) = from_render(cluster.clone(), r.kubernetes.as_ref())?
            {
                if let Some(earlier) = &r.kubernetes {
                    k.keep(earlier);
                }
                r.kubernetes = Some(k);
            } else if let Some(uid) = cluster {
                // Even when destroy reconstructed the render (for example a repeated
                // data-keeping destroy), keep the existing inventory and bind the newly read
                // cluster uid.
                match r.kubernetes.as_mut() {
                    Some(k) if k.cluster_uid.is_none() => k.cluster_uid = Some(uid),
                    None => {
                        r.kubernetes = Some(state::KubernetesRecord {
                            cluster_uid: Some(uid),
                            ..Default::default()
                        });
                    }
                    _ => {}
                }
            }
            r
        }
        None => {
            let identity =
                render::recorded_identity(&tc.dir).unwrap_or_else(|| render::identity(&p.eff, t));
            let mut r = state::DeploymentRecord::new(run, &t.name, identity);
            r.kubernetes = from_render(cluster, None)?;
            r
        }
    };
    if let Some(k) = record.kubernetes.as_mut() {
        if delete_data_k8s_external_nexus {
            // All cluster workloads/Secrets/PVCs were removed by `--delete-data` and only the
            // referenced external Nexus database survives: clear destroyed cluster inventory while
            // retaining `external_nexus_key_fingerprint`, `nexus_storages`, and `cluster_uid`.
            k.helm_releases.clear();
            k.secrets.clear();
            k.secret_keys.clear();
            k.secret_fingerprints
                .retain(|key, _| key == crate::secretplan::NEXUS_SECRET_KEY);
            k.manifest_objects.clear();
            k.config_map = false;
            k.postgres_pvc_uid = None;
        } else {
            // Data-keeping Kubernetes destroy intentionally deletes non-data owned Secrets while
            // preserving data-coupled Secrets (such as `ferrum-nexus-credentials`,
            // `ferrum-postgres-credentials`, or fallback managed-DB URL Secrets when the primary
            // Postgres Secret is absent). Trim `secret_keys` to exactly the Secrets preserved so
            // redeploy without local `.bastion/secrets/` recovers them cleanly without falsely
            // refusing intentionally deleted non-data Secrets.
            if let Some(kept) = kept_k8s_secrets {
                k.secret_keys.retain(|name, _| kept.contains(name));
            } else {
                k.secret_keys.retain(|name, _| {
                    name == "ferrum-nexus-credentials" || name == "ferrum-postgres-credentials"
                });
            }
        }
    }
    if delete_data_non_k8s {
        // Local VM hosts / Compose volumes were removed by `--delete-data`, and only external
        // referenced Nexus database data survives: clear destroyed host/volume bindings while
        // preserving `nexus_key_fingerprint` and `nexus_storages`.
        record.vm_hosts.clear();
        record.vm_host_ids.clear();
        if t.kind == TargetType::Vm {
            record.vm_verified_host_ids = Some(BTreeMap::new());
        } else {
            record.vm_verified_host_ids = None;
        }
        record.vm_hosts_retired = false;
        record.compose_postgres_created = false;
    } else {
        // Materialize `vm_verified_host_ids` BEFORE clearing `pending_run` or inserting newly
        // observed host IDs, so a pre-field legacy record with a failed deploy can never turn its
        // observed IDs into verified legacy adoption grants after destroy clears `pending_run`.
        if t.kind == TargetType::Vm {
            let mut verified = record.resolved_vm_verified_host_ids();
            for h in retire_vm_host {
                verified.remove(h);
            }
            record.vm_verified_host_ids = Some(verified);
        }
        if !retire_vm_host.is_empty() {
            let had_hosts = !record.vm_hosts.is_empty();
            record.vm_hosts.retain(|h| !retire_vm_host.contains(h));
            for h in retire_vm_host {
                record.vm_host_ids.remove(h);
            }
            if had_hosts && record.vm_hosts.is_empty() {
                record.vm_hosts_retired = true;
            }
        }
        if let Some(observed) = observed_vm_host_ids {
            for (h, id) in observed {
                if !retire_vm_host.contains(h) {
                    record.vm_host_ids.insert(h.clone(), id.clone());
                }
            }
        }
    }
    record.data_kept_by = Some(run.run_id.clone());
    // The baseline describes what is gone; removing it is still to come.
    record.baseline_digest = None;
    // What a failed attempt created went with this destroy, apart from the data it keeps.
    record.pending_run = None;
    record.nexus_attempted = Some(false);
    record.nexus_unresolved = false;
    record.vm_nexus_hosts.clear();
    record.save(&p.state)
}

/// Remove the deployed render of a destroyed target (absent already: nothing to do).
fn remove_deployed_render(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(BastionError::io(dir.display(), e)),
    }
}

/// `key=value` pairs of a recorded or current target identity.
fn show_identity(v: &Value) -> String {
    match v.as_object() {
        Some(m) if !m.is_empty() => m
            .iter()
            .map(|(k, x)| match x.as_str() {
                Some(s) => format!("{k}={s}"),
                None => format!("{k}={x}"),
            })
            .collect::<Vec<_>>()
            .join(", "),
        _ => "nothing recorded".into(),
    }
}

/// Before a destroy asks for confirmation or removes anything: it acts on what the stack names
/// now, so each selected target with a deployed render must have been deployed with the same
/// identity (the Compose project, kube context and namespace, ...), and a destroy of the whole
/// environment must not leave out a target the stack no longer has (its render would be
/// removed and its deployment left running). Both are BST-5206. Otherwise a destroy would
/// report success while the real deployment keeps running.
fn check_destroy_identity(s: &Session, p: &Prepared) -> Result<()> {
    let ctx = p.ctx();
    let (stack, env) = (ctx.stack(), ctx.env());
    let root = p.state.deployed_dir(stack, env);
    let selected = s.selected(&p.eff);
    for t in &selected {
        let dir = root.join(&t.name);
        let record_file = p.state.deployment_record_file(stack, env, &t.name);
        let current = render::identity(&p.eff, t);
        // The record of what may run there; without one (a state directory written before
        // attempts were recorded), the render of the last attempt.
        let (recorded, source) = match state::DeploymentRecord::load(&p.state, stack, env, &t.name)?
        {
            Some(r) => {
                let source = match &r.data_kept_by {
                    Some(d) => format!("the record of the data destroy run {d} kept"),
                    None if never_deployed(&r) => format!(
                        "the record of run {}, which set out to deploy it and did not succeed",
                        r.run_id
                    ),
                    None => format!(
                        "the record of its last successful deployment, run {}",
                        r.run_id
                    ),
                };
                (effective_record_identity(&r, &dir), source)
            }
            None if dir.is_dir() => match render::recorded_identity(&dir) {
                Some(i) => (i, "the render of its last deployment attempt".to_string()),
                None => {
                    return Err(BastionError::policy(
                        "BST-5206",
                        format!(
                            "the deployed render of target {} ({}) does not record what it was deployed to; nothing was removed",
                            t.name,
                            dir.join(render::MANIFEST_FILE).display()
                        ),
                    )
                    .with_hint(
                        "it was written by an older ferrum-bastion or by hand: deploy the environment again with this version, which records it, then destroy",
                    ));
                }
            },
            None => continue,
        };
        if identity_differs(&recorded, &current) {
            return Err(BastionError::policy(
                "BST-5206",
                format!(
                    "target {} was deployed to {} but the stack now names {} (what was deployed comes from {source}): destroy would act on the new names and leave that deployment running; nothing was removed",
                    t.name,
                    show_identity(&recorded),
                    show_identity(&current)
                ),
            )
            .with_hint(format!(
                "restore those values in the stack (or check out the stack as it was deployed), run destroy, then change them; if that deployment no longer exists, remove {} and {}",
                record_file.display(),
                dir.display()
            )));
        }
    }
    if s.g().targets.is_empty() {
        let names: Vec<&str> = selected.iter().map(|t| t.name.as_str()).collect();
        let mut gone: Vec<String> = state::recorded_targets(&p.state, stack, env)?;
        if root.is_dir() {
            gone.extend(
                std::fs::read_dir(&root)
                    .map_err(|e| BastionError::io(root.display(), e))?
                    .filter_map(|e| e.ok())
                    .filter(|e| e.path().join(render::MANIFEST_FILE).is_file())
                    .map(|e| e.file_name().to_string_lossy().to_string()),
            );
        }
        gone.retain(|n| !names.contains(&n.as_str()));
        gone.sort();
        gone.dedup();
        if !gone.is_empty() {
            return Err(BastionError::policy(
                "BST-5206",
                format!(
                    "{stack}/{env} has a deployment (or data a destroy kept) of {} that the stack no longer has: destroying the environment would leave it with nothing that tracks it; nothing was removed",
                    gone.join(", ")
                ),
            )
            .with_hint(format!(
                "destroy them first with the stack as it was deployed (with --delete-data to remove kept data), or pass --target for the targets the stack still has; if they no longer exist, remove their records under {} and their directories under {}",
                p.state.deployments_dir(stack, env).display(),
                root.display()
            )));
        }
    }
    check_compose_project_collisions(s, p)?;
    Ok(())
}

/// Something must have been deployed from this state directory for a destroy to report
/// anything but failure: a deployed render or a deployment record (data an earlier destroy
/// kept included) of a selected target, or a deployment (`deploy`, `apply` or `provision`,
/// succeeded or partial) in the history (BST-7002, nothing removed).
/// Managed infrastructure in a remote state backend is the exception: it is destroyed from any
/// state directory (a fresh CI runner tearing down what another one provisioned), because the
/// destroy plan's owner check (BST-5204, BST-5205) establishes that the state is this stack
/// environment's before anything goes. A selection that mixes such targets with others still
/// fails when nothing was deployed from here, naming the others.
fn check_something_deployed(s: &Session, p: &Prepared) -> Result<()> {
    let ctx = p.ctx();
    let (stack, env) = (ctx.stack(), ctx.env());
    let root = p.state.deployed_dir(stack, env);
    let selected = s.selected(&p.eff);
    let recorded = state::recorded_targets(&p.state, stack, env)?;
    if !selected
        .iter()
        .any(|t| root.join(&t.name).is_dir() || recorded.contains(&t.name))
    {
        let deployed = state::read_history(&p.state, stack, env)?.iter().any(|e| {
            matches!(
                e.get("command").and_then(Value::as_str),
                Some("deploy") | Some("apply") | Some("provision")
            ) && matches!(
                e.get("status").and_then(Value::as_str),
                Some("succeeded") | Some("partial") | Some(state::RUN_STARTED)
            )
        });
        let (remote, others): (Vec<&Target>, Vec<&Target>) = selected
            .iter()
            .copied()
            .partition(|t| t.managed_infra().is_some_and(render::infra::remote_backend));
        let names = |ts: &[&Target], sep: &str| {
            ts.iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>()
                .join(sep)
        };
        if !deployed && others.is_empty() {
            return Ok(());
        }
        if !deployed && !remote.is_empty() {
            return Err(BastionError::failure(
                "BST-7002",
                format!(
                    "nothing has been deployed for {stack}/{env} from this state directory ({} holds no deployed render, and the history records no deployment), and {} has no managed infrastructure in a remote state that destroy could check: nothing was removed",
                    root.display(),
                    names(&others, ", ")
                ),
            )
            .with_hint(format!(
                "pass --target {} to destroy the managed infrastructure in its remote state (its owner is checked from the destroy plan); destroy the others from the state directory that deployed them",
                names(&remote, " --target ")
            )));
        }
        if !deployed {
            return Err(BastionError::failure(
                "BST-7002",
                format!(
                    "nothing has been deployed for {stack}/{env} from this state directory ({} holds no deployed render of {}, and the history records no deployment): nothing was removed",
                    root.display(),
                    selected
                        .iter()
                        .map(|t| t.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
            .with_hint(
                "if it was deployed under another stack or environment name, or with another --state-dir, destroy it with those",
            ));
        }
    }
    Ok(())
}

/// Outcome of one infrastructure destroy step: `(target, action, status, optional infra identity)`.
pub type InfraStepOutcome = (String, &'static str, StepStatus, Option<Value>);
/// Observed VM machine identities (`target -> host -> host_id`) captured by successful `remove.yml` runs.
pub type ObservedVmHostIds = BTreeMap<String, BTreeMap<String, String>>;
/// Owned Kubernetes Secrets intentionally preserved per target during teardown.
pub type KeptK8sSecrets = BTreeMap<String, std::collections::BTreeSet<String>>;

/// Aggregated result of [`destroy_targets`].
pub struct DestroyOutcome {
    pub actions: Vec<Value>,
    pub infra: Vec<InfraStepOutcome>,
    pub vm_host_ids: ObservedVmHostIds,
    pub kept_k8s_secrets: KeptK8sSecrets,
    /// Kubernetes targets where persistent data or data-coupled credentials survived
    /// `--delete-data`, so their `DeploymentRecord` (including `secretFingerprints` and Nexus
    /// storage history) must remain on disk until the data is actually gone.
    pub kept_k8s_data: std::collections::BTreeSet<String>,
}

/// Destroy actions of one run (`status`: done, failed or skipped).
struct Actions<'a> {
    ex: &'a Executor<'a>,
    list: Vec<Value>,
    /// Outcome of each target's infrastructure destroy steps (`<target>/infra-destroy-apply`
    /// and `<target>/infra-destroy` in the history, which [`state::infra_applied`] and
    /// [`state::infra_destroy_applied`] read).
    infra: Vec<InfraStepOutcome>,
    /// What the application teardown of each target left in place although it is still there
    /// (not Bastion's, or its ownership or origin unreadable, or surviving unowned PVCs):
    /// (target, what). Deleting the namespace would delete it, and it may still run on, or use,
    /// the target's managed infrastructure (BST-5309).
    kept: Vec<(String, String)>,
    /// Objects kept intentionally in the namespace on `--delete-data` (specifically
    /// `ferrum-nexus-credentials` and `ferrum-nexus-key-marker` for a referenced external Nexus
    /// database): these protect the namespace from deletion without falsely blocking managed
    /// database blueprint teardown with BST-5309.
    kept_ns_only: Vec<(String, String)>,
    /// Machine identities (`host_id`) observed during successful VM `remove.yml` runs per target,
    /// retained by `record_kept_data` so an accepted replacement VM keeps its new binding when
    /// data stays.
    vm_host_ids: ObservedVmHostIds,
    /// Owned Kubernetes Secret names intentionally preserved per target (for `record_kept_data`).
    kept_k8s_secrets: KeptK8sSecrets,
    /// Kubernetes targets where data or data-coupled credentials survived `--delete-data`.
    kept_k8s_data: std::collections::BTreeSet<String>,
}

impl Actions<'_> {
    fn act(&mut self, target: &str, action: String, r: Result<()>) {
        let (status, detail) = match r {
            Ok(()) => ("done", String::new()),
            Err(e) => ("failed", self.ex.redactor.redact(&e.to_string())),
        };
        self.list
            .push(json!({"target": target, "action": action, "status": status, "detail": detail}));
    }

    /// A resource Bastion does not own (or that is not there): left in place.
    fn skip(&mut self, target: &str, action: String, detail: String) {
        self.list.push(
            json!({"target": target, "action": action, "status": "skipped", "detail": detail}),
        );
    }

    /// Record `what` as left in place by the application teardown of `target` (blocks both
    /// namespace deletion and managed-infrastructure teardown).
    fn keep(&mut self, target: &str, what: String) {
        self.kept.push((target.to_string(), what));
    }

    /// Record `what` as intentionally preserved in the namespace on `--delete-data` (blocks
    /// namespace deletion only, not managed-infrastructure teardown).
    fn keep_namespace_only(&mut self, target: &str, what: String) {
        self.kept_ns_only.push((target.to_string(), what));
    }

    /// What the application teardown of `target` left in place ([`Actions::keep`]).
    fn kept(&self, target: &str) -> Vec<String> {
        self.kept
            .iter()
            .filter(|(t, _)| t == target)
            .map(|(_, w)| w.clone())
            .collect()
    }

    /// Everything left in `target`'s namespace (both [`Actions::keep`] and
    /// [`Actions::keep_namespace_only`]) that must stop `destroy_namespace`.
    fn kept_for_namespace(&self, target: &str) -> Vec<String> {
        self.kept
            .iter()
            .chain(self.kept_ns_only.iter())
            .filter(|(t, _)| t == target)
            .map(|(_, w)| w.clone())
            .collect()
    }

    /// How many actions of `target` failed so far.
    fn failed(&self, target: &str) -> usize {
        self.list
            .iter()
            .filter(|a| a["target"] == target && a["status"] == "failed")
            .count()
    }

    /// A failed infrastructure destroy of `target`.
    fn infra_failed(&mut self, target: &str, action: String, e: BastionError) {
        self.infra.push((
            target.to_string(),
            "infra-destroy",
            StepStatus::Failed,
            None,
        ));
        self.act(target, action, Err(e));
    }

    /// Run `spec` as an action; whether it succeeded.
    fn run(&mut self, target: &str, spec: &CommandSpec) -> bool {
        let r = self.ex.run_for_status(spec.clone());
        let ok = r.is_ok();
        self.act(target, spec.display(), r);
        ok
    }
}

/// Whether a target has only provisioned infrastructure and no deployed application (and no
/// kept application data): requires both the record's `infra_only` flag and the absence of an
/// application render on disk, so a live application render is never skipped on destroy.
fn is_infra_only(rec: Option<&state::DeploymentRecord>, dir: &Path) -> bool {
    rec.is_some_and(|r| r.infra_only && r.data_kept_by.is_none())
        && !render::has_application_render(dir)
}

/// BST-5210 for `destroy`: before rendering or removing anything, resolve each selected
/// Kubernetes target whose namespace can collide with another selected target or ANY sibling
/// target that has deployment evidence in the same namespace (record with or without
/// `clusterUid`, or legacy deployed render). Missing sibling UIDs are probed from the sibling's
/// kube context; if a same-namespace sibling exists and either cluster's UID cannot be resolved,
/// destroy fails closed with BST-5210 rather than risking removal of the sibling's releases.
fn check_destroy_shared_namespaces(p: &Prepared, ex: &Executor, tcs: &[TargetCtx]) -> Result<()> {
    let (stack, env) = (p.eff.stack(), p.eff.env.name.as_str());
    let root = p.state.deployed_dir(stack, env);
    let mut k8s_tcs: Vec<&TargetCtx> = Vec::new();
    for tc in tcs {
        if tc.layout.is_none() {
            continue;
        }
        let rec = state::DeploymentRecord::load(&p.state, stack, env, &tc.target.name)?;
        if is_infra_only(rec.as_ref(), &tc.dir) {
            continue;
        }
        k8s_tcs.push(tc);
    }
    if k8s_tcs.is_empty() {
        return Ok(());
    }
    let selected_names: Vec<&str> = k8s_tcs.iter().map(|tc| tc.target.name.as_str()).collect();
    // Gather every sibling target of this environment with deployment evidence (record or
    // legacy deployed render) that names a Kubernetes namespace: (name, context, ns, uid).
    let mut sibling_names: Vec<String> = state::recorded_targets(&p.state, stack, env)?;
    if root.is_dir() {
        for e in std::fs::read_dir(&root)
            .map_err(|e| BastionError::io(root.display(), e))?
            .flatten()
        {
            if e.path().join(render::MANIFEST_FILE).is_file() {
                let n = e.file_name().to_string_lossy().to_string();
                if !sibling_names.contains(&n) {
                    sibling_names.push(n);
                }
            }
        }
    }
    let mut siblings: Vec<(String, String, String, Option<String>)> = Vec::new();
    for name in sibling_names {
        if selected_names.contains(&name.as_str()) {
            continue;
        }
        let dir = root.join(&name);
        let rec = state::DeploymentRecord::load(&p.state, stack, env, &name)?;
        if is_infra_only(rec.as_ref(), &dir) {
            continue;
        }
        let id = match &rec {
            Some(r) => effective_record_identity(r, &dir),
            None => match render::recorded_identity(&dir) {
                Some(i) => i,
                None => continue,
            },
        };
        let Some(ns) = id.get("namespace").and_then(Value::as_str) else {
            continue;
        };
        let ctx_name = id
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let uid = rec
            .as_ref()
            .and_then(|r| r.kubernetes.as_ref())
            .and_then(|k| k.cluster_uid.clone());
        siblings.push((name, ctx_name, ns.to_string(), uid));
    }

    // Probe UIDs for selected targets that share a namespace with another selected target or with
    // an unselected sibling. Unselected siblings are cleared as distinct ONLY by their recorded
    // deployment-time `clusterUid` (a live probe of a sibling's context could have been repointed
    // to another cluster while its workloads remain on the original cluster).
    let mut selected_uids: BTreeMap<String, std::result::Result<String, String>> = BTreeMap::new();
    for tc in &k8s_tcs {
        let Some(l) = &tc.layout else {
            continue;
        };
        let shares_selected = k8s_tcs.iter().any(|o| {
            o.target.name != tc.target.name
                && o.layout
                    .as_ref()
                    .is_some_and(|ol| ol.namespace == l.namespace)
        });
        let shares_sibling = siblings.iter().any(|(_, _, sns, _)| sns == &l.namespace);
        if !shares_selected && !shares_sibling {
            continue;
        }
        selected_uids.insert(tc.target.name.clone(), read_cluster_uid(ex, tc, false));
    }
    if selected_uids.is_empty() {
        return Ok(());
    }

    // 1. Selected vs selected: refuse when both cluster UIDs are readable and equal. When either
    //    UID cannot be read (namespace-scoped RBAC), allow the run because both targets are
    //    selected for destruction in this run.
    // 2. Selected vs unselected sibling: fail closed unless the selected target's live UID AND
    //    the sibling's deployment-time recorded `clusterUid` are both known and distinct.
    for (i, tc_a) in k8s_tcs.iter().enumerate() {
        let Some(la) = &tc_a.layout else {
            continue;
        };
        let Some(res_a) = selected_uids.get(&tc_a.target.name) else {
            continue;
        };
        for tc_b in k8s_tcs.iter().skip(i + 1) {
            let Some(lb) = &tc_b.layout else {
                continue;
            };
            if lb.namespace != la.namespace {
                continue;
            }
            let res_b = selected_uids.get(&tc_b.target.name);
            if let (Ok(ua), Some(Ok(ub))) = (res_a, res_b)
                && ua == ub
            {
                return Err(BastionError::policy(
                    "BST-5210",
                    format!(
                        "targets {} (kube context {}) and {} (kube context {}) reach the same namespace {} of the same cluster (its kube-system namespace has uid {ua}): a destroy of either would remove the other's releases; nothing was removed",
                        tc_a.target.name, la.context, tc_b.target.name, lb.context, la.namespace
                    ),
                ));
            }
        }
        for (sname, sctx, sns, suid) in &siblings {
            if sns != &la.namespace {
                continue;
            }
            match (res_a, suid) {
                (Ok(ua), Some(ub)) if ua != ub => {}
                (Ok(ua), Some(_)) => {
                    return Err(BastionError::policy(
                        "BST-5210",
                        format!(
                            "targets {} (kube context {}) and {sname} (kube context {sctx}) reach the same namespace {} of the same cluster (its kube-system namespace has uid {ua}): destroying {} would remove {sname}'s releases and claims; nothing was removed",
                            tc_a.target.name, la.context, la.namespace, tc_a.target.name
                        ),
                    )
                    .with_hint(format!(
                        "give each target its own namespace (or cluster), or destroy {sname} instead; if {sname} no longer runs there, remove its record {}",
                        p.state.deployment_record_file(stack, env, sname).display()
                    )));
                }
                (_, None) => {
                    return Err(BastionError::policy(
                        "BST-5210",
                        format!(
                            "target {} (kube context {}) uses namespace {}, which unselected sibling {sname} (kube context {sctx}) also has deployment evidence for without a recorded cluster uid: refusing targeted destroy so {sname}'s releases and claims are not removed; nothing was removed",
                            tc_a.target.name, la.context, la.namespace
                        ),
                    )
                    .with_hint(format!(
                        "destroy both targets together (--target {} --target {sname}, or omit --target to destroy the whole environment), or redeploy {sname} with get on namespace kube-system to bind its cluster; if {sname} no longer runs there, remove {}",
                        tc_a.target.name,
                        p.state.deployment_record_file(stack, env, sname).display()
                    )));
                }
                (Err(_), Some(_)) => {
                    return Err(BastionError::policy(
                        "BST-5210",
                        format!(
                            "target {} (kube context {}) uses namespace {}, which unselected sibling {sname} (kube context {sctx}) also uses, and {}'s cluster uid cannot be read: refusing targeted destroy so {sname}'s releases and claims are not removed; nothing was removed",
                            tc_a.target.name, la.context, la.namespace, tc_a.target.name
                        ),
                    )
                    .with_hint(format!(
                        "grant get on namespace kube-system for {}, or destroy both targets together (--target {} --target {sname}, or omit --target)",
                        la.context, tc_a.target.name
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Destroy actions per target, in reverse rollout order. Only managed resources are touched.
/// Remove managed resources of `tcs`. The caller has already obtained the environment
/// confirmation (and `--allow-protected` for protected environments); those decisions are
/// forwarded to the VM remove playbook as its explicit confirmation variables.
/// Persist a backfilled non-Kubernetes Nexus key fingerprint and storage mode into
/// `DeploymentRecord` (creating a record from preserved render identity when a legacy render-only
/// deployment has none). Never overwrites an existing fingerprint on disagreement. When
/// `replace_preflight_unknown` is true and `storage != "unknown-legacy"`, removes an earlier
/// preflight-inferred `"unknown-legacy"` entry once `remove.yml` reports an authoritative driver.
fn backfill_non_k8s_nexus_binding(
    ex: &Executor,
    run: &RunRecord,
    tc: &TargetCtx,
    fp: String,
    storage: &str,
    replace_preflight_unknown: bool,
) -> Result<()> {
    let mut rec = match state::DeploymentRecord::load(
        ex.ctx.state,
        ex.ctx.stack(),
        ex.ctx.env(),
        &tc.target.name,
    )? {
        Some(r) => r,
        None => {
            let identity = render::recorded_identity(&tc.dir)
                .unwrap_or_else(|| render::identity(ex.ctx.eff, &tc.target));
            state::DeploymentRecord::new(run, &tc.target.name, identity)
        }
    };
    if replace_preflight_unknown && storage != "unknown-legacy" {
        rec.nexus_storages.retain(|s| s != "unknown-legacy");
    }
    // On a marker-only removal (e.g. second destroy after an earlier data-keeping destroy already
    // deleted `ferrum-nexus.env`), `storage` is `"unknown-legacy"`. Never pollute an already-known
    // deployed storage history (such as `["sqlite"]`) with `"unknown-legacy"`.
    let storage_to_add = if storage == "unknown-legacy" && !rec.nexus_storages.is_empty() {
        None
    } else {
        Some(storage)
    };
    if let Some(existing_fp) = rec.nexus_key_fingerprint.as_deref()
        && existing_fp != fp
    {
        if let Some(st) = storage_to_add {
            rec.add_nexus_storage(st);
        }
        return rec.save(ex.ctx.state);
    }
    rec.set_nexus_binding(fp, storage_to_add);
    rec.save(ex.ctx.state)
}

/// Inspect preserved rendered VM `group_vars/all/bastion.yml` or `playbooks/group_vars/all/bastion.yml`
/// for Nexus presence and configured `ferrum_nexus_db_driver`. Returns `(has_nexus_vars, driver)`.
fn read_vm_rendered_nexus_vars(dir: &Path) -> (bool, Option<String>) {
    for rel in [
        "group_vars/all/bastion.yml",
        "playbooks/group_vars/all/bastion.yml",
    ] {
        let p = dir.join(rel);
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        if let Ok(val) = serde_norway::from_str::<Value>(&text)
            && let Some(map) = val.as_object()
        {
            let driver = map
                .get("ferrum_nexus_db_driver")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let has_nexus = driver.is_some()
                || map.contains_key("ferrum_nexus_image")
                || map.contains_key("ferrum_nexus_public_url");
            if has_nexus {
                return (true, driver);
            }
        }
    }
    (false, None)
}

/// Durably persist a Kubernetes target's captured external/adopted `NEXUS_SECRET_KEY` fingerprint,
/// optional ESO remote mapping, and storage mode into `DeploymentRecord` before teardown deletes
/// the live workload/Secret.
fn backfill_k8s_external_nexus_binding(
    ex: &Executor,
    run: &RunRecord,
    tc: &TargetCtx,
    fp: String,
    eso_ref: Option<state::EsoKeyRef>,
    storage: Option<&str>,
) -> Result<()> {
    let mut rec = match state::DeploymentRecord::load(
        ex.ctx.state,
        ex.ctx.stack(),
        ex.ctx.env(),
        &tc.target.name,
    )? {
        Some(r) => r,
        None => {
            let identity = render::recorded_identity(&tc.dir)
                .unwrap_or_else(|| render::identity(ex.ctx.eff, &tc.target));
            state::DeploymentRecord::new(run, &tc.target.name, identity)
        }
    };
    let k = rec.kubernetes.get_or_insert_with(Default::default);
    if k.cluster_uid.is_none() {
        k.cluster_uid = read_cluster_uid(ex, tc, false).ok();
    }
    if k.external_nexus_key_fingerprint.is_none() {
        k.external_nexus_key_fingerprint = Some(fp);
    }
    if let Some(r) = eso_ref {
        // Populate when absent, or normalize a legacy string ONLY when `stored.matches(&r)`
        // proves an unambiguous match; never overwrite a mismatched or ambiguous legacy mapping
        // with drifted live state.
        match k.external_nexus_eso_ref.as_ref() {
            None => {
                k.external_nexus_eso_ref = Some(state::StoredEsoKeyRef::Structured(r));
            }
            Some(stored @ state::StoredEsoKeyRef::Legacy(_)) if stored.matches(&r) => {
                k.external_nexus_eso_ref = Some(state::StoredEsoKeyRef::Structured(r));
            }
            _ => {}
        }
    }
    if let Some(st) = storage {
        k.add_nexus_storage(st);
        k.nexus_storage_pending = false;
    }
    rec.save(ex.ctx.state)
}

#[allow(clippy::too_many_arguments)]
pub fn destroy_targets(
    ex: &Executor,
    run: &RunRecord,
    tcs: &[TargetCtx],
    delete_data: bool,
    allow_protected: bool,
    retire_vm_host: &[String],
    accept_vm_host_id: &[String],
    rendered_here: &[String],
) -> DestroyOutcome {
    let mut a = Actions {
        ex,
        list: Vec::new(),
        infra: Vec::new(),
        kept: Vec::new(),
        kept_ns_only: Vec::new(),
        vm_host_ids: BTreeMap::new(),
        kept_k8s_secrets: BTreeMap::new(),
        kept_k8s_data: std::collections::BTreeSet::new(),
    };
    for tc in tcs.iter().rev() {
        let t = &tc.target;
        let failed_before = a.failed(&t.name);
        let rec = match state::DeploymentRecord::load(
            ex.ctx.state,
            ex.ctx.stack(),
            ex.ctx.env(),
            &t.name,
        ) {
            Ok(r) => r,
            Err(e) => {
                a.act(
                    &t.name,
                    "read the deployment record: nothing was removed".into(),
                    Err(e),
                );
                continue;
            }
        };
        let infra_only = is_infra_only(rec.as_ref(), &tc.dir);
        if infra_only && !render::vm::blueprint_installed(t) {
            a.skip(
                &t.name,
                "application".into(),
                "not deployed (infrastructure provisioned only)".into(),
            );
        } else if !infra_only {
            match t.kind {
                TargetType::Compose => {
                    // Backfill legacy Compose Nexus key binding from `nexus.env` BEFORE `down` /
                    // cleanup removes credentials, including render-only legacy deployments that
                    // lack a `DeploymentRecord`. When a preserved `bastion.env` exists and proves
                    // this target did not run the `nexus` profile, skip backfill regardless of any
                    // undeployed edit in the current stack (so a sibling target's shared
                    // `nexus.env` is never attached to an Edge-only target).
                    if rec
                        .as_ref()
                        .is_none_or(|r| r.nexus_key_fingerprint.is_none())
                    {
                        let deployed_env = (!rendered_here.iter().any(|n| n == &t.name))
                            .then(|| {
                                std::fs::read_to_string(tc.dir.join(render::compose::ENV_FILE)).ok()
                            })
                            .flatten();
                        let deployed_has_nexus = deployed_env.as_deref().is_some_and(|text| {
                            text.lines().any(|l| {
                                l.strip_prefix("COMPOSE_PROFILES=").is_some_and(|v| {
                                    v.trim_matches(|c| c == '"' || c == '\'')
                                        .split(',')
                                        .any(|p| p.trim() == "nexus")
                                })
                            })
                        });
                        let may_have_nexus = match deployed_env.as_deref() {
                            Some(_) => deployed_has_nexus,
                            None => rec.is_some(),
                        };
                        if may_have_nexus {
                            let nexus_env = render::compose::secrets_dir(ex.ctx).join("nexus.env");
                            // Infer storage strictly from the deployed render (`FERRUM_NEXUS_DB_DRIVER`
                            // and `COMPOSE_PROFILES` in `bastion.env` + `NEXUS_DB_URL` in
                            // `nexus.env`); never fall back to the current (possibly edited)
                            // stack — use `unknown-legacy` when the deployed backend cannot
                            // be proved.
                            let inferred_st = if let Some(text) = deployed_env.as_deref() {
                                let driver = text
                                    .lines()
                                    .find_map(|l| {
                                        l.strip_prefix("FERRUM_NEXUS_DB_DRIVER=")
                                            .or_else(|| l.strip_prefix("NEXUS_DB_DRIVER="))
                                    })
                                    .map(|v| v.trim().trim_matches(|c| c == '"' || c == '\''));
                                let has_pg_profile = text.lines().any(|l| {
                                    l.strip_prefix("COMPOSE_PROFILES=").is_some_and(|v| {
                                        v.trim_matches(|c| c == '"' || c == '\'')
                                            .split(',')
                                            .any(|p| p.trim() == "postgres")
                                    })
                                });
                                match driver {
                                    Some("sqlite") => "sqlite",
                                    Some("postgres") => {
                                        let managed_url = ex
                                            .read_compose_env_key(&nexus_env, "NEXUS_DB_URL")
                                            .ok()
                                            .flatten()
                                            .is_some_and(|u| {
                                                u.expose().contains("@postgres:5432/")
                                            });
                                        if has_pg_profile && managed_url {
                                            "managed-postgres"
                                        } else {
                                            "referenced"
                                        }
                                    }
                                    Some(_) => "referenced",
                                    None => "unknown-legacy",
                                }
                            } else {
                                "unknown-legacy"
                            };
                            match ex.read_compose_env_key(&nexus_env, "NEXUS_SECRET_KEY") {
                                Ok(Some(sv)) => {
                                    if let Err(e) = exec::validate_nexus_key_length(
                                        &format!("{}/NEXUS_SECRET_KEY", nexus_env.display()),
                                        sv.expose(),
                                    ) {
                                        a.act(
                                            &t.name,
                                            "validate Compose nexus.env key before teardown".into(),
                                            Err(e),
                                        );
                                        continue;
                                    }
                                    let fp = format!(
                                        "sha256:{}",
                                        crate::util::sha256_hex(sv.expose().as_bytes())
                                    );
                                    if let Err(e) = backfill_non_k8s_nexus_binding(
                                        ex,
                                        run,
                                        tc,
                                        fp,
                                        inferred_st,
                                        false,
                                    ) {
                                        a.act(
                                            &t.name,
                                            "backfill Compose nexus.env key binding".into(),
                                            Err(e),
                                        );
                                        continue;
                                    }
                                }
                                Ok(None) => {
                                    // If deployed state establishes Nexus on a referenced or
                                    // unverified backend (or `nexus.env` exists on disk with an
                                    // empty/missing `NEXUS_SECRET_KEY`), fail closed before
                                    // teardown so the binding is never silently discarded.
                                    let established_nexus_evidence = deployed_has_nexus
                                        || nexus_env.exists()
                                        || rec
                                            .as_ref()
                                            .is_some_and(|r| !r.nexus_storages.is_empty());
                                    if established_nexus_evidence
                                        && (inferred_st == "referenced"
                                            || inferred_st == "unknown-legacy")
                                    {
                                        a.act(
                                            &t.name,
                                            "backfill Compose nexus.env key binding".into(),
                                            Err(BastionError::failure(
                                                "BST-6113",
                                                format!(
                                                    "refusing to destroy Compose target {}: deployed Nexus uses a referenced or unverified backend but {} is missing a valid NEXUS_SECRET_KEY",
                                                    t.name,
                                                    nexus_env.display()
                                                ),
                                            )
                                            .with_hint(
                                                "restore the original NEXUS_SECRET_KEY (>= 32 characters) in nexus.env before running destroy so Bastion can retain its fingerprint",
                                            )),
                                        );
                                        continue;
                                    }
                                }
                                Err(e) => {
                                    a.act(
                                        &t.name,
                                        "backfill Compose nexus.env key binding".into(),
                                        Err(e),
                                    );
                                    continue;
                                }
                            }
                        }
                    }
                    let mut args = vec!["down", "--remove-orphans"];
                    if delete_data {
                        args.push("--volumes");
                    }
                    let down = tc.compose_cmd(&args);
                    // `down` acts on the whole project: never on one that holds objects of another
                    // owner (BST-5307).
                    match ex.compose_ownership(tc) {
                        Ok(_) => {
                            a.run(&t.name, &down);
                        }
                        Err(e) => a.act(&t.name, format!("{} (not run)", down.display()), Err(e)),
                    }
                }
                TargetType::Kubernetes => {
                    if let Some(l) = &tc.layout {
                        destroy_kubernetes(
                            &mut a,
                            run,
                            tc,
                            l,
                            delete_data,
                            rendered_here.iter().any(|n| n == &t.name),
                        );
                    }
                }
                // Instances created by the blueprint go with `tofu destroy` below — UNLESS this
                // target previously recorded Ansible VM hosts (or still holds a rendered
                // `inventory.yml`), in which case removing `vm.hosts` from the stack must never
                // bypass Ansible teardown and delete shared managed infrastructure while live
                // customer VMs are still running.
                TargetType::Vm if render::vm::blueprint_installed(t) => {
                    let has_recorded = rec
                        .as_ref()
                        .is_some_and(|r| !r.vm_hosts.is_empty() || r.vm_hosts_retired);
                    let has_inventory = tc.dir.join("inventory.yml").is_file();
                    if has_recorded || has_inventory {
                        let all_recorded_retired = has_recorded
                            && rec.as_ref().is_some_and(|r| {
                                r.vm_hosts_retired
                                    || r.vm_hosts.iter().all(|h| retire_vm_host.contains(h))
                            });
                        if all_recorded_retired {
                            a.skip(
                                &t.name,
                                "ansible-playbook playbooks/remove.yml".into(),
                                if retire_vm_host.is_empty() {
                                    "all recorded VM host(s) were previously retired".into()
                                } else {
                                    format!(
                                        "all recorded VM host(s) explicitly retired via --retire-vm-host ({})",
                                        retire_vm_host.join(", ")
                                    )
                                },
                            );
                        } else {
                            let names = rec
                                .as_ref()
                                .filter(|r| !r.vm_hosts.is_empty())
                                .map(|r| r.vm_hosts.join(", "))
                                .unwrap_or_else(|| "hosts in preserved inventory.yml".into());
                            a.act(
                                &t.name,
                                "ansible-playbook playbooks/remove.yml (not run)".into(),
                                Err(BastionError::failure(
                                    "BST-6015",
                                    format!(
                                        "target {} has recorded Ansible VM host(s) ({names}) or a preserved inventory.yml, but the current stack omits vm.hosts/vm.inventoryFile: refusing to skip Ansible teardown and destroy managed infrastructure",
                                        t.name
                                    ),
                                )
                                .with_hint(
                                    "restore vm.hosts (or vm.inventoryFile) so remove.yml tears down the VMs, or pass --retire-vm-host <host> for every recorded host after confirming they are stopped",
                                )),
                            );
                        }
                    }
                }
                TargetType::Vm => {
                    if !tc.dir.join(render::vm::REMOVE_PLAYBOOK).is_file() {
                        a.act(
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
                        let recorded_expected: std::collections::BTreeSet<String> =
                            merged_vm_hosts(t, rec.as_ref(), retire_vm_host)
                                .into_iter()
                                .collect();
                        let has_recorded = rec
                            .as_ref()
                            .is_some_and(|r| !r.vm_hosts.is_empty() || r.vm_hosts_retired);
                        let all_recorded_retired = rec.as_ref().is_some_and(|r| {
                            r.vm_hosts_retired
                                || (!r.vm_hosts.is_empty()
                                    && r.vm_hosts.iter().all(|h| retire_vm_host.contains(h)))
                        });
                        let inline_empty = t.vm.as_ref().is_none_or(|v| v.hosts.is_empty());
                        let is_external =
                            t.vm.as_ref()
                                .and_then(|v| v.inventory_file.as_ref())
                                .is_some();
                        let ext_res = if is_external {
                            ex.resolve_external_vm_hosts_with_nexus(tc, all_recorded_retired)
                        } else {
                            Ok((std::collections::BTreeSet::new(), false))
                        };
                        match ext_res {
                            Err(e) => a.act(
                                &t.name,
                                tc.ansible_with(ex.ctx, render::vm::REMOVE_PLAYBOOK, &extra)
                                    .display(),
                                Err(e),
                            ),
                            Ok((ext, ext_has_nexus)) => {
                                // Authorized host set for this target:
                                // - If this target has a recorded host binding (`has_recorded`,
                                //   including an authoritative empty set persisted after retiring
                                //   the last host on a prior data-keeping destroy),
                                //   `recorded_expected` is AUTHORITATIVE: never fall back to `ext`,
                                //   so a dynamic inventory returning a sibling target's host can
                                //   never expand removal.
                                // - Only when no host binding was ever recorded (legacy state) do
                                //   we fall back to the resolved external snapshot.
                                let expected: std::collections::BTreeSet<String> =
                                    if has_recorded || !recorded_expected.is_empty() {
                                        recorded_expected
                                    } else {
                                        ext.clone()
                                    };
                                if expected.is_empty() && all_recorded_retired && !ext.is_empty() {
                                    let unexpected: Vec<String> = ext.into_iter().collect();
                                    a.act(
                                        &t.name,
                                        "ansible-playbook playbooks/remove.yml".into(),
                                        Err(BastionError::failure(
                                            "BST-6015",
                                            format!(
                                                "all recorded VM host(s) for target {} were retired, but external inventory still lists unrecorded host(s) {}: refusing to remove unrecorded hosts",
                                                t.name,
                                                unexpected.join(", ")
                                            ),
                                        )
                                        .with_hint("fix the target's vm.inventoryFile so it does not include another target's hosts, then rerun destroy")),
                                    );
                                } else if expected.is_empty()
                                    && all_recorded_retired
                                    && inline_empty
                                {
                                    // Keep DeploymentRecord.vm_hosts intact until destroy succeeds
                                    // for this target so an interrupted/transient infrastructure
                                    // failure can be retried with the same `--retire-vm-host`.
                                    a.skip(
                                        &t.name,
                                        "ansible-playbook playbooks/remove.yml".into(),
                                        if retire_vm_host.is_empty() {
                                            "all recorded VM host(s) were previously retired".into()
                                        } else {
                                            format!(
                                                "all recorded VM host(s) explicitly retired via --retire-vm-host ({})",
                                                retire_vm_host.join(", ")
                                            )
                                        },
                                    );
                                } else if let Err(e) =
                                    render::vm::ensure_guarded_remove_playbook(&tc.dir)
                                {
                                    a.act(
                                        &t.name,
                                        "ansible-playbook playbooks/remove.yml".into(),
                                        Err(e),
                                    );
                                } else {
                                    let recorded_ids = rec
                                        .as_ref()
                                        .map(|r| r.vm_host_ids.clone())
                                        .unwrap_or_default();
                                    let mut excluded_ids: Vec<String> = retire_vm_host.to_vec();
                                    excluded_ids.extend(accept_vm_host_id.iter().cloned());
                                    let mut guard_ids = recorded_ids.clone();
                                    for h in &excluded_ids {
                                        guard_ids.remove(h);
                                    }
                                    // Always pin `remove.yml` to the authorized host set via
                                    // `--limit` and `bastion_allowed_hosts` so neither a dynamic
                                    // inventory update nor dead retired hosts in a preserved
                                    // `inventory.yml` can expand teardown beyond this target.
                                    let limit = (!expected.is_empty()).then(|| {
                                        expected.iter().cloned().collect::<Vec<_>>().join(",")
                                    });
                                    let mut guard_map = serde_json::Map::new();
                                    if !guard_ids.is_empty() {
                                        guard_map.insert(
                                            "bastion_expected_host_ids".into(),
                                            json!(guard_ids),
                                        );
                                    }
                                    if !expected.is_empty() {
                                        guard_map.insert(
                                            "bastion_allowed_hosts".into(),
                                            json!(expected.iter().collect::<Vec<_>>()),
                                        );
                                    }
                                    let verified_ids =
                                        merged_vm_verified_host_ids(rec.as_ref(), retire_vm_host);
                                    let legacy_adopt_hosts: Vec<String> = if tc.had_prior_state {
                                        expected
                                            .iter()
                                            .filter(|h| {
                                                verified_ids.get(*h).is_some_and(|vid| {
                                                    !vid.is_empty()
                                                        && guard_ids.get(*h) == Some(vid)
                                                })
                                            })
                                            .cloned()
                                            .collect()
                                    } else {
                                        Vec::new()
                                    };
                                    if !legacy_adopt_hosts.is_empty() {
                                        guard_map.insert(
                                            "bastion_adopt_legacy_target_hosts".into(),
                                            json!(legacy_adopt_hosts),
                                        );
                                    }
                                    let guard_val = Value::Object(guard_map.clone());
                                    let target_rendered_here =
                                        rendered_here.iter().any(|n| n == &t.name);
                                    let (gv_has_nexus, gv_nexus_driver) = if !target_rendered_here {
                                        read_vm_rendered_nexus_vars(&tc.dir)
                                    } else {
                                        (false, None)
                                    };
                                    // For legacy VM targets (no `nexusKeyFingerprint` recorded yet)
                                    // that may run Nexus, run read-only `identify.yml` (with
                                    // `bastion_verify_remove_ownership=true` so foreign hosts are
                                    // rejected before reading any key state) BEFORE destructive
                                    // `remove.yml` deletes `ferrum-nexus.secrets.env` (on BOTH
                                    // data-keeping destroy and `--delete-data`) or
                                    // `.bastion-nexus-key.sha256`, persisting the verified key
                                    // binding durably so an interrupted or partially failed removal
                                    // never loses the binding for a surviving referenced database.
                                    let vm_may_have_nexus = ex.ctx.eff.nexus_enabled()
                                        || ext_has_nexus
                                        || std::fs::read_to_string(tc.dir.join("inventory.yml"))
                                            .is_ok_and(|s| s.contains("ferrum_nexus"))
                                        || gv_has_nexus;
                                    let needs_vm_nexus_preflight = vm_may_have_nexus
                                        && rec
                                            .as_ref()
                                            .is_none_or(|r| r.nexus_key_fingerprint.is_none())
                                        && tc.dir.join(render::vm::IDENTIFY_PLAYBOOK).is_file()
                                        && !expected.is_empty();
                                    let mut preflight_failed = false;
                                    let mut preflight_inferred_unknown = false;
                                    if needs_vm_nexus_preflight {
                                        let mut id_guard_map = guard_map.clone();
                                        id_guard_map.insert(
                                            "bastion_verify_remove_ownership".into(),
                                            json!(true),
                                        );
                                        let id_guard_val = Value::Object(id_guard_map);
                                        let id_spec = tc.ansible_with_opts(
                                            ex.ctx,
                                            render::vm::IDENTIFY_PLAYBOOK,
                                            &extra,
                                            Some(&id_guard_val),
                                            limit.as_deref(),
                                        );
                                        let pre_res = ex.run(&id_spec).and_then(|id_out| {
                                            match exec::parse_ansible_nexus_key_state(&id_out.stdout) {
                                                Some(exec::AnsibleNexusKeyState::Present {
                                                    fingerprint: fp,
                                                    drivers,
                                                }) => {
                                                    let mut recorded_any = false;
                                                    for drv in drivers {
                                                        let st = match drv
                                                            .as_deref()
                                                            .or(gv_nexus_driver.as_deref())
                                                        {
                                                            Some("sqlite") => "sqlite",
                                                            Some(d) if !d.is_empty() => "referenced",
                                                            _ => {
                                                                preflight_inferred_unknown = true;
                                                                "unknown-legacy"
                                                            }
                                                        };
                                                        backfill_non_k8s_nexus_binding(
                                                            ex,
                                                            run,
                                                            tc,
                                                            fp.clone(),
                                                            st,
                                                            false,
                                                        )?;
                                                        recorded_any = true;
                                                    }
                                                    if !recorded_any {
                                                        let st = match gv_nexus_driver.as_deref() {
                                                            Some("sqlite") => "sqlite",
                                                            Some(d) if !d.is_empty() => "referenced",
                                                            _ => {
                                                                preflight_inferred_unknown = true;
                                                                "unknown-legacy"
                                                            }
                                                        };
                                                        backfill_non_k8s_nexus_binding(
                                                            ex, run, tc, fp, st, false,
                                                        )?;
                                                    }
                                                }
                                                Some(exec::AnsibleNexusKeyState::Conflict) => {
                                                    return Err(BastionError::failure(
                                                        "BST-6113",
                                                        format!(
                                                            "refusing to remove VM target {}: Nexus host has conflicting or malformed NEXUS_SECRET_KEY state before teardown",
                                                            t.name
                                                        ),
                                                    ));
                                                }
                                                Some(exec::AnsibleNexusKeyState::UnverifiedData) => {
                                                    return Err(BastionError::failure(
                                                        "BST-6113",
                                                        format!(
                                                            "refusing to remove VM target {}: Nexus data directory holds files without an installed secret file or retained key fingerprint marker",
                                                            t.name
                                                        ),
                                                    ));
                                                }
                                                Some(exec::AnsibleNexusKeyState::Fresh) | None => {}
                                            }
                                            Ok(())
                                        });
                                        if let Err(e) = pre_res {
                                            a.act(&t.name, id_spec.display(), Err(e));
                                            preflight_failed = true;
                                        }
                                    }
                                    if !preflight_failed {
                                        let spec = tc.ansible_with_opts(
                                            ex.ctx,
                                            render::vm::REMOVE_PLAYBOOK,
                                            &extra,
                                            Some(&guard_val),
                                            limit.as_deref(),
                                        );
                                        let mut observed_ids: BTreeMap<String, String> =
                                            BTreeMap::new();
                                        let r = ex.run(&spec).and_then(|o| {
                                            let completed =
                                                exec::ansible_completed_host_ids(&o.stdout, "remove");
                                            let completed_names: std::collections::BTreeSet<String> =
                                                completed.keys().cloned().collect();
                                            if completed.is_empty() {
                                                return Err(BastionError::failure(
                                                    "BST-6015",
                                                    format!(
                                                        "ansible-playbook {} exited 0 without completing on any Ferrum host (missing BASTION_PLAYBOOK_COMPLETE marker or PLAY RECAP entry): refusing to treat removal as succeeded",
                                                        render::vm::REMOVE_PLAYBOOK
                                                    ),
                                                )
                                                .with_hint(
                                                    "check that the inventory defines hosts in the Ferrum groups and that no Ansible tag/limit filter skipped removal, then rerun destroy",
                                                ));
                                            }
                                            let missing: Vec<String> = expected
                                                .difference(&completed_names)
                                                .cloned()
                                                .collect();
                                            if !missing.is_empty() {
                                                return Err(BastionError::failure(
                                                    "BST-6015",
                                                    format!(
                                                        "ansible-playbook {} did not remove recorded VM host(s) {}: refusing to treat partial VM removal as succeeded",
                                                        render::vm::REMOVE_PLAYBOOK,
                                                        missing.join(", ")
                                                    ),
                                                )
                                                .with_hint(
                                                    "restore the missing host(s) in the inventory so remove.yml tears them down (or pass --retire-vm-host <host> for already-decommissioned hosts), then rerun destroy",
                                                ));
                                            }
                                            let extra_hosts: Vec<String> = completed_names
                                                .difference(&expected)
                                                .cloned()
                                                .collect();
                                            if !extra_hosts.is_empty() && !expected.is_empty() {
                                                return Err(BastionError::failure(
                                                    "BST-6015",
                                                    format!(
                                                        "ansible-playbook {} matched unexpected VM host(s) {} not in the authorized host set: refusing to treat removal as succeeded",
                                                        render::vm::REMOVE_PLAYBOOK,
                                                        extra_hosts.join(", ")
                                                    ),
                                                ));
                                            }
                                            if let Some(mismatch) = exec::vm_host_id_mismatch(
                                                &recorded_ids,
                                                &completed,
                                                &excluded_ids,
                                            ) {
                                                return Err(BastionError::failure("BST-6015", mismatch)
                                                    .with_hint(
                                                        "confirm the original VM is stopped and pass --accept-vm-host-id <host> (or remove the host from inventory and pass --retire-vm-host <host>), then rerun destroy",
                                                    ));
                                            }
                                            for (h, id) in completed {
                                                if let Some(host_id) = id {
                                                    observed_ids.insert(h, host_id);
                                                }
                                            }
                                            if let Some((fp, drivers)) =
                                                exec::parse_ansible_nexus_key_fingerprints(&o.stdout)?
                                            {
                                                let all_known = drivers
                                                    .iter()
                                                    .all(|d| !d.is_empty() && d != "unknown");
                                                for (idx, driver) in drivers.iter().enumerate() {
                                                    let st = if driver == "sqlite" {
                                                        "sqlite"
                                                    } else if driver == "unknown" || driver.is_empty() {
                                                        "unknown-legacy"
                                                    } else {
                                                        "referenced"
                                                    };
                                                    backfill_non_k8s_nexus_binding(
                                                        ex,
                                                        run,
                                                        tc,
                                                        fp.clone(),
                                                        st,
                                                        idx == 0 && preflight_inferred_unknown && all_known,
                                                    )?;
                                                }
                                            }
                                            Ok(())
                                        });
                                        if r.is_ok() && !observed_ids.is_empty() {
                                            a.vm_host_ids.insert(t.name.clone(), observed_ids);
                                        }
                                        a.act(&t.name, spec.display(), r);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(infra) = t.managed_infra() {
            // Workloads that may still run keep the infrastructure they run on: destroying it
            // under them would strand their data and leave their teardown impossible. That is
            // an uninstall or removal that failed, and anything the teardown left in place
            // although it is still there (a Secret without this stack environment's labels, for
            // example; a release without them already failed the target). Data kept on purpose
            // is not in question: infrastructure destroy needs --delete-data.
            let left = a.kept(&t.name);
            let not_destroyed = format!("infrastructure ({}): not destroyed", infra.provider);
            if a.failed(&t.name) > failed_before {
                a.infra
                    .push((t.name.clone(), "infra-destroy", StepStatus::Skipped, None));
                a.skip(
                    &t.name,
                    not_destroyed,
                    format!(
                        "the application teardown of {} failed, so its workloads may still run on it; fix the cause and run destroy again",
                        t.name
                    ),
                );
            } else if !left.is_empty() {
                a.infra
                    .push((t.name.clone(), "infra-destroy", StepStatus::Skipped, None));
                a.act(
                    &t.name,
                    not_destroyed,
                    Err(BastionError::policy(
                        "BST-5309",
                        format!(
                            "the application teardown of {} left {} in place, which may still run on, or use, its managed infrastructure: the infrastructure was not destroyed",
                            t.name,
                            first_of(&left, 5)
                        ),
                    )
                    .with_hint(
                        "check what was left in place: remove it yourself, or move it off this infrastructure, once nothing needs it; then run destroy again",
                    )),
                );
            } else {
                destroy_infrastructure(&mut a, tc, infra);
            }
        } else if let Some(i) = &t.infrastructure {
            a.act(
                &t.name,
                format!(
                    "infrastructure ({}) has ownership existing: not touched",
                    i.provider
                ),
                Ok(()),
            );
        }
    }
    DestroyOutcome {
        actions: a.list,
        infra: a.infra,
        vm_host_ids: a.vm_host_ids,
        kept_k8s_secrets: a.kept_k8s_secrets,
        kept_k8s_data: a.kept_k8s_data,
    }
}

/// Effective OpenTofu working-directory identity for `<target>/infra-destroy-apply`, derived
/// from the actual `backend.tf` bytes in `dir` (the exact backend OpenTofu runs against, even if
/// the stack was edited while a preserved render stayed on disk), plus provider, blueprint, and
/// workspace. Ensures retrying a destroy against a different backend key/bucket still trips
/// BST-6302 while retrying against the same preserved `backend.tf` succeeds cleanly.
fn infra_state_identity(dir: &Path, t: &Target) -> Option<Value> {
    let i = t.managed_infra()?;
    let backend_tf = dir.join("backend.tf");
    let backend_spec = match std::fs::read(&backend_tf) {
        Ok(bytes) => json!({
            "kind": "backend.tf",
            "sha256": crate::util::sha256_hex(&bytes),
        }),
        Err(_) => json!({
            "kind": "local",
            "localStatePath": "terraform.tfstate",
        }),
    };
    Some(json!({
        "provider": i.provider,
        "blueprint": i.blueprint,
        "backend": backend_spec,
        "workspace": "default",
    }))
}

/// `tofu plan -destroy` + `apply` of a target's managed infrastructure. A target whose
/// provision succeeded according to the history, and that no destroy undid since, fails
/// instead of "destroying" nothing: without a remote backend, when the local state file is gone
/// (BST-6301, threat model T11); with any backend, when the destroy plan deletes nothing
/// (BST-6302: another state selected, or one emptied outside Bastion). Without such a
/// provision (a fresh state directory), an empty plan is nothing to destroy.
fn destroy_infrastructure(a: &mut Actions, tc: &TargetCtx, _infra: &crate::model::Infrastructure) {
    let ex = a.ex;
    let t = &tc.target;
    // The run's own destroy plan: the plan inspected below is the plan applied.
    let plan_file = format!("bastion-destroy-{}.tfplan", ex.run_id);
    let plan = tc.tofu(&[
        "plan",
        "-destroy",
        "-input=false",
        &format!("-out={plan_file}"),
    ]);
    let show = tc.tofu(&["show", "-json", &plan_file]);
    let apply = tc.tofu(&["apply", "-input=false", &plan_file]);
    let (Some(pl), Some(sh), Some(ap), Some(dir)) = (plan, show, apply, tc.infra_dir()) else {
        return;
    };
    let action = format!("{}; {}", pl.display(), ap.display());
    let applied = match state::infra_applied(ex.ctx.state, ex.ctx.stack(), ex.ctx.env(), &t.name) {
        Ok(x) => x,
        Err(e) => {
            a.infra_failed(&t.name, action, e);
            return;
        }
    };
    let infra_identity = infra_state_identity(&dir, t);
    let destroy_applied = match state::infra_destroy_applied(
        ex.ctx.state,
        ex.ctx.stack(),
        ex.ctx.env(),
        &t.name,
        infra_identity.as_ref(),
    ) {
        Ok(x) => x,
        Err(e) => {
            a.infra_failed(&t.name, action, e);
            return;
        }
    };
    let effective_local = match render::infra::effective_local_state_path(&dir) {
        Ok(x) => x,
        Err(e) => {
            a.infra_failed(&t.name, action, e);
            return;
        }
    };
    let check_local_state = |local_path: &str| -> Result<()> {
        let state_file = dir.join(local_path);
        if !state_file.is_file() && applied {
            Err(BastionError::failure(
                "BST-6301",
                format!(
                    "no state found ({} does not exist and effective backend is local), but the history records a succeeded provision of {}: resources may still exist",
                    state_file.display(),
                    t.name
                ),
            ))
        } else {
            Ok(())
        }
    };
    if let render::infra::EffectiveLocalState::Path(ref local_path) = effective_local
        && let Err(e) = check_local_state(local_path)
    {
        a.infra_failed(&t.name, action, e);
        return;
    }
    let init = tc.tofu(&["init", "-input=false"]);
    let mut apply_succeeded = false;
    let r = init
        .map(|i| ex.run_for_status(i))
        .unwrap_or(Ok(()))
        .and_then(|_| {
            // If `backend "local"` used an HCL interpolation (`${...}`), OpenTofu resolved the
            // actual path into `.terraform/terraform.tfstate` during `init`: check BST-6301 now.
            if effective_local == render::infra::EffectiveLocalState::Interpolated
                && let render::infra::EffectiveLocalState::Path(resolved) =
                    render::infra::effective_local_state_path(&dir)?
            {
                check_local_state(&resolved)?;
            }
            Ok(())
        })
        .and_then(|_| ex.run_for_status(pl))
        // The plan JSON holds state values, sensitive ones included: never shown or recorded.
        .and_then(|_| ex.run_read(&sh.sensitive()))
        .and_then(|out| {
            exec::check_destroy_plan_owner(
                &out.stdout,
                ex.ctx.stack(),
                ex.ctx.env(),
                &crate::render::infra::target_label(&t.name),
            )
        })
        .and_then(|deleted| {
            if deleted == 0 && applied && !destroy_applied {
                Err(BastionError::failure(
                    "BST-6302",
                    format!(
                        "the destroy plan deletes nothing, but the history records a succeeded provision of {} that no destroy undid: the selected state may not be the one it was provisioned with, or was emptied outside Bastion; resources may still exist; nothing was applied",
                        t.name
                    ),
                )
                .with_hint(
                    "check that infrastructure.backend selects the state the target was provisioned with; if its resources were removed outside Bastion, provision the target again and destroy it",
                ))
            } else {
                Ok(deleted)
            }
        })
        .and_then(|deleted| {
            // If a prior destroy already ran `tofu apply` and only failed post-apply state
            // verification (BST-6303), skip re-applying an empty plan and proceed directly to
            // `tofu state list`.
            if deleted == 0 && destroy_applied {
                Ok(())
            } else {
                ex.run_for_status(ap).and_then(|_| {
                    apply_succeeded = true;
                    // Immediately persist `<target>/infra-destroy-apply` (bound to this target's
                    // infrastructure identity) before `tofu state list` or any later target runs,
                    // so a crash or interruption before the final destroy history entry still
                    // lets a retry against the same infrastructure verify empty state without
                    // tripping BST-6302.
                    let mut progress = RunRecord::new(
                        &ex.run_id,
                        "destroy",
                        ex.ctx.stack(),
                        ex.ctx.env(),
                        &ex.ctx.lock.digest(),
                    );
                    progress.steps.push(state::StepRecord {
                        id: format!("{}/infra-destroy-apply", t.name),
                        target: t.name.clone(),
                        action: "infra-destroy-apply".into(),
                        status: StepStatus::Succeeded,
                        attempts: 1,
                        started_at: None,
                        finished_at: None,
                        message: None,
                        code: None,
                        identity: infra_identity.clone(),
                        exit: None,
                    });
                    state::append_history(
                        ex.ctx.state,
                        ex.ctx.stack(),
                        ex.ctx.env(),
                        &state::history_entry(&progress, std::slice::from_ref(&t.name)),
                    )
                })
            }
        })
        // Verify that managed state is actually empty after `tofu apply` of the destroy plan:
        // a partial destroy (for example from a filtered plan or failed resource removal) must
        // never delete local state or the render directory.
        .and_then(|_| {
            let Some(list_spec) = tc.tofu(&["state", "list"]) else {
                return Ok(());
            };
            let o = ex.probe_pub(&list_spec)?;
            if o.timed_out {
                return Err(BastionError::failure(
                    "BST-6303",
                    format!(
                        "{} timed out after destroy apply; local state and render directory were kept",
                        list_spec.display()
                    ),
                ));
            }
            if !o.success() {
                // `tofu state list` exits non-zero with "No state file was found!" only when
                // no state exists at all (an unprovisioned local-state target).
                let no_state = o.stderr.contains("No state file was found")
                    || o.stdout.contains("No state file was found");
                if no_state && !applied {
                    return Ok(());
                }
                return Err(BastionError::failure(
                    "BST-6303",
                    format!(
                        "{} failed after destroy apply, so whether managed state is empty cannot be verified ({}); state and render directory were kept",
                        list_spec.display(),
                        ex.redactor.redact(o.stderr.trim())
                    ),
                ));
            }
            let remaining: Vec<&str> = o
                .stdout
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            if !remaining.is_empty() {
                return Err(BastionError::failure(
                    "BST-6303",
                    format!(
                        "managed infrastructure state for {} still holds {} resource(s) after destroy apply ({}): refusing to treat this as a full destroy; state and render directory were kept",
                        t.name,
                        remaining.len(),
                        remaining.iter().take(5).copied().collect::<Vec<_>>().join(", ")
                    ),
                )
                .with_hint(
                    "inspect the remaining resources with `tofu state list` in the deployed infrastructure directory and rerun destroy",
                ));
            }
            Ok(())
        });
    // Spent or refused, the saved plan can hold sensitive values: remove it.
    let _ = std::fs::remove_file(dir.join(&plan_file));
    if apply_succeeded {
        a.infra.push((
            t.name.clone(),
            "infra-destroy-apply",
            StepStatus::Succeeded,
            infra_identity,
        ));
    }
    let status = if r.is_ok() {
        StepStatus::Succeeded
    } else {
        StepStatus::Failed
    };
    a.infra
        .push((t.name.clone(), "infra-destroy", status, None));
    a.act(&t.name, action, r);
}

/// What a Kubernetes destroy removes: what the stack's layout and the target's render name,
/// and what the target's deployment record lists that they no longer name (a release, Secret or
/// manifest object the stack dropped since, or that a later, failed deployment rendered away).
struct K8sRemovals {
    /// Release names, and whether the release holds data (`postgres`, `nexus`).
    releases: Vec<(String, bool)>,
    secrets: Vec<String>,
    config_map: bool,
    /// The current stack has `kubernetes.createNamespace` (only then may destroy delete the
    /// namespace: `false` is the operator's opt-out, whatever an earlier deployment did).
    create_namespace: bool,
    /// A recorded deployment created the namespace (reported when the opt-out keeps it).
    namespace_recorded: bool,
    /// Recorded objects of `manifests/`, added to those of the render.
    objects: Vec<exec::RenderedObject>,
    /// Recorded Nexus database storage modes (`"referenced"`, `"managed-postgres"`, `"sqlite"`,
    /// `"unknown-legacy"`).
    nexus_storages: std::collections::BTreeSet<String>,
    /// Whether a prior deployment record recorded a Bastion-generated `nexusSecretKey` fingerprint.
    nexus_key_fingerprint_recorded: bool,
    /// Whether a prior deployment record or legacy render recorded Nexus (`ferrum-nexus` release
    /// or `ferrum-nexus-credentials` Secret).
    prior_nexus_recorded: bool,
    /// Whether `prior_nexus_recorded` came only from an unexecuted `record_attempts` before
    /// `k8s_secrets` or `ferrum-nexus` Helm upgrade established Nexus storage.
    nexus_storage_pending: bool,
    /// Whether historical Nexus storage in `nexus_storages` comes from an established prior
    /// deployment (completed `k8s_secrets` / `ferrum-nexus` Helm upgrade / `record_deployments`,
    /// or a preserved legacy render with `ferrum-nexus`), as opposed to a fresh runner's pending
    /// `record_attempts` that never mutated the cluster.
    established_nexus_history: bool,
}

impl K8sRemovals {
    fn new(
        l: &render::kubernetes::Layout,
        rec: Option<&state::KubernetesRecord>,
        legacy_render_nexus_history: bool,
    ) -> Self {
        let data = |product: &str| matches!(product, "postgres" | "nexus");
        let mut rm = K8sRemovals {
            releases: l
                .releases
                .iter()
                .map(|r| (r.name.clone(), data(r.product)))
                .collect(),
            secrets: exec::managed_secret_names(l),
            config_map: l.config_file.is_some(),
            create_namespace: l.create_namespace,
            namespace_recorded: false,
            objects: Vec::new(),
            nexus_storages: std::collections::BTreeSet::new(),
            nexus_key_fingerprint_recorded: false,
            prior_nexus_recorded: false,
            nexus_storage_pending: false,
            established_nexus_history: legacy_render_nexus_history,
        };
        let Some(rec) = rec else {
            return rm;
        };
        rm.prior_nexus_recorded = rec.helm_releases.iter().any(|r| r.name == "ferrum-nexus")
            || rec.secrets.iter().any(|s| s == "ferrum-nexus-credentials");
        rm.nexus_storage_pending = rec.nexus_storage_pending;
        rm.nexus_key_fingerprint_recorded = rec
            .secret_fingerprints
            .contains_key(crate::secretplan::NEXUS_SECRET_KEY);
        rm.established_nexus_history |= rec.secret_keys.contains_key("ferrum-nexus-credentials")
            || rm.nexus_key_fingerprint_recorded
            || (!rec.nexus_storage_pending && !rec.all_nexus_storages().is_empty());
        for r in &rec.helm_releases {
            if !rm.releases.iter().any(|(n, _)| *n == r.name) {
                rm.releases.push((r.name.clone(), data(&r.product)));
            }
        }
        for n in &rec.secrets {
            if !rm.secrets.contains(n) {
                rm.secrets.push(n.clone());
            }
        }
        rm.config_map |= rec.config_map;
        rm.namespace_recorded = rec.namespace_created;
        rm.nexus_storages = rec.all_nexus_storages();
        rm.objects = rec
            .manifest_objects
            .iter()
            .map(|o| exec::RenderedObject {
                kind: o.kind.clone(),
                resource: o.resource.clone(),
                name: o.name.clone(),
                produces: o.produces.clone(),
                doc: Value::Null,
            })
            .collect();
        rm
    }
}

/// Kubernetes destroy: only objects that carry this stack environment's ownership labels
/// (Helm releases listed by `--selector`, the ExternalSecrets and Certificates of `manifests/`
/// with the Secrets their controllers wrote for them, Secrets, the ConfigMap and a namespace
/// Bastion created) are removed; anything else is reported `skipped` and left in place. What
/// it looks for is the stack's layout and the target's deployment record together
/// ([`K8sRemovals`]). The destroy holds the coordination Lease like a deployment (BST-5002 when
/// another run holds it), renews it before each change and releases it at the end (a deleted
/// namespace takes it along).
fn destroy_kubernetes(
    a: &mut Actions,
    run: &RunRecord,
    tc: &TargetCtx,
    l: &render::kubernetes::Layout,
    delete_data: bool,
    rendered_here: bool,
) {
    let ex = a.ex;
    let name = tc.target.name.as_str();
    let ns = l.namespace.as_str();
    let rec = match state::DeploymentRecord::load(ex.ctx.state, ex.ctx.stack(), ex.ctx.env(), name)
    {
        Ok(r) => r.and_then(|r| r.kubernetes),
        Err(e) => {
            a.act(
                name,
                "read the deployment record: nothing was removed".into(),
                Err(e),
            );
            return;
        }
    };
    // The recorded cluster, before anything else: in another cluster under the same context
    // name the namespace would be absent, and destroy would report success while the
    // deployment keeps running.
    if let Some(want) = rec.as_ref().and_then(|k| k.cluster_uid.as_deref())
        && let Err(e) = check_destroy_cluster(a.ex, tc, l, want)
    {
        a.act(
            name,
            format!("cluster of kube context {}: nothing was removed", l.context),
            Err(e),
        );
        return;
    }
    // Incorporate what a preserved deployed render installs (values/*.yaml, README.md,
    // manifests/), so legacy state directories written before per-attempt records still
    // uninstall releases and Secrets the stack later dropped. Never read a render that `cmd_destroy`
    // just synthesized from the current (possibly edited) stack as historical deployed inventory.
    let mut merged_rec = rec;
    let mut legacy_render_nexus_history = false;
    if !rendered_here {
        match render::kubernetes::deployed_inventory(&tc.dir, ns) {
            Ok(Some(mut inv)) => {
                if merged_rec.is_none()
                    && (inv.helm_releases.iter().any(|r| r.name == "ferrum-nexus")
                        || inv.secrets.iter().any(|s| s == "ferrum-nexus-credentials"))
                {
                    legacy_render_nexus_history = true;
                }
                if let Some(earlier) = &merged_rec {
                    // Only use the render's inferred `nexus_storage` when the DeploymentRecord
                    // itself did not record any storage mode and is not a pending unexecuted
                    // attempt (i.e. a legacy pre-tracking record); a modern record's explicit
                    // storage mode(s) or pending attempt must not be overwritten from `tc.dir`.
                    if !earlier.all_nexus_storages().is_empty() || earlier.nexus_storage_pending {
                        inv.nexus_storage = None;
                        inv.nexus_storages.clear();
                    }
                    inv.keep(earlier);
                }
                merged_rec = Some(inv);
            }
            Ok(None) => {}
            Err(e) => {
                a.act(
                    name,
                    "read the deployed render inventory: nothing was removed".into(),
                    Err(e),
                );
                return;
            }
        }
    }
    let rm = K8sRemovals::new(l, merged_rec.as_ref(), legacy_render_nexus_history);
    let lease = format!("Lease {ns}/{}", ex.lease_name());
    let absent = |a: &mut Actions| {
        a.skip(
            name,
            format!("namespace {ns}"),
            "does not exist: nothing to remove".into(),
        )
    };
    // No namespace: nothing to lock or remove. (A failed read is not taken as absence; the
    // Lease step below then decides.)
    if let Ok(exec::LiveOwner::Absent) = ex.live_owner(tc, "namespace", ns) {
        absent(a);
        return;
    }
    if let Err(e) = ex.k8s_lease(tc) {
        // A namespace that cannot be read (RBAC) and turns out not to exist.
        if e.message
            .contains(&format!("namespaces \"{ns}\" not found"))
        {
            absent(a);
            return;
        }
        let e = if e.code == "BST-5002" {
            e.with_hint("wait for that run to finish; destroy never takes over a live Lease")
        } else {
            e
        };
        a.act(name, format!("lock {lease}: nothing was removed"), Err(e));
        // The create may have succeeded server-side: release it if this run holds it.
        let _ = ex.k8s_release_lease(tc);
        return;
    }
    if !destroy_kubernetes_locked(a, run, tc, l, &rm, delete_data)
        && let Err(e) = ex.k8s_release_lease(tc)
    {
        a.act(name, format!("release {lease}"), Err(e));
    }
}

/// The cluster `l.context` selects must be the recorded one (`want`, the uid of its
/// kube-system namespace); another one, or one that cannot be identified, is BST-5206.
fn check_destroy_cluster(
    ex: &Executor,
    tc: &TargetCtx,
    l: &render::kubernetes::Layout,
    want: &str,
) -> Result<()> {
    let name = tc.target.name.as_str();
    let record = ex
        .ctx
        .state
        .deployment_record_file(ex.ctx.stack(), ex.ctx.env(), name);
    let hint = format!(
        "select the cluster the target was deployed to (the kubeconfig: kubernetes.kubeconfig or KUBECONFIG), then run destroy again; if that cluster no longer exists, remove {}",
        record.display()
    );
    match read_cluster_uid(ex, tc, true) {
        Ok(got) if got == want => Ok(()),
        Ok(got) => Err(BastionError::policy(
            "BST-5206",
            format!(
                "target {name} was deployed to the cluster whose kube-system namespace has uid {want}, but kube context {} now selects another one (uid {got}): destroy would act there and leave the deployment running",
                l.context
            ),
        )
        .with_hint(hint)),
        Err(why) => Err(BastionError::policy(
            "BST-5206",
            format!(
                "target {name} was deployed to the cluster whose kube-system namespace has uid {want}, and which cluster kube context {} selects now cannot be read ({why})",
                l.context
            ),
        )
        .with_hint(hint)),
    }
}

/// Renew the Lease before a change; false (recorded as a failed action) when it was lost.
fn renew_lease(a: &mut Actions, tc: &TargetCtx) -> bool {
    match a.ex.k8s_renew_lease(tc) {
        Ok(()) => true,
        Err(e) => {
            a.act(
                &tc.target.name,
                format!(
                    "renew Lease {}: nothing more was removed",
                    a.ex.lease_name()
                ),
                Err(e),
            );
            false
        }
    }
}

/// The removals of [`destroy_kubernetes`] while the Lease is held. Returns whether the
/// namespace (and the Lease with it) was deleted.
fn destroy_kubernetes_locked(
    a: &mut Actions,
    run: &RunRecord,
    tc: &TargetCtx,
    l: &render::kubernetes::Layout,
    rm: &K8sRemovals,
    delete_data: bool,
) -> bool {
    let ex = a.ex;
    let name = tc.target.name.as_str();
    // Objects this destroy leaves in place (not Bastion's, or ownership unreadable) go to
    // `a.keep`: deleting the namespace would delete them.
    let mut nexus_marker_owned =
        match ex.live_owner(tc, "configmap", render::kubernetes::NEXUS_KEY_MARKER_CM) {
            Ok(exec::LiveOwner::Ours) => true,
            Ok(_) => false,
            Err(e) => {
                a.act(
                    name,
                    format!(
                        "configmap {} (ownership): nothing was removed",
                        render::kubernetes::NEXUS_KEY_MARKER_CM
                    ),
                    Err(e),
                );
                return false;
            }
        };
    let marker_storage = if nexus_marker_owned {
        match ex.nexus_key_marker_meta(tc, &l.namespace) {
            Ok((_, st)) => st,
            Err(e) => {
                a.act(
                    name,
                    format!(
                        "configmap {} (metadata): nothing was removed",
                        render::kubernetes::NEXUS_KEY_MARKER_CM
                    ),
                    Err(e),
                );
                return false;
            }
        }
    } else {
        None
    };
    let mut pvc_delete_ok = true;
    let mut nexus_pvc_survives = false;
    let mut postgres_pvc_survives = false;
    let rel_names: Vec<&str> = rm.releases.iter().map(|(n, _)| n.as_str()).collect();
    let owned_releases: Vec<String> = if !rel_names.is_empty() {
        let filter = exec::exact_filter(&rel_names);
        let listed = ex
            .helm_releases(tc, &filter, true)
            .and_then(|owned| Ok((owned, ex.helm_releases(tc, &filter, false)?)));
        let (owned, present) = match listed {
            Ok(x) => x,
            // Release ownership unknown: remove nothing at all (not even Secrets, which
            // installed releases still use).
            Err(e) => {
                a.act(
                    name,
                    format!(
                        "helm list --selector {} (release ownership): nothing was removed",
                        tc.owner_selector
                    ),
                    Err(e),
                );
                return false;
            }
        };
        // A same-named release without this stack environment's labels may run on the claims,
        // Secrets and ConfigMap destroy would delete (the PVC selector cannot tell its claims
        // from Bastion's when they carry Bastion's labels): remove nothing of the target while
        // one is there.
        let foreign: Vec<&String> = rm
            .releases
            .iter()
            .map(|(n, _)| n)
            .filter(|n| present.contains(*n) && !owned.contains(*n))
            .collect();
        if !foreign.is_empty() {
            for release in foreign {
                a.act(
                    name,
                    format!("helm release {release}: nothing was removed"),
                    Err(BastionError::policy(
                        "BST-5302",
                        format!(
                            "Helm release {}/{release} exists and was not installed by Bastion for {}/{} (it lacks the release labels {}); it may use the PersistentVolumeClaims, Secrets and ConfigMap destroy would delete, so nothing of target {name} was removed",
                            l.namespace,
                            ex.ctx.stack(),
                            ex.ctx.env(),
                            tc.owner_selector
                        ),
                    )
                    .with_hint(
                        "uninstall, rename or move that release yourself once nothing needs it (or deploy this target elsewhere), then run destroy again",
                    )),
                );
            }
            return false;
        }
        owned
    } else {
        Vec::new()
    };
    // Verify (and for verified prior-state legacy namespaces, persist) namespace target binding
    // under the Lease before removing anything (BST-5210) so surviving data/PVCs stay bound to
    // this target after teardown.
    if let Err(e) = ex.verify_or_bind_k8s_target(
        tc,
        l,
        tc.had_prior_state,
        (!owned_releases.is_empty()).then_some(true),
    ) {
        a.act(
            name,
            format!(
                "configmap {} (target binding): nothing was removed",
                render::kubernetes::TARGET_BINDING_CM
            ),
            Err(e),
        );
        return false;
    }
    let owned_nexus_release = if owned_releases.iter().any(|r| r == "ferrum-nexus") {
        true
    } else if rel_names.contains(&"ferrum-nexus") {
        false
    } else {
        // Check for an owned `ferrum-nexus` Helm release even when the current layout and
        // DeploymentRecord omit Nexus (e.g. a fresh runner deployed Edge-only into a namespace
        // that still holds a legacy Nexus release).
        match ex.helm_releases(tc, "^ferrum-nexus$", true) {
            Ok(found) => found.iter().any(|r| r == "ferrum-nexus"),
            Err(e) => {
                a.act(
                    name,
                    format!(
                        "helm list --selector {} (legacy Nexus check): nothing was removed",
                        tc.owner_selector
                    ),
                    Err(e),
                );
                return false;
            }
        }
    };
    if owned_nexus_release && !rm.releases.iter().any(|(n, _)| n == "ferrum-nexus") {
        // An owned `ferrum-nexus` Helm release is still running outside this stack's inventory:
        // refuse BEFORE uninstalling any release or deleting any PVC (such as a shared
        // `ferrum-postgres` instance and its claim).
        a.act(
            name,
            "helm release ferrum-nexus (uninventoried owned release): nothing was removed".into(),
            Err(BastionError::policy(
                "BST-5302",
                format!(
                    "Helm release {}/ferrum-nexus exists for {}/{} but is omitted from the current stack and deployment record; it may depend on ferrum-postgres, PersistentVolumeClaims, or shared Secrets that destroy would remove, so nothing of target {name} was removed",
                    l.namespace,
                    ex.ctx.stack(),
                    ex.ctx.env(),
                ),
            )
            .with_hint(
                "re-enable Nexus in the stack before running destroy, or uninstall ferrum-nexus yourself after confirming nothing needs its database",
            )),
        );
        return false;
    }
    let nexus_in_current_layout = l.releases.iter().any(|r| r.product == "nexus");
    let nexus_layout_non_managed_creds = l.secrets.iter().any(|s| {
        s.name == "ferrum-nexus-credentials" && s.mode != crate::secretplan::K8sSecretMode::Managed
    });
    // Probe live ownership and provenance of `ferrum-nexus-credentials` under the Lease even when
    // the current layout and DeploymentRecord omit Nexus, so a retained legacy pre-marker key
    // Secret is never erased by namespace cascade deletion after Nexus is dropped from the stack.
    let nexus_creds_owner = match ex.live_owner(tc, "secret", "ferrum-nexus-credentials") {
        Ok(o) => o,
        Err(e) => {
            a.act(
                name,
                "secret ferrum-nexus-credentials (ownership): nothing was removed".into(),
                Err(e),
            );
            return false;
        }
    };
    let owned_nexus_creds_secret = matches!(nexus_creds_owner, exec::LiveOwner::Ours);
    let owned_nexus_creds_source = if owned_nexus_creds_secret {
        match ex.secret_annotation(
            tc,
            "ferrum-nexus-credentials",
            exec::NEXUS_KEY_SOURCE_ANNOTATION,
        ) {
            Ok(v) => v,
            Err(e) => {
                a.act(
                    name,
                    "secret ferrum-nexus-credentials (key source): nothing was removed".into(),
                    Err(e),
                );
                return false;
            }
        }
    } else {
        None
    };
    // External Secrets Operator copies the ExternalSecret's Bastion ownership labels onto the
    // Secret it materializes (without a `nexus-key-source` annotation). Check for a matching
    // owned `ExternalSecret/ferrum-nexus-credentials` owner reference before treating a labeled
    // unannotated Secret as a legacy Bastion-generated key.
    let nexus_creds_eso_owned = if owned_nexus_creds_secret && owned_nexus_creds_source.is_none() {
        match ex.secret_owned_by_external_secret(
            tc,
            "ferrum-nexus-credentials",
            "ferrum-nexus-credentials",
        ) {
            Ok(v) => v,
            Err(e) => {
                a.act(
                    name,
                    "secret ferrum-nexus-credentials (ExternalSecret owner check): nothing was removed"
                        .into(),
                    Err(e),
                );
                return false;
            }
        }
    } else {
        false
    };
    let owned_nexus_creds_untyped_or_generated = owned_nexus_creds_secret
        && !nexus_creds_eso_owned
        && owned_nexus_creds_source.as_deref() != Some("external");
    let owned_nexus_creds_confirmed_external = nexus_creds_eso_owned
        || (owned_nexus_creds_secret && owned_nexus_creds_source.as_deref() == Some("external"));
    let owned_nexus_db_secret = if !nexus_marker_owned
        && !owned_nexus_creds_untyped_or_generated
        && !nexus_layout_non_managed_creds
        && !owned_nexus_creds_confirmed_external
        && !owned_nexus_release
    {
        match ex.live_owner(tc, "secret", "ferrum-nexus-db") {
            Ok(exec::LiveOwner::Ours) => true,
            Ok(_) => false,
            Err(e) => {
                a.act(
                    name,
                    "secret ferrum-nexus-db (legacy Nexus prior-use check): nothing was removed"
                        .into(),
                    Err(e),
                );
                return false;
            }
        }
    } else {
        false
    };
    // Read cluster-side ESO Nexus key provenance (`nexusEsoFingerprint`, `nexusEsoRef`,
    // `nexusStorage`) on `ConfigMap/ferrum-bastion-target` BEFORE computing storage retention so
    // a standalone promotion (e.g. `sqlite` -> `managed-postgres` or `referenced`) is included in
    // `effective_nexus_storages`, `nexus_may_use_managed_pg`, and surviving-PVC checks.
    let mut cm_eso_meta = match ex.target_binding_eso_metadata(tc) {
        Ok(m) => m,
        Err(e) => {
            a.act(
                name,
                format!(
                    "read ESO provenance from configmap {}: nothing was removed",
                    render::kubernetes::TARGET_BINDING_CM
                ),
                Err(e),
            );
            return false;
        }
    };
    let mut effective_nexus_storages = rm.nexus_storages.clone();
    if let Some(st) = &marker_storage {
        effective_nexus_storages.insert(st.clone());
    }
    if let Some(st) = &cm_eso_meta.nexus_storage {
        effective_nexus_storages.insert(st.clone());
    } else if cm_eso_meta.fingerprint.is_some() {
        effective_nexus_storages.insert("unknown-legacy".to_string());
    }
    let nexus_was_deployed = rm.releases.iter().any(|(n, _)| n == "ferrum-nexus")
        || rm.secrets.iter().any(|n| n == "ferrum-nexus-credentials")
        || rm.prior_nexus_recorded
        || nexus_marker_owned
        || cm_eso_meta.fingerprint.is_some()
        || owned_nexus_release
        || owned_nexus_creds_untyped_or_generated
        || owned_nexus_db_secret;
    // Check live pre-marker Nexus prior-use evidence BEFORE deciding storage retention.
    // Non-managed (`Adopted` / `External`) Nexus keys and confirmed `nexus-key-source=external`
    // Secrets never get a Bastion marker, so an owned `ferrum-nexus` release or `ferrum-nexus-db`
    // Secret alone does NOT indicate a pre-marker generated-key deployment in those modes unless
    // an owned generated/untyped `ferrum-nexus-credentials` Secret is actually present.
    let live_pre_marker_nexus_evidence = !nexus_marker_owned
        && (owned_nexus_creds_untyped_or_generated
            || (!nexus_layout_non_managed_creds
                && !owned_nexus_creds_confirmed_external
                && (owned_nexus_release || owned_nexus_db_secret)));
    let live_untyped_legacy_nexus =
        (nexus_marker_owned && marker_storage.is_none()) || live_pre_marker_nexus_evidence;
    let legacy_unknown_nexus_storage = effective_nexus_storages.contains("unknown-legacy")
        || (rm.prior_nexus_recorded
            && effective_nexus_storages.is_empty()
            && !rm.nexus_storage_pending)
        || (live_untyped_legacy_nexus
            && (!rm.established_nexus_history || effective_nexus_storages.is_empty()))
        || (!nexus_in_current_layout && nexus_was_deployed && effective_nexus_storages.is_empty());
    let current_layout_nexus_referenced = ex
        .ctx
        .eff
        .products
        .nexus
        .database
        .as_deref()
        .and_then(|k| ex.ctx.eff.databases.get(k))
        .is_some_and(|d| d.ownership == crate::model::Ownership::Referenced)
        || l.secrets.iter().any(|s| {
            s.name == "ferrum-nexus-db"
                && s.keys
                    .iter()
                    .any(|k| matches!(k.source, crate::secretplan::KeySource::DatabaseUrl(_)))
        });
    // Use deployed storage history (`effective_nexus_storages` / `legacy_unknown_nexus_storage`)
    // when available so an undeployed stack edit to a referenced database that never reached Nexus
    // does not falsely retain credentials and the namespace; fall back to the current layout only
    // when no deployed storage history is recorded.
    let nexus_uses_referenced_db = effective_nexus_storages.contains("referenced")
        || legacy_unknown_nexus_storage
        || (effective_nexus_storages.is_empty() && current_layout_nexus_referenced);
    // Historical Nexus storage may include managed PostgreSQL unless recorded/cluster metadata
    // establishes that Nexus only ever ran on non-managed-PostgreSQL backends (`sqlite` and/or
    // `referenced`).
    let nexus_only_non_managed_pg = !effective_nexus_storages.is_empty()
        && effective_nexus_storages
            .iter()
            .all(|s| s == "sqlite" || s == "referenced");
    let nexus_may_use_managed_pg = nexus_was_deployed && !nexus_only_non_managed_pg;
    let nexus_generated_key = matches!(
        ex.ctx.eff.secrets.get(crate::secretplan::NEXUS_SECRET_KEY),
        Some(crate::model::SecretRef::Generate(_))
    );
    let nexus_explicitly_external_key = nexus_in_current_layout
        && matches!(
            ex.ctx.eff.secrets.get(crate::secretplan::NEXUS_SECRET_KEY),
            Some(r) if !matches!(r, crate::model::SecretRef::Generate(_))
        );
    let nexus_deployed_generated_key = nexus_marker_owned
        || rm.nexus_key_fingerprint_recorded
        || (owned_nexus_creds_secret && owned_nexus_creds_source.as_deref() == Some("generated"));
    let marker_backfill_storage = if nexus_uses_referenced_db && !legacy_unknown_nexus_storage {
        Some("referenced")
    } else if legacy_unknown_nexus_storage {
        Some("unknown-legacy")
    } else if nexus_may_use_managed_pg {
        Some("managed-postgres")
    } else {
        Some("sqlite")
    };
    // Deployed generated-key evidence (live owned marker, recorded generated-key fingerprint, or
    // owned `ferrum-nexus-credentials` with `nexus-key-source=generated` / missing annotation)
    // always governs preservation. When absent, an external key reference in the current stack
    // disables key protection when:
    // - owned `ferrum-nexus-credentials` confirms `nexus-key-source=external`, OR
    // - `ferrum-nexus-credentials` is non-managed (`Adopted` / `External`) and no owned
    //   `ferrum-nexus-credentials` exists, OR
    // - `ferrum-nexus-credentials` is `Managed` (`file:`/`env:`), absent/foreign, and neither an
    //   owned `ferrum-nexus` Helm release nor an owned `ferrum-nexus-db` Secret exists.
    let nexus_confirmed_external_key =
        if nexus_explicitly_external_key && !nexus_deployed_generated_key && nexus_was_deployed {
            if owned_nexus_creds_confirmed_external {
                true
            } else if owned_nexus_creds_untyped_or_generated {
                false
            } else if nexus_layout_non_managed_creds {
                true
            } else {
                !owned_nexus_release && !owned_nexus_db_secret
            }
        } else {
            false
        };
    let nexus_needs_key_protection = nexus_deployed_generated_key
        || (nexus_was_deployed && !nexus_confirmed_external_key)
        || (!nexus_explicitly_external_key && nexus_generated_key);
    let mut marker_storage_persisted = marker_storage.is_some();
    // Backfill the durable `ferrum-nexus-key-marker` ConfigMap BEFORE tearing down releases or
    // deleting the namespace whenever legacy pre-marker Nexus evidence exists (even if Nexus was
    // omitted from the current layout and DeploymentRecord) and data is being kept or external
    // storage may survive, and upgrade any existing storage-less marker with known storage before
    // the DeploymentRecord can be discarded.
    let nexus_data_survives_preflight =
        !delete_data || (nexus_uses_referenced_db && nexus_needs_key_protection);
    let had_legacy_nexus_evidence =
        live_pre_marker_nexus_evidence || (nexus_deployed_generated_key && owned_nexus_release);
    let need_marker_write = nexus_data_survives_preflight
        && nexus_needs_key_protection
        && ((!nexus_marker_owned && had_legacy_nexus_evidence)
            || (nexus_marker_owned && !marker_storage_persisted));
    if need_marker_write {
        if !renew_lease(a, tc) {
            return false;
        }
        if let Err(e) = ex.ensure_nexus_key_marker(
            tc,
            &l.namespace,
            None,
            marker_backfill_storage,
            false,
            false,
        ) {
            a.act(
                name,
                format!(
                    "configmap {} (backfill)",
                    render::kubernetes::NEXUS_KEY_MARKER_CM
                ),
                Err(e),
            );
            return false;
        }
        nexus_marker_owned = true;
        marker_storage_persisted = true;
    }
    // For non-generated Kubernetes Nexus installations (ExternalSecret or legacy all-Adopted
    // deployments lacking a recorded `externalNexusKeyFingerprint`), capture and durably persist
    // the live `NEXUS_SECRET_KEY` fingerprint under the Lease BEFORE `helm uninstall` or
    // `destroy_rendered_objects` removes `Deployment/ferrum-nexus`, `ExternalSecret`, and its
    // materialized Secret. Fail closed (`BST-6113`) when an established installation whose data
    // survives teardown has no trustworthy key evidence or disagrees with cluster provenance.
    let (local_ext_fp, local_stored_eso_ref, local_eso_ref) =
        match state::DeploymentRecord::load(ex.ctx.state, ex.ctx.stack(), ex.ctx.env(), name) {
            Ok(r) => {
                let k = r.and_then(|r| r.kubernetes);
                let fp = k
                    .as_ref()
                    .and_then(|k| k.external_nexus_key_fingerprint.clone());
                let stored = k.as_ref().and_then(|k| k.external_nexus_eso_ref.clone());
                let eso = match stored.as_ref() {
                    Some(state::StoredEsoKeyRef::Structured(s)) => Some(s.clone()),
                    _ => None,
                };
                (fp, stored, eso)
            }
            Err(e) => {
                a.act(
                    name,
                    "read deployment record before external Nexus key capture: nothing was removed"
                        .into(),
                    Err(e),
                );
                return false;
            }
        };
    if let (Some(loc_fp), Some(cm_fp)) =
        (local_ext_fp.as_deref(), cm_eso_meta.fingerprint.as_deref())
        && loc_fp != cm_fp
    {
        a.act(
            name,
            "verify external Nexus key provenance before teardown: nothing was removed".into(),
            Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to destroy target {name}: local DeploymentRecord and ConfigMap {}/{} record conflicting ESO Nexus key fingerprints",
                    l.namespace,
                    render::kubernetes::TARGET_BINDING_CM
                ),
            )
            .with_hint(
                "reconcile which NEXUS_SECRET_KEY matches the Nexus database before destroying",
            )),
        );
        return false;
    }
    if let (Some(loc_stored), Some(cm_ref)) =
        (local_stored_eso_ref.as_ref(), cm_eso_meta.eso_ref.as_ref())
        && !loc_stored.consistent_with_cluster_ref(cm_ref)
    {
        a.act(
            name,
            "verify ESO mapping provenance before teardown: nothing was removed".into(),
            Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to destroy target {name}: local DeploymentRecord and ConfigMap {}/{} record conflicting ESO Nexus mappings",
                    l.namespace,
                    render::kubernetes::TARGET_BINDING_CM
                ),
            )),
        );
        return false;
    }
    let k8s_ext_fp_recorded = local_ext_fp.is_some();
    let nexus_es_obj = rm.objects.iter().find(|o| {
        o.kind == "ExternalSecret" && o.produces.as_deref() == Some("ferrum-nexus-credentials")
    });
    // Whenever a recorded ESO fingerprint or mapping exists (locally — including legacy
    // slash-joined refs — or on ConfigMap `ferrum-bastion-target`), verify any live ESO-owned
    // Secret and ExternalSecret against that provenance BEFORE uninstalling releases (even when
    // the local fingerprint is already recorded).
    let expected_eso_fp = local_ext_fp
        .as_deref()
        .or(cm_eso_meta.fingerprint.as_deref());
    let mut verified_legacy_live_ref: Option<state::EsoKeyRef> = None;
    if expected_eso_fp.is_some() || cm_eso_meta.eso_ref.is_some() || local_stored_eso_ref.is_some()
    {
        if let Some(es) = nexus_es_obj {
            match ex.live_owner(tc, &es.resource, &es.name) {
                Ok(exec::LiveOwner::Ours) => match ex.owned_nexus_external_secret_info(tc) {
                    Ok(Some((live_ref, _))) => {
                        let ref_conflict = if let Some(cm_ref) = cm_eso_meta.eso_ref.as_ref() {
                            &live_ref != cm_ref
                        } else if let Some(loc_stored) = local_stored_eso_ref.as_ref() {
                            !loc_stored.matches(&live_ref)
                        } else {
                            false
                        };
                        if ref_conflict {
                            a.act(
                                name,
                                "verify live ExternalSecret mapping against provenance: nothing was removed"
                                    .into(),
                                Err(BastionError::failure(
                                    "BST-6113",
                                    format!(
                                        "refusing to destroy target {name}: live ExternalSecret ferrum-nexus-credentials mapping disagrees with recorded ESO provenance"
                                    ),
                                )
                                .with_hint(
                                    "restore the original ExternalSecret mapping before destroying",
                                )),
                            );
                            return false;
                        }
                        if local_eso_ref.is_none()
                            && local_stored_eso_ref
                                .as_ref()
                                .is_some_and(|s| s.matches(&live_ref))
                        {
                            verified_legacy_live_ref = Some(live_ref);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        a.act(
                            name,
                            "inspect ExternalSecret ferrum-nexus-credentials mapping: nothing was removed"
                                .into(),
                            Err(e),
                        );
                        return false;
                    }
                },
                Ok(_) => {}
                Err(e) => {
                    a.act(
                        name,
                        format!(
                            "ExternalSecret {} (ownership): nothing was removed",
                            es.name
                        ),
                        Err(e),
                    );
                    return false;
                }
            }
        }
        if let Some(exp_fp) = expected_eso_fp
            && (nexus_creds_eso_owned
                || matches!(
                    ex.secret_owned_by_external_secret(
                        tc,
                        "ferrum-nexus-credentials",
                        "ferrum-nexus-credentials",
                    ),
                    Ok(true)
                ))
        {
            match ex.read_k8s_nexus_secret_key_fp(tc, &l.namespace, "ferrum-nexus-credentials") {
                Ok(Some(live_fp)) if live_fp != exp_fp => {
                    a.act(
                        name,
                        "verify live ESO Nexus key against recorded provenance: nothing was removed"
                            .into(),
                        Err(BastionError::failure(
                            "BST-6113",
                            format!(
                                "refusing to destroy target {name}: live ESO Secret {}/ferrum-nexus-credentials holds a NEXUS_SECRET_KEY that disagrees with recorded ESO provenance",
                                l.namespace
                            ),
                        )
                        .with_hint(
                            "restore the original NEXUS_SECRET_KEY in the remote secret store before destroying",
                        )),
                    );
                    return false;
                }
                Ok(_) => {}
                Err(e) => {
                    a.act(
                        name,
                        "verify live ESO Nexus key before teardown: nothing was removed".into(),
                        Err(e),
                    );
                    return false;
                }
            }
        }
    }
    // Once teardown has verified a slash-bearing legacy local ESO reference against structured
    // cluster provenance (or live ExternalSecret) and verified the live key, normalize the local
    // DeploymentRecord to the structured reference under the Lease BEFORE deleting the
    // ExternalSecret, so a subsequent unchanged redeploy does not fail closed with BST-6113.
    let verified_structured_ref = cm_eso_meta
        .eso_ref
        .as_ref()
        .or(verified_legacy_live_ref.as_ref());
    if local_eso_ref.is_none()
        && local_stored_eso_ref.is_some()
        && let Some(structured_ref) = verified_structured_ref
    {
        if !renew_lease(a, tc) {
            return false;
        }
        let norm_res = (|| -> Result<()> {
            if let Some(mut rec) =
                state::DeploymentRecord::load(ex.ctx.state, ex.ctx.stack(), ex.ctx.env(), name)?
                && let Some(k) = rec.kubernetes.as_mut()
            {
                k.external_nexus_eso_ref =
                    Some(state::StoredEsoKeyRef::Structured(structured_ref.clone()));
                rec.save(ex.ctx.state)?;
            }
            Ok(())
        })();
        if let Err(e) = norm_res {
            a.act(
                name,
                "normalize verified legacy ESO reference in DeploymentRecord: nothing was removed"
                    .into(),
                Err(e),
            );
            return false;
        }
    }
    // If local state already recorded an ESO Nexus fingerprint/ref while the cluster binding
    // lacked it, or teardown has stronger storage provenance (e.g. `referenced` / `unknown-legacy`
    // over `sqlite`), backfill/promote the cluster binding before teardown so fresh CI runners
    // keep durable provenance (including across later Edge-only teardowns).
    let effective_cm_storage = match (
        cm_eso_meta.fingerprint.as_deref(),
        cm_eso_meta.nexus_storage.as_deref(),
    ) {
        (Some(_), None) => Some("unknown-legacy"),
        (_, st) => st,
    };
    let promoted_cm_storage =
        exec::merge_target_binding_nexus_storage(effective_cm_storage, marker_backfill_storage);
    let backfill_eso_ref = local_eso_ref.as_ref().or(verified_legacy_live_ref.as_ref());
    let needs_cm_eso_sync = cm_eso_meta.fingerprint.is_none()
        || (cm_eso_meta.eso_ref.is_none() && backfill_eso_ref.is_some())
        || promoted_cm_storage != cm_eso_meta.nexus_storage;
    if let Some(loc_fp) = local_ext_fp.as_deref()
        && (local_stored_eso_ref.is_some()
            || nexus_es_obj.is_some()
            || cm_eso_meta.fingerprint.is_some())
        && needs_cm_eso_sync
    {
        if !renew_lease(a, tc) {
            return false;
        }
        if let Err(e) = ex.persist_target_binding_eso_metadata(
            tc,
            &l.namespace,
            loc_fp,
            backfill_eso_ref,
            promoted_cm_storage.as_deref(),
        ) {
            a.act(
                name,
                format!(
                    "backfill ESO provenance on configmap {}: nothing was removed",
                    render::kubernetes::TARGET_BINDING_CM
                ),
                Err(e),
            );
            return false;
        }
        cm_eso_meta.fingerprint = Some(loc_fp.to_string());
        if cm_eso_meta.eso_ref.is_none() {
            cm_eso_meta.eso_ref = backfill_eso_ref.cloned();
        }
        cm_eso_meta.nexus_storage = promoted_cm_storage;
    }
    let may_have_ext_nexus = !k8s_ext_fp_recorded
        && !nexus_deployed_generated_key
        && !nexus_marker_owned
        && (!nexus_needs_key_protection
            || nexus_layout_non_managed_creds
            || owned_nexus_creds_confirmed_external
            || nexus_es_obj.is_some());
    let mut pre_uninstall_owned_nexus_es = false;
    let mut pre_uninstall_live_eso_ref: Option<state::EsoKeyRef> = None;
    if may_have_ext_nexus {
        let pre_uninstall_live_dep_secret = match ex.owned_nexus_deployment_secret_key_secret(tc) {
            Ok(s) => s,
            Err(e) => {
                a.act(
                    name,
                    "inspect Deployment/ferrum-nexus secret reference: nothing was removed".into(),
                    Err(e),
                );
                return false;
            }
        };
        if let Some(es) = nexus_es_obj {
            pre_uninstall_owned_nexus_es = match ex.live_owner(tc, &es.resource, &es.name) {
                Ok(exec::LiveOwner::Ours) => true,
                Ok(_) => false,
                Err(e) => {
                    a.act(
                        name,
                        format!(
                            "ExternalSecret {} (ownership): nothing was removed",
                            es.name
                        ),
                        Err(e),
                    );
                    return false;
                }
            };
        }
        // Only treat Nexus as established when the Helm release, live Deployment, or synced
        // Secret actually exists. Exclude a pre-Helm first ESO attempt whose synced Secret held
        // an invalid (< 32 chars, BST-6112) or empty key and never reached `helm upgrade` (no
        // Helm release/history, no Deployment, no marker, no PVC, no recorded history/fingerprint),
        // so operators can cleanly destroy and recover without manual kubectl cleanup.
        let unusable_eso_key_only = !owned_nexus_release
            && pre_uninstall_live_dep_secret.is_none()
            && owned_nexus_creds_confirmed_external
            && nexus_creds_eso_owned
            && !nexus_marker_owned
            && !rm.established_nexus_history
            && !rm.nexus_key_fingerprint_recorded
            && matches!(ex.nexus_has_pvc(tc), Ok(false))
            && match ex.read_k8s_nexus_secret_key_fp(tc, &l.namespace, "ferrum-nexus-credentials") {
                Ok(None) => true,
                Err(e) if e.code == "BST-6112" => true,
                _ => false,
            };
        // Then only the Helm history tells such an attempt from a Nexus whose key was lost.
        let pre_helm_invalid_eso_only = unusable_eso_key_only
            && match ex.helm_nexus_ever_deployed(tc) {
                Ok(ever_deployed) => !ever_deployed,
                Err(e) => {
                    a.act(
                        name,
                        "check whether Nexus was ever deployed: nothing was removed".into(),
                        Err(e),
                    );
                    return false;
                }
            };
        let established_ext_nexus = (owned_nexus_release
            || pre_uninstall_live_dep_secret.is_some()
            || owned_nexus_creds_confirmed_external)
            && !pre_helm_invalid_eso_only;
        if pre_uninstall_owned_nexus_es && established_ext_nexus {
            match ex.owned_nexus_external_secret_info(tc) {
                Ok(Some((r, _))) => {
                    pre_uninstall_live_eso_ref = Some(r);
                }
                Ok(None) => {}
                Err(e) => {
                    a.act(
                        name,
                        "inspect ExternalSecret ferrum-nexus-credentials mapping: nothing was removed"
                            .into(),
                        Err(e),
                    );
                    return false;
                }
            }
        }
        // Capture and durably persist the verified key fingerprint (and ESO provenance ONLY for
        // ESO-owned `ferrum-nexus-credentials`) BEFORE `helm uninstall` for EVERY established
        // external/adopted Nexus deployment — including local storage with `--delete-data` where
        // PVCs might survive an interruption or failed deletion. If `--delete-data` later removes
        // all local data cleanly, `cmd_destroy` discards the record.
        if established_ext_nexus {
            let resolved: Result<Option<String>> =
                if let Some(sec) = pre_uninstall_live_dep_secret.clone() {
                    Ok(Some(sec))
                } else if owned_nexus_release {
                    ex.helm_nexus_existing_secret(tc)
                } else if owned_nexus_creds_confirmed_external {
                    Ok(Some("ferrum-nexus-credentials".to_string()))
                } else {
                    Ok(None)
                };
            let captured = resolved.and_then(|opt| match opt {
                Some(sec) => ex
                    .read_k8s_nexus_secret_key_fp(tc, &l.namespace, &sec)
                    .and_then(|fp_opt| {
                        fp_opt.map(|fp| (sec.clone(), fp)).ok_or_else(|| {
                            BastionError::failure(
                                "BST-6113",
                                format!(
                                    "refusing to destroy target {name}: established Nexus Secret {}/{sec} is missing a usable secret-key before teardown would erase the last key evidence",
                                    l.namespace
                                ),
                            )
                            .with_hint(
                                "restore the live Nexus secret-key in the cluster (or ensure External Secrets Operator has synced ferrum-nexus-credentials) so Bastion can persist its fingerprint before teardown",
                            )
                        })
                    }),
                None => Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "refusing to destroy target {name}: established Nexus installation has no identifiable deployed Secret from which to capture NEXUS_SECRET_KEY before teardown"
                    ),
                )),
            });
            match captured {
                Ok((selected_sec, fp)) => {
                    // Associate ESO provenance ONLY when the selected deployed Secret is actually
                    // `ferrum-nexus-credentials` owned by our ExternalSecret, or a Bastion-owned
                    // immutable pinned ESO Secret `ferrum-nexus-key-*` paired with an owned
                    // ExternalSecret or recorded cluster ESO provenance (never attach ESO
                    // provenance to an Adopted Secret).
                    let selected_is_eso = (selected_sec == "ferrum-nexus-credentials"
                        && (nexus_creds_eso_owned
                            || matches!(
                                ex.secret_owned_by_external_secret(
                                    tc,
                                    "ferrum-nexus-credentials",
                                    "ferrum-nexus-credentials",
                                ),
                                Ok(true)
                            )))
                        || (selected_sec.starts_with(exec::NEXUS_PINNED_SECRET_PREFIX)
                            && (pre_uninstall_owned_nexus_es || cm_eso_meta.fingerprint.is_some())
                            && matches!(
                                ex.live_owner(tc, "secret", &selected_sec),
                                Ok(exec::LiveOwner::Ours)
                            ));
                    let eso_ref_to_save = if selected_is_eso {
                        pre_uninstall_live_eso_ref
                            .clone()
                            .or_else(|| cm_eso_meta.eso_ref.clone())
                    } else {
                        None
                    };
                    if let Some(cluster_fp) = cm_eso_meta.fingerprint.as_deref()
                        && cluster_fp != fp
                    {
                        a.act(
                            name,
                            "verify live external Nexus key against cluster provenance: nothing was removed".into(),
                            Err(BastionError::failure(
                                "BST-6113",
                                format!(
                                    "refusing to destroy target {name}: live Secret {}/{selected_sec} holds a NEXUS_SECRET_KEY that disagrees with nexusEsoFingerprint recorded on ConfigMap {}/{}",
                                    l.namespace,
                                    l.namespace,
                                    render::kubernetes::TARGET_BINDING_CM
                                ),
                            )
                            .with_hint(
                                "restore the original NEXUS_SECRET_KEY in the remote secret store before destroying so local and cluster provenance stay consistent",
                            )),
                        );
                        return false;
                    }
                    if selected_is_eso
                        && let (Some(cluster_ref), Some(live_ref)) = (
                            cm_eso_meta.eso_ref.as_ref(),
                            pre_uninstall_live_eso_ref.as_ref(),
                        )
                        && cluster_ref != live_ref
                    {
                        a.act(
                            name,
                            "verify live ExternalSecret mapping against cluster provenance: nothing was removed".into(),
                            Err(BastionError::failure(
                                "BST-6113",
                                format!(
                                    "refusing to destroy target {name}: live ExternalSecret ferrum-nexus-credentials mapping disagrees with nexusEsoRef recorded on ConfigMap {}/{}",
                                    l.namespace,
                                    render::kubernetes::TARGET_BINDING_CM
                                ),
                            )),
                        );
                        return false;
                    }
                    if selected_is_eso {
                        if let Err(e) = ex.persist_target_binding_eso_metadata(
                            tc,
                            &l.namespace,
                            &fp,
                            eso_ref_to_save.as_ref(),
                            marker_backfill_storage,
                        ) {
                            a.act(
                                name,
                                format!(
                                    "persist ESO Nexus key fingerprint on configmap {}: nothing was removed",
                                    render::kubernetes::TARGET_BINDING_CM
                                ),
                                Err(e),
                            );
                            return false;
                        }
                        cm_eso_meta.fingerprint = Some(fp.clone());
                        if cm_eso_meta.eso_ref.is_none() {
                            cm_eso_meta.eso_ref = eso_ref_to_save.clone();
                        }
                        if let Some(st) = marker_backfill_storage
                            && cm_eso_meta.nexus_storage.is_none()
                        {
                            cm_eso_meta.nexus_storage = Some(st.to_string());
                        }
                    }
                    if let Err(e) = backfill_k8s_external_nexus_binding(
                        ex,
                        run,
                        tc,
                        fp,
                        eso_ref_to_save,
                        marker_backfill_storage,
                    ) {
                        a.act(
                            name,
                            "persist external Nexus key fingerprint before teardown: nothing was removed"
                                .into(),
                            Err(e),
                        );
                        return false;
                    }
                }
                Err(e) => {
                    a.act(
                        name,
                        "capture external Nexus key fingerprint before teardown: nothing was removed"
                            .into(),
                        Err(e),
                    );
                    return false;
                }
            }
        }
    }
    if !rel_names.is_empty() {
        let owned = &owned_releases;
        for (release, _) in rm.releases.iter().rev() {
            if owned.contains(release) {
                if !renew_lease(a, tc) {
                    return false;
                }
                let spec = tc.helm(&[
                    "uninstall",
                    release,
                    "--ignore-not-found",
                    "--wait",
                    "--timeout",
                    &format!("{}s", tc.timeout.as_secs()),
                ]);
                // A release that is still installed (or partly) keeps using its claims,
                // Secrets and ConfigMap: removing them now would break its running pods.
                if !a.run(name, &spec) {
                    a.skip(
                        name,
                        "remaining removals of this target".into(),
                        format!(
                            "not attempted: helm uninstall {release} failed, so its PersistentVolumeClaims, Secrets, ConfigMap and namespace are left in place; fix the cause and run destroy again"
                        ),
                    );
                    return false;
                }
            }
        }
        // PersistentVolumeClaims of the data-bearing releases, selected by this stack
        // environment's ownership labels as well (the charts put them on the claims), so claims
        // kept by an earlier destroy without --delete-data are found after their release is gone,
        // and a foreign release's claims never match.
        let data: Vec<&str> = rm
            .releases
            .iter()
            .filter(|(_, data)| *data)
            .map(|(n, _)| n.as_str())
            .collect();
        if delete_data && !data.is_empty() {
            if !renew_lease(a, tc) {
                return false;
            }
            let selector = format!(
                "app.kubernetes.io/instance in ({}),{}",
                data.join(","),
                tc.owner_selector
            );
            pvc_delete_ok = a.run(
                name,
                &tc.kubectl(&["delete", "pvc", "--ignore-not-found", "-l", &selector]),
            );
            if !pvc_delete_ok {
                nexus_pvc_survives = data.contains(&"ferrum-nexus");
                postgres_pvc_survives = data.contains(&"ferrum-postgres");
            }
            // Verify independent of Bastion ownership labels that no PVC for the removed
            // data-bearing releases still exists (for example a snapshot-restored claim missing
            // Bastion's labels that the label-filtered delete skipped with exit 0).
            match ex.list_pvcs_with_instance(tc) {
                Ok(remaining) => {
                    if data.contains(&"ferrum-nexus")
                        && remaining
                            .iter()
                            .any(|(n, inst)| inst == "ferrum-nexus" || n.contains("ferrum-nexus"))
                    {
                        nexus_pvc_survives = true;
                    }
                    if (data.contains(&"ferrum-postgres") || nexus_may_use_managed_pg)
                        && remaining.iter().any(|(n, inst)| {
                            inst == "ferrum-postgres" || n.contains("ferrum-postgres")
                        })
                    {
                        postgres_pvc_survives = true;
                    }
                }
                Err(e) => {
                    a.act(
                        name,
                        "verify remaining PersistentVolumeClaims".into(),
                        Err(e),
                    );
                    if data.contains(&"ferrum-nexus") {
                        nexus_pvc_survives = true;
                    }
                    if data.contains(&"ferrum-postgres") || nexus_may_use_managed_pg {
                        postgres_pvc_survives = true;
                    }
                }
            }
            let nexus_data_pvc_survives_now =
                nexus_pvc_survives || (postgres_pvc_survives && nexus_may_use_managed_pg);
            if nexus_data_pvc_survives_now
                && nexus_needs_key_protection
                && ((!nexus_marker_owned && had_legacy_nexus_evidence)
                    || (nexus_marker_owned && !marker_storage_persisted))
                && renew_lease(a, tc)
            {
                if let Err(e) = ex.ensure_nexus_key_marker(
                    tc,
                    &l.namespace,
                    None,
                    marker_backfill_storage,
                    false,
                    false,
                ) {
                    a.act(
                        name,
                        format!(
                            "configmap {} (backfill)",
                            render::kubernetes::NEXUS_KEY_MARKER_CM
                        ),
                        Err(e),
                    );
                } else {
                    nexus_marker_owned = true;
                    marker_storage_persisted = true;
                }
            }
        }
    }
    if !destroy_rendered_objects(a, tc, &l.namespace, &rm.objects) {
        return false;
    }
    // If Nexus was omitted from the current layout and DeploymentRecord, still check for surviving
    // Nexus/backing-PostgreSQL PVCs before deciding whether Nexus credentials, marker, and
    // namespace may be deleted.
    if delete_data
        && nexus_was_deployed
        && (nexus_needs_key_protection || cm_eso_meta.fingerprint.is_some())
        && !rm
            .releases
            .iter()
            .any(|(n, is_data)| *is_data && n == "ferrum-nexus")
    {
        match ex.list_pvcs_with_instance(tc) {
            Ok(remaining) => {
                if remaining
                    .iter()
                    .any(|(n, inst)| inst == "ferrum-nexus" || n.contains("ferrum-nexus"))
                {
                    nexus_pvc_survives = true;
                }
                if nexus_may_use_managed_pg
                    && remaining
                        .iter()
                        .any(|(n, inst)| inst == "ferrum-postgres" || n.contains("ferrum-postgres"))
                {
                    postgres_pvc_survives = true;
                }
            }
            Err(e) => {
                a.act(
                    name,
                    "verify remaining Nexus PersistentVolumeClaims".into(),
                    Err(e),
                );
                nexus_pvc_survives = true;
            }
        }
    }
    let has_postgres_data = rm
        .releases
        .iter()
        .any(|(r, is_data)| *is_data && r == "ferrum-postgres");
    // When Nexus uses (or historically used) managed PostgreSQL (or unknown legacy storage), a
    // surviving PostgreSQL PVC holds Nexus's encrypted database, so `ferrum-nexus-credentials`
    // and `ferrum-nexus-key-marker` must survive alongside it too.
    let nexus_data_pvc_survives =
        nexus_pvc_survives || (postgres_pvc_survives && nexus_may_use_managed_pg);
    let keep_nexus_for_ref_db = nexus_uses_referenced_db && nexus_needs_key_protection;
    let keep_nexus_creds = !delete_data || nexus_data_pvc_survives || keep_nexus_for_ref_db;
    if keep_nexus_creds
        && nexus_marker_owned
        && !marker_storage_persisted
        && renew_lease(a, tc)
        && let Err(e) = ex.ensure_nexus_key_marker(
            tc,
            &l.namespace,
            None,
            marker_backfill_storage,
            false,
            false,
        )
    {
        a.act(
            name,
            format!(
                "configmap {} (storage metadata)",
                render::kubernetes::NEXUS_KEY_MARKER_CM
            ),
            Err(e),
        );
        return false;
    }
    let keep_postgres_data = has_postgres_data && (!delete_data || postgres_pvc_survives);
    if delete_data && (postgres_pvc_survives || nexus_pvc_survives || !pvc_delete_ok) {
        a.kept_k8s_data.insert(name.to_string());
    }
    // If PostgreSQL data survives and `ferrum-postgres-credentials` is absent OR lacks a usable
    // `postgres-password` key (checked without reading secret bytes), also preserve owned
    // managed-database URL Secrets (`ferrum-edge-db`, `ferrum-nexus-db`) so the last surviving
    // recovery copies of generated `postgresPassword` are not erased.
    let pg_primary_present = keep_postgres_data
        && matches!(
            ex.live_owner(tc, "secret", "ferrum-postgres-credentials"),
            Ok(exec::LiveOwner::Ours)
        )
        && matches!(
            ex.secret_has_nonempty_key(tc, "ferrum-postgres-credentials", "postgres-password"),
            Ok(true)
        );
    let keep_pg_url_fallback = keep_postgres_data && !pg_primary_present;
    // Check live deployed provenance (`bastion.ferrumedge.com/managed-db-url`) on owned URL
    // Secrets instead of trusting the current (possibly undeployed) stack layout: only confirmed
    // `"false"` (referenced external DB URL) may be deleted while PostgreSQL data survives and
    // `ferrum-postgres-credentials` is absent/unusable; `"true"` or unknown legacy provenance is
    // retained.
    let mut kept_pg_url_secrets: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    let mut unreadable_pg_url_secrets: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    if keep_pg_url_fallback {
        for url_sec in ["ferrum-edge-db", "ferrum-nexus-db"] {
            if !rm.secrets.iter().any(|s| s == url_sec) {
                continue;
            }
            match ex.live_owner(tc, "secret", url_sec) {
                Ok(exec::LiveOwner::Ours) => {
                    match ex.secret_annotation(tc, url_sec, exec::MANAGED_DB_URL_ANNOTATION) {
                        Ok(Some(v)) if v == "false" => {}
                        Ok(_) => {
                            kept_pg_url_secrets.insert(url_sec.to_string());
                        }
                        Err(e) => {
                            a.act(name, format!("secret {url_sec} (provenance)"), Err(e));
                            a.keep(name, format!("secret {url_sec} (provenance unreadable)"));
                            if delete_data {
                                a.kept_k8s_data.insert(name.to_string());
                            }
                            unreadable_pg_url_secrets.insert(url_sec.to_string());
                        }
                    }
                }
                Ok(exec::LiveOwner::Absent) | Ok(exec::LiveOwner::Foreign(_)) => {}
                Err(e) => {
                    a.act(name, format!("secret {url_sec} (ownership)"), Err(e));
                    a.keep(name, format!("secret {url_sec} (ownership unreadable)"));
                    if delete_data {
                        a.kept_k8s_data.insert(name.to_string());
                    }
                    unreadable_pg_url_secrets.insert(url_sec.to_string());
                }
            }
        }
    }
    let mut objects: Vec<(&str, String)> =
        rm.secrets.iter().map(|n| ("secret", n.clone())).collect();
    if keep_nexus_creds
        && owned_nexus_creds_secret
        && !rm.secrets.iter().any(|s| s == "ferrum-nexus-credentials")
    {
        objects.push(("secret", "ferrum-nexus-credentials".to_string()));
    }
    if nexus_was_deployed || nexus_es_obj.is_some() || cm_eso_meta.fingerprint.is_some() {
        match ex.list_owned_nexus_pinned_secrets(tc) {
            Ok(pinned_secs) => {
                for sec in pinned_secs {
                    if !objects.iter().any(|(k, n)| *k == "secret" && n == &sec) {
                        objects.push(("secret", sec));
                    }
                }
            }
            Err(e) => {
                a.act(name, "list pinned Nexus key Secrets".into(), Err(e));
                a.keep(name, "secret ferrum-nexus-key-* (listing failed)".into());
            }
        }
    }
    if rm.config_map {
        objects.push(("configmap", render::kubernetes::CONFIG_MAP.to_string()));
    }
    let cm_retains_eso_ref_db = cm_eso_meta.fingerprint.is_some()
        && matches!(
            cm_eso_meta.nexus_storage.as_deref(),
            None | Some("referenced") | Some("unknown-legacy")
        );
    let keep_eso_ref_binding =
        (nexus_uses_referenced_db && !nexus_needs_key_protection) || cm_retains_eso_ref_db;
    let delete_target_binding = delete_data
        && pvc_delete_ok
        && !nexus_pvc_survives
        && !postgres_pvc_survives
        && !keep_nexus_creds
        && !keep_eso_ref_binding
        && !keep_postgres_data
        && kept_pg_url_secrets.is_empty();
    if delete_target_binding {
        // Delete the namespace target-binding ConfigMap ONLY on full `--delete-data` teardown
        // with no surviving PVCs, referenced external DB ESO provenance, or credentials (keep it
        // on data-keeping destroys and surviving-data teardowns so another target cannot hijack
        // the retained namespace and fresh CI runners retain `nexusEsoFingerprint`).
        objects.push((
            "configmap",
            render::kubernetes::TARGET_BINDING_CM.to_string(),
        ));
    } else if delete_data && (nexus_pvc_survives || postgres_pvc_survives || !pvc_delete_ok) {
        a.keep(
            name,
            format!("configmap {}", render::kubernetes::TARGET_BINDING_CM),
        );
    } else if delete_data && keep_eso_ref_binding {
        a.keep_namespace_only(
            name,
            format!("configmap {}", render::kubernetes::TARGET_BINDING_CM),
        );
    }
    if !keep_nexus_creds {
        // Delete the durable Nexus key-use marker ConfigMap ONLY when Nexus data is actually
        // removed (`delete_data`, no surviving Nexus or backing PostgreSQL PVCs, not a referenced
        // external DB).
        objects.push((
            "configmap",
            render::kubernetes::NEXUS_KEY_MARKER_CM.to_string(),
        ));
    } else if delete_data && nexus_marker_owned {
        // On `--delete-data`, explicitly report and register the already-confirmed (or freshly
        // backfilled) owned marker as kept so `destroy_namespace` never deletes the namespace out
        // from under it or a retained `ferrum-nexus-credentials` Secret. When kept solely because
        // of a referenced external database, protect only the namespace (not managed database
        // blueprint teardown via BST-5309).
        let reason = if !pvc_delete_ok {
            "kept because PVC deletion failed; managed Nexus data may still exist"
        } else if nexus_data_pvc_survives {
            "kept because a Nexus or backing PostgreSQL PersistentVolumeClaim still exists in the namespace"
        } else {
            "kept because Nexus uses a referenced external database that --delete-data does not delete; remove configmap ferrum-nexus-key-marker and secret ferrum-nexus-credentials manually once the external Nexus schema is dropped"
        };
        a.skip(
            name,
            format!("configmap {}", render::kubernetes::NEXUS_KEY_MARKER_CM),
            reason.into(),
        );
        if nexus_data_pvc_survives {
            a.kept_k8s_data.insert(name.to_string());
            a.keep(
                name,
                format!("configmap {}", render::kubernetes::NEXUS_KEY_MARKER_CM),
            );
        } else {
            a.keep_namespace_only(
                name,
                format!("configmap {}", render::kubernetes::NEXUS_KEY_MARKER_CM),
            );
        }
    }
    let mut owned_by_kind: Vec<(&str, Vec<String>)> = Vec::new();
    for (kind, obj) in objects {
        if kind == "secret" && unreadable_pg_url_secrets.contains(&obj) {
            continue;
        }
        let is_kept_nexus = kind == "secret"
            && (obj == "ferrum-nexus-credentials"
                || obj.starts_with(exec::NEXUS_PINNED_SECRET_PREFIX))
            && keep_nexus_creds;
        let is_kept_pg =
            kind == "secret" && obj == "ferrum-postgres-credentials" && keep_postgres_data;
        let is_kept_pg_url = kind == "secret" && kept_pg_url_secrets.contains(&obj);
        if is_kept_nexus || is_kept_pg || is_kept_pg_url {
            let reason = if is_kept_nexus {
                if !delete_data {
                    "kept with Nexus data (pass --delete-data to remove it)"
                } else if !pvc_delete_ok {
                    "kept because PVC deletion failed; managed Nexus data may still exist"
                } else if nexus_data_pvc_survives {
                    "kept because a Nexus or backing PostgreSQL PersistentVolumeClaim still exists in the namespace"
                } else {
                    "kept because Nexus uses a referenced external database that --delete-data does not delete; delete secret ferrum-nexus-credentials manually once the external Nexus schema is dropped"
                }
            } else if is_kept_pg {
                if !delete_data {
                    "kept with PostgreSQL data (pass --delete-data to remove it)"
                } else if !pvc_delete_ok {
                    "kept because PVC deletion failed; managed PostgreSQL data may still exist"
                } else {
                    "kept because a PostgreSQL PersistentVolumeClaim still exists in the namespace"
                }
            } else {
                "kept with PostgreSQL data because ferrum-postgres-credentials is absent or missing postgres-password and this URL holds a recovery copy"
            };
            match ex.live_owner(tc, kind, &obj) {
                Ok(exec::LiveOwner::Ours) => {
                    a.kept_k8s_secrets
                        .entry(name.to_string())
                        .or_default()
                        .insert(obj.clone());
                    a.skip(name, format!("{kind} {obj}"), reason.into());
                    if delete_data {
                        if is_kept_nexus && !nexus_data_pvc_survives {
                            a.keep_namespace_only(name, format!("{kind} {obj}"));
                        } else {
                            a.kept_k8s_data.insert(name.to_string());
                            a.keep(name, format!("{kind} {obj}"));
                        }
                    }
                }
                Ok(exec::LiveOwner::Absent) => {}
                Ok(exec::LiveOwner::Foreign(d)) => {
                    a.skip(
                        name,
                        format!("{kind} {obj}"),
                        format!(
                            "not created by Bastion for this stack environment ({d}): left in place"
                        ),
                    );
                    a.keep(name, format!("{kind} {obj}"));
                }
                Err(e) => {
                    a.act(name, format!("{kind} {obj} (ownership)"), Err(e));
                    a.keep(name, format!("{kind} {obj} (ownership unreadable)"));
                }
            }
            continue;
        }
        match ex.live_owner(tc, kind, &obj) {
            Ok(exec::LiveOwner::Ours) => match owned_by_kind.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, v)) => v.push(obj),
                None => owned_by_kind.push((kind, vec![obj])),
            },
            Ok(exec::LiveOwner::Absent) => {}
            Ok(exec::LiveOwner::Foreign(d)) => {
                a.skip(
                    name,
                    format!("{kind} {obj}"),
                    format!(
                        "not created by Bastion for this stack environment ({d}): left in place"
                    ),
                );
                a.keep(name, format!("{kind} {obj}"));
            }
            Err(e) => {
                a.act(name, format!("{kind} {obj} (ownership)"), Err(e));
                a.keep(name, format!("{kind} {obj} (ownership unreadable)"));
            }
        }
    }
    for (kind, objs) in &owned_by_kind {
        if !renew_lease(a, tc) {
            return false;
        }
        let mut args: Vec<&str> = vec!["delete", kind, "--ignore-not-found"];
        args.extend(objs.iter().map(String::as_str));
        a.run(name, &tc.kubectl(&args));
    }
    if delete_data && rm.create_namespace {
        let kept = a.kept_for_namespace(name);
        return destroy_namespace(a, tc, &l.namespace, &kept);
    }
    if delete_data && rm.namespace_recorded {
        a.skip(
            name,
            format!("namespace {}", l.namespace),
            "left in place: kubernetes.createNamespace is false, so Bastion never deletes it, although a deployment of this stack environment created it; delete it yourself once nothing else uses it".into(),
        );
    }
    false
}

/// Remove the ExternalSecrets and Certificates of the rendered `manifests/` (what a deployment
/// of the target directory applied), and the `recorded` ones the render no longer has, before
/// the other Secrets, so their controllers stop
/// writing: each only when it carries this stack environment's ownership labels, then the
/// Secret its controller wrote for it (read before the object goes; an ExternalSecret's also
/// goes by garbage collection, cert-manager leaves a Certificate's behind). Before Bastion's
/// Certificate is deleted, the Secret cert-manager issued for it gets this stack environment's
/// ownership labels ([`exec::Executor::claim_secret`], at the resourceVersion of that read):
/// once the Certificate is gone nothing else shows who the Secret belongs to, so a retry after
/// a failed Secret delete still removes it. When the labels cannot be added, or who wrote the
/// Secret cannot be read, the object is not deleted (a later destroy reads, labels and removes
/// both). Anything else is reported `skipped` and recorded with [`Actions::keep`]. Returns false
/// when the Lease was lost.
fn destroy_rendered_objects(
    a: &mut Actions,
    tc: &TargetCtx,
    ns: &str,
    recorded: &[exec::RenderedObject],
) -> bool {
    let ex = a.ex;
    let name = tc.target.name.as_str();
    let objects = match ex
        .deployed_manifests(tc)
        .and_then(|files| ex.rendered_objects(tc, &files))
    {
        Ok(mut o) => {
            for r in recorded {
                if !o
                    .iter()
                    .any(|x| x.resource == r.resource && x.name == r.name)
                {
                    o.push(r.clone());
                }
            }
            o
        }
        Err(e) => {
            a.act(
                name,
                "ExternalSecrets and Certificates of manifests/: nothing of them was removed"
                    .into(),
                Err(e),
            );
            a.keep(name, "the objects of manifests/ (unreadable)".into());
            return true;
        }
    };
    for o in &objects {
        let what = o.display(ns);
        let owner = match ex.live_owner(tc, &o.resource, &o.name) {
            Ok(x) => x,
            Err(e) => {
                a.act(name, format!("{what} (ownership)"), Err(e));
                a.keep(name, format!("{what} (ownership unreadable)"));
                continue;
            }
        };
        if let exec::LiveOwner::Foreign(d) = &owner {
            a.skip(
                name,
                what.clone(),
                format!("not created by Bastion for this stack environment ({d}): left in place"),
            );
            a.keep(name, what);
            continue;
        }
        let ours = owner == exec::LiveOwner::Ours;
        // Who wrote its Secret, read while the object still exists. When that read fails, the
        // object stays too: once it is gone, nothing may show who wrote the Secret, so a later
        // destroy could no longer remove it.
        let origin = match &o.produces {
            None => None,
            Some(s) => match ex.secret_origin(tc, s) {
                Ok(x) => Some((s.as_str(), x)),
                Err(e) => {
                    let action = if ours {
                        format!("Secret {ns}/{s} (origin): {what} left in place")
                    } else {
                        format!("Secret {ns}/{s} (origin)")
                    };
                    a.act(name, action, Err(e));
                    a.keep(name, format!("secret {s} (origin unreadable)"));
                    if ours {
                        a.keep(name, what);
                    }
                    continue;
                }
            },
        };
        if ours {
            if !renew_lease(a, tc) {
                return false;
            }
            // Keep the evidence that cert-manager wrote the Secret for Bastion's Certificate on
            // the Secret itself before the Certificate goes; if that fails, keep both.
            if o.kind == "Certificate"
                && let Some((
                    secret,
                    org @ exec::SecretOrigin::Other {
                        resource_version, ..
                    },
                )) = &origin
                && org.written_for(o)
                && !a.run(name, &ex.claim_secret(tc, secret, resource_version))
            {
                continue;
            }
            // A failed delete leaves the object, and the Secret it keeps writing, in place.
            if !a.run(
                name,
                &tc.kubectl(&["delete", &o.resource, &o.name, "--ignore-not-found"]),
            ) {
                continue;
            }
        }
        let Some((secret, origin)) = origin else {
            continue;
        };
        let written = origin.written_for(o);
        let delete = match origin {
            exec::SecretOrigin::Absent => false,
            exec::SecretOrigin::Ours => true,
            _ if ours && written => true,
            // Owned by an ExternalSecret that is gone: the garbage collector removes it.
            _ if written && o.kind == "ExternalSecret" => false,
            _ => {
                a.skip(
                    name,
                    format!("Secret {secret}"),
                    if written {
                        format!("issued for {what}, which no longer exists, and without this stack environment's ownership labels, so who wrote it cannot be verified: left in place")
                    } else {
                        format!("neither created by Bastion for this stack environment nor written for {what}: left in place")
                    },
                );
                a.keep(name, format!("secret {secret}"));
                false
            }
        };
        if !delete {
            continue;
        }
        if !renew_lease(a, tc) {
            return false;
        }
        a.run(
            name,
            &tc.kubectl(&["delete", "secret", secret, "--ignore-not-found"]),
        );
    }
    true
}

/// At most `n` entries of `items`, then how many more.
fn first_of(items: &[String], n: usize) -> String {
    let mut s = items.iter().take(n).cloned().collect::<Vec<_>>().join(", ");
    if items.len() > n {
        s.push_str(&format!(" and {} more", items.len() - n));
    }
    s
}

/// Delete the namespace Bastion created (`destroy --delete-data`, and only while the stack has
/// `kubernetes.createNamespace`), only when it carries this stack environment's ownership
/// labels, this destroy left nothing of another owner in it (`kept`), and a fresh listing finds
/// no object without those labels; a listing that fails or cannot be parsed keeps it (fail
/// closed). The Lease is renewed before that listing, so the DELETE is the next call after the
/// listing that found the namespace clean. That listing is one API list per resource type, one
/// after another, and Kubernetes cannot fence other writers out of a namespace: an object
/// another writer creates from the start of the listing to the DELETE (in a type already
/// listed) is deleted with it (documented in the threat model). Returns whether it was deleted.
fn destroy_namespace(a: &mut Actions, tc: &TargetCtx, ns: &str, kept: &[String]) -> bool {
    let ex = a.ex;
    let name = tc.target.name.as_str();
    let action = format!("namespace {ns}");
    if !kept.is_empty() {
        a.skip(
            name,
            action,
            format!(
                "left in place: it holds objects this destroy did not remove ({}), which deleting it would delete",
                first_of(kept, 10)
            ),
        );
        return false;
    }
    // Renewed here, not between the listing and the delete: nothing may widen that window.
    if !renew_lease(a, tc) {
        return false;
    }
    match ex.live_owner(tc, "namespace", ns) {
        Ok(exec::LiveOwner::Ours) => {}
        Ok(exec::LiveOwner::Absent) => return true,
        Ok(exec::LiveOwner::Foreign(d)) => {
            a.skip(
                name,
                action,
                format!("not created by Bastion for this stack environment ({d}): left in place"),
            );
            return false;
        }
        Err(e) => {
            a.act(name, format!("{action} (ownership)"), Err(e));
            return false;
        }
    }
    match ex.foreign_objects(tc) {
        Err(e) => {
            a.act(
                name,
                format!("{action}: left in place, its remaining objects could not be listed"),
                Err(e),
            );
            return false;
        }
        Ok(left) if !left.is_empty() => {
            a.skip(
                name,
                action,
                format!(
                    "left in place: it still holds objects without this stack environment's ownership labels ({}), which deleting it would delete",
                    first_of(&left, 10)
                ),
            );
            return false;
        }
        Ok(_) => {}
    }
    a.run(
        name,
        &tc.kubectl(&["delete", "namespace", ns, "--ignore-not-found"]),
    )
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

/// The ansible-core version in `ansible-playbook --version`: the first line is `ansible-playbook
/// [core 2.17.1]` (`ansible-playbook 2.9.27` before ansible-core). The other lines name paths and
/// the Python version, which say nothing about Ansible.
fn ansible_version(text: &str) -> Option<String> {
    let rest = text
        .lines()
        .find_map(|l| l.strip_prefix("ansible-playbook "))?
        .trim_start();
    let rest = rest.strip_prefix("[core").unwrap_or(rest).trim_start();
    version_of(rest.split([' ', ']']).next()?)
}

/// The client version in `kubectl version --client -o json`.
fn kubectl_version(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    version_of(v.pointer("/clientVersion/gitVersion")?.as_str()?)
}

/// Time limit of each version command `doctor` runs.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// What a tool's version command showed.
struct ToolProbe {
    found: bool,
    version: Option<String>,
    /// Why the tool does not meet its requirement; `None` when it does.
    problem: Option<String>,
}

/// Run a tool's version command. Only a command that succeeds, and prints a version at or above
/// `minimum` when there is one, meets the requirement: whatever cannot be read is a problem.
fn probe_tool(
    s: &Session,
    program: &str,
    args: &[&str],
    minimum: Option<&str>,
    read: fn(&str) -> Option<String>,
) -> Result<ToolProbe> {
    let spec = CommandSpec::new(program, args.iter().copied()).timeout(PROBE_TIMEOUT);
    let failed = |found: bool, problem: String| ToolProbe {
        found,
        version: None,
        problem: Some(problem),
    };
    let out = match s.runner.run(&spec) {
        Ok(out) => out,
        Err(e @ RunError::NotFound(_)) => return Ok(failed(false, e.to_string())),
        Err(e @ RunError::Io(_)) => {
            return Ok(failed(
                true,
                format!("`{}` cannot run: {e}", spec.display()),
            ));
        }
        // The operator stopped doctor: that says nothing about the tool.
        Err(e @ RunError::Interrupted(_)) => {
            return Err(BastionError::failure("BST-6005", e.to_string()));
        }
    };
    if !out.success() {
        let why = match out.status {
            _ if out.timed_out => format!("did not finish within {} s", PROBE_TIMEOUT.as_secs()),
            Some(code) => format!("failed with exit status {code}"),
            None => "was killed".to_string(),
        };
        return Ok(failed(true, format!("`{}` {why}", spec.display())));
    }
    let version = read(&out.stdout).or_else(|| match minimum {
        // A number in a warning is not evidence that a minimum is met.
        Some(_) => None,
        None => read(&out.stderr),
    });
    let problem = match (&version, minimum) {
        (Some(v), Some(m)) if !crate::util::version_at_least(v, m) => {
            Some(format!("version {v} is older than the minimum {m}"))
        }
        (None, Some(m)) => Some(format!(
            "`{}` printed no version to compare with the minimum {m}",
            spec.display()
        )),
        _ => None,
    };
    Ok(ToolProbe {
        found: true,
        version,
        problem,
    })
}

/// The stack whose requirements `doctor` checks, with its selected environments. `None` (a plain
/// tool inventory, nothing required) only when no stack was asked for: no `--stack`, `--env` or
/// `--target`, and no stack file at the default path. Any other stack that cannot be read or is
/// invalid is an error, because its requirements are not known.
fn doctor_stack(s: &Session, catalog: &Catalog) -> Result<Option<(LoadedStack, Vec<Effective>)>> {
    let g = s.g();
    let requested = g.stack_given
        || g.stack != Path::new(crate::cli::DEFAULT_STACK)
        || g.env.is_some()
        || !g.targets.is_empty();
    let absent = std::fs::symlink_metadata(&g.stack)
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    if absent && !requested {
        return Ok(None);
    }
    let loaded = load::load(&g.stack)?;
    if let Some(env) = &g.env {
        loaded.environment(env)?;
    }
    let mut effectives = load::Effectives::new(&loaded, catalog);
    let diags = validate::validate_stack_with(&loaded, catalog, g.env.as_deref(), &mut effectives);
    if diags.iter().any(Diagnostic::is_error) {
        return Err(BastionError::from_diagnostics(
            format!(
                "{} is not valid, so the tools it requires are not known",
                loaded.path.display()
            ),
            diags,
        ));
    }
    let effs = s.environments(&loaded, &mut effectives)?;
    Ok(Some((loaded, effs)))
}

fn cmd_doctor(s: &Session) -> Result<Report> {
    let catalog = Catalog::load()?;
    let (stack, effs) = match doctor_stack(s, &catalog)? {
        Some((l, e)) => (Some(l), e),
        None => (None, Vec::new()),
    };
    let targets: Vec<&Target> = effs.iter().flat_map(|e| s.selected(e)).collect();
    let uses = |t: TargetType| targets.iter().any(|x| x.kind == t);
    let infra_tools: Vec<String> = targets
        .iter()
        .filter_map(|t| t.managed_infra().map(|i| i.tool().to_string()))
        .collect();
    let secret_kinds: Vec<&str> = effs
        .iter()
        .flat_map(|e| s.selected(e).into_iter().map(move |t| (e, t)))
        .flat_map(|(e, t)| secretplan::read_refs(e, t))
        .map(|r| r.kind())
        .collect();
    // Verification runs Anvil only where Bastion has a proxy address to test (`Exec::proxy_url`).
    let anvil = effs.iter().any(|e| {
        e.products.anvil.acceptance.unwrap_or(false)
            && s.selected(e)
                .iter()
                .any(|t| crate::exec::no_proxy_address(e, t).is_none())
    });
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
            // Not for the hosts a blueprint installs through cloud-init.
            targets
                .iter()
                .any(|t| t.kind == TargetType::Vm && !render::vm::blueprint_installed(t)),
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
        ("anvil", "anvil", vec!["--version"], anvil),
    ];
    let mut rows = Vec::new();
    let mut human = String::new();
    let mut fail = false;
    let mut add = |id: &str, program: &str, required: bool, minimum: Option<&str>, p: ToolProbe| {
        let ok = p.problem.is_none();
        fail |= required && !ok;
        human.push_str(&format!(
            "{:<4} {:<14} {:<10} {:<12} min {:<8} {program}{}\n",
            match &p {
                _ if ok => "ok",
                ToolProbe { found: false, .. } => "--",
                ToolProbe {
                    version: Some(_), ..
                } => "OLD",
                _ => "FAIL",
            },
            id,
            if required { "required" } else { "optional" },
            p.version
                .as_deref()
                .unwrap_or(if p.found { "?" } else { "missing" }),
            minimum.unwrap_or("-"),
            match &p.problem {
                Some(why) if p.found => format!(" ({why})"),
                _ => String::new(),
            }
        ));
        rows.push(json!({"tool": id, "program": program, "required": required, "found": p.found, "version": p.version, "minimum": minimum, "ok": ok, "problem": p.problem}));
    };
    for (id, prog, args, required) in tools {
        let read = match id {
            "kubectl" => kubectl_version,
            "ansible-core" => ansible_version,
            _ => version_of,
        };
        let minimum = catalog.tool_minimum(id);
        let probe = probe_tool(s, prog, &args, minimum, read)?;
        add(id, prog, required, minimum, probe);
    }
    let mut compose = None;
    if uses(TargetType::Compose) || stack.is_none() {
        // The Compose version (plugin or standalone binary) against the catalog minimum: the
        // bundle relies on Compose features newer than the Engine check alone guarantees.
        let minimum = catalog.tool_minimum("compose");
        let probe = match exec::detect_compose(s.runner) {
            Ok(c) => {
                let mut args: Vec<&str> = c.iter().skip(1).map(String::as_str).collect();
                args.extend(["version", "--short"]);
                let program = c.first().map_or("docker-compose", String::as_str);
                let probe = probe_tool(s, program, &args, minimum, version_of)?;
                compose = Some(c.join(" "));
                probe
            }
            Err(e) if e.code == "BST-6005" => return Err(e),
            Err(e) => ToolProbe {
                found: false,
                version: None,
                problem: Some(e.message),
            },
        };
        add(
            "compose",
            compose.as_deref().unwrap_or("docker compose"),
            uses(TargetType::Compose),
            minimum,
            probe,
        );
    }
    human.push_str(&format!(
        "compose: {}\n",
        compose.as_deref().unwrap_or("not found")
    ));
    if stack.is_none() {
        human.push_str("no stack file: tool versions only, nothing is required\n");
    }
    Ok(report(
        "DoctorReport",
        json!({"stack": stack.as_ref().map(|l| l.name().to_string()), "ok": !fail, "compose": compose, "tools": rows}),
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
    for eff in s.environments(&loaded, &mut load::Effectives::new(&loaded, &catalog))? {
        let name = &eff.env.name;
        human.push_str(&format!(
            "{name}{}\n",
            if eff.protected() { " (protected)" } else { "" }
        ));
        let mut targets = Vec::new();
        for t in s.selected(&eff) {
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
        // The order `plan` and `deploy` use, limited to the selected targets.
        let waves = plan::schedule(&eff, &s.g().targets);
        for (i, w) in waves.iter().enumerate() {
            human.push_str(&format!("  wave {}: {}\n", i + 1, w.join(", ")));
        }
        envs.push(json!({"name": name, "protected": eff.protected(), "promotesFrom": eff.env.promotes_from, "targets": targets, "waves": waves}));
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
        let current = c.current_suite().map(|s| s.metadata.id.clone());
        let mut suites: Vec<_> = c.suites.values().collect();
        suites.sort_by_key(|s| crate::catalog::suite_order(&s.metadata.id));
        body["suites"] = json!(suites.iter().map(|s| json!({"id": s.metadata.id, "channel": s.metadata.channel, "supportStatus": s.spec.support_status, "current": current.as_deref() == Some(s.metadata.id.as_str()), "upgradeFrom": s.spec.upgrade_from, "products": s.spec.products})).collect::<Vec<_>>());
        for s in suites {
            human.push_str(&format!(
                "suite {} ({}{}{}): {}\n",
                s.metadata.id,
                s.metadata.channel.clone().unwrap_or_default(),
                match s.spec.support_status.as_deref() {
                    Some(st) => format!(", {st}"),
                    None => String::new(),
                },
                if current.as_deref() == Some(s.metadata.id.as_str()) {
                    ", current"
                } else {
                    ""
                },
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
        body["profiles"] = json!(c.profiles.values().map(|p| json!({"id": p.metadata.id, "title": p.metadata.title, "status": p.metadata.status, "supportedTargets": p.spec.supported_targets, "products": p.spec.products, "summary": p.spec.summary, "evidence": p.spec.evidence})).collect::<Vec<_>>());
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
    let mut recent = state::RecentRuns::new(limit);
    for e in &loaded.stack.spec.environments {
        if s.g().env.as_deref().is_some_and(|x| x != e.name) {
            continue;
        }
        // One entry per run: its final entry, or the start entry of a run cut off before it.
        recent.add_environment(&st, loaded.name(), &e.name)?;
    }
    let entries = recent.into_entries();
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

/// The stack whose suite pins the Nexus commit; `None`, for the current suite, only when no stack
/// was named and the directory has none. Any other stack problem is an error: another commit than
/// the stack's would be built, and pushed.
fn stack_to_build(s: &Session, catalog: &Catalog) -> Result<Option<LoadedStack>> {
    let g = s.g();
    let named = g.stack_given || g.stack != Path::new(crate::cli::DEFAULT_STACK);
    if !named
        && g.env.is_none()
        && std::fs::symlink_metadata(&g.stack)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    let loaded = load::load(&g.stack)?;
    if let Some(env) = &g.env {
        loaded.environment(env)?;
    }
    let diags = validate::validate_stack(&loaded, catalog, g.env.as_deref());
    if diags.iter().any(Diagnostic::is_error) {
        return Err(BastionError::from_diagnostics(
            format!("{} is not valid; nothing was built", loaded.path.display()),
            diags,
        ));
    }
    Ok(Some(loaded))
}

fn cmd_build_nexus(
    s: &Session,
    tag: Option<&str>,
    push: Option<&str>,
    platform: Option<&str>,
) -> Result<Report> {
    let catalog = Catalog::load()?;
    let loaded = stack_to_build(s, &catalog)?;
    let suite_id = loaded
        .as_ref()
        .map(|l| l.stack.spec.suite.clone())
        .or_else(|| catalog.current_suite().map(|s| s.metadata.id.clone()))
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
    // No terminal (own process group): git must fail instead of prompting for credentials.
    let spec = CommandSpec::new(
        "bash",
        std::iter::once(path.display().to_string()).chain(args),
    )
    .env("GIT_TERMINAL_PROMPT", "0")
    // An explicit --timeout is exact; the build's own default is an hour.
    .timeout(Duration::from_secs(s.g().timeout.unwrap_or(3600)));
    let res = s.runner.run(&spec);
    let _ = std::fs::remove_dir_all(&dir);
    let out = res.map_err(|e| match e {
        crate::runner::RunError::NotFound(_) => BastionError::missing(
            "BST-6131",
            "bash is required to run scripts/build-nexus-image.sh",
        ),
        crate::runner::RunError::Io(m) => BastionError::failure("BST-6132", m),
        e @ crate::runner::RunError::Interrupted(_) => {
            BastionError::failure("BST-6005", e.to_string())
        }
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
  name: {name_yaml}
  organization: {org_yaml}
spec:
  suite: {suite_yaml}          # catalog/releases/{suite}.yaml pins every product version
  profile: {profile_yaml}
  products:
    edge:
      enabled: true
"#,
        // Quoted: a name such as `null`, `true` or `no` is a string, not a YAML literal.
        name_yaml = yaml::quoted(name),
        org_yaml = yaml::quoted(org),
        suite_yaml = yaml::quoted(suite),
        profile_yaml = yaml::quoted(profile),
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
        .current_suite()
        .map(|s| s.metadata.id.clone())
        .ok_or_else(|| {
            BastionError::compat(
                "BST-2001",
                "the catalog has no stable, supported suite release",
            )
        })?;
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
    create_dir(&dir)?;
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
    let errors = diags.iter().filter(|d| d.is_error()).count();
    // Some profile/target pairs need inputs a starter cannot invent (a database to reference, a
    // Foundry auth mode the target can run): the files stay written, but init says what to edit
    // instead of pointing at a `validate` that fails, and exits as `validate` would.
    let ready = errors == 0;
    let mut human = format!("wrote {}\n", written.join(", "));
    human.push_str(&diag_lines(&diags));
    if ready {
        human.push_str(
            "next: ferrum-bastion validate && ferrum-bastion lock && ferrum-bastion render --env dev\n",
        );
    } else {
        human.push_str(&format!(
            "not ready: the {profile} starter for {tname} targets needs edits before it validates ({errors} error{}); fix the fields above in {}, then run ferrum-bastion validate\n",
            if errors == 1 { "" } else { "s" },
            path.display()
        ));
    }
    Ok(report(
        "InitResult",
        json!({"stack": name, "profile": profile, "target": tname, "suite": suite, "files": written, "ready": ready, "diagnostics": diags}),
        human,
        if ready {
            Exit::Success
        } else {
            exit_for(&diags)
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `doctor` selects from the environments its validation merged.
    #[test]
    fn doctor_merges_each_environment_once() {
        use clap::Parser as _;
        let stack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/kubernetes-api-management/ferrum-stack.yaml");
        for env in [None, Some("staging")] {
            let mut args = vec![
                "ferrum-bastion",
                "--stack",
                stack.to_str().unwrap(),
                "doctor",
            ];
            args.extend(env.iter().flat_map(|e| ["--env", *e]));
            let cli = crate::cli::Cli::try_parse_from(args).unwrap();
            let runner = crate::runner::FakeRunner::new();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            load::MERGES.take();
            run(&cli, &runner, &mut out, &mut err, false, &|_| None);
            let merged = load::MERGES.take();
            let mut once = merged.clone();
            once.sort();
            once.dedup();
            assert!(!merged.is_empty());
            assert_eq!(merged.len(), once.len(), "{merged:?}");
        }
    }

    #[test]
    fn a_run_records_the_identity_parts_it_deployed() {
        let infra = |b: &str| json!({"provider": "aws", "blueprint": b});
        let prev = json!({"namespace": "old", "infrastructure": infra("a")});
        let cur = json!({"namespace": "new", "infrastructure": infra("b")});
        assert_eq!(
            deployed_identity(Mode::Apply, cur.clone(), Some(&prev)),
            cur
        );
        assert_eq!(deployed_identity(Mode::Apply, cur.clone(), None), cur);
        assert_eq!(
            deployed_identity(Mode::Deploy, cur.clone(), None),
            json!({"namespace": "new"})
        );
        assert_eq!(
            deployed_identity(Mode::Provision, cur.clone(), None),
            json!({"infrastructure": infra("b")})
        );
        assert_eq!(
            deployed_identity(Mode::Deploy, cur.clone(), Some(&prev)),
            json!({"namespace": "new", "infrastructure": infra("a")})
        );
        assert_eq!(
            deployed_identity(Mode::Provision, cur.clone(), Some(&prev)),
            json!({"namespace": "old", "infrastructure": infra("b")})
        );
        // Infrastructure added to the stack: a deploy does not provision it.
        assert_eq!(
            deployed_identity(Mode::Deploy, cur, Some(&json!({"namespace": "old"}))),
            json!({"namespace": "new"})
        );
    }
}
