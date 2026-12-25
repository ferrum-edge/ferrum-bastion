//! Ordered deployment plans (render contract section 6): secrets -> database -> Edge (control
//! plane before data plane) -> Foundry -> Nexus -> verify, preceded by infrastructure steps
//! for targets with managed infrastructure.

use crate::error::{BastionError, Diagnostic, Result};
use crate::lock::BASTION_VERSION;
use crate::model::{API_VERSION, Effective, Target, TargetType};
use crate::render::infra::{run_plan_file, workdir};
use crate::render::kubernetes::{self, Layout};
use crate::render::{self, Context};
use crate::runner::CommandSpec;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepKind {
    InfraInit,
    InfraPlan,
    InfraApply,
    ComposeSecrets,
    ComposeUp,
    K8sPreflight,
    K8sNamespace,
    K8sLease,
    K8sSecrets,
    K8sManifests,
    K8sConfig,
    K8sRelease(String),
    VmSecrets,
    VmPlaybook,
    Verify,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub id: String,
    pub target: String,
    pub action: String,
    pub tool: String,
    pub command: String,
    pub depends_on: Vec<String>,
    pub ownership: String,
    pub destructive: bool,
    pub wave: usize,
    #[serde(skip)]
    pub kind: StepKind,
}

impl Step {
    pub fn is_infra(&self) -> bool {
        matches!(
            self.kind,
            StepKind::InfraInit | StepKind::InfraPlan | StepKind::InfraApply
        )
    }
}

/// Everything needed to build or run the commands of one target.
#[derive(Debug, Clone)]
pub struct TargetCtx {
    pub target: Target,
    /// Render directory of the target (`<state>/deployed/<stack>/<env>/<target>`).
    pub dir: PathBuf,
    /// Compose invocation prefix (`docker compose` or `docker-compose`).
    pub compose: Vec<String>,
    pub layout: Option<Layout>,
    pub timeout: Duration,
    /// Timeout of this target's OpenTofu/Terraform commands ([`infra_timeout`]).
    pub infra_timeout: Duration,
    /// Compose project name (`<stack>_<env>` unless `compose.projectName`), passed explicitly.
    pub project: Option<String>,
    /// Ownership labels as a selector (`bastion.ferrumedge.com/stack=...,...`): Helm release
    /// labels and the selector that proves a release was installed by Bastion.
    pub owner_selector: String,
    /// Extra environment of this target's OpenTofu commands only (see
    /// [`azure_oidc_request_env`]). Never shown: command displays carry argv only.
    pub provisioner_env: BTreeMap<String, String>,
    /// True when this state directory held prior deployment evidence for this target before the
    /// current run started (used to gate legacy untargeted Compose ownership checks).
    pub had_prior_state: bool,
}

/// GitHub Actions' OIDC request variables, which the azurerm provider and backend read to
/// fetch the ID token when OIDC authentication is on (`ARM_USE_OIDC`, or the backend's
/// `use_oidc`). The runner does not pass them to children in general (the request token can
/// mint ID tokens for the workflow): only the OpenTofu commands of a target whose managed
/// infrastructure is Azure and uses OIDC receive them.
pub fn azure_oidc_request_env(
    t: &Target,
    get: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let Some(infra) = t.managed_infra() else {
        return env;
    };
    let truthy = |v: &str| matches!(v, "1" | "t" | "T" | "true" | "True" | "TRUE");
    let backend_oidc = infra.backend.as_ref().is_some_and(|b| {
        b.kind == "azurerm"
            && b.config
                .get("use_oidc")
                .is_some_and(|v| v.as_bool() == Some(true) || v.as_str().is_some_and(truthy))
    });
    let env_oidc = get("ARM_USE_OIDC").is_some_and(|v| truthy(v.trim()));
    if infra.provider != "azure" || !(env_oidc || backend_oidc) {
        return env;
    }
    for k in OIDC_REQUEST_VARS {
        if let Some(v) = get(k).filter(|v| !v.is_empty()) {
            env.insert((*k).to_string(), v);
        }
    }
    env
}

/// The GitHub Actions OIDC request variables (URL and bearer token).
pub const OIDC_REQUEST_VARS: &[&str] = &[
    "ACTIONS_ID_TOKEN_REQUEST_URL",
    "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
];

impl TargetCtx {
    pub fn kubectl(&self, args: &[&str]) -> CommandSpec {
        let lay = self.layout.as_ref();
        let mut argv: Vec<String> = Vec::new();
        if let Some(l) = lay {
            argv.push("--context".into());
            argv.push(l.context.clone());
            if let Some(k) = &l.kubeconfig {
                argv.push("--kubeconfig".into());
                argv.push(k.clone());
            }
            argv.push("--namespace".into());
            argv.push(l.namespace.clone());
        }
        argv.extend(args.iter().map(|s| s.to_string()));
        CommandSpec::new("kubectl", argv).timeout(self.timeout)
    }

    /// `kubectl apply --server-side` for `files` (`-` = stdin). Never client-side apply: it
    /// copies the whole object, Secret data included, into the last-applied-configuration
    /// annotation.
    pub fn kubectl_apply(&self, files: &[&str]) -> CommandSpec {
        let mut args: Vec<&str> = vec![
            "apply",
            "--server-side",
            "--field-manager=ferrum-bastion",
            "--force-conflicts",
        ];
        for f in files {
            args.push("-f");
            args.push(f);
        }
        self.kubectl(&args)
    }

