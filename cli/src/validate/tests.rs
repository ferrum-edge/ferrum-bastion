//! Positive and negative tests for every semantic rule.

use super::*;
use crate::load::parse_document;
use crate::util::deep_merge;
use serde_json::{Value, json};
use std::path::Path;

struct Fixture {
    _dir: tempfile::TempDir,
    loaded: LoadedStack,
}

fn base() -> Value {
    json!({
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {"name": "demo", "organization": "acme"},
        "spec": {
            "suite": "2026.12.0",
            "profile": "custom",
            "products": {"edge": {"enabled": true, "mode": "file", "configFile": "gateway/resources.yaml"}},
            "secrets": {"edgeAdminJwt": {"generate": {}}},
            "environments": [
                {"name": "dev", "targets": [{"name": "local", "type": "compose"}]}
            ]
        }
    })
}

/// Apply a JSON merge-style patch (maps merge, arrays replace) to the base document.
fn fixture(patch: Value) -> Fixture {
    let mut doc = base();
    let atomic = |p: &str| {
        let parts: Vec<&str> = p.split('/').skip(1).collect();
        matches!(
            parts.as_slice(),
            ["spec", "secrets", _] | ["spec", "databases", _]
        )
    };
    deep_merge(&mut doc, &patch, "", &atomic);
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("gateway")).unwrap();
    std::fs::write(
        dir.path().join("gateway/resources.yaml"),
        "version: \"1\"\n",
    )
    .unwrap();
    let text = serde_norway::to_string(&doc).unwrap();
    let path = dir.path().join("ferrum-stack.yaml");
    std::fs::write(&path, &text).unwrap();
    let loaded = match parse_document(&text, &path) {
        Ok(l) => l,
        Err(e) => panic!("{e}: {:#?}\n{text}", e.diagnostics),
    };
    Fixture { _dir: dir, loaded }
}

fn errors(patch: Value) -> Vec<String> {
    let f = fixture(patch);
    let c = Catalog::load().unwrap();
    validate_stack(&f.loaded, &c, None)
        .into_iter()
        .filter(Diagnostic::is_error)
        .map(|d| d.code)
        .collect()
}

fn warnings(patch: Value) -> Vec<String> {
    let f = fixture(patch);
    let c = Catalog::load().unwrap();
    validate_stack(&f.loaded, &c, None)
        .into_iter()
        .filter(|d| !d.is_error())
        .map(|d| d.code)
        .collect()
}

fn has(codes: &[String], code: &str) -> bool {
    codes.iter().any(|c| c == code)
}

fn ok(patch: Value) {
    let e = errors(patch);
    assert!(e.is_empty(), "expected no errors, got {e:?}");
}

const DB_EDGE: &str = "postgres://edge";

fn database_mode() -> Value {
    json!({"spec": {
        "products": {"edge": {"mode": "database", "database": "edge"}},
        "databases": {"edge": {"engine": "postgres", "ownership": "managed"}},
        "secrets": {"postgresPassword": {"generate": {}}}
    }})
}

#[test]
fn baseline_is_valid() {
    ok(json!({}));
}

#[test]
fn backup_cannot_be_enabled() {
    // ADR-0011: nothing implements backups, so the setting must not look effective.
    assert!(has(
        &errors(json!({"spec": {"backup": {"enabled": true, "schedule": "0 3 * * *"}}})),
        "BST-3022"
    ));
    // Also when an environment override turns it on.
    assert!(has(
        &errors(json!({"spec": {"environments": [
            {"name": "dev", "targets": [{"name": "local", "type": "compose"}], "overrides": {"backup": {"enabled": true}}}
        ]}})),
        "BST-3022"
    ));
    ok(json!({"spec": {"backup": {"enabled": false}}}));
}

#[test]
fn nexus_image_cannot_differ_between_environments() {
    // The lockfile and render read the stack-level image only: an environment's own image would
    // never be locked or deployed.
    let mut p = k8s_api_mgmt(false);
    let e = errors(p.clone());
    assert!(!has(&e, "BST-3026"), "{e:?}");
    p["spec"]["environments"][0]["overrides"] = json!({"products": {"nexus": {"image": {
        "reference": "registry.example.com/ferrum/nexus@sha256:2222222222222222222222222222222222222222222222222222222222222222"
    }}}});
    let e = errors(p.clone());
    assert!(has(&e, "BST-3026"), "{e:?}");
    // Other Nexus settings may still differ per environment.
    p["spec"]["environments"][0]["overrides"] =
        json!({"products": {"nexus": {"allowPrivateUpstreams": false}}});
    let e = errors(p);
    assert!(!has(&e, "BST-3026"), "{e:?}");
}

#[test]
fn suite_must_exist() {
    assert!(has(
        &errors(json!({"spec": {"suite": "2099.01.0"}})),
        "BST-2001"
    ));
}

#[test]
fn planned_profile_refused_experimental_warned() {
    assert!(has(
        &errors(json!({"spec": {"profile": "mesh"}})),
        "BST-2010"
    ));
    let w = warnings(json!({"spec": {"profile": "air-gapped", "environments": [
        {"name": "dev", "targets": [{"name": "k", "type": "kubernetes", "kubernetes": {"context": "kind-x", "namespace": "ferrum"}}]}
    ]}}));
    assert!(has(&w, "BST-2011"), "{w:?}");
}

#[test]
fn profile_must_support_target_type() {
    // gateway supports compose; api-management does not support vm
    let e = errors(
        json!({"spec": {"profile": "api-management", "environments": [
            {"name": "dev", "targets": [{"name": "h", "type": "vm", "vm": {"hosts": [{"name": "a", "address": "10.0.0.1"}]}}]}
        ]}}),
    );
    assert!(has(&e, "BST-2012"), "{e:?}");
}

#[test]
fn experimental_target_warned_planned_provider_refused() {
    // aws is an experimental infrastructure provider (catalog/providers.yaml).
    let w = warnings(json!({"spec": {"environments": [
        {"name": "dev", "targets": [{"name": "h", "type": "vm", "vm": {"hosts": [{"name": "a", "address": "10.0.0.1"}]},
          "infrastructure": {"provider": "aws", "ownership": "managed", "blueprint": "aws-vm-fleet"}}]}
    ]}}));
    assert!(has(&w, "BST-2014"), "{w:?}");
    let e = errors(json!({"spec": {"environments": [
        {"name": "dev", "targets": [{"name": "h", "type": "vm", "vm": {"hosts": [{"name": "a", "address": "10.0.0.1"}]},
          "infrastructure": {"provider": "aws", "ownership": "managed", "blueprint": "gcp-mig-fleet"}}]}
    ]}}));
    assert!(has(&e, "BST-2016"), "{e:?}");
    let e = errors(json!({"spec": {"environments": [
        {"name": "dev", "targets": [{"name": "h", "type": "vm", "vm": {"hosts": [{"name": "a", "address": "10.0.0.1"}]},
          "infrastructure": {"provider": "aws", "ownership": "managed"}}]}
    ]}}));
    assert!(has(&e, "BST-3090"), "{e:?}");
}

#[test]
fn file_mode_needs_existing_config_file() {
    assert!(has(
        &errors(json!({"spec": {"products": {"edge": {"configFile": "missing.yaml"}}}})),
        "BST-3002"
    ));
    let mut doc = base();
    if let Some(e) = doc.pointer_mut("/spec/products/edge") {
        e.as_object_mut().unwrap().remove("configFile");
    }
    let text = serde_norway::to_string(&doc).unwrap();
    let l = parse_document(&text, Path::new("/tmp/nowhere/ferrum-stack.yaml")).unwrap();
    let codes: Vec<String> = validate_stack(&l, &Catalog::load().unwrap(), None)
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(has(&codes, "BST-3001"));
}

#[test]
fn database_mode_rules() {
    ok(database_mode());
    assert!(has(
        &errors(json!({"spec": {"products": {"edge": {"mode": "database"}}}})),
        "BST-3003"
    ));
    assert!(has(
        &errors(json!({"spec": {"products": {"edge": {"mode": "database", "database": "nope"}}}})),
        "BST-3004"
    ));
    // database mode requires the admin JWT
    let mut p = database_mode();
    p["spec"]["secrets"] = json!({"postgresPassword": {"generate": {}}});
    let mut doc_patch = p.clone();
    doc_patch["spec"]["secrets"]["edgeAdminJwt"] = Value::Null;
    let f = fixture(p);
    let mut l = f.loaded.clone();
    l.stack.spec.secrets.remove("edgeAdminJwt");
    if let Some(s) = l.raw.pointer_mut("/spec/secrets") {
        s.as_object_mut().unwrap().remove("edgeAdminJwt");
    }
    let codes: Vec<String> = validate_stack(&l, &Catalog::load().unwrap(), None)
        .into_iter()
        .filter(Diagnostic::is_error)
        .map(|d| d.code)
        .collect();
    assert!(has(&codes, "BST-3040"), "{codes:?}");
}

#[test]
fn sqlite_rules() {
    let sqlite = |replicas: u32, mode: &str| {
        json!({"spec": {
            "products": {"edge": {"mode": mode, "database": "edge", "replicas": replicas}},
            "databases": {"edge": {"engine": "sqlite", "ownership": "managed"}},
            "secrets": {"edgeCpDpJwt": {"generate": {}}}
        }})
    };
    let vm_env = json!([{"name": "dev", "targets": [
        {"name": "h", "type": "vm", "vm": {"hosts": [{"name": "a", "address": "10.0.0.1"}]}}
    ]}]);
    // VM targets have no Bastion-managed database (BST-3069, the VM renderer's refusal): a single
    // SQLite Edge there is referenced.
    let mut single = sqlite(1, "database");
    single["spec"]["environments"] = vm_env.clone();
    assert_eq!(errors(single.clone()), ["BST-3069"]);
    single["spec"]["databases"]["edge"] =
        json!({"engine": "sqlite", "ownership": "referenced", "url": {"env": "EDGE_DB_URL"}});
    ok(single);
    // compose runs Edge database mode on PostgreSQL only
    assert!(has(&errors(sqlite(1, "database")), "BST-3067"));
    let mut two = sqlite(2, "database");
    two["spec"]["environments"] = vm_env;
    assert!(has(&errors(two), "BST-3005"));
    let mut cpdp = sqlite(1, "cp-dp");
    cpdp["spec"]["environments"] = json!([{"name": "dev", "targets": [
        {"name": "h", "type": "vm", "vm": {"hosts": [{"name": "a", "address": "10.0.0.1", "groups": ["ferrum_cp", "ferrum_dp"]}]}}
    ]}]);
    assert!(has(&errors(cpdp), "BST-3005"));
}

#[test]
fn managed_database_engine_limited() {
    let e = errors(json!({"spec": {
        "products": {"edge": {"mode": "database", "database": "edge"}},
        "databases": {"edge": {"engine": "mysql", "ownership": "managed"}}
    }}));
    assert!(has(&e, "BST-3008"), "{e:?}");
}

fn nexus_patch() -> Value {
    json!({"spec": {
        "products": {
            "edge": {"backendAllowIps": "public"},
            "nexus": {"enabled": true, "database": "nexus"}
        },
        "databases": {"nexus": {"engine": "sqlite", "ownership": "managed"}},
        "secrets": {"nexusSecretKey": {"generate": {}}, "edgeBasicAuthHmac": {"generate": {}}, "nexusBootstrapToken": {"generate": {}}}
    }})
}

