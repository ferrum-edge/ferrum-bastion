//! The Bastion state directory (default `.bastion/` next to the stack file).
//!
//! ```text
//! .bastion/
//!   secrets/<stack>/<env>/        0700; generated.env + per-service env files (0600)
//!   locks/<stack>/<env>.lock      deployment lock (OS advisory lock + holder record)
//!   runs/<run-id>.json            resumable deployment runs (no secret values)
//!   history/<stack>/<env>.jsonl   one JSON object per finished run
//!   deployed/<stack>/<env>/       copy of the rendered output last deployed (for diff/drift)
//!   deployments/<stack>/<env>/<target>.json  record of the target's last successful deployment
//!   outputs/<stack>/<env>/<target>.json  blueprint outputs (no sensitive values)
//!   summaries/<stack>/<env>.md    `status --summary` output
//!   builds/nexus-<version>.json   local Nexus image build records
//!   run/                          short-lived runtime material, deleted after use
//! ```
//!
//! Stack and environment are separate path components: both are DNS labels, so `shop` +
//! `prod-eu` and `shop-prod` + `eu` never share a lock, history or deployed directory.

use crate::error::{BastionError, Exit, Result};
use crate::load::LoadedStack;
use crate::model::API_VERSION;
use crate::util::{Utc, create_dir_mode, pretty_json, random_hex, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct StateDir {
    pub root: PathBuf,
}

impl StateDir {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        StateDir {
            root: crate::util::absolute(&root.into()),
        }
    }

    /// `--state-dir` if given, else `.bastion` next to the stack file.
    pub fn for_stack(loaded: &LoadedStack, explicit: Option<&Path>) -> Self {
        match explicit {
            Some(p) => StateDir::new(p),
            None => StateDir::new(loaded.dir.join(".bastion")),
        }
    }

    pub fn ensure(&self) -> Result<()> {
        create_dir_mode(&self.root, 0o700)
    }

    pub fn secrets_dir(&self, stack: &str, env: &str) -> PathBuf {
        self.root.join("secrets").join(stack).join(env)
    }
    pub fn lock_file(&self, stack: &str, env: &str) -> PathBuf {
        self.root
            .join("locks")
            .join(stack)
            .join(format!("{env}.lock"))
    }
    pub fn runs_dir(&self) -> PathBuf {
        self.root.join("runs")
    }
    pub fn run_file(&self, run_id: &str) -> PathBuf {
        self.runs_dir().join(format!("{run_id}.json"))
    }
    pub fn history_file(&self, stack: &str, env: &str) -> PathBuf {
        self.root
            .join("history")
            .join(stack)
            .join(format!("{env}.jsonl"))
    }
    pub fn deployed_dir(&self, stack: &str, env: &str) -> PathBuf {
        self.root.join("deployed").join(stack).join(env)
    }
    pub fn summary_file(&self, stack: &str, env: &str) -> PathBuf {
        self.root
            .join("summaries")
            .join(stack)
            .join(format!("{env}.md"))
    }
    pub fn outputs_file(&self, stack: &str, env: &str, target: &str) -> PathBuf {
        self.root
            .join("outputs")
            .join(stack)
            .join(env)
            .join(format!("{target}.json"))
    }
    /// Records of the last successful deployment of each target ([`DeploymentRecord`]).
    pub fn deployments_dir(&self, stack: &str, env: &str) -> PathBuf {
        self.root.join("deployments").join(stack).join(env)
    }
    pub fn deployment_record_file(&self, stack: &str, env: &str, target: &str) -> PathBuf {
        self.deployments_dir(stack, env)
            .join(format!("{target}.json"))
    }
    pub fn builds_dir(&self) -> PathBuf {
        self.root.join("builds")
    }
    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    /// Record of a local Nexus image build (`ferrum-bastion build nexus`).
    pub fn nexus_build(&self, version: &str) -> Option<BuildRecord> {
        let p = self.builds_dir().join(format!("nexus-{version}.json"));
        let text = std::fs::read_to_string(p).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn write_nexus_build(&self, version: &str, rec: &BuildRecord) -> Result<PathBuf> {
        create_dir_mode(&self.builds_dir(), 0o700)?;
        let p = self.builds_dir().join(format!("nexus-{version}.json"));
        let v = serde_json::to_value(rec)
            .map_err(|e| BastionError::failure("BST-1100", e.to_string()))?;
        write_atomic(&p, pretty_json(&v).as_bytes(), Some(0o600))?;
        Ok(p)
    }
}

/// Output of `scripts/build-nexus-image.sh`: a local image (`image` + `id`) or a pushed,
/// digest-pinned `reference`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// Holder record written into the deployment lock file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LockHolder {
    pub run_id: String,
    pub pid: u32,
    pub host: String,
    pub command: String,
    pub started_at: String,
}

