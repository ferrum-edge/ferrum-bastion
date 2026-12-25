//! `examples/kubernetes-evaluation`, the Kubernetes quick start, must deploy to a basic cluster:
//! nothing in its render or plan may need a load balancer, an operator or a registry.
//! `tests/release/test_kubernetes_docs.py` renders the charts themselves with Helm.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Fixture, examples_dir};
use ferrum_bastion::runner::FakeRunner;
use serde_json::Value;

/// The shipped example itself, not a copy kept beside the fixtures.
fn example() -> Fixture {
    let f = Fixture::new("local-compose");
    std::fs::copy(
        examples_dir().join("kubernetes-evaluation/ferrum-stack.yaml"),
        f.stack(),
    )
    .unwrap();
    f
}

#[test]
fn renders_without_cluster_add_ons() {
    let f = example();
    let (code, doc) = f.json(&FakeRunner::new(), &["validate"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["diagnostics"], serde_json::json!([]), "{doc:#}");
    f.lock();
    let out = f.root().join("rendered");
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &[
            "render",
            "--env",
            "evaluation",
            "--out",
            &out.display().to_string(),
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["diagnostics"], serde_json::json!([]), "{doc:#}");
    let target = std::path::PathBuf::from(doc["targets"][0]["dir"].as_str().unwrap());

    let edge: Value = serde_norway::from_str(
        &std::fs::read_to_string(target.join("values/ferrum-edge.yaml")).unwrap(),
    )
    .unwrap();
    assert_eq!(edge["service"]["type"], "ClusterIP");
    assert_eq!(edge.get("metrics"), None, "a ServiceMonitor needs its CRD");
    let mut names: Vec<_> = std::fs::read_dir(target.join("manifests"))
        .unwrap()
        .chain(std::fs::read_dir(target.join("values")).unwrap())
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "ferrum-edge.yaml",
            "ferrum-foundry.yaml",
            "ferrum-postgres.yaml",
            "namespace.yaml"
        ],
        "no ExternalSecret, Certificate or Nexus image"
    );
}

#[test]
fn plans_the_whole_deployment() {
    let f = example();
    f.lock();
    let (code, plan) = f.json(&FakeRunner::new(), &["plan", "--env", "evaluation"]);
    assert_eq!(code, 0, "{plan:#}");
    let actions: Vec<_> = plan["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "cluster/preflight",
            "cluster/namespace",
            "cluster/lease",
            "cluster/secrets",
            "cluster/database",
            "cluster/edge",
            "cluster/foundry",
            "cluster/verify"
        ]
    );
}
