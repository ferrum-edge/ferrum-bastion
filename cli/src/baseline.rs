//! The last successful deployment of a target: the evidence `verify` and `drift` check live
//! state against, whatever the stack file says by then.
//!
//! `<state>/baseline/<stack>/<env>/<target>/` holds the files of the last successful run (what
//! `diff` compares with) and [`SPEC_FILE`], the effective stack they were rendered from. One
//! chain of digests binds them to the deployment: the target's [`DeploymentRecord`] keeps the
//! digest of [`SPEC_FILE`], which keeps that of the render manifest, which lists those of the
//! files. State that is mixed up, restored in part or half written does not match and is no
//! baseline. (It is no defence against someone who edits their own state directory on purpose.)

use crate::app::never_deployed;
use crate::error::{BastionError, Result};
use crate::exec::{Endpoint, gateway_endpoints};
use crate::load;
use crate::model::{API_VERSION, Effective, Target, TargetType};
use crate::render::kubernetes::Layout;
use crate::render::{self, Context, RenderScope, compose};
use crate::state::{DeploymentRecord, StateDir, recorded_targets};
use crate::util::{create_dir_mode, pretty_json, sha256_hex, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The effective stack of a baseline, beside its files.
pub const SPEC_FILE: &str = "bastion.deployed.json";
const KIND: &str = "DeployedSpec";

/// What a target was deployed from: effective stack documents hold references to secrets, never
/// values.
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
    /// SHA-256 of the render manifest beside it.
    manifest_digest: String,
    /// What the last successful `deploy` or `apply` deployed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    application: Option<Application>,
    /// An application was deployed, but the baseline a later `provision` found could not be
    /// relied on (why). Stays until the next `deploy` or `apply`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    application_unknown: Option<String>,
    /// What the last successful `provision` or `apply` provisioned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    infrastructure: Option<Infrastructure>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Application {
    /// The effective stack.
    document: Value,
    #[serde(flatten)]
    place: Place,
}

/// Where an application was deployed. The deployment record has the same fields, but a later run
/// that fails may have changed or added to them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_daemon_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vm_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vm_host_ids: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Infrastructure {
    /// The effective stack.
    document: Value,
    /// The blueprint's `gateway_endpoints` output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    gateway_endpoints: Vec<Endpoint>,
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
    pub place: Place,
    /// A `provision` or `apply` of managed infrastructure succeeded.
    pub infrastructure: bool,
    /// The infrastructure's gateway endpoints as that run left them.
    pub endpoints: Vec<Endpoint>,
    /// There may be infrastructure, but what was provisioned is not known (why).
    pub infrastructure_unknown: Option<String>,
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
    /// The deployment record the baseline was established with.
    record: Option<DeploymentRecord>,
}

impl TargetBaseline {
    /// Whether the state still holds the deployment this baseline was read from. No lock keeps a
    /// run from deploying the target while it is inspected; every run changes the record before
    /// its first step and again at its end, and replaces the baseline just before that.
    pub fn unchanged(&self, state: &StateDir, stack: &str, env: &str) -> bool {
        let now = DeploymentRecord::load(state, stack, env, &self.name);
        matches!(now, Ok(r) if r == self.record)
            && self.record.as_ref().is_some_and(|r| {
                let file = state
                    .baseline_dir(stack, env)
                    .join(&self.name)
                    .join(SPEC_FILE);
                digest_of(&file).is_ok_and(|d| Some(&d) == r.baseline_digest.as_ref())
            })
    }
}

