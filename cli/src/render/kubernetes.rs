//! Kubernetes target (render contract section 3): chart copies, `values/<release>.yaml`,
//! `manifests/*.yaml` and `deploy.sh`.

use super::{Context, RenderedFile, copy_bundle, k8s_labels, sq, yaml_file};
use crate::embedded;
use crate::error::{BastionError, Category, Diagnostic, Result};
use crate::exec::RenderedObject;
use crate::model::{
    DbEngine, EdgeMode, Effective, FoundryAuth, Ownership, SecretRef, Target, TargetType, TlsMode,
};
use crate::secretplan::{
    self, EDGE_ADMIN_JWT, EDGE_ADMIN_JWT_VIEWER, EDGE_BASIC_AUTH_HMAC, EDGE_CP_DP_JWT,
    EDGE_METRICS_BEARER, K8sSecret, K8sSecretMode, KeySource,
};
use crate::util::{deep_merge, parse_yaml, sha256_hex};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The upstream gateway chart's name; its vendored copy for the pinned Edge version is
/// `products.edge.charts.ferrum-gateway.vendoredPath` in the lock (ADR-0007, ADR-0012).
pub const GATEWAY_CHART_NAME: &str = "ferrum-gateway";

/// Owned non-secret ConfigMap marking that Bastion initialized Nexus's generated `secret-key`
/// in this namespace (kept during data-keeping `destroy`, removed on `--delete-data`) so even
/// a fresh CI runner deploying against PostgreSQL-backed Nexus detects prior key use if
/// `ferrum-nexus-credentials` was deleted.
pub const NEXUS_KEY_MARKER_CM: &str = "ferrum-nexus-key-marker";
/// ConfigMap persisted in the target namespace under the Lease binding the namespace to one
/// Bastion target name (`data.target`), preventing another checkout/state directory from
/// overwriting or destroying a sibling target's workloads in the same namespace (BST-5210).
pub const TARGET_BINDING_CM: &str = "ferrum-bastion-target";

/// Embedded path of the vendored gateway chart the lock pins for this stack's Edge version.
fn gateway_chart(ctx: &Context) -> Result<String> {
    ctx.lock
        .str_at(&format!(
            "/products/edge/charts/{GATEWAY_CHART_NAME}/vendoredPath"
        ))
        .filter(|p| p.starts_with("kubernetes/helm/vendor/"))
        .map(str::to_string)
        .ok_or_else(|| {
            BastionError::compat(
                "BST-4111",
                format!("the lock records no vendored {GATEWAY_CHART_NAME} chart for Edge {}", ctx.product_version("edge").unwrap_or_default()),
            )
            .with_hint("the catalog entry of this Edge version must name the chart's vendoredPath under kubernetes/helm/vendor/")
        })
}
pub const CHARTS: &str = "kubernetes/helm/charts";
pub const ADMIN_TLS_SECRET: &str = "ferrum-edge-admin-tls";
/// CP gRPC server certificate (`tls.crt`, `tls.key`, `ca.crt`) for cp/dp topologies.
pub const GRPC_TLS_SECRET: &str = "ferrum-cp-grpc-tls";
/// The CP gRPC CA alone (`ca.crt`), mounted by data planes so they never hold the CP key.
pub const GRPC_CA_SECRET: &str = "ferrum-cp-grpc-ca";
pub const FRONTEND_TLS_SECRET: &str = "ferrum-edge-frontend-tls";
/// Public HTTPS/QUIC port with HTTP/3: container listener == Service port (values profile
/// gateway-http3).
pub const HTTP3_PORT: u16 = 443;
pub const CONFIG_MAP: &str = "ferrum-edge-resources";
/// Bastion's NetworkPolicy admitting data-plane pods to the control plane's gRPC port only.
pub const CP_GRPC_POLICY: &str = "ferrum-cp-grpc-from-dp";
pub const NETWORK_POLICIES: &str = "manifests/network-policies.yaml";
/// The control plane's gRPC listener (`ports.cpGrpc`, chart default).
pub const CP_GRPC_PORT: u16 = 50051;
pub const POSTGRES_RELEASE: &str = "ferrum-postgres";

/// Pod label that admits a pod (in the target namespace) through the Foundry / Nexus
/// NetworkPolicy (`networkPolicy.allowedPodSelectors`). The bridge charts fail closed with no
/// peers; add further peers (an ingress controller namespace) with your own NetworkPolicy,
/// which Kubernetes unions with this one.
pub fn client_label(release: &str) -> String {
    format!("bastion.ferrumedge.com/{release}-client")
}

fn client_network_policy(release: &str) -> Value {
    json!({
        "enabled": true,
        "allowedNamespaceSelectors": [],
        "allowedPodSelectors": [{"matchLabels": {client_label(release): "true"}}],
    })
}

/// One Helm release, in install order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub name: String,
    /// Chart directory relative to the target render directory.
    pub chart: String,
    /// Values file relative to the target render directory.
    pub values: String,
    pub product: &'static str,
    /// Edge chart mode (`file`, `database`, `cp`, `dp`) for Edge releases.
    pub edge_mode: Option<&'static str>,
}

/// TLS material Bastion generates at deploy time (never rendered).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedTlsSecret {
    pub name: String,
    pub common_name: String,
    pub sans: Vec<String>,
    /// Also publish the CA alone in this Secret (key `ca.crt`), for clients.
    pub ca_secret: Option<String>,
}

/// Everything the Kubernetes executor needs, derived from the stack (no secret values).
#[derive(Debug, Clone)]
pub struct Layout {
    pub context: String,
    pub kubeconfig: Option<String>,
    pub namespace: String,
    pub create_namespace: bool,
    pub releases: Vec<Release>,
    pub secrets: Vec<K8sSecret>,
    pub generated_tls: Vec<GeneratedTlsSecret>,
    /// Edge file-mode resources document (ConfigMap `ferrum-edge-resources`, key `config.yaml`).
    pub config_file: Option<PathBuf>,
    /// Manifests applied before the releases, in order.
    pub manifests: Vec<String>,
}

/// `ferrum-gateway.fullname` for a release name (vendored `_helpers.tpl`).
pub fn fullname(release: &str) -> String {
    let n = if release.contains("ferrum-gateway") {
        release.to_string()
    } else {
        format!("{release}-ferrum-gateway")
    };
    n.chars()
        .take(63)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string()
}

pub fn admin_service(release: &str) -> String {
    format!("{}-admin", fullname(release))
}

pub fn grpc_service(release: &str) -> String {
    format!("{}-grpc", fullname(release))
}

/// Edge releases of a target: (release, chart mode).
pub fn edge_releases(eff: &Effective, t: &Target) -> Vec<(&'static str, &'static str)> {
    if !eff.edge_enabled() {
        return Vec::new();
    }
    match eff.products.edge.mode() {
        EdgeMode::File => vec![("ferrum-edge", "file")],
        EdgeMode::Database => vec![("ferrum-edge", "database")],
        EdgeMode::CpDp => {
            let mut v = Vec::new();
            if t.runs_cp() {
                v.push(("ferrum-cp", "cp"));
            }
            if t.runs_dp() {
                v.push(("ferrum-dp", "dp"));
            }
            v
        }
    }
}

/// The release serving the admin API to Foundry/Nexus on this target.
pub fn admin_release(eff: &Effective, t: &Target) -> Option<&'static str> {
    edge_releases(eff, t)
        .into_iter()
        .find(|(_, m)| *m != "dp")
        .map(|(r, _)| r)
}

/// The admin TLS Secret a release mounts. Data planes get none: their admin API binds loopback
/// only (no Service, no NetworkPolicy peer), and the Secret holds the private key the control
/// plane serves its admin API (to Foundry and Nexus) with.
fn release_admin_tls_secret(eff: &Effective, mode: &str) -> Option<String> {
    if mode == "dp" {
        None
    } else {
        admin_tls_secret(eff)
    }
}

/// Secret name/key of the data planes' own admin JWT key (`edgeDpAdminJwt`).
fn dp_admin_jwt_ref(eff: &Effective, secrets: &[K8sSecret]) -> Option<(String, String)> {
    if let Some(d) = secretplan::edge_direct_ref(eff, secretplan::EDGE_DP_ADMIN_JWT) {
        return Some(d);
    }
    find_secret(secrets, secretplan::EDGE_DP_CREDENTIALS)
        .map(|s| (s.effective_name(), "admin-jwt-secret".to_string()))
}

fn admin_tls_secret(eff: &Effective) -> Option<String> {
    let edge = &eff.products.edge;
    match edge.admin_tls_mode() {
        TlsMode::Disabled => None,
        TlsMode::Existing => edge
            .admin
            .as_ref()
            .and_then(|a| a.tls.as_ref())
            .and_then(|t| t.kubernetes_secret.clone()),
        TlsMode::Generated | TlsMode::CertManager => Some(ADMIN_TLS_SECRET.to_string()),
    }
}

/// The CP/DP gRPC TLS Secrets of a cp-dp stack on Kubernetes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcTls {
    /// The control plane's server certificate Secret (`tls.crt`, `tls.key`).
    pub server: Option<String>,
    /// The Secret data-plane pods mount for trust. The vendored chart mounts the whole
    /// `tls.dpGrpc` Secret, so it must hold `ca.crt` only, never the server key.
    pub dp_ca: Option<String>,
}

/// Whether a Kubernetes target of the environment runs the control plane.
fn kubernetes_cp(eff: &Effective) -> bool {
    eff.env
        .targets
        .iter()
        .any(|t| t.kind == TargetType::Kubernetes && t.runs_cp())
}

/// gRPC TLS Secrets by `grpcTls.mode`; `None` for plaintext. `dp_ca` is `None` when no CA-only
/// Secret is known (validation refuses that with BST-3077, render with BST-4112):
/// - generated: Bastion's `ferrum-cp-grpc-tls` and the CA-only copy `ferrum-cp-grpc-ca`;
/// - cert-manager: the Certificate's Secret and `caKubernetesSecret` (cert-manager writes the key
///   into the Certificate's Secret, so data planes cannot share it);
/// - existing: `kubernetesSecret` and `caKubernetesSecret`. Without a Kubernetes control plane
///   (data planes of VM control planes) `kubernetesSecret` is mounted only by data planes and
///   holds the CA (BST-3074), so it serves as the trust Secret.
pub fn grpc_tls(eff: &Effective) -> Option<GrpcTls> {
    let edge = &eff.products.edge;
    let src = edge.grpc_tls.as_ref();
    let ca = src.and_then(|t| t.ca_kubernetes_secret.clone());
    match edge.grpc_tls_mode() {
        TlsMode::Disabled => None,
        TlsMode::Generated => Some(GrpcTls {
            server: Some(GRPC_TLS_SECRET.into()),
            dp_ca: Some(GRPC_CA_SECRET.into()),
        }),
        TlsMode::CertManager => Some(GrpcTls {
            server: Some(GRPC_TLS_SECRET.into()),
            dp_ca: ca,
        }),
        TlsMode::Existing => {
            let server = src.and_then(|t| t.kubernetes_secret.clone());
            let dp_ca = ca.or_else(|| server.clone().filter(|_| !kubernetes_cp(eff)));
            Some(GrpcTls { server, dp_ca })
        }
    }
}

fn frontend_tls_secret(eff: &Effective) -> Option<String> {
    let f = eff.products.edge.frontend_tls.as_ref()?;
    match f.mode {
        TlsMode::Disabled => None,
        TlsMode::Existing => f.kubernetes_secret.clone(),
        TlsMode::Generated | TlsMode::CertManager => Some(FRONTEND_TLS_SECRET.to_string()),
    }
}

fn find_secret<'a>(secrets: &'a [K8sSecret], name: &str) -> Option<&'a K8sSecret> {
    secrets.iter().find(|s| s.name == name)
}

/// Secret name/key an Edge credential is read from.
fn edge_key_ref(
    eff: &Effective,
    secrets: &[K8sSecret],
    secret: &str,
    key: &str,
) -> Option<(String, String)> {
    if let Some(d) = secretplan::edge_direct_ref(eff, secret) {
        return Some(d);
    }
    let s = find_secret(secrets, "ferrum-edge-credentials")?;
    s.keys
        .iter()
        .any(|k| k.key == key)
        .then(|| (s.effective_name(), key.to_string()))
}

fn edge_db_ref(eff: &Effective, secrets: &[K8sSecret]) -> Option<(String, String)> {
    if let Some(s) = find_secret(secrets, "ferrum-edge-db") {
        return Some((s.effective_name(), "url".into()));
    }
    match eff.edge_database().and_then(|(_, d)| d.url.as_ref()) {
        Some(SecretRef::Kubernetes(k)) => Some((k.name.clone(), k.key.clone())),
        _ => None,
    }
}

/// Compute the layout (releases, secrets, TLS, manifests) of a Kubernetes target.
pub fn layout(ctx: &Context, t: &Target) -> Result<(Layout, Vec<Diagnostic>)> {
    let eff = ctx.eff;
    let k = t.kubernetes.clone().ok_or_else(|| {
        BastionError::usage(
            "BST-3060",
            format!("target {} has no kubernetes block", t.name),
        )
    })?;
    let ns = k.namespace.clone();
    let (secrets, diags) = secretplan::kubernetes_secrets_for_target(eff, t);
    if diags.iter().any(Diagnostic::is_error) {
        return Err(BastionError::from_diagnostics(
            "Kubernetes secrets cannot be mapped",
            diags,
        ));
    }
    let mut releases = Vec::new();
    let runs_cp = t.runs_cp();
    let needs_pg = runs_cp
        && crate::secretplan::used_databases(eff)
            .iter()
            .any(|(key, _)| {
                eff.databases.get(key).is_some_and(|d| {
                    d.ownership == Ownership::Managed && d.engine == DbEngine::Postgres
                })
            });
    if needs_pg {
        releases.push(Release {
            name: POSTGRES_RELEASE.into(),
            chart: "helm/charts/bastion-postgres".into(),
            values: format!("values/{POSTGRES_RELEASE}.yaml"),
            product: "postgres",
            edge_mode: None,
        });
    }
    for (r, m) in edge_releases(eff, t) {
        releases.push(Release {
            name: r.into(),
            chart: "helm/vendor/ferrum-gateway".into(),
            values: format!("values/{r}.yaml"),
            product: "edge",
            edge_mode: Some(m),
        });
    }
    if runs_cp && eff.foundry_enabled() {
        releases.push(Release {
            name: "ferrum-foundry".into(),
            chart: "helm/charts/ferrum-foundry".into(),
            values: "values/ferrum-foundry.yaml".into(),
            product: "foundry",
            edge_mode: None,
        });
    }
    if runs_cp && eff.nexus_enabled() {
        releases.push(Release {
            name: "ferrum-nexus".into(),
            chart: "helm/charts/ferrum-nexus".into(),
            values: "values/ferrum-nexus.yaml".into(),
            product: "nexus",
            edge_mode: None,
        });
    }
    let mut generated_tls = Vec::new();
    let edge = &eff.products.edge;
    let edge_rels = edge_releases(eff, t);
    let admin_rels = admin_tls_releases(eff, t);
    if edge.admin_tls_mode() == TlsMode::Generated && !admin_rels.is_empty() {
        let mut sans = Vec::new();
        for r in &admin_rels {
            for s in crate::tls::service_sans(&admin_service(r), &ns) {
                if !sans.contains(&s) {
                    sans.push(s);
                }
            }
        }
        generated_tls.push(GeneratedTlsSecret {
            name: ADMIN_TLS_SECRET.into(),
            common_name: "ferrum-edge-admin".into(),
            sans,
            ca_secret: None,
        });
    }
    if edge.mode() == EdgeMode::CpDp && edge.grpc_tls_mode() == TlsMode::Generated && runs_cp {
        generated_tls.push(GeneratedTlsSecret {
            name: GRPC_TLS_SECRET.into(),
            common_name: "ferrum-edge-cp-grpc".into(),
            sans: crate::tls::service_sans(&grpc_service("ferrum-cp"), &ns),
            ca_secret: Some(GRPC_CA_SECRET.into()),
        });
    }
    if edge
        .frontend_tls
        .as_ref()
        .is_some_and(|f| f.mode == TlsMode::Generated)
        && !edge_rels.is_empty()
    {
        let mut sans = Vec::new();
        for (r, _) in &edge_rels {
            for s in crate::tls::service_sans(&fullname(r), &ns) {
                if !sans.contains(&s) {
                    sans.push(s);
                }
            }
        }
        generated_tls.push(GeneratedTlsSecret {
            name: FRONTEND_TLS_SECRET.into(),
            common_name: "ferrum-edge".into(),
            sans,
            ca_secret: None,
        });
    }
    let config_file = (eff.edge_enabled() && edge.mode() == EdgeMode::File)
        .then(|| ctx.edge_config_path())
        .flatten();
    let create_namespace = k.create_namespace.unwrap_or(true);
    let mut manifests = Vec::new();
    if create_namespace {
        manifests.push("manifests/namespace.yaml".to_string());
    }
    if needs_certificates(eff, t) {
        manifests.push("manifests/certificates.yaml".to_string());
    }
    if secrets.iter().any(|s| s.mode == K8sSecretMode::External) {
        manifests.push("manifests/external-secrets.yaml".to_string());
    }
    if runs_cp_release(eff, t) {
        manifests.push(NETWORK_POLICIES.to_string());
    }
    Ok((
        Layout {
            context: k.context.clone(),
            kubeconfig: k.kubeconfig.as_deref().map(|p| {
                if ctx.portable_state_display {
                    p.to_string()
                } else {
                    ctx.loaded.resolve(p).display().to_string()
                }
            }),
            namespace: ns,
            create_namespace,
            releases,
            secrets,
            generated_tls,
            config_file,
            manifests,
        },
        diags,
    ))
}

/// Edge releases of a target that mount the admin TLS Secret (every one but `dp`).
fn admin_tls_releases(eff: &Effective, t: &Target) -> Vec<&'static str> {
    edge_releases(eff, t)
        .into_iter()
        .filter(|(_, m)| *m != "dp")
        .map(|(r, _)| r)
        .collect()
}

/// Whether a target renders the `ferrum-cp` release (cp-dp mode).
fn runs_cp_release(eff: &Effective, t: &Target) -> bool {
    edge_releases(eff, t).iter().any(|(_, m)| *m == "cp")
}

/// `manifests/network-policies.yaml`: data-plane pods may reach the control plane's gRPC port
/// and nothing else of it. The vendored chart turns every `networkPolicy.allowedPodSelectors`
/// entry into one rule for the admin and gRPC ports together, so the `ferrum-cp` release lists
/// only the admin API's clients (Foundry, Nexus) and this policy, which Kubernetes unions with
/// the chart's, admits the data planes on 50051.
fn network_policies(ctx: &Context, lay: &Layout) -> Value {
    let eff = ctx.eff;
    json!([{
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {"name": CP_GRPC_POLICY, "namespace": lay.namespace, "labels": k8s_labels(eff)},
        "spec": {
            "podSelector": {"matchLabels": {
                "app.kubernetes.io/name": GATEWAY_CHART_NAME,
                "app.kubernetes.io/instance": "ferrum-cp",
            }},
            "policyTypes": ["Ingress"],
            "ingress": [{
                "from": [{"podSelector": pod_selector("ferrum-dp")}],
                "ports": [{"protocol": "TCP", "port": CP_GRPC_PORT}],
            }],
        },
    }])
}

fn needs_certificates(eff: &Effective, t: &Target) -> bool {
    let e = &eff.products.edge;
    (e.admin_tls_mode() == TlsMode::CertManager && !admin_tls_releases(eff, t).is_empty())
        || (e.mode() == EdgeMode::CpDp && e.grpc_tls_mode() == TlsMode::CertManager && t.runs_cp())
}

fn pull_secrets(t: &Target) -> Vec<String> {
    t.kubernetes
        .as_ref()
        .map(|k| k.image_pull_secrets.clone())
        .unwrap_or_default()
}

fn mirror(t: &Target) -> Option<String> {
    t.kubernetes
        .as_ref()
        .and_then(|k| k.image_registry_mirror.clone())
}

fn pod_selector(instance: &str) -> Value {
    json!({"matchLabels": {"app.kubernetes.io/instance": instance}})
}