/// Exclusive deployment lock for one stack environment. Uses an OS advisory lock, so a
/// crashed holder never leaves a live lock behind; the holder record left in the file by a
/// crashed run is reported as recovered.
#[derive(Debug)]
pub struct DeployLock {
    file: File,
    pub path: PathBuf,
    pub recovered: Option<LockHolder>,
}

impl DeployLock {
    pub fn acquire(
        state: &StateDir,
        stack: &str,
        env: &str,
        holder: &LockHolder,
    ) -> Result<DeployLock> {
        let path = state.lock_file(stack, env);
        if let Some(parent) = path.parent() {
            create_dir_mode(parent, 0o700)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| BastionError::io(path.display(), e))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                let mut text = String::new();
                let _ = file.read_to_string(&mut text);
                let who = serde_json::from_str::<LockHolder>(&text)
                    .map(|h| {
                        format!(
                            "run {} (pid {} on {}, {} since {})",
                            h.run_id, h.pid, h.host, h.command, h.started_at
                        )
                    })
                    .unwrap_or_else(|_| "another process".to_string());
                return Err(BastionError::failure(
                    "BST-5001",
                    format!("{stack}/{env} is locked by {who}"),
                )
                .with_hint("wait for it to finish; the lock is released automatically when that process exits"));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(BastionError::io(path.display(), e));
            }
        }
        let mut text = String::new();
        let _ = file.read_to_string(&mut text);
        let recovered = serde_json::from_str::<LockHolder>(&text).ok();
        let data = serde_json::to_string(holder)
            .map_err(|e| BastionError::failure("BST-1100", e.to_string()))?;
        file.set_len(0)
            .map_err(|e| BastionError::io(path.display(), e))?;
        file.seek(SeekFrom::Start(0))
            .map_err(|e| BastionError::io(path.display(), e))?;
        file.write_all(data.as_bytes())
            .map_err(|e| BastionError::io(path.display(), e))?;
        file.sync_all()
            .map_err(|e| BastionError::io(path.display(), e))?;
        Ok(DeployLock {
            file,
            path,
            recovered,
        })
    }
}

impl Drop for DeployLock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        let _ = self.file.unlock();
    }
}

pub fn new_run_id() -> Result<String> {
    Ok(format!("{}-{}", Utc::now().compact(), random_hex(3)?))
}

pub fn holder(run_id: &str, command: &str) -> LockHolder {
    LockHolder {
        run_id: run_id.to_string(),
        pid: std::process::id(),
        host: gethostname::gethostname().to_string_lossy().into_owned(),
        command: command.to_string(),
        started_at: Utc::now().rfc3339(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
}

impl StepStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            StepStatus::Pending => "pending",
            StepStatus::Running => "running",
            StepStatus::Succeeded => "succeeded",
            StepStatus::Failed => "failed",
            StepStatus::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StepRecord {
    pub id: String,
    pub target: String,
    pub action: String,
    pub status: StepStatus,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Error code of a failed step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip)]
    pub exit: Option<crate::error::Exit>,
}

