//! The Bastion state directory (default `.bastion/` next to the stack file).
//!
//! ```text
//! .bastion/
//!   secrets/<stack>/<env>/        0700; generated.env + per-service env files (0600)
//!   locks/<stack>/<env>.lock      deployment lock (OS advisory lock + holder record)
//!   runs/<run-id>.json            resumable deployment runs (no secret values)
//!   history/<stack>/<env>.jsonl   one JSON object per finished run
//!   deployed/<stack>/<env>/       copy of the rendered output last deployed (for diff/drift)
//!   deployments/<stack>/<env>/<target>.json  what the stack environment may run on the target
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
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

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
    /// Last successfully deployed render baseline used by `diff` (advanced only after a target's
    /// deployment/provision succeeds, so failed or pre-mutation-rejected runs never mask changes).
    pub fn baseline_dir(&self, stack: &str, env: &str) -> PathBuf {
        self.root.join("baseline").join(stack).join(env)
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
    /// What the stack environment may run on each target ([`DeploymentRecord`]).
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

    /// Every recorded Nexus build, of any version.
    pub fn nexus_builds(&self) -> Vec<BuildRecord> {
        std::fs::read_dir(self.builds_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                name.starts_with("nexus-") && name.ends_with(".json")
            })
            .filter_map(|e| std::fs::read_to_string(e.path()).ok())
            .filter_map(|t| serde_json::from_str(&t).ok())
            .collect()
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
    /// Keep `recovered` in the lock file on drop until this run commits to starting
    /// ([`DeployLock::consume_recovered`]), so an early refusal (for example BST-5012 on
    /// `--resume`, or a failed identity check under the lock) never clears the evidence of an
    /// earlier cut-off run.
    keep_recovered: bool,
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
            keep_recovered: recovered.is_some(),
            recovered,
        })
    }

    /// Clear `keep_recovered`: this run has started its own work (or journaled itself), so
    /// dropping the lock may clear the file normally instead of restoring the recovered holder.
    pub fn consume_recovered(&mut self) {
        self.keep_recovered = false;
    }
}

impl Drop for DeployLock {
    fn drop(&mut self) {
        if self.keep_recovered
            && let Some(h) = &self.recovered
            && let Ok(data) = serde_json::to_string(h)
            && self.file.set_len(0).is_ok()
            && self.file.seek(SeekFrom::Start(0)).is_ok()
            && self.file.write_all(data.as_bytes()).is_ok()
        {
            let _ = self.file.sync_all();
        } else {
            let _ = self.file.set_len(0);
        }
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
    /// Optional target identity bound to this step (used by `<target>/infra-destroy-apply` so a
    /// retry only treats a prior destroy apply as covering the same infrastructure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Value>,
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
    /// Digest of the rendered inputs of this run's selected targets (including the Edge
    /// file-mode resources document): `--resume` requires the current inputs to match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_digest: Option<String>,
    /// Targets whose first-attempt ESO Nexus remote mapping was authorized for correction during
    /// this run, so `--resume` preserves stale invalid-Secret tolerance until ESO reconciles.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub remapped_nexus_eso_targets: BTreeSet<String>,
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
            render_digest: None,
            remapped_nexus_eso_targets: BTreeSet::new(),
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

/// The [`RunRecord`] of a run in progress, shared by the threads that execute its targets.
///
/// A transition is made in two parts: [`RunJournal::update`] changes the record in memory and
/// [`RunJournal::commit`] returns once a file holding that change is on disk. The file is always
/// the whole record, replaced atomically, so it is a state the run was really in. Transitions
/// that are waiting while another thread writes share the next write: each commit still returns
/// only after its own change is durable, and an older record never replaces a newer one.
pub struct RunJournal<'a> {
    state: &'a StateDir,
    record: Mutex<Versioned>,
    /// Version of the record on disk. Held while writing, so writes are ordered; taken before
    /// `record`, never after it.
    durable: Mutex<u64>,
    /// The first save that failed for good. A run that cannot be recorded must stop.
    failure: Mutex<Option<BastionError>>,
}

/// Pauses before a failed save of the run record is tried again.
const SAVE_RETRIES: [Duration; 2] = [Duration::from_millis(50), Duration::from_millis(250)];

struct Versioned {
    run: RunRecord,
    version: u64,
}

impl<'a> RunJournal<'a> {
    pub fn new(state: &'a StateDir, run: RunRecord) -> Self {
        RunJournal {
            state,
            record: Mutex::new(Versioned { run, version: 1 }),
            durable: Mutex::new(0),
            failure: Mutex::new(None),
        }
    }

    pub fn read<R>(&self, f: impl FnOnce(&RunRecord) -> R) -> R {
        f(&self.record().run)
    }

    /// Change the record in memory. Pass the returned version to [`RunJournal::commit`] before
    /// acting on the change.
    pub fn update(&self, f: impl FnOnce(&mut RunRecord)) -> u64 {
        let mut r = self.record();
        f(&mut r.run);
        r.version += 1;
        r.version
    }

    /// Return once the record on disk includes the update that gave `version`. A save that fails
    /// is tried again briefly; when it still fails the change stays in memory (a later commit
    /// writes it) and [`RunJournal::failure`] says so from then on.
    pub fn commit(&self, version: u64) -> Result<()> {
        let mut durable = self.durable.lock().unwrap_or_else(|e| e.into_inner());
        if *durable >= version {
            return Ok(());
        }
        let mut retries = SAVE_RETRIES.iter();
        loop {
            let (run, latest) = {
                let r = self.record();
                (r.run.clone(), r.version)
            };
            match run.save(self.state) {
                Ok(()) => {
                    *durable = latest;
                    return Ok(());
                }
                Err(e) => match retries.next() {
                    Some(pause) => std::thread::sleep(*pause),
                    None => {
                        self.failed().get_or_insert_with(|| e.clone());
                        return Err(e);
                    }
                },
            }
        }
    }

    /// Why the run must stop: a transition of it could not be saved.
    pub fn failure(&self) -> Option<BastionError> {
        self.failed().clone()
    }

    fn failed(&self) -> MutexGuard<'_, Option<BastionError>> {
        self.failure.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn into_record(self) -> RunRecord {
        self.record
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .run
    }

