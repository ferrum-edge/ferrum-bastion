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
    let doc = json!({
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {"name": "demo", "organization": "acme"},
        "spec": {
            "suite": "2026.12.0",
            "profile": "distributed",
            "products": {"edge": {"mode": "cp-dp", "database": "edge", "grpcTls": {"mode": "disabled"}}},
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
    let file = files
        .iter()
        .find(|f| f.path.ends_with("group_vars/ferrum_dp/bastion.yml"))
        .unwrap_or_else(|| panic!("no ferrum_dp group vars"));
    String::from_utf8(file.contents.clone()).unwrap()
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