/// A deployment run (`runs/<run-id>.json`). Holds no secret values.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub api_version: String,
    pub kind: String,
    pub run_id: String,
    pub command: String,
    pub stack: String,
    pub environment: String,
    pub lock_digest: String,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    pub status: String,
    pub steps: Vec<StepRecord>,
    /// The targets a `deploy`, `provision` or `apply` run selected: `--resume` must select the
    /// same ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
}

impl RunRecord {
    pub fn new(run_id: &str, command: &str, stack: &str, env: &str, lock_digest: &str) -> Self {
        RunRecord {
            api_version: API_VERSION.to_string(),
            kind: "DeploymentRun".to_string(),
            run_id: run_id.to_string(),
            command: command.to_string(),
            stack: stack.to_string(),
            environment: env.to_string(),
            lock_digest: lock_digest.to_string(),
            started_at: Utc::now().rfc3339(),
            finished_at: None,
            status: "running".to_string(),
            steps: Vec::new(),
            targets: Vec::new(),
        }
    }

    pub fn save(&self, state: &StateDir) -> Result<()> {
        create_dir_mode(&state.runs_dir(), 0o700)?;
        let v = serde_json::to_value(self)
            .map_err(|e| BastionError::failure("BST-1100", e.to_string()))?;
        write_atomic(
            &state.run_file(&self.run_id),
            pretty_json(&v).as_bytes(),
            Some(0o600),
        )
    }

    pub fn load(state: &StateDir, run_id: &str) -> Result<RunRecord> {
        if run_id.is_empty()
            || !run_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(BastionError::usage(
                "BST-5010",
                format!("invalid run id '{run_id}'"),
            ));
        }
        let p = state.run_file(run_id);
        let text = std::fs::read_to_string(&p).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                BastionError::usage(
                    "BST-5010",
                    format!("no run {run_id} in {}", state.runs_dir().display()),
                )
            } else {
                BastionError::io(p.display(), e)
            }
        })?;
        serde_json::from_str(&text).map_err(|e| {
            BastionError::new(Exit::Failure, "BST-5011", format!("{}: {e}", p.display()))
        })
    }

    pub fn step_mut(&mut self, id: &str) -> Option<&mut StepRecord> {
        self.steps.iter_mut().find(|s| s.id == id)
    }
}

/// What the last successful deployment of a target left running
/// (`deployments/<stack>/<env>/<target>.json`): what `destroy` compares the stack with. It is
/// written only after every step of the target in a run succeeded, so a deployment that fails at
/// any point (its preflight included) leaves the record of what ran before in place. A destroy
/// without `--delete-data` keeps it (marked [`DeploymentRecord::data_kept_by`]): the data it
/// kept (volumes, PersistentVolumeClaims, a namespace Bastion created, VM data directories) is
/// found through it by a later `destroy --delete-data`, which removes it. Holds no secret
/// values.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentRecord {
    pub api_version: String,
    pub kind: String,
    pub stack: String,
    pub environment: String,
    pub target: String,
    /// The run that deployed it, and its command (`deploy`, `apply` or `provision`).
    pub run_id: String,
    pub command: String,
    pub lock_digest: String,
    pub recorded_at: String,
    /// [`crate::render::identity`] of what is running: the application part from the last
    /// successful `deploy` or `apply`, the infrastructure part from the last successful
    /// `provision` or `apply`.
    pub identity: Value,
    /// Kubernetes targets: what destroy must remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubernetes: Option<KubernetesRecord>,
    /// The destroy run without `--delete-data` that removed the application and kept its
    /// data: the record then describes what remains of the deployment. A destroy of a
    /// deployment that never succeeded writes the record itself (its `runId` and `command`
    /// are then that destroy's). Cleared by the next successful deployment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_kept_by: Option<String>,
}

