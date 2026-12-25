//! The last successful deployment of a target: the evidence `verify` and `drift` check live
//! state against, whatever the stack file says by then.
//!
//! `<state>/baseline/<stack>/<env>/<target>/` holds the render of the last successful run (what
//! `diff` compares with) and [`SPEC_FILE`], the effective stack it was rendered from. Both are
//! written together when a run succeeded for the target, and removed when it is destroyed.

use crate::app::never_deployed;
use crate::error::{BastionError, Result};
use crate::load;
use crate::model::{API_VERSION, Effective, Target, TargetType};
use crate::render::kubernetes::Layout;
use crate::render::{self, Context, RenderScope, compose};
use crate::state::{DeploymentRecord, StateDir, recorded_targets};
use crate::util::{pretty_json, sha256_hex, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The effective stack of a baseline, beside its render. Written last: a baseline without it is
/// incomplete.
pub const SPEC_FILE: &str = "bastion.deployed.json";
const KIND: &str = "DeployedSpec";

/// Effective stack documents (references to secrets, never values) a target was deployed from.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeployedSpec {
    api_version: String,
    kind: String,
    stack: String,
    environment: String,
    target: String,
    /// The last run that succeeded for the target.
    run_id: String,
    /// What the last successful `deploy` or `apply` deployed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    application: Option<Value>,
    /// What the last successful `provision` or `apply` provisioned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    infrastructure: Option<Value>,
}

/// What the last successful runs left of a target.
#[derive(Debug, Clone)]
pub struct Deployed {
    pub run_id: String,
    /// The effective stack that was deployed.
    pub eff: Effective,
    pub target: Target,
    /// The render of that deployment.
    pub dir: PathBuf,
    /// A `deploy` or `apply` succeeded (not only a `provision`).
    pub application: bool,
    /// A `provision` or `apply` of managed infrastructure succeeded.
    pub infrastructure: bool,
}

#[derive(Debug, Clone)]
pub enum Baseline {
    Available(Box<Deployed>),
    /// No successful deployment: none yet, or a destroy removed it.
    NotDeployed(String),
    /// There may be one, but what it deployed cannot be established.
    Unavailable(String),
}

/// One target `verify` or `drift` reports on.
#[derive(Debug, Clone)]
pub struct TargetBaseline {
    pub name: String,
    /// The edited stack still has it.
    pub in_stack: bool,
    /// A run after the baseline that has not succeeded for the target.
    pub pending_run: Option<String>,
    pub baseline: Baseline,
}

/// Record what `run_id` deployed (`scope`) to `t` as its new baseline.
pub fn write(ctx: &Context, t: &Target, run_id: &str, scope: RenderScope) -> Result<()> {
    let dir = ctx.state.baseline_dir(ctx.stack(), ctx.env()).join(&t.name);
    let file = dir.join(SPEC_FILE);
    let previous = read_spec(&file).ok();
    // Never the new render beside the old spec, wherever this is cut off.
    match std::fs::remove_file(&file) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(BastionError::io(file.display(), e)),
    }
    render::write_target_scoped(&dir, ctx, t, scope)?;
    let (application, infrastructure) = match previous {
        Some(p) => (p.application, p.infrastructure),
        None => (None, None),
    };
    let now = || Some(ctx.eff.document.clone());
    let provisioned = || t.managed_infra().and_then(|_| now());
    let (application, infrastructure) = match scope {
        RenderScope::App => (now(), infrastructure),
        RenderScope::Infra => (application, provisioned()),
        RenderScope::Full => (now(), provisioned()),
    };
    let spec = DeployedSpec {
        api_version: API_VERSION.into(),
        kind: KIND.into(),
        stack: ctx.stack().into(),
        environment: ctx.env().into(),
        target: t.name.clone(),
        run_id: run_id.into(),
        application,
        infrastructure,
    };
    let v = serde_json::to_value(&spec)
        .map_err(|e| BastionError::failure("BST-1100", e.to_string()))?;
    write_atomic(&file, pretty_json(&v).as_bytes(), Some(0o600))
}

/// The baselines of `selected`; with `all`, also of every target this state directory has a
/// deployment of and `selected` does not name (the stack no longer has it).
pub fn targets(
    state: &StateDir,
    stack: &str,
    env: &str,
    selected: &[&Target],
    all: bool,
) -> Result<Vec<TargetBaseline>> {
    let mut out: Vec<TargetBaseline> = selected
        .iter()
        .map(|t| load(state, stack, env, &t.name, true))
        .collect();
    if !all {
        return Ok(out);
    }
    let mut gone = recorded_targets(state, stack, env)?;
    for root in [
        state.baseline_dir(stack, env),
        state.deployed_dir(stack, env),
    ] {
        gone.extend(sub_dirs(&root)?);
    }
    gone.retain(|n| !selected.iter().any(|t| &t.name == n));
    gone.sort();
    gone.dedup();
    for name in gone {
        let t = load(state, stack, env, &name, false);
        // Destroyed (only its record of kept data is left): nothing of it should run.
        if !matches!(t.baseline, Baseline::NotDeployed(_)) || t.pending_run.is_some() {
            out.push(t);
        }
    }
    Ok(out)
}