    fn record(&self) -> MutexGuard<'_, Versioned> {
        self.record.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What this stack environment may have running on a target
/// (`deployments/<stack>/<env>/<target>.json`): what `destroy` compares the stack with and
/// looks for. A deployment writes it before its first step (marked
/// [`DeploymentRecord::pending_run`]), with what that run may create (a Kubernetes target's
/// releases, Secrets and objects, added to what earlier runs recorded, and the cluster it reads
/// the identity of), so a run that fails at any point, its preflight included, leaves a record
/// of what it may have created; and again once every step of the target succeeded. A destroy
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
    /// The last run that deployed it successfully, and its command (`deploy`, `apply` or
    /// `provision`); for a target no run deployed successfully yet, the last run that set out
    /// to (then also its [`DeploymentRecord::pending_run`]).
    pub run_id: String,
    pub command: String,
    pub lock_digest: String,
    pub recorded_at: String,
    /// [`crate::render::identity`] of what may be running: the application part from the last
    /// `deploy` or `apply`, the infrastructure part from the last `provision` or `apply` (one
    /// that failed included: a deployment under other names is refused, BST-5207, so the parts
    /// only change when nothing was recorded for them yet).
    pub identity: Value,
    /// Kubernetes targets: what destroy must remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubernetes: Option<KubernetesRecord>,
    /// VM targets: Ansible inventory hostnames converged by `site.yml` (and inline `vm.hosts`).
    /// `verify` and `destroy` require every recorded host to complete so a reduced external
    /// inventory cannot silently skip live hosts and delete their backing infrastructure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vm_hosts: Vec<String>,
    /// VM targets: machine identities (`host_id`) reported by `site.yml` per inventory hostname,
    /// so a clean replacement VM reusing an existing alias cannot satisfy `verify` or `destroy`
    /// while the original VM is still running.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vm_host_ids: BTreeMap<String, String>,
    /// VM hosts whose Bastion ownership was verified by a SUCCEEDED `site.yml` converge (never
    /// populated by `identify.yml` alone or by failed deploys/replaced hosts). Only hosts in this
    /// map with matching pre-run machine IDs qualify for automatic legacy target adoption.
    ///
    /// Stored as `Option` so an explicitly tracked empty set (`Some({})`, serialized as
    /// `"vmVerifiedHostIds": {}`) is never confused with a pre-field legacy record (`None`, field
    /// omitted on disk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_verified_host_ids: Option<BTreeMap<String, String>>,
    /// Non-secret SHA-256 fingerprint (`"sha256:<hex>"`) of `NEXUS_SECRET_KEY` deployed for a
    /// non-Kubernetes target (Compose or VM), retained across data-keeping destroys (and across
    /// `--delete-data` destroys when Nexus used a referenced external database) so a redeploy
    /// or recovery never silently replaces the master encryption key against existing Nexus data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nexus_key_fingerprint: Option<String>,
    /// Nexus database storage mode(s) deployed on a non-Kubernetes target (Compose or VM), e.g.
    /// `"sqlite"`, `"managed-postgres"`, `"referenced"`, or `"unknown-legacy"`. Retained across
    /// stack edits and destroys so `--delete-data` knows when referenced database data survives
    /// local volume or host teardown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nexus_storages: Vec<String>,
    /// True once a Compose target has completed `docker compose up` with Bastion-managed
    /// PostgreSQL (`postgres` profile). Combined with `nexus_key_fingerprint.is_none()` and empty
    /// `nexus_storages`, this lets first-time Nexus enablement prove (together with a live
    /// database table check) that an existing `<project>_postgres-data` volume belongs to Edge
    /// alone and has never held Nexus data.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compose_postgres_created: bool,
    /// True when a target's recorded VM hosts were all explicitly retired via `--retire-vm-host`
    /// during a data-keeping destroy, making the resulting empty `vm_hosts` set authoritative so
    /// a follow-up destroy never falls back to an external inventory that may hold another
    /// target's hosts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vm_hosts_retired: bool,
    /// The destroy run without `--delete-data` that removed the application and kept its
    /// data: the record then describes what remains of the deployment. A destroy that finds no
    /// record (a state directory written before attempts were recorded) writes it itself (its
    /// `runId` and `command` are then that destroy's). Cleared by the next successful
    /// deployment (`deploy` or `apply`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_kept_by: Option<String>,
    /// The run that wrote the record before its first step and has not (or not yet) deployed
    /// the target successfully: what the record holds includes what that run may have
    /// created. Cleared when a run's steps of the target all succeed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_run: Option<String>,
    /// SHA-256 of the `bastion.deployed.json` of the run named by `runId` ([`crate::baseline`]):
    /// `verify` and `drift` accept no other baseline. Absent for a target no run deployed yet, and
    /// after a destroy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_digest: Option<String>,
    /// True when only `provision` has ever acted on this target (no `deploy` or `apply` and no
    /// kept application data): `destroy` skips application teardown and destroys only the
    /// managed infrastructure.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub infra_only: bool,
    /// True while this record came only from infrastructure `provision` with no completed
    /// application deployment (`deploy` / `apply`). Preserved across failed application attempts
    /// so a refused `deploy` retry cannot promote provision-only state into prior application
    /// ownership (BST-5210 / BST-5307).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub app_never_deployed: bool,
    /// Docker daemon ID (`docker info --format '{{.ID}}'`) that created a Compose target's
    /// project, used to verify legacy untargeted Compose objects belong to the same Docker daemon
    /// even if `DOCKER_HOST` or the active Docker context changes (BST-5307).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_daemon_id: Option<String>,
    /// Explicit per-target record of whether this target attempted/deployed Nexus (`Some(true)`),
    /// is known NOT to have attempted Nexus (`Some(false)`, preventing environment-wide renders
    /// from triggering false BST-3076 blocks on Edge-only VMs), or came from a legacy record
    /// predating this field (`None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nexus_attempted: Option<bool>,
    /// True when an unfinished/failed application deploy/apply attempt included Nexus and has not
    /// yet been resolved by a succeeding application deploy/apply or clean teardown (`destroy`).
    /// Preserved across infrastructure-only `provision` runs so a no-change provision can never
    /// hide an active writer left behind by an earlier failed application rollout (BST-3076).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nexus_unresolved: bool,
    /// VM hostname(s) that have deployed or attempted `ferrum_nexus` on this target (persisted
    /// before rollout and retained across failed attempts and `provision` runs until cleanly
    /// destroyed or explicitly retired via `--retire-vm-host`), preventing a single VM target
    /// from moving `ferrum_nexus` to another host while the prior writer is still running.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vm_nexus_hosts: Vec<String>,
}

/// What the deployments of a Kubernetes target installed since the record began. A deployment
/// never uninstalls a release, or deletes a Secret, that the stack no longer names, so each
/// deployment adds to the record what it may install (before its first step) and keeps what
/// earlier ones did (while the kube context and namespace stay the same). Destroy removes all
/// of it, each object only after its ownership labels were read.
/// Structured ExternalSecret mapping for `ferrum-nexus-credentials/secret-key` (preserves exact
/// field boundaries even when `remoteKey` or `property` contains `/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EsoKeyRef {
    pub store_kind: String,
    pub store_name: String,
    pub remote_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
}

impl EsoKeyRef {
    /// Slash-joined format written by earlier builds (`"<storeKind>/<storeName>/<remoteKey>/<property>"`).
    pub fn legacy_joined(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.store_kind,
            self.store_name,
            self.remote_key,
            self.property.as_deref().unwrap_or("")
        )
    }
}

/// Persisted ExternalSecret mapping supporting both the current structured [`EsoKeyRef`] object
/// and legacy slash-joined string records written by earlier builds so existing deployment records
/// stay readable instead of failing with `BST-5013`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StoredEsoKeyRef {
    Structured(EsoKeyRef),
    Legacy(String),
}

impl StoredEsoKeyRef {
    /// True iff this persisted ESO mapping unambiguously matches `desired`. Structured records
    /// compare exact fields; legacy slash-joined strings match only when both the stored string
    /// (exactly 3 `/` separators) and `desired` contain no `/` inside any field, failing closed
    /// on ambiguous slash-bearing legacy strings without making the deployment record unreadable.
    pub fn matches(&self, desired: &EsoKeyRef) -> bool {
        match self {
            Self::Structured(s) => s == desired,
            Self::Legacy(raw) => {
                let prop = desired.property.as_deref().unwrap_or("");
                raw.matches('/').count() == 3
                    && !desired.store_kind.contains('/')
                    && !desired.store_name.contains('/')
                    && !desired.remote_key.contains('/')
                    && !prop.contains('/')
                    && raw
                        == &format!(
                            "{}/{}/{}/{}",
                            desired.store_kind, desired.store_name, desired.remote_key, prop
                        )
            }
        }
    }