/// Make what a run deployed (`scope`) to `t` its new baseline and return the digest that `record`,
/// the target's new deployment record, must keep. `previous` is the record it replaces: the part
/// outside `scope` is taken over from the baseline that record names, or is unknown from now on.
///
/// The baseline is put together aside and swapped in, and the caller saves the record after that:
/// wherever this is cut off, the record on disk names another baseline than the one there.
pub fn write(
    ctx: &Context,
    t: &Target,
    scope: RenderScope,
    record: &DeploymentRecord,
    previous: Option<&DeploymentRecord>,
) -> Result<String> {
    let (stack, env) = (ctx.stack(), ctx.env());
    let dir = ctx.state.baseline_dir(stack, env).join(&t.name);
    let earlier = previous
        .ok_or_else(|| "there was no deployment record".to_string())
        .and_then(|r| read(&dir, r, (stack, env, &t.name)));
    let outputs = ctx.state.outputs_file(stack, env, &t.name);
    let endpoints = gateway_endpoints(&outputs);

    let application = Application {
        document: ctx.eff.document.clone(),
        place: Place {
            cluster_uid: record
                .kubernetes
                .as_ref()
                .and_then(|k| k.cluster_uid.clone()),
            compose_daemon_id: record.compose_daemon_id.clone(),
            vm_hosts: record.vm_hosts.clone(),
            vm_host_ids: record.vm_host_ids.clone(),
        },
    };
    let infrastructure = t.managed_infra().map(|_| Infrastructure {
        document: ctx.eff.document.clone(),
        gateway_endpoints: endpoints.clone(),
    });
    let (application, application_unknown, infrastructure) = match scope {
        RenderScope::Full => (Some(application), None, infrastructure),
        RenderScope::App => {
            // Other endpoints than recorded: a later run that did not succeed replaced it.
            let kept = earlier.as_ref().ok().and_then(|e| e.infrastructure.clone());
            let kept = kept.filter(|i| i.gateway_endpoints == endpoints);
            (Some(application), None, kept)
        }
        RenderScope::Infra => match &earlier {
            Ok(e) => (
                e.application.clone(),
                e.application_unknown.clone(),
                infrastructure,
            ),
            Err(why) => {
                let lost = application_lost(&dir, previous).then(|| why.clone());
                (None, lost, infrastructure)
            }
        },
    };

    let staging = ctx
        .state
        .runtime_dir()
        .join(format!("baseline-{}-{}", record.run_id, t.name));
    let done = (|| {
        remove_dir(&staging)?;
        create_dir_mode(&ctx.state.runtime_dir(), 0o700)?;
        // The files the run used, not a new render of inputs that may have changed since.
        let keep = match scope {
            RenderScope::Full => false,
            RenderScope::App => infrastructure.is_some(),
            RenderScope::Infra => application.is_some(),
        };
        let manifest = render::snapshot_files(
            &ctx.state.deployed_dir(stack, env).join(&t.name),
            keep.then_some(dir.as_path()),
            scope,
            &staging,
        )?;
        let spec = DeployedSpec {
            api_version: API_VERSION.into(),
            kind: KIND.into(),
            stack: stack.into(),
            environment: env.into(),
            target: t.name.clone(),
            run_id: record.run_id.clone(),
            manifest_digest: digest(&manifest),
            application,
            application_unknown,
            infrastructure,
        };
        let v = serde_json::to_value(&spec)
            .map_err(|e| BastionError::failure("BST-1100", e.to_string()))?;
        let text = pretty_json(&v);
        write_atomic(&staging.join(SPEC_FILE), text.as_bytes(), Some(0o600))?;
        remove_dir(&dir)?;
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).map_err(|e| BastionError::io(parent.display(), e))?;
        }
        std::fs::rename(&staging, &dir).map_err(|e| BastionError::io(dir.display(), e))?;
        Ok(digest(text.as_bytes()))
    })();
    if done.is_err() {
        let _ = remove_dir(&staging);
    }
    done
}

/// Whether an application was deployed that the baseline in `dir`, which cannot be relied on,
/// would have described.
fn application_lost(dir: &Path, previous: Option<&DeploymentRecord>) -> bool {
    if previous.is_some_and(|r| r.data_kept_by.is_some()) {
        return false; // a destroy removed it
    }
    previous.is_some_and(application_deployed)
        || render::has_application_render(dir)
        || read_spec(&dir.join(SPEC_FILE))
            .is_ok_and(|s| s.application.is_some() || s.application_unknown.is_some())
}

/// The record says that a `deploy` or `apply` succeeded and nothing destroyed it since.
fn application_deployed(r: &DeploymentRecord) -> bool {
    !never_deployed(r) && !r.infra_only && !r.app_never_deployed && r.data_kept_by.is_none()
}

fn remove_dir(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(BastionError::io(dir.display(), e)),
        _ => Ok(()),
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(bytes))
}