/// Issue #63: compose targets cannot apply `products.edge.admin.allowedCidrs` (the bundle fixes the
/// admin allowlist), so the field is refused there instead of being dropped silently. The other
/// target types apply it, and an environment override that clears it passes.
#[test]
fn compose_refuses_edge_admin_allowed_cidrs() {
    let admin =
        |cidrs: Value| json!({"spec": {"products": {"edge": {"admin": {"allowedCidrs": cidrs}}}}});
    assert!(has(&errors(admin(json!(["192.0.2.0/24"]))), "BST-3110"));
    assert!(!has(&errors(admin(json!([]))), "BST-3110"));
    ok(json!({}));
    // readOnly and jwtAudience are applied on compose: no diagnostic.
    let applied = json!({"spec": {"products": {"edge": {"admin": {"readOnly": true, "jwtAudience": "ferrum-admin"}}}}});
    assert!(!has(&errors(applied.clone()), "BST-3110"));
    assert!(!has(&warnings(applied), "BST-3110"));
    let mut p = admin(json!(["192.0.2.0/24"]));
    p["spec"]["environments"] = json!([{"name": "dev", "targets": [{"name": "k", "type": "kubernetes",
        "kubernetes": {"context": "kind-dev", "namespace": "ferrum"}}]}]);
    assert!(!has(&errors(p), "BST-3110"));
    let mut p = admin(json!(["192.0.2.0/24"]));
    p["spec"]["environments"] = json!([{"name": "dev",
        "overrides": {"products": {"edge": {"admin": {"allowedCidrs": []}}}},
        "targets": [{"name": "local", "type": "compose"}]}]);
    assert!(!has(&errors(p), "BST-3110"));
}

#[test]
fn nexus_rules() {
    ok(nexus_patch());
    let mut p = nexus_patch();
    p["spec"]["products"]["edge"]["enabled"] = json!(false);
    assert!(has(&errors(p), "BST-3006"));
    let mut p = nexus_patch();
    p["spec"]["products"]["nexus"]["database"] = json!("other");
    assert!(has(&errors(p), "BST-3004"));
    // Edge backend egress and the Nexus private-upstream opt-in must agree wherever Bastion
    // renders both (not compose: the bundle fixes them, BST-3096).
    let k8s = json!([{"name": "dev", "targets": [{"name": "k", "type": "kubernetes",
        "kubernetes": {"context": "kind-dev", "namespace": "ferrum"}}]}]);
    let mut p = nexus_patch();
    p["spec"]["environments"] = k8s.clone();
    p["spec"]["products"]["edge"]["backendAllowIps"] = json!("private");
    assert!(has(&errors(p.clone()), "BST-3009"));
    p["spec"]["products"]["edge"]
        .as_object_mut()
        .unwrap()
        .remove("backendAllowIps");
    // unset means Edge's default `both`
    assert!(has(&errors(p.clone()), "BST-3009"));
    p["spec"]["products"]["nexus"]["allowPrivateUpstreams"] = json!(true);
    assert!(!has(&errors(p.clone()), "BST-3009"));
    p["spec"]["products"]["edge"]["backendAllowIps"] = json!("public");
    assert!(has(&warnings(p.clone()), "BST-3012"));
    // compose renders both settings too; unset allowPrivateUpstreams is the bundle's evaluation
    // default true there, so the default stack passes and Edge `both` is consistent.
    let mut p = nexus_patch();
    assert!(!has(&errors(p.clone()), "BST-3009"));
    assert!(!has(&warnings(p.clone()), "BST-3096"));
    p["spec"]["products"]["edge"]["backendAllowIps"] = json!("both");
    assert!(!has(&errors(p.clone()), "BST-3009"));
    assert!(!has(&warnings(p.clone()), "BST-3096"));
    // compose, Nexus private upstreams off: Edge must be public-only (was a BST-3096 warning)
    p["spec"]["products"]["nexus"]["allowPrivateUpstreams"] = json!(false);
    assert!(has(&errors(p.clone()), "BST-3009"));
    p["spec"]["products"]["edge"]["backendAllowIps"] = json!("public");
    assert!(!has(&errors(p.clone()), "BST-3009"));
    assert!(!has(&warnings(p.clone()), "BST-3012"));
    assert!(!has(&warnings(p.clone()), "BST-3096"));
    // compose, Edge public with Nexus left at the bundle default (true): the reverse mismatch
    p["spec"]["products"]["nexus"]
        .as_object_mut()
        .unwrap()
        .remove("allowPrivateUpstreams");
    assert!(has(&warnings(p.clone()), "BST-3012"));
    // products.edge.env is still not applied on compose
    p["spec"]["products"]["edge"]["env"] = json!({"FERRUM_LOG_FORMAT": "json"});
    assert!(has(&warnings(p), "BST-3096"));
    // compose and kubernetes together: unset is false on kubernetes, so Edge `both` is refused there
    let mut p = nexus_patch();
    let both_targets = json!([{"name": "dev", "targets": [
        {"name": "c", "type": "compose"},
        {"name": "k", "type": "kubernetes", "kubernetes": {"context": "kind-dev", "namespace": "ferrum"}}]}]);
    p["spec"]["environments"] = both_targets;
    p["spec"]["products"]["edge"]
        .as_object_mut()
        .unwrap()
        .remove("backendAllowIps");
    assert!(has(&errors(p.clone()), "BST-3009"));
    // ... and Edge public suits kubernetes but not the compose default
    p["spec"]["products"]["edge"]["backendAllowIps"] = json!("public");
    assert!(!has(&errors(p.clone()), "BST-3009"));
    assert!(has(&warnings(p), "BST-3012"));
    // basic auth HMAC and secret key are required
    let f = fixture(nexus_patch());
    let mut l = f.loaded.clone();
    if let Some(s) = l.raw.pointer_mut("/spec/secrets") {
        s.as_object_mut().unwrap().remove("edgeBasicAuthHmac");
        s.as_object_mut().unwrap().remove("nexusSecretKey");
    }
    let codes: Vec<String> = validate_stack(&l, &Catalog::load().unwrap(), None)
        .into_iter()
        .filter(|d| d.is_error())
        .map(|d| d.message)
        .collect();
    assert!(
        codes.iter().any(|m| m.contains("edgeBasicAuthHmac")),
        "{codes:?}"
    );
    assert!(
        codes.iter().any(|m| m.contains("nexusSecretKey")),
        "{codes:?}"
    );
}

#[test]
fn nexus_cannot_set_namespace_or_replicas() {
    // Nexus FERRUM_NAMESPACE is rendered from edge.namespace and replicas are fixed at 1:
    // the schema has no field for either, so a stack cannot set them.
    let mut doc = base();
    doc["spec"]["products"]["nexus"] = json!({"enabled": true, "replicas": 2, "namespace": "x"});
    let text = serde_norway::to_string(&doc).unwrap();
    let err = parse_document(&text, Path::new("/tmp/x.yaml")).unwrap_err();
    assert!(err.diagnostics.iter().all(|d| d.code == "BST-1001"));
    assert!(!err.diagnostics.is_empty());
}

fn foundry_patch(auth: &str) -> Value {
    json!({"spec": {
        "products": {"foundry": {"enabled": true, "authMode": auth}},
        "secrets": {"foundryBffToken": {"generate": {}}, "foundryTrustedProxy": {"generate": {}}}
    }})
}

#[test]
fn foundry_rules() {
    ok(foundry_patch("static"));
    let w = warnings(foundry_patch("static"));
    assert!(has(&w, "BST-3095"));
    let mut p = foundry_patch("static");
    p["spec"]["products"]["edge"] = json!({"enabled": false});
    assert!(has(&errors(p), "BST-3010"));
    // static auth is single-replica (sessions live in process memory)
    let mut p = foundry_patch("static");
    p["spec"]["products"]["foundry"]["replicas"] = json!(2);
    assert!(has(&errors(p), "BST-3099"));
    // static auth refused in protected envs (policy)
    let mut p = foundry_patch("static");
    p["spec"]["environments"] = json!([{"name": "prod", "protected": true, "targets": [{"name": "local", "type": "compose"}]}]);
    p["spec"]["secrets"] = json!({"edgeAdminJwt": {"env": "A"}, "foundryBffToken": {"env": "B"}});
    let e = errors(p);
    assert!(has(&e, "BST-3011"), "{e:?}");
    // oidc needs trusted-proxy
    let mut p = foundry_patch("static");
    p["spec"]["products"]["foundry"]["oidc"] =
        json!({"issuerUrl": "https://id.example.com", "clientId": "x"});
    assert!(has(&errors(p), "BST-3092"));
}

/// Foundry and Nexus on a VM host use the Edge admin API on that host's loopback (the role
/// default `FERRUM_ADMIN_URL`), so their hosts must run Edge themselves (issue #44).
#[test]
fn vm_foundry_and_nexus_hosts_must_run_edge() {
    let vm = |hosts: Value| json!([{"name": "dev", "targets": [{"name": "dc1", "type": "vm", "vm": {"hosts": hosts}}]}]);
    let split = json!([
        {"name": "gw", "address": "10.0.0.1", "groups": ["ferrum_edge"]},
        {"name": "ui", "address": "10.0.0.2", "groups": ["ferrum_foundry", "ferrum_nexus"]}
    ]);
    let colocated = json!([
        {"name": "gw", "address": "10.0.0.1", "groups": ["ferrum_edge", "ferrum_foundry", "ferrum_nexus"]},
        {"name": "gw2", "address": "10.0.0.2", "groups": ["ferrum_edge"]}
    ]);
    // Foundry split from Edge is refused; co-located is accepted.
    let mut p = foundry_patch("static");
    p["spec"]["environments"] = vm(split.clone());
    assert!(has(&errors(p.clone()), "BST-3079"));
    p["spec"]["environments"] = vm(colocated.clone());
    assert!(!has(&errors(p), "BST-3079"));
    // Nexus likewise.
    let mut p = nexus_patch();
    p["spec"]["environments"] = vm(split);
    let e = errors(p.clone());
    assert!(has(&e, "BST-3079"), "{e:?}");
    p["spec"]["environments"] = vm(colocated);
    let e = errors(p);
    assert!(!has(&e, "BST-3079"), "{e:?}");
    // A disabled product's group is checked too: site.yml runs the role on every host in it.
    let mut p = foundry_patch("static");
    p["spec"]["products"]["foundry"]["enabled"] = json!(false);
    p["spec"]["environments"] = vm(json!([
        {"name": "gw", "address": "10.0.0.1"},
        {"name": "ui", "address": "10.0.0.2", "groups": ["ferrum_foundry"]}
    ]));
    assert!(has(&errors(p), "BST-3079"));
    // cp-dp: Foundry must sit on a control-plane host, not on a data plane of a role-all target.
    let mut p = cpdp(false, "disabled");
    p["spec"]["products"]["foundry"] = json!({"enabled": true, "authMode": "trusted-proxy"});
    p["spec"]["secrets"]["foundryTrustedProxy"] = json!({"env": "C"});
    p["spec"]["environments"][0]["targets"] = json!([{"name": "fleet", "type": "vm", "vm": {"hosts": [
        {"name": "cp1", "address": "10.0.0.1", "groups": ["ferrum_cp"]},
        {"name": "dp1", "address": "10.0.1.1", "groups": ["ferrum_dp", "ferrum_foundry"]}
    ]}}]);
    let e = errors(p.clone());
    assert!(has(&e, "BST-3079"), "{e:?}");
    p["spec"]["environments"][0]["targets"] = json!([{"name": "fleet", "type": "vm", "vm": {"hosts": [
        {"name": "cp1", "address": "10.0.0.1", "groups": ["ferrum_cp", "ferrum_foundry"]},
        {"name": "dp1", "address": "10.0.1.1", "groups": ["ferrum_dp"]}
    ]}}]);
    let e = errors(p);
    assert!(!has(&e, "BST-3079"), "{e:?}");
}