    /// True iff `self` agrees with an independently recorded structured cluster reference
    /// `cm_ref` (from owned `ConfigMap/ferrum-bastion-target`). Unlike [`Self::matches`], this
    /// permits a slash-bearing legacy string when `cm_ref.legacy_joined()` reproduces it verbatim
    /// while still failing closed on any mismatch.
    pub fn consistent_with_cluster_ref(&self, cm_ref: &EsoKeyRef) -> bool {
        match self {
            Self::Structured(s) => s == cm_ref,
            Self::Legacy(raw) => raw == &cm_ref.legacy_joined(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KubernetesRecord {
    #[serde(default)]
    pub helm_releases: Vec<RecordedRelease>,
    /// Secrets Bastion creates (managed and generated TLS Secrets).
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Key names Bastion previously wrote into each managed Secret (populated only after
    /// `k8s_secrets` succeeds, never before), so a missing previously deployed key fails closed
    /// with BST-6113 instead of being silently regenerated while genuinely new keys reconcile.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_keys: BTreeMap<String, Vec<String>>,
    /// Non-secret SHA-256 fingerprints (`"sha256:<hex>"`) of generated credential values actually
    /// deployed/recovered for this target (keyed by logical secret name, e.g. `postgresPassword`,
    /// `nexusSecretKey`), so local `.bastion/secrets/generated.env` recovery only accepts a value
    /// bound to this target.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_fingerprints: BTreeMap<String, String>,
    /// Non-secret SHA-256 fingerprint (`"sha256:<hex>"`) of an externally sourced `nexusSecretKey`
    /// written by Bastion into `ferrum-nexus-credentials` (kept separate from
    /// `secret_fingerprints`, which tracks Bastion-generated credentials for destroy retention).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_nexus_key_fingerprint: Option<String>,
    /// ExternalSecret mapping of `ferrum-nexus-credentials/secret-key` once Nexus has deployed in
    /// `externalSecret:` mode (structured [`EsoKeyRef`] for current builds, with backward-compatible
    /// decoding for legacy string records). Allows unchanged ESO redeploys after `destroy` while
    /// refusing (`BST-6113`) handoffs from non-ESO sources or changes to the remote key mapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_nexus_eso_ref: Option<StoredEsoKeyRef>,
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
    /// Highest-precedence Nexus database storage mode recorded for this target (`"referenced"`,
    /// `"unknown-legacy"`, `"managed-postgres"`, or `"sqlite"`), kept for backward compatibility
    /// alongside [`Self::nexus_storages`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nexus_storage: Option<String>,
    /// All historical Nexus database storage modes deployed for this target (e.g.
    /// `"referenced"`, `"managed-postgres"`, `"sqlite"`, `"unknown-legacy"`). Preserved
    /// monotonically across inventory merges so switching Nexus storage (for example from managed
    /// PostgreSQL to SQLite) without confirming prior data removal never drops credential
    /// protection for an earlier backend.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub nexus_storages: BTreeSet<String>,
    /// True when `record_attempts` added Nexus to this record before `k8s_secrets` or the
    /// `ferrum-nexus` Helm upgrade established any Nexus storage mode. Distinguishes an
    /// unexecuted attempt from a pre-tracking legacy record (which deserializes as `false` and
    /// escalates to `"unknown-legacy"`). Cleared once Nexus storage is established.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nexus_storage_pending: bool,
    /// Kubernetes `.metadata.uid` of `PVC/data-ferrum-postgres-0` recorded only when this
    /// deployment created the claim (absent before the `ferrum-postgres` upgrade), never replaced
    /// on a pre-existing or restored claim, and cleared if a live claim's UID differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres_pvc_uid: Option<String>,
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
    /// All known Nexus storage modes recorded for this target (combining legacy scalar
    /// `nexus_storage` and multi-backend `nexus_storages`).
    pub fn all_nexus_storages(&self) -> BTreeSet<String> {
        let mut out = self.nexus_storages.clone();
        if let Some(s) = &self.nexus_storage {
            out.insert(s.clone());
        }
        out
    }

    /// Record a Nexus storage mode in `nexus_storages` and keep scalar `nexus_storage` at the
    /// highest-protection precedence (`referenced` > `unknown-legacy` > `managed-postgres` >
    /// `sqlite`).
    pub fn add_nexus_storage(&mut self, mode: &str) {
        self.nexus_storages.insert(mode.to_string());
        let rank = |m: &str| match m {
            "referenced" => 4,
            "unknown-legacy" => 3,
            "managed-postgres" => 2,
            "sqlite" => 1,
            _ => 0,
        };
        if self
            .nexus_storage
            .as_deref()
            .is_none_or(|cur| rank(mode) > rank(cur))
        {
            self.nexus_storage = Some(mode.to_string());
        }
    }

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
        for (secret, keys) in &earlier.secret_keys {
            let entry = self.secret_keys.entry(secret.clone()).or_default();
            for k in keys {
                if !entry.contains(k) {
                    entry.push(k.clone());
                }
            }
            entry.sort();
        }
        for (gen_name, fp) in &earlier.secret_fingerprints {
            self.secret_fingerprints
                .entry(gen_name.clone())
                .or_insert_with(|| fp.clone());
        }
        if self.external_nexus_key_fingerprint.is_none() {
            self.external_nexus_key_fingerprint = earlier.external_nexus_key_fingerprint.clone();
        }
        if self.external_nexus_eso_ref.is_none() {
            self.external_nexus_eso_ref = earlier.external_nexus_eso_ref.clone();
        }
        self.config_map |= earlier.config_map;
        self.namespace_created |= earlier.namespace_created;
        if self.cluster_uid.is_none() {
            self.cluster_uid = earlier.cluster_uid.clone();
        }
        if self.postgres_pvc_uid.is_none() {
            self.postgres_pvc_uid = earlier.postgres_pvc_uid.clone();
        }
        let mut storages = self.all_nexus_storages();
        let earlier_storages = earlier.all_nexus_storages();
        let earlier_had_nexus = earlier
            .helm_releases
            .iter()
            .any(|r| r.name == "ferrum-nexus")
            || earlier
                .secrets
                .iter()
                .any(|s| s == "ferrum-nexus-credentials");
        if earlier_had_nexus && earlier_storages.is_empty() && !earlier.nexus_storage_pending {
            // Pre-tracking legacy record (e.g. kept-data record whose render dir is already gone):
            // never let a subsequent deploy attempt overwrite unknown historical storage.
            storages.insert("unknown-legacy".to_string());
        }
        storages.extend(earlier_storages);
        self.nexus_storage = None;
        self.nexus_storages.clear();
        for mode in storages {
            self.add_nexus_storage(&mode);
        }
        self.nexus_storage_pending = (self.nexus_storage_pending || earlier.nexus_storage_pending)
            && self.all_nexus_storages().is_empty();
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
            vm_hosts: Vec::new(),
            vm_host_ids: BTreeMap::new(),
            vm_verified_host_ids: None,
            nexus_key_fingerprint: None,
            nexus_storages: Vec::new(),
            compose_postgres_created: false,
            vm_hosts_retired: false,
            data_kept_by: None,
            pending_run: None,
            baseline_digest: None,
            infra_only: false,
            app_never_deployed: false,
            compose_daemon_id: None,
            nexus_attempted: None,
            nexus_unresolved: false,
            vm_nexus_hosts: Vec::new(),
        }
    }

    /// Verified VM host machine identities from SUCCEEDED `site.yml` converges (never populated by
    /// `identify.yml` alone or failed attempts).
    ///
    /// - `Some(map)` is authoritative (including an explicitly tracked empty set `Some({})`), so
    ///   an empty verified map is never re-seeded from `vm_host_ids`.
    /// - `None` (a legacy pre-field record) seeds from `vm_host_ids` restricted to `vm_hosts` ONLY
    ///   when the record represents a completed application deployment (`pending_run.is_none() &&
    ///   !infra_only && !app_never_deployed`).
    pub fn resolved_vm_verified_host_ids(&self) -> BTreeMap<String, String> {
        if let Some(ref verified) = self.vm_verified_host_ids {
            return verified.clone();
        }
        if self.pending_run.is_none()
            && !self.infra_only
            && !self.app_never_deployed
            && !self.vm_hosts.is_empty()
        {
            return self
                .vm_host_ids
                .iter()
                .filter(|(h, id)| self.vm_hosts.contains(*h) && !id.is_empty())
                .map(|(h, id)| (h.clone(), id.clone()))
                .collect();
        }
        BTreeMap::new()
    }

    /// Record a non-Kubernetes Nexus storage mode (`"sqlite"`, `"managed-postgres"`,
    /// `"referenced"`, or `"unknown-legacy"`) without losing prior modes.
    pub fn add_nexus_storage(&mut self, mode: &str) {
        if !self.nexus_storages.iter().any(|s| s == mode) {
            self.nexus_storages.push(mode.to_string());
        }
    }

    /// Record a non-Kubernetes Nexus key fingerprint and storage mode while preserving
    /// `"unknown-legacy"` if an earlier legacy record already carried a fingerprint without any
    /// storage history.
    pub fn set_nexus_binding(&mut self, fp: String, storage: Option<&str>) {
        if self.nexus_key_fingerprint.is_some() && self.nexus_storages.is_empty() {
            self.add_nexus_storage("unknown-legacy");
        }
        self.nexus_key_fingerprint = Some(fp);
        if let Some(st) = storage {
            self.add_nexus_storage(st);
        }
    }

    /// True when a non-Kubernetes target holds a recorded `NEXUS_SECRET_KEY` fingerprint whose
    /// database data survives local `--delete-data` teardown (referenced external database, or
    /// unknown/legacy storage history).
    pub fn retains_nexus_key_after_delete_data(&self) -> bool {
        if self.nexus_key_fingerprint.is_none() {
            return false;
        }
        self.nexus_storages.is_empty()
            || self
                .nexus_storages
                .iter()
                .any(|s| s == "referenced" || s == "unknown-legacy")
    }

    /// The record of `target`; `None` when there is none. A record that cannot be read, or that is
    /// of another target (restored or copied into the wrong place), is an error (BST-5013): what is
    /// running is never guessed, and nothing acts on what another environment runs.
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
        let refused = |why: String| {
            BastionError::failure("BST-5013", format!("deployment record {} {why}", p.display()))
                .with_hint("restore the target's own record from a backup of the state directory. Without one, check what is running, move the file away and deploy the target again")
        };
        let rec: DeploymentRecord =
            serde_json::from_str(&text).map_err(|e| refused(format!("cannot be read: {e}")))?;
        if (&*rec.stack, &*rec.environment, &*rec.target) != (stack, env, target) {
            return Err(refused(format!(
                "is of {}/{}/{}, not of {stack}/{env}/{target}",
                rec.stack, rec.environment, rec.target
            )));
        }
        Ok(Some(rec))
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

/// Append one line to `history/<stack>/<env>.jsonl`. A last line that was cut off while it was
/// appended is ended first, or the new entry would be lost with it. The callers hold the
/// environment's [`DeployLock`]; without it, the worst outcome is an empty line, which is not an
/// entry: the entry and the line break before it are one write.
pub fn append_history(state: &StateDir, stack: &str, env: &str, entry: &Value) -> Result<()> {
    let p = state.history_file(stack, env);
    if let Some(parent) = p.parent() {
        create_dir_mode(parent, 0o700)?;
    }
    let mut f = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&p)
        .map_err(|e| BastionError::io(p.display(), e))?;
    crate::util::set_mode(&p, 0o600)?;
    let cut_off = ends_mid_line(&mut f).map_err(|e| BastionError::io(p.display(), e))?;
    let line = format!(
        "{}{}\n",
        if cut_off { "\n" } else { "" },
        crate::util::canonical_json(entry)
    );
    f.write_all(line.as_bytes())
        .map_err(|e| BastionError::io(p.display(), e))
}

/// Whether `f` has content that does not end with a line break.
fn ends_mid_line(f: &mut File) -> std::io::Result<bool> {
    if f.metadata()?.len() == 0 {
        return Ok(false);
    }
    f.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    f.read_exact(&mut last)?;
    Ok(last != *b"\n")
}

/// Every entry of the environment's history, oldest first.
pub fn read_history(state: &StateDir, stack: &str, env: &str) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for_each_history_entry(state, stack, env, |e| out.push(e))?;
    Ok(out)
}

/// The last entry of the environment's history, without keeping the others.
pub fn last_history_entry(state: &StateDir, stack: &str, env: &str) -> Result<Option<Value>> {
    let mut last = None;
    for_each_history_entry(state, stack, env, |e| last = Some(e))?;
    Ok(last)
}

/// Pass every entry of the environment's history to `f`, oldest first, reading one line at a
/// time. Of a line that is not JSON (one cut off while it was appended), only the
/// [`entries_of_damaged_line`] count; a file that is not UTF-8 is an error, whichever line it is
/// on.
fn for_each_history_entry(
    state: &StateDir,
    stack: &str,
    env: &str,
    mut f: impl FnMut(Value),
) -> Result<()> {
    let p = state.history_file(stack, env);
    let file = match File::open(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(BastionError::io(p.display(), e)),
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| BastionError::io(p.display(), e))?;
        if n == 0 {
            return Ok(());
        }
        match serde_json::from_str(&line) {
            Ok(e) => f(e),
            Err(_) => entries_of_damaged_line(&line).into_iter().for_each(&mut f),
        }
    }
}

/// The complete entries of a damaged line: Bastion 1.6.0 and older appended the next entry
/// directly to one that was cut off, or that lacked only its line break.
fn entries_of_damaged_line(line: &str) -> Vec<Value> {
    let (mut entries, mut at) = (Vec::new(), 0);
    while let Some(brace) = line[at..].find('{') {
        at += brace;
        let mut values = serde_json::Deserializer::from_str(&line[at..]).into_iter::<Value>();
        match values.next() {
            // Not an object inside an entry that was cut off.
            Some(Ok(e)) if e["kind"] == "HistoryEntry" => {
                entries.push(e);
                at += values.byte_offset();
            }
            _ => at += 1,
        }
    }
    entries
}

/// The latest runs of one or more environments: what sorting [`without_finished_starts`] of all
/// of them by `startedAt` (stable) and keeping the last `limit` gives, while holding only that
/// many entries and the start entries that have no end yet.
pub struct RecentRuns {
    limit: usize,
    /// Keyed by `startedAt`, then by position across the environments added.
    kept: BTreeMap<(Option<String>, usize), Value>,
    read: usize,
}

impl RecentRuns {
    pub fn new(limit: usize) -> Self {
        RecentRuns {
            limit,
            kept: BTreeMap::new(),
            read: 0,
        }
    }