fn digest_of(file: &Path) -> std::result::Result<String, String> {
    std::fs::read(file)
        .map(|b| digest(&b))
        .map_err(|e| format!("{}: {e}", file.display()))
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
    let (record, baseline) = match DeploymentRecord::load(state, stack, env, name) {
        Ok(rec) => {
            let b = establish(state, stack, env, name, rec.as_ref())
                .unwrap_or_else(Baseline::Unavailable);
            (rec, b)
        }
        Err(e) => (None, Baseline::Unavailable(e.message)),
    };
    TargetBaseline {
        name: name.to_string(),
        in_stack,
        pending_run: record.as_ref().and_then(|r| r.pending_run.clone()),
        baseline,
        record,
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
    let deployed = state.deployed_dir(stack, env).join(name);
    let found = exists(&dir)?;
    let Some(rec) = rec else {
        if !found && !exists(&deployed)? {
            return Ok(Baseline::NotDeployed(
                "never deployed from this state directory".into(),
            ));
        }
        return Err(format!(
            "{} exists, but nothing records a successful deployment (the state directory was written by another version of ferrum-bastion, or part of it was removed); {REDEPLOY}",
            if found { &dir } else { &deployed }.display()
        ));
    };
    belongs(rec, (stack, env, name)).map_err(|e| format!("{e}; {REDEPLOY}"))?;
    if never_deployed(rec) {
        if found {
            return Err(format!(
                "{} exists, but the deployment record only names run {}, which has not succeeded; {REDEPLOY}",
                dir.display(),
                rec.run_id
            ));
        }
        return Ok(Baseline::NotDeployed(format!(
            "never deployed: run {} set out to deploy it and has not succeeded",
            rec.run_id
        )));
    }
    // A destroy that keeps data takes the digest out of the record: only a later `provision`
    // gives such a record a baseline again, of the infrastructure.
    if let (Some(destroy), None) = (&rec.data_kept_by, &rec.baseline_digest) {
        return Ok(Baseline::NotDeployed(match &rec.pending_run {
            Some(p) => format!(
                "not deployed: run {p} set out to deploy it again after a destroy and has not succeeded"
            ),
            None => format!("not deployed: destroy run {destroy} removed it and kept its data"),
        }));
    }
    if !found {
        return Err(format!(
            "run {} deployed it, but {} is missing (removed, or the state directory was written by another version of ferrum-bastion); {REDEPLOY}",
            rec.run_id,
            dir.display()
        ));
    }
    let file = dir.join(SPEC_FILE);
    let spec = read(&dir, rec, (stack, env, name)).map_err(|e| format!("{e}; {REDEPLOY}"))?;
    if let Some(why) = &spec.application_unknown {
        return Err(format!(
            "what was deployed is not known: when run {} provisioned the infrastructure, {why}; {REDEPLOY}",
            rec.run_id
        ));
    }
    if spec.application.is_none() && application_deployed(rec) {
        return Err(format!(
            "{} does not describe the application that was deployed; {REDEPLOY}",
            file.display()
        ));
    }
    let effective = |doc: &Value| -> std::result::Result<(Effective, Target), String> {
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
    // Never left out: infrastructure that some run set out to provision, or whose files are there.
    let infrastructure_unknown = (spec.infrastructure.is_none()
        && (rec.identity.get("infrastructure").is_some() || render::has_infra_render(&deployed)))
    .then(|| {
        "it may have been provisioned, but what the last successful run provisioned is not known; provision again".to_string()
    });
    let application = spec.application.is_some();
    let infrastructure = spec.infrastructure.is_some();
    let (place, app) = match &spec.application {
        Some(a) => (a.place.clone(), Some(effective(&a.document)?)),
        None => (Place::default(), None),
    };
    let (endpoints, infra) = match spec.infrastructure {
        Some(i) => (i.gateway_endpoints, Some(effective(&i.document)?)),
        None => (Vec::new(), None),
    };
    let (eff, target) = match (app, infra) {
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
        application,
        place,
        infrastructure,
        endpoints,
        infrastructure_unknown,
    })))
}

/// `rec` is the record of the target asked for (stack, environment, name), not one that was
/// restored or copied from elsewhere.
fn belongs(rec: &DeploymentRecord, asked: (&str, &str, &str)) -> std::result::Result<(), String> {
    if (&*rec.stack, &*rec.environment, &*rec.target) == asked {
        return Ok(());
    }
    Err(format!(
        "the deployment record is of {}/{}/{}, not of {}/{}/{}",
        rec.stack, rec.environment, rec.target, asked.0, asked.1, asked.2
    ))
}

