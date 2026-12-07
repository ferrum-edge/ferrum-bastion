//! Step execution against the native tools (docker compose, kubectl/helm, ansible-playbook,
//! tofu/terraform). Every command is an argv vector with an explicit timeout; secret values
//! travel only through stdin (Kubernetes Secret manifests), 0600 env files or the child
//! environment, and all captured output is redacted.

use crate::error::{BastionError, Result};
use crate::model::{SecretRef, TargetType, TlsMode, TlsSource};
use crate::plan::{Step, StepKind, TargetCtx};
use crate::redact::{Redactor, SecretValue};
use crate::render::{self, Context, compose, kubernetes};
use crate::runner::{CommandOutput, CommandSpec, RunError, Runner};
use crate::secretplan::{self, K8sSecretMode, KeySource};
use crate::secrets::{self, Resolver};
use crate::util::{Utc, create_dir_mode, parse_rfc3339, write_atomic};
use base64::Engine as _;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// One verification result.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub target: String,
    pub name: String,
    pub ok: bool,
    /// The check could not run from this machine; reported, but neither passed nor failed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    pub detail: String,
}

impl Check {
    /// Neither passed nor explicitly skipped.
    pub fn failed(&self) -> bool {
        !self.ok && !self.skipped
    }

    pub fn label(&self) -> &'static str {
        if self.ok {
            "ok"
        } else if self.skipped {
            "SKIP"
        } else {
            "FAIL"
        }
    }
}

pub struct Executor<'a> {
    pub ctx: &'a Context<'a>,
    pub runner: &'a dyn Runner,
    pub resolver: &'a Resolver<'a>,
    pub redactor: Redactor,
    pub run_id: String,
    pub force_unlock: bool,
    pub allow_load_test: bool,
    pub log: &'a (dyn Fn(&str) + Sync),
}

/// Last `n` lines of tool output, redacted.
fn tail(redactor: &Redactor, text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    redactor.redact(&lines[start..].join("\n"))
}

/// Detect the compose CLI: `docker compose` (plugin) or the standalone `docker-compose`.
pub fn detect_compose(runner: &dyn Runner) -> Result<Vec<String>> {
    let probe = CommandSpec::new("docker", ["compose", "version"]).timeout(Duration::from_secs(20));
    if let Ok(o) = runner.run(&probe)
        && o.success()
    {
        return Ok(vec!["docker".into(), "compose".into()]);
    }
    let probe = CommandSpec::new("docker-compose", ["version"]).timeout(Duration::from_secs(20));
    match runner.run(&probe) {
        Ok(o) if o.success() => Ok(vec!["docker-compose".into()]),
        _ => Err(BastionError::missing(
            "BST-6001",
            "Docker Compose v2 is required (`docker compose` plugin or `docker-compose`) but was not found",
        )),
    }
}

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
}