/// Values for one `ferrum-gateway` release (contract 3.1).
fn edge_values(
    ctx: &Context,
    t: &Target,
    lay: &Layout,
    release: &str,
    mode: &str,
    diags: &mut Vec<Diagnostic>,
) -> Result<Value> {
    let eff = ctx.eff;
    let edge = &eff.products.edge;
    let (service_type, service_annotations) = t
        .kubernetes
        .as_ref()
        .map(|k| (k.service_type.clone(), k.service_annotations.clone()))
        .unwrap_or_default();
    let ns = &lay.namespace;
    let img = ctx.edge_image()?.mirrored(mirror(t).as_deref());
    let tag = format!(
        "{}@{}",
        img.tag
            .clone()
            .unwrap_or_else(|| format!("v{}", ctx.product_version("edge").unwrap_or_default())),
        img.digest
    );
    let labels = k8s_labels(eff);
    let replicas = if mode == "dp" {
        edge.dp_replicas()
    } else {
        edge.replicas()
    };
    let mut v = json!({
        "mode": mode,
        "image": {"repository": img.repository, "tag": tag, "pullSecrets": pull_secrets(t)},
        "replicaCount": replicas,
        "ferrumNamespace": edge.namespace(),
        "commonLabels": labels,
        "podLabels": labels,
        "service": {
            "type": service_type.unwrap_or_else(|| "ClusterIP".into()),
            "annotations": service_annotations,
        },
    });
    if let Some(r) = ctx.catalog.sizing("edge", edge.size()) {
        v["resources"] = r;
    }
    // The enterprise footprint (profiles/enterprise, docs/profiles.md; air-gapped is "as
    // enterprise"): at most one voluntary disruption at a time and a soft zone spread, as the
    // hand-install values (kubernetes/helm/values-profiles/enterprise/ferrum-edge.yaml) set them for
    // 3 replicas (issue #27). The chart renders the budget only for 2+ replicas; the spread selects
    // this release's pods by the chart's selector labels.
    if matches!(eff.profile.as_str(), "enterprise" | "air-gapped") {
        v["podDisruptionBudget"] = json!({
            "enabled": true,
            "minAvailable": replicas.saturating_sub(1).max(1),
        });
        v["topologySpreadConstraints"] = json!([{
            "maxSkew": 1,
            "topologyKey": "topology.kubernetes.io/zone",
            "whenUnsatisfiable": "ScheduleAnyway",
            "labelSelector": {"matchLabels": {
                "app.kubernetes.io/name": "ferrum-gateway",
                "app.kubernetes.io/instance": release,
            }},
        }]);
    }
    let consumers = mode != "dp" && (eff.foundry_enabled() || eff.nexus_enabled()) && t.runs_cp();
    // A data-plane release never mounts the admin TLS Secret (its private key belongs to the
    // control plane); its admin API stays on loopback.
    let admin_tls = release_admin_tls_secret(eff, mode);
    let used = secretplan::used_secrets(eff);
    // Monitoring needs are settled before the admin values: the chart's ServiceMonitor scrapes
    // /metrics through the admin ClusterIP Service, so a release that renders one must also enable
    // that Service on a non-loopback listener, whether or not Foundry/Nexus use the admin API.
    let prometheus = eff
        .observability
        .prometheus_enabled()
        .then(|| eff.observability.prometheus.clone().unwrap_or_default());
    let metrics_bearer = if prometheus.is_some() && used.contains(EDGE_METRICS_BEARER) {
        edge_key_ref(
            eff,
            &lay.secrets,
            EDGE_METRICS_BEARER,
            "metrics-bearer-token",
        )
    } else {
        None
    };
    let want_sm = prometheus
        .as_ref()
        .and_then(|p| p.service_monitor)
        .unwrap_or(false);
    // Without admin TLS the plaintext admin listener is exposed only for Foundry/Nexus (never just
    // for a monitor), and the chart never sends the bearer token over plaintext.
    let service_monitor =
        want_sm && (admin_tls.is_some() || (consumers && metrics_bearer.is_none()));
    if want_sm && !service_monitor {
        let why = if mode == "dp" {
            "ServiceMonitor disabled for the data-plane release: data planes keep the admin API on loopback and hold no admin TLS key"
        } else if metrics_bearer.is_some() {
            "ServiceMonitor disabled: the chart sends the metrics bearer token only over admin HTTPS (set products.edge.admin.tls)"
        } else {
            "ServiceMonitor disabled: without admin TLS the admin listener is exposed through a Service only for Foundry/Nexus, never for scraping alone (set products.edge.admin.tls)"
        };
        diags.push(Diagnostic::warning("BST-4106", why).target(&t.name));
    }
    let expose_admin = consumers || service_monitor;
    let mut admin = json!({});
    let cidrs = edge.admin_allowed_cidrs();
    if !cidrs.is_empty() {
        admin["allowedCidrs"] = json!(cidrs.join(","));
    }
    let mut np_selectors: Vec<Value> = Vec::new();
    if let Some(secret) = &admin_tls {
        v["tls"]["admin"] = json!({"enabled": true, "secretName": secret});
        v["ports"] = json!({"adminHttp": 0});
        if expose_admin {
            admin["bindAddress"] = json!("0.0.0.0");
            admin["service"] = json!({"enabled": true});
        }
    } else if consumers {
        admin["bindAddress"] = json!("0.0.0.0");
        admin["service"] = json!({"enabled": true});
        if cidrs.is_empty() {
            // Plaintext admin is admitted only from the Foundry/Nexus pods (NetworkPolicy).
            admin["allowInsecureHttp"] = json!(true);
        }
    }
    if consumers {
        if eff.foundry_enabled() {
            np_selectors.push(pod_selector("ferrum-foundry"));
        }
        if eff.nexus_enabled() {
            np_selectors.push(pod_selector("ferrum-nexus"));
        }
    }
    // Data planes reach the control plane's gRPC port only, through the Bastion-owned
    // NetworkPolicy of `manifests/network-policies.yaml`: the chart admits every allowed peer
    // to the admin port as well, which would let a data plane call the admin API.
    let admin_jwt = if mode == "dp" {
        // Never the control plane's key, which authorizes configuration writes fleet-wide.
        dp_admin_jwt_ref(eff, &lay.secrets)
    } else if used.contains(EDGE_ADMIN_JWT) {
        edge_key_ref(eff, &lay.secrets, EDGE_ADMIN_JWT, "admin-jwt-secret")
    } else {
        None
    };
    if let Some((name, key)) = admin_jwt {
        admin["jwtSecret"] = json!({"existingSecret": {"name": name, "key": key}});
    }
    v["admin"] = admin;
    if mode == "cp" || mode == "dp" {
        let mut grpc = json!({});
        if let Some((name, key)) =
            edge_key_ref(eff, &lay.secrets, EDGE_CP_DP_JWT, "cp-dp-grpc-jwt-secret")
        {
            grpc["jwtSecret"] = json!({"existingSecret": {"name": name, "key": key}});
        }
        let tls = grpc_tls(eff);
        if tls.is_none() {
            grpc["allowPlaintext"] = json!(true);
        }
        v["grpc"] = grpc;
        if mode == "cp" {
            if let Some(g) = &tls {
                let server = g.server.as_ref().ok_or_else(|| {
                    BastionError::usage(
                        "BST-4112",
                        "grpcTls mode existing needs products.edge.grpcTls.kubernetesSecret (the control plane's server certificate Secret) on a Kubernetes control-plane target",
                    )
                })?;
                v["tls"]["cpGrpc"] = json!({"enabled": true, "secretName": server});
            }
        } else {
            let scheme = if tls.is_some() { "https" } else { "http" };
            // Same target: the in-cluster CP Service. A data-plane-only target reaches the VM
            // control planes (validation refuses any other topology, BST-3072).
            let urls = if t.runs_cp() {
                format!("{scheme}://{}.{ns}.svc:50051", grpc_service("ferrum-cp"))
            } else {
                crate::render::vm::cp_grpc_urls(eff).join(",")
            };
            if urls.is_empty() {
                return Err(BastionError::usage(
                    "BST-4113",
                    format!(
                        "data-plane target {} has no control plane to connect to",
                        t.name
                    ),
                )
                .with_hint("validate reports the topology (BST-3072)"));
            }
            v["dp"] = json!({"cpGrpcUrls": urls});
            if let Some(dp) = &edge.data_plane {
                if let Some(s) = dp.config_max_stale_seconds {
                    v["dp"]["configMaxStaleSeconds"] = json!(s.to_string());
                }
                if let Some(a) = &dp.config_stale_action {
                    v["dp"]["configStaleAction"] = json!(a);
                }
            }
            if let Some(g) = &tls {
                // Never the server Secret: the chart mounts the whole Secret into DP pods.
                let ca = g.dp_ca.as_ref().ok_or_else(|| {
                    BastionError::usage(
                        "BST-4112",
                        "data-plane pods need a CA-only gRPC trust Secret: set products.edge.grpcTls.caKubernetesSecret (key ca.crt, no private key)",
                    )
                })?;
                v["tls"]["dpGrpc"] = json!({"enabled": true, "secretName": ca, "caKey": "ca.crt", "clientCertKey": ""});
            }
        }
    }
    let mut pod_annotations = serde_json::Map::new();
    if (mode == "database" || mode == "cp")
        && let Some((_, db)) = eff.edge_database()
    {
        v["database"] = json!({"type": db.engine.as_str()});
        if let Some((name, key)) = edge_db_ref(eff, &lay.secrets) {
            v["database"]["existingSecret"] = json!({"name": name, "urlKey": key});
        }
        // Stable non-secret annotation so switching database ownership (referenced <-> managed)
        // rolls consuming pods after `ferrum-edge-db` is updated.
        pod_annotations.insert(
            "bastion.ferrumedge.com/db-ownership".into(),
            json!(match db.ownership {
                Ownership::Managed => "managed",
                Ownership::Referenced => "referenced",
            }),
        );
    }
    if mode == "file" {
        v["file"] = json!({"existingConfigMap": CONFIG_MAP, "inlineConfig": ""});
        if let Some(p) = &lay.config_file {
            let data = std::fs::read(p).map_err(|e| BastionError::io(p.display(), e))?;
            pod_annotations.insert(
                "bastion.ferrumedge.com/config-sha256".into(),
                json!(sha256_hex(&data)),
            );
        }
    }
    if !pod_annotations.is_empty() {
        v["podAnnotations"] = Value::Object(pod_annotations);
    }
    if mode != "cp"
        && let Some(s) = frontend_tls_secret(eff)
    {
        v["tls"]["frontend"] = json!({"enabled": true, "secretName": s});
    }
    let mut env = serde_json::Map::new();
    env.insert("FERRUM_LOG_LEVEL".into(), json!(edge.log_level()));
    if edge.http3() && mode != "cp" {
        env.insert("FERRUM_ENABLE_HTTP3".into(), json!("true"));
        // Edge advertises `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"`, and the chart derives that
        // variable from ports.proxyHttps while publishing service.httpsPort for TCP and UDP: the
        // two must be equal or, with the chart of Edge 1.0.1, clients dial a UDP port nothing
        // listens on (values profile gateway-http3). The non-root process binds 443 through the
        // namespaced safe sysctl.
        v["ports"]["proxyHttps"] = json!(HTTP3_PORT);
        v["service"]["httpsPort"] = json!(HTTP3_PORT);
        v["podSecurityContext"] = json!({"sysctls": [
            {"name": "net.ipv4.ip_unprivileged_port_start", "value": HTTP3_PORT.to_string()}
        ]});
    }
    if let Some(ips) = &edge.backend_allow_ips {
        env.insert("FERRUM_BACKEND_ALLOW_IPS".into(), json!(ips));
    }
    if !edge.jwt_audience().is_empty() {
        env.insert(
            "FERRUM_ADMIN_JWT_AUDIENCE".into(),
            json!(edge.jwt_audience()),
        );
    }
    if let Some(ro) = edge.admin.as_ref().and_then(|a| a.read_only) {
        env.insert("FERRUM_ADMIN_READ_ONLY".into(), json!(ro.to_string()));
    }
    for (key, val) in &edge.env {
        env.insert(key.clone(), json!(val));
    }
    v["env"] = Value::Object(env);
    let mut extra_env: Vec<Value> = Vec::new();
    if used.contains(EDGE_BASIC_AUTH_HMAC)
        && let Some((name, key)) = edge_key_ref(
            eff,
            &lay.secrets,
            EDGE_BASIC_AUTH_HMAC,
            "basic-auth-hmac-secret",
        )
    {
        extra_env.push(json!({"name": "FERRUM_BASIC_AUTH_HMAC_SECRET", "valueFrom": {"secretKeyRef": {"name": name, "key": key}}}));
    }
    // The vendored chart has no first-class value for the viewer key: deliver it through
    // extraEnv from the credentials Secret (only when declared; never generated by default).
    // Never to a data plane: it is the control plane's key, and a data plane's admin API stays
    // on loopback.
    if mode != "dp"
        && used.contains(EDGE_ADMIN_JWT_VIEWER)
        && let Some((name, key)) = edge_key_ref(
            eff,
            &lay.secrets,
            EDGE_ADMIN_JWT_VIEWER,
            "admin-jwt-viewer-secret",
        )
    {
        extra_env.push(json!({"name": "FERRUM_ADMIN_JWT_VIEWER_SECRET", "valueFrom": {"secretKeyRef": {"name": name, "key": key}}}));
    }
    if !extra_env.is_empty() {
        v["extraEnv"] = Value::Array(extra_env);
    }
    if let Some(p) = &prometheus {
        let mut m = json!({"enabled": true});
        if !p.allowed_cidrs.is_empty() {
            m["allowedCidrs"] = json!(p.allowed_cidrs.join(","));
        }
        if let Some((name, key)) = &metrics_bearer {
            m["bearerToken"] = json!({"existingSecret": {"name": name, "key": key}});
        }
        m["serviceMonitor"] = json!({"enabled": service_monitor});
        if service_monitor && let Some(secret) = &admin_tls {
            m["serviceMonitor"]["tlsConfig"] = json!({
                "ca": {"secret": {"name": secret, "key": "ca.crt"}},
                "serverName": format!("{}.{ns}.svc", admin_service(release)),
            });
        }
        m["alerts"] = json!({"enabled": p.alerts.unwrap_or(false)});
        m["dashboards"] = json!({"enabled": p.dashboards.unwrap_or(false)});
        v["metrics"] = m;
        diags.push(
            Diagnostic::warning("BST-4107", "the Edge NetworkPolicy admits the admin port only from Foundry/Nexus pods; for Prometheus scrapes add a NetworkPolicy of your own that admits your Prometheus pods to the admin port (networkPolicy.allowedNamespaceSelectors would also confine the Foundry/Nexus selectors to those namespaces)")
                .target(&t.name),
        );
    }
    v["networkPolicy"] = json!({"enabled": true, "allowedPodSelectors": np_selectors});
    Ok(v)
}

fn admin_url(eff: &Effective, t: &Target, ns: &str) -> (String, bool) {
    let r = admin_release(eff, t).unwrap_or("ferrum-edge");
    if admin_tls_secret(eff).is_some() {
        (format!("https://{}.{ns}.svc:9443", admin_service(r)), false)
    } else {
        (format!("http://{}.{ns}.svc:9000", admin_service(r)), true)
    }
}

fn foundry_values(ctx: &Context, t: &Target, lay: &Layout) -> Result<Value> {
    let eff = ctx.eff;
    let f = &eff.products.foundry;
    let img = ctx.product_image("foundry")?.mirrored(mirror(t).as_deref());
    let (url, insecure) = admin_url(eff, t, &lay.namespace);
    let creds = find_secret(&lay.secrets, "ferrum-foundry-credentials")
        .map(K8sSecret::effective_name)
        .unwrap_or_else(|| "ferrum-foundry-credentials".into());
    let mut v = json!({
        "image": {"repository": img.repository, "digest": img.digest, "pullSecrets": pull_secrets(t)},
        "replicaCount": f.replicas(),
        "edge": {
            "adminUrl": url,
            "allowInsecureHttp": insecure,
            "jwtAudience": eff.products.edge.jwt_audience(),
            "jwtNamespaces": eff.products.edge.namespace(),
        },
        "auth": {
            "mode": match f.auth_mode() { FoundryAuth::TrustedProxy => "trusted-proxy", FoundryAuth::Static => "static" },
            "allowInsecureStatic": f.auth_mode() == FoundryAuth::Static,
            "existingSecret": creds,
        },
        "commonLabels": k8s_labels(eff),
        "networkPolicy": client_network_policy("ferrum-foundry"),
    });
    if let Some(secret) = admin_tls_secret(eff) {
        v["edge"]["caSecret"] = json!({"name": secret, "key": "ca.crt"});
    }
    if let Some(o) = &f.oidc {
        let proxy = ctx
            .dependency_image("oauth2-proxy")?
            .mirrored(mirror(t).as_deref());
        let s = find_secret(&lay.secrets, "ferrum-foundry-oauth2-proxy")
            .map(K8sSecret::effective_name)
            .unwrap_or_else(|| "ferrum-foundry-oauth2-proxy".into());
        v["oauth2Proxy"] = json!({
            "enabled": true,
            "image": {"repository": proxy.repository, "digest": proxy.digest},
            "existingSecret": s,
            "issuerUrl": o.issuer_url,
            "redirectUrl": o.redirect_url.clone().unwrap_or_default(),
            "emailDomains": o.email_domains,
            "role": o.role(),
        });
        if let Some(c) = &o.role_claim {
            v["oauth2Proxy"]["roleClaim"] = json!(c);
        }
        // Foundry rejects a non-admin identity without X-Ferrum-Namespaces (ferrum-foundry@v1.0.0
        // docs/authentication.md:35,53): grant the Edge namespace Foundry manages unless the IdP
        // supplies the list.
        match &o.namespaces_claim {
            Some(c) => v["oauth2Proxy"]["namespacesClaim"] = json!(c),
            None => v["oauth2Proxy"]["namespaces"] = json!(eff.products.edge.namespace()),
        }
    }
    if let Some(r) = ctx.catalog.sizing("foundry", eff.products.edge.size()) {
        v["resources"] = r;
    }
    Ok(v)
}

/// `NEXUS_PUBLIC_URL` on Kubernetes: the stack's `publicUrl` (or `https://<hostname>`). The `local`
/// profile falls back to the loopback origin of Nexus's default port (`kubectl port-forward` to
/// 8787), which its defaults used to set; Compose derives its fallback from `compose.ports.nexus`.
/// Other profiles have no fallback: the chart refuses an empty `publicUrl`.
fn nexus_public_url(eff: &Effective) -> String {
    eff.products.nexus.public_url().unwrap_or_else(|| {
        if eff.profile == "local" {
            "http://127.0.0.1:8787".into()
        } else {
            String::new()
        }
    })
}

fn nexus_values(ctx: &Context, t: &Target, lay: &Layout) -> Result<Value> {
    let eff = ctx.eff;
    let n = &eff.products.nexus;
    let reference = ctx.nexus_image(false)?;
    let img = crate::catalog::ImageRef::parse(&reference).ok_or_else(|| {
        BastionError::missing(
            "BST-4011",
            format!("Nexus image '{reference}' is not digest-pinned (repository@sha256:...); Kubernetes targets need a registry image"),
        )
    })?;
    let img = img.mirrored(mirror(t).as_deref());
    let (url, insecure) = admin_url(eff, t, &lay.namespace);
    let creds = find_secret(&lay.secrets, "ferrum-nexus-credentials")
        .map(K8sSecret::effective_name)
        .unwrap_or_else(|| "ferrum-nexus-credentials".into());
    let (engine, storage) = eff
        .nexus_database()
        .map(|(_, d)| (d.engine, d.storage_size.clone()))
        .unwrap_or((DbEngine::Sqlite, None));
    let storage_class = t
        .kubernetes
        .as_ref()
        .and_then(|k| k.storage_class.clone())
        .unwrap_or_default();
    let mut v = json!({
        "image": {"repository": img.repository, "digest": img.digest, "pullSecrets": pull_secrets(t)},
        "edge": {
            "adminUrl": url,
            "allowInsecureHttp": insecure,
            "namespace": eff.products.edge.namespace(),
            "jwtAudience": eff.products.edge.jwt_audience(),
        },
        "publicUrl": nexus_public_url(eff),
        "database": {"driver": engine.as_str()},
        "persistence": {
            "enabled": engine == DbEngine::Sqlite,
            "size": storage.unwrap_or_else(|| "1Gi".into()),
            "storageClass": storage_class,
        },
        "existingSecret": creds,
        "allowPrivateUpstreams": n.allow_private_upstreams.unwrap_or(false),
        "commonLabels": k8s_labels(eff),
        "networkPolicy": client_network_policy("ferrum-nexus"),
    });
    if let Some(secret) = admin_tls_secret(eff) {
        v["edge"]["caSecret"] = json!({"name": secret, "key": "ca.crt"});
    }
    if engine != DbEngine::Sqlite {
        let db = find_secret(&lay.secrets, "ferrum-nexus-db")
            .map(K8sSecret::effective_name)
            .unwrap_or_else(|| "ferrum-nexus-db".into());
        v["database"]["existingSecret"] = json!(db);
        if let Some((_, db_cfg)) = eff.nexus_database() {
            v["podAnnotations"] = json!({
                "bastion.ferrumedge.com/db-ownership": match db_cfg.ownership {
                    Ownership::Managed => "managed",
                    Ownership::Referenced => "referenced",
                }
            });
        }
    }
    if let Some(s) = &n.smtp {
        v["smtp"] = json!({
            "host": s.host,
            "port": s.port.unwrap_or(587),
            "secure": s.secure.unwrap_or(false),
            "user": s.username.clone().unwrap_or_default(),
            "from": s.from,
        });
        if s.username.is_some() {
            v["smtp"]["passwordSecret"] = json!({"name": creds, "key": "smtp-password"});
        }
    }
    if let Some(r) = ctx.catalog.sizing("nexus", eff.products.edge.size()) {
        v["resources"] = r;
    }
    Ok(v)
}

fn postgres_values(ctx: &Context, t: &Target) -> Result<Value> {
    let eff = ctx.eff;
    let img = ctx
        .dependency_image("postgres")?
        .mirrored(mirror(t).as_deref());
    let mut dbs = Vec::new();
    let mut size: Option<String> = None;
    for (key, product) in secretplan::used_databases(eff) {
        if let Some(d) = eff.databases.get(&key)
            && d.ownership == Ownership::Managed
            && d.engine == DbEngine::Postgres
        {
            dbs.push(if product == "nexus" {
                "nexus"
            } else {
                "ferrum"
            });
            if size.is_none() {
                size = d.storage_size.clone();
            }
        }
    }
    dbs.sort();
    dbs.dedup();
    let storage_class = t
        .kubernetes
        .as_ref()
        .and_then(|k| k.storage_class.clone())
        .unwrap_or_default();
    Ok(json!({
        "image": {"repository": img.repository, "digest": img.digest},
        "existingSecret": "ferrum-postgres-credentials",
        "databases": dbs,
        "persistence": {"enabled": true, "size": size.unwrap_or_else(|| "2Gi".into()), "storageClass": storage_class},
        "commonLabels": k8s_labels(eff),
    }))
}