    pub fn helm_upgrade(&self, rel: &kubernetes::Release) -> CommandSpec {
        self.helm_upgrade_with_sets(rel, &[], false)
    }

    /// `helm upgrade --install` of `rel`. `force_conflicts` adds `--force-conflicts`: pass it
    /// only for a release Helm last applied server-side (Helm 4 `applyMethod: ssa`, see
    /// [`helm_metadata_server_side`]); Helm 3 has no such flag and Helm 4 rejects it for a
    /// client-side release.
    pub fn helm_upgrade_with_sets(
        &self,
        rel: &kubernetes::Release,
        sets: &[String],
        force_conflicts: bool,
    ) -> CommandSpec {
        let l = self.layout.as_ref();
        let mut argv = vec![
            "upgrade".to_string(),
            "--install".into(),
            rel.name.clone(),
            self.dir.join(&rel.chart).display().to_string(),
        ];
        if let Some(l) = l {
            argv.extend(["--kube-context".to_string(), l.context.clone()]);
            if let Some(k) = &l.kubeconfig {
                argv.extend(["--kubeconfig".to_string(), k.clone()]);
            }
            argv.extend(["--namespace".to_string(), l.namespace.clone()]);
        }
        argv.extend([
            "--values".to_string(),
            self.dir.join(&rel.values).display().to_string(),
        ]);
        for s in sets {
            argv.push("--set".into());
            argv.push(s.clone());
        }
        if force_conflicts {
            argv.push("--force-conflicts".into());
        }
        argv.extend([
            "--labels".into(),
            self.owner_selector.clone(),
            "--wait".into(),
            "--timeout".into(),
            format!("{}s", self.timeout.as_secs()),
        ]);
        CommandSpec::new("helm", argv).timeout(self.timeout + Duration::from_secs(30))
    }

    pub fn helm_upgrade_reuse_values_with_sets(
        &self,
        rel: &kubernetes::Release,
        sets: &[String],
        force_conflicts: bool,
    ) -> CommandSpec {
        let l = self.layout.as_ref();
        let mut argv = vec![
            "upgrade".to_string(),
            rel.name.clone(),
            self.dir.join(&rel.chart).display().to_string(),
        ];
        if let Some(l) = l {
            argv.extend(["--kube-context".to_string(), l.context.clone()]);
            if let Some(k) = &l.kubeconfig {
                argv.extend(["--kubeconfig".to_string(), k.clone()]);
            }
            argv.extend(["--namespace".to_string(), l.namespace.clone()]);
        }
        argv.push("--reuse-values".into());
        for s in sets {
            argv.push("--set".into());
            argv.push(s.clone());
        }
        if force_conflicts {
            argv.push("--force-conflicts".into());
        }
        argv.extend([
            "--labels".into(),
            self.owner_selector.clone(),
            "--wait".into(),
            "--timeout".into(),
            format!("{}s", self.timeout.as_secs()),
        ]);
        CommandSpec::new("helm", argv).timeout(self.timeout + Duration::from_secs(30))
    }

    pub fn helm(&self, args: &[&str]) -> CommandSpec {
        let mut argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        if let Some(l) = &self.layout {
            argv.extend(["--kube-context".to_string(), l.context.clone()]);
            if let Some(k) = &l.kubeconfig {
                argv.extend(["--kubeconfig".to_string(), k.clone()]);
            }
            argv.extend(["--namespace".to_string(), l.namespace.clone()]);
        }
        CommandSpec::new("helm", argv).timeout(self.timeout)
    }

    pub fn compose_cmd(&self, args: &[&str]) -> CommandSpec {
        let (prog, pre) = match self.compose.split_first() {
            Some((p, rest)) => (p.clone(), rest.to_vec()),
            None => ("docker".to_string(), vec!["compose".to_string()]),
        };
        let mut argv = pre;
        if let Some(p) = &self.project {
            argv.extend(["--project-name".to_string(), p.clone()]);
        }
        argv.extend([
            "--project-directory".to_string(),
            self.dir.display().to_string(),
            "--env-file".into(),
            self.dir
                .join(render::compose::ENV_FILE)
                .display()
                .to_string(),
        ]);
        argv.extend(args.iter().map(|s| s.to_string()));
        CommandSpec::new(&prog, argv)
            .cwd(&self.dir)
            .timeout(self.timeout)
    }

    pub fn compose_up(&self) -> CommandSpec {
        let wait = self.timeout.as_secs().to_string();
        self.compose_cmd(&[
            "up",
            "-d",
            "--wait",
            "--wait-timeout",
            &wait,
            "--remove-orphans",
        ])
        .timeout(self.timeout + Duration::from_secs(60))
    }

    pub fn inventory(&self, ctx: &Context) -> String {
        match self
            .target
            .vm
            .as_ref()
            .and_then(|v| v.inventory_file.as_deref())
        {
            Some(p) if ctx.portable_state_display => p.to_string(),
            Some(p) => ctx.loaded.resolve(p).display().to_string(),
            None => self.dir.join("inventory.yml").display().to_string(),
        }
    }

    pub fn ansible(&self, ctx: &Context, playbook: &str) -> CommandSpec {
        self.ansible_with(ctx, playbook, &[])
    }

