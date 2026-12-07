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