/// Managed evaluation PostgreSQL URL inside the cluster (contract 3.3a).
pub fn managed_db_url(namespace: &str, database: &str, password: &str) -> String {
    format!(
        "postgres://postgres:{}@{POSTGRES_RELEASE}.{namespace}.svc:5432/{database}?sslmode=disable",
        crate::util::percent_encode_userinfo(password)
    )
}

/// Validate generated values against the embedded chart's `values.schema.json` (merged
/// over the chart's `values.yaml` defaults).
pub fn validate_values(
    chart_prefix: &str,
    release: &str,
    overlay: &Value,
) -> Result<Vec<Diagnostic>> {
    let (Some(schema_text), Some(defaults_text)) = (
        embedded::text(&format!("{chart_prefix}/values.schema.json")),
        embedded::text(&format!("{chart_prefix}/values.yaml")),
    ) else {
        return Ok(Vec::new());
    };
    let schema: Value = serde_json::from_str(schema_text).map_err(|e| {
        BastionError::failure(
            "BST-4105",
            format!("{chart_prefix}/values.schema.json: {e}"),
        )
    })?;
    let mut merged = parse_yaml(defaults_text, &format!("{chart_prefix}/values.yaml"))?;
    if merged.is_null() {
        merged = json!({});
    }
    deep_merge(&mut merged, overlay, "", &|_| false);
    crate::schema::validate(
        &schema,
        &merged,
        "BST-4105",
        &format!("values/{release}.yaml"),
    )
}

fn external_secrets(ctx: &Context, lay: &Layout) -> Value {
    let eff = ctx.eff;
    let mut docs = Vec::new();
    for s in lay
        .secrets
        .iter()
        .filter(|s| s.mode == K8sSecretMode::External)
    {
        let mut data = Vec::new();
        let mut literals = serde_json::Map::new();
        let mut stores = Vec::new();
        for k in &s.keys {
            let r = match &k.source {
                KeySource::Secret(n) => eff.secrets.get(*n),
                KeySource::DatabaseUrl(db) => eff.databases.get(db).and_then(|d| d.url.as_ref()),
                KeySource::Literal(l) => {
                    literals.insert(k.key.to_string(), json!(l));
                    None
                }
                KeySource::ManagedDatabaseUrl { .. } => None,
            };
            if let Some(SecretRef::ExternalSecret(e)) = r {
                let kind = e.store_kind().to_string();
                stores.push((e.store_name.clone(), kind.clone()));
                let mut remote = json!({"key": e.remote_key});
                if let Some(p) = &e.property {
                    remote["property"] = json!(p);
                }
                data.push(json!({
                    "secretKey": k.key,
                    "remoteRef": remote,
                    "sourceRef": {"storeRef": {"name": e.store_name, "kind": kind}},
                }));
            }
        }
        stores.sort();
        stores.dedup();
        let mut target = json!({"name": s.name, "creationPolicy": "Owner"});
        if !literals.is_empty() {
            target["template"] = json!({"mergePolicy": "Merge", "data": literals});
        }
        let mut spec = json!({"refreshInterval": "1h", "target": target, "data": data});
        if stores.len() == 1 {
            spec["secretStoreRef"] = json!({"name": stores[0].0, "kind": stores[0].1});
            if let Some(items) = spec["data"].as_array_mut() {
                for i in items {
                    if let Some(o) = i.as_object_mut() {
                        o.remove("sourceRef");
                    }
                }
            }
        }
        docs.push(json!({
            "apiVersion": "external-secrets.io/v1",
            "kind": "ExternalSecret",
            "metadata": {"name": s.name, "namespace": lay.namespace, "labels": k8s_labels(eff)},
            "spec": spec,
        }));
    }
    Value::Array(docs)
}

fn certificates(ctx: &Context, t: &Target, lay: &Layout) -> Value {
    let eff = ctx.eff;
    let edge = &eff.products.edge;
    let mut docs = Vec::new();
    let mut cert = |name: &str, sans: Vec<String>, issuer: Option<&crate::model::IssuerRef>| {
        let (dns, ips): (Vec<String>, Vec<String>) = sans
            .into_iter()
            .partition(|s| s.parse::<std::net::IpAddr>().is_err());
        let issuer =
            issuer.map(|i| json!({"name": i.name, "kind": i.kind(), "group": "cert-manager.io"}));
        docs.push(json!({
            "apiVersion": "cert-manager.io/v1",
            "kind": "Certificate",
            "metadata": {"name": name, "namespace": lay.namespace, "labels": k8s_labels(eff)},
            "spec": {"secretName": name, "dnsNames": dns, "ipAddresses": ips, "issuerRef": issuer, "usages": ["server auth", "digital signature", "key encipherment"]},
        }));
    };
    if edge.admin_tls_mode() == TlsMode::CertManager && !admin_tls_releases(eff, t).is_empty() {
        let mut sans = Vec::new();
        for r in admin_tls_releases(eff, t) {
            for s in crate::tls::service_sans(&admin_service(r), &lay.namespace) {
                if !sans.contains(&s) {
                    sans.push(s);
                }
            }
        }
        let issuer = edge
            .admin
            .as_ref()
            .and_then(|a| a.tls.as_ref())
            .and_then(|t| t.issuer_ref.as_ref());
        cert(ADMIN_TLS_SECRET, sans, issuer);
    }
    if edge.mode() == EdgeMode::CpDp && edge.grpc_tls_mode() == TlsMode::CertManager && t.runs_cp()
    {
        let issuer = edge.grpc_tls.as_ref().and_then(|t| t.issuer_ref.as_ref());
        cert(
            GRPC_TLS_SECRET,
            crate::tls::service_sans(&grpc_service("ferrum-cp"), &lay.namespace),
            issuer,
        );
    }
    Value::Array(docs)
}

fn multi_doc(ctx: &Context, target: &str, docs: &Value) -> Result<String> {
    let mut out = ctx.header(target);
    if let Some(items) = docs.as_array() {
        for d in items {
            out.push_str("---\n");
            out.push_str(&crate::util::to_yaml(d)?);
        }
    }
    Ok(out)
}

/// Shell helpers supervising standalone mutating operations under the coordination Lease:
/// runs each mutation and renewal in its own bash job-control process group (`set -m`), bounds
/// `renew_lease` with a wall-clock timeout (immune to hung kubeconfig credential helpers), renews
/// the Lease every 60s while a mutation runs, and kills the entire process group (`-- -$pid`,
/// including orphaned grandchildren even after the wrapper exits) strictly before Lease expiry or
/// whenever renewal fails (`BST-5002`).
const LEASE_SUPERVISION_HELPERS: &str = r#"SLEEP_STEP=1
if sleep 0.1 2>/dev/null; then
  SLEEP_STEP=0.1
