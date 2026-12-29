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
    k8s_cpdp_files_with(json!({}), secrets)
}

/// [`k8s_cpdp_files`] with `products` merged into the stack's.
fn k8s_cpdp_files_with(
    products: Value,
    secrets: Value,
) -> std::collections::BTreeMap<String, String> {
    let mut doc = json!({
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
    crate::util::deep_merge(&mut doc["spec"]["products"], &products, "", &|_: &str| {
        false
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

/// Render contract, sections 3.1 and 3.4: the HTTP/3 port and sysctl go to the releases with a
/// proxy listener, and a declared SMTP password is in the Secret whether or not the chart uses it.
#[test]
fn conditional_chart_values_follow_the_render_contract() {
    let external = |key: &str| json!({"externalSecret": {"storeName": "store", "remoteKey": key}});
    let names = [
        "edgeAdminJwt",
        "edgeCpDpJwt",
        "edgeDpAdminJwt",
        "edgeBasicAuthHmac",
        "edgeMetricsBearer",
        "foundryTrustedProxy",
        "nexusSecretKey",
        "nexusSmtpPassword",
    ];
    let secrets: serde_json::Map<String, Value> =
        names.iter().map(|n| (n.to_string(), external(n))).collect();
    for username in [None, Some("mailer")] {
        let mut smtp = json!({"host": "smtp.example.com", "from": "portal@example.com"});
        if let Some(u) = username {
            smtp["username"] = json!(u);
        }
        let products = json!({
            "edge": {"http3": true, "frontendTls": {"mode": "generated"}},
            "nexus": {"enabled": true, "database": "edge", "publicUrl": "https://portal.example.com",
                      "image": {"reference": format!("registry.example.com/nexus@sha256:{}", "1".repeat(64))},
                      "smtp": smtp},
        });
        let files = k8s_cpdp_files_with(products, Value::Object(secrets.clone()));

        let dp = yaml(&files, "values/ferrum-dp.yaml");
        assert_eq!(dp["ports"]["proxyHttps"], 443, "{dp:#}");
        assert_eq!(dp["service"]["httpsPort"], 443, "{dp:#}");
        assert!(dp["podSecurityContext"]["sysctls"].is_array(), "{dp:#}");
        let cp = yaml(&files, "values/ferrum-cp.yaml");
        assert!(cp["ports"].get("proxyHttps").is_none(), "{cp:#}");
        assert!(cp["service"].get("httpsPort").is_none(), "{cp:#}");
        assert!(cp.get("podSecurityContext").is_none(), "{cp:#}");

        assert!(
            files["manifests/external-secrets.yaml"].contains("smtp-password"),
            "username {username:?}"
        );
        let nexus = yaml(&files, "values/ferrum-nexus.yaml");
        assert_eq!(
            nexus["smtp"].get("passwordSecret").is_some(),
            username.is_some(),
            "{nexus:#}"
        );
    }
}

/// A render of `files` (path, contents, executable), with the manifest listing them.
#[cfg(unix)]
fn target_render(files: &[(&str, &str, bool)]) -> super::TargetRender {
    let mut out: Vec<super::RenderedFile> = files
        .iter()
        .map(|(path, contents, executable)| super::RenderedFile {
            path: (*path).into(),
            contents: contents.as_bytes().to_vec(),
            executable: *executable,
            generated: false,
        })
        .collect();
    let sums: Value = files
        .iter()
        .map(|(p, c, _)| (p.to_string(), json!(crate::util::sha256_hex(c.as_bytes()))))
        .collect::<serde_json::Map<_, _>>()
        .into();
    out.push(super::RenderedFile::generated(
        super::MANIFEST_FILE,
        json!({"files": sums}).to_string(),
    ));
    out.sort_by(|a, b| a.path.cmp(&b.path));
    super::TargetRender {
        target: "t".into(),
        target_type: crate::model::TargetType::Compose,
        files: out,
        diagnostics: Vec::new(),
    }
}

/// Every entry below `dir`: file type, mode, contents and inode (a replaced file has a new one).
#[cfg(unix)]
fn tree(dir: &std::path::Path) -> std::collections::BTreeMap<String, (String, u32, Vec<u8>, u64)> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut out = std::collections::BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            if m.is_dir() {
                todo.push(p);
                continue;
            }
            out.insert(
                p.strip_prefix(dir).unwrap().display().to_string(),
                (
                    format!("{:?}", m.file_type().is_symlink()),
                    m.permissions().mode() & 0o7777,
                    std::fs::read(&p).unwrap(),
                    m.ino(),
                ),
            );
        }
    }
    out
}

#[cfg(unix)]
#[test]
fn a_repeat_render_replaces_only_what_differs() {
    use super::write_target_dir;
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("t");
    let files = [
        ("a.txt", "a", false),
        ("charts/x/values.yaml", "v: 1", false),
        ("deploy.sh", "#!/bin/sh", true),
        ("gone/later.txt", "l", false),
        ("z.txt", "z", false),
    ];
    let first = target_render(&files);
    write_target_dir(&dir, &first).unwrap();
    // Not Bastion's: kept.
    std::fs::write(dir.join("terraform.tfstate"), "state").unwrap();
    let before = tree(&dir);
    write_target_dir(&dir, &first).unwrap();
    assert_eq!(tree(&dir), before, "an identical render writes nothing");

    // What differs from the render in any way is repaired; the rest is left alone.
    let expect_repaired = |changed: &[&str]| {
        write_target_dir(&dir, &first).unwrap();
        let after = tree(&dir);
        assert_eq!(
            after.keys().collect::<Vec<_>>(),
            before.keys().collect::<Vec<_>>()
        );
        for (p, old) in &before {
            let new = &after[p];
            assert_eq!((&new.0, new.1, &new.2), (&old.0, old.1, &old.2), "{p}");
            if !changed.contains(&p.as_str()) {
                assert_eq!(new.3, old.3, "{p} was replaced");
            }
        }
    };
    std::fs::write(dir.join("a.txt"), "b").unwrap(); // same length
    expect_repaired(&["a.txt"]);
    std::fs::set_permissions(dir.join("deploy.sh"), PermissionsExt::from_mode(0o644)).unwrap();
    expect_repaired(&["a.txt", "deploy.sh"]);
    // A symlink to a file with the right content is not the rendered file.
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::write(&elsewhere, "z").unwrap();
    std::fs::remove_file(dir.join("z.txt")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join("z.txt")).unwrap();
    expect_repaired(&["a.txt", "deploy.sh", "z.txt"]);
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "z");
    // A second link: the file here is replaced, the other one is not Bastion's.
    std::fs::hard_link(dir.join("z.txt"), tmp.path().join("second")).unwrap();
    let linked = tree(&dir)["z.txt"].3;
    expect_repaired(&["a.txt", "deploy.sh", "z.txt"]);
    assert_ne!(tree(&dir)["z.txt"].3, linked);
    // A render that was cut off: some files missing, one half written.
    std::fs::remove_dir_all(dir.join("charts")).unwrap();
    std::fs::write(dir.join("gone/later.txt"), "").unwrap();
    expect_repaired(&[
        "a.txt",
        "deploy.sh",
        "z.txt",
        "charts/x/values.yaml",
        "gone/later.txt",
    ]);

    // Obsolete files go, a directory may become a file and a file a directory: the result is
    // that of a clean render, plus what is not Bastion's.
    let second = target_render(&[
        ("a.txt/nested", "n", false),
        ("deploy.sh", "#!/bin/sh", true),
        ("gone", "now a file", false),
        ("z.txt", "z2", false),
    ]);
    write_target_dir(&dir, &second).unwrap();
    let clean = tmp.path().join("clean");
    write_target_dir(&clean, &second).unwrap();
    let plain = |d: &std::path::Path| {
        let mut t = tree(d);
        t.remove("terraform.tfstate");
        t.into_iter()
            .map(|(p, (l, m, c, _))| (p, l, m, c))
            .collect::<Vec<_>>()
    };
    assert_eq!(plain(&dir), plain(&clean));
    assert!(dir.join("terraform.tfstate").is_file());
}

/// Scoped renders (deploy, provision) also leave their unchanged files alone, and end in the
/// same tree as a full one.
#[cfg(unix)]
#[test]
fn a_repeat_scoped_render_writes_nothing() {
    use super::{Context, RenderScope, write_target_scoped};
    let doc = json!({
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {"name": "demo", "organization": "acme"},
        "spec": {
            "suite": "2026.12.0",
            "profile": "custom",
            "products": {"edge": {"enabled": true, "mode": "file", "configFile": "gateway/resources.yaml"}},
            "secrets": {"edgeAdminJwt": {"env": "A"}},
            "environments": [{"name": "dev", "targets": [{"name": "fleet", "type": "vm", "region": "eu-west-1",
                "vm": {"hosts": [{"name": "a", "address": "10.0.0.1"}]},
                "infrastructure": {"provider": "aws", "ownership": "managed", "blueprint": "aws-vm-fleet"}}]}]
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("gateway")).unwrap();
    std::fs::write(
        tmp.path().join("gateway/resources.yaml"),
        "version: \"1\"\n",
    )
    .unwrap();
    let path = tmp.path().join("ferrum-stack.yaml");
    let loaded = parse_document(&serde_norway::to_string(&doc).unwrap(), &path).unwrap();
    let catalog = Catalog::load().unwrap();
    let eff = effective(&loaded, &catalog, "dev").unwrap();
    let lock = crate::lock::compute(&loaded, &catalog).unwrap();
    let state = crate::state::StateDir::new(tmp.path().join(".bastion"));
    let ctx = Context {
        eff: &eff,
        catalog: &catalog,
        lock: &lock,
        loaded: &loaded,
        state: &state,
        portable_state_display: false,
    };
    let t = &eff.env.targets[0];
    let dir = tmp.path().join("out");
    for scope in [RenderScope::Infra, RenderScope::App] {
        write_target_scoped(&dir, &ctx, t, scope).unwrap();
    }
    let before = tree(&dir);
    assert!(before.keys().any(|k| k.starts_with("infrastructure/")));
    assert!(before.contains_key(super::MANIFEST_FILE));
    for scope in [RenderScope::App, RenderScope::Infra] {
        write_target_scoped(&dir, &ctx, t, scope).unwrap();
        assert_eq!(tree(&dir), before, "{scope:?}");
    }

    // An infrastructure-only run under a newer suite keeps the application files, and says which
    // suite they were rendered from until an application render replaces them.
    let mut newer = eff.clone();
    newer.suite = "2099.01.0".into();
    let next = Context { eff: &newer, ..ctx };
    let suites = || {
        let text = std::fs::read_to_string(dir.join(super::MANIFEST_FILE)).unwrap();
        let m: serde_json::Value = serde_json::from_str(&text).unwrap();
        (
            m["suite"].as_str().unwrap().to_string(),
            super::suite_running_image(&dir, "10.0.0.1"),
        )
    };
    let old = Some("2026.12.0".to_string());
    for _ in 0..2 {
        write_target_scoped(&dir, &next, t, RenderScope::Infra).unwrap();
        assert_eq!(suites(), ("2099.01.0".into(), old.clone()));
    }
    write_target_scoped(&dir, &next, t, RenderScope::App).unwrap();
    assert_eq!(suites(), ("2099.01.0".into(), Some("2099.01.0".into())));

    // The baseline of an infrastructure-only run keeps the application of the last deployment that
    // succeeded, and its suite, whatever a later one that failed left in `deployed`.
    let (first, second) = (tmp.path().join("first"), tmp.path().join("second"));
    write_target_scoped(&dir, &ctx, t, RenderScope::App).unwrap();
    super::snapshot_files(&dir, None, RenderScope::App, &first).unwrap();
    for scope in [RenderScope::App, RenderScope::Infra] {
        write_target_scoped(&dir, &next, t, scope).unwrap();
    }
    assert_eq!(suites(), ("2099.01.0".into(), Some("2099.01.0".into())));
    super::snapshot_files(&dir, Some(&first), RenderScope::Infra, &second).unwrap();
    assert_eq!(super::suite_running_image(&second, "10.0.0.1"), old);
}

/// The files of a one-host Compose stack on suite 2026.12.0, rendered with `catalog`.
fn compose_files(catalog: &Catalog) -> std::collections::BTreeMap<String, String> {
    let doc = json!({
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {"name": "demo", "organization": "acme"},
        "spec": {
            "suite": "2026.12.0",
            "profile": "gateway",
            "environments": [{"name": "dev", "targets": [{"name": "local", "type": "compose"}]}]
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().display().to_string();
    let path = dir.path().join("ferrum-stack.yaml");
    let loaded = parse_document(&serde_norway::to_string(&doc).unwrap(), &path).unwrap();
    let eff = effective(&loaded, catalog, "dev").unwrap();
    let lock = crate::lock::compute(&loaded, catalog).unwrap();
    let state = crate::state::StateDir::new(dir.path().join(".state"));
    let ctx = super::Context {
        loaded: &loaded,
        catalog,
        eff: &eff,
        lock: &lock,
        state: &state,
        portable_state_display: false,
    };
    super::render_target(&ctx, &eff.env.targets[0])
        .unwrap()
        .files
        .into_iter()
        .filter_map(|f| {
            let text = String::from_utf8(f.contents).ok()?;
            Some((f.path, text.replace(&tmp, "<TMP>")))
        })
        .collect()
}

/// The bundle follows the current suite; a stack on another suite keeps the third-party images it
/// locked, in the files copied from the bundle too (ADR-0012), and its READMEs do not change.
#[test]
fn compose_files_name_the_third_party_images_of_the_locked_suite() {
    let mut catalog = Catalog::load().unwrap();
    let current = catalog.current_suite().unwrap().clone();
    let bundled = catalog.suite_images(&current).to_vec();
    let bundle = |file: &str| crate::embedded::text(&format!("containers/compose/{file}")).unwrap();
    // every pin of the current suite is in the bundle, or the replacement below would miss it
    for i in &bundled {
        assert!(
            bundle("compose.yaml").contains(&i.reference)
                || bundle("compose.production.yaml").contains(&i.reference),
            "{}",
            i.reference
        );
    }
    let mut own = bundled.clone();
    for i in &mut own {
        let (repository, _) = i.reference.split_once('@').unwrap();
        i.reference = format!("{repository}@sha256:{}", "7".repeat(64));
    }
    let pin = |catalog: &mut Catalog, images| {
        catalog
            .suites
            .get_mut("2026.12.0")
            .unwrap()
            .spec
            .dependencies = Some(crate::catalog::SuiteDependencies { images });
    };
    pin(&mut catalog, bundled.clone());
    let same = compose_files(&catalog);
    for file in ["compose.yaml", "compose.production.yaml"] {
        assert_eq!(same[file], bundle(file), "{file}");
    }

    // a promoted suite with other pins changes nothing else in a stack on the older one
    let mut promoted = catalog.clone();
    let mut next = current.clone();
    next.metadata.id = "2099.01.0".into();
    next.spec.dependencies = Some(crate::catalog::SuiteDependencies {
        images: own.clone(),
    });
    promoted.suites.insert(next.metadata.id.clone(), next);
    assert_eq!(promoted.current_suite().unwrap().metadata.id, "2099.01.0");
    let after = compose_files(&promoted);
    for file in ["README.md", "README.bundle.md", "bastion.env"] {
        assert_eq!(after[file], same[file], "{file}");
    }
    // and that suite's bundle has the same README: it names no pin that `sync` would move
    let readme = &same["README.bundle.md"];
    assert_eq!(readme, bundle("README.md"));
    for (product, version) in &current.spec.products {
        let v = catalog.product_version(&current, product).unwrap();
        assert!(!readme.contains(&v.commit[..7]), "{product} {version}");
        assert!(
            !readme.contains(&format!(":{version}")),
            "{product} {version}"
        );
    }
    let hex = |rest: &str| rest.starts_with(|c: char| c.is_ascii_hexdigit());
    assert!(!readme.split("sha256:").skip(1).any(hex));

    pin(&mut catalog, own.clone());
    let locked = compose_files(&catalog);
    let all = format!(
        "{}{}{}",
        locked["compose.yaml"], locked["compose.production.yaml"], locked["bastion.env"]
    );
    for (old, new) in bundled.iter().zip(&own) {
        assert!(!all.contains(&old.reference), "{}", old.reference);
        assert!(all.contains(&new.reference), "{}", new.reference);
    }
}