    /// `ansible-playbook` with explicit `-e key=value` extra variables (never secrets).
    ///
    /// Tools run in their own process group, without a terminal: an ssh prompt (an unknown host
    /// key, a key passphrase) would stop ssh (SIGTTIN) until the timeout. `BatchMode=yes` makes
    /// ssh fail at once instead (host keys are still checked). It goes in `--ssh-extra-args`,
    /// not `--ssh-common-args`: command-line options rank below inventory variables in Ansible,
    /// so an inventory `ansible_ssh_common_args` (a ProxyJump, for example) would replace
    /// `--ssh-common-args` entirely and drop BatchMode; extra args are a separate option and
    /// apply together with it. `ANSIBLE_SSH_EXTRA_ARGS` from the environment, which the
    /// command-line option replaces, is kept in front.
    pub fn ansible_with(
        &self,
        ctx: &Context,
        playbook: &str,
        extra_vars: &[(&str, &str)],
    ) -> CommandSpec {
        self.ansible_with_opts(ctx, playbook, extra_vars, None, None)
    }

    pub fn ansible_with_opts(
        &self,
        ctx: &Context,
        playbook: &str,
        extra_vars: &[(&str, &str)],
        extra_json: Option<&Value>,
        limit: Option<&str>,
    ) -> CommandSpec {
        let user_extra = std::env::var("ANSIBLE_SSH_EXTRA_ARGS").unwrap_or_default();
        let mut argv = vec![
            "-i".to_string(),
            self.inventory(ctx),
            format!("--ssh-extra-args={}", ssh_batch_args(&user_extra)),
        ];
        if let Some(lim) = limit {
            argv.push("--limit".to_string());
            argv.push(lim.to_string());
        }
        argv.push(playbook.to_string());
        for (k, v) in extra_vars {
            argv.push("-e".into());
            argv.push(format!("{k}={v}"));
        }
        if let Some(obj) = extra_json.filter(|v| v.as_object().is_some_and(|m| !m.is_empty())) {
            argv.push("-e".into());
            argv.push(obj.to_string());
        }
        CommandSpec::new("ansible-playbook", argv)
            .cwd(&self.dir)
            .env(
                "ANSIBLE_CONFIG",
                self.dir.join("ansible.cfg").display().to_string(),
            )
            .env("ANSIBLE_NOCOLOR", "1")
            .env("ANSIBLE_FORCE_COLOR", "0")
            .env("ANSIBLE_STDOUT_CALLBACK", "default")
            .timeout(self.timeout)
    }

    /// `ansible-inventory -i <inv> --list`: resolves eligible Ferrum hosts before mutating them.
    pub fn ansible_inventory(&self, ctx: &Context) -> CommandSpec {
        self.ansible_inventory_in(ctx, &self.dir)
    }

    /// `ansible-inventory -i <inv> --list` executed inside `workdir` with `workdir/ansible.cfg`
    /// (used for pre-render preflight probes so `.bastion/deployed` is never modified on failure).
    pub fn ansible_inventory_in(&self, ctx: &Context, workdir: &std::path::Path) -> CommandSpec {
        CommandSpec::new(
            "ansible-inventory",
            vec!["-i".to_string(), self.inventory(ctx), "--list".to_string()],
        )
        .cwd(workdir)
        .env(
            "ANSIBLE_CONFIG",
            workdir.join("ansible.cfg").display().to_string(),
        )
        .env("ANSIBLE_NOCOLOR", "1")
        .env("ANSIBLE_FORCE_COLOR", "0")
        .timeout(Duration::from_secs(60))
    }

    pub fn infra_dir(&self) -> Option<PathBuf> {
        self.target
            .managed_infra()
            .and_then(workdir)
            .map(|w| self.dir.join(w))
    }

    pub fn tofu(&self, args: &[&str]) -> Option<CommandSpec> {
        let infra = self.target.managed_infra()?;
        let wd = self.infra_dir()?;
        let mut argv = vec![format!("-chdir={}", wd.display())];
        argv.extend(args.iter().map(|s| s.to_string()));
        let mut spec = CommandSpec::new(infra.tool(), argv)
            .env("TF_IN_AUTOMATION", "1")
            .env("TF_INPUT", "0")
            .env("TF_WORKSPACE", "default")
            .timeout(self.infra_timeout);
        for (k, v) in &self.provisioner_env {
            spec = spec.env(k, v.clone());
        }
        Some(spec)
    }
}

/// Whether `helm get metadata --output json` reports a release Helm last applied server-side.
/// Helm 4 records `applyMethod: ssa` for releases it installs (its default) and keeps that
/// method on upgrade; such an upgrade fails on any field another manager took over (for example
/// `.spec.replicas` after `kubectl scale`) unless it passes `--force-conflicts`. Helm 3, and
/// releases Helm 3 installed, report no `applyMethod` and restore those fields with a three-way
/// merge instead, so a redeploy repairs the drift on both.
pub fn helm_metadata_server_side(stdout: &str) -> bool {
    serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .and_then(|v| {
            v.get("applyMethod")
                .and_then(Value::as_str)
                .map(|m| m == "ssa")
        })
        .unwrap_or(false)
}

/// ssh options for Ansible: `extra` (the operator's `ANSIBLE_SSH_EXTRA_ARGS`), then
/// `-o BatchMode=yes` (ssh uses the first value of an option, so an explicit choice there wins).
pub fn ssh_batch_args(extra: &str) -> String {
    let extra = extra.trim();
    if extra.is_empty() {
        "-o BatchMode=yes".to_string()
    } else {
        format!("{extra} -o BatchMode=yes")
    }
}