fi
ACTIVE_CHILD_PID=''
LEASE_EXPIRES_AT=0
kill_child_tree() {
  local pid=$1
  kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null || true
  if kill -0 -- "-$pid" 2>/dev/null || kill -0 "$pid" 2>/dev/null; then
    sleep 1
    kill -KILL -- "-$pid" 2>/dev/null || kill -KILL "$pid" 2>/dev/null || true
  fi
  wait "$pid" 2>/dev/null || true
}
run_with_timeout() {
  local limit=$1; shift
  local start now pid rc=0
  start=$(date +%s)
  set -m
  "$@" &
  pid=$!
  set +m
  _RWT_PID=$pid
  trap 'if [ -n "${_RWT_PID:-}" ]; then kill_child_tree "$_RWT_PID"; _RWT_PID=""; fi; exit 143' TERM INT
  while kill -0 "$pid" 2>/dev/null; do
    now=$(date +%s)
    if [ $((now - start)) -ge "$limit" ]; then
      kill_child_tree "$pid"
      _RWT_PID=''
      trap - TERM INT
      return 124
    fi
    sleep "$SLEEP_STEP"
  done
  wait "$pid" || rc=$?
  _RWT_PID=''
  trap - TERM INT
  return "$rc"
}
run_under_lease_bounded() {
  local op_limit=$1; shift
  local attempt_start op_deadline now remaining renew_budget pid rc=0 last_renew
  attempt_start=$(date +%s)
  op_deadline=$((attempt_start + op_limit))
  renew_budget=$((LEASE_DURATION_SECONDS / 4))
  [ "$renew_budget" -le "$LEASE_CALL_TIMEOUT" ] || renew_budget=$LEASE_CALL_TIMEOUT
  [ "$renew_budget" -ge 2 ] || renew_budget=2
  if ! run_with_timeout "$renew_budget" renew_lease; then
    refuse "Lease $NAMESPACE/$LEASE_NAME renewal failed or timed out before mutation (BST-5002)"
  fi
  LEASE_EXPIRES_AT=$((attempt_start + LEASE_DURATION_SECONDS))
  last_renew=$attempt_start
  set -m
  "$@" &
  pid=$!
  set +m
  ACTIVE_CHILD_PID=$pid
  while kill -0 "$pid" 2>/dev/null; do
    now=$(date +%s)
    if [ "$now" -ge "$op_deadline" ]; then
      kill_child_tree "$pid"
      ACTIVE_CHILD_PID=''
      refuse "mutation exceeded ${op_limit}s operation deadline under Lease $NAMESPACE/$LEASE_NAME (BST-5002)"
    fi
    remaining=$((LEASE_EXPIRES_AT - now))
    if [ "$remaining" -le 60 ]; then
      kill_child_tree "$pid"
      ACTIVE_CHILD_PID=''
      refuse "mutation aborted before Lease $NAMESPACE/$LEASE_NAME expired (BST-5002)"
    fi
    if [ $((now - last_renew)) -ge 60 ]; then
      attempt_start=$now
      renew_budget=$((remaining - 30))
      [ "$renew_budget" -le "$LEASE_CALL_TIMEOUT" ] || renew_budget=$LEASE_CALL_TIMEOUT
      if [ "$renew_budget" -le 0 ] || ! run_with_timeout "$renew_budget" renew_lease; then
        kill_child_tree "$pid"
        ACTIVE_CHILD_PID=''
        refuse "Lease $NAMESPACE/$LEASE_NAME lost or renewal timed out while mutation was running (BST-5002)"
      fi
      LEASE_EXPIRES_AT=$((attempt_start + LEASE_DURATION_SECONDS))
      last_renew=$attempt_start
    fi
    sleep "$SLEEP_STEP"
  done
  wait "$pid" || rc=$?
  ACTIVE_CHILD_PID=''
  return "$rc"
}
run_under_lease() {
  run_under_lease_bounded $((HELM_TIMEOUT_SECS + LEASE_CALL_TIMEOUT * 2 + 60)) "$@"
}
_lease_nonce() {
  local raw
  if [ -r /proc/sys/kernel/random/uuid ] && IFS= read -r raw </proc/sys/kernel/random/uuid; then
    raw=${raw//-/}
    printf '%s' "${raw:0:16}"
  elif command -v uuidgen >/dev/null 2>&1; then
    raw=$(uuidgen)
    raw=${raw//-/}
    printf '%s' "${raw:0:16}" | tr '[:upper:]' '[:lower:]'
  elif command -v openssl >/dev/null 2>&1; then
    openssl rand -hex 8
  elif command -v od >/dev/null 2>&1 && [ -r /dev/urandom ]; then
    raw=$(od -An -tx1 -N8 /dev/urandom)
    printf '%s' "${raw//[[:space:]]/}"
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c 'import secrets; print(secrets.token_hex(8))'
  else
    refuse "no random source available to construct unique Lease holder identity (BST-5002)"
  fi
}
parse_rfc3339_epoch() {
  local ts=$1 stripped
  [ -n "$ts" ] || return 1
  if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import sys, datetime; s = sys.argv[1].replace("Z", "+00:00"); print(int(datetime.datetime.fromisoformat(s).timestamp()))' "$ts" 2>/dev/null
  elif date -u -d "$ts" +%s >/dev/null 2>&1; then
    date -u -d "$ts" +%s
  else
    stripped=$(printf '%s' "$ts" | sed -E 's/\.[0-9]+Z$/Z/')
    date -j -u -f '%Y-%m-%dT%H:%M:%SZ' "$stripped" +%s 2>/dev/null
  fi
}
"#;

/// Shared Lease acquire/takeover/renew/release helpers for standalone `deploy.sh` and
/// `uninstall.sh`: bounds every API call with `run_with_timeout`, treats timed-out/uncertain
/// creates or takeovers as potentially committed so bounded cleanup runs on exit, and supports
/// conditional `resourceVersion` CAS takeover of expired owned Leases (matching the CLI).
fn lease_api_helpers(who: &str, labels_json: &str, is_deploy: bool) -> String {
    let nothing_verb = if is_deploy { "changed" } else { "removed" };
    let next_noun = if is_deploy { "change" } else { "removal" };
    let held_hint = if is_deploy {
        "wait for that run to finish, or run ferrum-bastion deploy --force-unlock if it crashed"
    } else {
        "wait for that run to finish"
    };
    let mut s = String::new();
    s.push_str(&format!(
        "_create_lease_api() {{\n  local now=$1 err_file=$2\n  kubectl create -f - >/dev/null 2>\"$err_file\" <<BASTION_LEASE_EOF\n{{\"apiVersion\":\"coordination.k8s.io/v1\",\"kind\":\"Lease\",\"metadata\":{{\"name\":\"$LEASE_NAME\",\"namespace\":\"$NAMESPACE\",\"labels\":{labels_json}}},\"spec\":{{\"holderIdentity\":\"$LEASE_HOLDER\",\"leaseDurationSeconds\":$LEASE_DURATION_SECONDS,\"acquireTime\":\"$now\",\"renewTime\":\"$now\"}}}}\nBASTION_LEASE_EOF\n}}\n_takeover_lease_api() {{\n  local rv=$1 now=$2 err_file=$3\n  kubectl replace -f - >/dev/null 2>\"$err_file\" <<BASTION_TAKEOVER_EOF\n{{\"apiVersion\":\"coordination.k8s.io/v1\",\"kind\":\"Lease\",\"metadata\":{{\"name\":\"$LEASE_NAME\",\"namespace\":\"$NAMESPACE\",\"resourceVersion\":\"$rv\",\"labels\":{labels_json}}},\"spec\":{{\"holderIdentity\":\"$LEASE_HOLDER\",\"leaseDurationSeconds\":$LEASE_DURATION_SECONDS,\"acquireTime\":\"$now\",\"renewTime\":\"$now\"}}}}\nBASTION_TAKEOVER_EOF\n}}\n_inspect_lease_api() {{\n  local out_file=$1\n  kubectl -n \"$NAMESPACE\" get lease \"$LEASE_NAME\" -o \"jsonpath={{.metadata.resourceVersion}}|$LABELS|{{.spec.holderIdentity}}|{{.spec.renewTime}}|{{.spec.leaseDurationSeconds}}\" >\"$out_file\"\n}}\nacquire_lease() {{\n  local now now_epoch err got rv labels holder renew dur renew_epoch rc=0\n  now=$(date -u +%Y-%m-%dT%H:%M:%S.000000Z)\n  now_epoch=$(date +%s)\n  LEASE_TMP_FILE=$(mktemp)\n  LEASE_HELD=1\n  run_with_timeout \"$LEASE_CALL_TIMEOUT\" _create_lease_api \"$now\" \"$LEASE_TMP_FILE\" || rc=$?\n  if [ \"$rc\" -eq 0 ]; then\n    rm -f \"$LEASE_TMP_FILE\"\n    LEASE_TMP_FILE=''\n    LEASE_EXPIRES_AT=$((now_epoch + LEASE_DURATION_SECONDS))\n    return 0\n  fi\n  if [ \"$rc\" -eq 124 ]; then\n    rm -f \"$LEASE_TMP_FILE\"\n    LEASE_TMP_FILE=''\n    refuse \"timed out acquiring Lease $NAMESPACE/$LEASE_NAME after ${{LEASE_CALL_TIMEOUT}}s (BST-5002)\"\n  fi\n  err=$(cat \"$LEASE_TMP_FILE\")\n  rm -f \"$LEASE_TMP_FILE\"\n  LEASE_TMP_FILE=''\n  if ! grep -q 'AlreadyExists' <<<\"$err\"; then\n    refuse \"$err\"\n  fi\n  LEASE_HELD=0\n  LEASE_TMP_FILE=$(mktemp)\n  rc=0\n  run_with_timeout \"$LEASE_CALL_TIMEOUT\" _inspect_lease_api \"$LEASE_TMP_FILE\" || rc=$?\n  if [ \"$rc\" -eq 124 ]; then\n    rm -f \"$LEASE_TMP_FILE\"\n    LEASE_TMP_FILE=''\n    refuse \"timed out inspecting existing Lease $NAMESPACE/$LEASE_NAME after ${{LEASE_CALL_TIMEOUT}}s (BST-5002)\"\n  fi\n  if [ \"$rc\" -ne 0 ]; then\n    rm -f \"$LEASE_TMP_FILE\"\n    LEASE_TMP_FILE=''\n    refuse \"could not inspect existing Lease $NAMESPACE/$LEASE_NAME (BST-5002)\"\n  fi\n  got=$(cat \"$LEASE_TMP_FILE\")\n  rm -f \"$LEASE_TMP_FILE\"\n  LEASE_TMP_FILE=''\n  IFS='|' read -r rv labels holder renew dur <<<\"$got\"\n  if [ \"$labels\" != \"$OWNER\" ]; then\n    refuse \"Lease $NAMESPACE/$LEASE_NAME exists and was not created by Bastion for {who} (BST-5308): nothing was {nothing_verb}\"\n  fi\n  if [ -n \"$rv\" ] && [[ \"$dur\" =~ ^[0-9]+$ ]] && [ \"$dur\" -gt 0 ] && renew_epoch=$(parse_rfc3339_epoch \"$renew\"); then\n    now_epoch=$(date +%s)\n    if [ \"$now_epoch\" -ge $((renew_epoch + dur)) ]; then\n      now=$(date -u +%Y-%m-%dT%H:%M:%S.000000Z)\n      LEASE_TMP_FILE=$(mktemp)\n      rc=0\n      LEASE_HELD=1\n      run_with_timeout \"$LEASE_CALL_TIMEOUT\" _takeover_lease_api \"$rv\" \"$now\" \"$LEASE_TMP_FILE\" || rc=$?\n      if [ \"$rc\" -eq 0 ]; then\n        rm -f \"$LEASE_TMP_FILE\"\n        LEASE_TMP_FILE=''\n        LEASE_EXPIRES_AT=$((now_epoch + LEASE_DURATION_SECONDS))\n        return 0\n      fi\n      if [ \"$rc\" -eq 124 ]; then\n        rm -f \"$LEASE_TMP_FILE\"\n        LEASE_TMP_FILE=''\n        refuse \"timed out taking over expired Lease $NAMESPACE/$LEASE_NAME after ${{LEASE_CALL_TIMEOUT}}s (BST-5002)\"\n      fi\n      err=$(cat \"$LEASE_TMP_FILE\")\n      rm -f \"$LEASE_TMP_FILE\"\n      LEASE_TMP_FILE=''\n      if grep -q 'Conflict' <<<\"$err\"; then\n        LEASE_HELD=0\n      fi\n      refuse \"Lease $NAMESPACE/$LEASE_NAME expired takeover failed (another run may have taken it; BST-5002): $err\"\n    fi\n  fi\n  refuse \"Lease $NAMESPACE/$LEASE_NAME is held by '${{holder:-unknown}}' (renewTime=${{renew:-unknown}}; BST-5002): {held_hint}\"\n}}\n"
    ));
    s.push_str(&format!(
        "renew_lease() {{\n  local now got rv labels holder acq err\n  got=$(kubectl -n \"$NAMESPACE\" get lease \"$LEASE_NAME\" --ignore-not-found -o \"jsonpath={{.metadata.resourceVersion}}|$LABELS|{{.spec.holderIdentity}}|{{.spec.acquireTime}}\")\n  [ -n \"$got\" ] || refuse \"Lease $NAMESPACE/$LEASE_NAME lost (it no longer exists; BST-5002): stopping before the next {next_noun}\"\n  IFS='|' read -r rv labels holder acq <<<\"$got\"\n  if [ \"$labels\" != \"$OWNER\" ]; then\n    refuse \"Lease $NAMESPACE/$LEASE_NAME exists and was not created by Bastion for {who} (BST-5308): stopping before the next {next_noun}\"\n  fi\n  if [ \"$holder\" != \"$LEASE_HOLDER\" ]; then\n    refuse \"Lease $NAMESPACE/$LEASE_NAME lost (now held by '${{holder:-unknown}}'; BST-5002): stopping before the next {next_noun}\"\n  fi\n  now=$(date -u +%Y-%m-%dT%H:%M:%S.000000Z)\n  if ! err=$(kubectl replace -f - 2>&1 >/dev/null <<BASTION_RENEW_EOF\n{{\"apiVersion\":\"coordination.k8s.io/v1\",\"kind\":\"Lease\",\"metadata\":{{\"name\":\"$LEASE_NAME\",\"namespace\":\"$NAMESPACE\",\"resourceVersion\":\"$rv\",\"labels\":{labels_json}}},\"spec\":{{\"holderIdentity\":\"$LEASE_HOLDER\",\"leaseDurationSeconds\":$LEASE_DURATION_SECONDS,\"acquireTime\":\"${{acq:-$now}}\",\"renewTime\":\"$now\"}}}}\nBASTION_RENEW_EOF\n  ); then\n    refuse \"Lease $NAMESPACE/$LEASE_NAME lost during renewal (BST-5002): $err\"\n  fi\n}}\n"
    ));
    s.push_str("_release_lease_api() {\n  local got rv labels holder path\n  got=$(kubectl -n \"$NAMESPACE\" get lease \"$LEASE_NAME\" --ignore-not-found -o \"jsonpath={.metadata.resourceVersion}|$LABELS|{.spec.holderIdentity}\") || return 0\n  [ -n \"$got\" ] || return 0\n  IFS='|' read -r rv labels holder <<<\"$got\"\n  [ \"$labels\" = \"$OWNER\" ] || return 0\n  [ \"$holder\" = \"$LEASE_HOLDER\" ] || return 0\n  path=\"/apis/coordination.k8s.io/v1/namespaces/${NAMESPACE}/leases/${LEASE_NAME}\"\n  kubectl delete --raw \"$path\" -f - >/dev/null 2>&1 <<BASTION_REL_EOF || true\n{\"apiVersion\":\"v1\",\"kind\":\"DeleteOptions\",\"preconditions\":{\"resourceVersion\":\"$rv\"}}\nBASTION_REL_EOF\n}\nrelease_lease() {\n  if [ -n \"${ACTIVE_CHILD_PID:-}\" ]; then\n    kill_child_tree \"$ACTIVE_CHILD_PID\"\n    ACTIVE_CHILD_PID=''\n  fi\n  if [ -n \"${LEASE_TMP_FILE:-}\" ]; then\n    rm -f \"$LEASE_TMP_FILE\"\n    LEASE_TMP_FILE=''\n  fi\n  [ \"$LEASE_HELD\" = \"1\" ] || return 0\n  LEASE_HELD=0\n  run_with_timeout \"$LEASE_CALL_TIMEOUT\" _release_lease_api || true\n}\n");
    s
}

/// The shell helpers of `deploy.sh` that keep it from taking over objects this stack environment
/// does not own, as `ferrum-bastion deploy` refuses them: coordination Lease (BST-5002/5308),
/// namespace target binding (BST-5210), Helm releases (BST-5302), the Edge resources ConfigMap
/// (BST-5304), ExternalSecrets and Certificates (BST-5305) and the Secrets their controllers write
/// (BST-5306). `controlled`: emit `check_owned` (ExternalSecrets and Certificates).
fn ownership_helpers(
    ctx: &Context,
    target_name: &str,
    release_count: usize,
    controlled: bool,
    has_config_dir: bool,
) -> String {
    let who = format!("{}/{}", ctx.stack(), ctx.env());
    let lease = crate::exec::lease_name(ctx.stack(), ctx.env());
    let labels_json = super::k8s_labels(ctx.eff).to_string();
    let mut s = String::new();
    s.push_str("\n# Objects of the same name are never taken over (as `ferrum-bastion deploy` refuses them,\n# BST-5002, BST-5210, and BST-5302 to BST-5308): this script coordinates on the stack\n# environment's deployment Lease, binds the namespace via ConfigMap ferrum-bastion-target, and\n# verifies ownership before every mutation.\n");
    s.push_str(&format!("OWNER={}\n", sq(&format!("{who}/managed"))));
    s.push_str(&format!("TARGET_NAME={}\n", sq(target_name)));
    s.push_str(&format!("TARGET_BINDING_CM={}\n", sq(TARGET_BINDING_CM)));
    s.push_str(&format!("LEASE_NAME={}\n", sq(&lease)));
    s.push_str("LEASE_HELD=0\n");
    s.push_str(&format!("RELEASE_COUNT={}\n", release_count.max(1)));
    s.push_str(&format!(
        "RELEASE_LABELS={}\n",
        sq(&super::owner_selector(ctx.eff))
    ));
    s.push_str("LABELS='{.metadata.labels.bastion\\.ferrumedge\\.com/stack}/{.metadata.labels.bastion\\.ferrumedge\\.com/environment}/{.metadata.labels.bastion\\.ferrumedge\\.com/ownership}'\n");
    s.push_str("refuse() { echo \"$*\" >&2; exit 1; }\n");
    s.push_str("parse_duration_secs() {\n  local raw=$1 rem=$1 total=0 num unit\n  while [ -n \"$rem\" ]; do\n    if [[ \"$rem\" =~ ^([0-9]+)(h|m|s)(.*)$ ]]; then\n      num=${BASH_REMATCH[1]}\n      unit=${BASH_REMATCH[2]}\n      rem=${BASH_REMATCH[3]}\n      case \"$unit\" in\n        h) total=$((total + num * 3600)) ;;\n        m) total=$((total + num * 60)) ;;\n        s) total=$((total + num)) ;;\n      esac\n    else\n      refuse \"invalid HELM_TIMEOUT '$raw': expected Go duration such as 10m, 300s, or 1h30m\"\n    fi\n  done\n  [ \"$total\" -gt 0 ] || refuse \"invalid HELM_TIMEOUT '$raw': duration must be positive\"\n  printf '%s\\n' \"$total\"\n}\n");
    s.push_str("HELM_TIMEOUT_SECS=$(parse_duration_secs \"$HELM_TIMEOUT\")\nKUBECTL_TIMEOUT_SECS=$(parse_duration_secs \"$KUBECTL_TIMEOUT\")\nLEASE_DURATION_SECONDS=$(( HELM_TIMEOUT_SECS * (RELEASE_COUNT + 2) ))\n[ \"$LEASE_DURATION_SECONDS\" -ge 600 ] || LEASE_DURATION_SECONDS=600\nLEASE_CALL_TIMEOUT=$((KUBECTL_TIMEOUT_SECS + 2))\n[ \"$LEASE_CALL_TIMEOUT\" -le 60 ] || LEASE_CALL_TIMEOUT=60\n[ \"$LEASE_CALL_TIMEOUT\" -ge 2 ] || LEASE_CALL_TIMEOUT=2\nLEASE_TMP_FILE=''\n");
    s.push_str(LEASE_SUPERVISION_HELPERS);
    s.push_str("LEASE_HOLDER=\"standalone-${TARGET_NAME}-$(date -u +%Y%m%dT%H%M%SZ)-$$-$(_lease_nonce)\"\n");
    s.push_str(&lease_api_helpers(&who, &labels_json, true));
    s.push_str("TARGET_BINDING_FILE=''\n");
    if has_config_dir {
        s.push_str("CONFIG_DIR=''\ncleanup() {\n  release_lease\n  [ -n \"$TARGET_BINDING_FILE\" ] && rm -f \"$TARGET_BINDING_FILE\"\n  [ -n \"$CONFIG_DIR\" ] && rm -rf \"$CONFIG_DIR\"\n}\ntrap cleanup EXIT\n");
        // One copy of the resources document feeds both the ConfigMap and the Edge pods'
        // config-sha256 annotation (issue #15): the rendered annotation is the digest at render
        // time, and Edge reads the file only at start or on SIGHUP, so a document changed since
        // render must still roll the pods. Taken before anything changes.
        s.push_str(CONFIG_SNAPSHOT);
    } else {
        s.push_str("cleanup() {\n  release_lease\n  [ -n \"$TARGET_BINDING_FILE\" ] && rm -f \"$TARGET_BINDING_FILE\"\n}\ntrap cleanup EXIT\n");
    }
    s.push_str("list_legacy_crd() {\n  local kind=$1 out err_file err_msg rc=0\n  err_file=$(mktemp)\n  out=$(kubectl -n \"$NAMESPACE\" get \"$kind\" -l \"$RELEASE_LABELS\" -o name 2>\"$err_file\") || rc=$?\n  if [ \"$rc\" -ne 0 ]; then\n    if grep -qiE \"the server doesn't have a resource type|no matches for kind|could not find the requested resource\" \"$err_file\"; then\n      rm -f \"$err_file\"\n      return 0\n    fi\n    err_msg=$(cat \"$err_file\")\n    rm -f \"$err_file\"\n    refuse \"could not inspect legacy $kind objects in namespace $NAMESPACE (BST-5304): $err_msg\"\n  fi\n  rm -f \"$err_file\"\n  printf '%s' \"$out\"\n}\n");
    s.push_str(&format!(
        "# check_target_binding [adopt|present]: refuse a namespace bound to another target (BST-5210)\n# or a foreign {TARGET_BINDING_CM} ConfigMap (BST-5304). With adopt, fail closed on an unbound\n# legacy namespace holding any owned release, ConfigMap, Secret, PVC, ExternalSecret, or\n# Certificate unless BASTION_ADOPT_TARGET_BINDING=1. With present, require the binding ConfigMap to exist.\ncheck_target_binding() {{\n  local mode=${{1:-}} got labels bound existing_rel existing_obj existing_es existing_cert\n  got=$(kubectl -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" --ignore-not-found -o \"jsonpath={{.metadata.name}}|$LABELS|{{.data.target}}\")\n  if [ -n \"$got\" ]; then\n    IFS='|' read -r _ labels bound <<<\"$got\"\n    if [ \"$labels\" != \"$OWNER\" ]; then\n      refuse \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM exists and was not created by Bastion for {who} (BST-5304): remove or rename it, or deploy to another namespace\"\n    fi\n    if [ \"$bound\" != \"$TARGET_NAME\" ]; then\n      refuse \"namespace $NAMESPACE is already bound to target '${{bound:-<unreadable>}}' for {who}, not '$TARGET_NAME' (BST-5210): refusing to mutate another target's workloads\"\n    fi\n    return 0\n  fi\n  if [ \"$mode\" = \"present\" ]; then\n    refuse \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM was not created or could not be read back (BST-5210)\"\n  fi\n  if [ \"$mode\" = \"adopt\" ] && [ \"${{BASTION_ADOPT_TARGET_BINDING:-0}}\" != \"1\" ]; then\n    existing_rel=$(helm list --namespace \"$NAMESPACE\" --deployed --failed --pending --uninstalling --uninstalled --selector \"$RELEASE_LABELS\" -q)\n    existing_obj=$(kubectl -n \"$NAMESPACE\" get configmap,secret,pvc -l \"$RELEASE_LABELS\" -o name)\n    existing_es=$(list_legacy_crd externalsecret.external-secrets.io)\n    existing_cert=$(list_legacy_crd certificate.cert-manager.io)\n    if [ -n \"$existing_rel\" ] || [ -n \"$existing_obj\" ] || [ -n \"$existing_es\" ] || [ -n \"$existing_cert\" ]; then\n      refuse \"namespace $NAMESPACE holds legacy untargeted Bastion resources for {who} without ConfigMap $TARGET_BINDING_CM (BST-5210): verify namespace ownership and re-run with BASTION_ADOPT_TARGET_BINDING=1, or deploy to another namespace\"\n    fi\n  fi\n}}\n"
    ));
    // FOUND (whether the object exists) is read only by check_owned.
    let found = |line: &str| {
        if controlled {
            line.to_string()
        } else {
            String::new()
        }
    };
    s.push_str(&format!("# check_object KIND RESOURCE NAME CODE [present]: refuse an object without the ownership labels\n# (with present, also one that does not exist){}.\n", if controlled { "; FOUND is set when it exists" } else { "" }));
    s.push_str("check_object() {\n");
    s.push_str("  local kind=$1 resource=$2 name=$3 code=$4 present=${5:-} got\n");
    s.push_str(&found("  FOUND=''\n"));
    s.push_str("  got=$(kubectl -n \"$NAMESPACE\" get \"$resource\" \"$name\" --ignore-not-found -o \"jsonpath={.metadata.name}|$LABELS\")\n");
    s.push_str("  if [ -n \"$got\" ]; then\n");
    s.push_str(&format!("    if [ \"${{got#*|}}\" != \"$OWNER\" ]; then\n      refuse \"$kind $NAMESPACE/$name exists and was not created by Bastion for {who} ($code): remove or rename it, or deploy to another namespace\"\n    fi\n"));
    s.push_str(&found("    FOUND=1\n"));
    s.push_str("  elif [ -n \"$present\" ]; then\n    refuse \"$kind $NAMESPACE/$name was not created\"\n  fi\n");
    s.push_str("}\n");
    s.push_str("# check_release NAME FILTER: refuse a Helm release NAME, in any state `helm list` shows, without\n# the ownership labels (`helm upgrade --install` would take it over). A listing that fails stops\n# the script.\n");
    s.push_str("check_release() {\n");
    s.push_str("  local name=$1 filter=$2 all owned\n");
    s.push_str("  all=$(helm list --namespace \"$NAMESPACE\" --deployed --failed --pending --uninstalling --uninstalled --filter \"$filter\" -q)\n");
    s.push_str("  if ! grep -qxF -- \"$name\" <<<\"$all\"; then\n    return 0\n  fi\n");
    s.push_str("  owned=$(helm list --namespace \"$NAMESPACE\" --deployed --failed --pending --uninstalling --uninstalled --filter \"$filter\" --selector \"$RELEASE_LABELS\" -q)\n");
    s.push_str("  if grep -qxF -- \"$name\" <<<\"$owned\"; then\n    return 0\n  fi\n");
    s.push_str(&format!("  refuse \"Helm release $NAMESPACE/$name exists and was not created by Bastion for {who} (it lacks the release labels $RELEASE_LABELS; BST-5302): uninstall or rename that release, or deploy this target to another namespace\"\n"));
    s.push_str("}\n");
    s.push_str("# helm_force_conflicts NAME: HELM_FORCE=1 when Helm last applied release NAME server-side (Helm 4\n# reports applyMethod ssa). Its upgrade then passes --force-conflicts so the rendered values win\n# over fields another manager took over (for example .spec.replicas after `kubectl scale`), as\n# Helm 3's three-way merge does. Helm 3, client-side releases and a release not installed yet\n# get no flag: Helm 3 does not know it and Helm 4 rejects it for a client-side release. Read as\n# YAML, where the top-level key is the only unindented `applyMethod:` line (labels and\n# annotations are nested). Bounded by LEASE_CALL_TIMEOUT; a timeout stops the script, any other\n# read failure is retried, then stops it.\n");
    s.push_str("helm_force_conflicts() {\n");
    s.push_str("  local meta attempt rc\n");
    s.push_str("  HELM_FORCE=''\n");
    s.push_str("  for attempt in 1 2 3; do\n");
    s.push_str("    rc=0\n");
    s.push_str("    meta=$(run_with_timeout \"$LEASE_CALL_TIMEOUT\" helm get metadata \"$1\" --namespace \"$NAMESPACE\" --output yaml 2>&1) || rc=$?\n");
    s.push_str("    if [ \"$rc\" -eq 0 ]; then\n      if grep -Eqx \"applyMethod: *['\\\"]?ssa['\\\"]?\" <<<\"$meta\"; then\n        HELM_FORCE=1\n      fi\n      return 0\n    fi\n");
    s.push_str("    [ \"$rc\" -ne 124 ] || refuse \"timed out after ${LEASE_CALL_TIMEOUT}s reading the Helm metadata of release $NAMESPACE/$1 (BST-6004)\"\n");
    s.push_str("    if grep -qE 'release: not found|unknown command' <<<\"$meta\"; then\n      return 0\n    fi\n");
    s.push_str("    [ \"$attempt\" = 3 ] || sleep \"$attempt\"\n");
    s.push_str("  done\n");
    s.push_str(
        "  refuse \"cannot read the Helm metadata of release $NAMESPACE/$1 (BST-6004): $meta\"\n",
    );
    s.push_str("}\n");
    if controlled {
        s.push_str("# check_owned KIND RESOURCE NAME SECRET [present]: refuse an ExternalSecret or Certificate, or the\n# Secret its controller writes, that Bastion does not own: the Secret must be absent, carry the\n# labels, or have been written by that controller for this stack environment's object.\n");
        s.push_str("check_owned() {\n");
        s.push_str("  local kind=$1 resource=$2 name=$3 secret=$4 present=${5:-} origin slabels owners cert\n");
        s.push_str("  check_object \"$kind\" \"$resource\" \"$name\" BST-5305 \"$present\"\n");
        s.push_str("  origin=$(kubectl -n \"$NAMESPACE\" get secret \"$secret\" --ignore-not-found -o \"jsonpath={.metadata.name}|$LABELS|{.metadata.ownerReferences[?(@.kind==\\\"ExternalSecret\\\")].name}|{.metadata.annotations.cert-manager\\.io/certificate-name}\")\n");
        s.push_str("  if [ -z \"$origin\" ]; then\n    return 0\n  fi\n");
        s.push_str("  IFS='|' read -r _ slabels owners cert <<<\"$origin\"\n");
        s.push_str("  if [ \"$slabels\" = \"$OWNER\" ]; then\n    return 0\n  fi\n");
        s.push_str("  if [ -n \"$FOUND\" ]; then\n");
        s.push_str("    if [ \"$kind\" = ExternalSecret ] && [[ \" $owners \" == *\" $name \"* ]]; then\n      return 0\n    fi\n");
        s.push_str("    if [ \"$kind\" = Certificate ] && [ \"$cert\" = \"$name\" ]; then\n      return 0\n    fi\n");
        s.push_str("  fi\n");
        s.push_str(&format!("  refuse \"Secret $NAMESPACE/$secret, which $kind $NAMESPACE/$name writes, exists and was neither created by Bastion for {who} nor written for that $kind (BST-5306): remove or rename it, or deploy to another namespace\"\n"));
        s.push_str("}\n");
    }
    s.push_str("# create_absent FILE: create the objects of FILE that do not exist yet; an existing one is\n# left as it is (AlreadyExists), any other error stops the script.\n");
    s.push_str("create_absent() {\n  local err\n  if ! err=$(kubectl create -f \"$1\" 2>&1 >/dev/null); then\n    if grep -qv 'AlreadyExists' <<<\"$err\"; then\n      refuse \"$err\"\n    fi\n  fi\n}\n");
    s
}

/// The `check_owned` calls of `deploy.sh` for `objects` (see [`ownership_helpers`]).
fn check_calls(objects: &[RenderedObject], present: bool) -> String {
    let mut s = String::new();
    for o in objects {
        let Some(secret) = &o.produces else {
            // An object no controller writes a Secret for (the NetworkPolicy): its labels only.
            s.push_str(&format!(
                "check_object {} {} {} BST-5305{}\n",
                o.kind,
                sq(&o.resource),
                sq(&o.name),
                if present { " present" } else { "" }
            ));
            continue;
        };
        s.push_str(&format!(
            "check_owned {} {} {} {}{}\n",
            o.kind,
            sq(&o.resource),
            sq(&o.name),
            sq(secret),
            if present { " present" } else { "" }
        ));
    }
    s
}

/// The `check_release` call of `deploy.sh` for release `name` (see [`ownership_helpers`]), with
/// the exact-name filter the CLI lists it with.
fn check_release_call(name: &str) -> String {
    format!(
        "check_release {} {}\n",
        sq(name),
        sq(&crate::exec::exact_filter(&[name]))
    )
}

/// `deploy.sh` check for the Edge resources ConfigMap (BST-5304, see [`ownership_helpers`]).
fn check_config_map_call(present: bool) -> String {
    format!(
        "check_object ConfigMap configmap {CONFIG_MAP} BST-5304{}\n",
        if present { " present" } else { "" }
    )
}

/// Shared preamble for standalone Kubernetes `deploy.sh` and `uninstall.sh`:
/// every stack-derived value is assigned as a shell-quoted literal outside double quotes
/// (never inside `${VAR:-word}`, which would expand command substitutions or retain literal
/// quotes), and Helm cluster/namespace/driver env overrides are stripped to match the CLI runner.
fn script_context_and_env(lay: &Layout) -> (String, String) {
    let kc = lay
        .kubeconfig
        .as_ref()
        .map(|k| format!(" --kubeconfig {}", sq(k)))
        .unwrap_or_default();
    let mut s = String::new();
    s.push_str(&format!(
        "CONTEXT=\"${{KUBE_CONTEXT:-}}\"\n[ -n \"$CONTEXT\" ] || CONTEXT={}\nNAMESPACE={}\nHELM_TIMEOUT=\"${{HELM_TIMEOUT:-10m}}\"\nKUBECTL_TIMEOUT=\"${{KUBECTL_TIMEOUT:-30s}}\"\n",
        sq(&lay.context),
        sq(&lay.namespace)
    ));
    (s, kc)
}

/// `deploy.sh`: copies `FERRUM_EDGE_CONFIG_FILE` once into `CONFIG_DIR` and sets
/// `EDGE_CONFIG_SHA256` to its digest (the value `edge_values` renders as the
/// `bastion.ferrumedge.com/config-sha256` pod annotation), before any change.
const CONFIG_SNAPSHOT: &str = "# One copy of FERRUM_EDGE_CONFIG_FILE feeds the resources ConfigMap and the Edge pods'\n# config-sha256 annotation, so a document changed since render still rolls the Edge pods.\nconfig_sha256() {\n  local d\n  if command -v sha256sum >/dev/null 2>&1; then\n    d=$(sha256sum <\"$1\") || return 1\n  elif command -v shasum >/dev/null 2>&1; then\n    d=$(shasum -a 256 <\"$1\") || return 1\n  else\n    refuse \"sha256sum or shasum is required to hash FERRUM_EDGE_CONFIG_FILE\"\n  fi\n  d=${d%% *}\n  [[ \"$d\" =~ ^[0-9a-f]{64}$ ]] || refuse \"could not hash FERRUM_EDGE_CONFIG_FILE\"\n  printf '%s' \"$d\"\n}\nCONFIG_DIR=$(mktemp -d)\ncp -- \"$FERRUM_EDGE_CONFIG_FILE\" \"$CONFIG_DIR/config.yaml\"\nEDGE_CONFIG_SHA256=$(config_sha256 \"$CONFIG_DIR/config.yaml\")\n";

/// The Helm value path of the Edge pods' config-sha256 annotation, escaped for `--set-string`.
const CONFIG_SHA256_VALUE: &str = "podAnnotations.bastion\\.ferrumedge\\.com/config-sha256";

fn deploy_script(
    ctx: &Context,
    t: &Target,
    lay: &Layout,
    controlled: &[(String, Vec<RenderedObject>)],
) -> String {
    let mut s = String::from("#!/usr/bin/env bash\n");
    s.push_str(&ctx.header(&t.name));
    s.push_str("# Applies this directory WITHOUT Bastion. Create the Secrets listed in README.md first.\nset -euo pipefail\ncd \"$(dirname \"$0\")\"\n\n");
    // Every stack-derived value is a shell-quoted literal: the context is free text, and the
    // default of `${KUBE_CONTEXT:-word}` would be expanded (command substitution included).
    let (preamble, kc) = script_context_and_env(lay);
    s.push_str(&preamble);
    if lay.config_file.is_some() {
        s.push_str("# Edge file-mode resources (gateway configuration owned by you or GitForgeOps).\n: \"${FERRUM_EDGE_CONFIG_FILE:?set FERRUM_EDGE_CONFIG_FILE to the resources document}\"\n");
    }
    s.push_str("# Match the CLI runner: drop Helm cluster, namespace and driver overrides so helm targets the\n# same cluster, namespace and release storage as kubectl.\nunset HELM_NAMESPACE HELM_DRIVER HELM_DRIVER_SQL_CONNECTION_STRING\nfor _v in \"${!HELM_KUBE@}\"; do\n  unset \"$_v\"\ndone\nunset _v\n");
    s.push_str(&format!("kubectl() {{ command kubectl --context \"$CONTEXT\" --request-timeout=\"$KUBECTL_TIMEOUT\"{kc} \"$@\"; }}\nhelm() {{ command helm --kube-context \"$CONTEXT\"{kc} \"$@\"; }}\n\n"));
    s.push_str("# Server-side apply only: client-side apply copies objects into an annotation.\napply() { kubectl apply --server-side --field-manager=ferrum-bastion --force-conflicts \"$@\"; }\n");
    let owner = super::owner_selector(ctx.eff);
    if lay.create_namespace {
        s.push_str(&format!(
            "# Never take over a namespace this stack environment did not create.\nowner=$(kubectl get namespace \"$NAMESPACE\" --ignore-not-found -o 'jsonpath={{.metadata.labels.bastion\\.ferrumedge\\.com/stack}}/{{.metadata.labels.bastion\\.ferrumedge\\.com/environment}}/{{.metadata.labels.bastion\\.ferrumedge\\.com/ownership}}')\nif [ -n \"$owner\" ] && [ \"$owner\" != {} ]; then\n  echo \"namespace $NAMESPACE exists and was not created for {}/{}; set kubernetes.createNamespace: false\" >&2\n  exit 1\nfi\n",
            sq(&format!("{}/{}/managed", ctx.stack(), ctx.env())),
            ctx.stack(),
            ctx.env()
        ));
    }
    s.push_str(&ownership_helpers(
        ctx,
        &t.name,
        lay.releases.len(),
        !controlled.is_empty(),
        lay.config_file.is_some(),
    ));
    if lay.create_namespace {
        let who = format!("{}/{}", ctx.stack(), ctx.env());
        let mut ns_labels = super::k8s_labels(ctx.eff);
        for (k, v) in [
            ("pod-security.kubernetes.io/enforce", "restricted"),
            ("pod-security.kubernetes.io/enforce-version", "latest"),
            ("pod-security.kubernetes.io/warn", "restricted"),
            ("pod-security.kubernetes.io/audit", "restricted"),
        ] {
            ns_labels[k] = json!(v);
        }
        let ns_labels_json = ns_labels.to_string();
        s.push_str(&format!(
            "# Create an absent namespace with `kubectl create` (never mutating an existing namespace\n# before Lease acquisition) and re-check labels on AlreadyExists to prevent concurrent takeover.\nensure_namespace_exists() {{\n  local got err\n  got=$(kubectl get namespace \"$NAMESPACE\" --ignore-not-found -o \"jsonpath={{.metadata.name}}|$LABELS\")\n  if [ -z \"$got\" ]; then\n    if err=$(kubectl create -f 'manifests/namespace.yaml' 2>&1 >/dev/null); then\n      return 0\n    fi\n    if grep -qv 'AlreadyExists' <<<\"$err\"; then\n      refuse \"$err\"\n    fi\n    got=$(kubectl get namespace \"$NAMESPACE\" -o \"jsonpath={{.metadata.name}}|$LABELS\")\n  fi\n  if [ \"${{got#*|}}\" != \"$OWNER\" ]; then\n    refuse \"namespace $NAMESPACE exists and was not created for {who} (BST-5304); set kubernetes.createNamespace: false\"\n  fi\n}}\n# After acquiring the Lease and verifying target binding, reconcile namespace labels conditioned\n# on the observed resourceVersion so a concurrent recreation can never be relabelled.\nreconcile_namespace() {{\n  local got rv labels patch\n  got=$(kubectl get namespace \"$NAMESPACE\" -o \"jsonpath={{.metadata.resourceVersion}}|$LABELS\")\n  IFS='|' read -r rv labels <<<\"$got\"\n  if [ \"$labels\" != \"$OWNER\" ]; then\n    refuse \"namespace $NAMESPACE was not created for {who} (BST-5304); refusing to update labels\"\n  fi\n  patch=$(printf '{{\"metadata\":{{\"resourceVersion\":\"%s\",\"labels\":%s}}}}' \"$rv\" {ns_labels_sq})\n  run_under_lease kubectl patch namespace \"$NAMESPACE\" --type=merge -p \"$patch\" >/dev/null\n}}\n",
            ns_labels_sq = sq(&ns_labels_json),
        ));
    }
    let has_nexus_release = lay.releases.iter().any(|r| r.product == "nexus");
    let nexus_eso = if has_nexus_release {
        crate::exec::nexus_eso_ref(ctx.eff)
    } else {
        None
    };
    if has_nexus_release {
        let nexus_storage =
            crate::exec::nexus_storage_mode(ctx.eff, lay).unwrap_or("unknown-legacy");
        s.push_str(&format!("NEXUS_STORAGE={}\n", sq(nexus_storage)));
        s.push_str("nexus_storage_rank() {\n  case \"$1\" in\n    referenced) echo 4 ;;\n    unknown-legacy) echo 3 ;;\n    managed-postgres) echo 2 ;;\n    sqlite) echo 1 ;;\n    *) echo 0 ;;\n  esac\n}\nmerge_nexus_storage() {\n  local a=$1 b=$2 ra rb\n  ra=$(nexus_storage_rank \"$a\")\n  rb=$(nexus_storage_rank \"$b\")\n  if [ \"$ra\" -ge \"$rb\" ]; then printf '%s' \"$a\"; else printf '%s' \"$b\"; fi\n}\n");
        s.push_str("sha256_stdin() {\n  if command -v sha256sum >/dev/null 2>&1; then\n    sha256sum | awk '{print $1}'\n  elif command -v shasum >/dev/null 2>&1; then\n    shasum -a 256 | awk '{print $1}'\n  else\n    refuse \"sha256sum or shasum is required to verify NEXUS_SECRET_KEY (BST-6113)\"\n  fi\n}\n");
        s.push_str("check_nexus_key_chars() {\n  if command -v python3 >/dev/null 2>&1; then\n    python3 -c 'import sys; s = sys.stdin.buffer.read().decode(\"utf-8\"); sys.exit(0 if len(s) >= 32 else 1)' 2>/dev/null\n  elif command -v perl >/dev/null 2>&1; then\n    perl -MEncode -e 'local $/; my $b = <STDIN>; my $s = eval { Encode::decode(\"UTF-8\", $b, Encode::FB_CROAK) }; exit(defined($s) && length($s) >= 32 ? 0 : 1)' 2>/dev/null\n  elif command -v iconv >/dev/null 2>&1; then\n    local utf8_loc='' n\n    if LC_ALL=C.UTF-8 locale charmap 2>/dev/null | grep -qiE '^utf-?8$'; then\n      utf8_loc=C.UTF-8\n    elif LC_ALL=UTF-8 locale charmap 2>/dev/null | grep -qiE '^utf-?8$'; then\n      utf8_loc=UTF-8\n    elif LC_ALL=en_US.UTF-8 locale charmap 2>/dev/null | grep -qiE '^utf-?8$'; then\n      utf8_loc=en_US.UTF-8\n    else\n      refuse \"a UTF-8 locale (or python3/perl) is required to verify NEXUS_SECRET_KEY UTF-8 character length (BST-6112)\"\n    fi\n    n=$(iconv -f UTF-8 -t UTF-8 2>/dev/null | LC_ALL=\"$utf8_loc\" wc -m 2>/dev/null) || return 1\n    n=${n//[[:space:]]/}\n    [ \"${n:-0}\" -ge 32 ]\n  else\n    refuse \"python3, perl, or iconv is required to verify NEXUS_SECRET_KEY UTF-8 character length (BST-6112)\"\n  fi\n}\n");
        s.push_str("KUBECTL_OUT=''\n_kubectl_to_file() {\n  local out_file=$1; shift\n  kubectl \"$@\" >\"$out_file\"\n}\nkubectl_bounded_get() {\n  local limit=$1 what=$2; shift 2\n  local rc=0\n  LEASE_TMP_FILE=$(mktemp)\n  run_with_timeout \"$limit\" _kubectl_to_file \"$LEASE_TMP_FILE\" \"$@\" || rc=$?\n  if [ \"$rc\" -eq 124 ]; then\n    rm -f \"$LEASE_TMP_FILE\"\n    LEASE_TMP_FILE=''\n    refuse \"timed out reading $what after ${limit}s while holding Lease $NAMESPACE/$LEASE_NAME (BST-5002)\"\n  fi\n  if [ \"$rc\" -ne 0 ]; then\n    rm -f \"$LEASE_TMP_FILE\"\n    LEASE_TMP_FILE=''\n    refuse \"failed reading $what while holding Lease $NAMESPACE/$LEASE_NAME (BST-6113)\"\n  fi\n  KUBECTL_OUT=$(cat \"$LEASE_TMP_FILE\")\n  rm -f \"$LEASE_TMP_FILE\"\n  LEASE_TMP_FILE=''\n}\nPROBE_FP=''\n_probe_secret_key_fp() {\n  local sec=$1 require_eso=$2 out_fp_file=$3 owners b64 fp\n  if [ \"$require_eso\" = \"1\" ]; then\n    owners=$(kubectl -n \"$NAMESPACE\" get secret \"$sec\" --ignore-not-found -o 'jsonpath={.metadata.ownerReferences[?(@.kind==\"ExternalSecret\")].name}') || return 2\n    if [[ \" $owners \" != *\" ferrum-nexus-credentials \"* ]]; then\n      return 3\n    fi\n  fi\n  b64=$(kubectl -n \"$NAMESPACE\" get secret \"$sec\" --ignore-not-found -o 'jsonpath={.data.secret-key}') || return 2\n  b64=${b64//[[:space:]]/}\n  [ -n \"$b64\" ] || return 3\n  if ! [[ \"$b64\" =~ ^[A-Za-z0-9+/=]+$ ]] || ! printf '%s' \"$b64\" | base64 -d 2>/dev/null | check_nexus_key_chars; then\n    return 4\n  fi\n  fp=\"sha256:$(printf '%s' \"$b64\" | base64 -d 2>/dev/null | sha256_stdin)\"\n  printf '%s' \"$fp\" >\"$out_fp_file\"\n}\nprobe_secret_key_fp() {\n  local limit=$1 sec=$2 require_eso=$3 rc=0\n  PROBE_FP=''\n  LEASE_TMP_FILE=$(mktemp)\n  run_with_timeout \"$limit\" _probe_secret_key_fp \"$sec\" \"$require_eso\" \"$LEASE_TMP_FILE\" || rc=$?\n  if [ \"$rc\" -eq 0 ]; then\n    PROBE_FP=$(cat \"$LEASE_TMP_FILE\")\n  fi\n  rm -f \"$LEASE_TMP_FILE\"\n  LEASE_TMP_FILE=''\n  return \"$rc\"\n}\n");
        if let Some(eso_ref) = &nexus_eso {
            let who = format!("{}/{}", ctx.stack(), ctx.env());
            let labels_json = super::k8s_labels(ctx.eff).to_string();
            let eso_ref_json = serde_json::to_string(eso_ref).unwrap_or_default();
            let nexus_rel = lay.releases.iter().find(|r| r.product == "nexus");
            let nexus_rel_name = nexus_rel.map(|r| r.name.as_str()).unwrap_or("ferrum-nexus");
            let nexus_rel_chart = nexus_rel
                .map(|r| r.chart.as_str())
                .unwrap_or("helm/charts/ferrum-nexus");
            let nexus_rel_filter = crate::exec::exact_filter(&[nexus_rel_name]);
            s.push_str(&format!(
                "NEXUS_ESO_REF={}\nNEXUS_ESO_STORE_KIND={}\nNEXUS_ESO_STORE_NAME={}\nNEXUS_ESO_REMOTE_KEY={}\nNEXUS_ESO_REMOTE_PROP={}\nNEXUS_PINNED_SECRET=''\n",
                sq(&eso_ref_json),
                sq(&eso_ref.store_kind),
                sq(&eso_ref.store_name),
                sq(&eso_ref.remote_key),
                sq(eso_ref.property.as_deref().unwrap_or("")),
            ));
            s.push_str(&format!("# Refuse remapping an established ESO Nexus key or handing off an existing Nexus installation without prior fingerprint provenance.\ncheck_nexus_eso_binding() {{\n  local marker cm_fp cm_ref cm_hex expected_pinned es_name es_kind es_store es_key es_prop sec_meta sec_es_owners sec_key_src dep_meta dep_sec pin_meta pin_labels pin_imm live_nexus_rel live_nexus_pvc live_pg_rel live_pg_pvc\n  marker=$(kubectl -n \"$NAMESPACE\" get configmap ferrum-nexus-key-marker --ignore-not-found -o 'jsonpath={{.metadata.name}}')\n  if [ -n \"$marker\" ]; then\n    refuse \"ConfigMap $NAMESPACE/ferrum-nexus-key-marker exists (BST-6113): standalone deploy.sh cannot verify handoff from a generated Nexus key to ExternalSecret; use ferrum-bastion deploy\"\n  fi\n  cm_fp=$(kubectl -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" --ignore-not-found -o 'jsonpath={{.data.nexusEsoFingerprint}}')\n  cm_ref=$(kubectl -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" --ignore-not-found -o 'jsonpath={{.data.nexusEsoRef}}')\n  if [ -n \"$cm_ref\" ] && [ \"$cm_ref\" != \"$NEXUS_ESO_REF\" ]; then\n    refuse \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM already binds ExternalSecret ferrum-nexus-credentials to a different remote reference (BST-6113): refusing to remap NEXUS_SECRET_KEY\"\n  fi\n  if [ -n \"$cm_fp\" ] && [ -z \"$cm_ref\" ]; then\n    refuse \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM records nexusEsoFingerprint without nexusEsoRef (BST-6113): refusing unverified ESO remap\"\n  fi\n  es_name=$(kubectl -n \"$NAMESPACE\" get externalsecret.external-secrets.io ferrum-nexus-credentials --ignore-not-found -o 'jsonpath={{.metadata.name}}')\n  if [ -n \"$es_name\" ]; then\n    es_kind=$(kubectl -n \"$NAMESPACE\" get externalsecret.external-secrets.io ferrum-nexus-credentials -o 'jsonpath={{.spec.data[?(@.secretKey==\"secret-key\")].sourceRef.storeRef.kind}}')\n    [ -n \"$es_kind\" ] || es_kind=$(kubectl -n \"$NAMESPACE\" get externalsecret.external-secrets.io ferrum-nexus-credentials -o 'jsonpath={{.spec.secretStoreRef.kind}}')\n    es_store=$(kubectl -n \"$NAMESPACE\" get externalsecret.external-secrets.io ferrum-nexus-credentials -o 'jsonpath={{.spec.data[?(@.secretKey==\"secret-key\")].sourceRef.storeRef.name}}')\n    [ -n \"$es_store\" ] || es_store=$(kubectl -n \"$NAMESPACE\" get externalsecret.external-secrets.io ferrum-nexus-credentials -o 'jsonpath={{.spec.secretStoreRef.name}}')\n    es_key=$(kubectl -n \"$NAMESPACE\" get externalsecret.external-secrets.io ferrum-nexus-credentials -o 'jsonpath={{.spec.data[?(@.secretKey==\"secret-key\")].remoteRef.key}}')\n    es_prop=$(kubectl -n \"$NAMESPACE\" get externalsecret.external-secrets.io ferrum-nexus-credentials -o 'jsonpath={{.spec.data[?(@.secretKey==\"secret-key\")].remoteRef.property}}')\n    if [ \"$es_kind\" != \"$NEXUS_ESO_STORE_KIND\" ] || [ \"$es_store\" != \"$NEXUS_ESO_STORE_NAME\" ] || [ \"$es_key\" != \"$NEXUS_ESO_REMOTE_KEY\" ] || [ \"$es_prop\" != \"$NEXUS_ESO_REMOTE_PROP\" ]; then\n      refuse \"ExternalSecret $NAMESPACE/ferrum-nexus-credentials already maps secret-key to a different remote reference (BST-6113): refusing to remap NEXUS_SECRET_KEY\"\n    fi\n  fi\n  sec_meta=$(kubectl -n \"$NAMESPACE\" get secret ferrum-nexus-credentials --ignore-not-found -o 'jsonpath={{.metadata.name}}|{{.metadata.ownerReferences[?(@.kind==\"ExternalSecret\")].name}}|{{.metadata.annotations.bastion\\.ferrumedge\\.com/nexus-key-source}}')\n  if [ -n \"$sec_meta\" ]; then\n    IFS='|' read -r _ sec_es_owners sec_key_src <<<\"$sec_meta\"\n    if [[ \" $sec_es_owners \" != *\" ferrum-nexus-credentials \"* ]] || [ -n \"$sec_key_src\" ]; then\n      refuse \"Secret $NAMESPACE/ferrum-nexus-credentials exists and is not owned solely by ExternalSecret ferrum-nexus-credentials (BST-6113): standalone deploy.sh cannot verify handoff from a non-ESO Nexus key; use ferrum-bastion deploy\"\n    fi\n  fi\n  dep_meta=$(kubectl -n \"$NAMESPACE\" get deployment ferrum-nexus --ignore-not-found -o 'jsonpath={{.metadata.name}}|{{.spec.template.spec.containers[*].env[?(@.name==\"NEXUS_SECRET_KEY\")].valueFrom.secretKeyRef.name}}')\n  if [ -n \"$dep_meta\" ]; then\n    dep_sec=${{dep_meta#*|}}\n    if [ -z \"$cm_fp\" ]; then\n      refuse \"Deployment $NAMESPACE/ferrum-nexus already exists without nexusEsoFingerprint on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113): standalone deploy.sh cannot verify an established Nexus key without prior fingerprint provenance; use ferrum-bastion deploy\"\n    fi\n    cm_hex=${{cm_fp#sha256:}}\n    expected_pinned=\"ferrum-nexus-key-${{cm_hex:0:12}}\"\n    if [ \"$dep_sec\" != \"ferrum-nexus-credentials\" ] && [ \"$dep_sec\" != \"$expected_pinned\" ]; then\n      refuse \"Deployment $NAMESPACE/ferrum-nexus reads NEXUS_SECRET_KEY from Secret '${{dep_sec:-<unknown>}}', not ExternalSecret-managed ferrum-nexus-credentials or pinned $expected_pinned (BST-6113): standalone deploy.sh cannot verify handoff from a live non-ESO key; use ferrum-bastion deploy\"\n    fi\n    if [ \"$dep_sec\" = \"$expected_pinned\" ]; then\n      pin_meta=$(kubectl -n \"$NAMESPACE\" get secret \"$expected_pinned\" --ignore-not-found -o \"jsonpath={{.metadata.name}}|$LABELS|{{.immutable}}\")\n      if [ -n \"$pin_meta\" ]; then\n        IFS='|' read -r _ pin_labels pin_imm <<<\"$pin_meta\"\n        if [ \"$pin_labels\" != \"$OWNER\" ] || [ \"$pin_imm\" != \"true\" ]; then\n          refuse \"Deployment $NAMESPACE/ferrum-nexus references Secret $NAMESPACE/$expected_pinned which is not a Bastion-owned immutable Secret for {who} (BST-5304)\"\n        fi\n      fi\n    fi\n  fi\n  if [ -z \"$cm_fp\" ]; then\n    live_nexus_rel=$(helm list --namespace \"$NAMESPACE\" --deployed --failed --pending --uninstalling --uninstalled --filter '^(ferrum-nexus)$' -q)\n    if [ -n \"$live_nexus_rel\" ]; then\n      refuse \"Helm release $NAMESPACE/ferrum-nexus already exists without nexusEsoFingerprint on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113): standalone deploy.sh cannot verify an established Nexus key without prior fingerprint provenance; use ferrum-bastion deploy\"\n    fi\n    live_nexus_pvc=$(kubectl -n \"$NAMESPACE\" get pvc -o 'jsonpath={{range .items[*]}}{{.metadata.name}}|{{.metadata.labels.app\\.kubernetes\\.io/instance}}{{\"\\n\"}}{{end}}' | awk -F'|' '($2 == \"ferrum-nexus\" || index($1, \"ferrum-nexus\") > 0) && !found {{ found = $1 }} END {{ if (found) print found }}')\n    if [ -n \"$live_nexus_pvc\" ]; then\n      refuse \"PersistentVolumeClaim $NAMESPACE/$live_nexus_pvc for ferrum-nexus already exists without nexusEsoFingerprint on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113): standalone deploy.sh cannot verify an established Nexus key without prior fingerprint provenance; use ferrum-bastion deploy\"\n    fi\n    if [ \"$NEXUS_STORAGE\" = \"managed-postgres\" ]; then\n      live_pg_rel=$(helm list --namespace \"$NAMESPACE\" --deployed --failed --pending --uninstalling --uninstalled --filter '^(ferrum-postgres)$' -q)\n      if [ -n \"$live_pg_rel\" ]; then\n        refuse \"Helm release $NAMESPACE/ferrum-postgres already exists without nexusEsoFingerprint on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113): standalone deploy.sh cannot verify an established managed-PostgreSQL Nexus key without prior fingerprint provenance; use ferrum-bastion deploy\"\n      fi\n      live_pg_pvc=$(kubectl -n \"$NAMESPACE\" get pvc -o 'jsonpath={{range .items[*]}}{{.metadata.name}}|{{.metadata.labels.app\\.kubernetes\\.io/instance}}{{\"\\n\"}}{{end}}' | awk -F'|' '($2 == \"ferrum-postgres\" || index($1, \"ferrum-postgres\") > 0) && !found {{ found = $1 }} END {{ if (found) print found }}')\n      if [ -n \"$live_pg_pvc\" ]; then\n        refuse \"PersistentVolumeClaim $NAMESPACE/$live_pg_pvc for ferrum-postgres already exists without nexusEsoFingerprint on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113): standalone deploy.sh cannot verify an established managed-PostgreSQL Nexus key without prior fingerprint provenance; use ferrum-bastion deploy\"\n      fi\n    fi\n  fi\n}}\n# Stage the verified ESO secret-key into a Bastion-owned immutable Secret via an anonymous in-memory\n# pipe (zero temp files on disk, zero secret arguments on external argv) so ESO refresh/repair of\n# ferrum-nexus-credentials can never inject an unverified NEXUS_SECRET_KEY into Nexus pods.\n_create_pinned_nexus_secret() {{\n  local expected_fp=$1 pinned=$2 owners b64 actual_fp err\n  owners=$(kubectl -n \"$NAMESPACE\" get secret ferrum-nexus-credentials --ignore-not-found -o 'jsonpath={{.metadata.ownerReferences[?(@.kind==\"ExternalSecret\")].name}}')\n  if [[ \" $owners \" != *\" ferrum-nexus-credentials \"* ]]; then\n    refuse \"Secret $NAMESPACE/ferrum-nexus-credentials is no longer owned by ExternalSecret ferrum-nexus-credentials (BST-6113)\"\n  fi\n  b64=$(kubectl -n \"$NAMESPACE\" get secret ferrum-nexus-credentials --ignore-not-found -o 'jsonpath={{.data.secret-key}}')\n  b64=${{b64//[[:space:]]/}}\n  [ -n \"$b64\" ] || refuse \"Secret $NAMESPACE/ferrum-nexus-credentials is missing secret-key (BST-6112)\"\n  if ! [[ \"$b64\" =~ ^[A-Za-z0-9+/=]+$ ]] || ! printf '%s' \"$b64\" | base64 -d 2>/dev/null | check_nexus_key_chars; then\n    refuse \"Secret $NAMESPACE/ferrum-nexus-credentials/secret-key must be valid UTF-8 of at least 32 characters (BST-6112)\"\n  fi\n  actual_fp=\"sha256:$(printf '%s' \"$b64\" | base64 -d 2>/dev/null | sha256_stdin)\"\n  if [ \"$actual_fp\" != \"$expected_fp\" ]; then\n    refuse \"Secret $NAMESPACE/ferrum-nexus-credentials/secret-key changed before immutable pinning (BST-6113)\"\n  fi\n  if ! err=$(printf '{{\"apiVersion\":\"v1\",\"kind\":\"Secret\",\"type\":\"Opaque\",\"immutable\":true,\"metadata\":{{\"name\":\"%s\",\"namespace\":\"%s\",\"labels\":%s}},\"data\":{{\"secret-key\":\"%s\"}}}}\\n' \"$pinned\" \"$NAMESPACE\" {labels_json_sq} \"$b64\" | kubectl create -f - 2>&1 >/dev/null); then\n    if ! printf '%s' \"$err\" | grep -q 'AlreadyExists'; then\n      refuse \"could not create immutable Nexus key Secret $NAMESPACE/$pinned (BST-6113): $err\"\n    fi\n  fi\n}}\nstage_immutable_nexus_key() {{\n  local expected_fp=$1 pinned=$2 rc=0 labels imm\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"Secret $NAMESPACE/$pinned\" -n \"$NAMESPACE\" get secret \"$pinned\" --ignore-not-found -o \"jsonpath={{.metadata.name}}|$LABELS|{{.immutable}}\"\n  if [ -z \"$KUBECTL_OUT\" ]; then\n    run_under_lease_bounded \"$LEASE_CALL_TIMEOUT\" _create_pinned_nexus_secret \"$expected_fp\" \"$pinned\"\n  fi\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"Secret $NAMESPACE/$pinned\" -n \"$NAMESPACE\" get secret \"$pinned\" -o \"jsonpath=$LABELS|{{.immutable}}\"\n  IFS='|' read -r labels imm <<<\"$KUBECTL_OUT\"\n  if [ \"$labels\" != \"$OWNER\" ]; then\n    refuse \"Secret $NAMESPACE/$pinned exists and was not created by Bastion for {who} (BST-5304)\"\n  fi\n  if [ \"$imm\" != \"true\" ]; then\n    refuse \"Secret $NAMESPACE/$pinned is not immutable (BST-6113)\"\n  fi\n  rc=0\n  probe_secret_key_fp \"$LEASE_CALL_TIMEOUT\" \"$pinned\" 0 || rc=$?\n  if [ \"$rc\" -eq 124 ]; then\n    refuse \"timed out verifying immutable Nexus key Secret $NAMESPACE/$pinned after ${{LEASE_CALL_TIMEOUT}}s (BST-5002)\"\n  fi\n  if [ \"$rc\" -ne 0 ] || [ \"$PROBE_FP\" != \"$expected_fp\" ]; then\n    refuse \"Secret $NAMESPACE/$pinned does not hold the verified NEXUS_SECRET_KEY fingerprint (BST-6113)\"\n  fi\n}}\n# Before applying ExternalSecret/ferrum-nexus-credentials with refreshInterval: 1h, preserve any
# live ESO key matching established nexusEsoFingerprint into a Bastion-owned immutable Secret
# (even when Deployment/ferrum-nexus is currently absent) and, when a live Deployment still reads
# NEXUS_SECRET_KEY from mutable ferrum-nexus-credentials, roll it onto the pin first.
transition_legacy_eso_nexus_pin() {{\n  local dep_meta dep_sec cm_fp pin_hex pinned pin_labels pin_imm rc=0\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"Deployment $NAMESPACE/ferrum-nexus\" -n \"$NAMESPACE\" get deployment ferrum-nexus --ignore-not-found -o 'jsonpath={{.metadata.name}}|{{.spec.template.spec.containers[*].env[?(@.name==\"NEXUS_SECRET_KEY\")].valueFrom.secretKeyRef.name}}'\n  dep_meta=$KUBECTL_OUT\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM\" -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" --ignore-not-found -o 'jsonpath={{.data.nexusEsoFingerprint}}'\n  cm_fp=$KUBECTL_OUT\n  if [ -n \"$dep_meta\" ]; then\n    dep_sec=${{dep_meta#*|}}\n    if [ \"$dep_sec\" = \"ferrum-nexus-credentials\" ]; then\n      [ -n \"$cm_fp\" ] || refuse \"Deployment $NAMESPACE/ferrum-nexus already exists without nexusEsoFingerprint on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113)\"\n      probe_secret_key_fp \"$LEASE_CALL_TIMEOUT\" ferrum-nexus-credentials 1 || rc=$?\n      if [ \"$rc\" -eq 124 ]; then\n        refuse \"timed out reading Secret $NAMESPACE/ferrum-nexus-credentials before pinning transition (BST-5002)\"\n      fi\n      if [ \"$rc\" -eq 4 ]; then\n        refuse \"Secret $NAMESPACE/ferrum-nexus-credentials/secret-key must be valid UTF-8 of at least 32 characters (BST-6112)\"\n      fi\n      if [ \"$rc\" -ne 0 ] || [ \"$PROBE_FP\" != \"$cm_fp\" ]; then\n        refuse \"Secret $NAMESPACE/ferrum-nexus-credentials/secret-key does not match nexusEsoFingerprint before pinning transition (BST-6113)\"\n      fi\n      pin_hex=${{cm_fp#sha256:}}\n      pinned=\"ferrum-nexus-key-${{pin_hex:0:12}}\"\n      stage_immutable_nexus_key \"$cm_fp\" \"$pinned\"\n      helm_force_conflicts {nexus_rel_name_sq}\n      check_release {nexus_rel_name_sq} {nexus_rel_filter_sq}\n      run_under_lease helm upgrade {nexus_rel_name_sq} {nexus_rel_chart_sq} --namespace \"$NAMESPACE\" --reuse-values --set \"secretKeySecret=$pinned\" ${{HELM_FORCE:+--force-conflicts}} --labels \"$RELEASE_LABELS\" --wait --timeout \"$HELM_TIMEOUT\"\n      NEXUS_PINNED_SECRET=$pinned\n      return 0\n    fi\n  fi\n  [ -n \"$cm_fp\" ] || return 0\n  pin_hex=${{cm_fp#sha256:}}\n  pinned=\"ferrum-nexus-key-${{pin_hex:0:12}}\"\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"Secret $NAMESPACE/$pinned\" -n \"$NAMESPACE\" get secret \"$pinned\" --ignore-not-found -o \"jsonpath={{.metadata.name}}|$LABELS|{{.immutable}}\"\n  if [ -n \"$KUBECTL_OUT\" ]; then\n    IFS='|' read -r _ pin_labels pin_imm <<<\"$KUBECTL_OUT\"\n    if [ \"$pin_labels\" != \"$OWNER\" ]; then\n      refuse \"Secret $NAMESPACE/$pinned exists and was not created by Bastion for {who} (BST-5304)\"\n    fi\n    if [ \"$pin_imm\" != \"true\" ]; then\n      refuse \"Secret $NAMESPACE/$pinned is not immutable (BST-6113)\"\n    fi\n    rc=0\n    probe_secret_key_fp \"$LEASE_CALL_TIMEOUT\" \"$pinned\" 0 || rc=$?\n    if [ \"$rc\" -eq 124 ]; then\n      refuse \"timed out verifying immutable Nexus key Secret $NAMESPACE/$pinned after ${{LEASE_CALL_TIMEOUT}}s (BST-5002)\"\n    fi\n    if [ \"$rc\" -ne 0 ] || [ \"$PROBE_FP\" != \"$cm_fp\" ]; then\n      refuse \"Secret $NAMESPACE/$pinned does not hold the verified NEXUS_SECRET_KEY fingerprint (BST-6113)\"\n    fi\n    NEXUS_PINNED_SECRET=$pinned\n    return 0\n  fi\n  rc=0\n  probe_secret_key_fp \"$LEASE_CALL_TIMEOUT\" ferrum-nexus-credentials 1 || rc=$?\n  if [ \"$rc\" -eq 124 ]; then\n    refuse \"timed out reading Secret $NAMESPACE/ferrum-nexus-credentials before immutable pinning (BST-5002)\"\n  fi\n  if [ \"$rc\" -eq 2 ]; then\n    refuse \"failed reading Secret $NAMESPACE/ferrum-nexus-credentials before immutable pinning (BST-6113)\"\n  fi\n  if [ \"$rc\" -eq 0 ] && [ \"$PROBE_FP\" = \"$cm_fp\" ]; then\n    stage_immutable_nexus_key \"$cm_fp\" \"$pinned\"\n    NEXUS_PINNED_SECRET=$pinned\n  fi\n}}\n# Bounded read-only ESO and immutable pinned Secret verification run inside `run_under_lease`\n# immediately before and after `helm upgrade --install ferrum-nexus`.\ncheck_nexus_eso_secret_current() {{\n  local cm_fp labels imm rc=0\n  [ -n \"$NEXUS_PINNED_SECRET\" ] || refuse \"pinned immutable Nexus key Secret was not staged (BST-6113)\"\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM\" -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" -o 'jsonpath={{.data.nexusEsoFingerprint}}'\n  cm_fp=$KUBECTL_OUT\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"Secret $NAMESPACE/$NEXUS_PINNED_SECRET\" -n \"$NAMESPACE\" get secret \"$NEXUS_PINNED_SECRET\" -o \"jsonpath=$LABELS|{{.immutable}}\"\n  IFS='|' read -r labels imm <<<\"$KUBECTL_OUT\"\n  if [ \"$labels\" != \"$OWNER\" ] || [ \"$imm\" != \"true\" ]; then\n    refuse \"Secret $NAMESPACE/$NEXUS_PINNED_SECRET is no longer a Bastion-owned immutable Secret for {who} (BST-5304)\"\n  fi\n  probe_secret_key_fp \"$LEASE_CALL_TIMEOUT\" \"$NEXUS_PINNED_SECRET\" 0 || rc=$?\n  if [ \"$rc\" -eq 124 ]; then\n    refuse \"timed out reading Secret $NAMESPACE/$NEXUS_PINNED_SECRET after ${{LEASE_CALL_TIMEOUT}}s while holding Lease $NAMESPACE/$LEASE_NAME (BST-5002)\"\n  fi\n  if [ \"$rc\" -eq 4 ]; then\n    refuse \"Secret $NAMESPACE/$NEXUS_PINNED_SECRET/secret-key must be valid UTF-8 of at least 32 characters (BST-6112)\"\n  fi\n  if [ \"$rc\" -ne 0 ]; then\n    refuse \"Secret $NAMESPACE/$NEXUS_PINNED_SECRET is missing a readable secret-key (BST-6113)\"\n  fi\n  if [ -n \"$cm_fp\" ] && [ \"$PROBE_FP\" != \"$cm_fp\" ]; then\n    refuse \"Secret $NAMESPACE/$NEXUS_PINNED_SECRET/secret-key does not match nexusEsoFingerprint recorded on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113)\"\n  fi\n  rc=0\n  probe_secret_key_fp \"$LEASE_CALL_TIMEOUT\" ferrum-nexus-credentials 1 || rc=$?\n  if [ \"$rc\" -eq 124 ]; then\n    refuse \"timed out reading Secret $NAMESPACE/ferrum-nexus-credentials after ${{LEASE_CALL_TIMEOUT}}s while holding Lease $NAMESPACE/$LEASE_NAME (BST-5002)\"\n  fi\n  if [ \"$rc\" -eq 4 ]; then\n    refuse \"Secret $NAMESPACE/ferrum-nexus-credentials/secret-key must be valid UTF-8 of at least 32 characters (BST-6112)\"\n  fi\n  if [ \"$rc\" -eq 3 ]; then\n    refuse \"Secret $NAMESPACE/ferrum-nexus-credentials is missing or no longer owned by ExternalSecret ferrum-nexus-credentials (BST-6113)\"\n  fi\n  if [ \"$rc\" -ne 0 ]; then\n    refuse \"failed reading Secret $NAMESPACE/ferrum-nexus-credentials (BST-6113)\"\n  fi\n  if [ -n \"$cm_fp\" ] && [ \"$PROBE_FP\" != \"$cm_fp\" ]; then\n    refuse \"Secret $NAMESPACE/ferrum-nexus-credentials/secret-key does not match nexusEsoFingerprint recorded on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113)\"\n  fi\n}}\n# Wait for ESO to materialize ferrum-nexus-credentials/secret-key (UTF-8, >= 32 characters) in\n# memory (never writing secret bytes to disk), bound every probe by remaining rollout and Lease\n# budgets, check against any stored nexusEsoFingerprint, persist provenance, and stage the\n# immutable pinned Secret before any Helm upgrade.\nverify_nexus_eso_secret() {{\n  local cm_rv cm_fp cm_ref cm_st eff_cm_st merged_st start now last_renew actual_fp pin_hex pinned esc_ref patch rc=0 ESO_BUDGET=1\n  start=$(date +%s)\n  last_renew=$start\n  _eso_budget() {{\n    local now_s rollout_r lease_m b\n    now_s=$(date +%s)\n    rollout_r=$((HELM_TIMEOUT_SECS - (now_s - start)))\n    if [ \"$rollout_r\" -le 0 ]; then\n      refuse \"External Secrets Operator did not materialize owned Secret $NAMESPACE/ferrum-nexus-credentials/secret-key within ${{HELM_TIMEOUT_SECS}}s (BST-6113)\"\n    fi\n    lease_m=$((LEASE_EXPIRES_AT - now_s - 60))\n    if [ \"$lease_m\" -le 0 ]; then\n      refuse \"aborted ESO wait before Lease $NAMESPACE/$LEASE_NAME expired (BST-5002)\"\n    fi\n    b=$LEASE_CALL_TIMEOUT\n    [ \"$rollout_r\" -ge \"$b\" ] || b=$rollout_r\n    [ \"$lease_m\" -ge \"$b\" ] || b=$lease_m\n    [ \"$b\" -ge 1 ] || b=1\n    ESO_BUDGET=$b\n  }}\n  _eso_budget\n  kubectl_bounded_get \"$ESO_BUDGET\" \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM\" -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" -o 'jsonpath={{.metadata.resourceVersion}}'\n  cm_rv=$KUBECTL_OUT\n  _eso_budget\n  kubectl_bounded_get \"$ESO_BUDGET\" \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM\" -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" -o 'jsonpath={{.data.nexusEsoFingerprint}}'\n  cm_fp=$KUBECTL_OUT\n  _eso_budget\n  kubectl_bounded_get \"$ESO_BUDGET\" \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM\" -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" -o 'jsonpath={{.data.nexusEsoRef}}'\n  cm_ref=$KUBECTL_OUT\n  _eso_budget\n  kubectl_bounded_get \"$ESO_BUDGET\" \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM\" -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" -o 'jsonpath={{.data.nexusStorage}}'\n  cm_st=$KUBECTL_OUT\n  while true; do\n    now=$(date +%s)\n    if [ $((now - last_renew)) -ge 60 ]; then\n      _eso_budget\n      run_with_timeout \"$ESO_BUDGET\" renew_lease || refuse \"Lease $NAMESPACE/$LEASE_NAME lost or renewal timed out while waiting for ESO (BST-5002)\"\n      LEASE_EXPIRES_AT=$((now + LEASE_DURATION_SECONDS))\n      last_renew=$now\n    fi\n    _eso_budget\n    rc=0\n    probe_secret_key_fp \"$ESO_BUDGET\" ferrum-nexus-credentials 1 || rc=$?\n    if [ \"$rc\" -eq 124 ]; then\n      refuse \"timed out reading Secret $NAMESPACE/ferrum-nexus-credentials after ${{ESO_BUDGET}}s while holding Lease $NAMESPACE/$LEASE_NAME (BST-5002)\"\n    fi\n    if [ \"$rc\" -eq 4 ]; then\n      refuse \"Secret $NAMESPACE/ferrum-nexus-credentials/secret-key must be valid UTF-8 of at least 32 characters (BST-6112)\"\n    fi\n    if [ \"$rc\" -eq 0 ]; then\n      actual_fp=$PROBE_FP\n      if [ -n \"$cm_fp\" ] && [ \"$actual_fp\" != \"$cm_fp\" ]; then\n        refuse \"Secret $NAMESPACE/ferrum-nexus-credentials/secret-key does not match nexusEsoFingerprint recorded on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113)\"\n      fi\n      eff_cm_st=$cm_st\n      if [ -n \"$cm_fp\" ] && [ -z \"$eff_cm_st\" ]; then\n        eff_cm_st=\"unknown-legacy\"\n      fi\n      merged_st=$(merge_nexus_storage \"$eff_cm_st\" \"$NEXUS_STORAGE\")\n      if [ -z \"$cm_fp\" ] || [ -z \"$cm_ref\" ] || [ \"$merged_st\" != \"$cm_st\" ]; then\n        esc_ref=$(printf '%s' \"$NEXUS_ESO_REF\" | sed 's/\\\\/\\\\\\\\/g; s/\"/\\\\\"/g; s/^/\"/; s/$/\"/')\n        patch=$(printf '{{\"metadata\":{{\"resourceVersion\":\"%s\"}},\"data\":{{\"nexusEsoFingerprint\":\"%s\",\"nexusEsoRef\":%s,\"nexusStorage\":\"%s\"}}}}' \"$cm_rv\" \"${{cm_fp:-$actual_fp}}\" \"$esc_ref\" \"$merged_st\")\n        run_under_lease kubectl -n \"$NAMESPACE\" patch configmap \"$TARGET_BINDING_CM\" --type=merge -p \"$patch\" >/dev/null\n      fi\n      pin_hex=${{actual_fp#sha256:}}\n      pinned=\"ferrum-nexus-key-${{pin_hex:0:12}}\"\n      stage_immutable_nexus_key \"$actual_fp\" \"$pinned\"\n      NEXUS_PINNED_SECRET=$pinned\n      return 0\n    fi\n    if [ \"$rc\" -ne 3 ]; then\n      refuse \"failed reading Secret $NAMESPACE/ferrum-nexus-credentials while holding Lease $NAMESPACE/$LEASE_NAME (BST-6113)\"\n    fi\n    now=$(date +%s)\n    if [ $((now - start)) -ge \"$HELM_TIMEOUT_SECS\" ]; then\n      refuse \"External Secrets Operator did not materialize owned Secret $NAMESPACE/ferrum-nexus-credentials/secret-key within ${{HELM_TIMEOUT_SECS}}s (BST-6113)\"\n    fi\n    sleep 2\n  done\n}}\n", labels_json_sq = sq(&labels_json), nexus_rel_name_sq = sq(nexus_rel_name), nexus_rel_chart_sq = sq(nexus_rel_chart), nexus_rel_filter_sq = sq(&nexus_rel_filter)));
        } else {
            let nexus_secret_name = lay
                .secrets
                .iter()
                .find(|sec| {
                    sec.keys.iter().any(|k| {
                        matches!(
                            k.source,
                            crate::secretplan::KeySource::Secret(
                                crate::secretplan::NEXUS_SECRET_KEY
                            )
                        )
                    })
                })
                .map(|sec| match &sec.mode {
                    K8sSecretMode::Adopted(n) => n.as_str(),
                    _ => sec.name,
                })
                .unwrap_or("ferrum-nexus-credentials");
            s.push_str(&format!("NEXUS_SECRET_NAME={}\n", sq(nexus_secret_name)));
            s.push_str("# Bounded read-only non-ESO key verification run inside `run_under_lease` immediately before\n# and after `helm upgrade --install ferrum-nexus` (zero secret files on disk).\ncheck_nexus_key_current() {\n  local actual_fp cm_meta cm_fp='' marker_meta marker_labels='' marker_fp='' rc=0\n  probe_secret_key_fp \"$LEASE_CALL_TIMEOUT\" \"$NEXUS_SECRET_NAME\" 0 || rc=$?\n  if [ \"$rc\" -eq 124 ]; then\n    refuse \"timed out reading Secret $NAMESPACE/$NEXUS_SECRET_NAME after ${LEASE_CALL_TIMEOUT}s while holding Lease $NAMESPACE/$LEASE_NAME (BST-5002)\"\n  fi\n  if [ \"$rc\" -eq 3 ]; then\n    refuse \"Secret $NAMESPACE/$NEXUS_SECRET_NAME is missing secret-key (BST-6112)\"\n  fi\n  if [ \"$rc\" -eq 4 ]; then\n    refuse \"Secret $NAMESPACE/$NEXUS_SECRET_NAME/secret-key must be valid UTF-8 of at least 32 characters (BST-6112)\"\n  fi\n  if [ \"$rc\" -ne 0 ]; then\n    refuse \"failed reading Secret $NAMESPACE/$NEXUS_SECRET_NAME while holding Lease $NAMESPACE/$LEASE_NAME (BST-6113)\"\n  fi\n  actual_fp=$PROBE_FP\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"ConfigMap $NAMESPACE/ferrum-nexus-key-marker\" -n \"$NAMESPACE\" get configmap ferrum-nexus-key-marker --ignore-not-found -o \"jsonpath={.metadata.name}|{.metadata.resourceVersion}|$LABELS|{.data.fingerprint}|{.data.storage}\"\n  marker_meta=$KUBECTL_OUT\n  if [ -n \"$marker_meta\" ]; then\n    IFS='|' read -r _ _ marker_labels marker_fp _ <<<\"$marker_meta\"\n    if [ \"$marker_labels\" != \"$OWNER\" ]; then\n      refuse \"ConfigMap $NAMESPACE/ferrum-nexus-key-marker exists and was not created by Bastion for this stack environment (BST-5304)\"\n    fi\n    [ -n \"$marker_fp\" ] || refuse \"ConfigMap $NAMESPACE/ferrum-nexus-key-marker is missing fingerprint metadata (BST-6113)\"\n    if [ \"$actual_fp\" != \"$marker_fp\" ]; then\n      refuse \"Secret $NAMESPACE/$NEXUS_SECRET_NAME/secret-key does not match fingerprint recorded on ConfigMap $NAMESPACE/ferrum-nexus-key-marker (BST-6113)\"\n    fi\n  fi\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM\" -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" --ignore-not-found -o 'jsonpath={.metadata.resourceVersion}|{.data.nexusEsoFingerprint}|{.data.nexusStorage}'\n  cm_meta=$KUBECTL_OUT\n  if [ -n \"$cm_meta\" ]; then\n    IFS='|' read -r _ cm_fp _ <<<\"$cm_meta\"\n    if [ -n \"$cm_fp\" ]; then\n      if [ -n \"$marker_fp\" ] && [ \"$cm_fp\" != \"$marker_fp\" ]; then\n        refuse \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM and ConfigMap $NAMESPACE/ferrum-nexus-key-marker record conflicting Nexus key fingerprints (BST-6113)\"\n      fi\n      if [ \"$actual_fp\" != \"$cm_fp\" ]; then\n        refuse \"Secret $NAMESPACE/$NEXUS_SECRET_NAME/secret-key does not match nexusEsoFingerprint recorded on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113)\"\n      fi\n    fi\n  fi\n}\n# Always verify the effective Nexus Secret holds a valid UTF-8 secret-key of at least 32\n# characters (BST-6112) before mutating any release, match any owned generated-key marker\n# (ConfigMap/ferrum-nexus-key-marker) or retained nexusEsoFingerprint (BST-6113), and promote\n# durable storage provenance under the Lease before any Helm upgrade.\nverify_nexus_key_against_binding() {\n  local actual_fp cm_meta cm_rv='' cm_fp='' cm_st='' eff_cm_st merged_cm_st marker_meta marker_rv='' marker_labels='' marker_fp='' marker_st='' eff_marker_st merged_marker_st patch rc=0\n  probe_secret_key_fp \"$LEASE_CALL_TIMEOUT\" \"$NEXUS_SECRET_NAME\" 0 || rc=$?\n  if [ \"$rc\" -eq 124 ]; then\n    refuse \"timed out reading Secret $NAMESPACE/$NEXUS_SECRET_NAME after ${LEASE_CALL_TIMEOUT}s while holding Lease $NAMESPACE/$LEASE_NAME (BST-5002)\"\n  fi\n  if [ \"$rc\" -eq 3 ]; then\n    refuse \"Secret $NAMESPACE/$NEXUS_SECRET_NAME is missing secret-key (BST-6112): create the Secrets listed in README.md before running deploy.sh\"\n  fi\n  if [ \"$rc\" -eq 4 ]; then\n    refuse \"Secret $NAMESPACE/$NEXUS_SECRET_NAME/secret-key must be valid UTF-8 of at least 32 characters (BST-6112)\"\n  fi\n  if [ \"$rc\" -ne 0 ]; then\n    refuse \"failed reading Secret $NAMESPACE/$NEXUS_SECRET_NAME while holding Lease $NAMESPACE/$LEASE_NAME (BST-6113)\"\n  fi\n  actual_fp=$PROBE_FP\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"ConfigMap $NAMESPACE/ferrum-nexus-key-marker\" -n \"$NAMESPACE\" get configmap ferrum-nexus-key-marker --ignore-not-found -o \"jsonpath={.metadata.name}|{.metadata.resourceVersion}|$LABELS|{.data.fingerprint}|{.data.storage}\"\n  marker_meta=$KUBECTL_OUT\n  if [ -n \"$marker_meta\" ]; then\n    IFS='|' read -r _ marker_rv marker_labels marker_fp marker_st <<<\"$marker_meta\"\n    if [ \"$marker_labels\" != \"$OWNER\" ]; then\n      refuse \"ConfigMap $NAMESPACE/ferrum-nexus-key-marker exists and was not created by Bastion for this stack environment (BST-5304)\"\n    fi\n    [ -n \"$marker_fp\" ] || refuse \"ConfigMap $NAMESPACE/ferrum-nexus-key-marker is missing fingerprint metadata (BST-6113)\"\n    if [ \"$actual_fp\" != \"$marker_fp\" ]; then\n      refuse \"Secret $NAMESPACE/$NEXUS_SECRET_NAME/secret-key does not match fingerprint recorded on ConfigMap $NAMESPACE/ferrum-nexus-key-marker (BST-6113)\"\n    fi\n  fi\n  kubectl_bounded_get \"$LEASE_CALL_TIMEOUT\" \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM\" -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" --ignore-not-found -o 'jsonpath={.metadata.resourceVersion}|{.data.nexusEsoFingerprint}|{.data.nexusStorage}'\n  cm_meta=$KUBECTL_OUT\n  if [ -n \"$cm_meta\" ]; then\n    IFS='|' read -r cm_rv cm_fp cm_st <<<\"$cm_meta\"\n    if [ -n \"$cm_fp\" ]; then\n      if [ -n \"$marker_fp\" ] && [ \"$cm_fp\" != \"$marker_fp\" ]; then\n        refuse \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM and ConfigMap $NAMESPACE/ferrum-nexus-key-marker record conflicting Nexus key fingerprints (BST-6113)\"\n      fi\n      if [ \"$actual_fp\" != \"$cm_fp\" ]; then\n        refuse \"Secret $NAMESPACE/$NEXUS_SECRET_NAME/secret-key does not match nexusEsoFingerprint recorded on ConfigMap $NAMESPACE/$TARGET_BINDING_CM (BST-6113)\"\n      fi\n    fi\n  fi\n  if [ -n \"$marker_meta\" ]; then\n    eff_marker_st=$marker_st\n    if [ -z \"$eff_marker_st\" ]; then\n      eff_marker_st=\"unknown-legacy\"\n    fi\n    merged_marker_st=$(merge_nexus_storage \"$eff_marker_st\" \"$NEXUS_STORAGE\")\n    if [ \"$merged_marker_st\" != \"$marker_st\" ]; then\n      patch=$(printf '{\"metadata\":{\"resourceVersion\":\"%s\"},\"data\":{\"storage\":\"%s\"}}' \"$marker_rv\" \"$merged_marker_st\")\n      run_under_lease kubectl -n \"$NAMESPACE\" patch configmap ferrum-nexus-key-marker --type=merge -p \"$patch\" >/dev/null\n    fi\n  fi\n  if [ -n \"$cm_fp\" ]; then\n    eff_cm_st=$cm_st\n    if [ -z \"$eff_cm_st\" ]; then\n      eff_cm_st=\"unknown-legacy\"\n    fi\n    merged_cm_st=$(merge_nexus_storage \"$eff_cm_st\" \"$NEXUS_STORAGE\")\n    if [ \"$merged_cm_st\" != \"$cm_st\" ]; then\n      patch=$(printf '{\"metadata\":{\"resourceVersion\":\"%s\"},\"data\":{\"nexusStorage\":\"%s\"}}' \"$cm_rv\" \"$merged_cm_st\")\n      run_under_lease kubectl -n \"$NAMESPACE\" patch configmap \"$TARGET_BINDING_CM\" --type=merge -p \"$patch\" >/dev/null\n    fi\n  fi\n}\n");
        }
    }
    s.push_str("# Before anything is changed.\n");
    s.push_str("check_target_binding adopt\n");
    for r in &lay.releases {
        s.push_str(&check_release_call(&r.name));
    }
    if lay.config_file.is_some() {
        s.push_str(&check_config_map_call(false));
    }
    for (_, objects) in controlled {
        s.push_str(&check_calls(objects, false));
    }
    s.push('\n');
    let mut target_bound_emitted = false;
    let binding_doc = json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": TARGET_BINDING_CM,
            "namespace": lay.namespace,
            "labels": super::k8s_labels(ctx.eff),
        },
        "data": {
            "target": t.name,
        },
    })
    .to_string();
    let emit_target_binding = |out: &mut String| {
        out.push_str(&format!(
            "# Acquire the deployment Lease and establish target binding under the Lease watchdog (matching `ferrum-bastion deploy`, BST-5002/5210).\nacquire_lease\ncheck_target_binding adopt\nTARGET_BINDING_FILE=$(mktemp)\ncat >\"$TARGET_BINDING_FILE\" <<'BASTION_TARGET_EOF'\n{binding_doc}\nBASTION_TARGET_EOF\nrun_under_lease create_absent \"$TARGET_BINDING_FILE\"\ncheck_target_binding present\n"
        ));
    };
    for m in &lay.manifests {
        if m == "manifests/namespace.yaml" && lay.create_namespace {
            s.push_str("ensure_namespace_exists\n");
            if !target_bound_emitted {
                emit_target_binding(&mut s);
                target_bound_emitted = true;
            }
            s.push_str("reconcile_namespace\n");
            continue;
        }
        if !target_bound_emitted {
            emit_target_binding(&mut s);
            target_bound_emitted = true;
        }
        if nexus_eso.is_some() && m == "manifests/external-secrets.yaml" {
            s.push_str("check_nexus_eso_binding\ntransition_legacy_eso_nexus_pin\n");
        }
        if let Some((_, objects)) = controlled.iter().find(|(f, _)| f == m) {
            s.push_str(&format!("run_under_lease create_absent {}\n", sq(m)));
            s.push_str(&check_calls(objects, true));
        }
        s.push_str(&format!("run_under_lease apply -f {}\n", sq(m)));
    }
    if !target_bound_emitted {
        emit_target_binding(&mut s);
    }
    if has_nexus_release {
        if nexus_eso.is_some() {
            s.push_str("verify_nexus_eso_secret\n");
        } else {
            s.push_str("verify_nexus_key_against_binding\n");
        }
    }
    if lay.config_file.is_some() {
        let labels = super::k8s_labels(ctx.eff)
            .as_object()
            .map(|o| {
                o.iter()
                    .map(|(k, v)| sq(&format!("{k}={}", v.as_str().unwrap_or_default())))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        s.push_str(&format!(
            "# The resources ConfigMap, with the ownership labels: created when absent, checked again, then\n# updated.\nkubectl -n \"$NAMESPACE\" create configmap {CONFIG_MAP} --from-file=config.yaml=\"$CONFIG_DIR/config.yaml\" --dry-run=client -o yaml |\n  kubectl label --local -f - {labels} -o yaml >\"$CONFIG_DIR/edge-resources.yaml\"\nrun_under_lease create_absent \"$CONFIG_DIR/edge-resources.yaml\"\n{}run_under_lease apply -f \"$CONFIG_DIR/edge-resources.yaml\"\n",
            check_config_map_call(true)
        ));
    }
    for r in &lay.releases {
        // Read before `check_release`, which stays right before the upgrade it guards.
        s.push_str(&format!("helm_force_conflicts {}\n", sq(&r.name)));
        s.push_str(&check_release_call(&r.name));
        if r.product == "nexus" {
            if nexus_eso.is_some() {
                s.push_str(&format!(
                    "upgrade_nexus_release() {{\n  check_nexus_eso_secret_current\n  helm upgrade --install {} {} --namespace \"$NAMESPACE\" -f {} --set \"secretKeySecret=$NEXUS_PINNED_SECRET\" ${{HELM_FORCE:+--force-conflicts}} --labels {} --wait --timeout \"$HELM_TIMEOUT\"\n  check_nexus_eso_secret_current\n}}\nrun_under_lease upgrade_nexus_release\n",
                    sq(&r.name),
                    sq(&r.chart),
                    sq(&r.values),
                    sq(&owner)
                ));
            } else {
                s.push_str(&format!(
                    "upgrade_nexus_release() {{\n  check_nexus_key_current\n  helm upgrade --install {} {} --namespace \"$NAMESPACE\" -f {} ${{HELM_FORCE:+--force-conflicts}} --labels {} --wait --timeout \"$HELM_TIMEOUT\"\n  check_nexus_key_current\n}}\nrun_under_lease upgrade_nexus_release\n",
                    sq(&r.name),
                    sq(&r.chart),
                    sq(&r.values),
                    sq(&owner)
                ));
            }
        } else {
            // The Edge release in file mode carries the digest of the document this run applied.
            let config_digest = if lay.config_file.is_some() && r.product == "edge" {
                format!(" --set-string \"{CONFIG_SHA256_VALUE}=$EDGE_CONFIG_SHA256\"")
            } else {
                String::new()
            };
            s.push_str(&format!(
                "run_under_lease helm upgrade --install {} {} --namespace \"$NAMESPACE\" -f {}{config_digest} ${{HELM_FORCE:+--force-conflicts}} --labels {} --wait --timeout \"$HELM_TIMEOUT\"\n",
                sq(&r.name),
                sq(&r.chart),
                sq(&r.values),
                sq(&owner)
            ));
        }
    }
    s
}

/// Companion standalone uninstall script sharing `deploy.sh`'s `KUBE_CONTEXT`, `--kubeconfig`,
/// Helm environment stripping, and per-release ownership verification (keeps PVCs).
fn uninstall_script(ctx: &Context, t: &Target, lay: &Layout) -> String {
    let who = format!("{}/{}", ctx.stack(), ctx.env());
    let owner = super::owner_selector(ctx.eff);
    let (preamble, kc) = script_context_and_env(lay);
    let mut s = String::from("#!/usr/bin/env bash\n");
    s.push_str(&ctx.header(&t.name));
    s.push_str(
        "# Uninstalls the Helm releases of this directory WITHOUT Bastion (PersistentVolumeClaims are kept).\nset -euo pipefail\ncd \"$(dirname \"$0\")\"\n\n",
    );
    s.push_str(&preamble);
    s.push('\n');
    s.push_str(
        "# Match deploy.sh and the CLI runner: drop Helm cluster, namespace and driver overrides so\n# helm targets the exact context and kubeconfig selected here.\nunset HELM_NAMESPACE HELM_DRIVER HELM_DRIVER_SQL_CONNECTION_STRING\nfor _v in \"${!HELM_KUBE@}\"; do\n  unset \"$_v\"\ndone\nunset _v\n",
    );
    let lease = crate::exec::lease_name(ctx.stack(), ctx.env());
    let labels_json = super::k8s_labels(ctx.eff).to_string();
    s.push_str(&format!(
        "kubectl() {{ command kubectl --context \"$CONTEXT\" --request-timeout=\"$KUBECTL_TIMEOUT\"{kc} \"$@\"; }}\nhelm() {{ command helm --kube-context \"$CONTEXT\"{kc} \"$@\"; }}\n\n"
    ));
    s.push_str(&format!(
        "OWNER={}\nENV_NAME={}\nPROTECTED={}\nTARGET_NAME={}\nTARGET_BINDING_CM={}\nLEASE_NAME={}\nLEASE_HELD=0\nRELEASE_COUNT={}\nRELEASE_LABELS={}\nLABELS='{{.metadata.labels.bastion\\.ferrumedge\\.com/stack}}/{{.metadata.labels.bastion\\.ferrumedge\\.com/environment}}/{{.metadata.labels.bastion\\.ferrumedge\\.com/ownership}}'\nrefuse() {{ echo \"error: $*\" >&2; exit 1; }}\n",
        sq(&format!("{who}/managed")),
        sq(ctx.env()),
        sq(if ctx.eff.protected() { "true" } else { "false" }),
        sq(&t.name),
        sq(TARGET_BINDING_CM),
        sq(&lease),
        lay.releases.len().max(1),
        sq(&owner)
    ));
    s.push_str(&format!(
        "if [ \"${{BASTION_CONFIRM:-}}\" != \"$ENV_NAME\" ]; then\n  refuse \"Refusing to uninstall {who}: set BASTION_CONFIRM=$ENV_NAME (and BASTION_ALLOW_PROTECTED=1 for a protected environment)\"\nfi\nif [ \"$PROTECTED\" = \"true\" ] && [ \"${{BASTION_ALLOW_PROTECTED:-0}}\" != \"1\" ]; then\n  refuse \"Refusing to uninstall protected environment {who}: set BASTION_ALLOW_PROTECTED=1 in addition to BASTION_CONFIRM=$ENV_NAME\"\nfi\n"
    ));
    s.push_str("parse_duration_secs() {\n  local raw=$1 rem=$1 total=0 num unit\n  while [ -n \"$rem\" ]; do\n    if [[ \"$rem\" =~ ^([0-9]+)(h|m|s)(.*)$ ]]; then\n      num=${BASH_REMATCH[1]}\n      unit=${BASH_REMATCH[2]}\n      rem=${BASH_REMATCH[3]}\n      case \"$unit\" in\n        h) total=$((total + num * 3600)) ;;\n        m) total=$((total + num * 60)) ;;\n        s) total=$((total + num)) ;;\n      esac\n    else\n      refuse \"invalid HELM_TIMEOUT '$raw': expected Go duration such as 10m, 300s, or 1h30m\"\n    fi\n  done\n  [ \"$total\" -gt 0 ] || refuse \"invalid HELM_TIMEOUT '$raw': duration must be positive\"\n  printf '%s\\n' \"$total\"\n}\nHELM_TIMEOUT_SECS=$(parse_duration_secs \"$HELM_TIMEOUT\")\nKUBECTL_TIMEOUT_SECS=$(parse_duration_secs \"$KUBECTL_TIMEOUT\")\nLEASE_DURATION_SECONDS=$(( HELM_TIMEOUT_SECS * (RELEASE_COUNT + 2) ))\n[ \"$LEASE_DURATION_SECONDS\" -ge 600 ] || LEASE_DURATION_SECONDS=600\nLEASE_CALL_TIMEOUT=$((KUBECTL_TIMEOUT_SECS + 2))\n[ \"$LEASE_CALL_TIMEOUT\" -le 60 ] || LEASE_CALL_TIMEOUT=60\n[ \"$LEASE_CALL_TIMEOUT\" -ge 2 ] || LEASE_CALL_TIMEOUT=2\nLEASE_TMP_FILE=''\n");
    s.push_str(LEASE_SUPERVISION_HELPERS);
    s.push_str("LEASE_HOLDER=\"standalone-${TARGET_NAME}-$(date -u +%Y%m%dT%H%M%SZ)-$$-$(_lease_nonce)\"\n");
    s.push_str(&lease_api_helpers(&who, &labels_json, false));
    s.push_str("trap release_lease EXIT\n");
    s.push_str("list_legacy_crd() {\n  local kind=$1 out err_file err_msg rc=0\n  err_file=$(mktemp)\n  out=$(kubectl -n \"$NAMESPACE\" get \"$kind\" -l \"$RELEASE_LABELS\" -o name 2>\"$err_file\") || rc=$?\n  if [ \"$rc\" -ne 0 ]; then\n    if grep -qiE \"the server doesn't have a resource type|no matches for kind|could not find the requested resource\" \"$err_file\"; then\n      rm -f \"$err_file\"\n      return 0\n    fi\n    err_msg=$(cat \"$err_file\")\n    rm -f \"$err_file\"\n    refuse \"could not inspect legacy $kind objects in namespace $NAMESPACE (BST-5304): $err_msg\"\n  fi\n  rm -f \"$err_file\"\n  printf '%s' \"$out\"\n}\n");
    s.push_str(&format!(
        "# check_target_binding: refuse to uninstall workloads in a namespace bound to another target\n# (BST-5210) or carrying a foreign {TARGET_BINDING_CM} ConfigMap (BST-5304). An unbound legacy\n# namespace with owned resources requires BASTION_ADOPT_TARGET_BINDING=1 after verifying ownership.\ncheck_target_binding() {{\n  local got labels bound existing_rel existing_obj existing_es existing_cert\n  got=$(kubectl -n \"$NAMESPACE\" get configmap \"$TARGET_BINDING_CM\" --ignore-not-found -o \"jsonpath={{.metadata.name}}|$LABELS|{{.data.target}}\")\n  if [ -n \"$got\" ]; then\n    IFS='|' read -r _ labels bound <<<\"$got\"\n    if [ \"$labels\" != \"$OWNER\" ]; then\n      refuse \"ConfigMap $NAMESPACE/$TARGET_BINDING_CM exists and was not created by Bastion for {who} (BST-5304): nothing was removed\"\n    fi\n    if [ \"$bound\" != \"$TARGET_NAME\" ]; then\n      refuse \"namespace $NAMESPACE is bound to target '${{bound:-<unreadable>}}' for {who}, not '$TARGET_NAME' (BST-5210): nothing was removed\"\n    fi\n    return 0\n  fi\n  if [ \"${{BASTION_ADOPT_TARGET_BINDING:-0}}\" != \"1\" ]; then\n    existing_rel=$(helm list --namespace \"$NAMESPACE\" --deployed --failed --pending --uninstalling --uninstalled --selector \"$RELEASE_LABELS\" -q)\n    existing_obj=$(kubectl -n \"$NAMESPACE\" get configmap,secret,pvc -l \"$RELEASE_LABELS\" -o name)\n    existing_es=$(list_legacy_crd externalsecret.external-secrets.io)\n    existing_cert=$(list_legacy_crd certificate.cert-manager.io)\n    if [ -n \"$existing_rel\" ] || [ -n \"$existing_obj\" ] || [ -n \"$existing_es\" ] || [ -n \"$existing_cert\" ]; then\n      refuse \"namespace $NAMESPACE holds legacy untargeted Bastion resources for {who} without ConfigMap $TARGET_BINDING_CM (BST-5210): verify namespace ownership and re-run with BASTION_ADOPT_TARGET_BINDING=1\"\n    fi\n  fi\n}}\n"
    ));
    s.push_str(
        "# check_release NAME FILTER: refuse to uninstall any release lacking this stack environment's\n# ownership labels (BST-5302). A listing failure stops before anything is removed.\ncheck_release() {\n  local name=$1 filter=$2 all owned\n  all=$(helm list --namespace \"$NAMESPACE\" --deployed --failed --pending --uninstalling --uninstalled --filter \"$filter\" -q)\n  if ! grep -qxF -- \"$name\" <<<\"$all\"; then\n    return 0\n  fi\n  owned=$(helm list --namespace \"$NAMESPACE\" --deployed --failed --pending --uninstalling --uninstalled --filter \"$filter\" --selector \"$RELEASE_LABELS\" -q)\n  if grep -qxF -- \"$name\" <<<\"$owned\"; then\n    return 0\n  fi\n  refuse \"Helm release $NAMESPACE/$name exists and was not created by Bastion for ",
    );
    s.push_str(&who);
    s.push_str(
        " (it lacks the release labels $RELEASE_LABELS; BST-5302): nothing was removed\"\n}\n\n# Before anything is removed.\nacquire_lease\ncheck_target_binding\n",
    );
    for r in lay.releases.iter().rev() {
        s.push_str(&check_release_call(&r.name));
    }
    s.push('\n');
    for r in lay.releases.iter().rev() {
        s.push_str(&check_release_call(&r.name));
        s.push_str(&format!(
            "run_under_lease helm uninstall {} --namespace \"$NAMESPACE\" --ignore-not-found --wait --timeout \"$HELM_TIMEOUT\"\n",
            sq(&r.name)
        ));
    }
    s
}

pub fn render(ctx: &Context, t: &Target) -> Result<(Vec<RenderedFile>, Vec<Diagnostic>, String)> {
    let eff = ctx.eff;
    let (lay, mut diags) = layout(ctx, t)?;
    let mut files = Vec::new();
    if eff
        .products
        .edge
        .frontend_tls
        .as_ref()
        .is_some_and(|f| f.mode == TlsMode::CertManager)
    {
        return Err(BastionError::from_diagnostics(
            "unsupported frontend TLS mode",
            vec![Diagnostic::error("BST-4104", Category::Compatibility, "products.edge.frontendTls.mode cert-manager is not rendered (the stack has no host names for the Certificate)")
                .target(&t.name)
                .hint("issue the Certificate yourself and use frontendTls.mode: existing with kubernetesSecret")],
        ));
    }
    let mut charts_needed: Vec<&str> = Vec::new();
    for r in &lay.releases {
        let (prefix, overlay) = match r.product {
            "edge" => (
                gateway_chart(ctx)?,
                edge_values(
                    ctx,
                    t,
                    &lay,
                    &r.name,
                    r.edge_mode.unwrap_or("file"),
                    &mut diags,
                )?,
            ),
            "foundry" => (
                format!("{CHARTS}/ferrum-foundry"),
                foundry_values(ctx, t, &lay)?,
            ),
            "nexus" => (
                format!("{CHARTS}/ferrum-nexus"),
                nexus_values(ctx, t, &lay)?,
            ),
            _ => (
                format!("{CHARTS}/bastion-postgres"),
                postgres_values(ctx, t)?,
            ),
        };
        let errs = validate_values(&prefix, &r.name, &overlay)?;
        if !errs.is_empty() {
            return Err(BastionError::failure(
                "BST-4105",
                format!(
                    "generated values for release {} do not match the chart's values.schema.json",
                    r.name
                ),
            )
            .with_diagnostics(errs));
        }
        if !embedded::has_dir(&prefix) {
            diags.push(Diagnostic::warning("BST-4103", format!("chart {prefix} is not embedded in this build; values were rendered without it")).target(&t.name));
        }
        if !charts_needed.contains(&r.chart.as_str()) {
            charts_needed.push(&r.chart);
            files.extend(copy_bundle(&prefix, &r.chart, &[]));
        }
        files.push(yaml_file(ctx, &t.name, &r.values, &overlay)?);
    }
    if lay.create_namespace {
        let mut labels = k8s_labels(eff);
        for (k, v) in [
            ("pod-security.kubernetes.io/enforce", "restricted"),
            ("pod-security.kubernetes.io/enforce-version", "latest"),
            ("pod-security.kubernetes.io/warn", "restricted"),
            ("pod-security.kubernetes.io/audit", "restricted"),
        ] {
            labels[k] = json!(v);
        }
        let ns = json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": lay.namespace, "labels": labels}});
        files.push(yaml_file(ctx, &t.name, "manifests/namespace.yaml", &ns)?);
    }
    // The ExternalSecrets and Certificates, which deploy.sh checks for ownership as the CLI
    // does, parsed from the rendered text the way the CLI reads them.
    let mut controlled = Vec::new();
    for (file, docs) in [
        ("manifests/certificates.yaml", certificates(ctx, t, &lay)),
        (
            "manifests/external-secrets.yaml",
            external_secrets(ctx, &lay),
        ),
        (NETWORK_POLICIES, network_policies(ctx, &lay)),
    ] {
        if !lay.manifests.iter().any(|m| m == file) {
            continue;
        }
        let text = multi_doc(ctx, &t.name, &docs)?;
        controlled.push((
            file.to_string(),
            crate::exec::parse_rendered_objects(&text, &lay.namespace, file)?,
        ));
        files.push(RenderedFile::generated(file, text));
    }
    files.push(RenderedFile::script(
        "deploy.sh",
        deploy_script(ctx, t, &lay, &controlled),
    ));
    files.push(RenderedFile::script(
        "uninstall.sh",
        uninstall_script(ctx, t, &lay),
    ));
    Ok((files, diags, readme(ctx, t, &lay)))
}

fn readme(ctx: &Context, t: &Target, lay: &Layout) -> String {
    let eff = ctx.eff;
    let mut r = format!(
        "# {}/{}/{} (kubernetes)\n\nGenerated by ferrum-bastion {} for suite `{}`, profile `{}`.\nLock digest: `{}`.\nContext `{}`, namespace `{}`.\n\n",
        ctx.stack(),
        ctx.env(),
        t.name,
        crate::lock::BASTION_VERSION,
        eff.suite,
        eff.profile,
        ctx.lock.digest(),
        lay.context,
        lay.namespace
    );
    r.push_str("## Releases (install order)\n\n| Release | Chart | Values |\n|---|---|---|\n");
    for rel in &lay.releases {
        r.push_str(&format!(
            "| `{}` | `{}` | `{}` |\n",
            rel.name, rel.chart, rel.values
        ));
    }
    r.push_str("\n## Secrets\n\nSecret values are never written here. These Secrets must exist in the namespace before the\nreleases are installed (`ferrum-bastion deploy` creates the managed ones from `spec.secrets`):\n\n| Secret | Keys | Provided by |\n|---|---|---|\n");
    for s in &lay.secrets {
        let by = match &s.mode {
            K8sSecretMode::Managed => "Bastion (created if absent)".to_string(),
            K8sSecretMode::Adopted(n) => format!("your existing Secret `{n}`"),
            K8sSecretMode::External => {
                "external-secrets (`manifests/external-secrets.yaml`)".to_string()
            }
        };
        let keys = s
            .keys
            .iter()
            .map(|k| format!("`{}`", k.key))
            .collect::<Vec<_>>()
            .join(", ");
        r.push_str(&format!("| `{}` | {keys} | {by} |\n", s.effective_name()));
    }
    for g in &lay.generated_tls {
        r.push_str(&format!(
            "| `{}` | `tls.crt`, `tls.key`, `ca.crt` | Bastion (generated private CA) |\n",
            g.name
        ));
        if let Some(ca) = &g.ca_secret {
            r.push_str(&format!(
                "| `{ca}` | `ca.crt` | Bastion (CA of `{}`) |\n",
                g.name
            ));
        }
    }
    r.push_str("\nCreate Secrets with `kubectl create` or `kubectl apply --server-side`, never client-side\n`kubectl apply` (it copies the values into the last-applied-configuration annotation).\n");
    if lay.config_file.is_some() {
        r.push_str(&format!(
            "\nEdge runs in file mode: ConfigMap `{CONFIG_MAP}` (key `config.yaml`) holds `products.edge.configFile`.\n"
        ));
    }
    let clients: Vec<&str> = lay
        .releases
        .iter()
        .filter(|r| r.product == "foundry" || r.product == "nexus")
        .map(|r| r.name.as_str())
        .collect();
    if !clients.is_empty() {
        r.push_str("\n## Network access\n\nThe Foundry/Nexus NetworkPolicies admit only pods in this namespace labelled:\n\n");
        for c in &clients {
            r.push_str(&format!(
                "- `{}: \"true\"` (reach `{c}`)\n",
                client_label(c)
            ));
        }
        r.push_str("\nKubernetes unions NetworkPolicies: to admit your ingress controller, add your own NetworkPolicy\nselecting the release's pods (for example `app.kubernetes.io/instance: ferrum-nexus`) from its namespace.\n`kubectl port-forward` is not subject to NetworkPolicy.\n");
    }
    r.push_str("\n## Apply without Bastion\n\n```sh\n");
    if lay.config_file.is_some() {
        r.push_str("FERRUM_EDGE_CONFIG_FILE=/path/to/resources.yaml ");
    }
    let uninstall_env = if ctx.eff.protected() {
        format!("BASTION_CONFIRM={} BASTION_ALLOW_PROTECTED=1 ", ctx.env())
    } else {
        format!("BASTION_CONFIRM={} ", ctx.env())
    };
    r.push_str(&format!(
        "./deploy.sh      # KUBE_CONTEXT and HELM_TIMEOUT may override the defaults\n```\n\nRemove (PersistentVolumeClaims are kept):\n\n```sh\n{uninstall_env}./uninstall.sh   # KUBE_CONTEXT and HELM_TIMEOUT may override the defaults\n```\n"
    ));
    r
}

/// Read what a preserved Kubernetes render directory installs: releases from `values/*.yaml`,
/// Bastion-managed Secrets from `README.md`'s `## Secrets` table (falling back to well-known
/// Bastion Secret names in `values/*.yaml`), the Edge resources ConfigMap, `manifests/namespace.yaml`,
/// and ExternalSecrets/Certificates from `manifests/*.yaml`. Used so legacy state directories
/// written before per-attempt deployment records still remove and record everything the deployed
/// render installed when the stack layout changed afterwards.
pub fn deployed_inventory(
    dir: &Path,
    namespace: &str,
) -> Result<Option<crate::state::KubernetesRecord>> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let values_dir = dir.join("values");
    let manifests_dir = dir.join("manifests");
    if !values_dir.is_dir() && !manifests_dir.is_dir() {
        return Ok(None);
    }
    let mut release_names: Vec<String> = Vec::new();
    let mut config_map = false;
    let mut values_secrets: Vec<String> = Vec::new();
    let mut nexus_driver: Option<String> = None;
    if values_dir.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&values_dir)
            .map_err(|e| BastionError::io(values_dir.display(), e))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("yaml"))
            .collect();
        entries.sort();
        for p in entries {
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            release_names.push(stem.to_string());
            let text = std::fs::read_to_string(&p).map_err(|e| BastionError::io(p.display(), e))?;
            if let Ok(doc) = parse_yaml(&text, &p.display().to_string()) {
                if doc
                    .get("file")
                    .and_then(|f| f.get("existingConfigMap"))
                    .and_then(Value::as_str)
                    == Some(CONFIG_MAP)
                {
                    config_map = true;
                }
                if stem == "ferrum-nexus"
                    && let Some(drv) = doc
                        .get("database")
                        .and_then(|d| d.get("driver"))
                        .and_then(Value::as_str)
                {
                    nexus_driver = Some(drv.to_string());
                }
                collect_value_secrets(&doc, &mut values_secrets);
            }
        }
    }
    let order = |name: &str| match name {
        POSTGRES_RELEASE => 0,
        "ferrum-edge" | "ferrum-cp" => 1,
        "ferrum-dp" => 2,
        "ferrum-foundry" => 3,
        "ferrum-nexus" => 4,
        _ => 5,
    };
    let product = |name: &str| match name {
        POSTGRES_RELEASE => "postgres",
        "ferrum-foundry" => "foundry",
        "ferrum-nexus" => "nexus",
        _ => "edge",
    };
    release_names.sort_by(|a, b| order(a).cmp(&order(b)).then_with(|| a.cmp(b)));
    let helm_releases: Vec<crate::state::RecordedRelease> = release_names
        .iter()
        .map(|name| crate::state::RecordedRelease {
            name: name.clone(),
            product: product(name).to_string(),
        })
        .collect();

    let namespace_created = manifests_dir.join("namespace.yaml").is_file();
    let mut manifest_objects = Vec::new();
    if manifests_dir.is_dir() {
        let mut files: Vec<String> = std::fs::read_dir(&manifests_dir)
            .map_err(|e| BastionError::io(manifests_dir.display(), e))?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".yaml") && n != "namespace.yaml")
            .collect();
        files.sort();
        for name in files {
            let rel = format!("manifests/{name}");
            let path = dir.join(&rel);
            let text =
                std::fs::read_to_string(&path).map_err(|e| BastionError::io(path.display(), e))?;
            for o in crate::exec::parse_rendered_objects(&text, namespace, &rel)? {
                manifest_objects.push(crate::state::RecordedObject {
                    kind: o.kind,
                    resource: o.resource,
                    name: o.name,
                    produces: o.produces,
                });
            }
        }
    }

    let produced: Vec<&str> = manifest_objects
        .iter()
        .filter_map(|o| o.produces.as_deref())
        .collect();
    let mut secrets: Vec<String> = Vec::new();
    if let Ok(readme) = std::fs::read_to_string(dir.join("README.md"))
        && let Some(parsed) = parse_readme_bastion_secrets(&readme)
    {
        for s in parsed {
            if !produced.contains(&s.as_str()) && !secrets.contains(&s) {
                secrets.push(s);
            }
        }
    } else {
        const KNOWN_MANAGED: &[&str] = &[
            "ferrum-postgres-credentials",
            "ferrum-edge-credentials",
            secretplan::EDGE_DP_CREDENTIALS,
            "ferrum-edge-db",
            "ferrum-foundry-credentials",
            "ferrum-foundry-oauth2-proxy",
            "ferrum-nexus-credentials",
            "ferrum-nexus-db",
            ADMIN_TLS_SECRET,
            GRPC_TLS_SECRET,
            GRPC_CA_SECRET,
            FRONTEND_TLS_SECRET,
        ];
        for s in values_secrets {
            if KNOWN_MANAGED.contains(&s.as_str())
                && !produced.contains(&s.as_str())
                && !secrets.contains(&s)
            {
                secrets.push(s);
            }
        }
    }

    if helm_releases.is_empty()
        && secrets.is_empty()
        && !config_map
        && !namespace_created
        && manifest_objects.is_empty()
    {
        return Ok(None);
    }
    let has_pg = release_names.iter().any(|n| n == POSTGRES_RELEASE);
    let has_nexus = release_names.iter().any(|n| n == "ferrum-nexus");
    let nexus_storage = match nexus_driver.as_deref() {
        Some("sqlite") => Some("sqlite".to_string()),
        Some("postgres") if !has_pg => Some("referenced".to_string()),
        Some(_) => Some("unknown-legacy".to_string()),
        None if has_nexus => Some("unknown-legacy".to_string()),
        None => None,
    };
    Ok(Some(crate::state::KubernetesRecord {
        helm_releases,
        secrets,
        secret_keys: Default::default(),
        secret_fingerprints: Default::default(),
        external_nexus_key_fingerprint: None,
        external_nexus_eso_ref: None,
        config_map,
        namespace_created,
        manifest_objects,
        cluster_uid: None,
        nexus_storages: nexus_storage.iter().cloned().collect(),
        nexus_storage,
        nexus_storage_pending: false,
        postgres_pvc_uid: None,
    }))
}