/// The spec of the baseline in `dir` when that is, unchanged, the one `rec` names: the record is
/// of a successful run of the target `asked` for and has the digest of the spec, the spec that of
/// the manifest, and the manifest those of the files.
fn read(
    dir: &Path,
    rec: &DeploymentRecord,
    asked: (&str, &str, &str),
) -> std::result::Result<DeployedSpec, String> {
    belongs(rec, asked)?;
    if rec.api_version != API_VERSION || rec.kind != "DeploymentRecord" {
        return Err(format!(
            "the deployment record is a {} {}, which this version of ferrum-bastion does not read",
            rec.api_version, rec.kind
        ));
    }
    if never_deployed(rec) {
        return Err(format!(
            "the deployment record only named run {}, which had not succeeded",
            rec.run_id
        ));
    }
    let Some(want) = &rec.baseline_digest else {
        return Err(format!(
            "the deployment record of run {} names no baseline (it was written by another version of ferrum-bastion, or the baseline could not be saved)",
            rec.run_id
        ));
    };
    let file = dir.join(SPEC_FILE);
    if &digest_of(&file)? != want {
        return Err(format!(
            "{} is not the one of run {} that the deployment record names",
            file.display(),
            rec.run_id
        ));
    }
    let spec = read_spec(&file)?;
    let named = (&*rec.stack, &*rec.environment, &*rec.target, &*rec.run_id);
    let found = (
        &*spec.stack,
        &*spec.environment,
        &*spec.target,
        &*spec.run_id,
    );
    if named != found {
        return Err(format!(
            "{} describes {}/{}/{} of run {}, not {}/{}/{} of run {}",
            file.display(),
            found.0,
            found.1,
            found.2,
            found.3,
            named.0,
            named.1,
            named.2,
            named.3
        ));
    }
    let application = spec.application.as_ref().map(|a| &a.document);
    let infrastructure = spec.infrastructure.as_ref().map(|i| &i.document);
    for doc in application.into_iter().chain(infrastructure) {
        let of = |pointer| doc.pointer(pointer).and_then(Value::as_str).unwrap_or("?");
        let (stack, env) = (of("/metadata/name"), of("/spec/environments/0/name"));
        if (stack, env) != (asked.0, asked.1) {
            return Err(format!(
                "{} holds the stack of {stack}/{env}, not of {}/{}",
                file.display(),
                asked.0,
                asked.1
            ));
        }
    }
    let manifest = dir.join(render::MANIFEST_FILE);
    if digest_of(&manifest)? != spec.manifest_digest {
        return Err(format!(
            "{} is not the one that was deployed",
            manifest.display()
        ));
    }
    check_files(dir, dir, "")?;
    Ok(spec)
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

/// The files below `prefix` in `dir` are the ones the manifest of `baseline` lists: a missing, cut
/// or edited one would be reported as drift of the deployment.
fn check_files(baseline: &Path, dir: &Path, prefix: &str) -> std::result::Result<(), String> {
    for (path, sum) in manifest_files(baseline)? {
        let file = dir.join(&path);
        if path.starts_with(prefix) && digest_of(&file)? != sum {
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
/// or added files, also when it was cut off before it wrote their manifest. `None` when they are
/// the same.
pub fn infrastructure_replaced(dir: &Path, deployed: &Path) -> Option<String> {
    let check = || {
        check_files(dir, deployed, INFRA)?;
        let listed = manifest_files(dir)?;
        let mut added = Vec::new();
        tofu_files(&deployed.join(INFRA), &mut added)?;
        added.retain(|f| {
            f.strip_prefix(deployed)
                .is_ok_and(|rel| !listed.contains_key(&*rel.to_string_lossy()))
        });
        match added.first() {
            Some(f) => Err(format!("{} was not part of the deployment", f.display())),
            None => Ok(()),
        }
    };
    check().err().map(|e: String| {
        format!("{e} (a later run that did not succeed may have replaced it): provision again")
    })
}

const INFRA: &str = "infrastructure/";

/// The configuration and variable files OpenTofu would read below `dir`.
fn tofu_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::result::Result<(), String> {
    let io = |e: std::io::Error| format!("{}: {e}", dir.display());
    for e in std::fs::read_dir(dir).map_err(io)? {
        let path = e.map_err(io)?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if path.is_dir() {
            if name != ".terraform" {
                tofu_files(&path, out)?;
            }
        } else if [
            ".tf",
            ".tf.json",
            ".tofu",
            ".tofu.json",
            ".tfvars",
            ".tfvars.json",
        ]
        .iter()
        .any(|x| name.ends_with(x))
        {
            out.push(path);
        }
    }
    Ok(())
}