fn step(t: &Target, id: &str, action: &str, tool: &str, command: String, kind: StepKind) -> Step {
    Step {
        id: format!("{}/{id}", t.name),
        target: t.name.clone(),
        action: action.into(),
        tool: tool.into(),
        command,
        depends_on: Vec::new(),
        ownership: "managed".into(),
        destructive: false,
        wave: 0,
        kind,
    }
}

/// Steps of one target in execution order (each depends on the previous one).
pub fn target_steps(ctx: &Context, tc: &TargetCtx, include_infra: bool) -> Vec<Step> {
    let t = &tc.target;
    let mut v = Vec::new();
    if include_infra && let (Some(infra), Some(_)) = (t.managed_infra(), tc.infra_dir()) {
        let tool = infra.tool();
        if let Some(c) = tc.tofu(&["init", "-input=false"]) {
            v.push(step(
                t,
                "infra-init",
                "init",
                tool,
                c.display(),
                StepKind::InfraInit,
            ));
        }
        // Each run saves its own plan; the run id is known only when the run starts.
        let plan_file = run_plan_file("<run-id>");
        if let Some(c) = tc.tofu(&["plan", "-input=false", &format!("-out={plan_file}")]) {
            v.push(step(
                t,
                "infra-plan",
                "plan",
                tool,
                c.display(),
                StepKind::InfraPlan,
            ));
        }
        if let Some(c) = tc.tofu(&["apply", "-input=false", &plan_file]) {
            v.push(step(
                t,
                "infra-apply",
                "apply",
                tool,
                c.display(),
                StepKind::InfraApply,
            ));
        }
    }
    let eff = ctx.eff;
    match t.kind {
        TargetType::Compose => {
            let sd = render::compose::secrets_dir(ctx);
            v.push(step(
                t,
                "secrets",
                "write-secrets",
                "bastion",
                format!(
                    "write {} (0600) in {}",
                    render::compose::env_file_keys(eff)
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", "),
                    sd.display()
                ),
                StepKind::ComposeSecrets,
            ));
            v.push(step(
                t,
                "deploy",
                "deploy",
                "docker",
                format!(
                    "{} once `docker ps --all`, `docker network ls` and `docker volume ls` show that every container, network and volume of project {} carries this stack environment's ownership labels (otherwise refused, BST-5307)",
                    tc.compose_up().display(),
                    render::compose::project_name(eff, t)
                ),
                StepKind::ComposeUp,
            ));
        }
        TargetType::Kubernetes => {
            if let Some(l) = &tc.layout {
                let extra: Vec<&str> = l
                    .manifests
                    .iter()
                    .filter(|m| !m.ends_with("namespace.yaml"))
                    .map(String::as_str)
                    .collect();
                v.push(step(
                    t,
                    "preflight",
                    "check-ownership",
                    "kubectl",
                    format!(
                        "read-only, before any change: the ownership labels of {}the Helm releases ({}), every Secret Bastion manages{}; one that exists without this stack environment's ownership labels refuses the deployment (BST-5301/5302/5303/5304){}",
                        if l.create_namespace {
                            format!("namespace {}, ", l.namespace)
                        } else {
                            String::new()
                        },
                        tc.helm(&["list", "--output", "json"]).display(),
                        if l.config_file.is_some() {
                            format!(" and ConfigMap {}", kubernetes::CONFIG_MAP)
                        } else {
                            String::new()
                        },
                        if extra.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "; so does an ExternalSecret or Certificate of {} without them (BST-5305), or a Secret one of them writes that exists and that neither Bastion created nor its controller wrote for that object (BST-5306)",
                                extra.join(", ")
                            )
                        },
                    ),
                    StepKind::K8sPreflight,
                ));
                if l.create_namespace {
                    v.push(step(
                        t,
                        "namespace",
                        "apply",
                        "kubectl",
                        format!(
                            "{} when absent, {} only when it carries this stack environment's ownership labels (never another namespace)",
                            tc.kubectl(&["create", "-f", "manifests/namespace.yaml"])
                                .display(),
                            tc.kubectl_apply(&["manifests/namespace.yaml"]).display()
                        ),
                        StepKind::K8sNamespace,
                    ));
                }
                v.push(step(
                    t,
                    "lease",
                    "lock",
                    "kubectl",
                    format!(
                        "{} or, for an expired Lease, {} with its resourceVersion (Lease {})",
                        tc.kubectl(&["create", "-f", "-"]).display(),
                        tc.kubectl(&["replace", "-f", "-"]).display(),
                        crate::exec::lease_name(eff.stack(), &eff.env.name)
                    ),
                    StepKind::K8sLease,
                ));
                let names: Vec<String> = l
                    .secrets
                    .iter()
                    .filter(|s| s.mode == crate::secretplan::K8sSecretMode::Managed)
                    .map(|s| s.name.to_string())
                    .chain(l.generated_tls.iter().map(|g| g.name.clone()))
                    .collect();
                let verify_only: Vec<String> = l
                    .secrets
                    .iter()
                    .filter(|s| {
                        matches!(s.mode, crate::secretplan::K8sSecretMode::Adopted(_))
                            || (s.name == "ferrum-nexus-credentials"
                                && s.mode == crate::secretplan::K8sSecretMode::External)
                    })
                    .map(|s| s.effective_name())
                    .collect();
                if !names.is_empty() || !verify_only.is_empty() {
                    let (action, desc) = if !names.is_empty() {
                        (
                            "create-secrets",
                            format!(
                                "{} (absent Secrets) or {} (Secrets Bastion owns, fed from references); Secrets {}; values via stdin; a same-named Secret without the ownership labels is refused",
                                tc.kubectl(&["create", "-f", "-"]).display(),
                                tc.kubectl_apply(&["-"]).display(),
                                names.join(", ")
                            ),
                        )
                    } else {
                        (
                            "verify-secrets",
                            format!(
                                "read-only verification of referenced/external Secrets {} under the Lease before applying manifests or upgrading releases",
                                verify_only.join(", ")
                            ),
                        )
                    };
                    v.push(step(
                        t,
                        "secrets",
                        action,
                        "kubectl",
                        desc,
                        StepKind::K8sSecrets,
                    ));
                }
                if !extra.is_empty() {
                    v.push(step(
                        t,
                        "manifests",
                        "apply",
                        "kubectl",
                        format!(
                            "each object of {}: {} when absent, {} only when it carries this stack environment's ownership labels; checked again as in the preflight (BST-5305/5306)",
                            extra.join(", "),
                            tc.kubectl(&["create", "-f", "-"]).display(),
                            tc.kubectl_apply(&["-"]).display()
                        ),
                        StepKind::K8sManifests,
                    ));
                }
                if l.config_file.is_some() {
                    v.push(step(
                        t,
                        "config",
                        "apply",
                        "kubectl",
                        format!(
                            "{} (ConfigMap {})",
                            tc.kubectl_apply(&["-"]).display(),
                            kubernetes::CONFIG_MAP
                        ),
                        StepKind::K8sConfig,
                    ));
                }
                for r in &l.releases {
                    let id = match (r.product, r.edge_mode) {
                        ("postgres", _) => "database".to_string(),
                        ("edge", Some("cp")) => "edge-cp".into(),
                        ("edge", Some("dp")) => "edge-dp".into(),
                        ("edge", _) => "edge".into(),
                        (p, _) => p.to_string(),
                    };
                    v.push(step(
                        t,
                        &id,
                        "deploy",
                        "helm",
                        tc.helm_upgrade(r).display(),
                        StepKind::K8sRelease(r.name.clone()),
                    ));
                }
            }
        }
        TargetType::Vm if render::vm::blueprint_installed(t) => {}
        TargetType::Vm => {
            let names = render::vm::secret_env_names(eff, t);
            v.push(step(
                t,
                "secrets",
                "resolve-secrets",
                "bastion",
                format!(
                    "resolve {} into the ansible-playbook environment",
                    if names.is_empty() {
                        "no secrets".to_string()
                    } else {
                        names.join(", ")
                    }
                ),
                StepKind::VmSecrets,
            ));
            v.push(step(
                t,
                "deploy",
                "deploy",
                "ansible-playbook",
                tc.ansible(ctx, render::vm::PLAYBOOK).display(),
                StepKind::VmPlaybook,
            ));
        }
    }
    let verify_cmd = match t.kind {
        TargetType::Compose => format!(
            "{}; {}",
            tc.compose_cmd(&["ps", "--format", "json"]).display(),
            tc.compose_cmd(&["exec", "-T", "edge", "/app/ferrum-edge", "health"])
                .display()
        ),
        TargetType::Kubernetes => format!(
            "{} ... (health of every release)",
            tc.kubectl(&["exec", "deploy/<edge>", "--", "/app/ferrum-edge", "health"])
                .display()
        ),
        TargetType::Vm if render::vm::blueprint_installed(t) => {
            "check the blueprint outputs (gateway_endpoints)".to_string()
        }
        TargetType::Vm => tc.ansible(ctx, render::vm::VERIFY_PLAYBOOK).display(),
    };
    v.push(step(
        t,
        "verify",
        "verify",
        "bastion",
        verify_cmd,
        StepKind::Verify,
    ));
    for i in 1..v.len() {
        let prev = v[i - 1].id.clone();
        v[i].depends_on.push(prev);
    }
    v
}

