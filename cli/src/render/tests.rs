//! Render tests (golden tests live in cli/tests/golden.rs).

use super::kubernetes::{GRPC_CA_SECRET, GRPC_TLS_SECRET, GrpcTls, grpc_tls};
use crate::catalog::Catalog;
use crate::load::{effective, parse_document};
use crate::model::Effective;
use serde_json::{Value, json};

/// The effective `prod` environment of a cp-dp stack with `grpcTls` and `targets`.
fn cpdp(grpc: Value, targets: Value) -> Effective {
    let doc = json!({
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {"name": "demo", "organization": "acme"},
        "spec": {
            "suite": "2026.12.0",
            "profile": "distributed",
            "products": {"edge": {"mode": "cp-dp", "database": "edge", "grpcTls": grpc}},
            "databases": {"edge": {"engine": "postgres", "ownership": "referenced", "url": {"env": "DB_URL"}}},
            "secrets": {"edgeAdminJwt": {"env": "A"}, "edgeCpDpJwt": {"env": "B"}},
            "environments": [{"name": "prod", "targets": targets}]
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ferrum-stack.yaml");
    let loaded = parse_document(&serde_norway::to_string(&doc).unwrap(), &path).unwrap();
    effective(&loaded, &Catalog::load().unwrap(), "prod").unwrap()
}

fn k8s_all() -> Value {
    json!([{"name": "eks", "type": "kubernetes", "role": "all", "kubernetes": {"context": "a", "namespace": "ferrum"}}])
}

fn grpc(server: Option<&str>, dp_ca: Option<&str>) -> Option<GrpcTls> {
    Some(GrpcTls {
        server: server.map(Into::into),
        dp_ca: dp_ca.map(Into::into),
    })
}

/// The vendored chart mounts the whole `tls.dpGrpc` Secret into data-plane pods: it is never
/// the control plane's server Secret when a Kubernetes control plane holds that key.
#[test]
fn data_planes_never_mount_the_control_plane_key() {
    assert_eq!(
        grpc_tls(&cpdp(json!({"mode": "disabled"}), k8s_all())),
        None
    );
    assert_eq!(
        grpc_tls(&cpdp(json!({"mode": "generated"}), k8s_all())),
        grpc(Some(GRPC_TLS_SECRET), Some(GRPC_CA_SECRET))
    );
    let cm = json!({"mode": "cert-manager", "issuerRef": {"name": "ca"}});
    assert_eq!(
        grpc_tls(&cpdp(cm.clone(), k8s_all())),
        grpc(Some(GRPC_TLS_SECRET), None)
    );
    let mut with_ca = cm;
    with_ca["caKubernetesSecret"] = json!("cp-ca");
    assert_eq!(
        grpc_tls(&cpdp(with_ca, k8s_all())),
        grpc(Some(GRPC_TLS_SECRET), Some("cp-ca"))
    );
    let existing = json!({"mode": "existing", "kubernetesSecret": "cp-tls"});
    assert_eq!(
        grpc_tls(&cpdp(existing.clone(), k8s_all())),
        grpc(Some("cp-tls"), None)
    );
    let mut with_ca = existing.clone();
    with_ca["caKubernetesSecret"] = json!("cp-ca");
    assert_eq!(
        grpc_tls(&cpdp(with_ca, k8s_all())),
        grpc(Some("cp-tls"), Some("cp-ca"))
    );
    // Data planes of VM control planes: no Kubernetes pod holds a server key, so
    // kubernetesSecret is the trust Secret (BST-3074).
    let vm_cp = json!([
        {"name": "cp", "type": "vm", "role": "control-plane", "vm": {"hosts": [{"name": "cp1", "address": "10.0.0.1"}]}},
        {"name": "dp", "type": "kubernetes", "role": "data-plane", "kubernetes": {"context": "b", "namespace": "ferrum"}}
    ]);
    assert_eq!(
        grpc_tls(&cpdp(existing, vm_cp)),
        grpc(Some("cp-tls"), Some("cp-tls"))
    );
}

/// `group_vars/ferrum_dp/bastion.yml` of the first target of a cp-dp stack with `targets`.
fn vm_dp_group_vars(targets: Value) -> String {
    vm_group_vars_file(
        "distributed",
        json!({}),
        targets,
        "group_vars/ferrum_dp/bastion.yml",
    )
}

/// The rendered `file` of the first target of a cp-dp stack of `profile` with `targets`, whose
/// `products.edge` is extended with the fields of `edge`.
fn vm_group_vars_file(profile: &str, edge: Value, targets: Value, file: &str) -> String {
    let mut product = json!({"mode": "cp-dp", "database": "edge", "grpcTls": {"mode": "disabled"}});
    if let (Some(p), Some(extra)) = (product.as_object_mut(), edge.as_object()) {
        p.extend(extra.clone());
    }
    let doc = json!({
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {"name": "demo", "organization": "acme"},
        "spec": {
            "suite": "2026.12.0",
            "profile": profile,
            "products": {"edge": product},
            "databases": {"edge": {"engine": "postgres", "ownership": "referenced", "url": {"env": "DB_URL"}}},
            "secrets": {"edgeAdminJwt": {"env": "A"}, "edgeCpDpJwt": {"env": "B"}},
            "environments": [{"name": "dev", "targets": targets}]
        }
    });
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hosts.yml"), "all: {}\n").unwrap();
    let path = dir.path().join("ferrum-stack.yaml");
    let loaded = parse_document(&serde_norway::to_string(&doc).unwrap(), &path).unwrap();
    let catalog = Catalog::load().unwrap();
    let eff = effective(&loaded, &catalog, "dev").unwrap();
    let lock = crate::lock::compute(&loaded, &catalog).unwrap();
    let state = crate::state::StateDir::new(dir.path().join(".state"));
    let ctx = super::Context {
        loaded: &loaded,
        catalog: &catalog,
        eff: &eff,
        lock: &lock,
        state: &state,
        portable_state_display: false,
    };
    let (files, _, _) = super::vm::render(&ctx, &eff.env.targets[0]).unwrap();
    let found = files
        .iter()
        .find(|f| f.path.ends_with(file))
        .unwrap_or_else(|| panic!("no {file}"));
    String::from_utf8(found.contents.clone()).unwrap()
}

/// Bastion writes the data planes' CP gRPC URLs only when it can derive them from inline
/// control-plane hosts. An external inventory sets them itself, and an empty generated value
/// (playbook group_vars) would override it and fail the ferrum_edge role's input check.
#[test]
fn vm_data_planes_get_cp_urls_only_when_bastion_can_derive_them() {
    let inline = vm_dp_group_vars(json!([
        {"name": "fleet", "type": "vm", "role": "all", "vm": {"hosts": [
            {"name": "cp1", "address": "10.0.0.1", "groups": ["ferrum_cp"]},
            {"name": "dp1", "address": "10.0.1.1", "groups": ["ferrum_dp"]}
        ]}}
    ]));
    assert!(inline.contains("ferrum_edge_mode: dp"), "{inline}");
    assert!(
        inline.contains("ferrum_edge_cp_grpc_urls: http://10.0.0.1:50051"),
        "{inline}"
    );
    let external = vm_dp_group_vars(json!([
        {"name": "fleet", "type": "vm", "role": "all", "vm": {"inventoryFile": "hosts.yml"}}
    ]));
    assert!(external.contains("ferrum_edge_mode: dp"), "{external}");
    assert!(!external.contains("ferrum_edge_cp_grpc_urls"), "{external}");
}

/// `products.edge.dataPlane.configMaxStaleSeconds` / `configStaleAction` reach the VM data planes
/// as the `ferrum_edge` role's dedicated dp variables (as the Kubernetes renderer passes them to the
/// chart), never the control planes, and never by overriding `ferrum_edge_env` (a group's value
/// replaces the common one and an external inventory's data-plane `ferrum_edge_env`).
#[test]
fn vm_data_planes_get_the_data_plane_stale_settings() {
    let inline = json!([
        {"name": "fleet", "type": "vm", "role": "all", "vm": {"hosts": [
            {"name": "cp1", "address": "10.0.0.1", "groups": ["ferrum_cp"]},
            {"name": "dp1", "address": "10.0.1.1", "groups": ["ferrum_dp"]}
        ]}}
    ]);
    let external = json!([
        {"name": "fleet", "type": "vm", "role": "all", "vm": {"inventoryFile": "hosts.yml"}}
    ]);
    let both = json!({
        "logLevel": "info",
        "dataPlane": {"configMaxStaleSeconds": 7200, "configStaleAction": "readiness_only"}
    });
    for (targets, gv) in [(&inline, "group_vars"), (&external, "playbooks/group_vars")] {
        let dp = vm_group_vars_file(
            "distributed",
            both.clone(),
            targets.clone(),
            &format!("{gv}/ferrum_dp/bastion.yml"),
        );
        let dp: Value = serde_norway::from_str(&dp).unwrap();
        assert_eq!(
            dp["ferrum_edge_dp_config_max_stale_seconds"],
            json!(7200),
            "{dp}"
        );
        assert_eq!(
            dp["ferrum_edge_dp_config_stale_action"],
            json!("readiness_only"),
            "{dp}"
        );
        assert!(dp.get("ferrum_edge_env").is_none(), "{dp}");
        for file in ["all", "ferrum_cp"] {
            let other = vm_group_vars_file(
                "distributed",
                both.clone(),
                targets.clone(),
                &format!("{gv}/{file}/bastion.yml"),
            );
            assert!(!other.contains("ferrum_edge_dp_config"), "{other}");
            assert!(!other.contains("FERRUM_DP_CONFIG"), "{other}");
        }
    }

    // Only the time limit set in the stack; the distributed profile's default action (Edge's own
    // default) is passed as on Kubernetes.
    let dp = vm_group_vars_file(
        "distributed",
        json!({"dataPlane": {"configMaxStaleSeconds": 1200}}),
        inline.clone(),
        "group_vars/ferrum_dp/bastion.yml",
    );
    let dp: Value = serde_norway::from_str(&dp).unwrap();
    assert_eq!(
        dp["ferrum_edge_dp_config_max_stale_seconds"],
        json!(1200),
        "{dp}"
    );
    assert_eq!(
        dp["ferrum_edge_dp_config_stale_action"],
        json!("fail_closed"),
        "{dp}"
    );

    // Neither set (the hybrid profile has no default; or only replicas): Edge keeps its defaults.
    for edge in [json!({}), json!({"dataPlane": {"replicas": 2}})] {
        let dp = vm_group_vars_file(
            "hybrid",
            edge,
            inline.clone(),
            "group_vars/ferrum_dp/bastion.yml",
        );
        assert!(!dp.contains("ferrum_edge_dp_config"), "{dp}");
    }
    // Only the action, on a profile without defaults.
    let dp = vm_group_vars_file(
        "hybrid",
        json!({"dataPlane": {"configStaleAction": "readiness_only"}}),
        inline,
        "group_vars/ferrum_dp/bastion.yml",
    );
    let dp: Value = serde_norway::from_str(&dp).unwrap();
    assert_eq!(
        dp["ferrum_edge_dp_config_stale_action"],
        json!("readiness_only"),
        "{dp}"
    );
    assert!(
        dp.get("ferrum_edge_dp_config_max_stale_seconds").is_none(),
        "{dp}"
    );
}

/// `group_vars/all/bastion.yml` of a VM target (one control-plane host, one data-plane host) of
/// a stack whose Edge runs in `mode` with `grpcTls.mode: disabled`.
fn vm_all_group_vars(mode: &str, protected: bool) -> String {
    let edge = json!({"mode": mode, "database": "edge", "grpcTls": {"mode": "disabled"}});
    let doc = json!({
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {"name": "demo", "organization": "acme"},
        "spec": {
            "suite": "2026.12.0",
            "profile": "distributed",
            "products": {"edge": edge},
            "databases": {"edge": {"engine": "postgres", "ownership": "referenced", "url": {"env": "DB_URL"}}},
            "secrets": {"edgeAdminJwt": {"env": "A"}, "edgeCpDpJwt": {"env": "B"}},
            "environments": [{"name": "dev", "protected": protected, "targets": [
                {"name": "fleet", "type": "vm", "role": "all", "vm": {"hosts": [
                    {"name": "cp1", "address": "10.0.0.1", "groups": ["ferrum_cp"]},
                    {"name": "dp1", "address": "10.0.1.1", "groups": ["ferrum_dp"]}
                ]}}
            ]}]
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ferrum-stack.yaml");
    let loaded = parse_document(&serde_norway::to_string(&doc).unwrap(), &path).unwrap();
    let catalog = Catalog::load().unwrap();
    let eff = effective(&loaded, &catalog, "dev").unwrap();
    let lock = crate::lock::compute(&loaded, &catalog).unwrap();
    let state = crate::state::StateDir::new(dir.path().join(".state"));
    let ctx = super::Context {
        loaded: &loaded,
        catalog: &catalog,
        eff: &eff,
        lock: &lock,
        state: &state,
        portable_state_display: false,
    };
    let (files, _, _) = super::vm::render(&ctx, &eff.env.targets[0]).unwrap();
    let file = files
        .iter()
        .find(|f| f.path.ends_with("group_vars/all/bastion.yml"))
        .unwrap_or_else(|| panic!("no group_vars/all"));
    String::from_utf8(file.contents.clone()).unwrap()
}

/// Edge refuses plaintext CP/DP gRPC on non-loopback addresses without
/// FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT on both sides; with gRPC TLS disabled (non-protected only,
/// BST-3033) Bastion sets it for VM hosts, as the Kubernetes path sets grpc.allowPlaintext. #34.
#[test]
fn vm_cp_dp_without_grpc_tls_opts_in_to_plaintext() {
    let cpdp = vm_all_group_vars("cp-dp", false);
    assert!(
        cpdp.contains("FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT: 'true'")
            || cpdp.contains("FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT: \"true\""),
        "{cpdp}"
    );
    let db = vm_all_group_vars("database", false);
    assert!(!db.contains("FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT"), "{db}");
    let protected = vm_all_group_vars("cp-dp", true);
    assert!(
        !protected.contains("FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT"),
        "{protected}"
    );
}

/// The rendered Edge values of a `profile` stack's Kubernetes target (the enterprise stack of
/// issue #27), with `products.edge` set to `edge`.
fn profile_edge_values(profile: &str, edge: Value) -> Value {
    let doc = json!({
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {"name": "shop", "organization": "example"},
        "spec": {
            "suite": "2026.12.0",
            "profile": profile,
            "products": {"edge": edge, "foundry": {"enabled": false}, "nexus": {"enabled": false}},
            "databases": {"edge": {"engine": "postgres", "ownership": "referenced", "url": {"env": "QA_DB_URL"}}},
            "secrets": {"edgeAdminJwt": {"env": "QA_ADMIN_JWT"}, "edgeMetricsBearer": {"env": "QA_METRICS"}},
            "observability": {"prometheus": {"serviceMonitor": false}},
            "environments": [{"name": "production", "protected": true, "targets": [
                {"name": "eu-west", "type": "kubernetes", "kubernetes": {"context": "local-only", "namespace": "ferrum"}}
            ]}]
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ferrum-stack.yaml");
    let loaded = parse_document(&serde_norway::to_string(&doc).unwrap(), &path).unwrap();
    let catalog = Catalog::load().unwrap();
    let eff = effective(&loaded, &catalog, "production").unwrap();
    let lock = crate::lock::compute(&loaded, &catalog).unwrap();
    let state = crate::state::StateDir::new(dir.path().join(".state"));
    let ctx = super::Context {
        loaded: &loaded,
        catalog: &catalog,
        eff: &eff,
        lock: &lock,
        state: &state,
        portable_state_display: false,
    };
    let (files, _, _) = super::kubernetes::render(&ctx, &eff.env.targets[0]).unwrap();
    let found = files
        .iter()
        .find(|f| f.path.ends_with("values/ferrum-edge.yaml"))
        .unwrap_or_else(|| panic!("no Edge values"));
    let text = String::from_utf8(found.contents.clone()).unwrap();
    crate::util::parse_yaml(&text, "ferrum-edge.yaml").unwrap()
}

/// The enterprise profile's Edge footprint (issue #27): the CLI renders the disruption budget and
/// the soft zone spread of the hand-install values (`kubernetes/helm/values-profiles/enterprise`)
/// for its 3 replicas, so one voluntary disruption is allowed at a time; the spread selects the
/// release's pods by the chart's selector labels; other replica counts keep one disruption at a
/// time (the chart renders no budget below 2 replicas). Air-gapped is "as enterprise"; other
/// profiles keep the chart's defaults.
#[test]
fn enterprise_edge_allows_one_disruption_and_prefers_zones() {
    let hand = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../kubernetes/helm/values-profiles/enterprise/ferrum-edge.yaml"),
    )
    .unwrap();
    let hand = crate::util::parse_yaml(&hand, "enterprise/ferrum-edge.yaml").unwrap();
    let v = profile_edge_values("enterprise", json!({}));
    assert_eq!(v["replicaCount"], 3, "{v:#}");
    assert_eq!(v["replicaCount"], hand["replicaCount"], "{v:#}");
    assert_eq!(
        v["podDisruptionBudget"], hand["podDisruptionBudget"],
        "{v:#}"
    );
    assert_eq!(
        v["podDisruptionBudget"],
        json!({"enabled": true, "minAvailable": 2})
    );
    assert_eq!(
        v["topologySpreadConstraints"], hand["topologySpreadConstraints"],
        "{v:#}"
    );
    assert_eq!(
        v["topologySpreadConstraints"][0]["labelSelector"]["matchLabels"],
        json!({"app.kubernetes.io/name": "ferrum-gateway", "app.kubernetes.io/instance": "ferrum-edge"})
    );
    for (replicas, min_available) in [(5, 4), (2, 1), (1, 1)] {
        let v = profile_edge_values("enterprise", json!({"replicas": replicas}));
        assert_eq!(v["replicaCount"], replicas, "{v:#}");
        assert_eq!(
            v["podDisruptionBudget"]["minAvailable"], min_available,
            "{v:#}"
        );
    }
    let gapped = profile_edge_values("air-gapped", json!({}));
    assert_eq!(gapped["replicaCount"], 3, "{gapped:#}");
    assert_eq!(gapped["podDisruptionBudget"], hand["podDisruptionBudget"]);
    assert_eq!(
        gapped["topologySpreadConstraints"],
        hand["topologySpreadConstraints"]
    );
    let other = profile_edge_values("api-management", json!({}));
    assert!(other.get("podDisruptionBudget").is_none(), "{other:#}");
    assert!(
        other.get("topologySpreadConstraints").is_none(),
        "{other:#}"
    );
}

/// The rendered files of the first (Kubernetes) target of a distributed stack: Foundry uses the
/// control plane's admin API, and `secrets` replaces the stack secrets.
fn k8s_cpdp_files(secrets: Value) -> std::collections::BTreeMap<String, String> {
    let doc = json!({
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {"name": "demo", "organization": "acme"},
        "spec": {
            "suite": "2026.12.0",
            "profile": "distributed",
            "products": {
                "edge": {"admin": {"tls": {"mode": "generated"}}, "dataPlane": {"replicas": 2}},
                "foundry": {"enabled": true, "authMode": "trusted-proxy"}
            },
            "databases": {"edge": {"engine": "postgres", "ownership": "referenced", "url": {"env": "DB_URL"}}},
            "secrets": secrets,
            "environments": [{"name": "prod", "targets": k8s_all()}]
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ferrum-stack.yaml");
    let loaded = parse_document(&serde_norway::to_string(&doc).unwrap(), &path).unwrap();
    let catalog = Catalog::load().unwrap();
    let eff = effective(&loaded, &catalog, "prod").unwrap();
    let lock = crate::lock::compute(&loaded, &catalog).unwrap();
    let state = crate::state::StateDir::new(dir.path().join(".state"));
    let ctx = super::Context {
        loaded: &loaded,
        catalog: &catalog,
        eff: &eff,
        lock: &lock,
        state: &state,
        portable_state_display: false,
    };
    let (files, _, _) = super::kubernetes::render(&ctx, &eff.env.targets[0]).unwrap();
    files
        .into_iter()
        .map(|f| (f.path.clone(), String::from_utf8(f.contents).unwrap()))
        .collect()
}

fn yaml(files: &std::collections::BTreeMap<String, String>, path: &str) -> Value {
    let text = files
        .get(path)
        .unwrap_or_else(|| panic!("{path} not rendered: {:?}", files.keys()));
    crate::util::parse_yaml(text, path).unwrap()
}

/// A data plane holds no credential that authorizes writes on the control plane and has no
/// network path to its admin API: its admin JWT key is its own, it never mounts the admin TLS
/// Secret (and its private key), and the control plane admits it on the gRPC port only.
#[test]
fn data_planes_hold_no_control_plane_admin_credential_or_path() {
    for secrets in [
        // Profile default: edgeDpAdminJwt generated.
        json!({"foundryTrustedProxy": {"generate": {}}}),
        json!({"edgeAdminJwt": {"env": "A"}, "edgeCpDpJwt": {"env": "B"}, "edgeDpAdminJwt": {"env": "C"}, "foundryTrustedProxy": {"env": "D"}}),
    ] {
        let files = k8s_cpdp_files(secrets.clone());
        let cp = yaml(&files, "values/ferrum-cp.yaml");
        let dp = yaml(&files, "values/ferrum-dp.yaml");
        let cp_jwt = &cp["admin"]["jwtSecret"]["existingSecret"];
        let dp_jwt = &dp["admin"]["jwtSecret"]["existingSecret"];
        assert_eq!(cp_jwt["name"], "ferrum-edge-credentials", "{secrets}");
        assert_eq!(dp_jwt["name"], "ferrum-edge-dp-credentials", "{secrets}");
        assert_eq!(dp_jwt["key"], "admin-jwt-secret", "{secrets}");
        // The control plane keeps admin TLS; the data plane mounts no admin TLS Secret and
        // keeps its plaintext admin listener on loopback (no Service, no bind address).
        assert_eq!(cp["tls"]["admin"]["secretName"], "ferrum-edge-admin-tls");
        assert!(dp["tls"].get("admin").is_none(), "{dp:#}");
        assert!(
            dp.get("ports").and_then(|p| p.get("adminHttp")).is_none(),
            "{dp:#}"
        );
        assert!(dp["admin"].get("bindAddress").is_none(), "{dp:#}");
        assert!(dp["admin"].get("service").is_none(), "{dp:#}");
        // The chart's policy admits only Foundry to the CP (admin and gRPC ports)...
        let peers = cp["networkPolicy"]["allowedPodSelectors"]
            .as_array()
            .unwrap();
        assert_eq!(
            peers,
            &vec![json!({"matchLabels": {"app.kubernetes.io/instance": "ferrum-foundry"}})],
            "{cp:#}"
        );
        // ...and Bastion's admits the data planes to 50051 only.
        let text = &files["manifests/network-policies.yaml"];
        let objects = crate::exec::parse_rendered_objects(text, "ferrum", "np").unwrap();
        assert_eq!(objects.len(), 1);
        let np = &objects[0].doc;
        assert_eq!(np["kind"], "NetworkPolicy");
        assert_eq!(
            np["spec"]["podSelector"]["matchLabels"],
            json!({"app.kubernetes.io/name": "ferrum-gateway", "app.kubernetes.io/instance": "ferrum-cp"})
        );
        assert_eq!(
            np["spec"]["ingress"],
            json!([{
                "from": [{"podSelector": {"matchLabels": {"app.kubernetes.io/instance": "ferrum-dp"}}}],
                "ports": [{"protocol": "TCP", "port": 50051}],
            }])
        );
        assert!(
            files["deploy.sh"].contains("apply -f manifests/network-policies.yaml"),
            "deploy.sh does not apply the policy"
        );
    }
}