/// What the deployments of a Kubernetes target installed since the record began. A deployment
/// never uninstalls a release, or deletes a Secret, that the stack no longer names, so each
/// successful deployment adds to the record what it installed and keeps what earlier ones did
/// (while the kube context and namespace stay the same). Destroy removes all of it, each object
/// only after its ownership labels were read.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KubernetesRecord {
    #[serde(default)]
    pub helm_releases: Vec<RecordedRelease>,
    /// Secrets Bastion creates (managed and generated TLS Secrets).
    #[serde(default)]
    pub secrets: Vec<String>,
    /// The Edge resources ConfigMap.
    #[serde(default)]
    pub config_map: bool,
    /// Bastion created the namespace (`kubernetes.createNamespace`).
    #[serde(default)]
    pub namespace_created: bool,
    /// The objects of the rendered `manifests/` (ExternalSecrets, Certificates).
    #[serde(default)]
    pub manifest_objects: Vec<RecordedObject>,
    /// The cluster the deployment went to: the uid of its `kube-system` namespace, read
    /// through the target's kube context and kubeconfig. Absent when it could not be read
    /// (RBAC) and in records of older builds; then only the context name binds the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_uid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecordedRelease {
    pub name: String,
    /// Catalog product of the release (`postgres` and `nexus` hold data).
    pub product: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecordedObject {
    pub kind: String,
    pub resource: String,
    pub name: String,
    /// The Secret its controller writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub produces: Option<String>,
}

impl KubernetesRecord {
    /// Add what `earlier` recorded and `self` does not name, after `self`'s own entries.
    pub fn keep(&mut self, earlier: &KubernetesRecord) {
        for r in &earlier.helm_releases {
            if !self.helm_releases.iter().any(|x| x.name == r.name) {
                self.helm_releases.push(r.clone());
            }
        }
        for n in &earlier.secrets {
            if !self.secrets.contains(n) {
                self.secrets.push(n.clone());
            }
        }
        self.config_map |= earlier.config_map;
        self.namespace_created |= earlier.namespace_created;
        if self.cluster_uid.is_none() {
            self.cluster_uid = earlier.cluster_uid.clone();
        }
        for o in &earlier.manifest_objects {
            if !self
                .manifest_objects
                .iter()
                .any(|x| x.resource == o.resource && x.name == o.name)
            {
                self.manifest_objects.push(o.clone());
            }
        }
    }
}

impl DeploymentRecord {
    pub fn new(run: &RunRecord, target: &str, identity: Value) -> Self {
        DeploymentRecord {
            api_version: API_VERSION.to_string(),
            kind: "DeploymentRecord".to_string(),
            stack: run.stack.clone(),
            environment: run.environment.clone(),
            target: target.to_string(),
            run_id: run.run_id.clone(),
            command: run.command.clone(),
            lock_digest: run.lock_digest.clone(),
            recorded_at: Utc::now().rfc3339(),
            identity,
            kubernetes: None,
            data_kept_by: None,
        }
    }

    /// The record of `target`; `None` when there is none. A record that cannot be read is an
    /// error (BST-5013): what is running is never guessed.
    pub fn load(
        state: &StateDir,
        stack: &str,
        env: &str,
        target: &str,
    ) -> Result<Option<DeploymentRecord>> {
        let p = state.deployment_record_file(stack, env, target);
        let text = match std::fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(BastionError::io(p.display(), e)),
        };
        serde_json::from_str(&text).map(Some).map_err(|e| {
            BastionError::failure(
                "BST-5013",
                format!("deployment record {} cannot be read: {e}", p.display()),
            )
            .with_hint("restore it from a backup of the state directory, or deploy the target again, which writes it anew")
        })
    }

    pub fn save(&self, state: &StateDir) -> Result<()> {
        create_dir_mode(
            &state.deployments_dir(&self.stack, &self.environment),
            0o700,
        )?;
        let v = serde_json::to_value(self)
            .map_err(|e| BastionError::failure("BST-1100", e.to_string()))?;
        write_atomic(
            &state.deployment_record_file(&self.stack, &self.environment, &self.target),
            pretty_json(&v).as_bytes(),
            Some(0o600),
        )
    }
}