/// Target scheduling: waves (from `rollout.waves`, unlisted targets in a final wave), and
/// within a wave control-plane-capable targets before data-plane-only targets.
pub fn schedule(eff: &Effective, only: &[String]) -> Vec<Vec<String>> {
    let selected: Vec<&Target> = eff
        .env
        .targets
        .iter()
        .filter(|t| only.is_empty() || only.contains(&t.name))
        .collect();
    let mut waves: Vec<Vec<String>> = Vec::new();
    let declared = eff
        .env
        .rollout
        .as_ref()
        .map(|r| r.waves.clone())
        .unwrap_or_default();
    let mut placed: Vec<String> = Vec::new();
    for w in &declared {
        let names: Vec<String> = w
            .iter()
            .filter(|n| selected.iter().any(|t| &t.name == *n))
            .cloned()
            .collect();
        placed.extend(names.iter().cloned());
        if !names.is_empty() {
            waves.push(names);
        }
    }
    let rest: Vec<String> = selected
        .iter()
        .filter(|t| !placed.contains(&t.name))
        .map(|t| t.name.clone())
        .collect();
    if !rest.is_empty() {
        waves.push(rest);
    }
    // split each wave: CP-capable first, DP-only after
    let mut out = Vec::new();
    for w in waves {
        let (cp, dp): (Vec<String>, Vec<String>) = w.into_iter().partition(|n| {
            eff.env
                .targets
                .iter()
                .find(|t| &t.name == n)
                .is_none_or(|t| crate::render::vm::edge_roles(eff, t).0)
        });
        if !cp.is_empty() {
            out.push(cp);
        }
        if !dp.is_empty() {
            out.push(dp);
        }
    }
    out
}