fn collect_value_secrets(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                match k.as_str() {
                    "existingSecret" => {
                        if let Some(s) = val.as_str().filter(|s| !s.is_empty()) {
                            out.push(s.to_string());
                        } else if let Some(s) = val
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            out.push(s.to_string());
                        }
                    }
                    "secretName" => {
                        if let Some(s) = val.as_str().filter(|s| !s.is_empty()) {
                            out.push(s.to_string());
                        }
                    }
                    "caSecret" | "passwordSecret" | "secretKeyRef" | "secret" => {
                        if let Some(s) = val
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            out.push(s.to_string());
                        }
                    }
                    _ => {}
                }
                collect_value_secrets(val, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_value_secrets(item, out);
            }
        }
        _ => {}
    }
}

/// Extract Bastion-managed and generated TLS Secret names from the `## Secrets` table of a
/// rendered Kubernetes `README.md`. Returns `None` when no `## Secrets` section is present.
fn parse_readme_bastion_secrets(readme: &str) -> Option<Vec<String>> {
    let mut in_section = false;
    let mut out = Vec::new();
    for line in readme.lines() {
        let trimmed = line.trim();
        if trimmed == "## Secrets" {
            in_section = true;
            continue;
        }
        if in_section && trimmed.starts_with("## ") {
            break;
        }
        if !in_section || !trimmed.starts_with('|') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        // Markdown row: | `name` | keys | Provided by |  -> cols = ["", "`name`", "keys", "Provided by", ""]
        if cols.len() >= 4
            && cols[3].starts_with("Bastion (")
            && let Some(name) = cols[1].strip_prefix('`').and_then(|s| s.strip_suffix('`'))
            && !name.is_empty()
        {
            out.push(name.to_string());
        }
    }
    in_section.then_some(out)
}