    pub fn add_environment(&mut self, state: &StateDir, stack: &str, env: &str) -> Result<()> {
        // Start entries by run: dropped by a later end of the same run, else kept in the end.
        let mut open: BTreeMap<String, Vec<(usize, Value)>> = BTreeMap::new();
        for_each_history_entry(state, stack, env, |e| {
            let at = self.read;
            self.read += 1;
            if is_start(&e) {
                open.entry(run_id_of(&e).to_string())
                    .or_default()
                    .push((at, e));
            } else {
                open.remove(run_id_of(&e));
                self.keep(at, e);
            }
        })?;
        for (at, e) in open.into_values().flatten() {
            self.keep(at, e);
        }
        Ok(())
    }

    fn keep(&mut self, at: usize, e: Value) {
        let started = e
            .get("startedAt")
            .and_then(Value::as_str)
            .map(str::to_string);
        self.kept.insert((started, at), e);
        if self.kept.len() > self.limit {
            self.kept.pop_first();
        }
    }

    /// The runs kept, oldest first.
    pub fn into_entries(self) -> Vec<Value> {
        self.kept.into_values().collect()
    }
}

/// Why one target of a source environment is not promotion evidence for a lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromotionGap {
    /// No run that changed the target is recorded.
    NeverDeployed(String),
    /// The latest run that changed the target used another lock (digest given).
    OtherLock(String, String),
    /// The latest `deploy`/`apply` that changed the target (run id given) does not record that
    /// the target's application steps and its verify step succeeded.
    Unverified(String, String),
    /// The latest run that changed the target (run id and command given) was a `provision` or
    /// `destroy`: what the target runs now was not deployed and verified as a whole.
    Superseded(String, String, String),
    /// The latest run that may have changed the target (run id and command given) started and
    /// never recorded its end (it was killed or cut off): what it changed is unknown.
    Unfinished(String, String, String),
}

/// The status of the history entry a run appends when it starts changing anything, before its
/// final entry.
pub const RUN_STARTED: &str = "running";

/// Whether a history entry is the start entry of a run ([`RUN_STARTED`]).
fn is_start(entry: &Value) -> bool {
    entry.get("status").and_then(Value::as_str) == Some(RUN_STARTED)
}

fn run_id_of(entry: &Value) -> &str {
    entry.get("runId").and_then(Value::as_str).unwrap_or("")
}

/// The history without the start entries of runs that recorded an end after them: what remains
/// of a run is its final entry or, for a run cut off before it finished, its start entry, which
/// stands for whatever that run may have changed. A resumed run that is cut off again keeps its
/// latest start entry.
pub fn without_finished_starts(history: Vec<Value>) -> Vec<Value> {
    let mut ended: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut out: Vec<Value> = Vec::with_capacity(history.len());
    for e in history.into_iter().rev() {
        let id = run_id_of(&e).to_string();
        if is_start(&e) {
            if ended.contains(&id) {
                continue;
            }
        } else {
            ended.insert(id);
        }
        out.push(e);
    }
    out.reverse();
    out
}

/// One target of a promotion source environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotionSource {
    pub name: String,
    /// The target's blueprint installs the application during the infrastructure apply (a VM
    /// fleet without its own hosts): its `<target>/infra-apply` step is its deployment.
    pub installed_by_infra: bool,
}