impl<'a> Executor<'a> {
    /// Run a command; a missing program is exit 6, a failure exit 1 with redacted output.
    pub fn run(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        let out = self.runner.run(spec).map_err(|e| match e {
            RunError::NotFound(p) => BastionError::missing(
                "BST-6000",
                format!(
                    "{p} is required but not installed (needed for: {})",
                    spec.display()
                ),
            ),
            RunError::Io(m) => BastionError::failure("BST-6002", format!("{}: {m}", spec.program)),
        })?;
        if out.timed_out {
            return Err(BastionError::failure(
                "BST-6003",
                format!(
                    "timed out after {}s: {}",
                    spec.timeout.as_secs(),
                    spec.display()
                ),
            ));
        }
        if !out.success() {
            let detail = tail(
                &self.redactor,
                &format!(
                    "{}\n{}",
                    if spec.sensitive_stdout {
                        ""
                    } else {
                        &out.stdout
                    },
                    out.stderr
                ),
                15,
            );
            return Err(BastionError::failure(
                "BST-6004",
                format!(
                    "{} failed (exit {}){}",
                    spec.display(),
                    out.status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "signal".into()),
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(":\n{detail}")
                    }
                ),
            ));
        }
        Ok(out)
    }

    /// Idempotent read: retried up to twice on failure (never for mutations).
    pub fn run_read(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        let mut last = None;
        for attempt in 0..3 {
            match self.run(spec) {
                Ok(o) => return Ok(o),
                Err(e) if e.exit == crate::error::Exit::MissingDependency => return Err(e),
                Err(e) => {
                    last = Some(e);
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(500 * (attempt + 1)));
                    }
                }
            }
        }
        Err(last.unwrap_or_else(|| BastionError::failure("BST-6004", "command failed")))
    }

    /// Like `run` but returns the output of a failed command instead of an error.
    pub fn probe_pub(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        self.probe(spec)
    }

    fn probe(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        self.runner.run(spec).map_err(|e| match e {
            RunError::NotFound(p) => {
                BastionError::missing("BST-6000", format!("{p} is required but not installed"))
            }
            RunError::Io(m) => BastionError::failure("BST-6002", m),
        })
    }

    pub fn run_step(&self, tc: &TargetCtx, s: &Step) -> Result<String> {
        match &s.kind {
            StepKind::InfraInit | StepKind::InfraPlan | StepKind::InfraApply => {
                self.infra_step(tc, &s.kind)
            }
            StepKind::ComposeSecrets => self.compose_secrets(),
            StepKind::ComposeUp => {
                self.run(&tc.compose_up())?;
                Ok(format!(
                    "compose project {} is up",
                    compose::project_name(self.ctx.eff, &tc.target)
                ))
            }
            StepKind::K8sNamespace => {
                self.run(
                    &tc.kubectl_apply(&[&tc
                        .dir
                        .join("manifests/namespace.yaml")
                        .display()
                        .to_string()]),
                )?;
                Ok("namespace applied".into())
            }
            StepKind::K8sLease => self.k8s_lease(tc),
            StepKind::K8sSecrets => self.k8s_secrets(tc),
            StepKind::K8sManifests => {
                let l = tc
                    .layout
                    .as_ref()
                    .ok_or_else(|| BastionError::failure("BST-6010", "no layout"))?;
                let files: Vec<String> = l
                    .manifests
                    .iter()
                    .filter(|m| !m.ends_with("namespace.yaml"))
                    .map(|m| tc.dir.join(m).display().to_string())
                    .collect();
                let refs: Vec<&str> = files.iter().map(String::as_str).collect();
                self.run(&tc.kubectl_apply(&refs))?;
                Ok("manifests applied".into())
            }
            StepKind::K8sConfig => self.k8s_config(tc),
            StepKind::K8sRelease(name) => {
                let l = tc
                    .layout
                    .as_ref()
                    .ok_or_else(|| BastionError::failure("BST-6010", "no layout"))?;
                let rel = l.releases.iter().find(|r| &r.name == name).ok_or_else(|| {
                    BastionError::failure("BST-6010", format!("unknown release {name}"))
                })?;
                self.run(&tc.helm_upgrade(rel))?;
                Ok(format!("release {name} deployed"))
            }
            StepKind::VmSecrets => {
                let env = self.vm_env()?;
                Ok(format!("{} secret variables resolved", env.len()))
            }
            StepKind::VmPlaybook => {
                if !tc.dir.join(render::vm::PLAYBOOK).is_file() {
                    return Err(BastionError::missing(
                        "BST-6120",
                        "the Ansible bundle (ansible/playbooks/site.yml) is not part of this ferrum-bastion build; VM targets cannot be deployed",
                    ));
                }
                let mut spec = tc.ansible(self.ctx, render::vm::PLAYBOOK);
                for (k, v) in self.vm_env()? {
                    spec = spec.env(&k, v.expose());
                }
                self.run(&spec)?;
                Ok("playbook site.yml completed".into())
            }
            StepKind::Verify => {
                let checks = self.verify_target(tc)?;
                let failed: Vec<&Check> = checks.iter().filter(|c| c.failed()).collect();
                let skipped: Vec<&Check> = checks.iter().filter(|c| c.skipped).collect();
                if failed.is_empty() {
                    let passed = checks.iter().filter(|c| c.ok).count();
                    if skipped.is_empty() {
                        Ok(format!("{passed} checks passed"))
                    } else {
                        Ok(format!(
                            "{passed} checks passed; skipped: {}",
                            skipped
                                .iter()
                                .map(|c| format!("{} ({})", c.name, c.detail))
                                .collect::<Vec<_>>()
                                .join("; ")
                        ))
                    }
                } else {
                    Err(BastionError::failure(
                        "BST-7001",
                        format!(
                            "verification failed: {}",
                            failed
                                .iter()
                                .map(|c| format!("{} ({})", c.name, c.detail))
                                .collect::<Vec<_>>()
                                .join("; ")
                        ),
                    ))
                }
            }
        }
    }

    // --- compose ---------------------------------------------------------------------------

    /// Frontend certificate chain and key for compose: generated once into the state secret
    /// store (SANs: localhost, 127.0.0.1 and each compose bind address), or read from
    /// `certFile` / `keyFile`.
    fn compose_frontend_tls(&self, f: &TlsSource) -> Result<(String, SecretValue)> {
        let eff = self.ctx.eff;
        let pem = |s: &str| s.replace("\r\n", "\n");
        match f.mode {
            TlsMode::Existing => {
                let (Some(cert), Some(key)) = (&f.cert_file, &f.key_file) else {
                    return Err(BastionError::usage(
                        "BST-3016",
                        "frontendTls mode existing needs certFile and keyFile on compose targets",
                    ));
                };
                let p = crate::util::normalize_path(&self.resolver.base_dir.join(cert));
                let chain =
                    std::fs::read_to_string(&p).map_err(|e| BastionError::io(p.display(), e))?;
                let key = self
                    .resolver
                    .resolve("products.edge.frontendTls.keyFile", key)?;
                Ok((pem(&chain), SecretValue::new(pem(key.expose()))))
            }
            _ => {
                let mut sans = vec!["localhost".to_string(), "127.0.0.1".to_string()];
                for t in eff
                    .env
                    .targets
                    .iter()
                    .filter(|t| t.kind == TargetType::Compose)
                {
                    if let Some(b) = t.compose.as_ref().and_then(|c| c.bind_address.clone())
                        && b != "0.0.0.0"
                        && !sans.contains(&b)
                    {
                        sans.push(b);
                    }
                }
                let (chain, key) = self.resolver.store.get_or_create_tls(
                    "edge-frontend-tls",
                    "ferrum-edge",
                    &sans,
                )?;
                self.redactor.add_secret(&key);
                Ok((chain, key))
            }
        }
    }

    /// Database URL for a compose service: the managed `postgres` service (contract section 2)
    /// or a referenced database's `url`.
    fn compose_db_url(&self, product: &str, db_key: &str) -> Result<SecretValue> {
        let eff = self.ctx.eff;
        if compose::is_managed_postgres(eff, db_key) {
            let pw = if product == "nexus" {
                self.resolver.internal(secrets::NEXUS_DB_PASSWORD)?
            } else {
                self.resolver.secret(eff, secretplan::POSTGRES_PASSWORD)?
            };
            let url = SecretValue::new(compose::managed_db_url(product, pw.expose()));
            self.redactor.add_secret(&url);
            return Ok(url);
        }
        self.resolver.database_url(eff, db_key)
    }

    /// Write the compose secret env files (contract section 2) with mode 0600.
    pub fn compose_secrets(&self) -> Result<String> {
        let ctx = self.ctx;
        let eff = ctx.eff;
        let dir = compose::secrets_dir(ctx);
        create_dir_mode(&dir, 0o700)?;
        let keys = compose::env_file_keys(eff);
        let r = self.resolver;
        let frontend = match compose::frontend_tls(eff) {
            Some(f) => Some(self.compose_frontend_tls(f)?),
            None => None,
        };
        let mut written = Vec::new();
        for (file, names) in &keys {
            let mut entries: Vec<(&str, SecretValue)> = Vec::new();
            for k in names {
                let v = match (*file, *k) {
                    ("edge.env", "FERRUM_ADMIN_JWT_SECRET")
                    | ("foundry.env", "FERRUM_JWT_SECRET")
                    | ("nexus.env", "FERRUM_ADMIN_JWT_SECRET") => {
                        r.secret(eff, secretplan::EDGE_ADMIN_JWT)?
                    }
                    ("edge.env", "FERRUM_BASIC_AUTH_HMAC_SECRET") => {
                        r.secret(eff, secretplan::EDGE_BASIC_AUTH_HMAC)?
                    }
                    ("edge.env", "FERRUM_METRICS_BEARER_TOKEN") => {
                        r.secret(eff, secretplan::EDGE_METRICS_BEARER)?
                    }
                    ("edge.env", "FERRUM_ADMIN_JWT_VIEWER_SECRET") => {
                        r.secret(eff, secretplan::EDGE_ADMIN_JWT_VIEWER)?
                    }
                    ("foundry.env", "FERRUM_TRUSTED_PROXY_SECRET") => {
                        r.secret(eff, secretplan::FOUNDRY_TRUSTED_PROXY)?
                    }
                    ("edge.env", "FERRUM_DB_URL") => {
                        let key = eff.products.edge.database.clone().unwrap_or_default();
                        self.compose_db_url("edge", &key)?
                    }
                    ("edge.env", "FERRUM_FRONTEND_TLS_CERT_SOURCE") => match &frontend {
                        Some((cert, _)) => SecretValue::new(cert.clone()),
                        None => continue,
                    },
                    ("edge.env", "FERRUM_FRONTEND_TLS_KEY_SOURCE") => match &frontend {
                        Some((_, key)) => key.clone(),
                        None => continue,
                    },
                    ("postgres.env", "POSTGRES_PASSWORD") => {
                        r.secret(eff, secretplan::POSTGRES_PASSWORD)?
                    }
                    ("postgres.env", "POSTGRES_USER") | ("postgres.env", "POSTGRES_DB") => {
                        SecretValue::new("ferrum")
                    }
                    ("postgres.env", "NEXUS_DB_NAME") => SecretValue::new(compose::NEXUS_DB_NAME),
                    ("postgres.env", "NEXUS_DB_PASSWORD") => {
                        r.internal(secrets::NEXUS_DB_PASSWORD)?
                    }
                    ("foundry.env", "FERRUM_BFF_AUTH_TOKEN") => {
                        r.secret(eff, secretplan::FOUNDRY_BFF_TOKEN)?
                    }
                    ("nexus.env", "NEXUS_SECRET_KEY") => {
                        r.secret(eff, secretplan::NEXUS_SECRET_KEY)?
                    }
                    ("nexus.env", "NEXUS_BOOTSTRAP_TOKEN") => {
                        r.secret(eff, secretplan::NEXUS_BOOTSTRAP_TOKEN)?
                    }
                    ("nexus.env", "NEXUS_DB_URL") => {
                        let key = eff.products.nexus.database.clone().unwrap_or_default();
                        self.compose_db_url("nexus", &key)?
                    }
                    _ => continue,
                };
                entries.push((k, v));
            }
            secrets::write_env_file(&dir, file, &entries)?;
            written.push(*file);
        }
        Ok(format!(
            "wrote {} in {} (0600)",
            written.join(", "),
            dir.display()
        ))
    }

    // --- kubernetes --------------------------------------------------------------------------

    fn layout<'t>(&self, tc: &'t TargetCtx) -> Result<&'t kubernetes::Layout> {
        tc.layout.as_ref().ok_or_else(|| {
            BastionError::failure(
                "BST-6010",
                format!("target {} has no Kubernetes layout", tc.target.name),
            )
        })
    }

    pub fn lease_name(&self) -> String {
        format!("bastion-{}-{}", self.ctx.stack(), self.ctx.env())
    }

    /// Acquire the coordination Lease (cluster-side deployment lock).
    pub fn k8s_lease(&self, tc: &TargetCtx) -> Result<String> {
        let lay = self.layout(tc)?;
        let name = self.lease_name();
        let get = tc.kubectl(&["get", "lease", &name, "--ignore-not-found", "-o", "json"]);
        let out = self.run_read(&get)?;
        if !out.stdout.trim().is_empty() {
            let v: Value = serde_json::from_str(&out.stdout).unwrap_or(Value::Null);
            let holder = v
                .pointer("/spec/holderIdentity")
                .and_then(Value::as_str)
                .unwrap_or("");
            let renew = v
                .pointer("/spec/renewTime")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339);
            let dur = v
                .pointer("/spec/leaseDurationSeconds")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let now = Utc::now().epoch_seconds;
            let live =
                !holder.is_empty() && holder != self.run_id && renew.is_some_and(|r| r + dur > now);
            if live && !self.force_unlock {
                return Err(BastionError::failure(
                    "BST-5002",
                    format!(
                        "Lease {}/{name} is held by run {holder} (context {})",
                        lay.namespace, lay.context
                    ),
                )
                .with_hint(
                    "wait for that deployment, or pass --force-unlock if it is known to be dead",
                ));
            }
        }
        let now = Utc::now();
        let secs = tc
            .timeout
            .as_secs()
            .saturating_mul(lay.releases.len().max(1) as u64 + 2)
            .max(300);
        let lease = json!({
            "apiVersion": "coordination.k8s.io/v1",
            "kind": "Lease",
            "metadata": {"name": name, "namespace": lay.namespace, "labels": render::k8s_labels(self.ctx.eff)},
            "spec": {"holderIdentity": self.run_id, "leaseDurationSeconds": secs, "acquireTime": now.micro_time(), "renewTime": now.micro_time()},
        });
        self.run(
            &tc.kubectl_apply(&["-"])
                .stdin(lease.to_string().into_bytes()),
        )?;
        Ok(format!("Lease {name} held by run {}", self.run_id))
    }

    pub fn k8s_release_lease(&self, tc: &TargetCtx) {
        let name = self.lease_name();
        let _ = self
            .runner
            .run(&tc.kubectl(&["delete", "lease", &name, "--ignore-not-found"]));
    }

    fn key_value(
        &self,
        lay: &kubernetes::Layout,
        secret: &str,
        src: &KeySource,
    ) -> Result<(SecretValue, bool)> {
        let eff = self.ctx.eff;
        let generated = |n: &str| matches!(eff.secrets.get(n), Some(SecretRef::Generate(_)));
        Ok(match src {
            KeySource::Secret(n) => (self.resolver.secret(eff, n)?, generated(n)),
            KeySource::DatabaseUrl(db) => (self.resolver.database_url(eff, db)?, false),
            KeySource::ManagedDatabaseUrl { .. } => {
                let database = if secret == "ferrum-nexus-db" {
                    "nexus"
                } else {
                    "ferrum"
                };
                let pw = self.resolver.secret(eff, secretplan::POSTGRES_PASSWORD)?;
                let url = SecretValue::new(kubernetes::managed_db_url(
                    &lay.namespace,
                    database,
                    pw.expose(),
                ));
                self.redactor.add_secret(&url);
                (url, generated(secretplan::POSTGRES_PASSWORD))
            }
            KeySource::Literal(l) => (SecretValue::new(l.clone()), true),
        })
    }

    fn secret_manifest(
        &self,
        ns: &str,
        name: &str,
        kind: &str,
        data: &[(String, SecretValue)],
    ) -> Vec<u8> {
        let mut d = serde_json::Map::new();
        for (k, v) in data {
            d.insert(k.clone(), json!(b64(v.expose())));
        }
        json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "type": kind,
            "metadata": {"name": name, "namespace": ns, "labels": render::k8s_labels(self.ctx.eff)},
            "data": d,
        })
        .to_string()
        .into_bytes()
    }

    /// `kubectl create -f -`, treating AlreadyExists as "kept".
    fn create_if_absent(&self, tc: &TargetCtx, manifest: Vec<u8>) -> Result<bool> {
        let spec = tc.kubectl(&["create", "-f", "-"]).stdin(manifest);
        let out = self.probe(&spec)?;
        if out.success() {
            return Ok(true);
        }
        if out.stderr.contains("AlreadyExists") || out.stderr.contains("already exists") {
            return Ok(false);
        }
        Err(BastionError::failure(
            "BST-6004",
            format!(
                "{} failed: {}",
                spec.display(),
                tail(&self.redactor, &out.stderr, 10)
            ),
        ))
    }

    fn secret_exists(&self, tc: &TargetCtx, name: &str) -> Result<bool> {
        let out = self.run_read(&tc.kubectl(&[
            "get",
            "secret",
            name,
            "--ignore-not-found",
            "-o",
            "name",
        ]))?;
        Ok(!out.stdout.trim().is_empty())
    }

    /// Create the Bastion-managed Secrets (contract 3.4) and generated TLS material. Secrets
    /// whose values are all Bastion-generated are created only if absent; Secrets fed from
    /// external references are applied (updated) on every deployment.
    pub fn k8s_secrets(&self, tc: &TargetCtx) -> Result<String> {
        let lay = self.layout(tc)?;
        let mut created = Vec::new();
        let mut kept = Vec::new();
        for s in &lay.secrets {
            match &s.mode {
                K8sSecretMode::Managed => {
                    let mut data = Vec::new();
                    let mut all_generated = true;
                    for k in &s.keys {
                        let (v, g) = self.key_value(lay, s.name, &k.source)?;
                        all_generated &= g;
                        data.push((k.key.to_string(), v));
                    }
                    let manifest = self.secret_manifest(&lay.namespace, s.name, "Opaque", &data);
                    if all_generated {
                        if self.create_if_absent(tc, manifest)? {
                            created.push(s.name.to_string());
                        } else {
                            kept.push(s.name.to_string());
                        }
                    } else {
                        self.run(&tc.kubectl_apply(&["-"]).stdin(manifest))?;
                        created.push(s.name.to_string());
                    }
                }
                K8sSecretMode::Adopted(n) => {
                    if !self.secret_exists(tc, n)? {
                        return Err(BastionError::usage(
                            "BST-6110",
                            format!(
                                "Secret {n} (referenced for {}) does not exist in namespace {}",
                                s.name, lay.namespace
                            ),
                        ));
                    }
                    kept.push(n.clone());
                }
                K8sSecretMode::External => {}
            }
        }
        for g in &lay.generated_tls {
            if self.secret_exists(tc, &g.name)? {
                kept.push(g.name.clone());
                if let Some(ca) = &g.ca_secret
                    && !self.secret_exists(tc, ca)?
                {
                    let out = self.run_read(&tc.kubectl(&[
                        "get",
                        "secret",
                        &g.name,
                        "-o",
                        "jsonpath={.data.ca\\.crt}",
                    ]))?;
                    let pem = base64::engine::general_purpose::STANDARD
                        .decode(out.stdout.trim())
                        .map_err(|e| {
                            BastionError::failure("BST-6201", format!("{}: ca.crt: {e}", g.name))
                        })?;
                    let ca_pem = SecretValue::new(String::from_utf8_lossy(&pem).into_owned());
                    self.create_if_absent(
                        tc,
                        self.secret_manifest(
                            &lay.namespace,
                            ca,
                            "Opaque",
                            &[("ca.crt".into(), ca_pem)],
                        ),
                    )?;
                    created.push(ca.clone());
                }
                continue;
            }
            let tls = crate::tls::generate(&g.common_name, &g.sans)?;
            self.redactor.add_secret(&tls.key_pem);
            let data = vec![
                (
                    "tls.crt".to_string(),
                    SecretValue::new(tls.cert_pem.clone()),
                ),
                ("tls.key".to_string(), tls.key_pem.clone()),
                ("ca.crt".to_string(), SecretValue::new(tls.ca_pem.clone())),
            ];
            self.create_if_absent(
                tc,
                self.secret_manifest(&lay.namespace, &g.name, "kubernetes.io/tls", &data),
            )?;
            created.push(g.name.clone());
            if let Some(ca) = &g.ca_secret {
                self.create_if_absent(
                    tc,
                    self.secret_manifest(
                        &lay.namespace,
                        ca,
                        "Opaque",
                        &[("ca.crt".into(), SecretValue::new(tls.ca_pem.clone()))],
                    ),
                )?;
                created.push(ca.clone());
            }
        }
        Ok(format!(
            "Secrets created/updated: [{}]; kept existing: [{}]",
            created.join(", "),
            kept.join(", ")
        ))
    }

    pub fn k8s_config(&self, tc: &TargetCtx) -> Result<String> {
        let lay = self.layout(tc)?;
        let Some(path) = &lay.config_file else {
            return Ok("no file-mode configuration".into());
        };
        let text =
            std::fs::read_to_string(path).map_err(|e| BastionError::io(path.display(), e))?;
        let cm = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": kubernetes::CONFIG_MAP, "namespace": lay.namespace, "labels": render::k8s_labels(self.ctx.eff)},
            "data": {"config.yaml": text},
        });
        self.run(&tc.kubectl_apply(&["-"]).stdin(cm.to_string().into_bytes()))?;
        Ok(format!(
            "ConfigMap {} from {}",
            kubernetes::CONFIG_MAP,
            path.display()
        ))
    }

    // --- vm ----------------------------------------------------------------------------------

    /// `BASTION_SECRET_*` variables for ansible-playbook (contract section 4).
    pub fn vm_env(&self) -> Result<Vec<(String, SecretValue)>> {
        let eff = self.ctx.eff;
        let mut out = Vec::new();
        for (var, src) in render::vm::secret_env_sources(eff) {
            let v = match src {
                render::vm::EnvSource::Secret(n) => self.resolver.secret(eff, n)?,
                render::vm::EnvSource::DatabaseUrl(k) => self.resolver.database_url(eff, &k)?,
            };
            out.push((var.to_string(), v));
        }
        Ok(out)
    }

    // --- infrastructure ----------------------------------------------------------------------

    fn infra_step(&self, tc: &TargetCtx, kind: &StepKind) -> Result<String> {
        let none = || {
            BastionError::failure(
                "BST-6300",
                format!("target {} has no managed infrastructure", tc.target.name),
            )
        };
        match kind {
            StepKind::InfraInit => {
                self.run(&tc.tofu(&["init", "-input=false"]).ok_or_else(none)?)?;
                Ok("initialized".into())
            }
            StepKind::InfraPlan => {
                let out = self.run(
                    &tc.tofu(&[
                        "plan",
                        "-input=false",
                        &format!("-out={}", render::infra::PLAN_FILE),
                    ])
                    .ok_or_else(none)?,
                )?;
                Ok(plan_summary(&out.stdout))
            }
            _ => {
                self.run(
                    &tc.tofu(&["apply", "-input=false", render::infra::PLAN_FILE])
                        .ok_or_else(none)?,
                )?;
                // stdout carries sensitive output values: never echoed on failure.
                let out =
                    self.run_read(&tc.tofu(&["output", "-json"]).ok_or_else(none)?.sensitive())?;
                let outputs = non_sensitive_outputs(&out.stdout);
                let p = self.outputs_file(&tc.target.name);
                write_atomic(
                    &p,
                    crate::util::pretty_json(&outputs).as_bytes(),
                    Some(0o600),
                )?;
                Ok(format!("applied; outputs recorded in {}", p.display()))
            }
        }
    }

    pub fn outputs_file(&self, target: &str) -> PathBuf {
        self.ctx.state.root.join("outputs").join(format!(
            "{}-{}-{target}.json",
            self.ctx.stack(),
            self.ctx.env()
        ))
    }

    // --- verification ------------------------------------------------------------------------

    pub fn verify_target(&self, tc: &TargetCtx) -> Result<Vec<Check>> {
        let eff = self.ctx.eff;
        let t = &tc.target;
        let mut checks = Vec::new();
        let mut check = |name: &str, r: std::result::Result<String, String>| {
            let (ok, detail) = match r {
                Ok(d) => (true, d),
                Err(d) => (false, d),
            };
            checks.push(Check {
                target: t.name.clone(),
                name: name.to_string(),
                ok,
                skipped: false,
                detail: self.redactor.redact(&detail),
            });
        };
        match t.kind {
            TargetType::Compose => {
                let out = self.run_read(&tc.compose_cmd(&["ps", "--all", "--format", "json"]))?;
                let ps = parse_compose_ps(&out.stdout);
                for svc in compose::services(eff) {
                    let r = match ps.iter().find(|c| c.service == svc) {
                        None => Err("container not found".to_string()),
                        Some(c) if c.state != "running" => Err(format!("state {}", c.state)),
                        Some(c) if !c.health.is_empty() && c.health != "healthy" => {
                            Err(format!("health {}", c.health))
                        }
                        Some(c) => Ok(format!(
                            "running{}",
                            if c.health.is_empty() {
                                String::new()
                            } else {
                                format!(", {}", c.health)
                            }
                        )),
                    };
                    check(&format!("service {svc}"), r);
                }
                if eff.edge_enabled() {
                    let o = self.probe(&tc.compose_cmd(&[
                        "exec",
                        "-T",
                        "edge",
                        "/app/ferrum-edge",
                        "health",
                    ]))?;
                    check(
                        "edge health (ferrum-edge health)",
                        if o.success() {
                            Ok("healthy".into())
                        } else {
                            Err(tail(
                                &self.redactor,
                                &format!("{}{}", o.stdout, o.stderr),
                                3,
                            ))
                        },
                    );
                }
            }
            TargetType::Kubernetes => {
                let lay = self.layout(tc)?;
                let tls = eff.products.edge.admin_tls_mode() != TlsMode::Disabled;
                for r in &lay.releases {
                    match r.product {
                        "edge" => {
                            let deploy = format!("deploy/{}", kubernetes::fullname(&r.name));
                            let mut args = vec![
                                "exec",
                                deploy.as_str(),
                                "--",
                                "/app/ferrum-edge",
                                "health",
                                "--host",
                                "127.0.0.1",
                            ];
                            if tls {
                                args.extend(["--tls", "--tls-no-verify"]);
                            }
                            let o = self.probe(&tc.kubectl(&args))?;
                            check(
                                &format!("{} health (ferrum-edge health)", r.name),
                                if o.success() {
                                    Ok("healthy".into())
                                } else {
                                    Err(tail(
                                        &self.redactor,
                                        &format!("{}{}", o.stdout, o.stderr),
                                        3,
                                    ))
                                },
                            );
                        }
                        "foundry" | "nexus" => {
                            // Inside the pod over loopback: the NetworkPolicies admit only
                            // labelled client pods, and the API-server service proxy may be
                            // refused by them as well.
                            let (container, node, script) = if r.product == "foundry" {
                                ("foundry", "/nodejs/bin/node", FOUNDRY_READY_JS)
                            } else {
                                ("nexus", "node", NEXUS_HEALTH_JS)
                            };
                            let deploy = format!("deploy/{}", r.name);
                            let o = self.probe(&tc.kubectl(&[
                                "exec",
                                deploy.as_str(),
                                "-c",
                                container,
                                "--",
                                node,
                                "-e",
                                script,
                            ]))?;
                            let out = tail(&self.redactor, &format!("{}{}", o.stdout, o.stderr), 2);
                            check(
                                &format!(
                                    "{} {}",
                                    r.name,
                                    if r.product == "foundry" {
                                        "/api/health/ready"
                                    } else {
                                        "/api/health (status ok)"
                                    }
                                ),
                                if o.success() { Ok(out) } else { Err(out) },
                            );
                        }
                        _ => {
                            let o = self.probe(&tc.helm(&["status", &r.name, "-o", "json"]))?;
                            let deployed = o.success()
                                && serde_json::from_str::<Value>(&o.stdout)
                                    .ok()
                                    .and_then(|v| {
                                        v.pointer("/info/status")
                                            .and_then(Value::as_str)
                                            .map(|s| s == "deployed")
                                    })
                                    .unwrap_or(false);
                            check(
                                &format!("release {}", r.name),
                                if deployed {
                                    Ok("deployed".into())
                                } else {
                                    Err("not deployed".into())
                                },
                            );
                        }
                    }
                }
            }
            TargetType::Vm if render::vm::blueprint_installed(t) => {
                let p = self.outputs_file(&t.name);
                let endpoints = std::fs::read_to_string(&p)
                    .ok()
                    .and_then(|x| serde_json::from_str::<Value>(&x).ok())
                    .and_then(|v| v.get("gateway_endpoints").cloned())
                    .and_then(|e| e.as_array().cloned())
                    .unwrap_or_default();
                check(
                    "blueprint gateway_endpoints",
                    if endpoints.is_empty() {
                        Err(format!(
                            "no gateway_endpoints in {} (run provision first)",
                            p.display()
                        ))
                    } else {
                        Ok(endpoints
                            .iter()
                            .map(|e| {
                                format!("{}:{}", e["address"].as_str().unwrap_or("?"), e["port"])
                            })
                            .collect::<Vec<_>>()
                            .join(", "))
                    },
                );
            }
            TargetType::Vm => {
                if !tc.dir.join(render::vm::VERIFY_PLAYBOOK).is_file() {
                    return Err(BastionError::missing(
                        "BST-6120",
                        "the Ansible bundle (ansible/playbooks/verify.yml) is not part of this ferrum-bastion build",
                    ));
                }
                let o = self.probe(&tc.ansible(self.ctx, render::vm::VERIFY_PLAYBOOK))?;
                check(
                    "playbook verify.yml",
                    if o.success() {
                        Ok("passed".into())
                    } else {
                        Err(tail(&self.redactor, &o.stdout, 5))
                    },
                );
            }
        }
        if eff.products.anvil.acceptance.unwrap_or(false) {
            let (ok, skipped, detail) = match self.anvil(tc) {
                Ok(d) => (true, false, d),
                Err(Some(d)) => (false, false, d),
                Err(None) => (
                    false,
                    true,
                    "not run: the proxy has no address reachable from this machine (ClusterIP service); run integrations/anvil/run-acceptance.sh from inside the network".into(),
                ),
            };
            checks.push(Check {
                target: t.name.clone(),
                name: "anvil acceptance".into(),
                ok,
                skipped,
                detail: self.redactor.redact(&detail),
            });
        }
        Ok(checks)
    }

    /// Gateway proxy base URL reachable from this machine, when there is one.
    pub fn proxy_url(&self, tc: &TargetCtx) -> Option<String> {
        let t = &tc.target;
        match t.kind {
            TargetType::Compose => {
                let c = t.compose.clone().unwrap_or_default();
                let bind = c.bind_address.unwrap_or_else(|| "127.0.0.1".into());
                let host = if bind == "0.0.0.0" {
                    "127.0.0.1".to_string()
                } else {
                    bind
                };
                Some(format!(
                    "http://{host}:{}",
                    c.ports.proxy_http.unwrap_or(8000)
                ))
            }
            TargetType::Vm => {
                t.vm.as_ref()
                    .and_then(|v| v.hosts.first())
                    .map(|h| format!("http://{}:8000", h.address))
            }
            TargetType::Kubernetes => None,
        }
    }

    /// Run the Anvil acceptance suite. `Err(None)`: cannot run from here (no reachable proxy
    /// address); `Err(Some(reason))`: ran or tried to run, and failed.
    fn anvil(&self, tc: &TargetCtx) -> std::result::Result<String, Option<String>> {
        let eff = self.ctx.eff;
        let Some(url) = self.proxy_url(tc) else {
            return Err(None);
        };
        let files: Vec<_> = crate::embedded::under("integrations/anvil/").collect();
        if files.is_empty() {
            return Err(Some(
                "integrations/anvil is not part of this ferrum-bastion build".into(),
            ));
        }
        let root = self
            .ctx
            .state
            .runtime_dir()
            .join(format!("anvil-{}", self.run_id));
        let res = (|| -> Result<CommandOutput> {
            for f in &files {
                let rel = f.path.trim_start_matches("integrations/anvil/");
                write_atomic(
                    &root.join(rel),
                    f.contents,
                    Some(if f.executable { 0o700 } else { 0o600 }),
                )?;
            }
            let report = self
                .ctx
                .state
                .root
                .join("reports")
                .join(&self.run_id)
                .join(&tc.target.name);
            let mut args = vec![
                "--base-url".to_string(),
                url.clone(),
                "--report-dir".into(),
                report.display().to_string(),
            ];
            let load = eff.products.anvil.load.clone().unwrap_or_default();
            if load.enabled.unwrap_or(false) && self.allow_load_test {
                args.extend([
                    "--load".to_string(),
                    "--i-am-authorized".into(),
                    "--vus".into(),
                    load.virtual_users.unwrap_or(1).to_string(),
                    "--duration".into(),
                    load.duration_seconds.unwrap_or(30).to_string(),
                    "--max-rps".into(),
                    load.max_requests_per_second.unwrap_or(10).to_string(),
                ]);
            }
            let script = root.join("run-acceptance.sh");
            self.probe(
                &CommandSpec::new(&script.display().to_string(), args)
                    .cwd(&root)
                    .timeout(Duration::from_secs(3600)),
            )
        })();
        let _ = std::fs::remove_dir_all(&root);
        match res {
            Ok(o) if o.success() => Ok(format!("passed against {url}")),
            Ok(o) if o.status == Some(6) => Err(Some("anvil is not installed (exit 6)".into())),
            Ok(o) => Err(Some(format!(
                "exit {:?}: {}",
                o.status,
                tail(&self.redactor, &o.stdout, 3)
            ))),
            Err(e) => Err(Some(e.message)),
        }
    }
}