/// The targets of an environment that have a deployment record.
pub fn recorded_targets(state: &StateDir, stack: &str, env: &str) -> Result<Vec<String>> {
    let dir = state.deployments_dir(stack, env);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(BastionError::io(dir.display(), e)),
    };
    let mut names = Vec::new();
    for e in entries {
        let e = e.map_err(|e| BastionError::io(dir.display(), e))?;
        let name = e.file_name().to_string_lossy().to_string();
        if let Some(t) = name.strip_suffix(".json") {
            names.push(t.to_string());
        }
    }
    names.sort();
    Ok(names)
}

/// Append one line to `history/<stack>/<env>.jsonl`.
pub fn append_history(state: &StateDir, stack: &str, env: &str, entry: &Value) -> Result<()> {
    let p = state.history_file(stack, env);
    if let Some(parent) = p.parent() {
        create_dir_mode(parent, 0o700)?;
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .map_err(|e| BastionError::io(p.display(), e))?;
    crate::util::set_mode(&p, 0o600)?;
    let line = format!("{}\n", crate::util::canonical_json(entry));
    f.write_all(line.as_bytes())
        .map_err(|e| BastionError::io(p.display(), e))
}

pub fn read_history(state: &StateDir, stack: &str, env: &str) -> Result<Vec<Value>> {
    let p = state.history_file(stack, env);
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(BastionError::io(p.display(), e)),
    };
    Ok(text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect())
}

/// Why one target of a source environment is not promotion evidence for a lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromotionGap {
    /// No succeeded `deploy`/`apply` of the target is recorded.
    NeverDeployed(String),
    /// The target's latest succeeded deployment used another lock (digest given).
    OtherLock(String, String),
    /// The target's latest succeeded `deploy`/`apply` (run id given) does not record that the
    /// target's application steps and its verify step succeeded.
    Unverified(String, String),
}

/// Promotion evidence (`promotesFrom`): for every target of the source environment, the
/// latest succeeded `deploy` or `apply` that covered it must have used `digest` and must record
/// that the target's own application steps and its `<target>/verify` step succeeded (the
/// command and target list of a run are not evidence by themselves). A run limited with
/// `--target` covers only the targets it ran. Returns the targets that lack evidence; empty
/// means the promotion may proceed.
pub fn promotion_gaps(
    state: &StateDir,
    stack: &str,
    env: &str,
    targets: &[String],
    digest: &str,
) -> Result<Vec<PromotionGap>> {
    let history = read_history(state, stack, env)?;
    let mut gaps = Vec::new();
    for target in targets {
        let latest = history.iter().rev().find(|e| {
            e.get("status").and_then(Value::as_str) == Some("succeeded")
                && matches!(
                    e.get("command").and_then(Value::as_str),
                    Some("deploy") | Some("apply")
                )
                && e.get("targets")
                    .and_then(Value::as_array)
                    .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some(target.as_str())))
        });
        let Some(latest) = latest else {
            gaps.push(PromotionGap::NeverDeployed(target.clone()));
            continue;
        };
        match latest.get("lockDigest").and_then(Value::as_str) {
            Some(d) if d == digest => {
                if !deployed_and_verified(latest, target) {
                    let run = latest.get("runId").and_then(Value::as_str).unwrap_or("?");
                    gaps.push(PromotionGap::Unverified(target.clone(), run.to_string()));
                }
            }
            Some(d) => gaps.push(PromotionGap::OtherLock(target.clone(), d.to_string())),
            None => gaps.push(PromotionGap::NeverDeployed(target.clone())),
        }
    }
    Ok(gaps)
}