/// Promotion evidence (`promotesFrom`): for every target of the source environment, the latest
/// run that changed it (a `deploy`, `apply`, `provision` or `destroy` that covered it with a
/// step other than `verify`, whatever its outcome, or one that started and never recorded its
/// end) must be a `deploy` or `apply` that used `digest` and records that the target's own
/// deployment steps and its `<target>/verify` step succeeded in that run. A later destroy or
/// provision, a later attempt that failed, or one cut off before it finished takes the evidence
/// away until the target is deployed and verified again. A run limited with `--target` covers
/// only the targets it ran. Returns the targets that lack evidence; empty means the promotion
/// may proceed.
pub fn promotion_gaps(
    state: &StateDir,
    stack: &str,
    env: &str,
    targets: &[PromotionSource],
    digest: &str,
) -> Result<Vec<PromotionGap>> {
    let history = without_finished_starts(read_history(state, stack, env)?);
    let mut gaps = Vec::new();
    for t in targets {
        let target = &t.name;
        let Some(latest) = history.iter().rev().find(|e| changed_target(e, target)) else {
            gaps.push(PromotionGap::NeverDeployed(target.clone()));
            continue;
        };
        let run = latest
            .get("runId")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string();
        let command = latest.get("command").and_then(Value::as_str).unwrap_or("?");
        if is_start(latest) {
            gaps.push(PromotionGap::Unfinished(
                target.clone(),
                run,
                command.to_string(),
            ));
            continue;
        }
        if !matches!(command, "deploy" | "apply") {
            gaps.push(PromotionGap::Superseded(
                target.clone(),
                run,
                command.to_string(),
            ));
            continue;
        }
        match latest.get("lockDigest").and_then(Value::as_str) {
            Some(d) if d == digest => {
                if !deployed_and_verified(latest, target, t.installed_by_infra) {
                    gaps.push(PromotionGap::Unverified(target.clone(), run));
                }
            }
            Some(d) => gaps.push(PromotionGap::OtherLock(target.clone(), d.to_string())),
            None => gaps.push(PromotionGap::NeverDeployed(target.clone())),
        }
    }
    Ok(gaps)
}

/// The first run recorded in the environment's history after `run` (its id and command): the
/// first entry of another run after the last entry of `run` or, when `run` left no entry (it
/// was cut off before it finished), the first entry of another run that started after it.
pub fn later_run(state: &StateDir, run: &RunRecord) -> Result<Option<(String, String)>> {
    let history = read_history(state, &run.stack, &run.environment)?;
    let str_of = |e: &Value, k: &str| e.get(k).and_then(Value::as_str).map(str::to_string);
    let own = |e: &Value| str_of(e, "runId").as_deref() == Some(run.run_id.as_str());
    let later = match history.iter().rposition(own) {
        Some(last) => history[last + 1..].iter().find(|e| !own(e)),
        None => history.iter().find(|e| {
            !own(e) && str_of(e, "startedAt").is_some_and(|t| t.as_str() > run.started_at.as_str())
        }),
    };
    Ok(later.map(|e| {
        (
            str_of(e, "runId").unwrap_or_else(|| "?".into()),
            str_of(e, "command").unwrap_or_else(|| "?".into()),
        )
    }))
}

/// The steps a history entry records for `target`, as (step id without the target prefix,
/// succeeded); `None` when the entry has no step list.
fn target_steps<'a>(entry: &'a Value, target: &str) -> Option<Vec<(&'a str, bool)>> {
    let prefix = format!("{target}/");
    let steps = entry.get("steps").and_then(Value::as_array)?;
    Some(
        steps
            .iter()
            .filter_map(|s| {
                let own = s.get("id").and_then(Value::as_str)?.strip_prefix(&prefix)?;
                let ok = s.get("status").and_then(Value::as_str) == Some("succeeded");
                Some((own, ok))
            })
            .collect(),
    )
}

/// Whether a history entry is a run that changed (or may have changed) `target`: a `destroy`
/// that covered it, or a `deploy`, `apply` or `provision` that covered it with any step other
/// than `verify` (a `deploy` of a fleet whose blueprint installs the application only verifies
/// it), or the start entry of a run that never recorded its end. An entry without a step list
/// counts as a change.
fn changed_target(entry: &Value, target: &str) -> bool {
    let covered = entry
        .get("targets")
        .and_then(Value::as_array)
        .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some(target)));
    if !covered {
        return false;
    }
    match entry.get("command").and_then(Value::as_str) {
        Some("destroy") => true,
        Some("deploy") | Some("apply") | Some("provision") => {
            is_start(entry)
                || target_steps(entry, target)
                    .is_none_or(|steps| steps.iter().any(|(id, _)| *id != "verify"))
        }
        _ => false,
    }
}