/// `Plan: X to add, Y to change, Z to destroy.` line of a tofu/terraform plan.
pub fn plan_summary(stdout: &str) -> String {
    stdout
        .lines()
        .rev()
        .find(|l| l.contains("Plan:") || l.contains("No changes."))
        .map(|l| l.trim().to_string())
        .unwrap_or_else(|| "plan written".into())
}

/// Whether a plan summary destroys anything.
pub fn plan_destroys(summary: &str) -> bool {
    summary
        .split("to destroy")
        .next()
        .and_then(|s| s.rsplit(',').next())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .is_some_and(|n| n > 0)
}

/// `tofu output -json` without sensitive outputs.
pub fn non_sensitive_outputs(json_text: &str) -> Value {
    let v: Value = serde_json::from_str(json_text).unwrap_or(Value::Null);
    let mut out = serde_json::Map::new();
    if let Some(o) = v.as_object() {
        for (k, entry) in o {
            if entry.get("sensitive").and_then(Value::as_bool) == Some(true) {
                out.insert(k.clone(), json!({"sensitive": true}));
            } else if let Some(val) = entry.get("value") {
                out.insert(k.clone(), val.clone());
            }
        }
    }
    Value::Object(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsEntry {
    pub service: String,
    pub state: String,
    pub health: String,
    pub image: String,
}

/// Parse `docker compose ps --format json` (a JSON array or one object per line).
pub fn parse_compose_ps(text: &str) -> Vec<PsEntry> {
    let mut items: Vec<Value> = Vec::new();
    let t = text.trim();
    if t.starts_with('[') {
        if let Ok(Value::Array(a)) = serde_json::from_str(t) {
            items = a;
        }
    } else {
        items = t
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
    }
    items
        .iter()
        .map(|v| PsEntry {
            service: v
                .get("Service")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            state: v
                .get("State")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            health: v
                .get("Health")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            image: v
                .get("Image")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        })
        .collect()
}

/// Write runtime material (deleted by the caller after use).
pub fn runtime_file(dir: &Path, name: &str, data: &[u8], mode: u32) -> Result<PathBuf> {
    create_dir_mode(dir, 0o700)?;
    let p = dir.join(name);
    write_atomic(&p, data, Some(mode))?;
    Ok(p)
}

/// Foundry readiness from inside its own pod (same check as the chart's readiness probe),
/// retried for up to ~30 s.
pub const FOUNDRY_READY_JS: &str = "(async()=>{const u='http://127.0.0.1:'+(process.env.PORT||8080)+'/api/health/ready';let last='';for(let i=0;i<10;i++){try{const r=await fetch(u,{signal:AbortSignal.timeout(5000)});last='http '+r.status;if(r.ok){console.log(last);process.exit(0)}}catch(e){last='error '+((e.cause&&e.cause.code)||e.message)}await new Promise(s=>setTimeout(s,3000))}console.log(last);process.exit(1)})()";

/// Nexus `/api/health` from inside its pod. HTTP 200 also covers `degraded` (for example
/// unverified backend egress, which blocks publishing), so the top-level status must be `ok`.
/// Retried for up to ~60 s.
pub const NEXUS_HEALTH_JS: &str = "(async()=>{const u='http://127.0.0.1:'+(process.env.NEXUS_PORT||8787)+'/api/health';let last='';for(let i=0;i<20;i++){try{const r=await fetch(u,{signal:AbortSignal.timeout(5000)});let j={};try{j=JSON.parse(await r.text())}catch(e){}last='http '+r.status+' status '+j.status+(j.reason?' reason '+j.reason:'');if(r.status===200&&j.status==='ok'){console.log(last);process.exit(0)}}catch(e){last='error '+((e.cause&&e.cause.code)||e.message)}await new Promise(s=>setTimeout(s,3000))}console.log(last);process.exit(1)})()";