/// Whether a history entry records, for `target`, a succeeded application step (neither an
/// `infra-*` step nor `verify`), a succeeded `<target>/verify` step, and no step of the target
/// that did not succeed.
fn deployed_and_verified(entry: &Value, target: &str) -> bool {
    let prefix = format!("{target}/");
    let Some(steps) = entry.get("steps").and_then(Value::as_array) else {
        return false;
    };
    let mine: Vec<(&str, bool)> = steps
        .iter()
        .filter_map(|s| {
            let own = s.get("id").and_then(Value::as_str)?.strip_prefix(&prefix)?;
            let ok = s.get("status").and_then(Value::as_str) == Some("succeeded");
            Some((own, ok))
        })
        .collect();
    mine.iter().all(|(_, ok)| *ok)
        && mine.iter().any(|(id, _)| *id == "verify")
        && mine
            .iter()
            .any(|(id, _)| *id != "verify" && !id.starts_with("infra-"))
}

/// Whether the history of an environment records a succeeded infrastructure apply of `target`
/// (a `provision` or `apply` run whose `<target>/infra-apply` step succeeded) that no later
/// `destroy` undid: one that succeeded as a whole for that target, or whose
/// `<target>/infra-destroy` step succeeded (a partial destroy that removed this target's
/// infrastructure and failed elsewhere). Any other partial or failed destroy undoes nothing.
pub fn infra_applied(state: &StateDir, stack: &str, env: &str, target: &str) -> Result<bool> {
    let applied = format!("{target}/infra-apply");
    let destroyed = format!("{target}/infra-destroy");
    let succeeded = |e: &Value, id: &str| {
        e.get("steps")
            .and_then(Value::as_array)
            .is_some_and(|steps| {
                steps.iter().any(|s| {
                    s.get("id").and_then(Value::as_str) == Some(id)
                        && s.get("status").and_then(Value::as_str) == Some("succeeded")
                })
            })
    };
    for e in read_history(state, stack, env)?.iter().rev() {
        let str_of = |k: &str| e.get(k).and_then(Value::as_str);
        match str_of("command") {
            Some("destroy")
                if succeeded(e, &destroyed)
                    || (str_of("status") == Some("succeeded")
                        && e.get("targets")
                            .and_then(Value::as_array)
                            .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some(target)))) =>
            {
                return Ok(false);
            }
            Some("provision") | Some("apply") if succeeded(e, &applied) => return Ok(true),
            _ => {}
        }
    }
    Ok(false)
}