/// Whether a history entry records, for `target`, a succeeded deployment step, a succeeded
/// `<target>/verify` step, and no step of the target that did not succeed. The deployment step
/// is an application step (neither an `infra-*` step nor `verify`), or `infra-apply` for a
/// target whose blueprint installs the application.
fn deployed_and_verified(entry: &Value, target: &str, installed_by_infra: bool) -> bool {
    let Some(mine) = target_steps(entry, target) else {
        return false;
    };
    let deployment = |id: &str| {
        if installed_by_infra {
            id == "infra-apply"
        } else {
            id != "verify" && !id.starts_with("infra-")
        }
    };
    mine.iter().all(|(_, ok)| *ok)
        && mine.iter().any(|(id, _)| *id == "verify")
        && mine.iter().any(|(id, _)| deployment(id))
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

/// Whether a `destroy` run already applied the destroy plan (`<target>/infra-destroy-apply`
/// succeeded, bound to the same `infra_identity`) since the latest provision of `target`, even
/// though post-apply state verification (`tofu state list`, BST-6303) failed or the runner was
/// interrupted before finishing. A retry can then verify the empty state directly instead of
/// tripping BST-6302 on a zero-deletion plan.
pub fn infra_destroy_applied(
    state: &StateDir,
    stack: &str,
    env: &str,
    target: &str,
    infra_identity: Option<&Value>,
) -> Result<bool> {
    let applied = format!("{target}/infra-apply");
    let destroy_applied = format!("{target}/infra-destroy-apply");
    let destroyed = format!("{target}/infra-destroy");
    let step_ok = |e: &Value, id: &str, check_identity: bool| {
        e.get("steps")
            .and_then(Value::as_array)
            .is_some_and(|steps| {
                steps.iter().any(|s| {
                    s.get("id").and_then(Value::as_str) == Some(id)
                        && s.get("status").and_then(Value::as_str) == Some("succeeded")
                        && (!check_identity
                            || infra_identity.is_none()
                            || s.get("identity") == infra_identity)
                })
            })
    };
    for e in read_history(state, stack, env)?.iter().rev() {
        let str_of = |k: &str| e.get(k).and_then(Value::as_str);
        match str_of("command") {
            Some("destroy") if step_ok(e, &destroyed, false) => return Ok(false),
            Some("destroy") if step_ok(e, &destroy_applied, true) => return Ok(true),
            Some("provision") | Some("apply") if step_ok(e, &applied, false) => return Ok(false),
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
        "steps": run
            .steps
            .iter()
            .map(|s| {
                let mut o = json!({"id": s.id, "status": s.status.as_str()});
                if let (Some(map), Some(id)) = (o.as_object_mut(), &s.identity) {
                    map.insert("identity".into(), id.clone());
                }
                o
            })
            .collect::<Vec<_>>(),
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
        // Of another stack, environment or target, it is nobody's.
        let file = state.deployment_record_file("shop", "staging", "eu");
        for (stack, env, target) in [
            ("shop", "production", "eu"),
            ("shop", "staging", "us"),
            ("blog", "staging", "eu"),
        ] {
            let copy = state.deployment_record_file(stack, env, target);
            std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
            std::fs::copy(&file, copy).unwrap();
            let e = DeploymentRecord::load(&state, stack, env, target).unwrap_err();
            assert_eq!(e.code, "BST-5013");
            let why = format!("is of shop/staging/eu, not of {stack}/{env}/{target}");
            assert!(e.message.ends_with(&why), "{}", e.message);
        }
        std::fs::write(&file, "{").unwrap();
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
        // Dropping without consuming keeps the recovered holder on disk so retries still see it.
        drop(l);
        let mut l2 = DeployLock::acquire(&state, "s", "dev", &holder("r3", "deploy")).unwrap();
        assert_eq!(l2.recovered.as_ref().unwrap().run_id, "dead");
        // Once consumed, dropping clears the lock file normally.
        l2.consume_recovered();
        drop(l2);
        let l3 = DeployLock::acquire(&state, "s", "dev", &holder("r4", "deploy")).unwrap();
        assert!(l3.recovered.is_none());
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
        let both = sources(&["t", "u"], false);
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

    fn sources(names: &[&str], installed_by_infra: bool) -> Vec<PromotionSource> {
        names
            .iter()
            .map(|n| PromotionSource {
                name: n.to_string(),
                installed_by_infra,
            })
            .collect()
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
            identity: None,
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
            promotion_gaps(&state, "s", "staging", &sources(targets, false), "sha256:x").unwrap()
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
        // A run that only verified b did not change it: r2 is still the run that deployed it,
        // and evidence needs deployment and verification in the same run.
        record("r3", "deploy", &["a/deploy", "a/verify", "b/verify"]);
        assert_eq!(
            gaps(&["b"]),
            vec![PromotionGap::Unverified("b".into(), "r2".into())]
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

    #[test]
    fn a_later_change_takes_promotion_evidence_away() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let record = |id: &str, command: &str, status: &str, steps: &[(&str, StepStatus)]| {
            let mut run = RunRecord::new(id, command, "s", "staging", "sha256:x");
            for (st, ok) in steps {
                run.steps.push(step(st, *ok));
            }
            run.status = status.into();
            append_history(&state, "s", "staging", &history_entry(&run, &["a".into()])).unwrap();
        };
        let gaps = |infra: bool| {
            promotion_gaps(&state, "s", "staging", &sources(&["a"], infra), "sha256:x").unwrap()
        };
        let ok = StepStatus::Succeeded;
        let deployed = [("a/deploy", ok), ("a/verify", ok)];
        record("r1", "deploy", "succeeded", &deployed);
        assert!(gaps(false).is_empty());
        // A destroy, whatever its outcome, takes the evidence away until a new deployment.
        record("r2", "destroy", "failed", &[]);
        assert_eq!(
            gaps(false),
            vec![PromotionGap::Superseded(
                "a".into(),
                "r2".into(),
                "destroy".into()
            )]
        );
        record("r3", "deploy", "succeeded", &deployed);
        assert!(gaps(false).is_empty());
        // So does a provision, which changes the infrastructure the deployment runs on.
        record(
            "r4",
            "provision",
            "succeeded",
            &[("a/infra-plan", ok), ("a/infra-apply", ok)],
        );
        assert_eq!(
            gaps(false),
            vec![PromotionGap::Superseded(
                "a".into(),
                "r4".into(),
                "provision".into()
            )]
        );
        // And a later deployment that failed: the target no longer runs what r3 verified.
        record("r5", "deploy", "succeeded", &deployed);
        record(
            "r6",
            "deploy",
            "failed",
            &[
                ("a/deploy", StepStatus::Failed),
                ("a/verify", StepStatus::Pending),
            ],
        );
        assert_eq!(
            gaps(false),
            vec![PromotionGap::Unverified("a".into(), "r6".into())]
        );
    }

    #[test]
    fn a_fleet_installed_by_its_blueprint_is_deployed_by_its_infrastructure_apply() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let ok = StepStatus::Succeeded;
        let record = |id: &str, command: &str, steps: &[&str]| {
            let mut run = RunRecord::new(id, command, "s", "staging", "sha256:x");
            for st in steps {
                run.steps.push(step(st, ok));
            }
            run.status = "succeeded".into();
            append_history(&state, "s", "staging", &history_entry(&run, &["f".into()])).unwrap();
        };
        let gaps = |infra: bool| {
            promotion_gaps(&state, "s", "staging", &sources(&["f"], infra), "sha256:x").unwrap()
        };
        // provision never verifies: no evidence.
        record(
            "r1",
            "provision",
            &["f/infra-init", "f/infra-plan", "f/infra-apply"],
        );
        assert_eq!(
            gaps(true),
            vec![PromotionGap::Superseded(
                "f".into(),
                "r1".into(),
                "provision".into()
            )]
        );
        let apply = ["f/infra-init", "f/infra-plan", "f/infra-apply", "f/verify"];
        record("r2", "apply", &apply);
        assert!(gaps(true).is_empty());
        // A target with its own application step needs that step.
        assert_eq!(
            gaps(false),
            vec![PromotionGap::Unverified("f".into(), "r2".into())]
        );
        // A deploy only verifies such a fleet: it changes nothing, so r2 remains the evidence.
        record("r3", "deploy", &["f/verify"]);
        assert!(gaps(true).is_empty());
    }

    fn journal_run(steps: usize) -> RunRecord {
        let mut run = RunRecord::new("r1", "deploy", "s", "dev", "sha256:x");
        for i in 0..steps {
            run.steps.push(step(&format!("t/{i}"), StepStatus::Pending));
        }
        run
    }

    #[test]
    fn a_commit_covers_every_earlier_change_and_is_not_repeated() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let j = RunJournal::new(&state, journal_run(2));
        let set = |i: usize, s: StepStatus| j.update(|r| r.steps[i].status = s);
        let first = set(0, StepStatus::Succeeded);
        let second = set(1, StepStatus::Running);
        assert!(
            RunRecord::load(&state, "r1").is_err(),
            "nothing committed yet"
        );
        j.commit(second).unwrap();
        let disk = RunRecord::load(&state, "r1").unwrap();
        assert_eq!(disk.steps[0].status, StepStatus::Succeeded);
        assert_eq!(disk.steps[1].status, StepStatus::Running);
        // Both changes are durable: committing the first one writes nothing.
        std::fs::remove_file(state.run_file("r1")).unwrap();
        j.commit(first).unwrap();
        assert!(!state.run_file("r1").exists());
        let third = set(1, StepStatus::Failed);
        j.commit(third).unwrap();
        assert_eq!(RunRecord::load(&state, "r1").unwrap(), j.into_record());
    }

    /// A write that fails is reported to whoever needed it, never counted as durable, and the
    /// change is in the next one that succeeds.
    #[test]
    fn a_failed_commit_is_not_durable() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let j = RunJournal::new(&state, journal_run(2));
        // The record cannot replace a directory.
        let blocker = state.run_file("r1");
        std::fs::create_dir_all(blocker.join("x")).unwrap();
        let first = j.update(|r| r.steps[0].status = StepStatus::Succeeded);
        assert!(j.failure().is_none());
        assert!(j.commit(first).is_err());
        assert!(j.commit(first).is_err());
        assert!(j.failure().is_some());
        std::fs::remove_dir_all(&blocker).unwrap();
        let second = j.update(|r| r.steps[1].status = StepStatus::Running);
        j.commit(second).unwrap();
        let disk = RunRecord::load(&state, "r1").unwrap();
        assert_eq!(disk.steps[0].status, StepStatus::Succeeded);
        assert_eq!(disk.steps[1].status, StepStatus::Running);
        // The run must stop all the same: something was started or ended unrecorded.
        assert!(j.failure().is_some());
    }

    #[test]
    fn a_save_that_fails_for_a_moment_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let j = RunJournal::new(&state, journal_run(1));
        let blocker = state.run_file("r1");
        std::fs::create_dir_all(blocker.join("x")).unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                std::fs::remove_dir_all(&blocker).unwrap();
            });
            j.commit(1).unwrap();
        });
        assert!(j.failure().is_none());
        assert_eq!(RunRecord::load(&state, "r1").unwrap(), j.into_record());
    }

    /// Whatever the interleaving, a change is on disk when its commit returns and stays there:
    /// the file never goes back to an older record.
    #[test]
    fn concurrent_commits_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let (threads, each) = (6, 15);
        let j = RunJournal::new(&state, journal_run(threads * each));
        std::thread::scope(|s| {
            for t in 0..threads {
                let (j, state) = (&j, &state);
                s.spawn(move || {
                    for k in 0..each {
                        for status in [StepStatus::Running, StepStatus::Succeeded] {
                            let v = j.update(|r| r.steps[t * each + k].status = status);
                            j.commit(v).unwrap();
                            let disk = RunRecord::load(state, "r1").unwrap();
                            let own = &disk.steps[t * each..(t + 1) * each];
                            assert_eq!(own[k].status, status);
                            assert!(own[..k].iter().all(|s| s.status == StepStatus::Succeeded));
                            assert!(own[k + 1..].iter().all(|s| s.status == StepStatus::Pending));
                        }
                    }
                });
            }
        });
        assert_eq!(RunRecord::load(&state, "r1").unwrap(), j.into_record());
    }

    #[test]
    fn a_run_that_never_ended_stands_for_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let entry = |id: &str, command: &str, status: &str, steps: &[&str]| {
            let mut run = RunRecord::new(id, command, "s", "staging", "sha256:x");
            for st in steps {
                run.steps.push(step(st, StepStatus::Succeeded));
            }
            run.status = status.into();
            append_history(&state, "s", "staging", &history_entry(&run, &["a".into()])).unwrap();
        };
        let gaps =
            || promotion_gaps(&state, "s", "staging", &sources(&["a"], false), "sha256:x").unwrap();
        // A run's start entry is superseded by its final entry.
        entry("r1", "deploy", RUN_STARTED, &[]);
        entry("r1", "deploy", "succeeded", &["a/deploy", "a/verify"]);
        assert!(gaps().is_empty());
        let h = without_finished_starts(read_history(&state, "s", "staging").unwrap());
        assert_eq!(h.len(), 1);
        // A start without an end: the run may have changed the target.
        entry("r2", "provision", RUN_STARTED, &[]);
        assert_eq!(
            gaps(),
            vec![PromotionGap::Unfinished(
                "a".into(),
                "r2".into(),
                "provision".into()
            )]
        );
        // Even a verify-only deploy counts while it has not ended.
        entry("r3", "deploy", "succeeded", &["a/deploy", "a/verify"]);
        entry("r4", "deploy", RUN_STARTED, &["a/verify"]);
        assert_eq!(
            gaps(),
            vec![PromotionGap::Unfinished(
                "a".into(),
                "r4".into(),
                "deploy".into()
            )]
        );
        // A resumed run that ended keeps only its final entry; cut off again, its latest start.
        entry("r4", "deploy", "failed", &["a/verify"]);
        entry("r4", "deploy", RUN_STARTED, &["a/verify"]);
        let h = without_finished_starts(read_history(&state, "s", "staging").unwrap());
        let r4: Vec<&str> = h
            .iter()
            .filter(|e| e["runId"] == "r4")
            .map(|e| e["status"].as_str().unwrap())
            .collect();
        assert_eq!(r4, ["failed", RUN_STARTED]);
        // A later run that started but never ended is a later run for --resume too.
        let r3 = RunRecord::new("r3", "deploy", "s", "staging", "sha256:x");
        assert_eq!(
            later_run(&state, &r3).unwrap(),
            Some(("r4".into(), "deploy".into()))
        );
    }

    /// A run killed while it appended its entry leaves half a line. Only that entry is lost: the
    /// next run, which never recorded its end, still takes the promotion evidence away.
    #[test]
    fn an_entry_after_a_cut_off_line_is_kept_and_counts() {
        let entry = |id: &str, status: &str| {
            let mut run = RunRecord::new(id, "deploy", "s", "staging", "sha256:x");
            for st in ["a/deploy", "a/verify"] {
                run.steps.push(step(st, StepStatus::Succeeded));
            }
            run.status = status.into();
            history_entry(&run, &["a".into()])
        };
        let whole = crate::util::canonical_json(&entry("r2", "failed"));
        // Cut off in the middle, and just before its line break: then the entry is complete.
        for (tail, kept) in [
            (&whole[..whole.len() / 2], &["r1", "r3"][..]),
            (&whole, &["r1", "r2", "r3"]),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let state = StateDir::new(dir.path());
            let append = |e: Value| append_history(&state, "s", "staging", &e).unwrap();
            let p = state.history_file("s", "staging");
            // An empty file gets no empty line.
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "").unwrap();
            append(entry("r1", "succeeded"));
            let first = std::fs::read_to_string(&p).unwrap();
            assert!(first.starts_with('{') && first.ends_with("}\n"), "{first}");
            std::fs::write(&p, format!("{first}{tail}")).unwrap();
            append(entry("r3", RUN_STARTED));
            let history = read_history(&state, "s", "staging").unwrap();
            assert_eq!(history.iter().map(run_id_of).collect::<Vec<_>>(), kept);
            assert_eq!(
                promotion_gaps(&state, "s", "staging", &sources(&["a"], false), "sha256:x")
                    .unwrap(),
                [PromotionGap::Unfinished(
                    "a".into(),
                    "r3".into(),
                    "deploy".into()
                )]
            );
            // The line break was missing only once.
            append(entry("r3", "failed"));
            let text = std::fs::read_to_string(&p).unwrap();
            assert_eq!(text.lines().count(), 4, "{text}");
        }
        // Bastion 1.6.0 left no line break: what follows the cut is read all the same, and an
        // object that is whole inside the entry cut off is no entry.
        let started = crate::util::canonical_json(&entry("r3", RUN_STARTED));
        let in_steps = whole.find("},{").unwrap() + 1;
        for (cut, next, kept) in [
            (
                &whole[..whole.len() / 2],
                started.as_str(),
                &["r1", "r3"][..],
            ),
            (&whole[..in_steps], &started, &["r1", "r3"]),
            (&whole, &started, &["r1", "r2", "r3"]),
            (&whole[..in_steps], "", &["r1"]),
            // The next entry was cut off as well, once more followed by one or not.
            (&whole, &started[..9], &["r1", "r2"]),
            (
                &whole,
                &format!("{}{started}", &whole[..in_steps]),
                &["r1", "r2", "r3"],
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let state = StateDir::new(dir.path());
            append_history(&state, "s", "staging", &entry("r1", "succeeded")).unwrap();
            let p = state.history_file("s", "staging");
            let first = std::fs::read_to_string(&p).unwrap();
            std::fs::write(&p, format!("{first}{cut}{next}\n")).unwrap();
            let history = read_history(&state, "s", "staging").unwrap();
            assert_eq!(history.iter().map(run_id_of).collect::<Vec<_>>(), kept);
            let gaps = promotion_gaps(&state, "s", "staging", &sources(&["a"], false), "sha256:x");
            assert_eq!(gaps.unwrap().is_empty(), !kept.contains(&"r3"));
        }
    }

    /// The bounded readers give what the whole history gives: finished, interrupted, resumed and
    /// interleaved runs, equal, missing and out-of-order start times, damaged lines.
    #[test]
    fn bounded_history_equals_the_whole_history() {
        let mut seed = 7u64;
        let mut rand = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        for round in 0..40 {
            let dir = tempfile::tempdir().unwrap();
            let state = StateDir::new(dir.path());
            // "none" has no history file.
            let envs = ["dev", "none", "prod"];
            for env in ["dev", "prod"] {
                let p = state.history_file("s", env);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                let mut text = String::new();
                for line in 0..rand(30) {
                    let status = [RUN_STARTED, "failed", "succeeded"][rand(3) as usize];
                    let mut e = json!({"environment": env, "line": line, "status": status});
                    if rand(8) > 0 {
                        e["runId"] = json!(format!("r{}", rand(6)));
                    }
                    if rand(8) > 0 {
                        e["startedAt"] = json!(format!("2026-12-07T0{}:00:00Z", rand(5)));
                    }
                    text.push_str(&match rand(10) {
                        0 => "  \n".to_string(),
                        1 => format!("{}\n", &e.to_string()[..10]),
                        2 => format!("{e}\r\n"),
                        _ => format!("{e}\n"),
                    });
                }
                // Cut off while the last line was appended.
                if rand(2) == 0 {
                    text.push_str("{\"runId\": \"r1\", \"status\": \"succ");
                }
                std::fs::write(p, text).unwrap();
            }
            let mut all = Vec::new();
            for env in envs {
                let h = read_history(&state, "s", env).unwrap();
                assert_eq!(
                    last_history_entry(&state, "s", env).unwrap().as_ref(),
                    h.last()
                );
                all.extend(without_finished_starts(h));
            }
            let started = |e: &Value| {
                e.get("startedAt")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            };
            all.sort_by_key(started);
            for limit in [0, 1, 5, 20, 1000] {
                let mut recent = RecentRuns::new(limit);
                for env in envs {
                    recent.add_environment(&state, "s", env).unwrap();
                    assert!(recent.kept.len() <= limit);
                }
                assert_eq!(
                    recent.into_entries(),
                    all[all.len().saturating_sub(limit)..],
                    "round {round}, limit {limit}"
                );
            }
        }
    }

    #[test]
    fn history_that_is_not_utf8_is_an_error_wherever_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let p = state.history_file("s", "dev");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        for text in [
            &b"\xff\n{\"runId\": \"r1\"}\n"[..],
            b"{\"runId\": \"r1\"}\n\xff",
        ] {
            std::fs::write(&p, text).unwrap();
            let whole = std::fs::read_to_string(&p).unwrap_err();
            let expected = BastionError::io(p.display(), whole).to_string();
            for e in [
                read_history(&state, "s", "dev").unwrap_err(),
                last_history_entry(&state, "s", "dev").unwrap_err(),
                RecentRuns::new(1)
                    .add_environment(&state, "s", "dev")
                    .unwrap_err(),
            ] {
                assert_eq!(e.to_string(), expected);
            }
        }
    }

    #[test]
    fn later_runs_are_found_after_the_runs_last_entry_or_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path());
        let entry = |id: &str, command: &str, started: &str| {
            let mut run = RunRecord::new(id, command, "s", "dev", "sha256:x");
            run.started_at = started.into();
            run.status = "failed".into();
            append_history(&state, "s", "dev", &history_entry(&run, &["t".into()])).unwrap();
            run
        };
        let first = entry("r1", "deploy", "2026-12-07T01:00:00Z");
        assert_eq!(later_run(&state, &first).unwrap(), None);
        let mut cut = RunRecord::new("r0", "deploy", "s", "dev", "sha256:x");
        cut.started_at = "2026-12-07T00:30:00Z".into();
        assert_eq!(
            later_run(&state, &cut).unwrap(),
            Some(("r1".into(), "deploy".into()))
        );
        entry("r1", "deploy", "2026-12-07T01:00:00Z");
        assert_eq!(later_run(&state, &first).unwrap(), None);
        entry("r2", "destroy", "2026-12-07T02:00:00Z");
        assert_eq!(
            later_run(&state, &first).unwrap(),
            Some(("r2".into(), "destroy".into()))
        );
    }

    #[test]
    fn a_legacy_eso_reference_matches_only_when_its_fields_are_certain() {
        let eso = |store: &str, key: &str, property: Option<&str>| EsoKeyRef {
            store_kind: "ClusterSecretStore".into(),
            store_name: store.into(),
            remote_key: key.into(),
            property: property.map(str::to_string),
        };
        let legacy = |s: &str| {
            let stored: StoredEsoKeyRef = serde_json::from_value(json!(s)).unwrap();
            assert_eq!(stored, StoredEsoKeyRef::Legacy(s.to_string()));
            stored
        };
        let plain = eso("vault", "nexus", Some("key"));
        assert!(legacy("ClusterSecretStore/vault/nexus/key").matches(&plain));
        assert!(!legacy("ClusterSecretStore/vault/nexus/other").matches(&plain));
        assert!(legacy("ClusterSecretStore/vault/nexus/").matches(&eso("vault", "nexus", None)));
        // `prod/nexus` + no property and `prod` + `nexus/` are joined to the same string: which
        // key it was is not known, so the mapping counts as changed.
        let slashed = eso("vault", "prod/nexus", None);
        let ambiguous = legacy("ClusterSecretStore/vault/prod/nexus/");
        assert!(!ambiguous.matches(&slashed));
        assert!(!ambiguous.matches(&eso("vault", "prod", Some("nexus/"))));
        // The cluster's own structured record settles it, unless that names another key.
        assert!(ambiguous.consistent_with_cluster_ref(&slashed));
        assert!(!ambiguous.consistent_with_cluster_ref(&eso("vault", "prod/other", None)));
        // A structured record is compared field by field, with slashes too.
        let stored: StoredEsoKeyRef =
            serde_json::from_value(serde_json::to_value(&slashed).unwrap()).unwrap();
        assert!(stored.matches(&slashed) && stored.consistent_with_cluster_ref(&slashed));
        assert!(!stored.matches(&eso("vault", "prod", Some("nexus/"))));
    }

    #[test]
    fn a_later_deployment_forgets_nothing_that_an_earlier_one_installed() {
        let release = |name: &str| RecordedRelease {
            name: name.into(),
            product: name.trim_start_matches("ferrum-").into(),
        };
        let earlier = KubernetesRecord {
            helm_releases: vec![release("ferrum-edge"), release("ferrum-nexus")],
            secrets: vec!["ferrum-nexus-credentials".into()],
            secret_keys: BTreeMap::from([(
                "ferrum-nexus-credentials".into(),
                vec!["secret-key".into()],
            )]),
            secret_fingerprints: BTreeMap::from([
                ("nexusSecretKey".into(), "sha256:old".into()),
                ("postgresPassword".into(), "sha256:pg".into()),
            ]),
            namespace_created: true,
            postgres_pvc_uid: Some("pvc-1".into()),
            nexus_storages: BTreeSet::from(["managed-postgres".to_string()]),
            ..Default::default()
        };
        let mut now = KubernetesRecord {
            helm_releases: vec![release("ferrum-edge")],
            secret_keys: BTreeMap::from([(
                "ferrum-nexus-credentials".into(),
                vec!["admin-jwt".into()],
            )]),
            secret_fingerprints: BTreeMap::from([("nexusSecretKey".into(), "sha256:new".into())]),
            nexus_storage: Some("sqlite".into()),
            ..Default::default()
        };
        now.keep(&earlier);
        assert_eq!(
            now.helm_releases,
            [release("ferrum-edge"), release("ferrum-nexus")]
        );
        assert_eq!(now.secrets, ["ferrum-nexus-credentials"]);
        assert_eq!(
            now.secret_keys["ferrum-nexus-credentials"],
            ["admin-jwt", "secret-key"]
        );
        // What this deployment recorded itself wins over the earlier value.
        assert_eq!(now.secret_fingerprints["nexusSecretKey"], "sha256:new");
        assert_eq!(now.secret_fingerprints["postgresPassword"], "sha256:pg");
        assert!(now.namespace_created);
        assert_eq!(now.postgres_pvc_uid.as_deref(), Some("pvc-1"));
        // Both databases may hold data; the scalar names the one that is protected most.
        assert_eq!(
            now.all_nexus_storages(),
            BTreeSet::from(["managed-postgres".to_string(), "sqlite".to_string()])
        );
        assert_eq!(now.nexus_storage.as_deref(), Some("managed-postgres"));
        let once = now.clone();
        now.keep(&earlier);
        assert_eq!(now, once, "keeping it twice changes nothing");
    }

    #[test]
    fn unknown_nexus_storage_of_an_earlier_build_stays_unknown() {
        let earlier = |pending: bool| KubernetesRecord {
            secrets: vec!["ferrum-nexus-credentials".into()],
            nexus_storage_pending: pending,
            ..Default::default()
        };
        let kept = |pending: bool, storage: Option<&str>| {
            let mut now = KubernetesRecord {
                nexus_storage: storage.map(str::to_string),
                ..Default::default()
            };
            now.keep(&earlier(pending));
            now
        };
        // A record from before the storage was tracked: SQLite now says nothing about then.
        let now = kept(false, Some("sqlite"));
        assert_eq!(now.nexus_storage.as_deref(), Some("unknown-legacy"));
        assert!(now.nexus_storages.contains("sqlite"));
        // An attempt that never reached Nexus: there was no storage.
        let now = kept(true, Some("sqlite"));
        assert_eq!(now.nexus_storage.as_deref(), Some("sqlite"));
        assert!(!now.nexus_storage_pending);
        let now = kept(true, None);
        assert_eq!(now.nexus_storage, None);
        assert!(now.nexus_storage_pending, "still nothing is known");
    }

    #[test]
    fn a_legacy_vm_record_verifies_hosts_only_when_its_deployment_was_completed() {
        let run = RunRecord::new("r1", "deploy", "shop", "staging", "sha256:x");
        let mut done = DeploymentRecord::new(&run, "eu", json!({}));
        done.vm_hosts = vec!["gw-1".into(), "gw-2".into()];
        // gw-2 did not report an identity, gw-9 is no host of the target any more.
        done.vm_host_ids = [("gw-1", "id-1"), ("gw-2", ""), ("gw-9", "id-9")]
            .map(|(h, id)| (h.to_string(), id.to_string()))
            .into();
        let verified = BTreeMap::from([("gw-1".to_string(), "id-1".to_string())]);
        assert_eq!(done.resolved_vm_verified_host_ids(), verified);
        for unfinished in [
            |r: &mut DeploymentRecord| r.pending_run = Some("r2".into()),
            |r: &mut DeploymentRecord| r.infra_only = true,
            |r: &mut DeploymentRecord| r.app_never_deployed = true,
            // Tracked, and nothing was verified: never filled from the identities.
            |r: &mut DeploymentRecord| r.vm_verified_host_ids = Some(BTreeMap::new()),
        ] {
            let mut rec = done.clone();
            unfinished(&mut rec);
            assert!(rec.resolved_vm_verified_host_ids().is_empty(), "{rec:?}");
        }
    }
}