fn sub_dirs(root: &Path) -> Result<Vec<String>> {
    let io = |e| BastionError::io(root.display(), e);
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io(e)),
    };
    let mut names = Vec::new();
    for e in entries {
        let e = e.map_err(io)?;
        if e.path().is_dir() {
            names.push(e.file_name().to_string_lossy().to_string());
        }
    }
    Ok(names)
}

/// Whether `p` exists; an error when that cannot be told.
fn exists(p: &Path) -> std::result::Result<bool, String> {
    match std::fs::metadata(p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

const REDEPLOY: &str = "deploy the target again to establish a new baseline";

fn load(state: &StateDir, stack: &str, env: &str, name: &str, in_stack: bool) -> TargetBaseline {
    let (pending_run, baseline) = match DeploymentRecord::load(state, stack, env, name) {
        Ok(rec) => (
            rec.as_ref().and_then(|r| r.pending_run.clone()),
            establish(state, stack, env, name, rec.as_ref()).unwrap_or_else(Baseline::Unavailable),
        ),
        Err(e) => (None, Baseline::Unavailable(e.message)),
    };
    TargetBaseline {
        name: name.to_string(),
        in_stack,
        pending_run,
        baseline,
    }
}

fn establish(
    state: &StateDir,
    stack: &str,
    env: &str,
    name: &str,
    rec: Option<&DeploymentRecord>,
) -> std::result::Result<Baseline, String> {
    let dir = state.baseline_dir(stack, env).join(name);
    // The run the record names as the last successful one, unless it only names an attempt.
    let succeeded = rec.filter(|r| !never_deployed(r));
    if !exists(&dir)? {
        return Ok(match (rec, succeeded) {
            (None, _) => {
                let deployed = state.deployed_dir(stack, env).join(name);
                if exists(&deployed)? {
                    return Err(format!(
                        "{} holds a render, but nothing records a successful deployment of it (the state directory was written by another version of ferrum-bastion, or part of it was removed); {REDEPLOY}",
                        deployed.display()
                    ));
                }
                Baseline::NotDeployed("never deployed from this state directory".into())
            }
            (Some(r), None) => Baseline::NotDeployed(format!(
                "never deployed: run {} set out to deploy it and has not succeeded",
                r.run_id
            )),
            (_, Some(r)) => match (&r.data_kept_by, &r.pending_run) {
                (Some(_), Some(p)) => Baseline::NotDeployed(format!(
                    "not deployed: run {p} set out to deploy it again after a destroy and has not succeeded"
                )),
                (Some(d), None) => Baseline::NotDeployed(format!(
                    "not deployed: destroy run {d} removed it and kept its data"
                )),
                (None, _) => {
                    return Err(format!(
                        "run {} deployed it, but {} is missing (removed, or the state directory was written by another version of ferrum-bastion); {REDEPLOY}",
                        r.run_id,
                        dir.display()
                    ));
                }
            },
        });
    }
    let file = dir.join(SPEC_FILE);
    let spec = read_spec(&file).map_err(|e| format!("{e}; {REDEPLOY}"))?;
    if (&*spec.stack, &*spec.environment, &*spec.target) != (stack, env, name) {
        return Err(format!(
            "{} describes {}/{}/{}; {REDEPLOY}",
            file.display(),
            spec.stack,
            spec.environment,
            spec.target
        ));
    }
    if let Some(r) = succeeded.filter(|r| r.run_id != spec.run_id) {
        return Err(format!(
            "{} describes run {}, but the last successful run is {}; {REDEPLOY}",
            file.display(),
            spec.run_id,
            r.run_id
        ));
    }
    check_files(&dir).map_err(|e| format!("{e}; {REDEPLOY}"))?;
    let app_deployed = succeeded
        .is_some_and(|r| !r.infra_only && !r.app_never_deployed && r.data_kept_by.is_none());
    if spec.application.is_none() && (app_deployed || render::has_application_render(&dir)) {
        return Err(format!(
            "{} does not describe the application that was deployed; {REDEPLOY}",
            file.display()
        ));
    }
    let read = |doc: &Value| -> std::result::Result<(Effective, Target), String> {
        let unreadable = |why: String| {
            format!(
                "{} cannot be read by this version of ferrum-bastion: {why}; {REDEPLOY}",
                file.display()
            )
        };
        let eff = load::effective_from_document(doc.clone()).map_err(|e| unreadable(e.message))?;
        let t = eff
            .env
            .target(name)
            .cloned()
            .ok_or_else(|| unreadable(format!("it has no target {name}")))?;
        Ok((eff, t))
    };
    let application = spec.application.as_ref().map(&read).transpose()?;
    let infrastructure = spec.infrastructure.as_ref().map(&read).transpose()?;
    let flags = (application.is_some(), infrastructure.is_some());
    let (eff, target) = match (application, infrastructure) {
        // `deploy` and `provision` succeeded with different stacks: each part as it was deployed.
        (Some((mut eff, mut t)), Some((_, infra))) => {
            t.infrastructure = infra.infrastructure;
            for x in eff.env.targets.iter_mut().filter(|x| x.name == name) {
                *x = t.clone();
            }
            (eff, t)
        }
        (Some(x), None) | (None, Some(x)) => x,
        (None, None) => {
            return Err(format!("{} describes nothing; {REDEPLOY}", file.display()));
        }
    };
    Ok(Baseline::Available(Box::new(Deployed {
        run_id: spec.run_id,
        eff,
        target,
        dir,
        application: flags.0,
        infrastructure: flags.1,
    })))
}

fn read_spec(file: &Path) -> std::result::Result<DeployedSpec, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let spec: DeployedSpec =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    if spec.api_version != API_VERSION || spec.kind != KIND {
        return Err(format!(
            "{} is a {} {}, which this version of ferrum-bastion does not read",
            file.display(),
            spec.api_version,
            spec.kind
        ));
    }
    Ok(spec)
}

/// The files of a baseline are the ones that were rendered: a missing, cut or edited one would
/// be reported as drift of the deployment.
fn check_files(dir: &Path) -> std::result::Result<(), String> {
    for (path, sum) in manifest_files(dir)? {
        let file = dir.join(&path);
        let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        if format!("sha256:{}", sha256_hex(&bytes)) != sum {
            return Err(format!(
                "{} is not the file that was deployed",
                file.display()
            ));
        }
    }
    Ok(())
}

/// The services or releases derived from the recorded stack are the ones that were rendered.
/// Another version of ferrum-bastion may derive others; what it installed would then be left out.
pub fn check_layout(d: &Deployed, layout: Option<&Layout>) -> std::result::Result<(), String> {
    let (rendered, derived): (BTreeSet<String>, BTreeSet<String>) = match (d.target.kind, layout) {
        (TargetType::Compose, _) => {
            let file = d.dir.join(compose::ENV_FILE);
            let text =
                std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let rendered = text
                .lines()
                .find_map(|l| l.strip_prefix("COMPOSE_PROFILES="))
                .unwrap_or_default()
                .split(',')
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect();
            let derived = compose::services(&d.eff);
            (rendered, derived.iter().map(|s| s.to_string()).collect())
        }
        (TargetType::Kubernetes, Some(l)) => (
            manifest_files(&d.dir)?
                .into_keys()
                .filter(|f| f.starts_with("values/"))
                .collect(),
            l.releases.iter().map(|r| r.values.clone()).collect(),
        ),
        _ => return Ok(()),
    };
    if rendered == derived {
        return Ok(());
    }
    let list = |s: &BTreeSet<String>| s.iter().cloned().collect::<Vec<_>>().join(", ");
    Err(format!(
        "{} was deployed with [{}], but this version of ferrum-bastion derives [{}] from its stack; {REDEPLOY}",
        d.dir.display(),
        list(&rendered),
        list(&derived)
    ))
}

/// Path and checksum of every file the render manifest of `dir` lists.
fn manifest_files(dir: &Path) -> std::result::Result<BTreeMap<String, String>, String> {
    let file = dir.join(render::MANIFEST_FILE);
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| serde_json::from_value(v.get("files")?.clone()).ok())
        .ok_or_else(|| format!("{} lists no files", file.display()))
}

/// Why `tofu plan` in `deployed` (the working directory, with the provider plugins and a local
/// state) would not compare with the infrastructure of the baseline `dir`: a later run replaced
/// its files. `None` when they are the same.
pub fn infrastructure_replaced(dir: &Path, deployed: &Path) -> Option<String> {
    let files = |d: &Path| {
        manifest_files(d).map(|mut m| {
            m.retain(|p, _| p.starts_with("infrastructure/"));
            m
        })
    };
    match (files(dir), files(deployed)) {
        (Ok(a), Ok(b)) if a == b => None,
        (Err(e), _) | (_, Err(e)) => Some(e),
        _ => Some(format!(
            "a later run that did not succeed replaced the infrastructure files in {}: provision again",
            deployed.display()
        )),
    }
}