/// Full plan: per-target chains plus cross-target dependencies (each wave's first steps
/// depend on the previous wave's last steps).
pub fn build(ctx: &Context, tcs: &[TargetCtx], only: &[String], include_infra: bool) -> Vec<Step> {
    let waves = schedule(ctx.eff, only);
    let mut steps = Vec::new();
    let mut prev_last: Vec<String> = Vec::new();
    for (wi, wave) in waves.iter().enumerate() {
        let mut last = Vec::new();
        for name in wave {
            let Some(tc) = tcs.iter().find(|tc| &tc.target.name == name) else {
                continue;
            };
            let mut chain = target_steps(ctx, tc, include_infra);
            // Infrastructure of every wave may be provisioned up front; application steps wait
            // for the previous wave.
            if let Some(first_app) = chain.iter_mut().find(|s| !s.is_infra()) {
                first_app.depends_on.extend(prev_last.iter().cloned());
            }
            for s in &mut chain {
                s.wave = wi;
            }
            if let Some(l) = chain.last() {
                last.push(l.id.clone());
            }
            steps.extend(chain);
        }
        prev_last = last;
    }
    steps
}

pub fn plan_document(ctx: &Context, steps: &[Step], waves: &[Vec<String>]) -> Value {
    json!({
        "apiVersion": API_VERSION,
        "kind": "Plan",
        "stack": ctx.stack(),
        "environment": ctx.env(),
        "lockDigest": ctx.lock.digest(),
        "protected": ctx.eff.protected(),
        "waves": waves,
        "steps": steps,
    })
}

/// Digest of everything a deploy of `targets` would apply: the generator version, the lock digest,
/// every rendered file (paths and contents) and the Edge file-mode resources document Bastion
/// mounts. Secret values are never rendered, so
/// they are not part of it. An approved plan pins this value: a different stack, catalog,
/// resources document or CLI version gives a different digest. `base` (the stack directory with a
/// trailing slash) is replaced by `./` in text files first, so the digest does not depend on
/// where the deployment repository is checked out. Also returns the diagnostics of that render.
pub fn render_digest(
    ctx: &Context,
    targets: &[&Target],
    base: &str,
) -> Result<(String, Vec<Diagnostic>)> {
    render_digest_for_scope(ctx, targets, base, render::RenderScope::Full)
}