pub fn history_entry(run: &RunRecord, targets: &[String]) -> Value {
    json!({
        "apiVersion": API_VERSION,
        "kind": "HistoryEntry",
        "runId": run.run_id,
        "command": run.command,
        "stack": run.stack,
        "environment": run.environment,
        "lockDigest": run.lock_digest,
        "startedAt": run.started_at,
        "finishedAt": run.finished_at,
        "status": run.status,
        "targets": targets,
        "steps": run.steps.iter().map(|s| json!({"id": s.id, "status": s.status.as_str()})).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deployment_record_round_trips_and_an_unreadable_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        assert_eq!(
            DeploymentRecord::load(&state, "shop", "staging", "eu").unwrap(),
            None
        );
        let run = RunRecord::new("r1", "deploy", "shop", "staging", "sha256:x");
        let rec = DeploymentRecord::new(&run, "eu", json!({"namespace": "ferrum"}));
        rec.save(&state).unwrap();
        assert_eq!(
            DeploymentRecord::load(&state, "shop", "staging", "eu").unwrap(),
            Some(rec)
        );
        assert_eq!(
            recorded_targets(&state, "shop", "staging").unwrap(),
            vec!["eu".to_string()]
        );
        std::fs::write(state.deployment_record_file("shop", "staging", "eu"), "{").unwrap();
        let e = DeploymentRecord::load(&state, "shop", "staging", "eu").unwrap_err();
        assert_eq!(e.code, "BST-5013");
    }

    #[test]
    fn infra_applied_follows_the_last_provision_or_destroy_of_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let entry = |command: &str, status: &str, targets: &[&str], steps: &[(&str, &str)]| {
            json!({"command": command, "status": status, "targets": targets,
                   "steps": steps.iter().map(|(id, st)| json!({"id": id, "status": st})).collect::<Vec<_>>()})
        };
        let applied = || infra_applied(&state, "shop", "staging", "eu").unwrap();
        let add = |e: Value| append_history(&state, "shop", "staging", &e).unwrap();
        assert!(!applied());
        add(entry(
            "provision",
            "failed",
            &["eu"],
            &[("eu/infra-apply", "failed")],
        ));
        assert!(!applied());
        add(entry(
            "provision",
            "succeeded",
            &["eu"],
            &[("eu/infra-apply", "succeeded")],
        ));
        assert!(applied());
        // A partial destroy, or one of another target, undoes nothing of `eu`.
        add(entry("destroy", "partial", &["eu"], &[]));
        add(entry(
            "destroy",
            "partial",
            &["eu"],
            &[("eu/infra-destroy", "failed")],
        ));
        add(entry("destroy", "succeeded", &["us"], &[]));
        assert!(applied());
        add(entry("destroy", "succeeded", &["eu", "us"], &[]));
        assert!(!applied());
        add(entry(
            "apply",
            "succeeded",
            &["eu"],
            &[("eu/infra-apply", "succeeded")],
        ));
        assert!(applied());
        // A partial destroy that removed `eu`'s infrastructure and failed elsewhere undoes it.
        add(entry(
            "destroy",
            "partial",
            &["eu", "us"],
            &[
                ("eu/infra-destroy", "succeeded"),
                ("us/infra-destroy", "failed"),
            ],
        ));
        assert!(!applied());
    }

    #[test]
    fn deploy_lock_is_exclusive_and_released() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let h = holder("r1", "deploy");
        let lock = DeployLock::acquire(&state, "s", "dev", &h).unwrap();
        let second = DeployLock::acquire(&state, "s", "dev", &holder("r2", "deploy"));
        let err = second.unwrap_err();
        assert_eq!(err.code, "BST-5001");
        assert!(err.message.contains("r1"), "{}", err.message);
        drop(lock);
        let again = DeployLock::acquire(&state, "s", "dev", &holder("r3", "deploy")).unwrap();
        assert!(again.recovered.is_none());
    }

    #[test]
    fn stack_and_environment_never_collide() {
        let state = StateDir::new("/s");
        // `shop` + `prod-eu` and `shop-prod` + `eu` used to share `shop-prod-eu`.
        let a = ("shop", "prod-eu");
        let b = ("shop-prod", "eu");
        assert_ne!(state.lock_file(a.0, a.1), state.lock_file(b.0, b.1));
        assert_ne!(state.history_file(a.0, a.1), state.history_file(b.0, b.1));
        assert_ne!(state.deployed_dir(a.0, a.1), state.deployed_dir(b.0, b.1));
        assert_ne!(state.summary_file(a.0, a.1), state.summary_file(b.0, b.1));
        assert_ne!(
            state.outputs_file(a.0, a.1, "t"),
            state.outputs_file(b.0, b.1, "t")
        );
        assert!(
            state
                .deployed_dir("shop", "prod-eu")
                .ends_with("deployed/shop/prod-eu")
        );
        // The two deployment locks are independent.
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let _x = DeployLock::acquire(&state, a.0, a.1, &holder("r1", "deploy")).unwrap();
        let _y = DeployLock::acquire(&state, b.0, b.1, &holder("r2", "deploy")).unwrap();
    }

    #[test]
    fn stale_holder_record_is_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let p = state.lock_file("s", "dev");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            &p,
            serde_json::to_string(&holder("dead", "deploy")).unwrap(),
        )
        .unwrap();
        let l = DeployLock::acquire(&state, "s", "dev", &holder("r2", "deploy")).unwrap();
        assert_eq!(l.recovered.as_ref().unwrap().run_id, "dead");
    }

    #[test]
    fn runs_and_history_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let mut run = RunRecord::new("20261206T000000Z-abc123", "deploy", "s", "dev", "sha256:x");
        run.targets = vec!["t".into()];
        for id in ["t/deploy", "t/verify"] {
            run.steps.push(step(id, StepStatus::Succeeded));
        }
        run.status = "succeeded".into();
        run.save(&state).unwrap();
        let back = RunRecord::load(&state, &run.run_id).unwrap();
        assert_eq!(back, run);
        assert_eq!(back.targets, ["t"]);
        assert!(RunRecord::load(&state, "../etc").is_err());
        append_history(&state, "s", "dev", &history_entry(&run, &["t".into()])).unwrap();
        let both = ["t".to_string(), "u".to_string()];
        assert_eq!(
            promotion_gaps(&state, "s", "dev", &both, "sha256:x").unwrap(),
            vec![PromotionGap::NeverDeployed("u".into())]
        );
        assert_eq!(
            promotion_gaps(&state, "s", "dev", &both[..1], "sha256:y").unwrap(),
            vec![PromotionGap::OtherLock("t".into(), "sha256:x".into())]
        );
        assert!(
            promotion_gaps(&state, "s", "dev", &both[..1], "sha256:x")
                .unwrap()
                .is_empty()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(state.run_file(&run.run_id))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o777, 0o600);
        }
    }

    fn step(id: &str, status: StepStatus) -> StepRecord {
        StepRecord {
            id: id.into(),
            target: id.split('/').next().unwrap_or_default().into(),
            action: "x".into(),
            status,
            attempts: 1,
            started_at: None,
            finished_at: None,
            message: None,
            code: None,
            exit: None,
        }
    }

    #[test]
    fn promotion_credits_only_a_deployed_and_verified_target() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let record = |id: &str, command: &str, steps: &[&str]| {
            let mut run = RunRecord::new(id, command, "s", "staging", "sha256:x");
            for st in steps {
                run.steps.push(step(st, StepStatus::Succeeded));
            }
            run.status = "succeeded".into();
            let targets = ["a".to_string(), "b".to_string()];
            append_history(&state, "s", "staging", &history_entry(&run, &targets)).unwrap();
        };
        let gaps = |targets: &[&str]| {
            let targets: Vec<String> = targets.iter().map(|t| t.to_string()).collect();
            promotion_gaps(&state, "s", "staging", &targets, "sha256:x").unwrap()
        };
        // An `apply` that, for b, records only infrastructure steps (what a resume under
        // `provision` used to leave) credits a but not b.
        record(
            "r1",
            "apply",
            &[
                "a/infra-apply",
                "a/deploy",
                "a/verify",
                "b/infra-init",
                "b/infra-plan",
                "b/infra-apply",
            ],
        );
        assert_eq!(
            gaps(&["a", "b"]),
            vec![PromotionGap::Unverified("b".into(), "r1".into())]
        );
        // Deployed without a verify step, or verified without an application step: no evidence.
        record("r2", "deploy", &["a/deploy", "a/verify", "b/deploy"]);
        assert_eq!(
            gaps(&["b"]),
            vec![PromotionGap::Unverified("b".into(), "r2".into())]
        );
        record("r3", "deploy", &["a/deploy", "a/verify", "b/verify"]);
        assert_eq!(
            gaps(&["b"]),
            vec![PromotionGap::Unverified("b".into(), "r3".into())]
        );
        record(
            "r4",
            "deploy",
            &["a/deploy", "a/verify", "b/deploy", "b/verify"],
        );
        assert!(gaps(&["a", "b"]).is_empty());
        // A target whose step did not succeed is not evidence, even in a run marked succeeded.
        let mut run = RunRecord::new("r5", "deploy", "s", "staging", "sha256:x");
        run.steps.push(step("b/deploy", StepStatus::Succeeded));
        run.steps.push(step("b/verify", StepStatus::Skipped));
        run.status = "succeeded".into();
        append_history(&state, "s", "staging", &history_entry(&run, &["b".into()])).unwrap();
        assert_eq!(
            gaps(&["b"]),
            vec![PromotionGap::Unverified("b".into(), "r5".into())]
        );
    }
}
