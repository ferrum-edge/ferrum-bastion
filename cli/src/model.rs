//! Typed model of `ferrum-stack.yaml` (bastion.ferrumedge.com/v1alpha1).
//!
//! The JSON schema (`schemas/ferrum-stack.v1alpha1.schema.json`) is the authority on
//! structure; these types are deserialized only after schema validation succeeded and keep
//! `deny_unknown_fields` as a second line of defence.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const API_VERSION: &str = "bastion.ferrumedge.com/v1alpha1";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Stack {
    pub api_version: String,
    pub kind: String,
    pub metadata: Metadata,
    pub spec: StackSpec,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Metadata {
    pub name: String,
    pub organization: String,
    #[serde(default)]
    pub business_unit: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackSpec {
    pub suite: String,
    pub profile: String,
    #[serde(default)]
    pub products: Products,
    #[serde(default)]
    pub databases: BTreeMap<String, Database>,
    #[serde(default)]
    pub secrets: BTreeMap<String, SecretRef>,
    #[serde(default)]
    pub observability: Observability,
    #[serde(default)]
    pub backup: Backup,
    pub environments: Vec<Environment>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Products {
    #[serde(default)]
    pub edge: Edge,
    #[serde(default)]
    pub foundry: Foundry,
    #[serde(default)]
    pub nexus: Nexus,
    #[serde(default)]
    pub gitforgeops: GitForgeOps,
    #[serde(default)]
    pub anvil: Anvil,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EdgeMode {
    File,
    Database,
    CpDp,
}

impl EdgeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeMode::File => "file",
            EdgeMode::Database => "database",
            EdgeMode::CpDp => "cp-dp",
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Edge {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub mode: Option<EdgeMode>,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub replicas: Option<u32>,
    #[serde(default)]
    pub data_plane: Option<DataPlane>,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub http3: Option<bool>,
    #[serde(default)]
    pub config_file: Option<String>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub log_level: Option<String>,
    #[serde(default)]
    pub admin: Option<EdgeAdmin>,
    #[serde(default)]
    pub frontend_tls: Option<TlsSource>,
    #[serde(default)]
    pub grpc_tls: Option<TlsSource>,
    #[serde(default)]
    pub backend_allow_ips: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl Edge {
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }
    pub fn mode(&self) -> EdgeMode {
        self.mode.unwrap_or(EdgeMode::File)
    }
    pub fn namespace(&self) -> &str {
        self.namespace.as_deref().unwrap_or("ferrum")
    }
    pub fn replicas(&self) -> u32 {
        self.replicas.unwrap_or(1)
    }
    pub fn dp_replicas(&self) -> u32 {
        self.data_plane
            .as_ref()
            .and_then(|d| d.replicas)
            .unwrap_or_else(|| self.replicas())
    }
    pub fn size(&self) -> &str {
        self.size.as_deref().unwrap_or("small")
    }
    pub fn variant(&self) -> &str {
        self.variant.as_deref().unwrap_or("default")
    }
    pub fn log_level(&self) -> &str {
        self.log_level.as_deref().unwrap_or("warn")
    }
    pub fn http3(&self) -> bool {
        self.http3.unwrap_or(false)
    }
    pub fn admin_tls_mode(&self) -> TlsMode {
        self.admin
            .as_ref()
            .and_then(|a| a.tls.as_ref())
            .map(|t| t.mode)
            .unwrap_or(TlsMode::Disabled)
    }
    pub fn grpc_tls_mode(&self) -> TlsMode {
        self.grpc_tls
            .as_ref()
            .map(|t| t.mode)
            .unwrap_or(TlsMode::Disabled)
    }
    pub fn admin_allowed_cidrs(&self) -> Vec<String> {
        self.admin
            .as_ref()
            .map(|a| a.allowed_cidrs.clone())
            .unwrap_or_default()
    }
    pub fn jwt_audience(&self) -> &str {
        self.admin
            .as_ref()
            .and_then(|a| a.jwt_audience.as_deref())
            .unwrap_or("")
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DataPlane {
    #[serde(default)]
    pub replicas: Option<u32>,
    #[serde(default)]
    pub config_max_stale_seconds: Option<u64>,
    #[serde(default)]
    pub config_stale_action: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EdgeAdmin {
    #[serde(default)]
    pub tls: Option<TlsSource>,
    #[serde(default)]
    pub allowed_cidrs: Vec<String>,
    #[serde(default)]
    pub jwt_audience: Option<String>,
    #[serde(default)]
    pub read_only: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TlsMode {
    Disabled,
    Generated,
    Existing,
    CertManager,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TlsSource {
    pub mode: TlsMode,
    #[serde(default)]
    pub kubernetes_secret: Option<String>,
    /// grpcTls only: the CA-only Secret (`ca.crt`) Kubernetes data-plane pods mount.
    #[serde(default)]
    pub ca_kubernetes_secret: Option<String>,
    #[serde(default)]
    pub cert_file: Option<String>,
    #[serde(default)]
    pub key_file: Option<SecretRef>,
    /// Accepted, but nothing reads it: `validate` warns (`BST-3089`).
    #[serde(default)]
    pub ca_file: Option<String>,
    #[serde(default)]
    pub issuer_ref: Option<IssuerRef>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssuerRef {
    pub name: String,
    #[serde(default)]
    pub kind: Option<String>,
}

/// The schema default of `issuerRef.kind`.
pub const DEFAULT_ISSUER_KIND: &str = "ClusterIssuer";

impl IssuerRef {
    pub fn kind(&self) -> &str {
        self.kind.as_deref().unwrap_or(DEFAULT_ISSUER_KIND)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FoundryAuth {
    TrustedProxy,
    Static,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Foundry {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub replicas: Option<u32>,
    #[serde(default)]
    pub auth_mode: Option<FoundryAuth>,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub oidc: Option<Oidc>,
}

impl Foundry {
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(false)
    }
    pub fn auth_mode(&self) -> FoundryAuth {
        self.auth_mode.unwrap_or(FoundryAuth::TrustedProxy)
    }
    pub fn replicas(&self) -> u32 {
        self.replicas.unwrap_or(1)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Oidc {
    pub issuer_url: String,
    pub client_id: String,
    #[serde(default)]
    pub email_domains: Vec<String>,
    #[serde(default)]
    pub redirect_url: Option<String>,
    /// Fixed Foundry role (`viewer`, `operator`, `admin`) when `role_claim` is unset.
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub role_claim: Option<String>,
    #[serde(default)]
    pub namespaces_claim: Option<String>,
}

impl Oidc {
    pub fn role(&self) -> &str {
        self.role.as_deref().unwrap_or("viewer")
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Nexus {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub public_url: Option<String>,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub image: Option<NexusImage>,
    #[serde(default)]
    pub allow_private_upstreams: Option<bool>,
    #[serde(default)]
    pub smtp: Option<Smtp>,
}

impl Nexus {
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(false)
    }
    /// `NEXUS_PUBLIC_URL`: explicit URL, else `https://<hostname>`.
    pub fn public_url(&self) -> Option<String> {
        self.public_url
            .clone()
            .or_else(|| self.hostname.as_ref().map(|h| format!("https://{h}")))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NexusImage {
    pub reference: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Smtp {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub secure: Option<bool>,
    #[serde(default)]
    pub username: Option<String>,
    pub from: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitForgeOps {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub repository: Option<Value>,
    #[serde(default)]
    pub ownership_mode: Option<String>,
    #[serde(default)]
    pub environments: Vec<String>,
}

impl GitForgeOps {
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(false)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Anvil {
    #[serde(default)]
    pub acceptance: Option<bool>,
    #[serde(default)]
    pub load: Option<AnvilLoad>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnvilLoad {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub virtual_users: Option<u32>,
    #[serde(default)]
    pub duration_seconds: Option<u32>,
    #[serde(default)]
    pub max_requests_per_second: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DbEngine {
    Postgres,
    Mysql,
    Sqlite,
    Mongodb,
}

impl DbEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            DbEngine::Postgres => "postgres",
            DbEngine::Mysql => "mysql",
            DbEngine::Sqlite => "sqlite",
            DbEngine::Mongodb => "mongodb",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Ownership {
    Managed,
    Referenced,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Database {
    pub engine: DbEngine,
    pub ownership: Ownership,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub url: Option<SecretRef>,
    #[serde(default)]
    pub storage_size: Option<String>,
}

/// Where a secret value lives (exactly one source, ADR-0006).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SecretRef {
    Generate(GenerateSpec),
    Env(String),
    File(String),
    Kubernetes(KubernetesRef),
    ExternalSecret(ExternalSecretRef),
    Aws(AwsRef),
    Azure(AzureRef),
    Gcp(GcpRef),
    Vault(VaultRef),
    Sops(SopsRef),
}

impl SecretRef {
    pub fn kind(&self) -> &'static str {
        match self {
            SecretRef::Generate(_) => "generate",
            SecretRef::Env(_) => "env",
            SecretRef::File(_) => "file",
            SecretRef::Kubernetes(_) => "kubernetes",
            SecretRef::ExternalSecret(_) => "externalSecret",
            SecretRef::Aws(_) => "aws",
            SecretRef::Azure(_) => "azure",
            SecretRef::Gcp(_) => "gcp",
            SecretRef::Vault(_) => "vault",
            SecretRef::Sops(_) => "sops",
        }
    }

    /// Non-secret description of the reference (safe to print).
    pub fn describe(&self) -> String {
        match self {
            SecretRef::Generate(_) => "generated by Bastion".to_string(),
            SecretRef::Env(n) => format!("environment variable {n}"),
            SecretRef::File(p) => format!("file {p}"),
            SecretRef::Kubernetes(k) => format!("Kubernetes Secret {} key {}", k.name, k.key),
            SecretRef::ExternalSecret(e) => {
                format!(
                    "ExternalSecret via {} remote key {}",
                    e.store_name, e.remote_key
                )
            }
            SecretRef::Aws(a) => format!("AWS Secrets Manager {}", a.secret_id),
            SecretRef::Azure(a) => format!("Azure Key Vault {}/{}", a.vault_name, a.secret_name),
            SecretRef::Gcp(g) => format!("GCP Secret Manager {}/{}", g.project, g.secret),
            SecretRef::Vault(v) => format!("Vault {}#{}", v.path, v.field),
            SecretRef::Sops(s) => format!("SOPS {} key {}", s.file, s.key),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GenerateSpec {
    #[serde(default)]
    pub length: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KubernetesRef {
    pub name: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExternalSecretRef {
    pub store_name: String,
    #[serde(default)]
    pub store_kind: Option<String>,
    pub remote_key: String,
    #[serde(default)]
    pub property: Option<String>,
}

/// The schema default of `externalSecret.storeKind`.
pub const DEFAULT_STORE_KIND: &str = "ClusterSecretStore";

impl ExternalSecretRef {
    pub fn store_kind(&self) -> &str {
        self.store_kind.as_deref().unwrap_or(DEFAULT_STORE_KIND)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AwsRef {
    pub secret_id: String,
    #[serde(default)]
    pub json_key: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AzureRef {
    pub vault_name: String,
    pub secret_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GcpRef {
    pub project: String,
    pub secret: String,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VaultRef {
    pub path: String,
    pub field: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SopsRef {
    pub file: String,
    pub key: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Observability {
    #[serde(default)]
    pub prometheus: Option<Prometheus>,
}

impl Observability {
    pub fn prometheus_enabled(&self) -> bool {
        self.prometheus
            .as_ref()
            .and_then(|p| p.enabled)
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Prometheus {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub service_monitor: Option<bool>,
    #[serde(default)]
    pub alerts: Option<bool>,
    #[serde(default)]
    pub dashboards: Option<bool>,
    #[serde(default)]
    pub allowed_cidrs: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Backup {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub schedule: Option<String>,
    #[serde(default)]
    pub retention_days: Option<u32>,
    #[serde(default)]
    pub directory: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Environment {
    pub name: String,
    #[serde(default)]
    pub protected: Option<bool>,
    #[serde(default)]
    pub inherits: Option<String>,
    #[serde(default)]
    pub overrides: Option<Value>,
    pub targets: Vec<Target>,
    #[serde(default)]
    pub rollout: Option<Rollout>,
    #[serde(default)]
    pub maintenance_window: Option<MaintenanceWindow>,
    #[serde(default)]
    pub promotes_from: Option<String>,
}

impl Environment {
    pub fn protected(&self) -> bool {
        self.protected.unwrap_or(false)
    }
    pub fn target(&self, name: &str) -> Option<&Target> {
        self.targets.iter().find(|t| t.name == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetType {
    Compose,
    Kubernetes,
    Vm,
}

impl TargetType {
    pub fn as_str(self) -> &'static str {
        match self {
            TargetType::Compose => "compose",
            TargetType::Kubernetes => "kubernetes",
            TargetType::Vm => "vm",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    All,
    ControlPlane,
    DataPlane,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::All => "all",
            Role::ControlPlane => "control-plane",
            Role::DataPlane => "data-plane",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: TargetType,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub zone: Option<String>,
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub compose: Option<ComposeTarget>,
    #[serde(default)]
    pub kubernetes: Option<KubernetesTarget>,
    #[serde(default)]
    pub vm: Option<VmTarget>,
    #[serde(default)]
    pub infrastructure: Option<Infrastructure>,
}

impl Target {
    pub fn role(&self) -> Role {
        self.role.unwrap_or(Role::All)
    }
    pub fn runs_cp(&self) -> bool {
        matches!(self.role(), Role::All | Role::ControlPlane)
    }
    pub fn runs_dp(&self) -> bool {
        matches!(self.role(), Role::All | Role::DataPlane)
    }
    pub fn managed_infra(&self) -> Option<&Infrastructure> {
        self.infrastructure
            .as_ref()
            .filter(|i| i.ownership == InfraOwnership::Managed)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ComposeTarget {
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub bind_address: Option<String>,
    #[serde(default)]
    pub network_subnet: Option<String>,
    #[serde(default)]
    pub ports: ComposePorts,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ComposePorts {
    #[serde(default)]
    pub proxy_http: Option<u16>,
    #[serde(default)]
    pub proxy_https: Option<u16>,
    #[serde(default)]
    pub admin: Option<u16>,
    #[serde(default)]
    pub foundry: Option<u16>,
    #[serde(default)]
    pub nexus: Option<u16>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KubernetesTarget {
    pub context: String,
    #[serde(default)]
    pub kubeconfig: Option<String>,
    pub namespace: String,
    #[serde(default)]
    pub create_namespace: Option<bool>,
    #[serde(default)]
    pub service_type: Option<String>,
    #[serde(default)]
    pub service_annotations: BTreeMap<String, String>,
    #[serde(default)]
    pub storage_class: Option<String>,
    #[serde(default)]
    pub image_pull_secrets: Vec<String>,
    #[serde(default)]
    pub image_registry_mirror: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmTarget {
    #[serde(default)]
    pub install_method: Option<String>,
    #[serde(default)]
    pub hosts: Vec<VmHost>,
    #[serde(default)]
    pub inventory_file: Option<String>,
    #[serde(default, rename = "become")]
    pub become_root: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmHost {
    pub name: String,
    pub address: String,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InfraOwnership {
    Managed,
    Existing,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Infrastructure {
    pub provider: String,
    pub ownership: InfraOwnership,
    #[serde(default)]
    pub blueprint: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub variables: Option<Value>,
    #[serde(default)]
    pub backend: Option<Backend>,
}

impl Infrastructure {
    pub fn tool(&self) -> &str {
        self.tool.as_deref().unwrap_or("tofu")
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Backend {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub config: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rollout {
    #[serde(default)]
    pub max_parallel: Option<usize>,
    #[serde(default)]
    pub waves: Vec<Vec<String>>,
    #[serde(default)]
    pub halt_on_failure: Option<bool>,
    #[serde(default)]
    pub health_timeout_seconds: Option<u64>,
    #[serde(default)]
    pub pause_between_waves_seconds: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaintenanceWindow {
    pub days: Vec<String>,
    pub start: String,
    pub duration_minutes: u32,
    #[serde(default)]
    pub timezone: Option<String>,
}

/// The effective, merged configuration of one environment (ADR-0003 precedence applied).
#[derive(Debug, Clone)]
pub struct Effective {
    pub metadata: Metadata,
    pub suite: String,
    pub profile: String,
    pub products: Products,
    pub databases: BTreeMap<String, Database>,
    pub secrets: BTreeMap<String, SecretRef>,
    pub observability: Observability,
    pub backup: Backup,
    pub env: Environment,
    /// The merged document that was re-validated against the schema.
    pub document: Value,
}

impl Effective {
    pub fn stack(&self) -> &str {
        &self.metadata.name
    }
    pub fn protected(&self) -> bool {
        self.env.protected()
    }
    pub fn secret(&self, name: &str) -> Option<&SecretRef> {
        self.secrets.get(name)
    }
    pub fn edge_database(&self) -> Option<(&str, &Database)> {
        let name = self.products.edge.database.as_deref()?;
        self.databases.get(name).map(|d| (name, d))
    }
    pub fn nexus_database(&self) -> Option<(&str, &Database)> {
        let name = self.products.nexus.database.as_deref()?;
        self.databases.get(name).map(|d| (name, d))
    }
    pub fn edge_enabled(&self) -> bool {
        self.products.edge.enabled()
    }
    pub fn foundry_enabled(&self) -> bool {
        self.products.foundry.enabled()
    }
    pub fn nexus_enabled(&self) -> bool {
        self.products.nexus.enabled()
    }
    pub fn has_target_type(&self, t: TargetType) -> bool {
        self.env.targets.iter().any(|x| x.kind == t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// Omitted kinds render as the schema documents them.
    #[test]
    fn omitted_kinds_follow_the_schema_defaults() {
        let schema: Value =
            serde_json::from_str(crate::embedded::text(crate::schema::STACK_SCHEMA_PATH).unwrap())
                .unwrap();
        let defs = &schema["$defs"];
        assert_eq!(
            defs["secretRef"]["properties"]["externalSecret"]["properties"]["storeKind"]["default"],
            DEFAULT_STORE_KIND
        );
        assert_eq!(
            defs["tlsSource"]["properties"]["issuerRef"]["properties"]["kind"]["default"],
            DEFAULT_ISSUER_KIND
        );
        let e: ExternalSecretRef =
            serde_json::from_value(json!({"storeName": "s", "remoteKey": "k"})).unwrap();
        assert_eq!(e.store_kind(), "ClusterSecretStore");
        let e: ExternalSecretRef = serde_json::from_value(
            json!({"storeName": "s", "storeKind": "SecretStore", "remoteKey": "k"}),
        )
        .unwrap();
        assert_eq!(e.store_kind(), "SecretStore");
        let i: IssuerRef = serde_json::from_value(json!({"name": "ca"})).unwrap();
        assert_eq!(i.kind(), "ClusterIssuer");
        let i: IssuerRef = serde_json::from_value(json!({"name": "ca", "kind": "Issuer"})).unwrap();
        assert_eq!(i.kind(), "Issuer");
    }
}