/// Replace an absolute stack-directory prefix (`base`, with trailing slash) by `./` in rendered
/// text or plan commands, removing shell/dotenv single quotes that were only needed because `base`
/// itself contained spaces or characters requiring quoting.
pub fn normalize_portable_base(text: &str, base: &str) -> String {
    if base.is_empty() {
        return text.to_string();
    }
    let replaced = text.replace(base, "./");
    if !base.contains('\'')
        && base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,+%^".contains(c))
    {
        return replaced;
    }
    // Strip single quotes around `'./<safe>'` tokens that only needed quoting before `base` was
    // normalized to `./`.
    let mut out = String::with_capacity(replaced.len());
    let mut rest = replaced.as_str();
    while let Some(idx) = rest.find("'./") {
        out.push_str(&rest[..idx]);
        let after_open = &rest[idx + 1..];
        if let Some(close) = after_open.find('\'') {
            let token = &after_open[..close];
            let safe = !token.is_empty()
                && token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,+%^".contains(c));
            if safe {
                out.push_str(token);
            } else {
                out.push('\'');
                out.push_str(token);
                out.push('\'');
            }
            rest = &after_open[close + 1..];
        } else {
            out.push_str(&rest[idx..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

/// [`render_digest`] limited to `scope`: `provision` hashes only managed-infrastructure renders
/// (so it does not depend on unbuilt application images), `deploy` hashes application renders
/// and the Edge file-mode resources document, and `apply`/`plan` hash both.
pub fn render_digest_for_scope(
    ctx: &Context,
    targets: &[&Target],
    base: &str,
    scope: render::RenderScope,
) -> Result<(String, Vec<Diagnostic>)> {
    let mut diagnostics = Vec::new();
    let mut h = Sha256::new();
    for part in [BASTION_VERSION, &ctx.lock.digest()] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    // Use the REAL `ctx.state` for artifact lookups (such as `<state>/builds/nexus-<v>.json`)
    // while displaying state-derived paths with a portable `./.bastion/...` prefix BEFORE
    // serialization so external `--state-dir` paths containing spaces never introduce spurious
    // dotenv/shell quotes into Compose `BASTION_SECRETS_DIR` or `README.md`.
    let portable_ctx = Context {
        portable_state_display: true,
        ..*ctx
    };
    for t in targets {
        let (files, diags) = render::render_target_scoped_files(&portable_ctx, t, scope)?;
        diagnostics.extend(diags);
        // The render manifest only repeats per-file hashes of un-normalized contents.
        for f in files.iter().filter(|f| f.path != render::MANIFEST_FILE) {
            let contents = match std::str::from_utf8(&f.contents) {
                Ok(text) => normalize_portable_base(text, base).into_bytes(),
                _ => f.contents.clone(),
            };
            for part in [t.name.as_bytes(), f.path.as_bytes(), &contents] {
                h.update((part.len() as u64).to_be_bytes());
                h.update(part);
            }
        }
    }
    if scope != render::RenderScope::Infra
        && let Some(path) = ctx.edge_config_path()
    {
        let bytes = std::fs::read(&path).map_err(|e| BastionError::io(path.display(), e))?;
        h.update(b"edge-config");
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(&bytes);
    }
    Ok((format!("sha256:{}", hex::encode(h.finalize())), diagnostics))
}

/// Default of `--timeout`, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;
/// Smallest per-command timeout: `--timeout` refuses less, and `rollout.healthTimeoutSeconds` has
/// the same schema minimum.
pub const MIN_TIMEOUT_SECS: u64 = 10;
/// OpenTofu/Terraform commands get at least this long unless `--timeout` is given: provider
/// operations (a database instance, a load balancer) routinely outlast the 600 s default.
pub const INFRA_DEFAULT_TIMEOUT_SECS: u64 = 1800;

/// Per-command timeout of a target: an explicit `--timeout` (`flag`) wins over the environment's
/// `rollout.healthTimeoutSeconds` (`rollout`), then [`DEFAULT_TIMEOUT_SECS`]; never below
/// [`MIN_TIMEOUT_SECS`].
pub fn command_timeout(flag: Option<u64>, rollout: Option<u64>) -> Duration {
    Duration::from_secs(
        flag.or(rollout)
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .max(MIN_TIMEOUT_SECS),
    )
}

/// Timeout of OpenTofu/Terraform commands: exactly the per-command timeout when `--timeout` was
/// given, otherwise at least [`INFRA_DEFAULT_TIMEOUT_SECS`].
pub fn infra_timeout(flag: Option<u64>, command: Duration) -> Duration {
    if flag.is_some() {
        command
    } else {
        command.max(Duration::from_secs(INFRA_DEFAULT_TIMEOUT_SECS))
    }
}

/// Build a target context (Kubernetes layout computed when applicable).
pub fn target_ctx(
    ctx: &Context,
    t: &Target,
    root: &Path,
    compose: &[String],
    timeout: Duration,
    infra_timeout: Duration,
) -> Result<TargetCtx> {
    let layout = if t.kind == TargetType::Kubernetes {
        Some(kubernetes::layout(ctx, t)?.0)
    } else {
        None
    };
    let project =
        (t.kind == TargetType::Compose).then(|| render::compose::project_name(ctx.eff, t));
    Ok(TargetCtx {
        target: t.clone(),
        dir: root.join(&t.name),
        compose: compose.to_vec(),
        layout,
        timeout,
        infra_timeout,
        project,
        owner_selector: render::owner_selector(ctx.eff),
        provisioner_env: azure_oidc_request_env(t, |k| std::env::var(k).ok()),
        had_prior_state: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(provider: &str, backend: Value) -> Target {
        let mut t = json!({
            "name": "fleet",
            "type": "vm",
            "infrastructure": {"provider": provider, "ownership": "managed", "blueprint": "x"}
        });
        if !backend.is_null() {
            t["infrastructure"]["backend"] = backend;
        }
        match serde_json::from_value(t) {
            Ok(t) => t,
            Err(e) => panic!("{e}"),
        }
    }

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    const REQUEST: &[(&str, &str)] = &[
        (
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            "https://token.example/request",
        ),
        ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "request-token-value"),
    ];

    fn with(extra: (&'static str, &'static str)) -> Vec<(&'static str, &'static str)> {
        REQUEST.iter().copied().chain([extra]).collect()
    }

    #[test]
    fn oidc_request_variables_reach_only_azure_oidc_provisioning() {
        let on = with(("ARM_USE_OIDC", "true"));
        let got = azure_oidc_request_env(&target("azure", Value::Null), env(&on));
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(
            got.get("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
                .map(String::as_str),
            Some("request-token-value")
        );
        // OIDC through the backend's own setting.
        let backend = json!({"type": "azurerm", "config": {"use_oidc": true}});
        assert_eq!(
            azure_oidc_request_env(&target("azure", backend), env(REQUEST)).len(),
            2
        );
        // No OIDC, another provider, or no managed infrastructure: nothing is forwarded.
        assert!(azure_oidc_request_env(&target("azure", Value::Null), env(REQUEST)).is_empty());
        let off = with(("ARM_USE_OIDC", "false"));
        assert!(azure_oidc_request_env(&target("azure", Value::Null), env(&off)).is_empty());
        assert!(azure_oidc_request_env(&target("aws", Value::Null), env(&on)).is_empty());
        let mut existing = target("azure", Value::Null);
        if let Some(i) = existing.infrastructure.as_mut() {
            i.ownership = crate::model::InfraOwnership::Existing;
        }
        assert!(azure_oidc_request_env(&existing, env(&on)).is_empty());
    }

    #[test]
    fn provisioner_env_is_on_tofu_commands_only_and_never_displayed() {
        let tc = TargetCtx {
            target: target("azure", Value::Null),
            dir: PathBuf::from("/state/deployed/s/e/fleet"),
            compose: Vec::new(),
            layout: None,
            timeout: Duration::from_secs(60),
            infra_timeout: Duration::from_secs(60),
            project: None,
            owner_selector: String::new(),
            provisioner_env: BTreeMap::from([(
                "ACTIONS_ID_TOKEN_REQUEST_TOKEN".to_string(),
                "request-token-value".to_string(),
            )]),
            had_prior_state: false,
        };
        let Some(spec) = tc.tofu(&["plan"]) else {
            panic!("no tofu command for a managed target");
        };
        assert_eq!(
            spec.env
                .get("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
                .map(String::as_str),
            Some("request-token-value")
        );
        assert!(!spec.display().contains("request-token-value"));
        assert!(!format!("{spec:?}").contains("request-token-value"));
        assert!(
            !tc.kubectl(&["get", "pods"])
                .env
                .contains_key("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
        );
    }

    /// Issue #30: an explicit `--timeout` is the timeout, also for OpenTofu/Terraform and also
    /// when the environment sets `rollout.healthTimeoutSeconds`; only an omitted flag gets the
    /// defaults and the infrastructure minimum.
    #[test]
    fn explicit_timeouts_are_honoured_and_only_defaults_are_extended() {
        let secs = |d: Duration| d.as_secs();
        assert_eq!(secs(command_timeout(None, None)), DEFAULT_TIMEOUT_SECS);
        assert_eq!(secs(command_timeout(None, Some(120))), 120);
        assert_eq!(secs(command_timeout(Some(45), None)), 45);
        assert_eq!(secs(command_timeout(Some(25), Some(10))), 25);
        assert_eq!(secs(command_timeout(Some(900), Some(120))), 900);
        // The floor only matters for callers that bypass the CLI's own range check.
        assert_eq!(secs(command_timeout(Some(2), None)), MIN_TIMEOUT_SECS);

        assert_eq!(
            secs(infra_timeout(Some(45), command_timeout(Some(45), None))),
            45
        );
        assert_eq!(
            secs(infra_timeout(
                Some(45),
                command_timeout(Some(45), Some(3000))
            )),
            45
        );
        assert_eq!(
            secs(infra_timeout(Some(3600), Duration::from_secs(3600))),
            3600
        );
        assert_eq!(
            secs(infra_timeout(None, command_timeout(None, None))),
            INFRA_DEFAULT_TIMEOUT_SECS
        );
        assert_eq!(
            secs(infra_timeout(None, command_timeout(None, Some(3000)))),
            3000
        );

        let mut tc = TargetCtx {
            target: target("aws", Value::Null),
            dir: PathBuf::from("/state/deployed/s/e/fleet"),
            compose: Vec::new(),
            layout: None,
            timeout: Duration::from_secs(45),
            infra_timeout: Duration::from_secs(45),
            project: None,
            owner_selector: String::new(),
            provisioner_env: BTreeMap::new(),
            had_prior_state: false,
        };
        for tool in ["tofu", "terraform"] {
            if let Some(i) = tc.target.infrastructure.as_mut() {
                i.tool = Some(tool.to_string());
            }
            let Some(spec) = tc.tofu(&["init"]) else {
                panic!("no {tool} command for a managed target");
            };
            assert_eq!(spec.program, tool);
            assert_eq!(spec.timeout, Duration::from_secs(45), "{tool}");
        }
        tc.infra_timeout = Duration::from_secs(INFRA_DEFAULT_TIMEOUT_SECS);
        let Some(spec) = tc.tofu(&["apply"]) else {
            panic!("no tofu command for a managed target");
        };
        assert_eq!(spec.timeout.as_secs(), INFRA_DEFAULT_TIMEOUT_SECS);
    }

    /// Issue #33: `--force-conflicts` only for a release Helm 4 reports as server-side applied.
    #[test]
    fn helm_force_conflicts_follows_the_release_apply_method() {
        assert!(helm_metadata_server_side(
            r#"{"name":"ferrum-edge","revision":3,"status":"deployed","applyMethod":"ssa"}"#
        ));
        assert!(helm_metadata_server_side(
            "{\n  \"name\": \"ferrum-edge\",\n  \"applyMethod\": \"ssa\"\n}\n"
        ));
        // Helm 4 client-side release, Helm 3 (no applyMethod), and anything unparseable.
        assert!(!helm_metadata_server_side(r#"{"applyMethod":"csa"}"#));
        // Only the top-level key counts, not a release label or chart annotation of that name.
        assert!(!helm_metadata_server_side(
            r#"{"labels":{"applyMethod":"ssa"},"annotations":{"applyMethod":"ssa"},"applyMethod":"csa"}"#
        ));
        assert!(!helm_metadata_server_side(
            r#"{"name":"ferrum-edge","revision":3,"status":"deployed"}"#
        ));
        assert!(!helm_metadata_server_side(""));
        assert!(!helm_metadata_server_side("Error: release: not found"));

        let tc = TargetCtx {
            target: target("aws", Value::Null),
            dir: PathBuf::from("/state/deployed/s/e/fleet"),
            compose: Vec::new(),
            layout: None,
            timeout: Duration::from_secs(45),
            infra_timeout: Duration::from_secs(45),
            project: None,
            owner_selector: "o=1".into(),
            provisioner_env: BTreeMap::new(),
            had_prior_state: false,
        };
        let rel = kubernetes::Release {
            name: "ferrum-edge".into(),
            chart: "helm/ferrum-gateway".into(),
            values: "values/ferrum-edge.yaml".into(),
            product: "edge",
            edge_mode: None,
        };
        let has = |spec: CommandSpec| spec.argv().iter().any(|a| a == "--force-conflicts");
        assert!(!has(tc.helm_upgrade(&rel)));
        assert!(!has(tc.helm_upgrade_with_sets(&rel, &[], false)));
        assert!(has(tc.helm_upgrade_with_sets(&rel, &[], true)));
        assert!(!has(tc.helm_upgrade_reuse_values_with_sets(
            &rel,
            &[],
            false
        )));
        assert!(has(tc.helm_upgrade_reuse_values_with_sets(&rel, &[], true)));
    }
}