#[test]
fn gitforgeops_exclusive_with_nexus_refused() {
    let mut p = nexus_patch();
    p["spec"]["products"]["gitforgeops"] = json!({"enabled": true, "ownershipMode": "exclusive"});
    assert!(has(&errors(p.clone()), "BST-3020"));
    p["spec"]["products"]["gitforgeops"]["ownershipMode"] = json!("shared");
    ok(p);
}

fn k8s_env(protected: bool) -> Value {
    json!([{"name": "prod", "protected": protected, "targets": [
        {"name": "eks", "type": "kubernetes", "kubernetes": {"context": "prod-eks", "namespace": "ferrum"}}
    ]}])
}

fn k8s_api_mgmt(protected: bool) -> Value {
    json!({"spec": {
        "profile": "api-management",
        "products": {"edge": {"mode": "database", "database": "edge", "backendAllowIps": "public"},
                     "nexus": {"image": {"reference": "registry.example.com/ferrum/nexus@sha256:1111111111111111111111111111111111111111111111111111111111111111"}}},
        "databases": {
            "edge": {"engine": "postgres", "ownership": "referenced", "url": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/edge-db"}}},
            "nexus": {"engine": "postgres", "ownership": "referenced", "url": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/nexus-db"}}}
        },
        "secrets": {
            "edgeAdminJwt": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/edge-admin-jwt"}},
            "edgeBasicAuthHmac": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/edge-hmac"}},
            "edgeMetricsBearer": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/edge-metrics"}},
            "foundryTrustedProxy": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/foundry-tp"}},
            "foundryOidcCookieSecret": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/foundry-cookie"}},
            "nexusSecretKey": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/nexus-key"}},
            "nexusBootstrapToken": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/nexus-bootstrap"}},
            "postgresPassword": {"externalSecret": {"storeName": "aws", "remoteKey": "prod/pg"}}
        },
        "environments": k8s_env(protected)
    }})
}

fn k8s_oidc(oidc: Value, cookie: Value) -> Value {
    let mut p = k8s_api_mgmt(false);
    p["spec"]["products"]["foundry"] = json!({"oidc": oidc});
    p["spec"]["secrets"]["foundryOidcClientSecret"] = json!({"env": "OIDC_CLIENT_SECRET"});
    p["spec"]["secrets"]["foundryOidcCookieSecret"] = cookie;
    p
}

#[test]
fn foundry_oidc_on_kubernetes_needs_callback_domains_and_a_valid_cookie_secret() {
    let good = json!({"issuerUrl": "https://idp.example.com/", "clientId": "foundry",
        "redirectUrl": "https://foundry.example.com/oauth2/callback", "emailDomains": ["example.com"]});
    let generate = json!({"generate": {}});
    ok(k8s_oidc(good.clone(), generate.clone()));
    // A role claim and a namespaces claim are accepted.
    let mut claims = good.clone();
    claims["roleClaim"] = json!("ferrum_role");
    claims["namespacesClaim"] = json!("ferrum_namespaces");
    claims["role"] = json!("operator");
    ok(k8s_oidc(claims, generate.clone()));
    // No redirect URL, or one that is not oauth2-proxy's callback.
    let mut no_redirect = good.clone();
    no_redirect.as_object_mut().unwrap().remove("redirectUrl");
    assert!(has(
        &errors(k8s_oidc(no_redirect, generate.clone())),
        "BST-3086"
    ));
    let mut wrong = good.clone();
    wrong["redirectUrl"] = json!("https://foundry.example.com/callback");
    assert!(has(&errors(k8s_oidc(wrong, generate.clone())), "BST-3086"));
    // No e-mail domains.
    let mut no_domains = good.clone();
    no_domains.as_object_mut().unwrap().remove("emailDomains");
    assert!(has(
        &errors(k8s_oidc(no_domains, generate.clone())),
        "BST-3086"
    ));
    // Generated cookie secrets oauth2-proxy refuses (48 characters) or accepts (32, 43).
    let e = errors(k8s_oidc(good.clone(), json!({"generate": {"length": 48}})));
    assert!(has(&e, "BST-3087"), "{e:?}");
    ok(k8s_oidc(good.clone(), json!({"generate": {"length": 32}})));
    ok(k8s_oidc(good.clone(), json!({"generate": {"length": 43}})));
    // Compose targets render no oauth2-proxy: the rules do not apply.
    let mut compose = k8s_oidc(
        json!({"issuerUrl": "https://idp.example.com/", "clientId": "f"}),
        generate,
    );
    compose["spec"]["environments"] =
        json!([{"name": "dev", "targets": [{"name": "local", "type": "compose"}]}]);
    assert!(!has(&errors(compose), "BST-3086"));
}

#[test]
fn protected_kubernetes_needs_admin_tls() {
    let e = errors(k8s_api_mgmt(true));
    assert!(has(&e, "BST-3030"), "{e:?}");
    let mut p = k8s_api_mgmt(true);
    p["spec"]["products"]["edge"]["admin"] = json!({"tls": {"mode": "generated"}});
    ok(p);
    // not protected: no TLS requirement
    ok(k8s_api_mgmt(false));
}

#[test]
fn protected_refuses_managed_database_on_kubernetes() {
    let mut p = k8s_api_mgmt(true);
    p["spec"]["products"]["edge"]["admin"] = json!({"tls": {"mode": "generated"}});
    p["spec"]["databases"]["edge"] = json!({"engine": "postgres", "ownership": "managed"});
    p["spec"]["secrets"]["postgresPassword"] = json!({"generate": {}});
    let e = errors(p);
    assert!(has(&e, "BST-3032"), "{e:?}");
}

#[test]
fn protected_refuses_generate_on_compose() {
    let e = errors(json!({"spec": {"environments": [
        {"name": "prod", "protected": true, "targets": [{"name": "local", "type": "compose"}]}
    ]}}));
    assert!(has(&e, "BST-3031"), "{e:?}");
    ok(
        json!({"spec": {"secrets": {"edgeAdminJwt": {"env": "JWT"}}, "environments": [
            {"name": "prod", "protected": true, "targets": [{"name": "local", "type": "compose"}]}
        ]}}),
    );
}

fn cpdp(protected: bool, grpc: &str) -> Value {
    json!({"spec": {
        "products": {"edge": {"mode": "cp-dp", "database": "edge", "grpcTls": {"mode": grpc}}},
        "databases": {"edge": {"engine": "postgres", "ownership": "referenced", "url": {"env": "DB_URL"}}},
        "secrets": {"edgeAdminJwt": {"env": "A"}, "edgeCpDpJwt": {"env": "B"}, "edgeDpAdminJwt": {"env": "D"}},
        "environments": [{"name": "prod", "protected": protected, "targets": [
            {"name": "cp", "type": "vm", "role": "control-plane", "vm": {"hosts": [{"name": "cp1", "address": "10.0.0.1"}]}},
            {"name": "dp", "type": "vm", "role": "data-plane", "vm": {"hosts": [{"name": "dp1", "address": "10.0.1.1"}]}}
        ]}]
    }})
}

/// The inventory has one entry per host name, so a repeated name would drop an address.
#[test]
fn a_host_name_is_unique_in_its_target() {
    let targets = |names: [&str; 3]| {
        let host = |i: usize| json!({"name": names[i], "address": format!("10.0.1.{i}"), "groups": ["ferrum_dp"]});
        let mut p = cpdp(false, "disabled");
        p["spec"]["profile"] = json!("distributed");
        p["spec"]["environments"][0]["targets"][1]["vm"]["hosts"] = json!([host(0), host(1)]);
        let targets = p["spec"]["environments"][0]["targets"]
            .as_array_mut()
            .unwrap();
        targets.push(
            json!({"name": "dp2", "type": "vm", "role": "data-plane", "vm": {"hosts": [host(2)]}}),
        );
        p
    };
    // Each target has an inventory of its own.
    assert!(!has(&errors(targets(["dp1", "dp2", "dp1"])), "BST-1012"));
    let f = fixture(targets(["dp1", "dp1", "dp2"]));
    let found = validate_stack(&f.loaded, &Catalog::load().unwrap(), None);
    let repeated: Vec<_> = found.iter().filter(|d| d.code == "BST-1012").collect();
    assert_eq!(repeated.len(), 1, "{found:?}");
    assert!(repeated[0].message.contains("'dp1'"), "{repeated:?}");
    let path = repeated[0].path.as_deref().unwrap();
    assert!(path.ends_with("/vm/hosts/1/name"), "{path}");
}

/// The secret examples of the stack file reference, each in a stack that uses every secret.
#[test]
fn the_documented_secret_examples_are_valid() {
    let reference = include_str!("../../../docs/stack-file.md");
    let examples: Vec<&str> = reference
        .split("```yaml\n")
        .skip(1)
        .filter_map(|b| b.split("```").next())
        .filter(|b| b.starts_with("spec:\n  secrets:\n"))
        .collect();
    assert_eq!(examples.len(), 2);
    let mut sources = BTreeSet::new();
    for example in examples {
        let mut p = cpdp(false, "generated");
        p["spec"]["products"]["foundry"] = json!({"enabled": true, "authMode": "trusted-proxy"});
        p["spec"]["products"]["nexus"] = json!({
            "enabled": true, "database": "nexus", "publicUrl": "https://n.example.com",
            "image": {"reference": "registry.example.com/nexus@sha256:".to_string() + &"1".repeat(64)},
            "smtp": {"host": "smtp.example.com", "from": "n@example.com", "username": "nexus"},
        });
        p["spec"]["databases"]["nexus"] = json!({"engine": "postgres", "ownership": "managed"});
        p["spec"]["products"]["edge"]["backendAllowIps"] = json!("public");
        for name in [
            "edgeBasicAuthHmac",
            "foundryTrustedProxy",
            "nexusSecretKey",
            "nexusSmtpPassword",
            "postgresPassword",
        ] {
            p["spec"]["secrets"][name] = json!({"env": name.to_uppercase()});
        }
        p["spec"]["environments"][0]["targets"] = json!([{"name": "eu", "type": "kubernetes",
            "kubernetes": {"context": "c", "namespace": "ferrum"}}]);
        let documented: Value = serde_norway::from_str(example).unwrap();
        for (name, source) in documented["spec"]["secrets"].as_object().unwrap() {
            p["spec"]["secrets"][name] = source.clone();
            sources.extend(source.as_object().unwrap().keys().cloned());
        }
        let f = fixture(p);
        let found = validate_stack(&f.loaded, &Catalog::load().unwrap(), None);
        let e: Vec<_> = found.iter().filter(|d| d.is_error()).collect();
        assert!(e.is_empty(), "{e:#?}\n{example}");
        let eff = crate::load::effective(&f.loaded, &Catalog::load().unwrap(), "prod").unwrap();
        let used = used_secrets(&eff);
        for name in documented["spec"]["secrets"].as_object().unwrap().keys() {
            assert!(used.contains(name.as_str()), "{name} is not used");
        }
    }
    // Every source has an example.
    assert_eq!(sources.len(), 10, "{sources:?}");
}

#[test]
fn cp_dp_rules() {
    assert!(has(&errors(cpdp(true, "disabled")), "BST-3033"));
    ok(cpdp(false, "disabled"));
    // roles coverage
    let mut p = cpdp(false, "generated");
    p["spec"]["environments"][0]["targets"] = json!([
        {"name": "dp", "type": "vm", "role": "data-plane", "vm": {"hosts": [{"name": "dp1", "address": "10.0.1.1"}]}}
    ]);
    assert!(has(&errors(p), "BST-3070"));
    // identical secrets refused
    let mut p = cpdp(false, "generated");
    p["spec"]["secrets"]["edgeCpDpJwt"] = json!({"env": "A"});
    assert!(has(&errors(p), "BST-3046"));
    // roles need cp-dp mode
    let e = errors(
        json!({"spec": {"environments": [{"name": "dev", "targets": [
            {"name": "local", "type": "compose", "role": "data-plane"}
        ]}]}}),
    );
    assert!(has(&e, "BST-3071"));
    // compose cannot run cp-dp
    let mut p = cpdp(false, "generated");
    p["spec"]["environments"][0]["targets"] = json!([{"name": "local", "type": "compose"}]);
    assert!(has(&errors(p), "BST-3064"));
    // cp-dp vm host without cp/dp group under role all
    let mut p = cpdp(false, "generated");
    p["spec"]["environments"][0]["targets"] = json!([
        {"name": "fleet", "type": "vm", "vm": {"hosts": [{"name": "h1", "address": "10.0.0.1"}]}}
    ]);
    assert!(has(&errors(p), "BST-3065"));
}

/// Bastion installs no CP/DP gRPC TLS material on VM hosts, so a VM control plane with gRPC TLS
/// would never start (Edge refuses a non-loopback CP gRPC listener without TLS or the plaintext
/// opt-in). Issue #34.
#[test]
fn cp_dp_grpc_tls_is_refused_on_vm_control_planes() {
    for mode in ["generated", "existing", "cert-manager"] {
        for protected in [true, false] {
            let e = errors(cpdp(protected, mode));
            assert!(has(&e, "BST-3088"), "{mode} protected={protected}: {e:?}");
        }
    }
    // Hybrid stack (VM CP + Kubernetes DP) with generated/cert-manager gRPC TLS emits BST-3088
    // without BST-3074 (whose hint to use grpcTls.mode: existing would contradict BST-3088).
    for mode in ["generated", "cert-manager"] {
        let mut hybrid = cpdp(false, mode);
        hybrid["spec"]["profile"] = json!("distributed");
        hybrid["spec"]["environments"][0]["targets"] = json!([
            {"name": "cp", "type": "vm", "role": "control-plane", "vm": {"hosts": [{"name": "cp1", "address": "10.0.0.1"}]}},
            {"name": "dp", "type": "kubernetes", "role": "data-plane", "kubernetes": {"context": "b", "namespace": "ferrum"}}
        ]);
        let e = errors(hybrid);
        assert!(has(&e, "BST-3088"), "hybrid {mode}: {e:?}");
        assert!(!has(&e, "BST-3074"), "hybrid {mode}: {e:?}");
    }
    // A Kubernetes control plane gets its certificate from the chart: no BST-3088.
    let mut p = cpdp(true, "generated");
    p["spec"]["profile"] = json!("distributed");
    p["spec"]["environments"][0]["targets"] = json!([
        {"name": "fleet", "type": "kubernetes", "kubernetes": {"context": "a", "namespace": "ferrum"}}
    ]);
    assert!(!has(&errors(p), "BST-3088"));
    // Plaintext stays available where policy allows it.
    assert!(!has(&errors(cpdp(false, "disabled")), "BST-3088"));
}

/// Data planes take their own admin JWT key (edgeDpAdminJwt), never the control plane's, on VM
/// hosts and on Kubernetes.
#[test]
fn cp_dp_vm_data_planes_need_their_own_admin_key() {
    let with = |protected: bool, dp_key: Option<Value>| {
        // Plaintext gRPC: a VM control plane refuses gRPC TLS (BST-3088).
        let mut p = cpdp(protected, "disabled");
        let secrets = p["spec"]["secrets"].as_object_mut().unwrap();
        secrets.remove("edgeDpAdminJwt");
        if let Some(k) = dp_key {
            secrets.insert("edgeDpAdminJwt".into(), k);
        }
        p
    };
    assert!(has(&errors(with(false, None)), "BST-3040"));
    ok(with(false, Some(json!({"env": "D"}))));
    ok(with(false, Some(json!({"generate": {}}))));
    assert!(has(
        &errors(with(false, Some(json!({"env": "A"})))),
        "BST-3045"
    ));
    // A store only Kubernetes can read cannot reach a VM host, and a protected environment
    // generates no secret for one.
    let k8s_ref = json!({"kubernetes": {"name": "dp-admin-key", "key": "admin-jwt-secret"}});
    assert!(has(&errors(with(false, Some(k8s_ref.clone()))), "BST-3041"));
    assert!(has(
        &errors(with(true, Some(json!({"generate": {}})))),
        "BST-3031"
    ));
    assert!(!has(
        &errors(with(true, Some(json!({"env": "D"})))),
        "BST-3031"
    ));
    // The distributed profile generates it.
    let mut p = with(false, None);
    p["spec"]["profile"] = json!("distributed");
    assert!(!has(&errors(p), "BST-3040"));
    // An environment whose only VM target is a control plane, or a role-all target whose hosts are
    // all control planes, gives it to no VM host: not required, and a Kubernetes data plane may
    // read it from a Kubernetes Secret.
    let cp_hosts = json!({"name": "fleet", "type": "vm", "vm": {"hosts": [
        {"name": "cp1", "address": "10.0.0.1", "groups": ["ferrum_cp"]}
    ]}});
    let dp_hosts = json!({"name": "fleet", "type": "vm", "vm": {"hosts": [
        {"name": "cp1", "address": "10.0.0.1", "groups": ["ferrum_cp"]},
        {"name": "dp1", "address": "10.0.1.1", "groups": ["ferrum_dp"]}
    ]}});
    let k8s_dp = json!({"name": "dp", "type": "kubernetes", "role": "data-plane", "kubernetes": {"context": "b", "namespace": "ferrum"}});
    for (targets, key, code, expected) in [
        (json!([cp_hosts]), None, "BST-3040", false),
        (json!([dp_hosts]), None, "BST-3040", true),
        (
            json!([cp_hosts, k8s_dp]),
            Some(k8s_ref.clone()),
            "BST-3041",
            false,
        ),
        (json!([dp_hosts, k8s_dp]), Some(k8s_ref), "BST-3041", true),
    ] {
        let mut p = with(false, key);
        p["spec"]["environments"][0]["targets"] = targets.clone();
        let e = errors(p);
        assert_eq!(has(&e, code), expected, "{targets}: {e:?}");
    }
}

/// The same on Kubernetes, where the key also has a Secret of its own.
#[test]
fn cp_dp_kubernetes_data_planes_need_their_own_admin_key() {
    let k8s = |p: &mut Value| {
        p["spec"]["environments"][0]["targets"] = json!([
            {"name": "all", "type": "kubernetes", "role": "all", "kubernetes": {"context": "a", "namespace": "ferrum"}}
        ]);
    };
    let without_dp_key = || {
        let mut p = cpdp(false, "generated");
        k8s(&mut p);
        p["spec"]["secrets"]
            .as_object_mut()
            .unwrap()
            .remove("edgeDpAdminJwt");
        p
    };
    let mut p = without_dp_key();
    assert!(has(&errors(p.clone()), "BST-3040"));
    p["spec"]["secrets"]["edgeDpAdminJwt"] = json!({"env": "C"});
    ok(p.clone());
    p["spec"]["secrets"]["edgeAdminJwtViewer"] = json!({"env": "V"});
    ok(p.clone());
    for same in ["A", "B", "V"] {
        let mut q = p.clone();
        q["spec"]["secrets"]["edgeDpAdminJwt"] = json!({"env": same});
        assert!(has(&errors(q), "BST-3045"), "{same}");
    }
    // Never read from the Secret that holds the control plane's admin keys; a Secret of its own
    // is fine.
    for (name, refused) in [("ferrum-edge-credentials", true), ("dp-admin-key", false)] {
        let mut q = p.clone();
        q["spec"]["secrets"]["edgeDpAdminJwt"] =
            json!({"kubernetes": {"name": name, "key": "admin-jwt-secret"}});
        assert_eq!(has(&errors(q), "BST-3045"), refused, "{name}");
    }
    // externalSecret references that differ only in spelling the default storeKind are the same.
    for (remote, refused) in [("edge/admin", true), ("edge/dp-admin", false)] {
        let mut q = p.clone();
        q["spec"]["secrets"]["edgeAdminJwt"] =
            json!({"externalSecret": {"storeName": "vault", "remoteKey": "edge/admin"}});
        q["spec"]["secrets"]["edgeDpAdminJwt"] = json!({"externalSecret": {
            "storeName": "vault", "storeKind": "ClusterSecretStore", "remoteKey": remote
        }});
        assert_eq!(has(&errors(q), "BST-3045"), refused, "{remote}");
    }
    // The distributed profile generates it.
    let mut p = without_dp_key();
    p["spec"]["profile"] = json!("distributed");
    ok(p);
}

#[test]
fn cp_dp_kubernetes_dp_needs_reachable_cp() {
    let mut p = cpdp(false, "generated");
    p["spec"]["environments"][0]["targets"] = json!([
        {"name": "cp", "type": "kubernetes", "role": "control-plane", "kubernetes": {"context": "a", "namespace": "ferrum"}},
        {"name": "dp", "type": "kubernetes", "role": "data-plane", "kubernetes": {"context": "b", "namespace": "ferrum"}}
    ]);
    p["spec"]["profile"] = json!("distributed");
    assert!(has(&errors(p.clone()), "BST-3072"));
    p["spec"]["environments"][0]["targets"][1]["kubernetes"]["context"] = json!("a");
    p["spec"]["environments"][0]["targets"][1]["kubernetes"]["namespace"] = json!("ferrum");
    // same context+namespace is a release collision
    assert!(has(&errors(p), "BST-3066"));
}

/// Data planes Bastion configures get their CP gRPC URLs from inline control-plane hosts: a VM
/// control plane defined only by `vm.inventoryFile` gives Bastion nothing to derive.
#[test]
fn cp_dp_data_planes_need_control_plane_urls_bastion_can_derive() {
    let cp_inline = json!({"name": "cp", "type": "vm", "role": "control-plane", "vm": {"hosts": [{"name": "cp1", "address": "10.0.0.1"}]}});
    let cp_file = json!({"name": "cp", "type": "vm", "role": "control-plane", "vm": {"inventoryFile": "cp.yml"}});
    let k8s_dp = json!({"name": "dp", "type": "kubernetes", "role": "data-plane", "kubernetes": {"context": "b", "namespace": "ferrum"}});
    let vm_dp_inline = json!({"name": "dp", "type": "vm", "role": "data-plane", "vm": {"hosts": [{"name": "dp1", "address": "10.0.1.1"}]}});
    let vm_dp_file = json!({"name": "dp", "type": "vm", "role": "data-plane", "vm": {"inventoryFile": "dp.yml"}});
    let codes = |cp: &Value, dp: &Value| {
        let mut p = cpdp(false, "disabled");
        p["spec"]["profile"] = json!("distributed");
        p["spec"]["environments"][0]["targets"] = json!([cp, dp]);
        errors(p)
    };
    // Inline control-plane hosts: the URLs are derived for both kinds of data plane.
    assert!(!has(&codes(&cp_inline, &k8s_dp), "BST-3072"));
    assert!(!has(&codes(&cp_inline, &vm_dp_inline), "BST-3072"));
    // An inventory-file control plane: a Kubernetes data plane cannot read it ...
    assert!(has(&codes(&cp_file, &k8s_dp), "BST-3072"));
    // ... nor can a VM data plane whose inventory Bastion generates ...
    assert!(has(&codes(&cp_file, &vm_dp_inline), "BST-3072"));
    // ... while a VM data plane with its own inventory file sets the URLs there.
    assert!(!has(&codes(&cp_file, &vm_dp_file), "BST-3072"));
}

/// A `role: all` VM target with inline hosts runs what its hosts' groups say: with every host in
/// `ferrum_dp` it is a data plane only, and needs a control plane like any other.
#[test]
fn a_role_all_vm_target_runs_what_its_hosts_groups_say() {
    let all_dp = json!({"name": "fleet", "type": "vm", "vm": {"hosts": [
        {"name": "dp1", "address": "10.0.1.1", "groups": ["ferrum_dp"]}
    ]}});
    let all_split = json!({"name": "fleet", "type": "vm", "vm": {"hosts": [
        {"name": "cp1", "address": "10.0.0.1", "groups": ["ferrum_cp"]},
        {"name": "dp1", "address": "10.0.1.1", "groups": ["ferrum_dp"]}
    ]}});
    let cp_inline = json!({"name": "cp", "type": "vm", "role": "control-plane", "vm": {"hosts": [{"name": "cp1", "address": "10.0.0.1"}]}});
    let cp_file = json!({"name": "cp", "type": "vm", "role": "control-plane", "vm": {"inventoryFile": "cp.yml"}});
    let codes = |targets: Value| {
        let mut p = cpdp(false, "disabled");
        p["spec"]["profile"] = json!("distributed");
        p["spec"]["environments"][0]["targets"] = targets;
        errors(p)
    };
    // Alone, a role-all target whose hosts are all data planes has no control plane.
    assert!(has(&codes(json!([all_dp])), "BST-3070"));
    // With hosts in both groups it runs both, and its data planes use its own control planes.
    let e = codes(json!([all_split]));
    assert!(!has(&e, "BST-3070") && !has(&e, "BST-3072"), "{e:?}");
    // Next to a VM control plane with inline hosts, the URLs are derived ...
    let e = codes(json!([cp_inline, all_dp]));
    assert!(!has(&e, "BST-3070") && !has(&e, "BST-3072"), "{e:?}");
    // ... and next to one defined by an inventory file they are not.
    assert!(has(&codes(json!([cp_file, all_dp])), "BST-3072"));
}

#[test]
fn a_vm_host_runs_a_control_plane_or_a_data_plane_not_both() {
    let codes = |targets: Value| {
        let mut p = cpdp(false, "disabled");
        p["spec"]["profile"] = json!("distributed");
        p["spec"]["environments"][0]["targets"] = targets;
        errors(p)
    };
    let vm = |name: &str, role: &str, address: &str, groups: Value| {
        json!({"name": name, "type": "vm", "role": role, "vm": {"hosts": [
            {"name": format!("{name}1"), "address": address, "groups": groups}
        ]}})
    };
    let cp = vm("cp", "control-plane", "10.0.0.1", json!([]));
    let dp = vm("dp", "data-plane", "10.0.1.1", json!([]));
    assert!(!has(&codes(json!([cp.clone(), dp.clone()])), "BST-3065"));
    // In both groups by its own groups: site.yml runs only the control-plane play there, so the
    // target runs no data plane either.
    let both = vm(
        "fleet",
        "all",
        "10.0.1.1",
        json!(["ferrum_cp", "ferrum_dp"]),
    );
    let e = codes(json!([cp.clone(), both]));
    assert!(has(&e, "BST-3065") && has(&e, "BST-3070"), "{e:?}");
    // In both through the target's role, which adds its own group to the host's.
    let dp_in_cp = vm("dp", "data-plane", "10.0.1.1", json!(["ferrum_cp"]));
    assert!(has(&codes(json!([cp, dp_in_cp])), "BST-3065"));
    let cp_in_dp = vm("cp", "control-plane", "10.0.0.1", json!(["ferrum_dp"]));
    assert!(has(&codes(json!([cp_in_dp, dp])), "BST-3065"));
}

#[test]
fn vm_roles_and_cp_urls_follow_the_hosts_resolved_groups() {
    let mut p = cpdp(false, "disabled");
    p["spec"]["environments"][0]["targets"] = json!([
        {"name": "fleet", "type": "vm", "vm": {"hosts": [
            {"name": "cp1", "address": "10.0.0.1", "groups": ["ferrum_cp"]},
            {"name": "both", "address": "10.0.0.2", "groups": ["ferrum_cp", "ferrum_dp"]}
        ]}},
        {"name": "dp", "type": "vm", "role": "data-plane", "vm": {"hosts": [
            {"name": "dp1", "address": "10.0.1.1"},
            {"name": "dp2", "address": "2001:db8::2", "groups": ["ferrum_cp"]}
        ]}}
    ]);
    let f = fixture(p);
    let eff = crate::load::effective(&f.loaded, &Catalog::load().unwrap(), "prod").unwrap();
    let roles: Vec<(bool, bool)> = eff
        .env
        .targets
        .iter()
        .map(|t| crate::render::vm::edge_roles(&eff, t))
        .collect();
    // A host in ferrum_cp runs a control plane only, whatever else it is in (as site.yml plays
    // it; validation refuses such a host, BST-3065): `fleet` runs no data plane, and the role
    // data-plane target `dp` runs a control plane on dp2.
    assert_eq!(roles, [(true, false), (true, true)]);
    // CP URLs come from every host Ansible runs a control plane on, not from the declared role.
    assert_eq!(
        crate::render::vm::cp_grpc_urls(&eff),
        [
            "http://10.0.0.1:50051",
            "http://10.0.0.2:50051",
            "http://[2001:db8::2]:50051"
        ]
    );
}

/// cp-dp on one Kubernetes target (role all) with the given grpcTls source.
fn k8s_cpdp(grpc: Value) -> Value {
    let mut p = cpdp(false, "generated");
    p["spec"]["profile"] = json!("distributed");
    p["spec"]["products"]["edge"]["grpcTls"] = grpc;
    p["spec"]["environments"][0]["targets"] = json!([
        {"name": "eks", "type": "kubernetes", "role": "all", "kubernetes": {"context": "a", "namespace": "ferrum"}}
    ]);
    p
}

#[test]
fn kubernetes_data_planes_get_a_ca_only_grpc_secret() {
    let issuer = json!({"name": "ca"});
    let grpc_codes = |grpc: Value| -> Vec<String> {
        errors(k8s_cpdp(grpc))
            .into_iter()
            .filter(|c| c == "BST-3077" || c == "BST-3078")
            .collect()
    };
    assert!(grpc_codes(json!({"mode": "generated"})).is_empty());
    // cert-manager writes the key into the Certificate's Secret: a CA-only Secret is required.
    let cm = |ca: Option<&str>| {
        let mut g = json!({"mode": "cert-manager", "issuerRef": issuer});
        if let Some(ca) = ca {
            g["caKubernetesSecret"] = json!(ca);
        }
        grpc_codes(g)
    };
    assert_eq!(cm(None), ["BST-3077"]);
    assert!(cm(Some("ferrum-cp-grpc-ca-only")).is_empty());
    assert_eq!(cm(Some("ferrum-cp-grpc-tls")), ["BST-3078"]);
    // existing on a Kubernetes control plane: kubernetesSecret holds the server key.
    let ex = |server: Option<&str>, ca: Option<&str>| {
        let mut g = json!({"mode": "existing"});
        if let Some(s) = server {
            g["kubernetesSecret"] = json!(s);
        }
        if let Some(ca) = ca {
            g["caKubernetesSecret"] = json!(ca);
        }
        grpc_codes(g)
    };
    assert_eq!(ex(None, Some("cp-ca")), ["BST-3077"]);
    assert_eq!(ex(Some("cp-tls"), None), ["BST-3077"]);
    assert_eq!(ex(Some("cp-tls"), Some("cp-tls")), ["BST-3078"]);
    assert!(ex(Some("cp-tls"), Some("cp-ca")).is_empty());
    // generated mode creates its own CA-only Secret.
    assert_eq!(
        grpc_codes(json!({"mode": "generated", "caKubernetesSecret": "cp-ca"})),
        ["BST-3078"]
    );
    // grpcTls only.
    let mut p = k8s_cpdp(json!({"mode": "generated"}));
    p["spec"]["products"]["edge"]["frontendTls"] =
        json!({"mode": "existing", "kubernetesSecret": "fe", "caKubernetesSecret": "fe-ca"});
    assert!(has(&errors(p), "BST-3078"));
    // A Kubernetes data plane of a VM control plane: kubernetesSecret is the CA-only Secret.
    let mut p = cpdp(false, "existing");
    p["spec"]["profile"] = json!("distributed");
    p["spec"]["products"]["edge"]["grpcTls"] = json!({"mode": "existing",
        "certFile": "cp.crt", "keyFile": {"env": "CP_KEY"}, "caFile": "ca.crt", "kubernetesSecret": "cp-ca"});
    p["spec"]["environments"][0]["targets"][1] = json!(
        {"name": "dp", "type": "kubernetes", "role": "data-plane", "kubernetes": {"context": "b", "namespace": "ferrum"}}
    );
    let e = errors(p.clone());
    assert!(!has(&e, "BST-3077") && !has(&e, "BST-3078"), "{e:?}");
    p["spec"]["products"]["edge"]["grpcTls"]
        .as_object_mut()
        .unwrap()
        .remove("kubernetesSecret");
    assert!(has(&errors(p), "BST-3077"));
}

#[test]
fn rollout_waves() {
    let mut p = cpdp(false, "disabled");
    p["spec"]["environments"][0]["rollout"] = json!({"waves": [["dp"], ["cp"]]});
    assert!(has(&errors(p.clone()), "BST-3083"));
    p["spec"]["environments"][0]["rollout"] = json!({"waves": [["cp"], ["dp", "ghost"]]});
    assert!(has(&errors(p.clone()), "BST-3080"));
    p["spec"]["environments"][0]["rollout"] = json!({"waves": [["cp"], ["dp", "cp"]]});
    assert!(has(&errors(p.clone()), "BST-3082"));
    p["spec"]["environments"][0]["rollout"] = json!({"waves": [["cp"], ["dp"]], "maxParallel": 2});
    ok(p);
}

#[test]
fn promotes_from_must_exist() {
    let e = errors(json!({"spec": {"environments": [
        {"name": "dev", "promotesFrom": "staging", "targets": [{"name": "local", "type": "compose"}]}
    ]}}));
    assert!(has(&e, "BST-3081"));
    ok(json!({"spec": {"environments": [
        {"name": "dev", "targets": [{"name": "local", "type": "compose"}]},
        {"name": "staging", "promotesFrom": "dev", "targets": [{"name": "local", "type": "compose", "compose": {"projectName": "demo-stg"}}]}
    ]}}));
}

#[test]
fn edge_env_reserved_and_secretish_names_refused() {
    for name in [
        "FERRUM_MODE",
        "FERRUM_LOG_LEVEL",
        "FERRUM_DB_URL",
        "FERRUM_ADMIN_JWT_SECRET_FILE",
        "FERRUM_FOO_VAULT",
        "FERRUM_PLUGIN_SECRET_X",
        "FERRUM_X_PASSWORD",
        "FERRUM_API_TOKEN",
        "FERRUM_SIGNING_KEY",
        "FERRUM_HMAC_SECRET",
    ] {
        let e = errors(json!({"spec": {"products": {"edge": {"env": {name: "x"}}}}}));
        assert!(has(&e, "BST-3050"), "{name}: {e:?}");
    }
    ok(
        json!({"spec": {"products": {"edge": {"env": {"FERRUM_MAX_HEADER_SIZE_BYTES": "32768", "FERRUM_TLS_KEYLOG": "false"}}}}}),
    );
    assert!(edge_env_violation("FERRUM_POOL_MAX_IDLE_PER_HOST").is_none());
}

#[test]
fn kubernetes_targets_need_explicit_context_block() {
    let e = errors(
        json!({"spec": {"environments": [{"name": "dev", "targets": [{"name": "k", "type": "kubernetes"}]}]}}),
    );
    assert!(has(&e, "BST-3060"));
    let e = errors(
        json!({"spec": {"environments": [{"name": "dev", "targets": [
            {"name": "k", "type": "compose", "kubernetes": {"context": "c", "namespace": "n"}}
        ]}]}}),
    );
    assert!(has(&e, "BST-3061"));
}

#[test]
fn vm_needs_hosts_or_inventory() {
    let e = errors(
        json!({"spec": {"environments": [{"name": "dev", "targets": [{"name": "h", "type": "vm", "vm": {}}]}]}}),
    );
    assert!(has(&e, "BST-3062"));
}

#[test]
fn compose_project_collision() {
    let e = errors(
        json!({"spec": {"environments": [{"name": "dev", "targets": [
            {"name": "a", "type": "compose"}, {"name": "b", "type": "compose"}
        ]}]}}),
    );
    assert!(has(&e, "BST-3063"));
    // The default project is `<stack>_<env>` (demo_dev): a target keeping an earlier
    // `<stack>-<env>` project by name does not collide with it.
    ok(
        json!({"spec": {"environments": [{"name": "dev", "targets": [
            {"name": "a", "type": "compose"},
            {"name": "b", "type": "compose", "compose": {"projectName": "demo-dev"}}
        ]}]}}),
    );
    // Two explicit names that are equal still collide.
    let e = errors(
        json!({"spec": {"environments": [{"name": "dev", "targets": [
            {"name": "a", "type": "compose", "compose": {"projectName": "shared"}},
            {"name": "b", "type": "compose", "compose": {"projectName": "shared"}}
        ]}]}}),
    );
    assert!(has(&e, "BST-3063"));
}

#[test]
fn k8s_secret_refs_refused_on_compose() {
    let e = errors(
        json!({"spec": {"secrets": {"edgeAdminJwt": {"kubernetes": {"name": "x", "key": "y"}}}}}),
    );
    assert!(has(&e, "BST-3041"));
}

#[test]
fn k8s_secret_grouping_rules() {
    // mixing generate and externalSecret in ferrum-foundry-credentials is refused
    let mut p = k8s_api_mgmt(false);
    p["spec"]["secrets"]["foundryTrustedProxy"] = json!({"generate": {}});
    assert!(has(&errors(p), "BST-3043"));
    // adopting foundry credentials while the admin JWT comes from elsewhere would need a copy
    let mut p = k8s_api_mgmt(false);
    p["spec"]["secrets"]["foundryTrustedProxy"] =
        json!({"kubernetes": {"name": "corp-foundry", "key": "trusted-proxy-secret"}});
    assert!(has(&errors(p), "BST-3042"));
    // fully adopted: OK
    let mut p = k8s_api_mgmt(false);
    p["spec"]["products"]["foundry"] = json!({"enabled": false});
    p["spec"]["products"]["nexus"] = json!({"enabled": false});
    p["spec"]["secrets"]["edgeAdminJwt"] =
        json!({"kubernetes": {"name": "corp-edge", "key": "jwt"}});
    ok(p);
    // managed evaluation postgres needs a readable password
    let mut p = k8s_api_mgmt(false);
    p["spec"]["databases"]["edge"] = json!({"engine": "postgres", "ownership": "managed"});
    assert!(has(&errors(p), "BST-3044"));
}

#[test]
fn referenced_database_needs_url() {
    let e = errors(json!({"spec": {
        "products": {"edge": {"mode": "database", "database": "edge"}},
        "databases": {"edge": {"engine": "postgres", "ownership": "referenced"}}
    }}));
    assert!(has(&e, "BST-3040"));
    let e = errors(json!({"spec": {
        "products": {"edge": {"mode": "database", "database": "edge"}},
        "databases": {"edge": {"engine": "postgres", "ownership": "referenced", "url": {"generate": {}}}}
    }}));
    assert!(has(&e, "BST-3047"));
    let _ = DB_EDGE;
}

#[test]
fn diagnostics_carry_pointers_and_hints() {
    let f = fixture(json!({"spec": {"products": {"edge": {"mode": "database"}}}}));
    let d = validate_stack(&f.loaded, &Catalog::load().unwrap(), None);
    let x = d.iter().find(|d| d.code == "BST-3003").unwrap();
    assert_eq!(x.path.as_deref(), Some("/spec/products/edge/database"));
    assert_eq!(x.environment.as_deref(), Some("dev"));
    assert_eq!(x.category, Category::Validation);
}

#[test]
fn compose_limits_and_common_infra_variables() {
    let e = errors(
        json!({"spec": {"products": {"foundry": {"enabled": true, "authMode": "trusted-proxy"}},
        "secrets": {"edgeAdminJwt": {"generate": {}}, "foundryTrustedProxy": {"generate": {}}}}}),
    );
    assert!(has(&e, "BST-3068"), "{e:?}");
    let e = errors(
        json!({"spec": {"environments": [{"name": "dev", "targets": [
            {"name": "aws", "type": "vm", "region": "eu-west-1",
             "vm": {"hosts": [{"name": "a", "address": "10.0.0.1"}]},
             "infrastructure": {"provider": "aws", "ownership": "managed", "blueprint": "aws-vm-fleet",
                                "variables": {"region": "x", "vpc_id": "vpc-1"}}}
        ]}]}}),
    );
    assert!(has(&e, "BST-3093"), "{e:?}");
}

#[test]
fn viewer_jwt_must_differ_from_admin_and_cp_dp_keys() {
    ok(json!({"spec": {"secrets": {"edgeAdminJwtViewer": {"generate": {}}}}}));
    ok(
        json!({"spec": {"secrets": {"edgeAdminJwt": {"env": "A"}, "edgeAdminJwtViewer": {"env": "V"}}}}),
    );
    let e = errors(
        json!({"spec": {"secrets": {"edgeAdminJwt": {"env": "A"}, "edgeAdminJwtViewer": {"env": "A"}}}}),
    );
    assert!(has(&e, "BST-3045"), "{e:?}");
    let e = errors(
        json!({"spec": {"secrets": {"edgeCpDpJwt": {"env": "C"}, "edgeAdminJwtViewer": {"env": "C"}}}}),
    );
    assert!(has(&e, "BST-3045"), "{e:?}");
    // the viewer env name cannot be smuggled through edge.env
    let e = errors(
        json!({"spec": {"products": {"edge": {"env": {"FERRUM_ADMIN_JWT_VIEWER_SECRET": "x"}}}}}),
    );
    assert!(!e.is_empty());
}

#[test]
fn http3_needs_frontend_tls() {
    let e = errors(json!({"spec": {"products": {"edge": {"http3": true}}}}));
    assert!(has(&e, "BST-3013"), "{e:?}");
    let e = errors(
        json!({"spec": {"products": {"edge": {"http3": true, "frontendTls": {"mode": "disabled"}}}}}),
    );
    assert!(has(&e, "BST-3013"), "{e:?}");
    ok(
        json!({"spec": {"products": {"edge": {"http3": true, "frontendTls": {"mode": "generated"}}}}}),
    );
}

#[test]
fn frontend_tls_sources_per_target_type() {
    // compose: generated or existing with certFile + keyFile; never cert-manager.
    let e = errors(
        json!({"spec": {"products": {"edge": {"frontendTls": {"mode": "cert-manager", "issuerRef": {"name": "le"}}}}}}),
    );
    assert!(has(&e, "BST-3016"), "{e:?}");
    let e = errors(
        json!({"spec": {"products": {"edge": {"frontendTls": {"mode": "existing", "certFile": "tls.crt"}}}}}),
    );
    assert!(has(&e, "BST-3016"), "{e:?}");
    ok(
        json!({"spec": {"products": {"edge": {"frontendTls": {"mode": "existing", "certFile": "tls.crt", "keyFile": {"file": "tls.key"}}}}}}),
    );
    // kubernetes: existing names the kubernetes.io/tls Secret.
    let k8s = json!([{"name": "dev", "targets": [{"name": "k", "type": "kubernetes", "kubernetes": {"context": "kind-x", "namespace": "ferrum"}}]}]);
    let e = errors(
        json!({"spec": {"environments": k8s, "products": {"edge": {"frontendTls": {"mode": "existing"}}}}}),
    );
    assert!(has(&e, "BST-3016"), "{e:?}");
    ok(
        json!({"spec": {"environments": k8s, "products": {"edge": {"frontendTls": {"mode": "existing", "kubernetesSecret": "edge-tls"}}}}}),
    );
    // kubernetes: cert-manager is refused by validate, as render refuses it (BST-4104).
    let e = errors(
        json!({"spec": {"environments": k8s, "products": {"edge": {"frontendTls": {"mode": "cert-manager", "issuerRef": {"name": "le"}}}}}}),
    );
    assert_eq!(e, ["BST-4104"]);
    // VM hosts: not rendered, reported.
    let vm = json!([{"name": "dev", "targets": [{"name": "h", "type": "vm", "vm": {"hosts": [{"name": "a", "address": "10.0.0.1"}]}}]}]);
    let w = warnings(
        json!({"spec": {"environments": vm, "products": {"edge": {"frontendTls": {"mode": "generated"}}}}}),
    );
    assert!(has(&w, "BST-3017"), "{w:?}");
}

fn fleet(protected: bool, infra: Value) -> Value {
    let mut i = json!({"provider": "aws", "ownership": "managed", "blueprint": "aws-vm-fleet"});
    deep_merge(&mut i, &infra, "", &|_: &str| false);
    json!({"spec": {"environments": [{"name": "prod", "protected": protected, "targets": [
        {"name": "fleet", "type": "vm", "region": "eu-west-1", "infrastructure": i}
    ]}]}})
}

#[test]
fn a_ca_file_is_reported_because_nothing_reads_it() {
    let existing = json!({"mode": "existing", "certFile": "tls.crt", "keyFile": {"file": "tls.key"}, "caFile": "ca.crt"});
    let f = fixture(json!({"spec": {"products": {"edge": {
        "frontendTls": existing,
        "admin": {"tls": {"mode": "disabled", "caFile": "ca.crt"}},
        "grpcTls": {"mode": "disabled", "caFile": "ca.crt"},
    }}}}));
    let found = validate_stack(&f.loaded, &Catalog::load().unwrap(), None);
    assert!(!found.iter().any(Diagnostic::is_error), "{found:?}");
    let paths: Vec<_> = found
        .iter()
        .filter(|d| d.code == "BST-3089")
        .map(|d| d.path.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        paths,
        [
            "/spec/products/edge/frontendTls/caFile",
            "/spec/products/edge/admin/tls/caFile",
            "/spec/products/edge/grpcTls/caFile",
        ]
    );
    let w = warnings(
        json!({"spec": {"products": {"edge": {"frontendTls": {"mode": "existing", "certFile": "tls.crt", "keyFile": {"file": "tls.key"}}}}}}),
    );
    assert!(!has(&w, "BST-3089"), "{w:?}");

    // The hint names a Secret only in the modes that take one, and a disabled Edge has the
    // warning too.
    for (mode, names_a_secret) in [
        ("disabled", false),
        ("generated", false),
        ("existing", true),
        ("cert-manager", true),
    ] {
        for enabled in [true, false] {
            let f = fixture(json!({"spec": {"products": {"edge": {
                "enabled": enabled,
                "grpcTls": {"mode": mode, "caFile": "ca.crt"},
            }}}}));
            let found = validate_stack(&f.loaded, &Catalog::load().unwrap(), None);
            let d = found.iter().find(|d| d.code == "BST-3089").unwrap();
            let hint = d.hint.clone().unwrap();
            assert_eq!(
                hint.contains("caKubernetesSecret"),
                names_a_secret,
                "{mode}, enabled {enabled}: {hint}"
            );
        }
    }
}

/// Two targets with a control plane would run two Nexus writers on one database. The hint offers a
/// data plane only with the VM control plane that it needs.
#[test]
fn a_second_nexus_target_becomes_a_data_plane_of_a_vm_control_plane_only() {
    let target = |name: &str, role: &str| json!({"name": name, "type": "kubernetes", "role": role, "kubernetes": {"context": name, "namespace": "ferrum"}});
    let stack = |second: &str| {
        let mut p = cpdp(false, "generated");
        p["spec"]["products"]["nexus"] = json!({"enabled": true, "database": "edge"});
        p["spec"]["environments"][0]["targets"] = json!([target("a", "all"), target("b", second)]);
        p
    };
    let f = fixture(stack("all"));
    let found = validate_stack(&f.loaded, &Catalog::load().unwrap(), None);
    let writers = found.iter().find(|d| d.code == "BST-3076").unwrap();
    let hint = writers.hint.as_deref().unwrap();
    assert!(hint.contains("needs a vm target"), "{hint}");
    assert!(hint.contains("keep one target with role: all"), "{hint}");
    // On Kubernetes alone, a data plane only exchanges one error for another.
    let e = errors(stack("data-plane"));
    assert!(!has(&e, "BST-3076") && has(&e, "BST-3072"), "{e:?}");
}

#[test]
fn frontend_tls_warning_names_a_variable_the_blueprint_declares() {
    for (provider, blueprint, variable) in [
        ("aws", "aws-vm-fleet", "edge_env"),
        ("aws", "aws-vm-fleet", "edge_secret_env"),
        ("azure", "azure-vmss-fleet", "edge_secrets"),
        ("gcp", "gcp-mig-fleet", "edge_secrets"),
    ] {
        let declared =
            crate::embedded::text(&format!("terraform/blueprints/{blueprint}/variables.tf"))
                .unwrap();
        assert!(
            declared.contains(&format!("variable \"{variable}\"")),
            "{blueprint} does not declare {variable}"
        );
        let mut patch = fleet(false, json!({"provider": provider, "blueprint": blueprint}));
        patch["spec"]["products"] = json!({"edge": {"frontendTls": {"mode": "generated"}}});
        let f = fixture(patch);
        let found = validate_stack(&f.loaded, &Catalog::load().unwrap(), None);
        let tls = found.iter().find(|d| d.code == "BST-3017").unwrap();
        assert!(
            tls.message.contains(&format!("in {variable}")),
            "{blueprint}: {}",
            tls.message
        );
        // Only the map of AWS takes names with a native suffix, and no others.
        assert_eq!(
            tls.message
                .contains("with the suffix _AWS in edge_secret_env"),
            provider == "aws",
            "{blueprint}: {}",
            tls.message
        );
    }
}

#[test]
fn protected_managed_infrastructure_needs_a_remote_backend() {
    let s3 = json!({"backend": {"type": "s3", "config": {"bucket": "b", "key": "k", "region": "eu-west-1"}}});
    let local = json!({"backend": {"type": "local", "config": {"path": "x.tfstate"}}});
    assert!(has(&errors(fleet(true, json!({}))), "BST-3094"));
    assert!(has(&errors(fleet(true, local)), "BST-3094"));
    let e = errors(fleet(true, s3));
    assert!(!has(&e, "BST-3094"), "{e:?}");
    let e = errors(fleet(false, json!({})));
    assert!(!has(&e, "BST-3094"), "{e:?}");
}

#[test]
fn backend_config_refuses_credentials_and_unknown_parameters() {
    let backend = |kind: &str, config: Value| {
        fleet(false, json!({"backend": {"type": kind, "config": config}}))
    };
    for (kind, key) in [
        ("s3", "access_key"),
        ("s3", "secret_key"),
        ("s3", "token"),
        ("s3", "sse_customer_key"),
        ("azurerm", "access_key"),
        ("azurerm", "sas_token"),
        ("azurerm", "client_secret"),
        ("azurerm", "client_certificate_password"),
        ("azurerm", "oidc_request_token"),
        ("gcs", "credentials"),
        ("gcs", "access_token"),
        ("gcs", "encryption_key"),
    ] {
        let e = errors(backend(kind, json!({key: "x"})));
        assert!(has(&e, "BST-3023"), "{kind}.{key}: {e:?}");
    }
    // Unknown keys fail closed (a credential under another name, a typo).
    let e = errors(backend("s3", json!({"bucket": "b", "secret": "x"})));
    assert!(has(&e, "BST-3024"), "{e:?}");
    assert!(!has(&e, "BST-3023"), "{e:?}");
    // The documented non-secret parameters the examples and qualification stacks use.
    for (kind, config) in [
        (
            "s3",
            json!({"bucket": "b", "key": "k", "region": "eu-west-1", "encrypt": true, "use_lockfile": true}),
        ),
        (
            "azurerm",
            json!({"resource_group_name": "rg", "storage_account_name": "sa", "container_name": "c", "key": "k", "use_oidc": true, "use_azuread_auth": true}),
        ),
        ("gcs", json!({"bucket": "b", "prefix": "p"})),
        ("local", json!({"path": "x.tfstate"})),
    ] {
        let e = errors(backend(kind, config));
        assert!(
            !has(&e, "BST-3023") && !has(&e, "BST-3024"),
            "{kind}: {e:?}"
        );
    }
}

#[test]
fn two_targets_never_share_a_remote_state() {
    let fleet_target = |name: &str, key: &str| {
        json!({"name": name, "type": "vm", "region": "eu-west-1", "infrastructure": {
            "provider": "aws", "ownership": "managed", "blueprint": "aws-vm-fleet",
            "backend": {"type": "s3", "config": {"bucket": "b", "key": key, "region": "eu-west-1"}}
        }})
    };
    let stack = |staging_key: &str, prod_key: &str| {
        json!({"spec": {"environments": [
            {"name": "staging", "targets": [fleet_target("a", staging_key)]},
            {"name": "prod", "targets": [fleet_target("a", prod_key)]}
        ]}})
    };
    let e = errors(stack("shop/a.tfstate", "shop/a.tfstate"));
    assert!(has(&e, "BST-3025"), "{e:?}");
    let e = errors(stack("shop/staging/a.tfstate", "shop/prod/a.tfstate"));
    assert!(!has(&e, "BST-3025"), "{e:?}");
    // Bastion runs OpenTofu in the default workspace, where the s3 backend ignores
    // workspace_key_prefix: the same bucket and key is the same state.
    let mut s = stack("shop/a.tfstate", "shop/a.tfstate");
    s["spec"]["environments"][0]["targets"][0]["infrastructure"]["backend"]["config"]["workspace_key_prefix"] =
        json!("staging");
    s["spec"]["environments"][1]["targets"][0]["infrastructure"]["backend"]["config"]["workspace_key_prefix"] =
        json!("prod");
    assert!(has(&errors(s), "BST-3025"));
}

#[test]
fn remote_state_locations_follow_the_default_workspace() {
    use crate::model::Backend;
    use crate::render::infra::remote_state_location;
    let loc = |kind: &str, config: serde_json::Value| {
        let b: Backend = serde_json::from_value(json!({"type": kind, "config": config})).unwrap();
        remote_state_location(&b)
    };
    assert_eq!(
        loc(
            "s3",
            json!({"bucket": "b", "key": "k", "workspace_key_prefix": "w"})
        ),
        loc("s3", json!({"bucket": "b", "key": "k"}))
    );
    // the gcs backend trims and adds the slashes around prefix itself
    assert_eq!(
        loc("gcs", json!({"bucket": "b", "prefix": "/shop/a/"})),
        loc("gcs", json!({"bucket": "b", "prefix": "shop/a"}))
    );
    assert_ne!(
        loc("gcs", json!({"bucket": "b", "prefix": "shop/a"})),
        loc("gcs", json!({"bucket": "b", "prefix": "shop/b"}))
    );
    assert_eq!(loc("local", json!({"path": "x"})), None);
}

#[test]
fn backend_parameter_lists_never_overlap() {
    use crate::render::infra::{backend_allowed_keys, backend_credential_keys};
    for kind in ["local", "s3", "azurerm", "gcs"] {
        for k in backend_credential_keys(kind) {
            assert!(!backend_allowed_keys(kind).contains(k), "{kind}.{k}");
        }
    }
}

#[test]
fn gcs_backend_allows_impersonate_service_account_delegates_list_and_renders_hcl() {
    use crate::render::infra::backend_tf;
    let mut cfg = std::collections::BTreeMap::new();
    cfg.insert("bucket".into(), json!("qual-state"));
    cfg.insert("prefix".into(), json!("bastion/bq-1"));
    cfg.insert(
        "impersonate_service_account".into(),
        json!("tf-state@proj.iam.gserviceaccount.com"),
    );
    cfg.insert(
        "impersonate_service_account_delegates".into(),
        json!(["hop1@proj.iam.gserviceaccount.com"]),
    );
    let hcl = backend_tf("gcs", &cfg);
    assert!(
        hcl.contains(
            "impersonate_service_account_delegates = [\"hop1@proj.iam.gserviceaccount.com\"]"
        ),
        "{hcl}"
    );
    let stack = json!({
        "spec": {
            "environments": [{
                "name": "dev",
                "targets": [{
                    "name": "gcp",
                    "type": "vm",
                    "region": "europe-west1",
                    "infrastructure": {
                        "provider": "gcp",
                        "ownership": "managed",
                        "blueprint": "gcp-mig-fleet",
                        "backend": {
                            "type": "gcs",
                            "config": {
                                "bucket": "qual-state",
                                "prefix": "bastion/bq-1",
                                "impersonate_service_account": "tf-state@proj.iam.gserviceaccount.com",
                                "impersonate_service_account_delegates": ["hop1@proj.iam.gserviceaccount.com"]
                            }
                        },
                        "variables": {"project_id": "demo", "proxy_ingress_cidrs": ["10.0.0.1/32"]}
                    }
                }]
            }]
        }
    });
    let e = errors(stack);
    assert!(!has(&e, "BST-3024") && !has(&e, "BST-3023"), "{e:?}");
    let bad_scalar_for_delegates = json!({
        "spec": {
            "environments": [{
                "name": "dev",
                "targets": [{
                    "name": "gcp",
                    "type": "vm",
                    "region": "europe-west1",
                    "infrastructure": {
                        "provider": "gcp",
                        "ownership": "managed",
                        "blueprint": "gcp-mig-fleet",
                        "backend": {
                            "type": "gcs",
                            "config": {
                                "bucket": "qual-state",
                                "prefix": "bastion/bq-1",
                                "impersonate_service_account_delegates": "not-a-list"
                            }
                        },
                        "variables": {"project_id": "demo", "proxy_ingress_cidrs": ["10.0.0.1/32"]}
                    }
                }]
            }]
        }
    });
    assert!(has(&errors(bad_scalar_for_delegates), "BST-3024"));
    let bad_list_for_scalar = json!({
        "spec": {
            "environments": [{
                "name": "dev",
                "targets": [{
                    "name": "gcp",
                    "type": "vm",
                    "region": "europe-west1",
                    "infrastructure": {
                        "provider": "gcp",
                        "ownership": "managed",
                        "blueprint": "gcp-mig-fleet",
                        "backend": {
                            "type": "gcs",
                            "config": {
                                "bucket": ["qual-state"],
                                "prefix": "bastion/bq-1"
                            }
                        },
                        "variables": {"project_id": "demo", "proxy_ingress_cidrs": ["10.0.0.1/32"]}
                    }
                }]
            }]
        }
    });
    assert!(has(&errors(bad_list_for_scalar), "BST-3024"));
}

#[test]
fn jinja_in_values_that_reach_ansible_is_refused() {
    let vm = |edge: Value, address: &str| {
        json!({"spec": {"products": {"edge": edge}, "environments": [{"name": "dev", "targets": [
            {"name": "h", "type": "vm", "vm": {"hosts": [{"name": "a", "address": address}]}}
        ]}]}})
    };
    let e = errors(vm(
        json!({"env": {"FERRUM_LOG_FORMAT": "{{ lookup('pipe', 'id') }}"}}),
        "10.0.0.1",
    ));
    assert!(has(&e, "BST-3018"), "{e:?}");
    assert!(has(&errors(vm(json!({}), "10.0.0.1{% raw %}")), "BST-3018"));
    assert!(has(&errors(vm(json!({}), "{# c #}10.0.0.1")), "BST-3018"));
    let e = errors(vm(json!({}), "10.0.0.1"));
    assert!(!has(&e, "BST-3018"), "{e:?}");
    // Compose renders no Ansible: the same value is not refused there.
    let e =
        errors(json!({"spec": {"products": {"edge": {"env": {"FERRUM_LOG_FORMAT": "{{ x }}"}}}}}));
    assert!(!has(&e, "BST-3018"), "{e:?}");
}

#[test]
fn blueprint_installed_edge_takes_mode_and_resources_from_the_stack() {
    let vars = |v: Value| json!({"variables": v});
    let e = errors(fleet(false, json!({})));
    assert!(!has(&e, "BST-3019") && !has(&e, "BST-3021"), "{e:?}");
    // The same value is accepted; a different one, or a second resources document, is not.
    let e = errors(fleet(false, vars(json!({"edge_mode": "file"}))));
    assert!(!has(&e, "BST-3021"), "{e:?}");
    assert!(has(
        &errors(fleet(false, vars(json!({"edge_mode": "database"})))),
        "BST-3021"
    ));
    assert!(has(
        &errors(fleet(
            false,
            vars(json!({"resources_yaml": "version: \"1\"\n"}))
        )),
        "BST-3019"
    ));
    // azure-vmss-fleet names the variable `mode`.
    let azure =
        json!({"provider": "azure", "blueprint": "azure-vmss-fleet", "variables": {"mode": "dp"}});
    assert!(has(&errors(fleet(false, azure)), "BST-3021"));
    // Hosts listed: Ansible installs Edge, the blueprint variables are the operator's.
    let e = errors(
        json!({"spec": {"environments": [{"name": "prod", "targets": [
            {"name": "fleet", "type": "vm", "region": "eu-west-1",
             "vm": {"hosts": [{"name": "a", "address": "10.0.0.1"}]},
             "infrastructure": {"provider": "aws", "ownership": "managed", "blueprint": "aws-vm-fleet",
                                "variables": {"edge_mode": "database", "resources_yaml": "x"}}}
        ]}]}}),
    );
    assert!(!has(&e, "BST-3019") && !has(&e, "BST-3021"), "{e:?}");
}

/// Docker refuses overlapping bridge pools, so Compose targets of one stack need distinct
/// private networks (issue #45).
#[test]
fn compose_targets_need_distinct_networks() {
    // Two environments, default subnets: derived from distinct project names, no finding.
    let mut p = json!({"spec": {"environments": [
        {"name": "dev", "targets": [{"name": "local", "type": "compose"}]},
        {"name": "qa", "targets": [{"name": "local", "type": "compose",
            "compose": {"ports": {"proxyHttp": 18000, "proxyHttps": 18443, "admin": 19000}}}]}
    ]}});
    assert!(!has(&errors(p.clone()), "BST-3084"));
    assert!(!has(&warnings(p.clone()), "BST-3085"));
    // The same explicit subnet in two environments: a warning (they may use different daemons).
    p["spec"]["environments"][0]["targets"][0]["compose"] =
        json!({"networkSubnet": "10.240.0.0/24"});
    p["spec"]["environments"][1]["targets"][0]["compose"]["networkSubnet"] =
        json!("10.240.0.128/25");
    assert!(has(&warnings(p.clone()), "BST-3085"));
    assert!(!has(&errors(p), "BST-3084"));
    // The same explicit project name in two environments derives the same subnet: a warning.
    let p = json!({"spec": {"environments": [
        {"name": "dev", "targets": [{"name": "local", "type": "compose", "compose": {"projectName": "shop"}}]},
        {"name": "qa", "targets": [{"name": "local", "type": "compose", "compose": {"projectName": "shop",
            "ports": {"proxyHttp": 18000, "proxyHttps": 18443, "admin": 19000}}}]}
    ]}});
    assert!(has(&warnings(p), "BST-3085"));
    // Two targets of one environment (distinct projects) on overlapping networks: an error.
    let mut p = json!({"spec": {"environments": [{"name": "dev", "targets": [
        {"name": "a", "type": "compose", "compose": {"projectName": "a", "networkSubnet": "10.231.0.0/16"}},
        {"name": "b", "type": "compose", "compose": {"projectName": "b",
            "ports": {"proxyHttp": 18000, "proxyHttps": 18443, "admin": 19000}}}
    ]}]}});
    let e = errors(p.clone());
    assert!(has(&e, "BST-3084"), "{e:?}");
    // Validating another environment only (deploy, status, destroy) is not blocked by it.
    let mut q = p.clone();
    q["spec"]["environments"].as_array_mut().unwrap().push(
        json!({"name": "prod", "targets": [{"name": "local", "type": "compose",
            "compose": {"networkSubnet": "10.250.0.0/24",
                "ports": {"proxyHttp": 28000, "proxyHttps": 28443, "admin": 29000}}}]}),
    );
    let f = fixture(q);
    let c = Catalog::load().unwrap();
    let only = |env: &str| -> Vec<String> {
        validate_stack(&f.loaded, &c, Some(env))
            .into_iter()
            .filter(Diagnostic::is_error)
            .map(|d| d.code)
            .collect()
    };
    assert!(!has(&only("prod"), "BST-3084"));
    assert!(has(&only("dev"), "BST-3084"));
    p["spec"]["environments"][0]["targets"][0]["compose"]["networkSubnet"] = json!("10.232.0.0/24");
    let e = errors(p);
    assert!(!has(&e, "BST-3084"), "{e:?}");
}

/// Each environment is merged at most once per validation, only when it is needed, and the
/// configuration left for the caller is the one a merge of its own gives.
#[test]
fn validation_merges_each_needed_environment_once() {
    let c = Catalog::load().unwrap();
    let env = |i: usize, kind: &str| {
        let mut t = json!({"name": "t", "type": kind});
        if kind == "kubernetes" {
            t["kubernetes"] = json!({"context": format!("c{i}"), "namespace": "edge"});
        }
        json!({"name": format!("e{i}"), "targets": [t]})
    };
    for n in [1, 10] {
        // Kubernetes only: a filtered validation needs its own environment and no other.
        let envs: Vec<Value> = (0..n).map(|i| env(i, "kubernetes")).collect();
        let f = fixture(json!({"spec": {"environments": envs}}));
        let mut eff = load::Effectives::new(&f.loaded, &c);
        let shared = validate_stack_with(&f.loaded, &c, Some("e0"), &mut eff);
        assert_eq!(eff.built(), ["e0"]);
        assert_eq!(shared, validate_stack(&f.loaded, &c, Some("e0")));
        // Compose networks are compared across environments: those are merged, once each.
        let envs: Vec<Value> = (0..n).map(|i| env(i, "compose")).collect();
        let f = fixture(json!({"spec": {"environments": envs}}));
        let mut eff = load::Effectives::new(&f.loaded, &c);
        validate_stack_with(&f.loaded, &c, Some("e0"), &mut eff);
        assert_eq!(eff.built().len(), n);
        let own = load::effective(&f.loaded, &c, "e0").unwrap();
        assert_eq!(format!("{:?}", eff.take("e0").unwrap()), format!("{own:?}"));
    }
}

/// An environment whose merge is invalid is reported once, with its own diagnostics, and only
/// when it is validated; the others are still checked.
#[test]
fn an_invalid_merge_is_reported_for_its_environment_only() {
    let c = Catalog::load().unwrap();
    let f = fixture(json!({"spec": {"environments": [
        {"name": "bad", "overrides": {"products": {"edge": {"replicas": "many"}}},
         "targets": [{"name": "local", "type": "compose"}]},
        {"name": "good", "targets": [{"name": "local", "type": "compose",
            "compose": {"ports": {"proxyHttp": 18000, "proxyHttps": 18443, "admin": 19000}}}]}
    ]}}));
    let count = |only| {
        validate_stack(&f.loaded, &c, only)
            .iter()
            .filter(|d| d.code == "BST-1002")
            .count()
    };
    let own = load::effective(&f.loaded, &c, "bad").unwrap_err();
    assert!(!own.diagnostics.is_empty());
    assert_eq!(count(None), own.diagnostics.len());
    assert_eq!(count(Some("bad")), own.diagnostics.len());
    assert_eq!(count(Some("good")), 0);
}

#[test]
fn cidr_overlap() {
    assert!(cidrs_overlap("10.231.0.0/24", "10.231.0.0/24"));
    assert!(cidrs_overlap("10.231.0.0/16", "10.231.56.0/24"));
    assert!(cidrs_overlap("10.231.56.128/25", "10.231.56.0/24"));
    assert!(!cidrs_overlap("10.231.56.0/24", "10.231.57.0/24"));
    assert!(cidrs_overlap("0.0.0.0/0", "192.168.0.0/16"));
    assert!(cidrs_overlap("fd00::/64", "fd00::/64"));
    assert!(!cidrs_overlap("fd00::/64", "fd01::/64"));
    assert!(cidrs_overlap("fd00::/48", "fd00:0:0:1::/64"));
    assert!(!cidrs_overlap("fd00::/48", "fd00:1::/64"));
    assert!(!cidrs_overlap("0.0.0.0/0", "::/0"));
    assert!(cidrs_equal("FD00:0:0:0:0:0:0:0/64", "fd00::/64"));
    assert!(cidrs_equal("10.231.0.0/24", "10.231.0.0/24"));
    assert!(!cidrs_equal("10.231.0.0/24", "10.231.0.0/16"));
    assert!(!cidrs_equal("10.231.0.0/24", "10.231.56.0/24"));
}
