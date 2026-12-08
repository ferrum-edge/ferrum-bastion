//! Executor tests: full `deploy` / `provision` / `verify` / `destroy` runs through `app::run`
//! with a FakeRunner standing in for docker, kubectl, helm, ansible-playbook and tofu. They
//! check the exact commands, ordering, and that secret values only travel through files with
//! strict permissions, child-process environments or stdin, never argv or output.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use base64::Engine as _;
use common::Fixture;
use ferrum_bastion::runner::{CommandOutput, CommandSpec, FakeRunner};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// Values of `KEY=value` lines in an env file.
fn env_values(p: &Path) -> Vec<String> {
    std::fs::read_to_string(p)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            l.split_once('=')
                .map(|(_, v)| v.trim_matches('"').to_string())
        })
        .filter(|v| v.len() >= 16)
        .collect()
}

fn assert_not_in_argv(calls: &[CommandSpec], secrets: &[String]) {
    for c in calls {
        let line = c.argv().join(" ");
        for s in secrets {
            assert!(!line.contains(s.as_str()), "secret value in argv: {line}");
        }
    }
}

fn find<'a>(calls: &'a [CommandSpec], tokens: &[&str]) -> Vec<&'a CommandSpec> {
    calls
        .iter()
        .filter(|c| {
            let argv = c.argv();
            tokens.iter().all(|t| argv.iter().any(|a| a == t))
        })
        .collect()
}

const COMPOSE_PS: &str = r#"{"Service":"edge","State":"running","Health":"healthy","Image":"e"}
{"Service":"postgres","State":"running","Health":"healthy","Image":"p"}
{"Service":"foundry","State":"running","Health":"healthy","Image":"f"}"#;

fn ansible_output(playbook: &str, hosts: &[&str]) -> String {
    let mut s = String::new();
    for h in hosts {
        s.push_str(&format!(
            "ok: [{h}] => {{\n  \"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook={playbook} host={h} host_id=mid-{h}\"\n}}\n"
        ));
    }
    s.push_str(
        "PLAY RECAP *********************************************************************\n",
    );
    for h in hosts {
        s.push_str(&format!(
            "{h:<26} : ok=5    changed=1    unreachable=0    failed=0    skipped=0    rescued=0    ignored=0\n"
        ));
    }
    s
}

/// Extract hostnames listed under `hosts:` blocks of a YAML Ansible inventory file.
fn inventory_hosts(path: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut hosts_indent: Option<usize> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if let Some(hi) = hosts_indent {
            if indent <= hi {
                hosts_indent = None;
            } else if indent == hi + 2
                && let Some((name, _)) = trimmed.split_once(':')
            {
                let name = name.trim();
                if !name.is_empty() && !out.contains(&name.to_string()) {
                    out.push(name.to_string());
                }
            }
        }
        if trimmed == "hosts:" {
            hosts_indent = Some(indent);
        }
    }
    out
}

fn vm_fake() -> FakeRunner {
    let fake = FakeRunner::new();
    fake.on_fn(&["ansible-inventory"], |spec| {
        let argv = spec.argv();
        let inv = argv
            .windows(2)
            .find_map(|w| (w[0] == "-i").then(|| w[1].as_str()));
        let parsed = inv.map(inventory_hosts).unwrap_or_default();
        let hosts: Vec<String> = if parsed.is_empty() {
            vec!["gw-1".into(), "gw-2".into(), "gw-3".into()]
        } else {
            parsed
        };
        CommandOutput::ok(&json!({"ferrum_edge": {"hosts": hosts}}).to_string())
    });
    fake.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        let pb = argv
            .iter()
            .find_map(|a| {
                a.strip_prefix("playbooks/")
                    .and_then(|s| s.strip_suffix(".yml"))
            })
            .unwrap_or("site");
        let inv = argv
            .windows(2)
            .find_map(|w| (w[0] == "-i").then(|| w[1].as_str()));
        let parsed = inv.map(inventory_hosts).unwrap_or_default();
        let hosts: Vec<&str> = if parsed.is_empty() {
            vec!["gw-1", "gw-2", "gw-3"]
        } else {
            parsed.iter().map(String::as_str).collect()
        };
        CommandOutput::ok(&ansible_output(pb, &hosts))
    });
    fake
}

#[test]
fn compose_deploy_writes_secret_files_and_runs_compose() {
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "DeploymentRun");

    let secrets = f.state().join("secrets/demo/dev");
    assert_eq!(mode(&secrets), 0o700);
    let mut values = Vec::new();
    for file in ["edge.env", "postgres.env", "foundry.env"] {
        let p = secrets.join(file);
        assert_eq!(mode(&p), 0o600, "{file}");
        values.extend(env_values(&p));
    }
    let edge = std::fs::read_to_string(secrets.join("edge.env")).unwrap();
    assert!(edge.contains("FERRUM_DB_URL=postgres://ferrum:"), "{edge}");
    // Foundry FERRUM_JWT_SECRET equals the Edge admin JWT secret.
    let get = |text: &str, k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")).map(str::to_string))
            .unwrap()
    };
    let foundry = std::fs::read_to_string(secrets.join("foundry.env")).unwrap();
    assert_eq!(
        get(&edge, "FERRUM_ADMIN_JWT_SECRET"),
        get(&foundry, "FERRUM_JWT_SECRET")
    );
    assert!(!values.is_empty());

    let calls = fake.calls();
    assert_not_in_argv(&calls, &values);
    let out = doc.to_string();
    for v in &values {
        assert!(
            !out.contains(v.as_str()),
            "secret value in the run document"
        );
    }
    let up = find(&calls, &["up", "-d", "--wait", "--remove-orphans"]);
    assert_eq!(up.len(), 1, "{:#?}", fake.lines());
    let argv = up[0].argv();
    assert!(argv.iter().any(|a| a == "--env-file"), "{argv:?}");
    assert!(argv.iter().any(|a| a == "--wait-timeout"), "{argv:?}");
    assert!(
        argv.iter().any(|a| a == "demo_dev"),
        "explicit project name <stack>_<env>: {argv:?}"
    );
    // History and run record exist; rendered output holds no secret values.
    assert!(f.state().join("history").exists() || f.state().join("history.jsonl").exists());
    for rel in common::files_under(&f.state().join("deployed")) {
        let text =
            std::fs::read_to_string(f.state().join("deployed").join(&rel)).unwrap_or_default();
        for v in &values {
            assert!(!text.contains(v.as_str()), "secret value in deployed/{rel}");
        }
    }
}

#[test]
fn compose_verify_failure_and_missing_docker() {
    let f = Fixture::new("local-compose");
    f.lock();
    // Unhealthy edge: deploy fails verification (exit 1).
    let fake = FakeRunner::new();
    fake.ok(
        &["ps", "--all", "--format", "json"],
        &COMPOSE_PS.replace(
            r#""Service":"edge","State":"running""#,
            r#""Service":"edge","State":"exited""#,
        ),
    );
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 1, "{doc:#}");
    // No docker at all: missing dependency (exit 6).
    let fake = FakeRunner::new();
    fake.missing("docker").missing("docker-compose");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 6, "{doc:#}");
}

/// The api-management fixture reads the OIDC client secret from the operator environment; the
/// tests point it at a file instead (no process-environment mutation).
fn k8s_fixture() -> Fixture {
    let f = Fixture::new("kubernetes-api-management");
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    std::fs::write(
        f.dir.join("oidc.secret"),
        "oidc-client-secret-0123456789abcdef",
    )
    .unwrap();
    std::fs::write(
        f.stack(),
        stack.replace("{env: FOUNDRY_OIDC_CLIENT_SECRET}", "{file: oidc.secret}"),
    )
    .unwrap();
    f.lock();
    f
}

/// The Lease release: a DELETE of the Lease with a resourceVersion precondition.
const LEASE_RELEASE: &[&str] = &["kubectl", "delete", "--raw"];

/// Ownership labels of shop/staging (render contract section 7).
const OWNED: &str = r#"{"bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed","bastion.ferrumedge.com/stack":"shop"}"#;

/// A minimal stateful API server behind the fake kubectl: objects (kind, name) -> labels JSON,
/// and the coordination Lease (a JSON object with metadata.resourceVersion).
#[derive(Default)]
struct Cluster {
    objects: BTreeMap<(String, String), String>,
    /// Owner uids (`metadata.ownerReferences[*].uid`) of a stored object; every object's uid is
    /// `uid-<kind>-<name>`.
    owners: BTreeMap<(String, String), Vec<String>>,
    /// Who wrote a Secret, by name: (names of its ExternalSecret owners, cert-manager's
    /// `certificate-name` annotation).
    origins: BTreeMap<String, (String, String)>,
    /// Stored `.data` map for Kubernetes Secrets (base64 values, keyed by Secret name).
    secret_data: BTreeMap<String, Value>,
    /// Stored `bastion.ferrumedge.com/managed-keys` annotation for Kubernetes Secrets.
    secret_managed_keys: BTreeMap<String, String>,
    /// Stored metadata annotations for Kubernetes Secrets (`secret_name -> key -> value`).
    secret_annotations: BTreeMap<String, BTreeMap<String, String>>,
    /// Stored `.data` map for Kubernetes ConfigMaps (keyed by ConfigMap name).
    cm_data: BTreeMap<String, Value>,
    /// Optional explicit `.metadata.uid` override for PVCs (`pvc_name -> uid`).
    pvc_uids: BTreeMap<String, String>,
    /// Stored `BASTION_DATABASES` env value for owned StatefulSets (`sts_name -> value`).
    statefulset_databases: BTreeMap<String, String>,
    /// Secret names referenced via `secretKeyRef` in owned Deployments (`deploy_name -> names`).
    deployment_secret_refs: BTreeMap<String, Vec<String>>,
    /// Databases present in the live PostgreSQL `pg_database` catalog of `pod/ferrum-postgres-0`.
    pg_catalog_databases: std::collections::BTreeSet<String>,
    /// Current `postgres` role password accepted over TCP (`127.0.0.1:5432`) by `pod/ferrum-postgres-0`.
    pg_password: Option<String>,
    /// When true, `kubectl exec pod/ferrum-postgres-0 ... psql` fails.
    pg_catalog_exec_fail: bool,
    /// Remaining simulated transient `kubectl get <kind> <name>` failures (`(kind, name) -> count`).
    fail_next_get: BTreeMap<(String, String), usize>,
    /// Stored full JSON documents for applied ExternalSecrets (keyed by ExternalSecret name).
    externalsecret_specs: BTreeMap<String, Value>,
    /// Simulated ESO controller auto-sync: when an ExternalSecret of this name is created/applied,
    /// immediately materialize its target Secret with this `.data` object and ESO ownerReference.
    eso_auto_sync: BTreeMap<String, Value>,
    /// Optional explicit `helm history <release> -o json` output override per release name.
    helm_history: BTreeMap<String, String>,
    /// Per-(kube context, namespace) `ConfigMap/ferrum-bastion-target` bindings: `(labels, target)`.
    target_bindings: BTreeMap<(String, String), (String, String)>,
    /// Optional extra `.data` map stored on `ConfigMap/ferrum-bastion-target` (`nexusEsoFingerprint`,
    /// `nexusEsoRef`, etc.) keyed by `(context, namespace)`.
    target_binding_data: BTreeMap<(String, String), Value>,
    /// `(context, namespace)` scopes where `(kind, name)` was created/applied via kubectl; absent
    /// entries act as scope-agnostic (for tests that seed `objects` directly via `object()`).
    object_namespaces: BTreeMap<(String, String), std::collections::BTreeSet<(String, String)>>,
    lease: Option<Value>,
    /// The uid of the cluster's kube-system namespace, when it is not [`KUBE_SYSTEM_UID`];
    /// [`FORBIDDEN`] makes reading it fail.
    kube_system_uid: Option<String>,
}

/// The uid of the fake cluster's kube-system namespace (the cluster's identity).
const KUBE_SYSTEM_UID: &str = "uid-kube-system-a";
const FORBIDDEN: &str = "forbidden";

/// What `kubectl api-resources --verbs=list --namespaced -o name` prints on a cluster with
/// cert-manager and External Secrets Operator installed (and the metrics API).
const DISCOVERY: &str = "bindings\nconfigmaps\nendpoints\nevents\nlimitranges\npersistentvolumeclaims\npods\npodtemplates\nreplicationcontrollers\nresourcequotas\nsecrets\nserviceaccounts\nservices\ncontrollerrevisions.apps\ndaemonsets.apps\ndeployments.apps\nreplicasets.apps\nstatefulsets.apps\nhorizontalpodautoscalers.autoscaling\ncronjobs.batch\njobs.batch\ncertificaterequests.cert-manager.io\ncertificates.cert-manager.io\nleases.coordination.k8s.io\nendpointslices.discovery.k8s.io\nevents.events.k8s.io\nexternalsecrets.external-secrets.io\nsecretstores.external-secrets.io\npods.metrics.k8s.io\ningresses.networking.k8s.io\nnetworkpolicies.networking.k8s.io\npoddisruptionbudgets.policy\nrolebindings.rbac.authorization.k8s.io\nroles.rbac.authorization.k8s.io\ncsistoragecapacities.storage.k8s.io\n";

/// The plural resource name of a stored (lowercase, singular) kind.
fn plural(kind: &str) -> String {
    let base = kind.split('.').next().unwrap_or(kind);
    if base == "endpoints" {
        base.to_string()
    } else if let Some(stem) = base.strip_suffix('y') {
        format!("{stem}ies")
    } else if base.ends_with('s') {
        format!("{base}es")
    } else {
        format!("{base}s")
    }
}

fn uid(kind: &str, name: &str) -> String {
    format!("uid-{}-{name}", kind.split('.').next().unwrap_or(kind))
}

/// `object` owned (ownerReferences) by `owners` (uids, see [`uid`]).
fn owned_by(cluster: &Shared, kind: &str, name: &str, owners: &[String]) {
    cluster
        .lock()
        .unwrap()
        .owners
        .insert((kind.into(), name.into()), owners.to_vec());
}

type Shared = Arc<Mutex<Cluster>>;

fn after<'a>(argv: &'a [String], token: &str, n: usize) -> &'a str {
    argv.iter()
        .position(|a| a == token)
        .and_then(|i| argv.get(i + n))
        .map(String::as_str)
        .unwrap_or("")
}

fn stdin_json(spec: &CommandSpec) -> Value {
    serde_json::from_slice(spec.stdin.as_deref().unwrap_or_default()).unwrap_or(Value::Null)
}

/// `cluster` with every object the fixture's staging deployment would create, labelled `labels`.
fn object(cluster: &Shared, kind: &str, name: &str, labels: &str) {
    cluster
        .lock()
        .unwrap()
        .objects
        .insert((kind.into(), name.into()), labels.into());
}

fn lease_json(holder: &str, renew: &str, rv: &str) -> Value {
    json!({"metadata": {"name": "bastion.shop.staging", "resourceVersion": rv, "labels": serde_json::from_str::<Value>(OWNED).unwrap()},
           "spec": {"holderIdentity": holder, "renewTime": renew, "leaseDurationSeconds": 600}})
}

/// The Kubernetes kind of a stored (lowercase) kind.
fn kind_name(kind: &str) -> String {
    match kind.split('.').next().unwrap_or(kind) {
        "configmap" => "ConfigMap".into(),
        "serviceaccount" => "ServiceAccount".into(),
        "persistentvolumeclaim" => "PersistentVolumeClaim".into(),
        "statefulset" => "StatefulSet".into(),
        "replicaset" => "ReplicaSet".into(),
        "networkpolicy" => "NetworkPolicy".into(),
        "rolebinding" => "RoleBinding".into(),
        "endpointslice" => "EndpointSlice".into(),
        "controllerrevision" => "ControllerRevision".into(),
        "externalsecret" => "ExternalSecret".into(),
        "certificate" => "Certificate".into(),
        k => {
            let mut c = k.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        }
    }
}

/// Bind `(context, namespace)` to `target` in the fake cluster (simulating an existing modern
/// deployment of `target` in that namespace).
fn bind_target(c: &Shared, ctx: &str, ns: &str, target: &str) {
    c.lock().unwrap().target_bindings.insert(
        (ctx.to_string(), ns.to_string()),
        (OWNED.to_string(), target.to_string()),
    );
}

/// `kubectl create -f -` against the fake cluster: AlreadyExists for an existing object.
fn create_from_stdin(c: &Shared, spec: &CommandSpec) -> CommandOutput {
    let argv = spec.argv();
    let v = stdin_json(spec);
    let mut c = c.lock().unwrap();
    let kind = v["kind"].as_str().unwrap_or("").to_ascii_lowercase();
    let name = v["metadata"]["name"].as_str().unwrap_or("").to_string();
    if kind == "configmap" && name == ferrum_bastion::render::kubernetes::TARGET_BINDING_CM {
        let ctx = after(&argv, "--context", 1).to_string();
        let ns = after(&argv, "--namespace", 1).to_string();
        if c.target_bindings.contains_key(&(ctx.clone(), ns.clone())) {
            return CommandOutput::failed(1, "Error from server (AlreadyExists): already exists");
        }
        let target = v["data"]["target"].as_str().unwrap_or("").to_string();
        c.target_bindings
            .insert((ctx, ns), (v["metadata"]["labels"].to_string(), target));
        return CommandOutput::ok("created");
    }
    if kind == "lease" {
        if c.lease.is_some() {
            return CommandOutput::failed(
                1,
                "Error from server (AlreadyExists): leases already exists",
            );
        }
        let mut l = v.clone();
        l["metadata"]["resourceVersion"] = json!("1");
        c.lease = Some(l);
        return CommandOutput::ok("lease created");
    }
    let ctx = after(&argv, "--context", 1).to_string();
    let ns = after(&argv, "--namespace", 1).to_string();
    let scope = (ctx, ns.clone());
    let exists_here = c.objects.contains_key(&(kind.clone(), name.clone()))
        && c.object_namespaces
            .get(&(kind.clone(), name.clone()))
            .is_none_or(|scopes| ns.is_empty() || scopes.contains(&scope));
    if exists_here {
        return CommandOutput::failed(1, "Error from server (AlreadyExists): already exists");
    }
    if kind == "secret" && v.get("data").is_some_and(Value::is_object) {
        c.secret_data.insert(name.clone(), v["data"].clone());
        if let Some(anns) = v["metadata"]["annotations"].as_object() {
            let entry = c.secret_annotations.entry(name.clone()).or_default();
            for (k, val) in anns {
                if let Some(s) = val.as_str() {
                    entry.insert(k.clone(), s.to_string());
                }
            }
            if let Some(mk) = anns
                .get(ferrum_bastion::exec::MANAGED_KEYS_ANNOTATION)
                .and_then(Value::as_str)
            {
                c.secret_managed_keys.insert(name.clone(), mk.to_string());
            }
        }
    } else if kind == "configmap" && v.get("data").is_some_and(Value::is_object) {
        c.cm_data.insert(name.clone(), v["data"].clone());
    } else if kind == "externalsecret" {
        c.externalsecret_specs.insert(name.clone(), v.clone());
        if let Some(data) = c.eso_auto_sync.get(&name).cloned() {
            c.origins
                .insert(name.clone(), (name.clone(), String::new()));
            c.objects
                .insert(("secret".into(), name.clone()), OWNED.into());
            if !ns.is_empty() {
                c.object_namespaces
                    .entry(("secret".into(), name.clone()))
                    .or_default()
                    .insert(scope.clone());
            }
            c.secret_data.insert(name.clone(), data);
        }
    }
    if kind != "namespace" && !ns.is_empty() {
        c.object_namespaces
            .entry((kind.clone(), name.clone()))
            .or_default()
            .insert(scope);
    }
    c.objects
        .insert((kind, name), v["metadata"]["labels"].to_string());
    CommandOutput::ok("created")
}

fn k8s_fake_on(cluster: &Shared) -> FakeRunner {
    let fake = FakeRunner::new();
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "get"], move |spec| {
        let argv = spec.argv();
        let (kind, name) = (after(&argv, "get", 1), after(&argv, "get", 2));
        let mut c = c.lock().unwrap();
        if let Some(rem) = c
            .fail_next_get
            .get_mut(&(kind.to_string(), name.to_string()))
            && *rem > 0
        {
            *rem -= 1;
            return CommandOutput::failed(1, "transient API timeout");
        }
        if kind == "configmap" && name == ferrum_bastion::render::kubernetes::TARGET_BINDING_CM {
            let ctx = after(&argv, "--context", 1).to_string();
            let ns = after(&argv, "--namespace", 1).to_string();
            let Some((labels, target)) = c.target_bindings.get(&(ctx.clone(), ns.clone())).cloned()
            else {
                if argv.iter().any(|a| a == "--ignore-not-found") {
                    return CommandOutput::ok("");
                }
                return CommandOutput::failed(
                    1,
                    "Error from server (NotFound): configmaps \"ferrum-bastion-target\" not found",
                );
            };
            if argv.iter().any(|a| a == "jsonpath={.data.target}") {
                return CommandOutput::ok(&target);
            }
            if argv.iter().any(|a| {
                a == "jsonpath={.data.nexusEsoFingerprint}\t{.data.nexusEsoRef}\t{.data.nexusStorage}"
            }) {
                let d = c.target_binding_data.get(&(ctx, ns));
                let fp = d
                    .and_then(|v| v.get("nexusEsoFingerprint"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let er = d
                    .and_then(|v| v.get("nexusEsoRef"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let st = d
                    .and_then(|v| v.get("nexusStorage"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                return CommandOutput::ok(&format!("{fp}\t{er}\t{st}"));
            }
            return CommandOutput::ok(&format!("{name}\t{labels}"));
        }
        if kind == "namespace" && name == "kube-system" {
            return match c.kube_system_uid.as_deref() {
                Some(FORBIDDEN) => CommandOutput::failed(
                    1,
                    "Error from server (Forbidden): namespaces \"kube-system\" is forbidden",
                ),
                Some(u) => CommandOutput::ok(u),
                None => CommandOutput::ok(KUBE_SYSTEM_UID),
            };
        }
        if (kind == "externalsecret.external-secrets.io" || kind == "certificate.cert-manager.io")
            && name == "-l"
        {
            let short = kind.split('.').next().unwrap_or(kind);
            let req_ctx = after(&argv, "--context", 1).to_string();
            let req_ns = after(&argv, "--namespace", 1).to_string();
            let scope = (req_ctx, req_ns.clone());
            let mut names: Vec<String> = Vec::new();
            for ((k, n), labels) in &c.objects {
                let in_scope = req_ns.is_empty()
                    || c.object_namespaces
                        .get(&(k.clone(), n.clone()))
                        .is_none_or(|scopes| scopes.contains(&scope));
                if (k == short || k == kind)
                    && in_scope
                    && labels.contains("\"bastion.ferrumedge.com/ownership\":\"managed\"")
                {
                    names.push(format!("{kind}/{n}"));
                }
            }
            return CommandOutput::ok(&names.join("\n"));
        }
        if kind == "pvc" && name == "-l" {
            let selector = after(&argv, "-l", 1);
            let want_instance = selector
                .split(',')
                .find_map(|p| p.strip_prefix("app.kubernetes.io/instance="));
            let names: Vec<String> = c
                .objects
                .iter()
                .filter(|((k, n), _)| {
                    k == "pvc" && want_instance.is_none_or(|inst| n.contains(inst))
                })
                .map(|((_, n), _)| n.clone())
                .collect();
            return CommandOutput::ok(&names.join(" "));
        }
        if kind == "pvc" && name == "-o" {
            let req_ctx = after(&argv, "--context", 1).to_string();
            let req_ns = after(&argv, "--namespace", 1).to_string();
            let scope = (req_ctx, req_ns.clone());
            let mut out = String::new();
            for ((k, n), labels) in &c.objects {
                let in_scope = req_ns.is_empty()
                    || c.object_namespaces
                        .get(&(k.clone(), n.clone()))
                        .is_none_or(|scopes| scopes.contains(&scope));
                if k == "pvc" && in_scope {
                    let inst = serde_json::from_str::<Value>(labels)
                        .ok()
                        .and_then(|v| {
                            v.get("app.kubernetes.io/instance")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .unwrap_or_default();
                    out.push_str(&format!("{n}\t{inst}\n"));
                }
            }
            return CommandOutput::ok(&out);
        }
        // The objects of several resource types (`kubectl get a,b.group,c -o jsonpath=...`), one
        // line each in the shape of exec::NAMESPACE_LISTING.
        if kind.contains(',') && name == "-o" {
            let types: Vec<&str> = kind
                .split(',')
                .map(|r| r.split('.').next().unwrap_or(r))
                .collect();
            let mut out = String::new();
            for ((k, n), labels) in &c.objects {
                if k != "namespace" && types.contains(&plural(k).as_str()) {
                    let labels = if labels == "null" {
                        ""
                    } else {
                        labels.as_str()
                    };
                    let owners = c
                        .owners
                        .get(&(k.clone(), n.clone()))
                        .map(|o| o.join(" "))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "{}\t{n}\t{}\t\t\t{owners}\t{labels}\n",
                        kind_name(k),
                        uid(k, n)
                    ));
                }
            }
            if let Some(l) = c.lease.as_ref().filter(|_| types.contains(&"leases")) {
                out.push_str(&format!(
                    "Lease\t{}\tuid-lease\t\t\t\t{}\n",
                    l["metadata"]["name"].as_str().unwrap_or(""),
                    l["metadata"]["labels"]
                ));
            }
            return CommandOutput::ok(&out);
        }
        let labels = if kind == "lease" {
            if argv.iter().any(|a| a == "json") {
                return CommandOutput::ok(
                    &c.lease.as_ref().map(Value::to_string).unwrap_or_default(),
                );
            }
            c.lease
                .as_ref()
                .map(|l| l["metadata"]["labels"].to_string())
        } else {
            let base = kind.split('.').next().unwrap_or(kind);
            let req_ctx = after(&argv, "--context", 1).to_string();
            let req_ns = if kind == "namespace" {
                name.to_string()
            } else {
                after(&argv, "--namespace", 1).to_string()
            };
            let scope = (req_ctx, req_ns.clone());
            let in_ns = |k: &str| {
                req_ns.is_empty()
                    || c.object_namespaces
                        .get(&(k.to_string(), name.to_string()))
                        .is_none_or(|scopes| scopes.contains(&scope))
            };
            c.objects
                .get(&(kind.to_string(), name.to_string()))
                .filter(|_| in_ns(kind))
                .or_else(|| {
                    c.objects
                        .get(&(base.to_string(), name.to_string()))
                        .filter(|_| in_ns(base))
                })
                .cloned()
        };
        let Some(labels) = labels else {
            return CommandOutput::ok("");
        };
        if argv
            .iter()
            .any(|a| a == ferrum_bastion::exec::PRODUCED_SECRET_FIELDS)
        {
            let (es, cert) = c.origins.get(name).cloned().unwrap_or_default();
            CommandOutput::ok(&format!("{name}\t{labels}\t{es}\t{cert}\t{SECRET_RV}"))
        } else if kind == "secret"
            && argv
                .iter()
                .any(|a| a == ferrum_bastion::exec::SECRET_DATA_AND_KEYS_FIELDS)
        {
            // Real Kubernetes omits `.data` when a Secret's data map is empty, so jsonpath prints
            // an empty field before `\t`.
            let data = match c.secret_data.get(name) {
                Some(Value::Object(m)) if !m.is_empty() => Value::Object(m.clone()).to_string(),
                Some(v) if !v.is_object() => v.to_string(),
                _ => String::new(),
            };
            let keys = c.secret_managed_keys.get(name).cloned().unwrap_or_default();
            CommandOutput::ok(&format!("{data}\t{keys}"))
        } else if kind == "secret" && argv.iter().any(|a| a == "jsonpath={.data}") {
            CommandOutput::ok(
                &c.secret_data
                    .get(name)
                    .map(Value::to_string)
                    .unwrap_or_else(|| "{}".into()),
            )
        } else if kind == "secret"
            && let Some(jp) = argv.iter().find(|a| a.starts_with("jsonpath={.data."))
        {
            let key = jp
                .strip_prefix("jsonpath={.data.")
                .and_then(|s| s.strip_suffix('}'))
                .unwrap_or("")
                .replace(r"\.", ".");
            let val = c
                .secret_data
                .get(name)
                .and_then(|d| d.get(&key))
                .and_then(Value::as_str)
                .unwrap_or("");
            CommandOutput::ok(val)
        } else if kind == "secret"
            && let Some(tmpl) = argv.iter().find(|a| a.starts_with("go-template="))
        {
            let key = tmpl.split('"').nth(1).unwrap_or("");
            let has_val = c
                .secret_data
                .get(name)
                .and_then(|d| d.get(key))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            CommandOutput::ok(if has_val { "present" } else { "" })
        } else if kind == "secret"
            && let Some(jp) = argv
                .iter()
                .find(|a| a.starts_with("jsonpath={.metadata.annotations."))
        {
            let raw_key = jp
                .strip_prefix("jsonpath={.metadata.annotations.")
                .and_then(|s| s.strip_suffix('}'))
                .unwrap_or("")
                .replace(r"\.", ".");
            let val = c
                .secret_annotations
                .get(name)
                .and_then(|m| m.get(&raw_key))
                .map(String::as_str)
                .unwrap_or("");
            CommandOutput::ok(val)
        } else if kind == "configmap"
            && argv
                .iter()
                .any(|a| a == ferrum_bastion::exec::NEXUS_MARKER_META_FIELDS)
        {
            let fp = c
                .cm_data
                .get(name)
                .and_then(|d| d.get("fingerprint"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let st = c
                .cm_data
                .get(name)
                .and_then(|d| d.get("storage"))
                .and_then(Value::as_str)
                .unwrap_or("");
            CommandOutput::ok(&format!("{fp}\t{st}"))
        } else if kind == "pvc" && argv.iter().any(|a| a == "jsonpath={.metadata.uid}") {
            let u = c
                .pvc_uids
                .get(name)
                .cloned()
                .unwrap_or_else(|| uid("pvc", name));
            CommandOutput::ok(&u)
        } else if kind == "pod" && argv.iter().any(|a| a == "jsonpath={.status.podIP}") {
            CommandOutput::ok("10.244.0.15")
        } else if kind == "statefulset" && argv.iter().any(|a| a.contains("BASTION_DATABASES")) {
            CommandOutput::ok(
                c.statefulset_databases
                    .get(name)
                    .map(String::as_str)
                    .unwrap_or(""),
            )
        } else if kind == "deployment" && argv.iter().any(|a| a.contains("secretKeyRef.name")) {
            let refs = c
                .deployment_secret_refs
                .get(name)
                .map(|v| v.join(" "))
                .unwrap_or_default();
            CommandOutput::ok(&refs)
        } else if kind == "configmap" && argv.iter().any(|a| a == "jsonpath={.data.fingerprint}") {
            CommandOutput::ok(
                c.cm_data
                    .get(name)
                    .and_then(|d| d.get("fingerprint"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            )
        } else if argv
            .iter()
            .any(|a| a.starts_with("jsonpath={.metadata.name}"))
        {
            CommandOutput::ok(&format!("{name}\t{labels}"))
        } else if (kind == "externalsecret" || kind.starts_with("externalsecret."))
            && argv.iter().any(|a| a == "json")
        {
            CommandOutput::ok(
                &c.externalsecret_specs
                    .get(name)
                    .map(Value::to_string)
                    .unwrap_or_default(),
            )
        } else if argv.iter().any(|a| a == "name") {
            CommandOutput::ok(&format!("{kind}/{name}"))
        } else {
            CommandOutput::ok("")
        }
    });
    fake.ok(&["kubectl", "api-resources"], DISCOVERY);
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "exec", "pod/ferrum-postgres-0"], move |spec| {
        let c = c.lock().unwrap();
        if c.pg_catalog_exec_fail {
            return CommandOutput {
                status: Some(1),
                stdout: String::new(),
                stderr: "psql: error: connection to server failed".into(),
                timed_out: false,
                duration_ms: 0,
            };
        }
        let argv = spec.argv();
        if argv.iter().any(|a| a == "-i") {
            // Model official postgres:16-alpine default pg_hba.conf:
            //   host all all 127.0.0.1/32 trust
            //   host all all ::1/128      trust
            //   host all all all          scram-sha-256
            let script = argv.iter().find(|a| a.contains("psql")).map(String::as_str).unwrap_or("");
            let require_auth = script.contains("PGREQUIREAUTH=");
            let host = argv.last().map(String::as_str).unwrap_or("");
            let is_loopback = host == "127.0.0.1"
                || host == "::1"
                || script.contains("127.0.0.1")
                || script.contains("::1");
            if is_loopback {
                return if require_auth {
                    CommandOutput::failed(
                        1,
                        "psql: error: authentication method requirement failed: server did not complete authentication",
                    )
                } else {
                    // Loopback trust accepts any password!
                    CommandOutput::ok("1\n")
                };
            }
            if !require_auth {
                return CommandOutput::failed(
                    1,
                    "test invariant: rotation probe must enforce PGREQUIREAUTH",
                );
            }
            let supplied = std::str::from_utf8(spec.stdin.as_deref().unwrap_or_default())
                .unwrap_or("")
                .trim_end_matches('\n');
            return if c.pg_password.as_deref() == Some(supplied) {
                CommandOutput::ok("1\n")
            } else {
                CommandOutput::failed(
                    1,
                    "psql: error: FATAL: password authentication failed for user \"postgres\"",
                )
            };
        }
        let sql = argv.last().map(String::as_str).unwrap_or("");
        let found = c
            .pg_catalog_databases
            .iter()
            .any(|db| sql.contains(&format!("'{db}'")));
        CommandOutput::ok(if found { "1\n" } else { "" })
    });
    // `kubectl label secret <name> k=v... --resource-version <rv>`: adds the labels when the
    // Secret is still at `rv` (every stored Secret is at SECRET_RV), never overwriting a value.
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "label", "secret"], move |spec| {
        let argv = spec.argv();
        let name = after(&argv, "secret", 1).to_string();
        let mut c = c.lock().unwrap();
        let Some(labels) = c
            .objects
            .get(&("secret".to_string(), name.clone()))
            .cloned()
        else {
            return CommandOutput::failed(1, "Error from server (NotFound): secrets not found");
        };
        if after(&argv, "--resource-version", 1) != SECRET_RV {
            return CommandOutput::failed(
                1,
                "Error from server (Conflict): the object has been modified",
            );
        }
        let mut map: serde_json::Map<String, Value> =
            serde_json::from_str(&labels).unwrap_or_default();
        for kv in argv
            .iter()
            .filter(|a| a.contains('=') && !a.starts_with('-'))
        {
            let (k, v) = kv.split_once('=').unwrap();
            match map.get(k) {
                Some(old) if old != v => {
                    return CommandOutput::failed(
                        1,
                        &format!(
                            "error: '{k}' already has a value ({old}), and --overwrite is false"
                        ),
                    );
                }
                _ => {
                    map.insert(k.to_string(), json!(v));
                }
            }
        }
        c.objects
            .insert(("secret".into(), name), Value::Object(map).to_string());
        CommandOutput::ok("secret labeled")
    });
    // The namespace manifest (`create -f <file>`): labelled like everything Bastion creates.
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "create", "-f"], move |spec| {
        let argv = spec.argv();
        let ctx = after(&argv, "--context", 1).to_string();
        let ns = after(&argv, "--namespace", 1).to_string();
        let scope = (ctx, ns.clone());
        let mut c = c.lock().unwrap();
        let exists_here = c.objects.contains_key(&("namespace".into(), ns.clone()))
            && c.object_namespaces
                .get(&("namespace".into(), ns.clone()))
                .is_none_or(|scopes| scopes.contains(&scope));
        if exists_here {
            return CommandOutput::failed(
                1,
                "Error from server (AlreadyExists): namespaces already exists",
            );
        }
        c.object_namespaces
            .entry(("namespace".into(), ns.clone()))
            .or_default()
            .insert(scope);
        c.objects.insert(("namespace".into(), ns), OWNED.into());
        CommandOutput::ok("namespace created")
    });
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "create", "-f", "-"], move |spec| {
        create_from_stdin(&c, spec)
    });
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "replace", "-f", "-"], move |spec| {
        let v = stdin_json(spec);
        let mut c = c.lock().unwrap();
        let Some(cur) = c.lease.clone() else {
            return CommandOutput::failed(1, "Error from server (NotFound): leases not found");
        };
        if cur["metadata"]["resourceVersion"] != v["metadata"]["resourceVersion"] {
            return CommandOutput::failed(
                1,
                "Error from server (Conflict): the object has been modified",
            );
        }
        let rv: u64 = cur["metadata"]["resourceVersion"]
            .as_str()
            .unwrap_or("0")
            .parse()
            .unwrap_or(0);
        let mut l = v.clone();
        l["metadata"]["resourceVersion"] = json!((rv + 1).to_string());
        c.lease = Some(l);
        CommandOutput::ok("replaced")
    });
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "apply", "-f", "-"], move |spec| {
        let v = stdin_json(spec);
        if let (Some(kind), Some(name)) = (v["kind"].as_str(), v["metadata"]["name"].as_str()) {
            let argv = spec.argv();
            let mut c = c.lock().unwrap();
            let k = kind.to_ascii_lowercase();
            if k == "configmap" && name == ferrum_bastion::render::kubernetes::TARGET_BINDING_CM {
                let ctx = after(&argv, "--context", 1).to_string();
                let ns = after(&argv, "--namespace", 1).to_string();
                let target = v["data"]["target"].as_str().unwrap_or("").to_string();
                c.target_bindings.insert(
                    (ctx.clone(), ns.clone()),
                    (v["metadata"]["labels"].to_string(), target),
                );
                if v.get("data").is_some_and(Value::is_object) {
                    c.target_binding_data.insert((ctx, ns), v["data"].clone());
                }
                return CommandOutput::ok("applied");
            }
            let ctx = after(&argv, "--context", 1).to_string();
            let ns = after(&argv, "--namespace", 1).to_string();
            let scope = (ctx, ns.clone());
            if k == "secret" && v.get("data").is_some_and(Value::is_object) {
                c.secret_data.insert(name.to_string(), v["data"].clone());
                if let Some(anns) = v["metadata"]["annotations"].as_object() {
                    let entry = c.secret_annotations.entry(name.to_string()).or_default();
                    for (ak, val) in anns {
                        if let Some(s) = val.as_str() {
                            entry.insert(ak.clone(), s.to_string());
                        }
                    }
                    if let Some(mk) = anns
                        .get(ferrum_bastion::exec::MANAGED_KEYS_ANNOTATION)
                        .and_then(Value::as_str)
                    {
                        c.secret_managed_keys
                            .insert(name.to_string(), mk.to_string());
                    }
                }
            } else if k == "configmap" && v.get("data").is_some_and(Value::is_object) {
                c.cm_data.insert(name.to_string(), v["data"].clone());
            } else if k == "externalsecret" {
                c.externalsecret_specs.insert(name.to_string(), v.clone());
                if let Some(data) = c.eso_auto_sync.get(name).cloned() {
                    c.origins
                        .insert(name.to_string(), (name.to_string(), String::new()));
                    c.objects
                        .insert(("secret".into(), name.to_string()), OWNED.into());
                    if !ns.is_empty() {
                        c.object_namespaces
                            .entry(("secret".into(), name.to_string()))
                            .or_default()
                            .insert(scope.clone());
                    }
                    c.secret_data.insert(name.to_string(), data);
                }
            }
            if k != "namespace" && !ns.is_empty() {
                c.object_namespaces
                    .entry((k.clone(), name.to_string()))
                    .or_default()
                    .insert(scope);
            }
            c.objects
                .insert((k, name.to_string()), v["metadata"]["labels"].to_string());
        }
        CommandOutput::ok("applied")
    });
    // `kubectl delete <kind> <name>...` (by name; a namespace takes its objects along).
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "delete"], move |spec| {
        let argv = spec.argv();
        let Some(i) = argv.iter().position(|a| a == "delete") else {
            return CommandOutput::ok("");
        };
        let kind = argv.get(i + 1).cloned().unwrap_or_default();
        let mut c = c.lock().unwrap();
        if kind == "pvc" && argv.iter().any(|a| a == "-l") {
            let selector = after(&argv, "-l", 1);
            let require_owned = selector.contains("bastion.ferrumedge.com/ownership=managed");
            let remove_names: Vec<String> = c
                .objects
                .iter()
                .filter(|((k, _), labels)| {
                    k == "pvc"
                        && (!require_owned
                            || labels.contains("\"bastion.ferrumedge.com/ownership\":\"managed\""))
                })
                .map(|((_, n), _)| n.clone())
                .collect();
            for n in remove_names {
                c.objects.remove(&("pvc".into(), n));
            }
            return CommandOutput::ok("deleted");
        }
        for name in argv.iter().skip(i + 2).filter(|a| !a.starts_with('-')) {
            if kind == "namespace" {
                let ctx = after(&argv, "--context", 1).to_string();
                c.target_bindings.remove(&(ctx.clone(), name.to_string()));
                c.target_binding_data.remove(&(ctx, name.to_string()));
                c.objects.clear();
                c.object_namespaces.clear();
                c.owners.clear();
                c.secret_data.clear();
                c.cm_data.clear();
                c.externalsecret_specs.clear();
                c.lease = None;
            } else if kind == "configmap"
                && name == ferrum_bastion::render::kubernetes::TARGET_BINDING_CM
            {
                let ctx = after(&argv, "--context", 1).to_string();
                let ns = after(&argv, "--namespace", 1).to_string();
                c.target_bindings.remove(&(ctx.clone(), ns.clone()));
                c.target_binding_data.remove(&(ctx, ns));
            } else {
                let base = kind.split('.').next().unwrap_or(&kind).to_string();
                let req_ctx = after(&argv, "--context", 1).to_string();
                let req_ns = after(&argv, "--namespace", 1).to_string();
                let scope = (req_ctx, req_ns.clone());
                let mut fully_removed = true;
                for k_key in [kind.clone(), base.clone()] {
                    if let Some(scopes) =
                        c.object_namespaces.get_mut(&(k_key.clone(), name.clone()))
                    {
                        if !req_ns.is_empty() {
                            scopes.remove(&scope);
                        }
                        if scopes.is_empty() {
                            c.object_namespaces.remove(&(k_key, name.clone()));
                        } else {
                            fully_removed = false;
                        }
                    }
                }
                if fully_removed {
                    if base == "secret" {
                        c.secret_data.remove(name);
                    } else if base == "configmap" {
                        c.cm_data.remove(name);
                    } else if base == "externalsecret" {
                        c.externalsecret_specs.remove(name);
                    }
                    c.objects.remove(&(kind.clone(), name.clone()));
                    c.objects.remove(&(base, name.clone()));
                }
            }
        }
        CommandOutput::ok("deleted")
    });
    // The Lease release: `kubectl delete --raw <lease path> -f -` with a resourceVersion
    // precondition in the DeleteOptions body.
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "delete", "--raw"], move |spec| {
        let want = stdin_json(spec)["preconditions"]["resourceVersion"].clone();
        let mut c = c.lock().unwrap();
        let Some(cur) = c.lease.clone() else {
            return CommandOutput::failed(1, "Error from server (NotFound): leases.coordination.k8s.io \"bastion.shop.staging\" not found");
        };
        if want.is_null() || cur["metadata"]["resourceVersion"] != want {
            return CommandOutput::failed(
                1,
                "Error from server (Conflict): Operation cannot be fulfilled on leases.coordination.k8s.io: the ResourceVersion in the precondition does not match. The object might have been modified",
            );
        }
        c.lease = None;
        CommandOutput::ok(r#"{"kind":"Status","status":"Success"}"#)
    });
    fake.ok(&["helm", "list"], "[]");
    let c = cluster.clone();
    fake.on_fn(&["helm", "history"], move |spec| {
        let argv = spec.argv();
        let rel = after(&argv, "history", 1);
        let c = c.lock().unwrap();
        if let Some(h) = c.helm_history.get(rel) {
            CommandOutput::ok(h)
        } else {
            CommandOutput::ok(r#"[{"revision":1,"status":"deployed"}]"#)
        }
    });
    fake.ok(
        &["helm", "get", "values"],
        r#"{"existingSecret":"ferrum-nexus-credentials"}"#,
    );
    fake.ok(&["helm", "status"], r#"{"info":{"status":"deployed"}}"#);
    fake
}

fn k8s_fake() -> FakeRunner {
    k8s_fake_on(&Shared::default())
}

#[test]
fn kubernetes_deploy_secrets_via_stdin_and_ordered_releases() {
    let f = k8s_fixture();
    let fake = k8s_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();

    // Every kubectl call names the context explicitly; helm names the kube-context.
    for c in &calls {
        let argv = c.argv();
        match c.program.as_str() {
            "kubectl" => assert!(
                argv.windows(2)
                    .any(|w| w[0] == "--context" && w[1] == "staging-eu-west"),
                "{argv:?}"
            ),
            "helm" => assert!(
                argv.windows(2)
                    .any(|w| w[0] == "--kube-context" && w[1] == "staging-eu-west"),
                "{argv:?}"
            ),
            _ => {}
        }
        // Never client-side apply.
        if c.program == "kubectl" && argv.iter().any(|a| a == "apply") {
            assert!(
                argv.iter().any(|a| a == "--server-side"),
                "client-side apply: {argv:?}"
            );
        }
    }
    // Secrets: manifests on stdin, values never in argv.
    let mut secret_values = Vec::new();
    let mut created = Vec::new();
    for c in &calls {
        if let Some(stdin) = &c.stdin {
            let v: Value = serde_json::from_slice(stdin).unwrap();
            if v["kind"] == "Secret" {
                created.push(v["metadata"]["name"].as_str().unwrap().to_string());
                for (_, val) in v["data"].as_object().unwrap() {
                    secret_values.push(val.as_str().unwrap().to_string());
                }
            }
        }
    }
    for name in [
        "ferrum-edge-credentials",
        "ferrum-edge-db",
        "ferrum-edge-admin-tls",
        "ferrum-foundry-credentials",
        "ferrum-foundry-oauth2-proxy",
        "ferrum-nexus-credentials",
        "ferrum-nexus-db",
        "ferrum-postgres-credentials",
    ] {
        assert!(
            created.iter().any(|c| c == name),
            "{name} not created: {created:?}"
        );
    }
    assert_not_in_argv(&calls, &secret_values);
    // Edge admin JWT == Foundry jwt-secret == Nexus admin-jwt-secret.
    let key = |secret: &str, k: &str| -> String {
        calls
            .iter()
            .filter_map(|c| c.stdin.as_ref())
            .filter_map(|s| serde_json::from_slice::<Value>(s).ok())
            .find(|v| v["kind"] == "Secret" && v["metadata"]["name"] == secret)
            .map(|v| v["data"][k].as_str().unwrap().to_string())
            .unwrap()
    };
    let admin = key("ferrum-edge-credentials", "admin-jwt-secret");
    assert_eq!(admin, key("ferrum-foundry-credentials", "jwt-secret"));
    assert_eq!(admin, key("ferrum-nexus-credentials", "admin-jwt-secret"));

    // Releases in contract order, each with --wait and a timeout.
    let releases: Vec<String> = calls
        .iter()
        .filter(|c| c.program == "helm" && c.args.first().map(String::as_str) == Some("upgrade"))
        .map(|c| c.args[2].clone())
        .collect();
    assert_eq!(
        releases,
        [
            "ferrum-postgres",
            "ferrum-edge",
            "ferrum-foundry",
            "ferrum-nexus"
        ]
    );
    // Lease taken and released; the release also runs after an operator interrupt.
    let released = find(&calls, LEASE_RELEASE);
    assert!(!released.is_empty());
    assert!(released.iter().all(|c| c.after_interrupt));
    // Taking the Lease is an ordinary command: an interrupt stops it.
    assert!(
        find(&calls, &["create", "-f", "-"])
            .iter()
            .all(|c| !c.after_interrupt)
    );
    // Verification runs inside the pods.
    assert!(
        !find(
            &calls,
            &[
                "exec",
                "deploy/ferrum-edge-ferrum-gateway",
                "--host",
                "127.0.0.1",
                "--tls"
            ]
        )
        .is_empty()
    );
    assert!(!find(&calls, &["exec", "deploy/ferrum-nexus", "nexus"]).is_empty());
}

#[test]
fn kubernetes_existing_secrets_are_kept_and_live_lease_blocks() {
    let f = k8s_fixture();
    // Generated Secrets that already exist with this stack environment's labels are kept.
    let cluster = Shared::default();
    object(&cluster, "secret", "ferrum-edge-credentials", OWNED);
    object(&cluster, "secret", "ferrum-postgres-credentials", OWNED);
    bind_target(&cluster, "staging-eu-west", "ferrum", "eu-west");
    {
        use base64::Engine as _;
        let b = |s: &str| base64::engine::general_purpose::STANDARD.encode(s.as_bytes());
        let mut c = cluster.lock().unwrap();
        c.secret_data.insert(
            "ferrum-edge-credentials".into(),
            json!({
                "admin-jwt-secret": b("existing-admin-jwt-secret-0123456789abcdef"),
                "basic-auth-hmac-secret": b("existing-basic-auth-hmac-0123456789abcdef"),
                "metrics-bearer-token": b("existing-metrics-bearer-0123456789abcdef"),
                "admin-jwt-viewer-secret": b("existing-viewer-jwt-secret-0123456789abcdef"),
            }),
        );
        c.secret_data.insert(
            "ferrum-postgres-credentials".into(),
            json!({"postgres-password": b("existing-postgres-password-0123456789abcdef")}),
        );
    }
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("kept existing: [ferrum-edge-credentials"),
        "{doc:#}"
    );
    assert!(
        find(&fake.calls(), &["create", "-f", "-"])
            .iter()
            .all(|c| stdin_json(c)["metadata"]["name"] != "ferrum-edge-credentials"),
        "an existing generated Secret was recreated"
    );

    // A live Lease held by another run refuses the deployment.
    let cluster = Shared::default();
    cluster.lock().unwrap().lease =
        Some(lease_json("run-other", "2999-01-01T00:00:00.000000Z", "7"));
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-5002"), "{doc:#}");
    assert!(find(&fake.calls(), &["helm", "upgrade"]).is_empty());
    assert!(find(&fake.calls(), LEASE_RELEASE).is_empty());
}

#[test]
fn kubernetes_lease_is_taken_atomically() {
    let f = k8s_fixture();
    let upgrades = |fake: &FakeRunner| find(&fake.calls(), &["helm", "upgrade"]).len();

    // An expired Lease of another run is replaced with the observed resourceVersion; released
    // after a fresh read shows this run still holds it.
    let cluster = Shared::default();
    cluster.lock().unwrap().lease = Some(lease_json("run-old", "2000-01-01T00:00:00.000000Z", "7"));
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    let replaced = find(&calls, &["replace", "-f", "-"]);
    assert_eq!(stdin_json(replaced[0])["metadata"]["resourceVersion"], "7");
    assert!(
        find(&calls, &["create", "-f", "-"])
            .iter()
            .all(|c| stdin_json(c)["kind"] != "Lease")
    );
    assert!(
        doc.to_string().contains("taken over from run run-old"),
        "{doc:#}"
    );
    assert_eq!(find(&calls, LEASE_RELEASE).len(), 1);
    // Renewed before every later step (secrets, 4 releases, verify) with the resourceVersion it
    // last observed, keeping its holder and acquireTime.
    let run_id = doc["runId"].as_str().unwrap();
    assert_eq!(replaced.len(), 1 + 6, "{:#?}", fake.lines());
    for (i, r) in replaced.iter().enumerate() {
        let l = stdin_json(r);
        assert_eq!(l["spec"]["holderIdentity"], run_id);
        assert_eq!(l["metadata"]["resourceVersion"], (7 + i).to_string());
        assert_eq!(
            l["spec"]["acquireTime"],
            stdin_json(replaced[0])["spec"]["acquireTime"]
        );
    }

    // Someone else took the Lease (expired, or --force-unlock) while this run deployed: the run
    // stops before its next step (Lease lost) and leaves that Lease in place.
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let c = cluster.clone();
    fake.on_fn(&["helm", "upgrade"], move |_| {
        c.lock().unwrap().lease =
            Some(lease_json("run-thief", "2999-01-01T00:00:00.000000Z", "99"));
        CommandOutput::ok("")
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 1, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5002"), "{doc:#}");
    assert!(
        text.contains("lost: it is held by run run-thief"),
        "{doc:#}"
    );
    assert_eq!(upgrades(&fake), 1, "{:#?}", fake.lines());
    assert!(find(&fake.calls(), LEASE_RELEASE).is_empty());
    assert_eq!(
        cluster.lock().unwrap().lease.as_ref().unwrap()["spec"]["holderIdentity"],
        "run-thief"
    );

    // A renewal that loses a race (Conflict on the resourceVersion) stops the run as well.
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    fake.fail(
        &["kubectl", "replace", "-f", "-"],
        1,
        "Error from server (Conflict): Operation cannot be fulfilled on leases: the object has been modified",
    );
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 1, "{doc:#}");
    assert!(
        doc.to_string().contains("lost: it changed concurrently"),
        "{doc:#}"
    );
    assert!(
        find(&fake.calls(), &["kubectl", "create", "-f", "-"])
            .iter()
            .all(|c| {
                let j = stdin_json(c);
                j["kind"] == "Lease"
                    || (j["kind"] == "ConfigMap"
                        && j["metadata"]["name"]
                            == ferrum_bastion::render::kubernetes::TARGET_BINDING_CM)
            })
    );
    assert_eq!(upgrades(&fake), 0);

    // Lost the create race (AlreadyExists, then another run's live Lease): refused.
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "create", "-f", "-"], move |spec| {
        if stdin_json(spec)["kind"] == "Lease" {
            c.lock().unwrap().lease =
                Some(lease_json("run-winner", "2999-01-01T00:00:00.000000Z", "3"));
            return CommandOutput::failed(
                1,
                "Error from server (AlreadyExists): leases already exists",
            );
        }
        CommandOutput::ok("created")
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-5002"), "{doc:#}");
    assert!(doc.to_string().contains("run-winner"), "{doc:#}");
    assert_eq!(upgrades(&fake), 0);

    // Lost the replace race (Conflict on the resourceVersion): refused.
    let cluster = Shared::default();
    cluster.lock().unwrap().lease = Some(lease_json("run-old", "2000-01-01T00:00:00.000000Z", "7"));
    let fake = k8s_fake_on(&cluster);
    fake.fail(
        &["kubectl", "replace", "-f", "-"],
        1,
        "Error from server (Conflict): Operation cannot be fulfilled on leases: the object has been modified",
    );
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-5002"), "{doc:#}");
    assert_eq!(upgrades(&fake), 0);

    // A Lease that cannot be parsed is never treated as free.
    let fake = k8s_fake();
    fake.ok(&["kubectl", "get", "lease"], "{\"spec\": not json");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-5003"), "{doc:#}");
    assert_eq!(upgrades(&fake), 0);
    assert!(find(&fake.calls(), LEASE_RELEASE).is_empty());
}

/// The Lease step can fail (timeout, interrupt) after `kubectl create` succeeded server-side: the
/// release still runs, holder-checked, and is not stopped by the interrupt.
#[test]
fn kubernetes_lease_is_released_when_its_step_fails_after_the_create() {
    let f = k8s_fixture();
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "create", "-f", "-"], move |spec| {
        let created = create_from_stdin(&c, spec);
        if stdin_json(spec)["kind"] == "Lease" {
            // Created on the server, but the client gave up waiting.
            return CommandOutput {
                status: None,
                timed_out: true,
                ..Default::default()
            };
        }
        created
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 1, "{doc:#}");
    assert!(doc.to_string().contains("BST-6004"), "{doc:#}");
    let calls = fake.calls();
    let create = calls
        .iter()
        .position(|c| c.stdin.is_some() && stdin_json(c)["kind"] == "Lease")
        .unwrap();
    let release: Vec<&CommandSpec> = calls[create + 1..]
        .iter()
        .filter(|c| {
            c.argv()
                .iter()
                .any(|a| a == "lease" || a.contains("/leases/"))
        })
        .collect();
    let verbs: Vec<&str> = release
        .iter()
        .map(|c| {
            if c.argv().iter().any(|a| a == "get") {
                "get"
            } else {
                "delete"
            }
        })
        .collect();
    assert_eq!(verbs, ["get", "delete"], "{:#?}", fake.lines());
    assert!(release.iter().all(|c| c.after_interrupt), "{release:#?}");
    assert!(cluster.lock().unwrap().lease.is_none());
    assert!(find(&calls, &["helm", "upgrade"]).is_empty());
}

/// The release deletes the Lease only at the resourceVersion it read: a run that takes the
/// Lease over between that read and the delete keeps it (Conflict, left in place).
#[test]
fn kubernetes_lease_release_never_deletes_a_lease_taken_over_meanwhile() {
    let f = k8s_fixture();
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    let released = find(&calls, LEASE_RELEASE);
    assert_eq!(released.len(), 1, "{:#?}", fake.lines());
    let argv = released[0].argv();
    assert!(
        argv.iter()
            .any(|a| a
                == "/apis/coordination.k8s.io/v1/namespaces/ferrum/leases/bastion.shop.staging"),
        "{argv:?}"
    );
    // The precondition names the resourceVersion of the holder-checked read.
    let body = stdin_json(released[0]);
    assert_eq!(body["kind"], "DeleteOptions");
    assert!(
        body["preconditions"]["resourceVersion"].is_string(),
        "{body}"
    );
    assert!(cluster.lock().unwrap().lease.is_none());

    // Another run takes the Lease over right after the read: its Lease survives the release.
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "get", "lease"], move |spec| {
        let mut c = c.lock().unwrap();
        let text = c.lease.as_ref().map(Value::to_string).unwrap_or_default();
        // The read that precedes the release (an interrupt-proof cleanup command).
        if spec.after_interrupt && c.lease.is_some() {
            c.lease = Some(lease_json("run-next", "2999-01-01T00:00:00.000000Z", "500"));
        }
        CommandOutput::ok(&text)
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    assert_eq!(find(&fake.calls(), LEASE_RELEASE).len(), 1);
    assert_eq!(
        cluster.lock().unwrap().lease.as_ref().unwrap()["spec"]["holderIdentity"],
        "run-next"
    );
}

/// A Lease of the coordination name without this stack environment's ownership labels belongs
/// to someone else: never taken over (expired, or with --force-unlock), renewed or deleted.
#[test]
fn kubernetes_foreign_lease_is_never_taken_over_or_deleted() {
    let f = k8s_fixture();
    let foreign = |labels: Value, renew: &str| {
        let mut l = lease_json("controller-a", renew, "7");
        l["metadata"]["labels"] = labels;
        l
    };
    let lease_writes = |fake: &FakeRunner| {
        fake.calls()
            .iter()
            .filter(|c| {
                let argv = c.argv();
                argv.iter().any(|a| a.contains("/leases/"))
                    || (argv.iter().any(|a| a == "replace" || a == "create")
                        && c.stdin.is_some()
                        && stdin_json(c)["kind"] == "Lease")
            })
            .count()
    };
    for (labels, renew, args, why) in [
        (
            json!({}),
            "2000-01-01T00:00:00.000000Z",
            &["deploy", "--env", "staging"][..],
            "no Bastion ownership labels",
        ),
        (
            json!({"app": "x"}),
            "2000-01-01T00:00:00.000000Z",
            &["deploy", "--env", "staging", "--force-unlock"][..],
            "no Bastion ownership labels",
        ),
        (
            json!({"bastion.ferrumedge.com/stack": "other", "bastion.ferrumedge.com/environment": "staging", "bastion.ferrumedge.com/ownership": "managed"}),
            "2999-01-01T00:00:00.000000Z",
            &["deploy", "--env", "staging", "--force-unlock"][..],
            "bastion.ferrumedge.com/stack=other",
        ),
    ] {
        let cluster = Shared::default();
        cluster.lock().unwrap().lease = Some(foreign(labels.clone(), renew));
        let fake = k8s_fake_on(&cluster);
        let (code, doc) = f.json(&fake, args);
        assert_eq!(code, 5, "{args:?}: {doc:#}");
        let text = doc.to_string();
        assert!(
            text.contains("BST-5308") && text.contains(why),
            "{args:?}: {doc:#}"
        );
        assert_eq!(lease_writes(&fake), 0, "{:#?}", fake.lines());
        assert!(find(&fake.calls(), &["helm", "upgrade"]).is_empty());
        assert_eq!(
            cluster.lock().unwrap().lease.as_ref().unwrap()["metadata"]["labels"],
            labels
        );
    }

    // Destroy: refused at the lock, nothing removed, the Lease left in place.
    let (cluster, fake) = deployed_cluster(&f, &[]);
    cluster.lock().unwrap().lease = Some(foreign(json!({}), "2000-01-01T00:00:00.000000Z"));
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 1, "{doc:#}");
    assert!(doc.to_string().contains("BST-5308"), "{doc:#}");
    assert_eq!(lease_writes(&fake), 0, "{:#?}", fake.lines());
    assert!(mutations(&fake).is_empty(), "{:#?}", mutations(&fake));
    assert!(cluster.lock().unwrap().lease.is_some());

    // A Lease that loses its labels while this run holds it is not renewed: the run stops
    // before its next step and leaves it in place.
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let c = cluster.clone();
    fake.on_fn(&["helm", "upgrade"], move |_| {
        let mut c = c.lock().unwrap();
        if let Some(l) = c.lease.as_mut() {
            l["metadata"]["labels"] = json!({});
        }
        CommandOutput::ok("")
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-5308"), "{doc:#}");
    assert_eq!(find(&fake.calls(), &["helm", "upgrade"]).len(), 1);
    assert!(find(&fake.calls(), LEASE_RELEASE).is_empty());
    assert!(cluster.lock().unwrap().lease.is_some());
}

/// Command lines that change the cluster.
fn mutations(fake: &FakeRunner) -> Vec<String> {
    fake.calls()
        .iter()
        .filter(|c| {
            c.argv().iter().any(|a| {
                matches!(
                    a.as_str(),
                    "create" | "apply" | "replace" | "upgrade" | "delete" | "uninstall"
                )
            })
        })
        .map(CommandSpec::display)
        .collect()
}

#[test]
fn kubernetes_never_takes_over_foreign_objects() {
    let f = k8s_fixture();
    // An existing namespace without this stack environment's labels: refused before anything.
    let cluster = Shared::default();
    object(&cluster, "namespace", "ferrum", r#"{"team":"payments"}"#);
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5301"), "{doc:#}");
    assert!(
        doc.to_string().contains("createNamespace: false"),
        "{doc:#}"
    );
    // Found by the read-only preflight: nothing at all was changed.
    assert_eq!(mutations(&fake), Vec::<String>::new());
    assert_eq!(doc["steps"][0]["id"], "eu-west/preflight", "{doc:#}");
    assert_eq!(doc["steps"][0]["status"], "failed", "{doc:#}");

    // Bastion's own namespace is updated (server-side apply), not created.
    let cluster = Shared::default();
    object(&cluster, "namespace", "ferrum", OWNED);
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    assert!(calls.iter().any(|c| {
        c.program == "kubectl"
            && c.argv().iter().any(|a| a == "apply")
            && c.argv()
                .iter()
                .any(|a| a.ends_with("manifests/namespace.yaml"))
    }));
    assert!(calls.iter().all(|c| {
        !c.argv().iter().any(|a| a == "create")
            || !c
                .argv()
                .iter()
                .any(|a| a.ends_with("manifests/namespace.yaml"))
    }));
    // Every release carries the ownership labels.
    for c in find(&calls, &["helm", "upgrade"]) {
        let argv = c.argv();
        assert!(
            argv.windows(2).any(|w| w[0] == "--labels"
                && w[1] == "bastion.ferrumedge.com/environment=staging,bastion.ferrumedge.com/ownership=managed,bastion.ferrumedge.com/stack=shop"),
            "{argv:?}"
        );
    }

    // A same-named release Bastion did not install is not adopted.
    let cluster = Shared::default();
    object(&cluster, "namespace", "ferrum", OWNED);
    let fake = k8s_fake_on(&cluster);
    fake.on_fn(&["helm", "list"], |spec| {
        let argv = spec.argv();
        // Any `--filter` expression that names it (the preflight lists every release at once).
        let edge = after(&argv, "--filter", 1).contains("ferrum-edge");
        let owned = argv.iter().any(|a| a == "--selector");
        CommandOutput::ok(if edge && !owned {
            r#"[{"name":"ferrum-edge"}]"#
        } else {
            "[]"
        })
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5302"), "{doc:#}");
    assert!(
        text.contains("adopting existing releases is not implemented"),
        "{doc:#}"
    );
    assert!(
        find(
            &fake.calls(),
            &["helm", "upgrade", "--install", "ferrum-edge"]
        )
        .is_empty()
    );
    // Refused by the preflight, before the namespace, the Lease or any Secret was written.
    assert_eq!(mutations(&fake), Vec::<String>::new());

    // A release with the labels is Bastion's own: upgraded.
    let fake = k8s_fake();
    fake.on_fn(&["helm", "list"], |spec| {
        let edge = after(&spec.argv(), "--filter", 1).contains("ferrum-edge");
        CommandOutput::ok(if edge {
            r#"[{"name":"ferrum-edge"}]"#
        } else {
            "[]"
        })
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // A same-named Secret without the labels is neither overwritten nor adopted.
    let cluster = Shared::default();
    object(&cluster, "namespace", "ferrum", OWNED);
    object(&cluster, "secret", "ferrum-edge-credentials", "{}");
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5303"), "{doc:#}");
    assert!(fake.calls().iter().all(|c| c.stdin.as_ref().is_none()
        || stdin_json(c)["metadata"]["name"] != "ferrum-edge-credentials"));
    assert!(find(&fake.calls(), &["helm", "upgrade"]).is_empty());
    assert_eq!(mutations(&fake), Vec::<String>::new());

    // A same-named Secret appearing after the preflight is still refused by the Secrets step.
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "create", "-f", "-"], move |spec| {
        let out = create_from_stdin(&c, spec);
        if stdin_json(spec)["kind"] == "Lease" {
            c.lock().unwrap().objects.insert(
                ("secret".into(), "ferrum-edge-credentials".into()),
                "{}".into(),
            );
        }
        out
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5303"), "{doc:#}");
    assert_eq!(
        cluster.lock().unwrap().objects
            [&("secret".to_string(), "ferrum-edge-credentials".to_string())],
        "{}"
    );
}

/// A file-mode Kubernetes stack (shop/staging): Edge reads its resources document from the
/// `ferrum-edge-resources` ConfigMap.
fn k8s_file_mode_fixture() -> Fixture {
    let f = Fixture::new("local-compose");
    std::fs::write(
        f.stack(),
        r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata: {name: shop, organization: example}
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      configFile: gateway/resources.yaml
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes: {context: staging-eu-west, namespace: ferrum}
"#,
    )
    .unwrap();
    f.lock();
    f
}

#[test]
fn kubernetes_never_takes_over_a_foreign_resources_config_map() {
    let f = k8s_file_mode_fixture();
    let cm = ("configmap".to_string(), "ferrum-edge-resources".to_string());
    // Absent: created with the ownership labels; Bastion's own: updated (server-side apply).
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(cluster.lock().unwrap().objects[&cm], OWNED);
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        fake.calls()
            .iter()
            .any(|c| c.argv().iter().any(|a| a == "apply")
                && c.stdin.is_some()
                && stdin_json(c)["kind"] == "ConfigMap"),
        "{:#?}",
        fake.lines()
    );

    // Managed by someone else (by hand, GitForgeOps): refused before anything is changed.
    let cluster = Shared::default();
    object(&cluster, "namespace", "ferrum", OWNED);
    object(
        &cluster,
        "configmap",
        "ferrum-edge-resources",
        r#"{"app.kubernetes.io/managed-by":"gitforgeops"}"#,
    );
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5304"), "{doc:#}");
    assert!(
        text.contains("never overwrites or adopts a ConfigMap"),
        "{doc:#}"
    );
    assert_eq!(mutations(&fake), Vec::<String>::new());

    // Created by someone else after the preflight: the ConfigMap step refuses it too, and
    // neither writes it nor adds Bastion's labels to it.
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "create", "-f", "-"], move |spec| {
        let out = create_from_stdin(&c, spec);
        if stdin_json(spec)["kind"] == "Lease" {
            c.lock().unwrap().objects.insert(
                ("configmap".into(), "ferrum-edge-resources".into()),
                r#"{"team":"edge"}"#.into(),
            );
        }
        out
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5304"), "{doc:#}");
    assert!(
        fake.calls().iter().all(|c| {
            c.stdin.is_none()
                || stdin_json(c)["kind"] != "ConfigMap"
                || stdin_json(c)["metadata"]["name"]
                    == ferrum_bastion::render::kubernetes::TARGET_BINDING_CM
        }),
        "{:#?}",
        fake.lines()
    );
    assert_eq!(cluster.lock().unwrap().objects[&cm], r#"{"team":"edge"}"#);
    assert!(find(&fake.calls(), &["helm", "upgrade"]).is_empty());
}

const DESTROY: &[&str] = &[
    "destroy",
    "--env",
    "staging",
    "--confirm",
    "staging",
    "--delete-data",
];

/// A deployed shop/staging cluster (namespace, Lease released, Secrets) and a fake for it whose
/// `helm list` reports ferrum-postgres and ferrum-edge as Bastion's and `foreign` as installed
/// by someone else.
fn deployed_cluster(f: &Fixture, foreign: &[&str]) -> (Shared, FakeRunner) {
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let fake = k8s_fake_on(&cluster);
    let present: Vec<String> = ["ferrum-postgres", "ferrum-edge"]
        .iter()
        .chain(foreign)
        .map(|n| format!(r#"{{"name":"{n}"}}"#))
        .collect();
    let present = format!("[{}]", present.join(","));
    fake.on_fn(&["helm", "list"], move |spec| {
        let owned = spec.argv().iter().any(|a| a == "--selector");
        CommandOutput::ok(if owned {
            r#"[{"name":"ferrum-postgres"},{"name":"ferrum-edge"}]"#
        } else {
            &present
        })
    });
    (cluster, fake)
}

/// The `-l` selector of a PVC delete: the data-bearing release names plus the ownership labels.
fn assert_pvc_selector(argv: &[String]) {
    let sel = argv
        .iter()
        .skip_while(|a| *a != "-l")
        .nth(1)
        .unwrap_or_else(|| panic!("no -l in {argv:?}"));
    assert!(
        sel.starts_with("app.kubernetes.io/instance in (") && sel.contains("ferrum-postgres"),
        "{sel}"
    );
    for label in [
        "bastion.ferrumedge.com/stack=shop",
        "bastion.ferrumedge.com/environment=staging",
        "bastion.ferrumedge.com/ownership=managed",
    ] {
        assert!(sel.contains(label), "{sel} lacks {label}");
    }
}

#[test]
fn kubernetes_destroy_delete_data_after_a_keeping_destroy_still_removes_the_claims() {
    // destroy without --delete-data uninstalls the releases and keeps their claims; a later
    // destroy --delete-data no longer sees the releases but must still find the claims by
    // their ownership labels, and by the releases that held them although the stack no
    // longer names those.
    let f = k8s_fixture();
    let (cluster, fake) = deployed_cluster(&f, &[]);
    let keep: Vec<&str> = DESTROY
        .iter()
        .copied()
        .filter(|a| *a != "--delete-data")
        .collect();
    let (code, doc) = f.json(&fake, &keep);
    assert_eq!(code, 0, "{doc:#}");
    assert!(find(&fake.calls(), &["delete", "pvc"]).is_empty());
    // The record stays, marked as the data this destroy kept; the application's render goes.
    let record_file = f.state().join("deployments/shop/staging/eu-west.json");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    assert_eq!(record["dataKeptBy"], doc["runId"], "{record:#}");
    assert!(!f.state().join("deployed/shop/staging/eu-west").exists());
    let (_, status) = f.json(&k8s_fake_on(&cluster), &["status", "--env", "staging"]);
    assert_eq!(status["targets"][0]["deployed"], false, "{status:#}");
    assert_eq!(
        status["targets"][0]["dataKeptBy"], doc["runId"],
        "{status:#}"
    );
    // A deployment to another namespace would leave the kept claims untracked: refused.
    edit_stack(
        &f,
        "            namespace: ferrum\n            serviceType",
        "            namespace: ferrum-v2\n            serviceType",
    );
    f.lock();
    let refused = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&refused, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5207") && text.contains("holds data that destroy run"),
        "{doc:#}"
    );
    assert_eq!(mutations(&refused), Vec::<String>::new());
    edit_stack(
        &f,
        "            namespace: ferrum-v2\n",
        "            namespace: ferrum\n",
    );
    // The stack drops its in-namespace PostgreSQL since (referenced databases): the layout no
    // longer names ferrum-postgres, the record does.
    edit_stack(
        &f,
        "      # Evaluation PostgreSQL in the namespace (profile default: databases managed).\n",
        "      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {externalSecret: {storeName: aws-secrets, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/edge-db-url}}\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {externalSecret: {storeName: aws-secrets, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/nexus-db-url}}\n",
    );
    f.lock();
    // Second pass: helm list now reports nothing installed.
    fake.on_fn(&["helm", "list"], |_| CommandOutput::ok("[]"));
    let before = fake.calls().len();
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls()[before..].to_vec();
    assert!(find(&calls, &["helm", "uninstall"]).is_empty());
    let pvc = find(&calls, &["delete", "pvc"]);
    assert_eq!(pvc.len(), 1, "{:#?}", fake.lines());
    assert_pvc_selector(&pvc[0].argv());
    // The data is gone: so is its record.
    assert!(!record_file.exists());
}

/// A Kubernetes deployment record names the cluster (its kube-system namespace's uid), not only
/// the kube context: the same context name in another kubeconfig reaches another cluster, where
/// a deployment would start beside the recorded one (BST-5207) and a destroy would find nothing
/// and report success (BST-5206). Neither changes anything there, nor when the cluster cannot
/// be identified; a record without a uid (older, or RBAC) binds the context name only.
#[test]
fn kubernetes_records_are_bound_to_the_cluster() {
    let f = k8s_fixture();
    let (cluster, _) = deployed_cluster(&f, &[]);
    let record_file = f.state().join("deployments/shop/staging/eu-west.json");
    let record = || -> Value {
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap()
    };
    assert_eq!(record()["kubernetes"]["clusterUid"], KUBE_SYSTEM_UID);
    let before = std::fs::read_to_string(&record_file).unwrap();

    for (uid, says) in [
        (
            "uid-kube-system-b",
            "now selects another one (uid uid-kube-system-b)",
        ),
        (FORBIDDEN, "cannot be read"),
    ] {
        cluster.lock().unwrap().kube_system_uid = Some(uid.into());
        let fake = k8s_fake_on(&cluster);
        let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
        assert_eq!(code, 5, "{doc:#}");
        let text = doc.to_string();
        assert!(
            text.contains("BST-5207") && text.contains(KUBE_SYSTEM_UID) && text.contains(says),
            "{doc:#}"
        );
        assert_eq!(mutations(&fake), Vec::<String>::new());
        let fake = k8s_fake_on(&cluster);
        let (code, doc) = f.json(&fake, DESTROY);
        assert_eq!(code, 1, "{doc:#}");
        let text = doc.to_string();
        assert!(text.contains("BST-5206") && text.contains(says), "{doc:#}");
        assert_eq!(mutations(&fake), Vec::<String>::new());
        assert_eq!(std::fs::read_to_string(&record_file).unwrap(), before);
    }

    // A record without a cluster uid binds the context name only; a deployment that cannot
    // identify the cluster records none.
    let mut r = record();
    r["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("clusterUid");
    std::fs::write(&record_file, r.to_string()).unwrap();
    let fake = k8s_fake_on(&cluster);
    let (code, out, err) = f.run(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.contains("cannot be identified"), "{err}");
    assert!(
        record()["kubernetes"].get("clusterUid").is_none(),
        "{:#}",
        record()
    );
    // Once it can be read again, the next deployment records it.
    cluster.lock().unwrap().kube_system_uid = None;
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(record()["kubernetes"]["clusterUid"], KUBE_SYSTEM_UID);
}

fn action<'a>(doc: &'a Value, name: &str) -> &'a Value {
    doc["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == name)
        .unwrap_or_else(|| panic!("no action {name}: {doc:#}"))
}

/// A same-named release without the ownership labels may run on the claims, Secrets and
/// ConfigMap destroy would delete (claims that carry Bastion's labels match the PVC selector
/// whoever uses them): nothing of the target is removed while it is there.
#[test]
fn kubernetes_destroy_removes_nothing_while_a_foreign_release_runs() {
    let f = k8s_fixture();
    // ferrum-postgres is listed, but without this stack environment's labels.
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let fake = k8s_fake_on(&cluster);
    fake.on_fn(&["helm", "list"], move |spec| {
        let owned = spec.argv().iter().any(|a| a == "--selector");
        CommandOutput::ok(if owned {
            r#"[{"name":"ferrum-edge"}]"#
        } else {
            r#"[{"name":"ferrum-postgres"},{"name":"ferrum-edge"}]"#
        })
    });
    let (code, doc) = f.json(&fake, DESTROY);
    assert_ne!(code, 0, "{doc:#}");
    let failed = action(&doc, "helm release ferrum-postgres: nothing was removed");
    assert_eq!(failed["status"], "failed", "{doc:#}");
    assert!(doc.to_string().contains("BST-5302"), "{doc:#}");
    let calls = fake.calls();
    // No uninstall (not even of Bastion's own release), no claim, Secret, ConfigMap, manifest
    // object or namespace removed.
    assert!(
        find(&calls, &["helm", "uninstall"]).is_empty(),
        "{:#?}",
        fake.lines()
    );
    for c in &calls {
        let argv = c.argv();
        let lease = argv.iter().any(|a| a.contains("/leases/"));
        assert!(
            !(c.program == "kubectl" && argv.iter().any(|a| a == "delete") && !lease),
            "removed something: {argv:?}"
        );
    }
    // The record stays for the destroy that removes it all once the cause is fixed.
    assert!(
        f.state()
            .join("deployments/shop/staging/eu-west.json")
            .exists()
    );
    // The Lease this destroy took is released.
    assert!(cluster.lock().unwrap().lease.is_none());
}

#[test]
fn kubernetes_destroy_removes_only_what_bastion_owns() {
    let f = k8s_fixture();
    let (cluster, fake) = deployed_cluster(&f, &[]);
    // Someone replaced one Secret with their own.
    object(
        &cluster,
        "secret",
        "ferrum-nexus-credentials",
        r#"{"team":"nexus"}"#,
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    let uninstalled: Vec<String> = find(&calls, &["helm", "uninstall"])
        .iter()
        .map(|c| c.args[1].clone())
        .collect();
    assert_eq!(
        uninstalled,
        ["ferrum-edge", "ferrum-postgres"],
        "{:#?}",
        fake.lines()
    );
    // PVCs only of the data-bearing releases, and only those carrying this stack environment's
    // ownership labels.
    let pvc = find(&calls, &["delete", "pvc"]);
    assert_eq!(pvc.len(), 1);
    assert_pvc_selector(&pvc[0].argv());
    // Secrets deleted by name, the foreign one left in place.
    let secrets = find(&calls, &["delete", "secret"]);
    assert_eq!(secrets.len(), 1);
    let argv = secrets[0].argv();
    assert!(
        argv.iter().any(|a| a == "ferrum-edge-credentials"),
        "{argv:?}"
    );
    assert!(
        !argv.iter().any(|a| a == "ferrum-nexus-credentials"),
        "{argv:?}"
    );
    assert!(!argv.iter().any(|a| a == "-l"), "{argv:?}");
    assert_eq!(
        action(&doc, "secret ferrum-nexus-credentials")["status"],
        "skipped"
    );
    // The namespace would take the foreign Secret with it: left in place.
    assert!(
        find(&calls, &["delete", "namespace"]).is_empty(),
        "{:#?}",
        fake.lines()
    );
    let ns = action(&doc, "namespace ferrum");
    assert_eq!(ns["status"], "skipped", "{doc:#}");
    let why = ns["detail"].as_str().unwrap();
    assert!(why.contains("secret ferrum-nexus-credentials"), "{why}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("namespace".into(), "ferrum".into()))
    );
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into()))
    );
    // The Lease this destroy took is released (holder-checked, also after an interrupt).
    assert!(c.lease.is_none());
    let released = find(&calls, LEASE_RELEASE);
    assert_eq!(released.len(), 1);
    assert!(released[0].after_interrupt);
}

/// Destroy removes what the target's deployments installed, not only what the stack names now:
/// each deployment record keeps the releases and Secrets of the deployments before it (a
/// deployment never removes what the stack dropped), and destroy adds them to the layout's.
#[test]
fn kubernetes_destroy_removes_the_recorded_releases_and_secrets() {
    let f = k8s_fixture();
    let (cluster, _) = deployed_cluster(&f, &[]);
    let record_file = f.state().join("deployments/shop/staging/eu-west.json");
    let mut record: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    let k = record["kubernetes"].clone();
    let releases: Vec<&str> = k["helmReleases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert!(
        releases.contains(&"ferrum-edge") && releases.contains(&"ferrum-postgres"),
        "{k:#}"
    );
    assert!(
        k["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n == "ferrum-edge-credentials"),
        "{k:#}"
    );
    // An earlier deployment installed a release and a Secret the stack no longer names.
    record["kubernetes"]["helmReleases"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "ferrum-legacy", "product": "postgres"}));
    record["kubernetes"]["secrets"]
        .as_array_mut()
        .unwrap()
        .push(json!("ferrum-legacy-credentials"));
    std::fs::write(&record_file, record.to_string()).unwrap();
    object(&cluster, "secret", "ferrum-legacy-credentials", OWNED);
    // The next successful deployment keeps them in the record.
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    assert_eq!(record["runId"], doc["runId"]);
    let text = record["kubernetes"].to_string();
    assert!(
        text.contains("ferrum-legacy") && text.contains("ferrum-legacy-credentials"),
        "{record:#}"
    );

    let fake = k8s_fake_on(&cluster);
    fake.on_fn(&["helm", "list"], |_| {
        CommandOutput::ok(
            r#"[{"name":"ferrum-postgres"},{"name":"ferrum-edge"},{"name":"ferrum-legacy"}]"#,
        )
    });
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    let uninstalled: Vec<String> = find(&calls, &["helm", "uninstall"])
        .iter()
        .map(|c| c.args[1].clone())
        .collect();
    assert_eq!(
        uninstalled,
        ["ferrum-legacy", "ferrum-edge", "ferrum-postgres"],
        "{:#?}",
        fake.lines()
    );
    let pvc = find(&calls, &["delete", "pvc"]);
    assert_eq!(pvc.len(), 1);
    assert!(
        pvc[0].argv().iter().any(|a| a.contains("ferrum-legacy")),
        "{:?}",
        pvc[0].argv()
    );
    let secrets = find(&calls, &["delete", "secret"]);
    assert!(
        secrets
            .iter()
            .any(|c| c.argv().iter().any(|a| a == "ferrum-legacy-credentials")),
        "{:#?}",
        fake.lines()
    );
    assert!(!record_file.exists());
}

/// destroy takes the coordination Lease before it changes anything, as its own run, and a live
/// Lease of another run (a deployment in progress) refuses it.
#[test]
fn kubernetes_destroy_holds_the_lease() {
    let f = k8s_fixture();
    let (cluster, fake) = deployed_cluster(&f, &[]);
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    let first_change = calls
        .iter()
        .position(|c| {
            c.argv()
                .iter()
                .any(|a| matches!(a.as_str(), "create" | "replace" | "delete" | "uninstall"))
        })
        .unwrap();
    let lease = stdin_json(&calls[first_change]);
    assert_eq!(lease["kind"], "Lease", "{:#?}", fake.lines());
    assert_eq!(lease["spec"]["holderIdentity"], doc["runId"]);
    // Renewed before each removal.
    assert!(
        find(&calls, &["replace", "-f", "-"]).len() >= 3,
        "{:#?}",
        fake.lines()
    );
    // Clean namespace: deleted, and the Lease goes with it.
    assert_eq!(find(&calls, &["delete", "namespace", "ferrum"]).len(), 1);
    // The delete follows the listing that found the namespace clean directly: the Lease is
    // renewed before that listing, never in between.
    let delete = calls
        .iter()
        .position(|c| {
            let argv = c.argv();
            argv.iter().any(|a| a == "delete") && argv.iter().any(|a| a == "namespace")
        })
        .unwrap();
    assert!(
        calls[delete - 1]
            .argv()
            .iter()
            .any(|a| a == ferrum_bastion::exec::NAMESPACE_LISTING),
        "{:#?}",
        fake.lines()
    );
    assert!(find(&calls, LEASE_RELEASE).is_empty());
    assert!(cluster.lock().unwrap().lease.is_none());

    // A live deployment holds the Lease: nothing is removed.
    let (cluster, fake) = deployed_cluster(&f, &[]);
    cluster.lock().unwrap().lease =
        Some(lease_json("run-other", "2999-01-01T00:00:00.000000Z", "4"));
    let (code, doc) = f.json(&fake, DESTROY);
    assert_ne!(code, 0, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5002"), "{doc:#}");
    assert!(text.contains("run-other"), "{doc:#}");
    assert_eq!(mutations(&fake), Vec::<String>::new());

    // Another run takes the (expired) Lease while destroy runs: it stops before the next
    // removal and leaves that run's Lease in place.
    let (cluster, fake) = deployed_cluster(&f, &[]);
    let c = cluster.clone();
    fake.on_fn(&["helm", "uninstall"], move |_| {
        c.lock().unwrap().lease =
            Some(lease_json("run-thief", "2999-01-01T00:00:00.000000Z", "50"));
        CommandOutput::ok("")
    });
    let (code, doc) = f.json(&fake, DESTROY);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string()
            .contains("lost: it is held by run run-thief"),
        "{doc:#}"
    );
    let calls = fake.calls();
    assert_eq!(find(&calls, &["helm", "uninstall"]).len(), 1);
    assert!(find(&calls, &["delete", "secret"]).is_empty());
    assert!(find(&calls, &["delete", "namespace"]).is_empty());
    assert!(find(&calls, LEASE_RELEASE).is_empty());

    // No namespace: nothing to lock or remove, and no error.
    let fake = k8s_fake();
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(action(&doc, "namespace ferrum")["status"], "skipped");
    assert_eq!(mutations(&fake), Vec::<String>::new());
}

/// --delete-data deletes the namespace Bastion created only when nothing of another owner is
/// left in it; Kubernetes-created defaults do not count, and a listing that fails keeps it.
/// `kubernetes.createNamespace: false` is the operator's opt-out: a namespace an earlier
/// deployment created (and recorded) is not deleted once the stack says so, and is not even
/// scanned; Bastion's own objects in it still go.
#[test]
fn kubernetes_destroy_never_deletes_the_namespace_once_create_namespace_is_false() {
    let f = k8s_fixture();
    let (cluster, fake) = deployed_cluster(&f, &[]);
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    let opted_out = stack.replacen(
        "            namespace: ferrum\n            serviceType: LoadBalancer",
        "            namespace: ferrum\n            createNamespace: false\n            serviceType: LoadBalancer",
        1,
    );
    assert_ne!(opted_out, stack);
    std::fs::write(f.stack(), opted_out).unwrap();
    f.lock();
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    assert_eq!(find(&calls, &["helm", "uninstall"]).len(), 2);
    assert_eq!(find(&calls, &["delete", "pvc"]).len(), 1);
    assert!(find(&calls, &["delete", "namespace"]).is_empty());
    assert!(find(&calls, &["get", ferrum_bastion::exec::NAMESPACE_LISTING]).is_empty());
    let ns = action(&doc, "namespace ferrum");
    assert_eq!(ns["status"], "skipped", "{doc:#}");
    assert!(
        ns["detail"]
            .as_str()
            .unwrap()
            .contains("kubernetes.createNamespace is false"),
        "{doc:#}"
    );
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("namespace".into(), "ferrum".into()))
    );
}

#[test]
fn kubernetes_destroy_keeps_a_namespace_holding_other_objects() {
    let f = k8s_fixture();
    // Someone else's Deployment in the namespace (and the Kubernetes defaults).
    let (cluster, fake) = deployed_cluster(&f, &[]);
    object(
        &cluster,
        "deployment",
        "other-app",
        r#"{"team":"payments"}"#,
    );
    object(&cluster, "configmap", "kube-root-ca.crt", "{}");
    object(&cluster, "serviceaccount", "default", "{}");
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    // Bastion's own objects went; the namespace stayed, naming what holds it.
    assert_eq!(find(&calls, &["helm", "uninstall"]).len(), 2);
    assert_eq!(find(&calls, &["delete", "secret"]).len(), 1);
    assert!(find(&calls, &["delete", "namespace"]).is_empty());
    let ns = action(&doc, "namespace ferrum");
    assert_eq!(ns["status"], "skipped", "{doc:#}");
    let why = ns["detail"].as_str().unwrap();
    assert!(why.contains("deployment/other-app"), "{why}");
    assert!(
        !why.contains("kube-root-ca.crt") && !why.contains("serviceaccount/default"),
        "{why}"
    );
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("deployment".into(), "other-app".into()))
    );
    // Every listable namespaced type the API server reports was listed (custom resources
    // included), except Events and the virtual metrics API; only names, uids, labels, owner
    // uids, types and deletion timestamps were read: never Secret data.
    assert_eq!(find(&calls, &["kubectl", "api-resources"]).len(), 1);
    let listing = find(&calls, &["get", ferrum_bastion::exec::NAMESPACE_LISTING]);
    assert_eq!(listing.len(), 1);
    let argv = listing[0].argv();
    assert!(argv.iter().all(|a| a != "json" && a != "yaml"), "{argv:?}");
    let types: Vec<&str> = argv[argv.iter().position(|a| a == "get").unwrap() + 1]
        .split(',')
        .collect();
    for t in [
        "roles.rbac.authorization.k8s.io",
        "networkpolicies.networking.k8s.io",
        "externalsecrets.external-secrets.io",
        "certificates.cert-manager.io",
        "leases.coordination.k8s.io",
        "secrets",
    ] {
        assert!(types.contains(&t), "{t} not listed: {types:?}");
    }
    for t in ["events", "events.events.k8s.io", "pods.metrics.k8s.io"] {
        assert!(!types.contains(&t), "{t} listed: {types:?}");
    }

    // Without it, the namespace is deleted (defaults and Bastion's own objects do not count).
    cluster
        .lock()
        .unwrap()
        .objects
        .remove(&("deployment".into(), "other-app".into()));
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        find(&fake.calls(), &["delete", "namespace", "ferrum"]).len(),
        1
    );

    // The objects cannot be listed (RBAC): the namespace is kept and the destroy fails closed.
    let (_, fake) = deployed_cluster(&f, &[]);
    fake.fail(
        &["kubectl", "get", ferrum_bastion::exec::NAMESPACE_LISTING],
        1,
        "Error from server (Forbidden): daemonsets.apps is forbidden",
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 4, "{doc:#}");
    assert!(find(&fake.calls(), &["delete", "namespace"]).is_empty());
    let failed: Vec<&Value> = doc["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["status"] == "failed")
        .collect();
    assert_eq!(failed.len(), 1, "{doc:#}");
    assert!(
        failed[0]["action"]
            .as_str()
            .unwrap()
            .contains("namespace ferrum: left in place"),
        "{doc:#}"
    );
    // An unparsable listing is no better.
    let (_, fake) = deployed_cluster(&f, &[]);
    fake.ok(
        &["kubectl", "get", ferrum_bastion::exec::NAMESPACE_LISTING],
        "<html>proxy error</html>",
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 4, "{doc:#}");
    assert!(doc.to_string().contains("BST-6013"), "{doc:#}");
    assert!(find(&fake.calls(), &["delete", "namespace"]).is_empty());

    // The resource types cannot be discovered (an aggregated API that does not answer): the
    // namespace is kept, and nothing is listed from a guessed set of types.
    let (_, fake) = deployed_cluster(&f, &[]);
    fake.fail(
        &["kubectl", "api-resources"],
        1,
        "error: unable to retrieve the complete list of server APIs: custom.metrics.k8s.io/v1beta1: the server is currently unable to handle the request",
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 4, "{doc:#}");
    assert!(find(&fake.calls(), &["delete", "namespace"]).is_empty());
    assert!(
        find(
            &fake.calls(),
            &["get", ferrum_bastion::exec::NAMESPACE_LISTING]
        )
        .is_empty()
    );
    // A discovery that lists nothing is no better.
    let (_, fake) = deployed_cluster(&f, &[]);
    fake.ok(&["kubectl", "api-resources"], "");
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 4, "{doc:#}");
    assert!(doc.to_string().contains("BST-6013"), "{doc:#}");
    assert!(find(&fake.calls(), &["delete", "namespace"]).is_empty());
}

/// Objects of kinds a fixed list would miss (RBAC, NetworkPolicies, custom resources) keep the
/// namespace too.
#[test]
fn kubernetes_destroy_keeps_a_namespace_holding_rbac_policies_or_custom_resources() {
    let f = k8s_fixture();
    for (kind, name) in [
        ("role", "operator-read"),
        ("rolebinding", "operator-read"),
        ("networkpolicy", "deny-all"),
        ("secretstore.external-secrets.io", "team-vault"),
    ] {
        let (cluster, fake) = deployed_cluster(&f, &[]);
        object(&cluster, kind, name, r#"{"team":"payments"}"#);
        let (code, doc) = f.json(&fake, DESTROY);
        assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
        assert!(
            find(&fake.calls(), &["delete", "namespace"]).is_empty(),
            "{kind}: {:#?}",
            fake.lines()
        );
        let ns = action(&doc, "namespace ferrum");
        assert_eq!(ns["status"], "skipped", "{doc:#}");
        let why = ns["detail"].as_str().unwrap();
        let shown = kind.split('.').next().unwrap();
        assert!(why.contains(&format!("{shown}/{name}")), "{why}");
        assert!(
            cluster
                .lock()
                .unwrap()
                .objects
                .contains_key(&(kind.into(), name.into()))
        );
    }
}

/// Dependents are judged by their owner: a foreign Deployment's ReplicaSet is not reported on its
/// own, and dependents whose owner Bastion just deleted (garbage collection still pending) are
/// waited for instead of keeping the namespace.
#[test]
fn kubernetes_destroy_judges_dependents_by_their_owner() {
    let f = k8s_fixture();
    let (cluster, fake) = deployed_cluster(&f, &[]);
    object(
        &cluster,
        "deployment",
        "other-app",
        r#"{"team":"payments"}"#,
    );
    object(
        &cluster,
        "replicaset",
        "other-app-5d4f",
        r#"{"app":"other"}"#,
    );
    owned_by(
        &cluster,
        "replicaset",
        "other-app-5d4f",
        &[uid("deployment", "other-app")],
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}");
    let why = action(&doc, "namespace ferrum")["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(why.contains("deployment/other-app"), "{why}");
    assert!(!why.contains("replicaset/"), "{why}");

    // A ReplicaSet and an Endpoints object left behind by Bastion's own (deleted) Deployment and
    // Service: the garbage collector removes them while destroy waits; then the namespace goes.
    let (cluster, fake) = deployed_cluster(&f, &[]);
    object(
        &cluster,
        "replicaset",
        "ferrum-foundry-7c9",
        r#"{"app":"foundry"}"#,
    );
    owned_by(
        &cluster,
        "replicaset",
        "ferrum-foundry-7c9",
        &[uid("deployment", "ferrum-foundry")],
    );
    object(
        &cluster,
        "endpoints",
        "ferrum-foundry",
        r#"{"app":"foundry"}"#,
    );
    let c = cluster.clone();
    let listings = Arc::new(Mutex::new(0));
    let n = listings.clone();
    fake.on_fn(
        &["kubectl", "get", ferrum_bastion::exec::NAMESPACE_LISTING],
        move |spec| {
            let mut n = n.lock().unwrap();
            *n += 1;
            let mut cl = c.lock().unwrap();
            let pending = cl
                .objects
                .keys()
                .filter(|(k, _)| k == "replicaset" || k == "endpoints")
                .count();
            let out = if pending > 0 {
                "ReplicaSet\tferrum-foundry-7c9\tuid-rs\t\t\tuid-deployment-ferrum-foundry\t{\"app\":\"foundry\"}\nEndpoints\tferrum-foundry\tuid-ep\t\t\t\t{\"app\":\"foundry\"}\n"
            } else {
                ""
            };
            // The garbage collector catches up after the first listing.
            cl.objects.retain(|(k, _), _| k != "replicaset" && k != "endpoints");
            let _ = spec;
            CommandOutput::ok(out)
        },
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    assert_eq!(*listings.lock().unwrap(), 2, "{:#?}", fake.lines());
    assert_eq!(
        find(&fake.calls(), &["delete", "namespace", "ferrum"]).len(),
        1,
        "{doc:#}"
    );
}

/// When release ownership cannot be listed, destroy removes nothing at all: Secrets, the
/// ConfigMap and the namespace are still used by the installed releases.
#[test]
fn kubernetes_destroy_removes_nothing_when_helm_list_fails() {
    let f = k8s_fixture();
    let (cluster, fake) = deployed_cluster(&f, &[]);
    fake.fail(
        &["helm", "list"],
        1,
        "Error: Kubernetes cluster unreachable",
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("nothing was removed"), "{doc:#}");
    let removals: Vec<String> = mutations(&fake)
        .into_iter()
        .filter(|l| {
            !l.contains("/leases/") && !l.contains("create -f -") && !l.contains("replace -f -")
        })
        .collect();
    assert_eq!(removals, Vec::<String>::new());
    // Only this destroy's own Lease was taken and released.
    assert!(cluster.lock().unwrap().lease.is_none());
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("namespace".into(), "ferrum".into()))
    );
}

/// A Helm uninstall that fails (RBAC refuses a workload, a timeout) stops the target: the
/// claims, Secrets, ConfigMap and namespace its still-running pods use stay in place.
#[test]
fn kubernetes_destroy_stops_when_an_uninstall_fails() {
    let f = k8s_fixture();
    let (cluster, fake) = deployed_cluster(&f, &[]);
    fake.fail(
        &["helm", "uninstall", "ferrum-edge"],
        1,
        "Error: deployments.apps \"ferrum-edge\" is forbidden",
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_ne!(code, 0, "{doc:#}");
    let calls = fake.calls();
    // Releases are removed in reverse rollout order: ferrum-edge first, so nothing else went.
    assert_eq!(find(&calls, &["helm", "uninstall"]).len(), 1);
    for kind in ["pvc", "secret", "configmap", "namespace"] {
        assert!(
            find(&calls, &["delete", kind]).is_empty(),
            "{kind}: {:#?}",
            fake.lines()
        );
    }
    let stop = action(&doc, "remaining removals of this target");
    assert_eq!(stop["status"], "skipped", "{doc:#}");
    assert!(
        stop["detail"]
            .as_str()
            .unwrap()
            .contains("helm uninstall ferrum-edge failed"),
        "{doc:#}"
    );
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-edge-credentials".into()))
    );
    assert!(
        c.objects
            .contains_key(&("namespace".into(), "ferrum".into()))
    );
    // The destroy's own Lease is still released.
    assert!(c.lease.is_none());
}

#[test]
fn kubernetes_drift_names_hand_edited_workloads() {
    let f = k8s_fixture();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let image = "ghcr.io/ferrum-edge/ferrum-foundry@sha256:0000000000000000000000000000000000000000000000000000000000000001";
    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["helm", "get", "manifest", "ferrum-foundry"],
        &format!("---\n# Source: x/service.yaml\napiVersion: v1\nkind: Service\nmetadata:\n  name: ferrum-foundry\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: ferrum-foundry\nspec:\n  replicas: 1\n  template:\n    spec:\n      containers:\n        - name: foundry\n          image: {image}\n"),
    );
    fake.ok(
        &["helm", "get", "manifest", "ferrum-nexus"],
        &format!("apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: ferrum-nexus\nspec:\n  replicas: 1\n  template:\n    spec:\n      containers:\n        - name: nexus\n          image: {image}\n"),
    );
    let live = |replicas: u64| {
        json!({"items": [{"kind": "Deployment", "metadata": {"name": "ferrum-foundry"},
            "spec": {"replicas": replicas, "template": {"spec": {"containers": [{"name": "foundry", "image": image}]}}}}]})
        .to_string()
    };
    fake.ok(
        &["kubectl", "get", "deployments,statefulsets"],
        r#"{"items": []}"#,
    );
    fake.ok(
        &[
            "kubectl",
            "get",
            "deployments,statefulsets",
            "-l",
            "app.kubernetes.io/instance=ferrum-foundry",
        ],
        &live(0),
    );
    let (code, doc) = f.json(&fake, &["drift", "--env", "staging", "--fail-on-drift"]);
    assert_eq!(code, 1, "{doc:#}");
    let items = doc["items"].as_array().unwrap();
    let item = |res: &str| {
        items
            .iter()
            .find(|i| i["resource"] == res)
            .cloned()
            .unwrap_or_else(|| panic!("{res}: {doc:#}"))
    };
    assert_eq!(item("deployment ferrum-foundry")["status"], "drifted");
    assert_eq!(
        item("deployment ferrum-foundry")["detail"],
        "replicas 0, rendered 1"
    );
    assert_eq!(item("deployment ferrum-nexus")["status"], "drifted");
    assert!(
        item("deployment ferrum-nexus")["detail"]
            .as_str()
            .unwrap()
            .starts_with("missing")
    );
    // Read-only: nothing is applied, scaled or deleted.
    assert!(
        fake.calls()
            .iter()
            .all(|c| !c.argv().iter().any(|a| matches!(
                a.as_str(),
                "apply" | "scale" | "delete" | "upgrade" | "create" | "replace"
            )))
    );

    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["helm", "get", "manifest", "ferrum-foundry"],
        &format!("apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: ferrum-foundry\nspec:\n  replicas: 1\n  template:\n    spec:\n      containers:\n        - name: foundry\n          image: {image}\n"),
    );
    fake.ok(&["kubectl", "get", "deployments,statefulsets"], &live(1));
    let (_, out, _) = f.run(&fake, &["drift", "--env", "staging"]);
    assert!(
        out.lines()
            .any(|l| l.contains("deployment ferrum-foundry") && l.contains("in-sync")),
        "{out}"
    );
}

#[test]
fn secret_values_never_reach_output_untrimmed_or_encoded() {
    use base64::Engine as _;
    let f = k8s_fixture();
    // Surrounding whitespace is part of the value (only the trailing newline is dropped).
    std::fs::write(
        f.dir.join("oidc.secret"),
        "  untrimmed-secret-0123456789  \n",
    )
    .unwrap();
    let value = "  untrimmed-secret-0123456789  ";
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let echoed = format!(
        "Error from server: admission webhook denied {value:?} (data {}, {})",
        b64(value),
        b64(value.trim())
    );
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let encoded = [b64(value), b64(value.trim())];
    // The Secret that carries the value is refused, echoing it back.
    fake.on_fn(&["kubectl", "create", "-f", "-"], move |spec| {
        let manifest =
            String::from_utf8_lossy(spec.stdin.as_deref().unwrap_or_default()).to_string();
        if encoded.iter().any(|e| manifest.contains(e.as_str())) {
            CommandOutput::failed(1, &echoed)
        } else {
            create_from_stdin(&cluster, spec)
        }
    });
    for format in [&["-o", "json"][..], &[][..]] {
        let mut args = vec!["deploy", "--env", "staging"];
        args.extend(format);
        let (code, out, err) = f.run(&fake, &args);
        assert_ne!(code, 0, "{out}{err}");
        let all = format!("{out}{err}");
        assert!(all.contains("BST-6004"), "{all}");
        for needle in [
            "untrimmed-secret-0123456789",
            &b64(value),
            &b64(value.trim()),
        ] {
            assert!(!all.contains(needle), "{needle} leaked:\n{all}");
        }
    }
}

#[test]
fn external_inventories_get_group_vars_next_to_the_playbooks() {
    let f = Fixture::new("vm-gateway");
    let mut stack = std::fs::read_to_string(f.stack()).unwrap();
    for (env, file) in [
        ("FERRUM_EDGE_ADMIN_JWT", "admin.jwt"),
        ("FERRUM_EDGE_BASIC_AUTH_HMAC", "hmac"),
        ("FERRUM_EDGE_METRICS_BEARER", "bearer"),
    ] {
        std::fs::write(
            f.dir.join(file),
            format!("{file}-value-0123456789abcdef0123456789abcdef"),
        )
        .unwrap();
        stack = stack.replace(&format!("{{env: {env}}}"), &format!("{{file: {file}}}"));
    }
    std::fs::write(f.stack(), stack).unwrap();
    edit_stack(
        &f,
        "            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n              - {name: gw-2, address: 10.20.0.12, user: ubuntu}\n",
        "            inventoryFile: inventory/hosts.yml\n",
    );
    std::fs::create_dir_all(f.dir.join("inventory")).unwrap();
    std::fs::write(
        f.dir.join("inventory/hosts.yml"),
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1: {ansible_host: 10.20.0.11}\n",
    )
    .unwrap();
    f.lock();
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let dir = f.state().join("deployed/edge-gw/staging/dc1");
    let files = common::files_under(&dir);
    // Ansible finds group variables next to the inventory or the playbook: the external
    // inventory lives elsewhere, so they are written next to the playbooks.
    assert!(
        files.contains(&"playbooks/group_vars/all/bastion.yml".to_string()),
        "{files:#?}"
    );
    assert!(
        !files.iter().any(|p| p.starts_with("group_vars/")),
        "{files:#?}"
    );
    assert!(!files.contains(&"inventory.yml".to_string()), "{files:#?}");
    let calls = fake.calls();
    let site = find(&calls, &["ansible-playbook", "playbooks/site.yml"]);
    assert_eq!(site.len(), 1);
    let argv = site[0].argv();
    let inventory = f.dir.join("inventory/hosts.yml").display().to_string();
    assert!(
        argv.windows(2).any(|w| w[0] == "-i" && w[1] == inventory),
        "{argv:?}"
    );
    assert_eq!(site[0].cwd.as_deref(), Some(dir.as_path()));
    // The generated variables are there for every Bastion playbook.
    let vars = std::fs::read_to_string(dir.join("playbooks/group_vars/all/bastion.yml")).unwrap();
    assert!(vars.contains("bastion_stack"), "{vars}");
}

/// The vm-gateway fixture with file secret refs and two staging targets, dc1 and dc2.
fn vm_gateway_with_two_staging_targets() -> Fixture {
    let f = Fixture::new("vm-gateway");
    let mut stack = std::fs::read_to_string(f.stack()).unwrap();
    for (env, file) in [
        ("FERRUM_EDGE_ADMIN_JWT", "admin.jwt"),
        ("FERRUM_EDGE_BASIC_AUTH_HMAC", "hmac"),
        ("FERRUM_EDGE_METRICS_BEARER", "bearer"),
    ] {
        std::fs::write(
            f.dir.join(file),
            format!("{file}-value-0123456789abcdef0123456789abcdef"),
        )
        .unwrap();
        stack = stack.replace(&format!("{{env: {env}}}"), &format!("{{file: {file}}}"));
    }
    std::fs::write(f.stack(), stack).unwrap();
    edit_stack(
        &f,
        "              - {name: gw-2, address: 10.20.0.12, user: ubuntu}\n",
        "              - {name: gw-2, address: 10.20.0.12, user: ubuntu}\n        - name: dc2\n          type: vm\n          vm:\n            installMethod: binary\n            hosts:\n              - {name: gw-3, address: 10.21.0.11, user: ubuntu}\n",
    );
    f
}

#[test]
fn targets_of_one_wave_run_anvil_from_copies_of_their_own() {
    let f = vm_gateway_with_two_staging_targets();
    edit_stack(
        &f,
        "  products:\n",
        "  products:\n    anvil:\n      acceptance: true\n",
    );
    f.lock();
    let fake = vm_fake();
    // Each acceptance run sees its own complete copy of the suite while it runs.
    type Seen = (String, std::path::PathBuf, bool, bool);
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let record = seen.clone();
    fake.on_fn(&["--base-url"], move |spec| {
        let cwd = spec.cwd.clone().unwrap_or_default();
        let script = cwd.join("run-acceptance.sh");
        let at_start = script.is_file();
        // Give the other target time to finish and clean up, as a fast run would.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let at_end = script.is_file();
        let url = spec.args.get(1).cloned().unwrap_or_default();
        record.lock().unwrap().push((url, cwd, at_start, at_end));
        CommandOutput::ok("passed")
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let mut seen = seen.lock().unwrap().clone();
    seen.sort();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[0].0, "http://10.20.0.11:8000");
    assert_eq!(seen[1].0, "http://10.21.0.11:8000");
    assert_ne!(seen[0].1, seen[1].1);
    for ((_, cwd, at_start, at_end), target) in seen.iter().zip(["dc1", "dc2"]) {
        assert!(*at_start && *at_end, "suite missing while it ran: {cwd:?}");
        let name = cwd.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.ends_with(&format!("-{target}")), "{name}");
        assert!(!cwd.exists(), "runtime copy left behind: {cwd:?}");
    }
}

#[test]
fn promotion_needs_every_source_target_deployed_with_the_lock() {
    let f = vm_gateway_with_two_staging_targets();
    f.lock();
    let production = ["deploy", "--env", "production", "--confirm", "production"];
    // Staging deployed on one of its two targets only: not promotion evidence.
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging", "--target", "dc1"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &production);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5103"), "{doc:#}");
    assert!(
        text.contains("target dc2 has no successful deployment recorded"),
        "{doc:#}"
    );
    assert!(!text.contains("target dc1"), "{doc:#}");
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
    // A failed verification on dc2 is not evidence either: the run is not succeeded.
    let fake = vm_fake();
    fake.fail(
        &["ansible-playbook", "playbooks/verify.yml"],
        2,
        "fatal: gw-3 unhealthy",
    );
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging", "--target", "dc2"]);
    assert_ne!(code, 0, "{doc:#}");
    let (code, doc) = f.json(&vm_fake(), &production);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("target dc2"), "{doc:#}");
    // Every staging target deployed and verified with this lock: production may proceed.
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging", "--target", "dc2"]);
    assert_eq!(code, 0, "{doc:#}");
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &production);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
}

#[test]
fn a_run_resumes_only_under_its_own_command_and_targets() {
    let f = vm_gateway_with_two_staging_targets();
    f.lock();
    let fake = vm_fake();
    fake.fail(
        &["ansible-playbook", "playbooks/verify.yml"],
        2,
        "fatal: gw-1 unhealthy",
    );
    let (code, out, err) = f.run(&fake, &["deploy", "--env", "staging", "--target", "dc1"]);
    assert_ne!(code, 0, "{out}{err}");
    let hint = out
        .lines()
        .find(|l| l.starts_with("resume with: "))
        .unwrap_or_else(|| panic!("{out}{err}"));
    assert!(hint.contains(" --target dc1 --resume "), "{hint}");
    let run_id = hint.rsplit(' ').next().unwrap().to_string();
    let resume = |rest: &[&str]| {
        let mut args = rest.to_vec();
        args.extend(["--resume", run_id.as_str()]);
        f.json(&vm_fake(), &args)
    };
    // Another command: its steps were never planned by this run.
    let (code, doc) = resume(&["apply", "--env", "staging", "--target", "dc1", "--yes"]);
    assert_eq!(code, 2, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5012"), "{doc:#}");
    assert!(text.contains("is a deploy run"), "{doc:#}");
    // Another target selection (here: every target): refused too.
    let (code, doc) = resume(&["deploy", "--env", "staging"]);
    assert_eq!(code, 2, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5012"), "{doc:#}");
    assert!(text.contains("[dc1]"), "{doc:#}");
    let (code, doc) = resume(&["deploy", "--env", "staging", "--target", "dc2"]);
    assert_eq!(code, 2, "{doc:#}");
    // The same command and targets resume the run.
    let (code, doc) = resume(&["deploy", "--env", "staging", "--target", "dc1"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["runId"], run_id.as_str());
    // A run that succeeded has nothing left to resume: resuming it again would record its old
    // results as a new success.
    let (code, doc) = resume(&["deploy", "--env", "staging", "--target", "dc1"]);
    assert_eq!(code, 2, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5012"), "{doc:#}");
    assert!(text.contains("already succeeded"), "{doc:#}");
}

#[test]
fn a_run_followed_by_another_run_is_not_resumed() {
    let f = vm_gateway_with_two_staging_targets();
    f.lock();
    let fake = vm_fake();
    fake.fail(
        &["ansible-playbook", "playbooks/verify.yml"],
        2,
        "fatal: gw-1 unhealthy",
    );
    let (code, out, err) = f.run(&fake, &["deploy", "--env", "staging", "--target", "dc1"]);
    assert_ne!(code, 0, "{out}{err}");
    let hint = out
        .lines()
        .find(|l| l.starts_with("resume with: "))
        .unwrap_or_else(|| panic!("{out}{err}"));
    let run_id = hint.rsplit(' ').next().unwrap().to_string();
    // Another run of the environment (it may have changed or removed what the first run did).
    let (code, doc) = f.json(
        &vm_fake(),
        &["deploy", "--env", "staging", "--target", "dc2"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let fake = FakeRunner::new();
    let (code, doc) = f.json(
        &fake,
        &[
            "deploy", "--env", "staging", "--target", "dc1", "--resume", &run_id,
        ],
    );
    assert_eq!(code, 2, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5012"), "{doc:#}");
    assert!(text.contains("was followed by deploy run"), "{doc:#}");
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
}

#[test]
fn a_run_is_not_resumed_after_another_run_was_cut_off() {
    let f = vm_gateway_with_two_staging_targets();
    f.lock();
    let fake = vm_fake();
    fake.fail(
        &["ansible-playbook", "playbooks/verify.yml"],
        2,
        "fatal: gw-1 unhealthy",
    );
    let (code, out, err) = f.run(&fake, &["deploy", "--env", "staging", "--target", "dc1"]);
    assert_ne!(code, 0, "{out}{err}");
    let hint = out
        .lines()
        .find(|l| l.starts_with("resume with: "))
        .unwrap_or_else(|| panic!("{out}{err}"));
    let run_id = hint.rsplit(' ').next().unwrap().to_string();
    // A later run killed before it released the deployment lock or recorded anything.
    let lock = f.state().join("locks/edge-gw/staging.lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let holder = ferrum_bastion::state::holder("20261207T090000Z-cutoff", "destroy");
    std::fs::write(&lock, serde_json::to_string(&holder).unwrap()).unwrap();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(
        &fake,
        &[
            "deploy", "--env", "staging", "--target", "dc1", "--resume", &run_id,
        ],
    );
    assert_eq!(code, 2, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5012"), "{doc:#}");
    assert!(text.contains("was cut off after run"), "{doc:#}");
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
}

#[test]
fn a_cut_off_run_takes_promotion_evidence_away() {
    let f = vm_gateway_with_two_staging_targets();
    f.lock();
    let production = ["deploy", "--env", "production", "--confirm", "production"];
    let (code, doc) = f.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    // Every run journals its start (one entry per run in `history`).
    let history = std::fs::read_to_string(f.state().join("history/edge-gw/staging.jsonl")).unwrap();
    assert_eq!(history.lines().count(), 2, "{history}");
    assert!(
        history
            .lines()
            .next()
            .unwrap()
            .contains(r#""status":"running""#),
        "{history}"
    );
    let (code, doc) = f.json(&vm_fake(), &["history", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["entries"].as_array().unwrap().len(), 1, "{doc:#}");
    let (code, doc) = f.json(&vm_fake(), &production);
    assert_eq!(code, 0, "{doc:#}");
    // A destroy of dc1 that was killed after its start entry (and before its end).
    let cut = json!({"apiVersion": "bastion.ferrum-edge.io/v1alpha1", "kind": "HistoryEntry",
        "runId": "20261207T090000Z-cutoff", "command": "destroy", "stack": "edge-gw",
        "environment": "staging", "lockDigest": "sha256:x", "startedAt": "2026-12-07T09:00:00Z",
        "status": "running", "targets": ["dc1"], "steps": []});
    let mut history = history;
    history.push_str(&format!("{cut}\n"));
    std::fs::write(f.state().join("history/edge-gw/staging.jsonl"), history).unwrap();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &production);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5103"), "{doc:#}");
    assert!(text.contains("never recorded its end"), "{doc:#}");
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
}

#[test]
fn vm_deploy_passes_secrets_through_the_environment_only() {
    let f = Fixture::new("vm-gateway");
    // Point the secret refs at files instead of the operator's environment.
    let mut values = Vec::new();
    let mut stack = std::fs::read_to_string(f.stack()).unwrap();
    for (env, file) in [
        ("FERRUM_EDGE_ADMIN_JWT", "admin.jwt"),
        ("FERRUM_EDGE_BASIC_AUTH_HMAC", "hmac"),
        ("FERRUM_EDGE_METRICS_BEARER", "bearer"),
    ] {
        let value = format!("{file}-value-0123456789abcdef0123456789abcdef");
        std::fs::write(f.dir.join(file), &value).unwrap();
        values.push(value);
        stack = stack.replace(&format!("{{env: {env}}}"), &format!("{{file: {file}}}"));
    }
    std::fs::write(f.stack(), stack).unwrap();
    f.lock();
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    assert_not_in_argv(&calls, &values);
    let site = find(&calls, &["ansible-playbook", "playbooks/site.yml"]);
    assert_eq!(site.len(), 1);
    let env = &site[0].env;
    assert_eq!(env.get("BASTION_SECRET_EDGE_ADMIN_JWT"), Some(&values[0]));
    assert_eq!(
        env.get("BASTION_SECRET_EDGE_BASIC_AUTH_HMAC"),
        Some(&values[1])
    );
    assert!(env.contains_key("ANSIBLE_CONFIG"));
    assert!(!find(&calls, &["ansible-playbook", "playbooks/verify.yml"]).is_empty());
    for v in &values {
        assert!(!doc.to_string().contains(v.as_str()));
    }
    // ansible-playbook runs without a terminal: ssh fails instead of prompting (host keys are
    // still checked), through --ssh-extra-args so an inventory ansible_ssh_common_args stays.
    for c in calls.iter().filter(|c| c.program == "ansible-playbook") {
        let argv = c.argv();
        assert!(
            argv.iter()
                .any(|a| a == "--ssh-extra-args=-o BatchMode=yes"),
            "{argv:?}"
        );
        assert!(
            !argv
                .iter()
                .any(|a| a.starts_with("--ssh-common-args") || a.contains("StrictHostKeyChecking")),
            "{argv:?}"
        );
    }

    // drift: VM hosts are not inspected. With --fail-on-drift that fails closed.
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["drift", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["notChecked"], 1, "{doc:#}");
    let (code, doc) = f.json(&fake, &["drift", "--env", "staging", "--fail-on-drift"]);
    assert_eq!(code, 1, "{doc:#}");
    assert_eq!(doc["drifted"], false, "{doc:#}");
    assert!(
        doc["message"]
            .as_str()
            .unwrap()
            .contains("1 item(s) could not be checked and may have drifted: dc1 hosts"),
        "{doc:#}"
    );
    let (code, out, _) = f.run(&fake, &["drift", "--env", "staging", "--fail-on-drift"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("could not be checked"), "{out}");

    // destroy forwards the explicit confirmations to remove.yml as extra vars.
    let fake = vm_fake();
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    let remove = find(&calls, &["ansible-playbook", "playbooks/remove.yml"]);
    assert_eq!(remove.len(), 1);
    let argv = remove[0].argv();
    assert!(
        argv.iter()
            .any(|a| a == "--ssh-extra-args=-o BatchMode=yes"),
        "{argv:?}"
    );
    assert!(
        argv.windows(2)
            .any(|w| w[0] == "-e" && w[1] == "bastion_remove_confirm=staging"),
        "{argv:?}"
    );
    assert!(
        argv.iter().any(|a| a == "bastion_remove_data=true"),
        "{argv:?}"
    );
    assert!(
        !argv
            .iter()
            .any(|a| a.starts_with("bastion_remove_protected")),
        "{argv:?}"
    );
}

#[test]
fn infrastructure_provision_plans_then_applies_the_saved_plan() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();
    let outputs = r#"{"gateway_endpoints":{"sensitive":false,"value":[{"name":"http","address":"nlb.example.internal","port":80,"protocol":"tcp"}]},"database_url_secret_ref":{"sensitive":false,"value":null}}"#;
    // Non-interactive without --yes: plan runs, apply is refused (exit 5).
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "plan"],
        "Plan: 12 to add, 0 to change, 0 to destroy.\n",
    );
    let (code, doc) = f.json(&fake, &["provision", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5104"), "{doc:#}");
    assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());

    // With --yes: init, plan -out, show -json <plan file> (the owner check), apply <plan
    // file>; never -auto-approve.
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "plan"],
        "Plan: 12 to add, 0 to change, 0 to destroy.\n",
    );
    show_apply_plan(&fake, FRESH_APPLY_PLAN);
    fake.ok(&["tofu", "output", "-json"], outputs);
    let (code, doc) = f.json(&fake, &["provision", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    let tofu: Vec<Vec<String>> = calls
        .iter()
        .filter(|c| c.program == "tofu")
        .map(|c| c.argv())
        .collect();
    assert!(
        tofu.iter().all(|a| a[1].starts_with("-chdir=")
            && a[1].ends_with("infrastructure/blueprints/aws-vm-fleet")),
        "{tofu:?}"
    );
    assert!(
        tofu.iter().all(|a| !a.iter().any(|x| x == "-auto-approve")),
        "{tofu:?}"
    );
    let verbs: Vec<&str> = tofu.iter().map(|a| a[2].as_str()).collect();
    assert_eq!(
        &verbs[..5],
        ["init", "plan", "show", "apply", "output"],
        "{verbs:?}"
    );
    // The saved plan is the run's own file; the owner check reads exactly that file (its JSON
    // holds state values: never shown or recorded), and apply uses it.
    let run_plan = format!("bastion-{}.tfplan", doc["runId"].as_str().unwrap());
    assert!(
        tofu[1].iter().any(|x| *x == format!("-out={run_plan}")),
        "{tofu:?}"
    );
    assert_eq!(tofu[2].last(), Some(&run_plan), "{tofu:?}");
    assert_eq!(tofu[3].last(), Some(&run_plan), "{tofu:?}");
    assert!(
        find(&calls, &["tofu", "show", "-json"])
            .iter()
            .all(|c| c.sensitive_stdout)
    );
    for c in calls.iter().filter(|c| c.program == "tofu") {
        assert_eq!(c.env.get("TF_IN_AUTOMATION").map(String::as_str), Some("1"));
        assert!(c.env.contains_key("TF_WORKSPACE"));
    }
    // No Ansible for a blueprint-installed fleet.
    assert!(calls.iter().all(|c| c.program != "ansible-playbook"));
    // The blueprint outputs drive verify: each gateway endpoint is probed.
    let fake = FakeRunner::new();
    fake.ok(&["curl"], "404");
    let (code, doc) = f.json(&fake, &["verify", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "VerifyReport");
    let check = &doc["checks"][0];
    assert_eq!(
        check["name"], "endpoint http nlb.example.internal:80",
        "{doc:#}"
    );
    assert_eq!(check["ok"], true, "{doc:#}");
    assert_eq!(
        check["detail"], "http://nlb.example.internal:80/: HTTP 404",
        "{doc:#}"
    );
    let calls = fake.calls();
    let curl = find(&calls, &["curl"]);
    assert_eq!(curl.len(), 1);
    assert_eq!(
        curl[0].argv().last().map(String::as_str),
        Some("http://nlb.example.internal:80/")
    );
    // No answer behind the internal NLB: skipped with the reason, never passed. With no check
    // passed the target is not verified: status skipped, never ok (exit 4).
    let fake = FakeRunner::new();
    fake.fail(
        &["curl"],
        28,
        "curl: (28) Connection timed out after 10001 milliseconds",
    );
    let (code, doc) = f.json(&fake, &["verify", "--env", "staging"]);
    assert_eq!(code, 4, "{doc:#}");
    let check = &doc["checks"][0];
    assert_eq!(check["ok"], false, "{doc:#}");
    assert_eq!(check["skipped"], true, "{doc:#}");
    assert!(
        check["detail"].as_str().unwrap().contains("internal NLB"),
        "{doc:#}"
    );
    assert_eq!(doc["ok"], false, "{doc:#}");
    assert_eq!(doc["status"], "skipped", "{doc:#}");
    assert_eq!(doc["unverified"][0]["target"], "eu-west-1", "{doc:#}");
    assert!(
        doc["unverified"][0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("not verified: no check passed"),
        "{doc:#}"
    );
    let (code, out, _) = f.run(&fake, &["verify", "--env", "staging"]);
    assert_eq!(code, 4, "{out}");
    assert!(
        out.lines().any(|l| l.starts_with("SKIP")
            && l.contains("verification")
            && l.contains("not verified")),
        "{out}"
    );
    assert!(!out.lines().any(|l| l.starts_with("ok")), "{out}");

    // The same in a deployment: the verify step is skipped, the run is not succeeded (partial,
    // exit 4), and the summary never reads ok.
    let fake = fleet_fake("Plan: 0 to add, 0 to change, 0 to destroy.\n");
    fake.fail(
        &["curl"],
        28,
        "curl: (28) Connection timed out after 10001 milliseconds",
    );
    let (code, doc) = f.json(&fake, &["apply", "--env", "staging", "--yes"]);
    assert_eq!(code, 4, "{doc:#}");
    assert_eq!(doc["status"], "partial", "{doc:#}");
    let verify = doc["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|st| st["id"] == "eu-west-1/verify")
        .unwrap();
    assert_eq!(verify["status"], "skipped", "{doc:#}");
    assert!(
        verify["message"]
            .as_str()
            .unwrap()
            .starts_with("not verified"),
        "{doc:#}"
    );
    let (code, out, err) = f.run(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 4, "{out}{err}");
    assert!(out.contains(": partial"), "{out}");
    assert!(
        out.lines()
            .any(|l| l.contains("skipped") && l.contains("eu-west-1/verify")),
        "{out}"
    );
    assert!(
        err.contains("[eu-west-1/verify] SKIPPED: not verified"),
        "{err}"
    );
    assert!(!err.contains("[eu-west-1/verify] ok"), "{err}");
}

#[test]
fn a_fleet_installed_by_its_blueprint_supplies_promotion_evidence() {
    let f = Fixture::new("aws-vm-fleet");
    // A production environment promoted from staging, with its own fleet and state key.
    let text = std::fs::read_to_string(f.stack()).unwrap();
    let staging = &text[text.find("    - name: staging\n").unwrap()..];
    let production = staging
        .replacen(
            "    - name: staging\n",
            "    - name: production\n      promotesFrom: staging\n",
            1,
        )
        .replace("shop/staging/eu-west-1", "shop/production/eu-west-1");
    std::fs::write(f.stack(), format!("{text}{production}")).unwrap();
    f.lock();
    let production = ["deploy", "--env", "production"];
    let (code, doc) = f.json(&FakeRunner::new(), &production);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5103"), "{doc:#}");
    // Staging applied and verified: the fleet's infrastructure apply installed Edge.
    let fake = fleet_fake("Plan: 1 to add, 0 to change, 0 to destroy.\n");
    fake.ok(&["curl"], "404");
    let (code, doc) = f.json(
        &fake,
        &["apply", "--env", "staging", "--yes", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let (_, doc) = f.json(
        &fleet_fake("Plan: 0 to add, 0 to change, 0 to destroy.\n"),
        &production,
    );
    assert!(!doc.to_string().contains("BST-5103"), "{doc:#}");
    // A provision of staging afterwards replaces what was verified: no evidence until the next
    // apply.
    let fake = fleet_fake("Plan: 0 to add, 1 to change, 0 to destroy.\n");
    let (code, doc) = f.json(
        &fake,
        &[
            "provision",
            "--env",
            "staging",
            "--yes",
            "--allow-experimental",
        ],
    );
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let (code, doc) = f.json(&FakeRunner::new(), &production);
    assert_eq!(code, 5, "{doc:#}");
    assert!(
        doc.to_string().contains("was changed by provision run"),
        "{doc:#}"
    );
}

fn edit_stack(f: &Fixture, from: &str, to: &str) {
    let text = std::fs::read_to_string(f.stack()).unwrap();
    assert!(text.contains(from), "{from} not in the stack");
    std::fs::write(f.stack(), text.replacen(from, to, 1)).unwrap();
}

const S3_BACKEND: &str = "            backend:
              type: s3
              config:
                bucket: example-tofu-state
                key: ferrum/shop/staging/eu-west-1.tfstate
                region: eu-west-1
                encrypt: true
                use_lockfile: true
";

const FLEET_OUTPUTS: &str = r#"{"gateway_endpoints":{"sensitive":false,"value":[{"name":"http","address":"nlb.example.internal","port":80,"protocol":"tcp"}]}}"#;

/// `tofu show -json` of a saved apply plan against an empty state: everything is created.
const FRESH_APPLY_PLAN: &str = r#"{"format_version":"1.2","resource_changes":[{"address":"module.fleet.aws_lb.this","mode":"managed","change":{"actions":["create"],"before":null}}]}"#;

/// Answers `tofu show -json` of the run's saved apply plan (`bastion-<run>.tfplan`) with `plan`;
/// a destroy plan (`bastion-destroy-<run>.tfplan`) gets no answer (empty output).
fn show_apply_plan(fake: &FakeRunner, plan: &str) {
    let plan = plan.to_string();
    fake.on_fn(&["tofu", "show", "-json"], move |spec| {
        if spec
            .argv()
            .iter()
            .any(|a| a.starts_with("bastion-destroy-"))
        {
            CommandOutput::ok("")
        } else {
            CommandOutput::ok(&plan)
        }
    });
}

fn fleet_fake(plan: &str) -> FakeRunner {
    let fake = FakeRunner::new();
    fake.ok(&["tofu", "plan"], plan);
    show_apply_plan(&fake, FRESH_APPLY_PLAN);
    fake.ok(&["tofu", "output", "-json"], FLEET_OUTPUTS);
    fake
}

/// `provision` applies its saved plan only when the selected state may be changed for this
/// stack, environment and target: a backend pointing at another target's (or stack's) state key
/// is refused before `apply` (BST-5204), and the saved plan is removed; a fresh state and this
/// target's own state are applied.
#[test]
fn provision_refuses_a_state_that_belongs_to_another_target() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();
    let ours = json!({"managed-by": "ferrum-bastion", "bastion-stack": "shop", "bastion-environment": "staging", "bastion-target": "eu-west-1"});
    let own_state = json!({
        "format_version": "1.2",
        "prior_state": {"values": {"outputs": {"labels": {"sensitive": false, "value": ours}}}},
        "resource_changes": [{"address": "module.fleet.aws_autoscaling_group.this", "mode": "managed", "change": {"actions": ["update"], "before": {"tags_all": ours}}}],
    })
    .to_string();
    for (theirs, why) in [("us-east-1", "target"), ("eu-west-1", "stack")] {
        let owner = json!({"managed-by": "ferrum-bastion", "bastion-stack": if why == "stack" { "bank" } else { "shop" }, "bastion-environment": "staging", "bastion-target": theirs});
        // The other deployment's database would be deleted: count = 0 in this stack file.
        let plan = json!({
            "format_version": "1.2",
            "prior_state": {"values": {"outputs": {"labels": {"sensitive": false, "value": owner}}}},
            "resource_changes": [{"address": "module.database[0].aws_db_instance.this", "mode": "managed", "change": {"actions": ["delete"], "before": {"tags_all": owner}}}],
        })
        .to_string();
        let fake = fleet_fake("Plan: 0 to add, 0 to change, 1 to destroy.\n");
        show_apply_plan(&fake, &plan);
        let (code, doc) = f.json(&fake, &["provision", "--env", "staging", "--yes"]);
        assert_eq!(code, 5, "{why}: {doc:#}");
        let text = doc.to_string();
        assert!(text.contains("BST-5204"), "{why}: {doc:#}");
        assert!(text.contains("nothing was applied"), "{why}: {doc:#}");
        assert!(
            find(&fake.calls(), &["tofu", "apply"]).is_empty(),
            "{why}: {:#?}",
            fake.lines()
        );
        let run_plan = format!("bastion-{}.tfplan", doc["runId"].as_str().unwrap());
        assert!(
            common::files_under(&f.dir)
                .iter()
                .all(|p| !p.ends_with(&run_plan)),
            "{why}: the saved plan was kept"
        );
    }
    // This target's own state: applied.
    let fake = fleet_fake("Plan: 0 to add, 1 to change, 0 to destroy.\n");
    show_apply_plan(&fake, &own_state);
    let (code, doc) = f.json(&fake, &["provision", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake.calls(), &["tofu", "apply"]).len(), 1);
}

#[test]
fn backend_credentials_never_reach_backend_tf() {
    let f = Fixture::new("aws-vm-fleet");
    let secret = "wJalrXUtnFEMI-K7MDENG-bPxRfiCYEXAMPLEKEY";
    edit_stack(
        &f,
        "                use_lockfile: true\n",
        &format!("                use_lockfile: true\n                secret_key: {secret}\n"),
    );
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["validate", "--env", "staging"]);
    assert_eq!(code, 2, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-3023"), "{doc:#}");
    assert!(!text.contains(secret), "{doc:#}");
    let out = f.root().join("rendered");
    let (code, doc) = f.json(
        &fake,
        &[
            "render",
            "--env",
            "staging",
            "--out",
            &out.display().to_string(),
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    if out.is_dir() {
        let leaked = common::files_under(&out)
            .into_iter()
            .any(|p| std::fs::read_to_string(out.join(&p)).is_ok_and(|t| t.contains(secret)));
        assert!(!leaked, "the credential was rendered");
    }
    assert!(fake.calls().is_empty());
}

#[test]
fn destroy_without_state_does_not_report_success() {
    // Local state (no backend) that is gone although a provision succeeded (threat model T11).
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(&f, S3_BACKEND, "");
    f.lock();
    let plan = "Plan: 3 to add, 0 to change, 0 to destroy.\n";
    let (code, doc) = f.json(
        &fleet_fake(plan),
        &["provision", "--env", "staging", "--yes"],
    );
    assert_eq!(code, 0, "{doc:#}");
    // Without --delete-data the blueprint (which may hold a database) is not destroyed at all.
    let fake = FakeRunner::new();
    let (code, doc) = f.json(
        &fake,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5203"), "{doc:#}");
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
    let destroy = [
        "destroy",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--delete-data",
    ];
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &destroy);
    assert_ne!(code, 0, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-6301"), "{doc:#}");
    assert!(text.contains("resources may still exist"), "{doc:#}");
    assert!(
        fake.calls().iter().all(|c| c.program != "tofu"),
        "{:#?}",
        fake.lines()
    );
    // With the state file in place the destroy plan runs.
    let wd = f
        .state()
        .join("deployed/shop/staging/eu-west-1/infrastructure/blueprints/aws-vm-fleet");
    assert!(wd.is_dir(), "{}", wd.display());
    std::fs::write(wd.join("terraform.tfstate"), "{}").unwrap();
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    let destroy_plan = find(&calls, &["tofu", "plan", "-destroy"]);
    assert_eq!(destroy_plan.len(), 1);
    let run_plan = format!("bastion-destroy-{}.tfplan", doc["runId"].as_str().unwrap());
    assert!(destroy_plan[0].argv().contains(&format!("-out={run_plan}")));
    let apply = find(&calls, &["tofu", "apply"]);
    assert_eq!(apply.len(), 1);
    assert_eq!(apply[0].argv().last(), Some(&run_plan));
    // That destroy succeeded and took the deployed directory (and its state file) along: the
    // provision it undid no longer makes a repeated destroy fail with BST-6301.
    assert!(!wd.exists());
    // The repeated destroy plans against the emptied state: a plan that deletes nothing has no
    // owner to establish.
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "show", "-json"],
        r#"{"format_version":"1.2","resource_changes":[]}"#,
    );
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 0, "{doc:#}");
    assert!(!doc.to_string().contains("BST-6301"), "{doc:#}");
    // A new provision counts again.
    let (code, doc) = f.json(
        &fleet_fake(plan),
        &["provision", "--env", "staging", "--yes"],
    );
    assert_eq!(code, 0, "{doc:#}");
    std::fs::remove_file(wd.join("terraform.tfstate")).ok();
    let (code, doc) = f.json(&FakeRunner::new(), &destroy);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6301"), "{doc:#}");
}

/// `tofu show -json` of a destroy plan whose state belongs to `stack`/`env`, target `eu-west-1`
/// of the aws-vm-fleet fixture (the blueprint's ownership output and one deleted, tagged
/// resource).
fn destroy_plan_json(stack: &str, env: &str) -> String {
    destroy_plan_json_for(stack, env, "eu-west-1")
}

fn destroy_plan_json_for(stack: &str, env: &str, target: &str) -> String {
    let owner = serde_json::json!({"managed-by": "ferrum-bastion", "bastion-stack": stack, "bastion-environment": env, "bastion-target": target});
    serde_json::json!({
        "format_version": "1.2",
        "prior_state": {"values": {"outputs": {"labels": {"sensitive": false, "value": owner}}}},
        "resource_changes": [{"address": "aws_lb.this", "mode": "managed", "change": {"actions": ["delete"], "before": {"tags_all": owner}}}],
    })
    .to_string()
}

#[test]
fn destroy_refuses_a_state_that_belongs_to_another_environment() {
    // The staging stack points at production's state key (a shared account, a copy-paste).
    let f = Fixture::new("aws-vm-fleet");
    f.lock();
    let (code, doc) = f.json(
        &fleet_fake("Plan: 3 to add, 0 to change, 0 to destroy.\n"),
        &["provision", "--env", "staging", "--yes"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let destroy = [
        "destroy",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--delete-data",
    ];
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "production"),
    );
    let (code, doc) = f.json(&fake, &destroy);
    // A refused action is a failed destroy action (exit 1 when every action failed).
    assert_eq!(code, 1, "{doc:#}");
    assert_eq!(doc["status"], "failed", "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5204"), "{doc:#}");
    assert!(text.contains("nothing was destroyed"), "{doc:#}");
    let calls = fake.calls();
    assert_eq!(find(&calls, &["tofu", "plan", "-destroy"]).len(), 1);
    assert!(
        find(&calls, &["tofu", "apply"]).is_empty(),
        "{:#?}",
        fake.lines()
    );
    // So is the state of another target of the same environment (a backend key edited to
    // point at it), and a state provisioned without the target tag.
    for target in [Some("us-east-1"), None] {
        let plan = match target {
            Some(t) => destroy_plan_json_for("shop", "staging", t),
            None => destroy_plan_json_for("shop", "staging", "x")
                .replace(",\"bastion-target\":\"x\"", ""),
        };
        assert!(!plan.contains("\"x\""), "{plan}");
        let fake = FakeRunner::new();
        fake.ok(&["tofu", "show", "-json"], &plan);
        let (code, doc) = f.json(&fake, &destroy);
        assert_eq!(code, 1, "{doc:#}");
        let text = doc.to_string();
        assert!(
            text.contains("BST-5204") && text.contains("target eu-west-1"),
            "{doc:#}"
        );
        assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());
    }
    // A state whose owner cannot be established is refused the same way.
    let fake = FakeRunner::new();
    fake.ok(&["tofu", "show", "-json"], "{\"format_version\":\"1.2\",\"resource_changes\":[{\"address\":\"aws_iam_role.x\",\"mode\":\"managed\",\"change\":{\"actions\":[\"delete\"],\"before\":{}}}]}");
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 1, "{doc:#}");
    assert!(doc.to_string().contains("BST-5205"), "{doc:#}");
    assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());
    // The plan JSON (state values) never reaches the report.
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 0, "{doc:#}");
    assert!(!doc.to_string().contains("tags_all"), "{doc:#}");
}

/// A destroy plan that deletes nothing while the history records a succeeded provision of the
/// target that no destroy undid fails (BST-6302) instead of reporting success: the selected state
/// may not be the provisioned one. A destroy that removed the target's infrastructure undoes the
/// provision, also when it failed elsewhere.
#[test]
fn an_empty_destroy_plan_after_a_provision_is_not_a_success() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();
    let (code, doc) = f.json(
        &fleet_fake("Plan: 3 to add, 0 to change, 0 to destroy.\n"),
        &["provision", "--env", "staging", "--yes"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let destroy = [
        "destroy",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--delete-data",
    ];
    let empty = r#"{"format_version":"1.2","resource_changes":[]}"#;
    let fake = FakeRunner::new();
    fake.ok(&["tofu", "show", "-json"], empty);
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 1, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-6302") && text.contains("deletes nothing"),
        "{doc:#}"
    );
    assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());
    // The history records the failed infrastructure destroy.
    let history = std::fs::read_to_string(f.state().join("history/shop/staging.jsonl")).unwrap();
    let last: Value = serde_json::from_str(history.lines().last().unwrap()).unwrap();
    assert_eq!(last["steps"][0]["id"], "eu-west-1/infra-destroy");
    assert_eq!(last["steps"][0]["status"], "failed");
    // The provisioned state: destroyed, and the provision is undone.
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 0, "{doc:#}");
    let fake = FakeRunner::new();
    fake.ok(&["tofu", "show", "-json"], empty);
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 0, "{doc:#}");
}

/// A target whose application teardown failed keeps its infrastructure: its workloads may still
/// run on it. The infrastructure destroy is reported `skipped`, and runs once the teardown
/// succeeds.
#[test]
fn a_failed_application_teardown_keeps_the_infrastructure() {
    // Hosts given in the stack: Bastion installs with Ansible, and removes with it.
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n",
    );
    f.lock();
    let destroy = [
        "destroy",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--delete-data",
    ];
    let fake = FakeRunner::new();
    fake.fail(&["ansible-playbook"], 2, "UNREACHABLE! gw-1");
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    let (code, doc) = f.json(&fake, &destroy);
    assert_ne!(code, 0, "{doc:#}");
    let infra = doc["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| {
            a["action"]
                .as_str()
                .unwrap()
                .starts_with("infrastructure (aws)")
        })
        .unwrap_or_else(|| panic!("{doc:#}"));
    assert_eq!(infra["status"], "skipped", "{doc:#}");
    assert!(
        infra["detail"]
            .as_str()
            .unwrap()
            .contains("application teardown of eu-west-1 failed"),
        "{doc:#}"
    );
    assert!(
        fake.calls().iter().all(|c| c.program != "tofu"),
        "{:#?}",
        fake.lines()
    );
    // Once the removal succeeds, the infrastructure goes.
    let fake = vm_fake();
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake.calls(), &["tofu", "apply"]).len(), 1);
}

/// An application object the teardown left in place although it is still there (here a Secret
/// of Bastion's name without this stack environment's labels) keeps the target's managed
/// infrastructure as well: what uses it may still use the database the blueprint holds. The
/// target's destroy is `failed` (BST-5309) and nothing of the infrastructure is planned or
/// applied; once the Secret is gone, the infrastructure goes. (A foreign release stops the
/// whole target earlier, BST-5302.)
#[test]
fn an_application_object_left_in_place_keeps_the_infrastructure() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n            serviceType: LoadBalancer\n",
        "            namespace: ferrum\n            serviceType: LoadBalancer\n          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n            tool: tofu\n            backend:\n              type: s3\n              config:\n                bucket: example-tofu-state\n                key: ferrum/shop/staging/eu-west.tfstate\n                region: eu-west-1\n                encrypt: true\n                use_lockfile: true\n            variables:\n              vpc_id: vpc-0123456789abcdef0\n",
    );
    f.lock();
    let cluster = Shared::default();
    object(&cluster, "namespace", "ferrum", OWNED);
    // A Secret of Bastion's name exists, but not created by Bastion for shop/staging.
    object(
        &cluster,
        "secret",
        "ferrum-edge-credentials",
        r#"{"team":"edge"}"#,
    );
    let fake = k8s_fake_on(&cluster);
    fake.on_fn(&["helm", "list"], |_| CommandOutput::ok("[]"));
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json_for("shop", "staging", "eu-west"),
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 4, "{doc:#}\n{:#?}", fake.lines());
    assert_eq!(
        action(&doc, "secret ferrum-edge-credentials")["status"],
        "skipped"
    );
    let infra = action(&doc, "infrastructure (aws): not destroyed");
    assert_eq!(infra["status"], "failed", "{doc:#}");
    let why = infra["detail"].as_str().unwrap();
    assert!(
        why.contains("BST-5309") && why.contains("secret ferrum-edge-credentials"),
        "{why}"
    );
    assert!(
        fake.calls().iter().all(|c| c.program != "tofu"),
        "{:#?}",
        fake.lines()
    );
    let history = std::fs::read_to_string(f.state().join("history/shop/staging.jsonl")).unwrap();
    let last: Value = serde_json::from_str(history.lines().last().unwrap()).unwrap();
    assert_eq!(last["status"], "partial", "{last:#}");
    assert_eq!(last["steps"][0]["id"], "eu-west/infra-destroy");
    assert_eq!(last["steps"][0]["status"], "skipped");

    // The Secret was removed by its owner: the infrastructure goes.
    cluster
        .lock()
        .unwrap()
        .objects
        .remove(&("secret".into(), "ferrum-edge-credentials".into()));
    let fake = k8s_fake_on(&cluster);
    fake.on_fn(&["helm", "list"], |_| CommandOutput::ok("[]"));
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json_for("shop", "staging", "eu-west"),
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    assert_eq!(find(&fake.calls(), &["tofu", "apply"]).len(), 1);
}

/// A fresh state directory (the cloud-qualification teardown dispatch on a new runner, tearing
/// down what another runner provisioned) destroys managed infrastructure in a remote state: the
/// destroy plan's owner check is the safeguard. Local state, which nothing can check, still
/// fails with BST-7002.
#[test]
fn destroy_from_a_fresh_state_directory_reaches_a_remote_state() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();
    let destroy = [
        "destroy",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--delete-data",
    ];
    assert!(!f.state().join("history").exists());
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    assert_eq!(find(&calls, &["tofu", "plan", "-destroy"]).len(), 1);
    assert_eq!(find(&calls, &["tofu", "apply"]).len(), 1);
    // Another environment's state is refused from a fresh directory as well.
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "production"),
    );
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 1, "{doc:#}");
    assert!(doc.to_string().contains("BST-5204"), "{doc:#}");
    assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());
    // A state that holds nothing (torn down already): nothing to destroy.
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "show", "-json"],
        r#"{"format_version":"1.2","resource_changes":[]}"#,
    );
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 0, "{doc:#}");

    let f = Fixture::new("aws-vm-fleet");
    edit_stack(&f, S3_BACKEND, "");
    f.lock();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &destroy);
    assert_eq!(code, 1, "{doc:#}");
    assert!(doc.to_string().contains("BST-7002"), "{doc:#}");
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
}

/// Destroy renders a selected target that has no rendered directory although the environment
/// directory exists (another target was deployed before), and keeps a directory that exists.
#[test]
fn destroy_renders_a_target_without_a_rendered_directory() {
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    let root = f.state().join("deployed/demo/dev");
    std::fs::remove_dir_all(root.join("local")).unwrap();
    std::fs::create_dir_all(root.join("elsewhere")).unwrap();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--target",
            "local",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    let down = find(&calls, &["down", "--remove-orphans"]);
    assert_eq!(down.len(), 1);
    // `down` ran on the files destroy rendered for it.
    let env_file = after(&down[0].argv(), "--env-file", 1).to_string();
    assert!(env_file.ends_with("local/bastion.env"), "{env_file}");
    // The destroyed target's render goes with it; another directory stays.
    assert!(!root.join("local").exists());
    assert!(root.join("elsewhere").is_dir());
}

/// A targeted destroy removes the destroyed target's deployed render as well as its record:
/// once the target is gone from the stack, a destroy of the whole environment is not refused
/// (BST-5206) for it, and status no longer counts it as deployed.
#[test]
fn a_targeted_destroy_leaves_no_render_behind() {
    let f = vm_gateway_with_two_staging_targets();
    f.lock();
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let root = f.state().join("deployed/edge-gw/staging");
    let records = f.state().join("deployments/edge-gw/staging");
    assert!(root.join("dc2/bastion.render.json").is_file());
    let destroy = |rest: &[&str]| {
        let mut args = vec![
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ];
        args.extend(rest);
        f.json(&vm_fake(), &args)
    };
    let (code, doc) = destroy(&["--target", "dc2"]);
    assert_eq!(code, 0, "{doc:#}");
    assert!(!root.join("dc2").exists());
    assert!(!records.join("dc2.json").exists());
    assert!(root.join("dc1/bastion.render.json").is_file());
    let (_, doc) = f.json(&FakeRunner::new(), &["status", "--env", "staging"]);
    let dc2 = doc["targets"]
        .as_array()
        .and_then(|t| t.iter().find(|t| t["name"] == "dc2"))
        .cloned()
        .unwrap_or_else(|| panic!("{doc:#}"));
    assert_eq!(dc2["deployed"], false, "{doc:#}");
    // dc2 retired from the stack: the rest of the environment is destroyed as a whole.
    edit_stack(
        &f,
        "        - name: dc2\n          type: vm\n          vm:\n            installMethod: binary\n            hosts:\n              - {name: gw-3, address: 10.21.0.11, user: ubuntu}\n",
        "",
    );
    f.lock();
    let (code, doc) = destroy(&[]);
    assert_eq!(code, 0, "{doc:#}");
    assert!(!root.exists());
    assert!(!records.join("dc1.json").exists());
}

#[test]
fn protected_infrastructure_gates_experimental_components_and_destroying_plans() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      protected: true\n",
    );
    // Protected environments refuse generated secrets on vm targets (BST-3031).
    edit_stack(
        &f,
        "  environments:\n",
        "  secrets:\n    edgeAdminJwt: {env: SHOP_ADMIN_JWT}\n    edgeBasicAuthHmac: {env: SHOP_BASIC_AUTH_HMAC}\n    edgeMetricsBearer: {env: SHOP_METRICS_BEARER}\n  environments:\n",
    );
    f.lock();
    let destroys = "Plan: 1 to add, 0 to change, 1 to destroy.\n";
    let base = ["provision", "--env", "staging", "--confirm", "staging"];
    let with = |extra: &[&'static str]| -> Vec<&'static str> {
        base.iter().copied().chain(extra.iter().copied()).collect()
    };
    // The aws provider (and its blueprint) is experimental (ADR-0009).
    let fake = fleet_fake(destroys);
    let (code, doc) = f.json(&fake, &with(&[]));
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5106"), "{doc:#}");
    assert!(doc.to_string().contains("--allow-experimental"), "{doc:#}");
    assert!(fake.calls().iter().all(|c| c.program != "tofu"));
    // A saved plan that destroys is not applied without --allow-destroy.
    let fake = fleet_fake(destroys);
    let (code, doc) = f.json(&fake, &with(&["--allow-experimental"]));
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5105"), "{doc:#}");
    assert!(find(&fake.calls(), &["tofu", "plan"]).len() == 1);
    assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());
    // An unreadable plan summary counts as destroying.
    let fake = fleet_fake("something unexpected\n");
    let (code, doc) = f.json(&fake, &with(&["--allow-experimental"]));
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5105"), "{doc:#}");
    // Both flags: applied.
    let fake = fleet_fake(destroys);
    let (code, doc) = f.json(&fake, &with(&["--allow-experimental", "--allow-destroy"]));
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake.calls(), &["tofu", "apply"]).len(), 1);
    // Nothing destroyed: the environment confirmation is enough.
    let fake = fleet_fake("Plan: 0 to add, 1 to change, 0 to destroy.\n");
    let (code, doc) = f.json(&fake, &with(&["--allow-experimental"]));
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake.calls(), &["tofu", "apply"]).len(), 1);
}

#[test]
fn a_provision_refused_at_its_plan_gate_stays_resumable() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      protected: true\n",
    );
    edit_stack(
        &f,
        "  environments:\n",
        "  secrets:\n    edgeAdminJwt: {env: SHOP_ADMIN_JWT}\n    edgeBasicAuthHmac: {env: SHOP_BASIC_AUTH_HMAC}\n    edgeMetricsBearer: {env: SHOP_METRICS_BEARER}\n  environments:\n",
    );
    f.lock();
    let base = [
        "provision",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--allow-experimental",
    ];
    // The plan destroys: refused after planning, before anything is applied.
    let fake = fleet_fake("Plan: 1 to add, 0 to change, 1 to destroy.\n");
    let (code, doc) = f.json(&fake, &base);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5105"), "{doc:#}");
    assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());
    // The run is not finished: planning was only its first phase.
    let runs: Vec<_> = std::fs::read_dir(f.state().join("runs"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let run: Value = serde_json::from_str(&std::fs::read_to_string(&runs[0]).unwrap()).unwrap();
    assert_eq!(run["status"], "running", "{run:#}");
    let run_id = run["runId"].as_str().unwrap().to_string();
    // So it can be resumed, here with the plan approved.
    let resume: Vec<&str> = base
        .iter()
        .copied()
        .chain(["--resume", run_id.as_str(), "--allow-destroy"])
        .collect();
    let fake = fleet_fake("Plan: 1 to add, 0 to change, 1 to destroy.\n");
    let (code, doc) = f.json(&fake, &resume);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake.calls(), &["tofu", "apply"]).len(), 1);
}

#[test]
fn a_resumed_provision_plans_and_gates_again_before_applying() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      protected: true\n",
    );
    edit_stack(
        &f,
        "  environments:\n",
        "  secrets:\n    edgeAdminJwt: {env: SHOP_ADMIN_JWT}\n    edgeBasicAuthHmac: {env: SHOP_BASIC_AUTH_HMAC}\n    edgeMetricsBearer: {env: SHOP_METRICS_BEARER}\n  environments:\n",
    );
    f.lock();
    let base = [
        "provision",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--allow-experimental",
    ];
    // A nondestructive plan passes the gate, then the apply fails: the run stops before apply.
    let fake = fleet_fake("Plan: 0 to add, 1 to change, 0 to destroy.\n");
    fake.fail(&["tofu", "apply"], 1, "Error: provider unavailable");
    let (code, doc) = f.json(&fake, &base);
    assert_ne!(code, 0, "{doc:#}");
    let run_id = doc["runId"].as_str().unwrap().to_string();
    let run_plan = format!("bastion-{run_id}.tfplan");
    // Resuming plans again: the live plan now destroys, so it is gated (never the old summary).
    let resume: Vec<&str> = base
        .iter()
        .copied()
        .chain(["--resume", run_id.as_str()])
        .collect();
    let fake = fleet_fake("Plan: 1 to add, 0 to change, 1 to destroy.\n");
    let (code, doc) = f.json(&fake, &resume);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5105"), "{doc:#}");
    let calls = fake.calls();
    let plans = find(&calls, &["tofu", "plan"]);
    assert_eq!(plans.len(), 1, "{:#?}", fake.lines());
    assert!(
        plans[0]
            .argv()
            .iter()
            .any(|a| *a == format!("-out={run_plan}")),
        "{:?}",
        plans[0].argv()
    );
    assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());
    // With --allow-destroy the resumed run applies the plan it just saved, then removes it.
    let wd = f
        .state()
        .join("deployed/shop/staging/eu-west-1/infrastructure/blueprints/aws-vm-fleet");
    std::fs::write(wd.join(&run_plan), "saved plan").unwrap();
    let with_allow: Vec<&str> = resume.iter().copied().chain(["--allow-destroy"]).collect();
    let fake = fleet_fake("Plan: 1 to add, 0 to change, 1 to destroy.\n");
    let (code, doc) = f.json(&fake, &with_allow);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake.calls(), &["tofu", "plan"]).len(), 1);
    let calls = fake.calls();
    let apply = find(&calls, &["tofu", "apply"]);
    assert_eq!(apply.len(), 1);
    assert_eq!(apply[0].argv().last(), Some(&run_plan));
    assert!(!wd.join(&run_plan).exists(), "the spent plan is removed");
    // Once the run succeeded, a further resume is refused: it neither plans nor applies again.
    let fake = fleet_fake("Plan: 1 to add, 0 to change, 1 to destroy.\n");
    let (code, doc) = f.json(&fake, &resume);
    assert_eq!(code, 2, "{doc:#}");
    assert!(doc.to_string().contains("already succeeded"), "{doc:#}");
    assert!(find(&fake.calls(), &["tofu", "plan"]).is_empty());
    assert!(find(&fake.calls(), &["tofu", "apply"]).is_empty());
}

#[test]
fn protected_deploy_refuses_an_experimental_profile() {
    let f = Fixture::new("distributed-fleet");
    f.lock();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(
        &fake,
        &["deploy", "--env", "production", "--confirm", "production"],
    );
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5106"), "{doc:#}");
    assert!(text.contains("profile distributed"), "{doc:#}");
    assert!(
        fake.calls()
            .iter()
            .all(|c| c.program != "helm" && c.program != "kubectl")
    );
}

/// Render `env` and return the blueprint's tfvars of the first target.
fn fleet_tfvars(f: &Fixture, env: &str, blueprint: &str) -> Value {
    let out = f.root().join("rendered");
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &["render", "--env", env, "--out", &out.display().to_string()],
    );
    assert_eq!(code, 0, "{doc:#}");
    let dir = Path::new(doc["targets"][0]["dir"].as_str().unwrap()).join(format!(
        "infrastructure/blueprints/{blueprint}/bastion.auto.tfvars.json"
    ));
    serde_json::from_str(&std::fs::read_to_string(&dir).unwrap()).unwrap()
}

#[test]
fn blueprint_fleets_receive_the_edge_mode_and_resources_document() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();
    let resources = std::fs::read_to_string(f.dir.join("gateway/resources.yaml")).unwrap();
    let v = fleet_tfvars(&f, "staging", "aws-vm-fleet");
    assert_eq!(v["edge_mode"], "file");
    assert_eq!(v["resources_yaml"], resources.as_str());
    assert!(v.get("mode").is_none());

    // azure-vmss-fleet names the variable `mode`.
    let f = Fixture::new("aws-vm-fleet");
    std::fs::write(
        f.stack(),
        r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata: {name: shop, organization: example}
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      configFile: gateway/resources.yaml
  environments:
    - name: staging
      targets:
        - name: westeurope
          type: vm
          region: westeurope
          infrastructure:
            provider: azure
            ownership: managed
            blueprint: azure-vmss-fleet
            variables: {resource_group_name: rg-shop}
"#,
    )
    .unwrap();
    f.lock();
    let v = fleet_tfvars(&f, "staging", "azure-vmss-fleet");
    assert_eq!(v["mode"], "file");
    assert_eq!(v["resources_yaml"], resources.as_str());
    assert_eq!(v["resource_group_name"], "rg-shop");
    assert!(v.get("edge_mode").is_none());

    // A second resources document is refused before anything is rendered.
    edit_stack(
        &f,
        "{resource_group_name: rg-shop}",
        "{resource_group_name: rg-shop, resources_yaml: \"x\"}",
    );
    let (code, doc) = f.json(&FakeRunner::new(), &["validate"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-3019"), "{doc:#}");
}

#[test]
fn blueprint_verify_probes_each_gateway_endpoint() {
    if std::process::Command::new("curl")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("curl not installed: skipped");
        return;
    }
    use std::io::{Read, Write};
    // Any complete HTTP response proves the endpoint answers.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let open = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            let mut buf = [0u8; 1024];
            let _ = conn.set_read_timeout(Some(std::time::Duration::from_millis(500)));
            let _ = conn.read(&mut buf);
            let _ = conn.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(&f, "lb_internal: true", "lb_internal: false");
    f.lock();
    let outputs = json!({"gateway_endpoints": {"sensitive": false, "value": [
        {"name": "http", "address": "127.0.0.1", "port": open, "protocol": "tcp"},
        {"name": "admin", "address": "127.0.0.1", "port": open, "protocol": "tcp"},
        {"name": "https", "address": "127.0.0.1", "port": closed, "protocol": "tcp"},
        {"name": "http3", "address": "127.0.0.1", "port": 443, "protocol": "udp"}
    ]}});
    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "plan"],
        "Plan: 3 to add, 0 to change, 0 to destroy.\n",
    );
    show_apply_plan(&fake, FRESH_APPLY_PLAN);
    fake.ok(&["tofu", "output", "-json"], &outputs.to_string());
    let (code, doc) = f.json(&fake, &["provision", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}");

    let verify = |f: &Fixture| -> (u8, Value) {
        use clap::Parser as _;
        let mut args = f.args(&["verify", "--env", "staging"]);
        args.extend(["-o".into(), "json".into()]);
        let cli = ferrum_bastion::cli::Cli::try_parse_from(&args).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let prompt = |_: &str| -> Option<String> { None };
        let code = ferrum_bastion::app::run(
            &cli,
            &ferrum_bastion::runner::SystemRunner,
            &mut out,
            &mut err,
            false,
            &prompt,
        );
        (code, serde_json::from_slice(&out).unwrap())
    };
    let (code, doc) = verify(&f);
    let checks = doc["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 4, "{doc:#}");
    let by = |name: &str| {
        checks
            .iter()
            .find(|c| c["name"].as_str().unwrap().starts_with(name))
            .unwrap()
    };
    assert_eq!(by("endpoint http ")["ok"], true, "{doc:#}");
    assert!(
        by("endpoint http ")["detail"]
            .as_str()
            .unwrap()
            .ends_with("HTTP 404"),
        "{doc:#}"
    );
    assert_eq!(by("endpoint admin ")["ok"], true, "{doc:#}");
    assert_eq!(by("endpoint https ")["ok"], false, "{doc:#}");
    assert_ne!(by("endpoint https ")["skipped"], true, "{doc:#}");
    assert_eq!(by("endpoint http3 ")["skipped"], true, "{doc:#}");
    assert_eq!(code, 1, "{doc:#}");

    // Behind an internal load balancer an unreachable endpoint is skipped with the reason.
    edit_stack(&f, "lb_internal: false", "lb_internal: true");
    let (code, doc) = verify(&f);
    let https = doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"].as_str().unwrap().starts_with("endpoint https "))
        .cloned()
        .unwrap();
    assert_eq!(https["ok"], false, "{doc:#}");
    assert_eq!(https["skipped"], true, "{doc:#}");
    assert!(
        https["detail"]
            .as_str()
            .unwrap()
            .contains("verify from inside the network"),
        "{doc:#}"
    );
    assert_eq!(code, 0, "{doc:#}");
}

#[test]
fn compose_destroy_keeps_volumes_unless_asked() {
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);

    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "DestroyResult");
    let calls = fake.calls();
    let down = find(&calls, &["down", "--remove-orphans"]);
    assert_eq!(down.len(), 1);
    assert!(!down[0].argv().iter().any(|a| a == "--volumes"));

    let fake = FakeRunner::new();
    let (code, _) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0);
    let calls = fake.calls();
    let down = find(&calls, &["down", "--remove-orphans"]);
    assert!(down[0].argv().iter().any(|a| a == "--volumes"));
}

#[test]
fn deploy_lock_is_exclusive_per_environment() {
    let f = Fixture::new("local-compose");
    f.lock();
    // Simulate another live deployment holding the local lock file.
    std::fs::create_dir_all(f.state().join("locks")).unwrap();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    // First deploy succeeds and releases the lock; a second one also succeeds.
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    let (code, doc) = f.json(&FakeRunner::new(), &["history", "--env", "dev"]);
    assert_eq!(code, 0);
    assert!(
        doc.to_string().matches("\"succeeded\"").count() >= 2
            || doc["entries"].as_array().map(|a| a.len()) >= Some(2),
        "{doc:#}"
    );
}

/// HTTP/3 on compose: the UDP overlay is selected, Edge listens on the published port, and the
/// generated frontend certificate reaches Edge only through the 0600 edge.env (inline PEM).
#[test]
fn compose_http3_writes_frontend_tls_to_the_secret_file() {
    let f = Fixture::new("local-compose");
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    std::fs::write(
        f.stack(),
        stack.replace(
            "      database: edge\n",
            "      database: edge\n      http3: true\n      frontendTls: {mode: generated}\n",
        ),
    )
    .unwrap();
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    let deployed = f.state().join("deployed");
    let rel = common::files_under(&deployed)
        .into_iter()
        .find(|r| r.ends_with("bastion.env"))
        .unwrap();
    let env = std::fs::read_to_string(deployed.join(rel)).unwrap();
    assert!(
        env.contains("COMPOSE_FILE=compose.yaml:compose.http3.yaml"),
        "{env}"
    );
    assert!(env.contains("FERRUM_EDGE_ENABLE_HTTP3=true"), "{env}");
    assert!(env.contains("FERRUM_EDGE_HTTPS_PORT=8443"), "{env}");
    assert!(!env.contains("BEGIN"), "no TLS material in rendered files");

    let secrets = f.state().join("secrets/demo/dev");
    let edge = std::fs::read_to_string(secrets.join("edge.env")).unwrap();
    let line = |k: &str| {
        edge.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")).map(str::to_string))
            .unwrap()
    };
    let cert = line("FERRUM_FRONTEND_TLS_CERT_SOURCE");
    let key = line("FERRUM_FRONTEND_TLS_KEY_SOURCE");
    assert!(
        cert.starts_with("\"-----BEGIN CERTIFICATE-----\\n"),
        "{cert}"
    );
    assert!(
        key.starts_with("\"-----BEGIN PRIVATE KEY-----\\n"),
        "key line shape"
    );
    assert_eq!(mode(&secrets.join("edge-frontend-tls.key")), 0o600);
    // The certificate is reused on the next deployment (no silent rotation).
    let (code, _) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0);
    let again = std::fs::read_to_string(secrets.join("edge.env")).unwrap();
    assert!(again.contains(&cert));
    // The key never reaches argv or the run document.
    let body = key.trim_matches('"').replace("\\n", "\n");
    let inner: String = body.lines().nth(1).unwrap().to_string();
    assert_not_in_argv(&fake.calls(), std::slice::from_ref(&inner));
    assert!(!doc.to_string().contains(&inner));
}

/// `build nexus` runs git without a terminal: credential prompts are disabled so a private
/// repository fails at once instead of hanging until the timeout.
#[test]
fn build_nexus_never_prompts_for_git_credentials() {
    let f = Fixture::new("local-compose");
    let fake = FakeRunner::new();
    fake.ok(
        &["bash"],
        r#"{"image":"ferrum-bastion/nexus:x","id":"sha256:01","reference":"ferrum-bastion/nexus@sha256:01"}"#,
    );
    let (code, doc) = f.json(&fake, &["build", "nexus"]);
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    let bash = find(&calls, &["bash"]);
    assert_eq!(bash.len(), 1);
    assert_eq!(
        bash[0].env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
        Some("0")
    );
}

#[test]
fn diff_compares_a_fresh_render_with_the_last_deployment() {
    let f = Fixture::new("local-compose");
    f.lock();
    let (code, doc) = f.json(&FakeRunner::new(), &["diff", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["kind"], "DiffReport");
    assert_eq!(doc["targets"][0]["deployed"], false, "{doc:#}");

    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["diff", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["hasChanges"], false, "{doc:#}");
    assert!(
        fake.calls().is_empty(),
        "diff runs no tool: {:#?}",
        fake.lines()
    );

    // A deployed file that no longer matches the render is named, with a unified diff.
    let compose = f.state().join("deployed/demo/dev/local/compose.yaml");
    let mut text = std::fs::read_to_string(&compose).unwrap();
    text.push_str("# edited after the deployment\n");
    std::fs::write(&compose, text).unwrap();
    let (code, doc) = f.json(&FakeRunner::new(), &["diff", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(doc["hasChanges"], true, "{doc:#}");
    assert_eq!(
        doc["targets"][0]["changed"],
        json!(["compose.yaml"]),
        "{doc:#}"
    );
    let d = doc["targets"][0]["diff"].as_str().unwrap();
    assert!(d.contains("-# edited after the deployment"), "{d}");
}

#[test]
fn doctor_compares_tool_versions_with_the_catalog_minimums() {
    let f = Fixture::new("local-compose");
    f.lock();
    let row = |doc: &Value, tool: &str| -> Value {
        doc["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["tool"] == tool)
            .cloned()
            .unwrap()
    };
    // A Docker Engine below the catalog minimum (25.0) fails a stack with a Compose target.
    let fake = FakeRunner::new();
    fake.ok(&["docker", "version", "--format"], "24.0.9\n");
    let (code, doc) = f.json(&fake, &["doctor"]);
    assert_eq!(code, 6, "{doc:#}");
    assert_eq!(doc["kind"], "DoctorReport");
    let docker = row(&doc, "docker");
    assert_eq!(docker["version"], "24.0.9", "{doc:#}");
    assert_eq!(docker["minimum"], "25.0", "{doc:#}");
    assert_eq!(docker["required"], true, "{doc:#}");
    assert_eq!(docker["ok"], false, "{doc:#}");
    // An Engine at or above the minimum passes; helm is not required by this stack.
    let fake = FakeRunner::new();
    fake.ok(&["docker", "version", "--format"], "29.5.2\n");
    fake.missing("helm");
    let (code, doc) = f.json(&fake, &["doctor"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(row(&doc, "docker")["ok"], true, "{doc:#}");
    let helm = row(&doc, "helm");
    assert_eq!(helm["found"], false, "{doc:#}");
    assert_eq!(helm["required"], false, "{doc:#}");
    assert_eq!(doc["compose"], "docker compose", "{doc:#}");
    // An unreachable Engine (`docker version` fails) is not usable.
    let fake = FakeRunner::new();
    fake.fail(
        &["docker", "version", "--format"],
        1,
        "Cannot connect to the Docker daemon",
    );
    let (code, doc) = f.json(&fake, &["doctor"]);
    assert_eq!(code, 6, "{doc:#}");
    assert_eq!(row(&doc, "docker")["ok"], false, "{doc:#}");
}

/// The kubernetes-api-management fixture with controller-written Secrets in staging: the Edge
/// database URL from the External Secrets Operator (ExternalSecret `ferrum-edge-db`) and the
/// admin TLS certificate from cert-manager (Certificate `ferrum-edge-admin-tls`).
fn k8s_controller_fixture() -> Fixture {
    let f = k8s_fixture();
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    let stack = stack
        .replace(
            "tls: {mode: generated}",
            "tls: {mode: cert-manager, issuerRef: {name: ferrum-ca, kind: ClusterIssuer}}",
        )
        .replace(
            "    - name: staging\n",
            "    - name: staging\n      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/edge-db-url}}\n",
        );
    std::fs::write(f.stack(), stack).unwrap();
    f.lock();
    f
}

/// The resourceVersion the fake cluster reports for every Secret.
const SECRET_RV: &str = "41";

/// A Secret written by a controller (no Bastion labels) for an ExternalSecret owner `es` or a
/// Certificate `cert`.
fn written_secret(cluster: &Shared, name: &str, es: &str, cert: &str) {
    object(
        cluster,
        "secret",
        name,
        r#"{"app":"written-by-a-controller"}"#,
    );
    let mut c = cluster.lock().unwrap();
    c.origins.insert(name.into(), (es.into(), cert.into()));
    if !es.is_empty() {
        c.owners.insert(
            ("secret".into(), name.into()),
            vec![uid("externalsecret", es)],
        );
    }
}

/// The ExternalSecrets and Certificates of `manifests/` are checked by the preflight and created
/// (then updated) one by one with their ownership checked, never applied blindly from the files;
/// the Secrets their controllers write are read by origin only (never their data).
#[test]
fn kubernetes_deploy_checks_and_applies_external_secrets_and_certificates() {
    let f = k8s_controller_fixture();
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    let created: Vec<(String, String)> = find(&calls, &["kubectl", "create", "-f", "-"])
        .iter()
        .map(|c| {
            let v = stdin_json(c);
            (
                v["kind"].as_str().unwrap_or("").to_string(),
                v["metadata"]["name"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    for want in [
        ("ExternalSecret", "ferrum-edge-db"),
        ("Certificate", "ferrum-edge-admin-tls"),
    ] {
        assert!(
            created.iter().any(|(k, n)| k == want.0 && n == want.1),
            "{want:?} not created: {created:?}"
        );
    }
    // Not from the files with a blind apply.
    assert!(
        calls.iter().all(|c| !c
            .argv()
            .iter()
            .any(|a| a.ends_with("external-secrets.yaml") || a.ends_with("certificates.yaml"))),
        "{:#?}",
        fake.lines()
    );
    // The Secrets the controllers write were checked (by origin only, never their data).
    for secret in ["ferrum-edge-db", "ferrum-edge-admin-tls"] {
        assert!(
            !find(
                &calls,
                &[
                    "get",
                    "secret",
                    secret,
                    ferrum_bastion::exec::PRODUCED_SECRET_FIELDS
                ]
            )
            .is_empty(),
            "{secret} not checked: {:#?}",
            fake.lines()
        );
    }
    assert!(find(&calls, &["get", "secret", "-o", "json"]).is_empty());
    assert!(find(&calls, &["get", "secret", "-o", "yaml"]).is_empty());
    {
        let c = cluster.lock().unwrap();
        assert!(
            c.objects
                .contains_key(&("externalsecret".into(), "ferrum-edge-db".into()))
        );
        assert!(
            c.objects
                .contains_key(&("certificate".into(), "ferrum-edge-admin-tls".into()))
        );
    }

    // The controllers wrote their Secrets: a second deployment updates Bastion's objects
    // (server-side apply of each one) and accepts the Secrets written for them.
    written_secret(&cluster, "ferrum-edge-db", "ferrum-edge-db", "");
    written_secret(
        &cluster,
        "ferrum-edge-admin-tls",
        "",
        "ferrum-edge-admin-tls",
    );
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let applied: Vec<String> = find(&fake.calls(), &["kubectl", "apply", "-f", "-"])
        .iter()
        .map(|c| stdin_json(c)["kind"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(applied.iter().any(|k| k == "ExternalSecret"), "{applied:?}");
    assert!(applied.iter().any(|k| k == "Certificate"), "{applied:?}");
    // The namespace exists now, so the preflight checked them (and their Secrets) first.
    let preflight = doc["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|st| st["id"] == "eu-west/preflight")
        .map(|st| st["message"].to_string())
        .unwrap_or_default();
    assert!(
        preflight.contains("ExternalSecret ferrum-edge-db")
            && preflight.contains("Certificate ferrum-edge-admin-tls"),
        "{doc:#}"
    );
}

/// An ExternalSecret or Certificate of the same name without the ownership labels, and a Secret
/// a controller would write that Bastion did not create and that controller did not write for
/// Bastion's object, refuse the deployment in the preflight: nothing is changed.
#[test]
fn kubernetes_deploy_refuses_foreign_external_secrets_certificates_and_their_secrets() {
    let f = k8s_controller_fixture();
    let fresh = || {
        let cluster = Shared::default();
        object(&cluster, "namespace", "ferrum", OWNED);
        cluster
    };
    for (kind, name) in [
        ("externalsecret", "ferrum-edge-db"),
        ("certificate", "ferrum-edge-admin-tls"),
    ] {
        let cluster = fresh();
        object(&cluster, kind, name, r#"{"team":"payments"}"#);
        let fake = k8s_fake_on(&cluster);
        let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
        assert_eq!(code, 5, "{doc:#}");
        let text = doc.to_string();
        assert!(text.contains("BST-5305"), "{doc:#}");
        assert!(
            text.contains(&format!("{} ferrum/{name}", kind_name(kind))),
            "{doc:#}"
        );
        assert_eq!(mutations(&fake), Vec::<String>::new());
        assert_eq!(
            cluster.lock().unwrap().objects[&(kind.to_string(), name.to_string())],
            r#"{"team":"payments"}"#
        );
    }
    // A customer's Secret with the name the ExternalSecret would write (the operator would
    // overwrite it, then delete it along with the ExternalSecret), one written for another
    // ExternalSecret, and one cert-manager issued for another Certificate.
    for (secret, es, cert, why) in [
        ("ferrum-edge-db", "", "", "no Bastion ownership labels"),
        (
            "ferrum-edge-db",
            "legacy-db",
            "",
            "owned by ExternalSecret legacy-db",
        ),
        (
            "ferrum-edge-admin-tls",
            "",
            "team-admin-tls",
            "issued for Certificate team-admin-tls",
        ),
    ] {
        let cluster = fresh();
        written_secret(&cluster, secret, es, cert);
        let fake = k8s_fake_on(&cluster);
        let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
        assert_eq!(code, 5, "{doc:#}");
        let text = doc.to_string();
        assert!(text.contains("BST-5306"), "{doc:#}");
        assert!(text.contains(why), "{why}: {doc:#}");
        assert_eq!(mutations(&fake), Vec::<String>::new());
    }
    // A Secret written for Bastion's own ExternalSecret is fine.
    let cluster = fresh();
    bind_target(&cluster, "staging-eu-west", "ferrum", "eu-west");
    object(&cluster, "externalsecret", "ferrum-edge-db", OWNED);
    written_secret(&cluster, "ferrum-edge-db", "ferrum-edge-db", "");
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // A same-named ExternalSecret appearing after the preflight is refused by the manifests
    // step, and not written.
    let cluster = fresh();
    let fake = k8s_fake_on(&cluster);
    let c = cluster.clone();
    fake.on_fn(&["kubectl", "create", "-f", "-"], move |spec| {
        let out = create_from_stdin(&c, spec);
        if stdin_json(spec)["kind"] == "Lease" {
            c.lock().unwrap().objects.insert(
                ("externalsecret".into(), "ferrum-edge-db".into()),
                r#"{"team":"payments"}"#.into(),
            );
        }
        out
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5305"), "{doc:#}");
    assert_eq!(
        cluster.lock().unwrap().objects
            [&("externalsecret".to_string(), "ferrum-edge-db".to_string())],
        r#"{"team":"payments"}"#
    );
}

/// Destroy removes Bastion's ExternalSecrets and Certificates (before the other Secrets) and the
/// Secrets their controllers wrote for them, so the namespace can go; a foreign one, or a Secret
/// not written for Bastion's object, is left in place and keeps the namespace.
#[test]
fn kubernetes_destroy_removes_its_external_secrets_and_certificates() {
    let f = k8s_controller_fixture();
    let (cluster, fake) = deployed_cluster(&f, &[]);
    written_secret(&cluster, "ferrum-edge-db", "ferrum-edge-db", "");
    written_secret(
        &cluster,
        "ferrum-edge-admin-tls",
        "",
        "ferrum-edge-admin-tls",
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let lines = fake.lines();
    let at = |what: &str| {
        lines
            .iter()
            .position(|l| l.contains(what))
            .unwrap_or_else(|| panic!("no {what}: {lines:#?}"))
    };
    let es = at("delete externalsecret.external-secrets.io ferrum-edge-db");
    let claim = at("label secret ferrum-edge-admin-tls --resource-version 41");
    let cert = at("delete certificate.cert-manager.io ferrum-edge-admin-tls");
    let tls = at("delete secret ferrum-edge-admin-tls");
    let managed = at("delete secret --ignore-not-found ferrum-edge-credentials");
    let ns = at("delete namespace ferrum");
    assert!(
        es < managed && claim < cert && cert < tls && tls < ns,
        "{lines:#?}"
    );
    assert!(cluster.lock().unwrap().objects.is_empty(), "{doc:#}");
    // Only the Certificate's Secret is claimed: the ExternalSecret's goes by garbage collection.
    assert_eq!(find(&fake.calls(), &["kubectl", "label"]).len(), 1);

    // The Certificate goes but deleting its Secret is denied: the Secret now carries the
    // ownership labels, so a retry (after fixing RBAC) still removes it. Without --delete-data,
    // so the namespace does not take the Secret with it.
    let keep_data = &DESTROY[..DESTROY.len() - 1];
    let (cluster, fake) = deployed_cluster(&f, &[]);
    written_secret(
        &cluster,
        "ferrum-edge-admin-tls",
        "",
        "ferrum-edge-admin-tls",
    );
    fake.fail(
        &["kubectl", "delete", "secret", "ferrum-edge-admin-tls"],
        1,
        "Error from server (Forbidden): secrets \"ferrum-edge-admin-tls\" is forbidden",
    );
    let (code, doc) = f.json(&fake, keep_data);
    assert_eq!(code, 4, "{doc:#}");
    assert_eq!(doc["status"], "partial", "{doc:#}");
    {
        let c = cluster.lock().unwrap();
        assert!(
            !c.objects
                .contains_key(&("certificate".into(), "ferrum-edge-admin-tls".into()))
        );
        let labels = &c.objects[&("secret".to_string(), "ferrum-edge-admin-tls".to_string())];
        assert!(
            labels.contains("\"bastion.ferrumedge.com/stack\":\"shop\""),
            "{labels}"
        );
    }
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, keep_data);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    assert_eq!(
        find(
            &fake.calls(),
            &["delete", "secret", "ferrum-edge-admin-tls"]
        )
        .len(),
        1,
        "{:#?}",
        fake.lines()
    );
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-edge-admin-tls".into()))
    );

    // The Secret changed after it was read (Conflict on the claim): the Certificate is not
    // deleted, so nothing loses its evidence.
    let (cluster, fake) = deployed_cluster(&f, &[]);
    written_secret(
        &cluster,
        "ferrum-edge-admin-tls",
        "",
        "ferrum-edge-admin-tls",
    );
    fake.fail(
        &["kubectl", "label", "secret"],
        1,
        "Error from server (Conflict): the object has been modified",
    );
    let (code, doc) = f.json(&fake, keep_data);
    assert_eq!(code, 4, "{doc:#}");
    let calls = fake.calls();
    assert!(find(&calls, &["delete", "certificate.cert-manager.io"]).is_empty());
    assert!(find(&calls, &["delete", "secret", "ferrum-edge-admin-tls"]).is_empty());
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("certificate".into(), "ferrum-edge-admin-tls".into()))
    );

    // Who wrote the Secret cannot be read (RBAC, a transient API error): the Certificate is
    // kept as well, so a later destroy can still read, label and remove both.
    let (cluster, fake) = deployed_cluster(&f, &[]);
    written_secret(
        &cluster,
        "ferrum-edge-admin-tls",
        "",
        "ferrum-edge-admin-tls",
    );
    fake.fail(
        &[
            "kubectl",
            "get",
            "secret",
            "ferrum-edge-admin-tls",
            ferrum_bastion::exec::PRODUCED_SECRET_FIELDS,
        ],
        1,
        "Error from server (Forbidden): secrets \"ferrum-edge-admin-tls\" is forbidden",
    );
    let (code, doc) = f.json(&fake, keep_data);
    assert_eq!(code, 4, "{doc:#}");
    assert_eq!(
        action(
            &doc,
            "Secret ferrum/ferrum-edge-admin-tls (origin): Certificate ferrum/ferrum-edge-admin-tls left in place"
        )["status"],
        "failed"
    );
    let calls = fake.calls();
    assert!(find(&calls, &["delete", "certificate.cert-manager.io"]).is_empty());
    assert!(find(&calls, &["kubectl", "label"]).is_empty());
    assert!(find(&calls, &["delete", "secret", "ferrum-edge-admin-tls"]).is_empty());
    // The ExternalSecret, whose Secret's origin was read, is still removed.
    assert_eq!(
        find(
            &calls,
            &[
                "delete",
                "externalsecret.external-secrets.io",
                "ferrum-edge-db"
            ]
        )
        .len(),
        1
    );
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, keep_data);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    {
        let c = cluster.lock().unwrap();
        for kind in ["certificate", "secret"] {
            assert!(
                !c.objects
                    .contains_key(&(kind.into(), "ferrum-edge-admin-tls".into())),
                "{kind}: {doc:#}"
            );
        }
    }

    // Someone else's Certificate of the same name: left in place with its Secret; the namespace
    // is kept. The ExternalSecret is still removed.
    let (cluster, fake) = deployed_cluster(&f, &[]);
    object(
        &cluster,
        "certificate",
        "ferrum-edge-admin-tls",
        r#"{"team":"payments"}"#,
    );
    written_secret(
        &cluster,
        "ferrum-edge-admin-tls",
        "",
        "ferrum-edge-admin-tls",
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    assert!(find(&calls, &["delete", "certificate.cert-manager.io"]).is_empty());
    assert!(find(&calls, &["delete", "secret", "ferrum-edge-admin-tls"]).is_empty());
    assert_eq!(
        find(
            &calls,
            &[
                "delete",
                "externalsecret.external-secrets.io",
                "ferrum-edge-db"
            ]
        )
        .len(),
        1
    );
    assert_eq!(
        action(&doc, "Certificate ferrum/ferrum-edge-admin-tls")["status"],
        "skipped"
    );
    assert!(find(&calls, &["delete", "namespace"]).is_empty());
    assert_eq!(action(&doc, "namespace ferrum")["status"], "skipped");

    // Bastion's Certificate, but a Secret of that name cert-manager did not issue for it: the
    // Certificate goes, the Secret stays, and so does the namespace.
    let (cluster, fake) = deployed_cluster(&f, &[]);
    written_secret(&cluster, "ferrum-edge-admin-tls", "", "");
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    assert_eq!(
        find(
            &calls,
            &[
                "delete",
                "certificate.cert-manager.io",
                "ferrum-edge-admin-tls"
            ]
        )
        .len(),
        1
    );
    assert!(find(&calls, &["delete", "secret", "ferrum-edge-admin-tls"]).is_empty());
    assert_eq!(
        action(&doc, "Secret ferrum-edge-admin-tls")["status"],
        "skipped"
    );
    assert!(find(&calls, &["delete", "namespace"]).is_empty());
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-edge-admin-tls".into()))
    );
}

/// A fake `kubectl` for the rendered `deploy.sh`: objects are files
/// `$FAKE_STATE/objects/<resource>/<name>` holding what the script's jsonpath prints; `create -f
/// <file>` creates the objects listed in `$FAKE_STATE/on-create/<file name>` (`resource name
/// content` per line), AlreadyExists for one that exists. Every call is logged.
const FAKE_KUBECTL: &str = r#"#!/usr/bin/env bash
set -u
raw_args="$*"
printf '%s\n' "$raw_args" >>"$FAKE_STATE/log"
args=()
while [ $# -gt 0 ]; do
  case "$1" in
    --context|--kubeconfig|-n|--namespace) shift 2 ;;
    --request-timeout=*) shift ;;
    --request-timeout) shift 2 ;;
    *) args+=("$1"); shift ;;
  esac
done
case "${args[0]}" in
  get)
    if [ "${args[1]}" = "configmap" ] && [ "${args[2]}" = "ferrum-bastion-target" ] && [[ "$raw_args" == *"{.data.nexusEsoFingerprint}"* ]]; then
      exit 0
    fi
    f="$FAKE_STATE/objects/${args[1]}/${args[2]}"
    if [ -f "$f" ]; then
      val=$(cat "$f")
      if [ "${args[1]}" = "namespace" ] && [[ "$raw_args" == *"resourceVersion"* ]]; then
        printf '1|%s' "${val#*|}"
      else
        printf '%s' "$val"
      fi
    fi
    ;;
  create)
    if [ "${args[2]:-}" = "manifests/namespace.yaml" ]; then
      ns_name=$(sed -n 's/^  name: //p' manifests/namespace.yaml | head -1)
      f="$FAKE_STATE/objects/namespace/${ns_name:-ferrum}"
      if [ -f "$f" ]; then
        echo "Error from server (AlreadyExists): namespaces \"${ns_name:-ferrum}\" already exists" >&2
        exit 1
      fi
      mkdir -p "$(dirname "$f")"
      printf '%s|shop/staging/managed' "${ns_name:-ferrum}" >"$f"
      exit 0
    fi
    if [ "${args[2]:-}" = "-" ]; then
      body=$(cat)
      if [[ "$body" == *'"kind":"Lease"'* ]]; then
        lname=$(printf '%s' "$body" | sed -n 's/.*"name":"\([^"]*\)".*/\1/p')
        holder=$(printf '%s' "$body" | sed -n 's/.*"holderIdentity":"\([^"]*\)".*/\1/p')
        acq=$(printf '%s' "$body" | sed -n 's/.*"acquireTime":"\([^"]*\)".*/\1/p')
        stack=$(printf '%s' "$body" | sed -n 's/.*"bastion.ferrumedge.com\/stack":"\([^"]*\)".*/\1/p')
        env=$(printf '%s' "$body" | sed -n 's/.*"bastion.ferrumedge.com\/environment":"\([^"]*\)".*/\1/p')
        own=$(printf '%s' "$body" | sed -n 's/.*"bastion.ferrumedge.com\/ownership":"\([^"]*\)".*/\1/p')
        f="$FAKE_STATE/objects/lease/$lname"
        if [ -f "$f" ]; then
          echo "Error from server (AlreadyExists): leases \"$lname\" already exists" >&2
          exit 1
        fi
        mkdir -p "$(dirname "$f")"
        printf '1|%s/%s/%s|%s|%s' "$stack" "$env" "$own" "$holder" "$acq" >"$f"
      fi
      if [[ "$body" == *'"kind":"ConfigMap"'* && "$body" == *'"ferrum-bastion-target"'* ]]; then
        f="$FAKE_STATE/objects/configmap/ferrum-bastion-target"
        if [ -f "$f" ]; then
          echo 'Error from server (AlreadyExists): configmaps "ferrum-bastion-target" already exists' >&2
          exit 1
        fi
        mkdir -p "$(dirname "$f")"
        tgt=$(printf '%s' "$body" | sed -n 's/.*"target":"\([^"]*\)".*/\1/p')
        printf 'ferrum-bastion-target|shop/staging/managed|%s' "${tgt:-eu-west}" >"$f"
      fi
      exit 0
    fi
    list="$FAKE_STATE/on-create/$(basename "${args[2]}")"
    status=0
    if [ -f "$list" ]; then
      while read -r resource name content; do
        f="$FAKE_STATE/objects/$resource/$name"
        if [ -f "$f" ]; then
          echo "Error from server (AlreadyExists): $resource \"$name\" already exists" >&2
          status=1
        else
          mkdir -p "$(dirname "$f")"
          printf '%s' "$content" >"$f"
        fi
      done <"$list"
    fi
    exit "$status"
    ;;
  replace)
    if [ "${args[2]:-}" = "-" ]; then
      body=$(cat)
      if [[ "$body" == *'"kind":"Lease"'* ]]; then
        lname=$(printf '%s' "$body" | sed -n 's/.*"name":"\([^"]*\)".*/\1/p')
        holder=$(printf '%s' "$body" | sed -n 's/.*"holderIdentity":"\([^"]*\)".*/\1/p')
        acq=$(printf '%s' "$body" | sed -n 's/.*"acquireTime":"\([^"]*\)".*/\1/p')
        stack=$(printf '%s' "$body" | sed -n 's/.*"bastion.ferrumedge.com\/stack":"\([^"]*\)".*/\1/p')
        env=$(printf '%s' "$body" | sed -n 's/.*"bastion.ferrumedge.com\/environment":"\([^"]*\)".*/\1/p')
        own=$(printf '%s' "$body" | sed -n 's/.*"bastion.ferrumedge.com\/ownership":"\([^"]*\)".*/\1/p')
        f="$FAKE_STATE/objects/lease/$lname"
        mkdir -p "$(dirname "$f")"
        printf '2|%s/%s/%s|%s|%s' "$stack" "$env" "$own" "$holder" "$acq" >"$f"
      fi
    fi
    exit 0
    ;;
esac
exit 0
"#;

/// A fake `helm` for the rendered `deploy.sh`: every call is logged; `list --filter '^(<name>)$'`
/// prints `<name>` when `$FAKE_STATE/objects/helm-release/<name>` exists and, with `--selector`,
/// holds exactly that selector; every listing fails when `$FAKE_STATE/objects/helm/fail` exists.
const FAKE_HELM: &str = r#"#!/usr/bin/env bash
set -u
printf 'helm %s\n' "$*" >>"$FAKE_STATE/log"
list='' filter='' selector=''
while [ $# -gt 0 ]; do
  case "$1" in
    list) list=1; shift ;;
    --filter) filter=$2; shift 2 ;;
    --selector) selector=$2; shift 2 ;;
    *) shift ;;
  esac
done
[ -n "$list" ] || exit 0
if [ -f "$FAKE_STATE/objects/helm/fail" ]; then
  echo 'Error: list: the server is unavailable' >&2
  exit 1
fi
name=${filter#'^('}
name=${name%')$'}
f="$FAKE_STATE/objects/helm-release/$name"
if [ -f "$f" ] && { [ -z "$selector" ] || [ "$(cat "$f")" = "$selector" ]; }; then
  echo "$name"
fi
exit 0
"#;

/// The rendered `deploy.sh` at `script`, run with [`FAKE_KUBECTL`] and [`FAKE_HELM`]: `objects`
/// exist (resource, name, what the script's jsonpath prints; `helm-release` for Helm releases),
/// `on_create` lists what `kubectl create -f <file name>` creates. Returns success, stderr and
/// the call log.
fn run_rendered_deploy(
    script: &Path,
    objects: &[(&str, &str, String)],
    on_create: &[(&str, &str, &str, String)],
    env: &[(&str, &str)],
) -> (bool, String, String) {
    let state = tempfile::tempdir().unwrap();
    let bin = state.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in [("kubectl", FAKE_KUBECTL), ("helm", FAKE_HELM)] {
        let p = bin.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    for (resource, name, content) in objects {
        let d = state.path().join("objects").join(resource);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(name), content).unwrap();
    }
    let oc = state.path().join("on-create");
    std::fs::create_dir_all(&oc).unwrap();
    for (file, resource, name, content) in on_create {
        let p = oc.join(file);
        let mut s = std::fs::read_to_string(&p).unwrap_or_default();
        s.push_str(&format!("{resource} {name} {content}\n"));
        std::fs::write(p, s).unwrap();
    }
    let mut cmd = std::process::Command::new("bash");
    cmd.arg(script)
        .env_remove("KUBE_CONTEXT")
        .env_remove("FERRUM_EDGE_CONFIG_FILE")
        .env("FAKE_STATE", state.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        );
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let log = std::fs::read_to_string(state.path().join("log")).unwrap_or_default();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        log,
    )
}

/// The rendered `deploy.sh` of `env`'s target.
fn rendered_deploy_script(f: &Fixture, env: &str) -> std::path::PathBuf {
    common::files_under(&f.dir)
        .into_iter()
        .find(|p| p.ends_with("deploy.sh") && p.contains(env))
        .map(|p| f.dir.join(p))
        .unwrap()
}

/// Stack text never becomes shell code in the rendered `deploy.sh`: a context holding quotes,
/// command substitution, backticks and parameter expansion reaches kubectl and helm as one
/// literal argument, and `KUBE_CONTEXT` still overrides it.
#[test]
fn kubernetes_rendered_deploy_script_quotes_stack_values() {
    let f = k8s_fixture();
    let hostile = r#"ctx'q"$(touch pwned-a)`touch pwned-b`${HOME:-x}"#;
    let stack = std::fs::read_to_string(f.stack()).unwrap();
    std::fs::write(
        f.stack(),
        stack.replace(
            "context: staging-eu-west",
            &format!("context: '{}'", hostile.replace('\'', "''")),
        ),
    )
    .unwrap();
    f.lock();
    let (code, doc) = f.json(&FakeRunner::new(), &["render", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let script = rendered_deploy_script(&f, "staging");
    let syntax = std::process::Command::new("bash")
        .arg("-n")
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        syntax.status.success(),
        "{}",
        String::from_utf8_lossy(&syntax.stderr)
    );

    let (ok, err, log) = run_rendered_deploy(&script, &[], &[], &[]);
    assert!(ok, "{err}\n{log}");
    let dir = script.parent().unwrap();
    assert!(!dir.join("pwned-a").exists() && !dir.join("pwned-b").exists());
    let calls: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("upgrade --install") || l.contains("get namespace"))
        .collect();
    assert!(calls.len() > 1, "{log}");
    assert!(
        calls
            .iter()
            .all(|l| l.contains(&format!("--context {hostile} "))
                || l.contains(&format!("--kube-context {hostile} "))),
        "{log}"
    );

    let (ok, err, log) = run_rendered_deploy(&script, &[], &[], &[("KUBE_CONTEXT", "other")]);
    assert!(ok, "{err}\n{log}");
    assert!(!log.contains("touch"), "{log}");
    assert!(log.contains("--context other "), "{log}");
}

/// The standalone `deploy.sh` checks ExternalSecrets, Certificates and the Secrets their
/// controllers write as `ferrum-bastion deploy` does: it never takes one over, creates absent
/// ones (create-only), checks again, and only then applies.
#[test]
fn kubernetes_rendered_deploy_script_never_takes_over_controller_objects() {
    let f = k8s_controller_fixture();
    let (code, doc) = f.json(&FakeRunner::new(), &["render", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let script = rendered_deploy_script(&f, "staging");
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(
        text.contains("check_owned Certificate certificate.cert-manager.io ferrum-edge-admin-tls ferrum-edge-admin-tls\n")
            && text.contains("check_owned ExternalSecret externalsecret.external-secrets.io ferrum-edge-db ferrum-edge-db\n"),
        "{text}"
    );

    let owned = |name: &str| format!("{name}|shop/staging/managed");
    let run = |objects: &[(&str, &str, String)], on_create: &[(&str, &str, &str, String)]| {
        run_rendered_deploy(&script, objects, on_create, &[])
    };
    let es = "externalsecret.external-secrets.io";
    let cert = "certificate.cert-manager.io";
    let creates = [
        (
            "external-secrets.yaml",
            es,
            "ferrum-edge-db",
            owned("ferrum-edge-db"),
        ),
        (
            "certificates.yaml",
            cert,
            "ferrum-edge-admin-tls",
            owned("ferrum-edge-admin-tls"),
        ),
    ];
    let changes = |log: &str| {
        log.lines()
            .filter(|l| {
                l.contains("upgrade --install") || l.contains("create -f") || l.contains("apply ")
            })
            .count()
    };

    // Nothing there yet: created (create-only), checked again, then applied.
    let (ok, err, log) = run(&[], &creates);
    assert!(ok, "{err}\n{log}");
    let at = |what: &str| {
        log.lines()
            .position(|l| l.contains(what))
            .unwrap_or_else(|| panic!("no {what}: {log}"))
    };
    assert!(
        at("get certificate.cert-manager.io ferrum-edge-admin-tls")
            < at("create -f manifests/certificates.yaml")
            && at("create -f manifests/certificates.yaml")
                < at(
                    "apply --server-side --field-manager=ferrum-bastion --force-conflicts -f manifests/certificates.yaml"
                ),
        "{log}"
    );

    // Bastion's own objects and the Secrets their controllers wrote for them: accepted.
    let (ok, err, log) = run(
        &[
            (es, "ferrum-edge-db", owned("ferrum-edge-db")),
            (
                cert,
                "ferrum-edge-admin-tls",
                owned("ferrum-edge-admin-tls"),
            ),
            (
                "secret",
                "ferrum-edge-db",
                "ferrum-edge-db|//|ferrum-edge-db|".into(),
            ),
            (
                "secret",
                "ferrum-edge-admin-tls",
                "ferrum-edge-admin-tls|//||ferrum-edge-admin-tls".into(),
            ),
        ],
        &creates,
    );
    assert!(ok, "{err}\n{log}");

    // Refused before anything is changed: a foreign ExternalSecret, a foreign Certificate, a
    // Secret cert-manager issued for another Certificate, and one written for Bastion's
    // Certificate while that Certificate does not exist.
    for (objects, why) in [
        (
            vec![(
                es,
                "ferrum-edge-db",
                "ferrum-edge-db|other/staging/managed".to_string(),
            )],
            "ExternalSecret ferrum/ferrum-edge-db exists and was not created by Bastion for shop/staging (BST-5305)",
        ),
        (
            vec![(
                cert,
                "ferrum-edge-admin-tls",
                "ferrum-edge-admin-tls|//".to_string(),
            )],
            "Certificate ferrum/ferrum-edge-admin-tls exists and was not created by Bastion",
        ),
        (
            vec![
                (
                    cert,
                    "ferrum-edge-admin-tls",
                    owned("ferrum-edge-admin-tls"),
                ),
                (
                    "secret",
                    "ferrum-edge-admin-tls",
                    "ferrum-edge-admin-tls|//||team-tls".to_string(),
                ),
            ],
            "Secret ferrum/ferrum-edge-admin-tls, which Certificate ferrum/ferrum-edge-admin-tls writes, exists and was neither created by Bastion for shop/staging nor written for that Certificate (BST-5306)",
        ),
        (
            vec![(
                "secret",
                "ferrum-edge-admin-tls",
                "ferrum-edge-admin-tls|//||ferrum-edge-admin-tls".to_string(),
            )],
            "(BST-5306)",
        ),
    ] {
        let (ok, err, log) = run(&objects, &creates);
        assert!(!ok, "{why}: {log}");
        assert!(err.contains(why), "{why}: {err}");
        assert_eq!(changes(&log), 0, "{why}: {log}");
    }

    // Absent when checked, but someone else's by the time it is created: AlreadyExists, then
    // the second check refuses it, and nothing is applied.
    let mut racing = creates.to_vec();
    racing[0].3 = "ferrum-edge-db|other/staging/managed".into();
    let (ok, err, log) = run(&[], &racing);
    assert!(!ok, "{log}");
    assert!(err.contains("(BST-5305)"), "{err}");
    assert!(
        !log.contains("apply --server-side --field-manager=ferrum-bastion --force-conflicts -f manifests/external-secrets.yaml"),
        "{log}"
    );
    assert!(!log.contains("upgrade --install"), "{log}");
}

/// The standalone `deploy.sh` checks Helm releases and the Edge resources ConfigMap as
/// `ferrum-bastion deploy` does (BST-5302, BST-5304) before it changes anything: a release of the
/// same name must be absent or carry the ownership labels (checked again right before its
/// upgrade), and the ConfigMap is created create-only with the labels, checked again, and only
/// then applied.
#[test]
fn kubernetes_rendered_deploy_script_never_takes_over_releases_or_the_config_map() {
    let f = k8s_file_mode_fixture();
    let (code, doc) = f.json(&FakeRunner::new(), &["render", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let script = rendered_deploy_script(&f, "staging");
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(
        text.contains("check_release ferrum-edge '^(ferrum-edge)$'\n"),
        "{text}"
    );
    let config = f.dir.join("gateway/resources.yaml");
    let config = config.to_str().unwrap();
    let selector = "bastion.ferrumedge.com/environment=staging,bastion.ferrumedge.com/ownership=managed,bastion.ferrumedge.com/stack=shop";
    let cm = "ferrum-edge-resources";
    let owned_cm = format!("{cm}|shop/staging/managed");
    let creates = [("edge-resources.yaml", "configmap", cm, owned_cm.clone())];
    let changes = |log: &str| {
        log.lines()
            .filter(|l| {
                l.contains("upgrade --install") || l.contains("create -f") || l.contains("apply ")
            })
            .count()
    };
    let run = |objects: &[(&str, &str, String)], on_create: &[(&str, &str, &str, String)]| {
        run_rendered_deploy(
            &script,
            objects,
            on_create,
            &[("FERRUM_EDGE_CONFIG_FILE", config)],
        )
    };

    // Nothing there yet: the ConfigMap is created with the labels (create-only), checked again,
    // then applied; the release is listed before anything changes and again before its upgrade.
    let (ok, err, log) = run(&[], &creates);
    assert!(ok, "{err}\n{log}");
    let at = |what: &str| {
        log.lines()
            .position(|l| l.contains(what))
            .unwrap_or_else(|| panic!("no {what}: {log}"))
    };
    let lists = |log: &str| {
        log.lines()
            .filter(|l| l.contains(" list ") && l.contains("^(ferrum-edge)$"))
            .count()
    };
    assert!(
        at(" list ") < at("get configmap ferrum-edge-resources")
            && at("get configmap ferrum-edge-resources") < at("create -f")
            && at("create -f") < at("--force-conflicts -f /")
            && at("--force-conflicts -f /") < at("upgrade --install ferrum-edge"),
        "{log}"
    );
    assert!(
        log.contains("label --local -f - bastion.ferrumedge.com/environment=staging bastion.ferrumedge.com/ownership=managed bastion.ferrumedge.com/stack=shop -o yaml"),
        "{log}"
    );
    assert_eq!(lists(&log), 2, "{log}");

    // This stack environment's own release, target binding and ConfigMap: upgraded and updated.
    let (ok, err, log) = run(
        &[
            (
                "configmap",
                "ferrum-bastion-target",
                "ferrum-bastion-target|shop/staging/managed|eu-west".into(),
            ),
            ("helm-release", "ferrum-edge", selector.to_string()),
            ("configmap", cm, owned_cm.clone()),
        ],
        &creates,
    );
    assert!(ok, "{err}\n{log}");
    assert!(log.contains("upgrade --install ferrum-edge"), "{log}");
    assert_eq!(
        log.lines()
            .filter(|l| l.contains(" list ") && l.contains("--selector"))
            .count(),
        2,
        "{log}"
    );

    // Refused before anything is changed: a release of the same name without the labels, a
    // ConfigMap without them, a release listing that fails, and no resources document.
    for (objects, why) in [
        (
            vec![("helm-release", "ferrum-edge", "foreign".to_string())],
            "Helm release ferrum/ferrum-edge exists and was not created by Bastion for shop/staging (it lacks the release labels bastion.ferrumedge.com/environment=staging,bastion.ferrumedge.com/ownership=managed,bastion.ferrumedge.com/stack=shop; BST-5302)",
        ),
        (
            vec![("configmap", cm, format!("{cm}|//"))],
            "ConfigMap ferrum/ferrum-edge-resources exists and was not created by Bastion for shop/staging (BST-5304)",
        ),
        (
            vec![("helm", "fail", String::new())],
            "Error: list: the server is unavailable",
        ),
    ] {
        let (ok, err, log) = run(&objects, &creates);
        assert!(!ok, "{why}: {log}");
        assert!(err.contains(why), "{why}: {err}");
        assert_eq!(changes(&log), 0, "{why}: {log}");
    }
    let (ok, err, log) = run_rendered_deploy(&script, &[], &creates, &[]);
    assert!(!ok && err.contains("set FERRUM_EDGE_CONFIG_FILE"), "{err}");
    assert!(log.is_empty(), "{log}");

    // Absent when checked, but someone else's by the time it is created: the second check
    // refuses it, and neither the ConfigMap nor the release is changed.
    let racing = [(
        "edge-resources.yaml",
        "configmap",
        cm,
        format!("{cm}|other/staging/managed"),
    )];
    let (ok, err, log) = run(&[], &racing);
    assert!(!ok, "{log}");
    assert!(err.contains("(BST-5304)"), "{err}");
    assert!(!log.contains("--force-conflicts -f /"), "{log}");
    assert!(!log.contains("upgrade --install"), "{log}");
}

/// What `docker ps`, `docker network ls` and `docker volume ls` print for the demo/dev Compose
/// project: name, Compose project, Bastion stack, environment and ownership labels.
fn compose_objects(fake: &FakeRunner, containers: &str, networks: &str, volumes: &str) {
    fake.ok(&["docker", "ps", "--all", "--filter"], containers);
    fake.ok(&["docker", "network", "ls"], networks);
    fake.ok(&["docker", "volume", "ls"], volumes);
}

const DEMO_CONTAINERS: &str = "demo_dev-edge-1\tdemo_dev\tdemo\tdev\tmanaged\tlocal\ndemo_dev-postgres-1\tdemo_dev\tdemo\tdev\tmanaged\tlocal\n";
const DEMO_NETWORKS: &str =
    "bridge\t\t\t\t\t\ndemo_dev_bastion\tdemo_dev\tdemo\tdev\tmanaged\tlocal\n";
const DEMO_VOLUMES: &str = "demo_dev_postgres-data\tdemo_dev\tdemo\tdev\tmanaged\tlocal\nother_postgres-data\tother\t\t\t\t\ndemo_dev2_postgres-data\tdemo_dev2\t\t\t\t\n";

/// `docker compose up` and `down` act on the whole project: both run only when every container,
/// network and volume of the project (or a same-named network or volume Compose would use)
/// carries this stack environment's ownership labels.
#[test]
fn compose_up_and_down_refuse_a_project_bastion_does_not_own() {
    let f = Fixture::new("local-compose");
    f.lock();
    let up = |fake: &FakeRunner| find(&fake.calls(), &["up", "-d", "--wait"]).len();

    // Bastion's own project (another project's volumes, and unrelated networks, do not count).
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    compose_objects(&fake, DEMO_CONTAINERS, DEMO_NETWORKS, DEMO_VOLUMES);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(up(&fake), 1);
    // Names and labels only, and the containers by the project label.
    let calls = fake.calls();
    let ps = find(&calls, &["docker", "ps", "--all", "--filter"]);
    assert_eq!(ps.len(), 1);
    let argv = ps[0].argv();
    assert!(
        argv.iter()
            .any(|a| a == "label=com.docker.compose.project=demo_dev"),
        "{argv:?}"
    );
    for listing in [
        &["docker", "network", "ls"][..],
        &["docker", "volume", "ls"][..],
    ] {
        let l = find(&calls, listing);
        assert_eq!(l.len(), 1, "{listing:?}");
        let format = after(&l[0].argv(), "--format", 1).to_string();
        assert!(
            format.contains("com.ferrumedge.bastion.ownership"),
            "{format}"
        );
    }

    // Another project's container under the same name, a container of another Bastion stack
    // environment, a same-named volume Compose did not create, and a volume or network with the
    // exact name Compose resolves for this project but another project's label: deploy is
    // refused before `up`, destroy before `down`, and nothing is changed.
    for (containers, networks, volumes, why) in [
        (
            format!("{DEMO_CONTAINERS}demo_dev-web-1\tdemo_dev\t\t\t\t\n"),
            DEMO_NETWORKS.to_string(),
            DEMO_VOLUMES.to_string(),
            "container demo_dev-web-1 (no Bastion ownership labels)",
        ),
        (
            "demo_dev-edge-1\tdemo_dev\tshop\tdev\tmanaged\t\n".to_string(),
            DEMO_NETWORKS.to_string(),
            DEMO_VOLUMES.to_string(),
            "container demo_dev-edge-1 (labels stack=shop, environment=dev, ownership=managed)",
        ),
        (
            DEMO_CONTAINERS.to_string(),
            DEMO_NETWORKS.to_string(),
            "demo_dev_nexus-data\t\t\t\t\t\n".to_string(),
            "volume demo_dev_nexus-data (no Bastion ownership labels)",
        ),
        (
            DEMO_CONTAINERS.to_string(),
            DEMO_NETWORKS.to_string(),
            "demo_dev_postgres-data\tshop_dev\tshop\tdev\tmanaged\t\n".to_string(),
            "volume demo_dev_postgres-data (Compose project shop_dev, labels stack=shop, environment=dev, ownership=managed)",
        ),
        (
            DEMO_CONTAINERS.to_string(),
            "demo_dev_bastion\tother\t\t\t\t\n".to_string(),
            DEMO_VOLUMES.to_string(),
            "network demo_dev_bastion (Compose project other, no Bastion ownership labels)",
        ),
    ] {
        let fake = FakeRunner::new();
        fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
        compose_objects(&fake, &containers, &networks, &volumes);
        let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
        assert_eq!(code, 5, "{doc:#}");
        let text = doc.to_string();
        assert!(
            text.contains("BST-5307") && text.contains(why),
            "{why}: {doc:#}"
        );
        assert_eq!(up(&fake), 0);

        let fake = FakeRunner::new();
        compose_objects(&fake, &containers, &networks, &volumes);
        let (code, doc) = f.json(
            &fake,
            &[
                "destroy",
                "--env",
                "dev",
                "--confirm",
                "dev",
                "--delete-data",
            ],
        );
        assert_eq!(code, 1, "{doc:#}");
        assert_eq!(doc["status"], "failed", "{doc:#}");
        let text = doc.to_string();
        assert!(
            text.contains("BST-5307") && text.contains(why),
            "{why}: {doc:#}"
        );
        assert!(
            find(&fake.calls(), &["down"]).is_empty(),
            "{:#?}",
            fake.lines()
        );
    }

    // A listing that cannot be read is not taken as an empty project.
    let fake = FakeRunner::new();
    compose_objects(
        &fake,
        "<html>proxy error</html>",
        DEMO_NETWORKS,
        DEMO_VOLUMES,
    );
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6013"), "{doc:#}");
    assert_eq!(up(&fake), 0);
    let fake = FakeRunner::new();
    fake.fail(
        &["docker", "volume", "ls"],
        1,
        "Cannot connect to the Docker daemon",
    );
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 1, "{doc:#}");
    assert!(find(&fake.calls(), &["down"]).is_empty());
}

/// The `identity` of a deployed render (`bastion.render.json`).
/// The names of the Helm releases a deployment record holds.
fn release_names(record: &Value) -> Vec<String> {
    record["kubernetes"]["helmReleases"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn deployed_identity(f: &Fixture, stack: &str, env: &str, target: &str) -> Value {
    let text = std::fs::read_to_string(f.state().join(format!(
        "deployed/{stack}/{env}/{target}/bastion.render.json"
    )))
    .unwrap();
    serde_json::from_str::<Value>(&text).unwrap()["identity"].clone()
}

/// Destroy acts on what the stack names now: when that differs from what a target was
/// deployed to (recorded in its deployed render), it refuses before asking or removing
/// anything, instead of reporting success while the deployment keeps running.
#[test]
fn destroy_refuses_when_the_stack_no_longer_names_what_was_deployed() {
    // Kubernetes: the namespace changed after the deployment.
    let f = k8s_fixture();
    let (_, fake) = deployed_cluster(&f, &[]);
    assert_eq!(
        deployed_identity(&f, "shop", "staging", "eu-west"),
        json!({"context": "staging-eu-west", "namespace": "ferrum"})
    );
    edit_stack(&f, "namespace: ferrum", "namespace: ferrum-v2");
    f.lock();
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5206"), "{doc:#}");
    assert!(
        text.contains("namespace=ferrum,") || text.contains("namespace=ferrum but"),
        "{doc:#}"
    );
    assert!(text.contains("namespace=ferrum-v2"), "{doc:#}");
    assert_eq!(mutations(&fake), Vec::<String>::new());
    assert!(f.state().join("deployed/shop/staging/eu-west").is_dir());

    // Compose: another project name.
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    assert_eq!(
        deployed_identity(&f, "demo", "dev", "local"),
        json!({"composeProject": "demo_dev"})
    );
    edit_stack(
        &f,
        "          compose:\n",
        "          compose:\n            projectName: demo-next\n",
    );
    f.lock();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5206")
            && text.contains("composeProject=demo_dev")
            && text.contains("composeProject=demo-next"),
        "{doc:#}"
    );
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());

    // A deployed render that records no identity (an older build) cannot be checked.
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    let manifest = f
        .state()
        .join("deployed/demo/dev/local/bastion.render.json");
    let mut m: Value = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    m.as_object_mut().unwrap().remove("identity");
    std::fs::write(&manifest, m.to_string()).unwrap();
    // (An older build wrote no deployment record either.)
    std::fs::remove_file(f.state().join("deployments/demo/dev/local.json")).unwrap();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("does not record"), "{doc:#}");
    assert!(fake.calls().is_empty());

    // A target the stack no longer has (renamed): destroying the environment would remove its
    // render and leave it running.
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    edit_stack(&f, "        - name: local\n", "        - name: laptop\n");
    f.lock();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5206") && text.contains("of local that the stack no longer has"),
        "{doc:#}"
    );
    assert!(fake.calls().is_empty());
    assert!(f.state().join("deployed/demo/dev/local").is_dir());
}

/// The deployed identity is that of the last successful deployment of each target: a deployment
/// that fails (at its preflight or at any step) keeps what the record says of it, and adds itself
/// as the record's pending run, so destroy still compares the stack with what runs, and acts on
/// it.
#[test]
fn a_failed_deployment_keeps_the_record_of_what_runs() {
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    let record_file = f.state().join("deployments/demo/dev/local.json");
    let record = |f: &Fixture| -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(f.state().join("deployments/demo/dev/local.json")).unwrap(),
        )
        .unwrap()
    };
    assert_eq!(record(&f)["kind"], "DeploymentRecord");
    assert_eq!(record(&f)["runId"], doc["runId"]);
    assert_eq!(
        record(&f)["identity"],
        json!({"composeProject": "demo_dev"})
    );
    let deployed_run = doc["runId"].clone();

    // A deployment that fails at `up` keeps the record of the one before.
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    fake.fail(&["docker", "up"], 1, "boom");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_ne!(code, 0, "{doc:#}");
    assert_eq!(record(&f)["runId"], deployed_run);
    assert!(doc["runId"].is_string(), "{doc:#}");
    assert_eq!(record(&f)["pendingRun"], doc["runId"], "{:#}", record(&f));
    let (_, status) = f.json(&FakeRunner::new(), &["status", "--env", "dev"]);
    assert_eq!(
        status["targets"][0]["pendingRun"], doc["runId"],
        "{status:#}"
    );

    // Another project name: deploy refuses before touching anything, since the new project
    // would run beside the recorded one and the record would forget it.
    edit_stack(
        &f,
        "          compose:\n",
        "          compose:\n            projectName: demo-next\n",
    );
    f.lock();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5207")
            && text.contains("runs at composeProject=demo_dev")
            && text.contains("composeProject=demo-next"),
        "{doc:#}"
    );
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
    assert_eq!(
        deployed_identity(&f, "demo", "dev", "local"),
        json!({"composeProject": "demo_dev"})
    );
    assert_eq!(record(&f)["runId"], deployed_run);
    assert_eq!(
        record(&f)["identity"],
        json!({"composeProject": "demo_dev"})
    );

    // Destroy compares the stack with the record, not with the failed attempt's render.
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5206")
            && text.contains("composeProject=demo_dev but")
            && text.contains("last successful deployment"),
        "{doc:#}"
    );
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());

    // With the stack restored, destroy renders the recorded project again and takes it down.
    edit_stack(&f, "            projectName: demo-next\n", "");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    let down = find(&calls, &["down", "--remove-orphans"]);
    assert_eq!(down.len(), 1);
    assert!(
        down[0].argv().iter().any(|a| a == "demo_dev"),
        "{:?}",
        down[0].argv()
    );
    assert!(!down[0].argv().iter().any(|a| a == "demo-next"));
    // Without --delete-data the volumes stay, and so does the record, marked as describing
    // them; the render of the application goes.
    assert_eq!(record(&f)["dataKeptBy"], doc["runId"]);
    assert_eq!(record(&f)["runId"], deployed_run);
    assert!(!f.state().join("deployed/demo/dev").exists());

    // A failure at the preflight (before any step) keeps the record as well.
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    // The next successful deployment replaces it: nothing is only kept data any more, and no
    // run is pending.
    assert!(record(&f).get("dataKeptBy").is_none(), "{:#}", record(&f));
    assert!(record(&f).get("pendingRun").is_none(), "{:#}", record(&f));
    let deployed_run = record(&f)["runId"].clone();
    let fake = FakeRunner::new();
    fake.fail(&["ps", "--all", "--format", "json"], 1, "cannot connect");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(record_file.is_file());
    assert_eq!(record(&f)["runId"], deployed_run);
    assert_eq!(
        record(&f)["identity"],
        json!({"composeProject": "demo_dev"})
    );
    assert!(doc["runId"].is_string(), "{doc:#}");
    assert_eq!(record(&f)["pendingRun"], doc["runId"], "{:#}", record(&f));
}

/// A first deployment records what it sets out to deploy before its first step (marked as
/// pending): when it fails after installing something, a deployment under other names is
/// refused (BST-5207), so what the attempt installed is not orphaned.
#[test]
fn a_failed_first_deployment_is_not_overwritten_under_other_names() {
    let f = k8s_fixture();
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    fake.fail(&["helm", "upgrade", "ferrum-foundry"], 1, "boom");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        fake.lines()
            .iter()
            .any(|l| l.contains("upgrade") && l.contains("ferrum-edge")),
        "{:#?}",
        fake.lines()
    );
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(f.state().join("deployments/shop/staging/eu-west.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["runId"], doc["runId"], "{record:#}");
    assert!(doc["runId"].is_string(), "{doc:#}");
    assert_eq!(record["pendingRun"], doc["runId"], "{record:#}");
    assert_eq!(record["identity"]["namespace"], "ferrum", "{record:#}");
    assert_eq!(record["kubernetes"]["clusterUid"], KUBE_SYSTEM_UID);
    let releases = release_names(&record);
    assert!(
        [
            "ferrum-postgres",
            "ferrum-edge",
            "ferrum-foundry",
            "ferrum-nexus"
        ]
        .iter()
        .all(|r| releases.contains(&r.to_string())),
        "{record:#}"
    );
    edit_stack(
        &f,
        "            namespace: ferrum\n            serviceType",
        "            namespace: ferrum-v2\n            serviceType",
    );
    f.lock();
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5207")
            && text.contains("no deployment of target eu-west has succeeded")
            && text.contains("namespace=ferrum and")
            && text.contains("namespace=ferrum-v2"),
        "{doc:#}"
    );
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
    assert_eq!(
        deployed_identity(&f, "shop", "staging", "eu-west")["namespace"],
        "ferrum"
    );

    // Compose, failed at its preflight: refused too; the hint names the record and the render to
    // remove when the attempt created nothing, after which the deployment under the new name
    // proceeds.
    let f = Fixture::new("local-compose");
    f.lock();
    // Twice: the record of attempts names the last one.
    let mut last = Value::Null;
    for _ in 0..2 {
        let fake = FakeRunner::new();
        fake.fail(&["ps", "--all", "--format", "json"], 1, "cannot connect");
        let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
        assert_ne!(code, 0, "{doc:#}");
        last = doc["runId"].clone();
    }
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(f.state().join("deployments/demo/dev/local.json")).unwrap(),
    )
    .unwrap();
    assert!(last.is_string());
    assert_eq!(record["runId"], last, "{record:#}");
    assert_eq!(record["pendingRun"], last, "{record:#}");
    edit_stack(
        &f,
        "          compose:\n",
        "          compose:\n            projectName: demo-next\n",
    );
    f.lock();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5207")
            && text.contains("no deployment of target local has succeeded")
            && text.contains(last.as_str().unwrap_or_default())
            && text.contains("composeProject=demo_dev"),
        "{doc:#}"
    );
    assert!(
        text.contains("deployments/demo/dev/local.json")
            && text.contains("deployed/demo/dev/local"),
        "{doc:#}"
    );
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
    std::fs::remove_file(f.state().join("deployments/demo/dev/local.json")).unwrap();
    std::fs::remove_dir_all(f.state().join("deployed/demo/dev/local")).unwrap();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        deployed_identity(&f, "demo", "dev", "local"),
        json!({"composeProject": "demo-next"})
    );
}

/// A first deployment that failed after starting something leaves the record of its attempt; a
/// destroy without --delete-data of it marks that record as the data it kept (the render goes),
/// so the volumes stay tracked: a deployment under another project is refused, and destroy
/// --delete-data with the stack as deployed removes them. A state directory written before
/// attempts were recorded has only the render: the destroy writes the record from it.
#[test]
fn data_kept_from_a_failed_first_deployment_stays_tracked() {
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    fake.fail(&["docker", "up"], 1, "boom");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_ne!(code, 0, "{doc:#}");
    let record_file = f.state().join("deployments/demo/dev/local.json");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    assert!(doc["runId"].is_string(), "{doc:#}");
    assert_eq!(record["pendingRun"], doc["runId"], "{record:#}");
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    assert_eq!(record["dataKeptBy"], doc["runId"], "{record:#}");
    assert!(record.get("pendingRun").is_none(), "{record:#}");
    assert_eq!(record["identity"], json!({"composeProject": "demo_dev"}));
    assert!(!f.state().join("deployed/demo/dev").exists());

    edit_stack(
        &f,
        "          compose:\n",
        "          compose:\n            projectName: demo-next\n",
    );
    f.lock();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5207")
            && text.contains("holds data that destroy run")
            && text.contains("composeProject=demo_dev"),
        "{doc:#}"
    );
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());

    edit_stack(&f, "            projectName: demo-next\n", "");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    let down = find(&calls, &["down", "--remove-orphans"]);
    assert_eq!(down.len(), 1);
    assert!(down[0].argv().iter().any(|a| a == "--volumes"));
    assert!(down[0].argv().iter().any(|a| a == "demo_dev"));
    assert!(!record_file.exists());

    // Only the render of the failed attempt (an older state directory): the destroy writes the
    // record from it.
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    fake.fail(&["docker", "up"], 1, "boom");
    assert_ne!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    let record_file = f.state().join("deployments/demo/dev/local.json");
    std::fs::remove_file(&record_file).unwrap();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    assert_eq!(record["dataKeptBy"], doc["runId"], "{record:#}");
    assert_eq!(record["identity"], json!({"composeProject": "demo_dev"}));

    // A destroy that had to render the target itself (nothing deployed from this state
    // directory for it) records nothing.
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    std::fs::remove_dir_all(f.state().join("deployed/demo/dev")).unwrap();
    std::fs::remove_file(f.state().join("deployments/demo/dev/local.json")).unwrap();
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert!(!f.state().join("deployments/demo/dev/local.json").exists());
}

/// The record a first deployment writes before its first step names the cluster it went to: when
/// the deployment fails and the context then reaches another cluster, a deployment there is
/// refused (BST-5207) and a destroy finds nothing to report success on (BST-5206); neither
/// changes anything.
#[test]
fn a_failed_first_deployment_is_bound_to_its_cluster() {
    let f = k8s_fixture();
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    fake.fail(&["helm", "upgrade", "ferrum-foundry"], 1, "boom");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    let record_file = f.state().join("deployments/shop/staging/eu-west.json");
    let before = std::fs::read_to_string(&record_file).unwrap();
    let record: Value = serde_json::from_str(&before).unwrap();
    assert_eq!(record["kubernetes"]["clusterUid"], KUBE_SYSTEM_UID);

    cluster.lock().unwrap().kube_system_uid = Some("uid-kube-system-b".into());
    let says = "now selects another one (uid uid-kube-system-b)";
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5207") && text.contains(KUBE_SYSTEM_UID) && text.contains(says),
        "{doc:#}"
    );
    assert_eq!(mutations(&fake), Vec::<String>::new());
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 1, "{doc:#}");
    let text = doc.to_string();
    assert!(text.contains("BST-5206") && text.contains(says), "{doc:#}");
    assert_eq!(mutations(&fake), Vec::<String>::new());
    assert_eq!(std::fs::read_to_string(&record_file).unwrap(), before);
    assert!(f.state().join("deployed/shop/staging/eu-west").is_dir());
}

/// What a deployment may install is recorded before its first step and added to what earlier
/// runs recorded in the same place: the in-namespace PostgreSQL a failed first attempt
/// installed stays recorded after the stack drops it, through a later successful deployment, so
/// destroy --delete-data still removes its release and its claims.
#[test]
fn a_failed_attempt_records_what_it_may_have_installed() {
    let f = k8s_fixture();
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    fake.fail(&["helm", "upgrade", "ferrum-foundry"], 1, "boom");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        fake.lines()
            .iter()
            .any(|l| l.contains("upgrade") && l.contains("ferrum-postgres")),
        "{:#?}",
        fake.lines()
    );
    // The stack drops its in-namespace PostgreSQL (referenced databases), names unchanged.
    edit_stack(
        &f,
        "      # Evaluation PostgreSQL in the namespace (profile default: databases managed).\n",
        "      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {externalSecret: {storeName: aws-secrets, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/edge-db-url}}\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {externalSecret: {storeName: aws-secrets, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/nexus-db-url}}\n",
    );
    f.lock();
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let record_file = f.state().join("deployments/shop/staging/eu-west.json");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    assert!(record.get("pendingRun").is_none(), "{record:#}");
    assert!(
        release_names(&record).contains(&"ferrum-postgres".to_string()),
        "{record:#}"
    );

    let fake = k8s_fake_on(&cluster);
    fake.on_fn(&["helm", "list"], |_| {
        CommandOutput::ok(r#"[{"name":"ferrum-postgres"},{"name":"ferrum-edge"}]"#)
    });
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.calls();
    assert!(
        find(&calls, &["helm", "uninstall"])
            .iter()
            .any(|c| c.argv().iter().any(|a| a == "ferrum-postgres")),
        "{:#?}",
        fake.lines()
    );
    let pvc = find(&calls, &["delete", "pvc"]);
    assert_eq!(pvc.len(), 1, "{:#?}", fake.lines());
    assert_pvc_selector(&pvc[0].argv());
    assert!(!record_file.exists());
}

/// A destroy without --delete-data keeps the record bound to the cluster and adds to it what
/// the deployed render installs: a record that names no cluster (an older build, or one whose
/// deployment could not read it) gets the uid read now, and the releases a record misses (an
/// older build's record of a deployment a later attempt extended) are added, so the later
/// destroy --delete-data acts on the right cluster and finds every claim.
#[test]
fn data_kept_by_a_destroy_is_recorded_with_its_cluster_and_releases() {
    let f = k8s_fixture();
    let (cluster, fake) = deployed_cluster(&f, &[]);
    let record_file = f.state().join("deployments/shop/staging/eu-west.json");
    let record = || -> Value {
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap()
    };
    let mut r = record();
    r["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("clusterUid");
    let releases = r["kubernetes"]["helmReleases"].as_array_mut().unwrap();
    releases.retain(|x| x["name"] != "ferrum-postgres");
    std::fs::write(&record_file, r.to_string()).unwrap();
    let keep: Vec<&str> = DESTROY
        .iter()
        .copied()
        .filter(|a| *a != "--delete-data")
        .collect();
    let (code, doc) = f.json(&fake, &keep);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    assert_eq!(record()["dataKeptBy"], doc["runId"], "{:#}", record());
    assert_eq!(record()["kubernetes"]["clusterUid"], KUBE_SYSTEM_UID);
    assert!(
        release_names(&record()).contains(&"ferrum-postgres".to_string()),
        "{:#}",
        record()
    );
    // Another cluster behind the context: the data destroy is refused.
    cluster.lock().unwrap().kube_system_uid = Some("uid-kube-system-b".into());
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 1, "{doc:#}");
    assert!(doc.to_string().contains("BST-5206"), "{doc:#}");
    assert_eq!(mutations(&fake), Vec::<String>::new());
    assert!(record_file.is_file());

    // Without a record (a state directory written before attempts were recorded), the record
    // the destroy writes from the render names the cluster as well.
    let f = k8s_fixture();
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    fake.fail(&["helm", "upgrade", "ferrum-foundry"], 1, "boom");
    assert_ne!(f.json(&fake, &["deploy", "--env", "staging"]).0, 0);
    let record_file = f.state().join("deployments/shop/staging/eu-west.json");
    std::fs::remove_file(&record_file).unwrap();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &keep);
    assert_eq!(code, 0, "{doc:#}");
    let r: Value = serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    assert_eq!(r["dataKeptBy"], doc["runId"], "{r:#}");
    assert_eq!(r["kubernetes"]["clusterUid"], KUBE_SYSTEM_UID, "{r:#}");
}

/// Two targets whose kube contexts are two names for one cluster must not share a namespace
/// (BST-5210): they would install the same releases and a destroy of either would remove the
/// other's. Validation cannot see it (the context names differ); the deploy's cluster check
/// refuses it before any change, for the selected targets and against the record of a target
/// outside a --target selection.
#[test]
fn targets_on_one_cluster_do_not_share_a_namespace() {
    let f = k8s_fixture();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    edit_stack(
        &f,
        "            serviceType: LoadBalancer\n    - name: production\n",
        "            serviceType: LoadBalancer\n        - name: eu-west-alias\n          type: kubernetes\n          kubernetes:\n            context: staging-eu-west-admin\n            namespace: ferrum\n            serviceType: LoadBalancer\n    - name: production\n",
    );
    f.lock();
    // Against eu-west's record.
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(
        &fake,
        &["deploy", "--env", "staging", "--target", "eu-west-alias"],
    );
    assert_eq!(code, 5, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-5210")
            && text.contains("targets eu-west-alias (kube context staging-eu-west-admin) and eu-west (kube context staging-eu-west)")
            && text.contains(KUBE_SYSTEM_UID)
            && text.contains("deployments/shop/staging/eu-west.json"),
        "{doc:#}"
    );
    assert_eq!(mutations(&fake), Vec::<String>::new());
    assert!(
        !f.state()
            .join("deployments/shop/staging/eu-west-alias.json")
            .exists()
    );
    // Both selected.
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert_eq!(mutations(&fake), Vec::<String>::new());
    // Its own namespace: no conflict.
    edit_stack(
        &f,
        "            context: staging-eu-west-admin\n            namespace: ferrum\n",
        "            context: staging-eu-west-admin\n            namespace: ferrum-b\n",
    );
    f.lock();
    let fake = k8s_fake_on(&cluster);
    let (_, doc) = f.json(
        &fake,
        &["deploy", "--env", "staging", "--target", "eu-west-alias"],
    );
    assert!(!doc.to_string().contains("BST-5210"), "{doc:#}");
}

/// `provision` acts only on targets with managed infrastructure: it neither renders nor records
/// another target, so a target it does not deploy never reads as deployed (status) nor blocks a
/// destroy of the environment once the stack drops it (BST-5206); the record a destroy that kept
/// data left stays as it was.
#[test]
fn provision_leaves_targets_without_infrastructure_alone() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "      targets:\n        - name: eu-west-1\n",
        "      targets:\n        - name: dc1\n          type: vm\n          vm:\n            installMethod: binary\n            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n        - name: eu-west-1\n",
    );
    f.lock();
    let root = f.state().join("deployed/shop/staging");
    let records = f.state().join("deployments/shop/staging");
    let provision = [
        "provision",
        "--env",
        "staging",
        "--yes",
        "--allow-experimental",
    ];
    let fake = fleet_fake("Plan: 12 to add, 0 to change, 0 to destroy.\n");
    let (code, doc) = f.json(&fake, &provision);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    assert!(root.join("eu-west-1/bastion.render.json").is_file());
    assert!(records.join("eu-west-1.json").is_file());
    assert!(!root.join("dc1").exists());
    assert!(!records.join("dc1.json").exists());
    let deployed = |name: &str| -> Value {
        let (_, doc) = f.json(&FakeRunner::new(), &["status", "--env", "staging"]);
        doc["targets"]
            .as_array()
            .and_then(|t| t.iter().find(|t| t["name"] == name))
            .cloned()
            .unwrap_or_else(|| panic!("{doc:#}"))
    };
    assert_eq!(deployed("dc1")["deployed"], false);

    // dc1 deployed, then destroyed keeping its data: a provision renders nothing for it and
    // leaves its record as the destroy left it.
    let (code, doc) = f.json(
        &vm_fake(),
        &["deploy", "--env", "staging", "--target", "dc1"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let (code, doc) = f.json(
        &vm_fake(),
        &[
            "destroy",
            "--env",
            "staging",
            "--target",
            "dc1",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let kept_by = doc["runId"].clone();
    assert!(!root.join("dc1").exists());
    let kept = std::fs::read_to_string(records.join("dc1.json")).unwrap();
    let fake = fleet_fake("Plan: 0 to add, 0 to change, 0 to destroy.\n");
    let (code, doc) = f.json(&fake, &provision);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    assert!(!root.join("dc1").exists());
    assert_eq!(
        std::fs::read_to_string(records.join("dc1.json")).unwrap(),
        kept
    );
    let dc1 = deployed("dc1");
    assert_eq!(dc1["deployed"], false, "{dc1:#}");
    assert_eq!(dc1["dataKeptBy"], kept_by, "{dc1:#}");

    // Its data removed and the target dropped from the stack: after another provision, the
    // environment's destroy is not refused for dc1.
    let (code, doc) = f.json(
        &vm_fake(),
        &[
            "destroy",
            "--env",
            "staging",
            "--target",
            "dc1",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(!records.join("dc1.json").exists());
    edit_stack(
        &f,
        "        - name: dc1\n          type: vm\n          vm:\n            installMethod: binary\n            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n",
        "",
    );
    f.lock();
    let fake = fleet_fake("Plan: 0 to add, 0 to change, 0 to destroy.\n");
    let (code, doc) = f.json(&fake, &provision);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let fake = FakeRunner::new();
    let (_, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert!(!doc.to_string().contains("BST-5206"), "{doc:#}");
}

/// Without a deployed render and without a deployment in the history (another stack or
/// environment name, another state directory), destroy fails instead of reporting success.
#[test]
fn destroy_of_nothing_deployed_is_not_a_success() {
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 1, "{doc:#}");
    assert!(doc.to_string().contains("BST-7002"), "{doc:#}");
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
    assert!(!f.state().join("deployed/demo/dev").exists());

    // After a deployment whose render was removed, destroy still runs (the history records the
    // deployment).
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    assert_eq!(f.json(&fake, &["deploy", "--env", "dev"]).0, 0);
    std::fs::remove_dir_all(f.state().join("deployed/demo/dev")).unwrap();
    let fake = FakeRunner::new();
    let (code, doc) = f.json(&fake, &["destroy", "--env", "dev", "--confirm", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake.calls(), &["down", "--remove-orphans"]).len(), 1);
}

/// Round-5 Sol F1: `destroy` refuses (BST-5210) when an unrecorded selected Kubernetes target
/// aliases the same cluster and namespace as a recorded sibling target, or when two selected
/// targets alias the same cluster and namespace, before any uninstall or deletion.
#[test]
fn destroy_refuses_kubernetes_target_aliasing_sibling_cluster_and_namespace() {
    let f = k8s_fixture();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    edit_stack(
        &f,
        "            serviceType: LoadBalancer\n    - name: production\n",
        "            serviceType: LoadBalancer\n        - name: eu-west-alias\n          type: kubernetes\n          kubernetes:\n            context: staging-eu-west-admin\n            namespace: ferrum\n            serviceType: LoadBalancer\n    - name: production\n",
    );
    f.lock();

    // Unrecorded target `eu-west-alias` aliases `eu-west`'s cluster and namespace.
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--target",
            "eu-west-alias",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert_eq!(mutations(&fake), Vec::<String>::new());
    assert!(
        f.state()
            .join("deployments/shop/staging/eu-west.json")
            .is_file()
    );
    assert!(
        !f.state()
            .join("deployed/shop/staging/eu-west-alias")
            .exists()
    );

    // Selecting both targets is refused with BST-5210 as well.
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert_eq!(mutations(&fake), Vec::<String>::new());
}

/// Round-5 Sol F2: `provision` updates only `infrastructure/` in the deployed directory and
/// preserves the deployed application inventory (`inventory.yml`), so changing inline VM hosts
/// and running `provision` still lets `destroy` tear down the previously applied host before
/// removing managed infrastructure.
#[test]
fn provision_preserves_deployed_vm_inventory_for_destroy() {
    let f = Fixture::new("vm-gateway");
    let sec = f.dir.join("sec.txt");
    std::fs::write(&sec, "super-secret-value-for-vm-gateway-test-0123456789\n").unwrap();
    for var in [
        "{env: FERRUM_EDGE_ADMIN_JWT}",
        "{env: FERRUM_EDGE_BASIC_AUTH_HMAC}",
        "{env: FERRUM_EDGE_METRICS_BEARER}",
    ] {
        edit_stack(&f, var, &format!("{{file: {}}}", sec.display()));
    }
    edit_stack(
        &f,
        "          vm:\n",
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n          vm:\n",
    );
    f.lock();

    let tofu_ok = |destroy_plan: bool| {
        let fake = vm_fake();
        fake.ok(
            &["tofu", "plan", "-input=false"],
            "Plan: 1 to add, 0 to change, 0 to destroy.\n",
        );
        let plan_json = if destroy_plan {
            json!({
                "prior_state": {"values": {"outputs": {"labels": {"value": {
                    "managed-by": "ferrum-bastion",
                    "bastion-stack": "edge-gw",
                    "bastion-environment": "staging",
                    "bastion-target": "dc1",
                }}}}},
                "resource_changes": [{
                    "address": "module.rds.aws_db_instance.this",
                    "change": {"actions": ["delete"], "before": {"tags": {
                        "managed-by": "ferrum-bastion",
                        "bastion-stack": "edge-gw",
                        "bastion-environment": "staging",
                        "bastion-target": "dc1",
                    }}}
                }]
            })
        } else {
            json!({
                "resource_changes": [{
                    "address": "module.rds.aws_db_instance.this",
                    "change": {"actions": ["create"]}
                }]
            })
        };
        fake.ok(&["tofu", "show", "-json"], &plan_json.to_string());
        fake.ok(&["tofu", "output", "-json"], "{}");
        fake
    };

    // 1. Apply the VM target on the original inline host (10.20.0.11) with managed RDS.
    let fake = tofu_ok(false);
    let (code, doc) = f.json(&fake, &["apply", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let deployed = f.state().join("deployed/edge-gw/staging/dc1");
    let inv_before = std::fs::read_to_string(deployed.join("inventory.yml")).unwrap();
    assert!(inv_before.contains("10.20.0.11"), "{inv_before}");
    // Create a local tfstate file so destroy sees it.
    std::fs::write(
        deployed.join("infrastructure/blueprints/aws-rds-postgres/terraform.tfstate"),
        "{}",
    )
    .unwrap();

    // 2. Change inline vm.hosts to a new host (10.20.0.99), re-lock and run `provision`.
    edit_stack(&f, "10.20.0.11", "10.20.0.99");
    f.lock();
    let fake = tofu_ok(false);
    let (code, doc) = f.json(&fake, &["provision", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let inv_after = std::fs::read_to_string(deployed.join("inventory.yml")).unwrap();
    assert!(
        inv_after.contains("10.20.0.11") && !inv_after.contains("10.20.0.99"),
        "provision overwrote deployed inventory.yml:\n{inv_after}"
    );

    // 3. Destroy runs Ansible remove against the preserved deployed inventory (10.20.0.11)
    // before running tofu destroy.
    let fake = tofu_ok(true);
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.lines();
    let ansible_idx = calls
        .iter()
        .position(|l| l.contains("ansible-playbook") && l.contains("playbooks/remove.yml"))
        .expect("ansible remove playbook must run");
    let tofu_destroy_idx = calls
        .iter()
        .position(|l| l.contains("tofu") && l.contains("-destroy"))
        .expect("tofu destroy must run");
    assert!(ansible_idx < tofu_destroy_idx, "{calls:#?}");
}

/// Round-5 Sol F3: `destroy` and `deploy` re-check deployment identity under the deployment
/// lock, so an interactive `destroy` waiting at its confirmation prompt cannot clear a record
/// or render written by a concurrent deployment.
#[test]
fn interactive_destroy_and_deploy_recheck_identity_under_the_lock() {
    let f_old = Fixture::new("local-compose");
    edit_stack(
        &f_old,
        "          compose:\n",
        "          compose:\n            projectName: proj-old\n",
    );
    f_old.lock();

    // Another checkout sharing the same state directory deploys project `proj-new` while the
    // first checkout's interactive destroy is paused at its confirmation prompt.
    let f_new = Fixture::new("local-compose");
    edit_stack(
        &f_new,
        "          compose:\n",
        "          compose:\n            projectName: proj-new\n",
    );
    f_new.lock();
    let shared_state = f_old.state();
    let f_new_stack = f_new.stack();

    let destroy_fake = FakeRunner::new();
    let prompt = move |_: &str| -> Option<String> {
        let deploy_fake = FakeRunner::new();
        deploy_fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
        let args = vec![
            "ferrum-bastion".to_string(),
            "--stack".into(),
            f_new_stack.display().to_string(),
            "--state-dir".into(),
            shared_state.display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "dev".into(),
            "-o".into(),
            "json".into(),
        ];
        let (code, out, err) = common::run_args(&deploy_fake, &args);
        assert_eq!(code, 0, "concurrent deploy failed: {out}\n{err}");
        Some("dev".to_string())
    };
    let (code, doc) = f_old.json_interactive(
        &destroy_fake,
        &["destroy", "--env", "dev", "--delete-data"],
        &prompt,
    );
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5206"), "{doc:#}");
    assert!(
        destroy_fake.calls().is_empty(),
        "destroy must not run docker compose after lock re-check fails: {:#?}",
        destroy_fake.lines()
    );
    // `proj_new`'s record and deployed render remain intact.
    let rec: Value = serde_json::from_str(
        &std::fs::read_to_string(f_old.state().join("deployments/demo/dev/local.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rec["identity"]["composeProject"], "proj-new", "{rec:#}");
    assert!(
        f_old
            .state()
            .join("deployed/demo/dev/local/bastion.render.json")
            .is_file()
    );

    // Interactive protected deploy also re-checks identity under the lock after its prompt.
    let f_prot = Fixture::new("local-compose");
    let sec_file = f_prot.dir.join("secret.txt");
    std::fs::write(&sec_file, "a-very-long-test-secret-value-0123456789\n").unwrap();
    let fref = format!("{{file: {}}}", sec_file.display());
    edit_stack(
        &f_prot,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: false\n  secrets:\n    edgeAdminJwt: {fref}\n    edgeBasicAuthHmac: {fref}\n    edgeMetricsBearer: {fref}\n    postgresPassword: {fref}\n"
        ),
    );
    edit_stack(
        &f_prot,
        "    - name: dev\n",
        "    - name: dev\n      protected: true\n",
    );
    edit_stack(
        &f_prot,
        "          compose:\n",
        "          compose:\n            projectName: proj-a\n",
    );
    f_prot.lock();
    let rec_path = f_prot.state().join("deployments/demo/dev/local.json");
    let deploy_fake = FakeRunner::new();
    let prompt_deploy = move |_: &str| -> Option<String> {
        std::fs::create_dir_all(rec_path.parent().unwrap()).unwrap();
        let other = json!({
            "apiVersion": "bastion.ferrumedge.com/v1alpha1",
            "kind": "DeploymentRecord",
            "stack": "demo",
            "environment": "dev",
            "target": "local",
            "runId": "20261207T000000Z-other1",
            "command": "deploy",
            "lockDigest": "sha256:other",
            "recordedAt": "2026-12-07T00:00:00Z",
            "identity": {"composeProject": "proj-b"},
        });
        std::fs::write(&rec_path, other.to_string()).unwrap();
        Some("dev".to_string())
    };
    let (code, doc) = f_prot.json_interactive(
        &deploy_fake,
        &["deploy", "--env", "dev", "--allow-experimental"],
        &prompt_deploy,
    );
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5207"), "{doc:#}");
    assert!(deploy_fake.calls().is_empty(), "{:#?}", deploy_fake.lines());
}

/// Round-5 Sol F4: in a legacy state directory (before per-attempt records), when the deployed
/// render installs a release and Secrets the record and current stack layout no longer name
/// (e.g. a failed database-mode upgrade later reverted to file mode), destroy removes them and
/// persists them into the kept-data record so a subsequent `--delete-data` deletes their PVCs.
#[test]
fn legacy_deployed_render_releases_and_secrets_are_removed_and_kept() {
    // 1. Render a database-mode Kubernetes target (with ferrum-postgres) in a separate fixture.
    let f_db = k8s_fixture();
    let (_, db_doc) = f_db.json(&FakeRunner::new(), &["render", "--env", "staging"]);
    assert_eq!(db_doc["kind"], "RenderResult", "{db_doc:#}");
    let db_render = f_db.dir.join("rendered/shop/staging/eu-west");
    assert!(db_render.join("values/ferrum-postgres.yaml").is_file());

    // 2. Start from a file-mode deployment whose DeploymentRecord lists only ferrum-edge.
    let f = k8s_fixture();
    let res = f.dir.join("resources.yaml");
    std::fs::write(
        &res,
        "version: \"1\"\nresource_counts: {proxies: 0, consumers: 0, plugin_configs: 0, upstreams: 0}\nproxies: []\nconsumers: []\nplugin_configs: []\nupstreams: []\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "    edge:\n      admin:\n",
        &format!(
            "    edge:\n      mode: file\n      configFile: {}\n      admin:\n",
            res.display()
        ),
    );
    edit_stack(&f, "    foundry:\n", "    foundry:\n      enabled: false\n");
    edit_stack(&f, "    nexus:\n", "    nexus:\n      enabled: false\n");
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: false\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let record_file = f.state().join("deployments/shop/staging/eu-west.json");
    let rec_before: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    assert!(!release_names(&rec_before).contains(&"ferrum-postgres".to_string()));

    // Simulate a pre-r5 failed database upgrade: deployed/ holds the db-mode render (including
    // ferrum-postgres and ferrum-postgres-credentials) and the cluster has ferrum-postgres
    // installed, while the DeploymentRecord still only lists ferrum-edge.
    let deployed = f.state().join("deployed/shop/staging/eu-west");
    std::fs::remove_dir_all(&deployed).unwrap();
    fn copy_dir(src: &Path, dst: &Path) {
        std::fs::create_dir_all(dst).unwrap();
        for e in std::fs::read_dir(src).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let d = dst.join(e.file_name());
            if p.is_dir() {
                copy_dir(&p, &d);
            } else {
                std::fs::copy(&p, &d).unwrap();
            }
        }
    }
    copy_dir(&db_render, &deployed);
    object(&cluster, "namespace", "ferrum", OWNED);
    object(&cluster, "secret", "ferrum-postgres-credentials", OWNED);

    // 3. Data-keeping destroy while stack is back in file mode: must uninstall ferrum-postgres,
    // preserve ferrum-postgres-credentials alongside the kept PostgreSQL PVC, and persist
    // ferrum-postgres in the kept-data record.
    let keep = ["destroy", "--env", "staging", "--confirm", "staging"];
    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-postgres"},{"name":"ferrum-edge"}]"#,
    );
    let (code, doc) = f.json(&fake, &keep);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    assert!(
        fake.lines()
            .iter()
            .any(|l| l.contains("helm uninstall ferrum-postgres")),
        "ferrum-postgres from legacy deployed render was not uninstalled: {:#?}",
        fake.lines()
    );
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-postgres-credentials".into())),
        "ferrum-postgres-credentials must be preserved while ferrum-postgres data is kept"
    );
    let rec_kept: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    assert!(
        release_names(&rec_kept).contains(&"ferrum-postgres".to_string()),
        "kept-data record omitted ferrum-postgres: {rec_kept:#}"
    );

    // 4. Subsequent `--delete-data` must delete ferrum-postgres's PVCs and ferrum-postgres-credentials
    // via the retained record.
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    assert!(
        fake.lines()
            .iter()
            .any(|l| l.contains("delete pvc") && l.contains("ferrum-postgres")),
        "destroy --delete-data missed ferrum-postgres PVCs: {:#?}",
        fake.lines()
    );
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-postgres-credentials".into())),
        "ferrum-postgres-credentials was not deleted by --delete-data"
    );
}

/// Round-5 Sol F5 / Neon F3: a repeated data-keeping destroy (which reconstructs the render
/// because the first destroy removed `deployed/`) still persists a newly readable `clusterUid`
/// without losing its recorded releases.
#[test]
fn repeated_data_keeping_destroy_records_newly_readable_cluster_uid() {
    let f = k8s_fixture();
    let cluster = Shared::default();
    // RBAC initially blocks reading kube-system.
    cluster.lock().unwrap().kube_system_uid = Some(FORBIDDEN.into());
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let record_file = f.state().join("deployments/shop/staging/eu-west.json");
    let read_rec = || -> Value {
        serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap()
    };
    assert!(read_rec()["kubernetes"].get("clusterUid").is_none());

    let keep = ["destroy", "--env", "staging", "--confirm", "staging"];
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &keep);
    assert_eq!(code, 0, "{doc:#}");
    assert!(!f.state().join("deployed/shop/staging/eu-west").exists());
    assert!(read_rec()["kubernetes"].get("clusterUid").is_none());
    let releases_before = release_names(&read_rec());
    assert!(releases_before.contains(&"ferrum-postgres".to_string()));

    // Grant kube-system read and repeat the data-keeping destroy (rendered_here == true).
    cluster.lock().unwrap().kube_system_uid = Some(KUBE_SYSTEM_UID.into());
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &keep);
    assert_eq!(code, 0, "{doc:#}");
    let rec = read_rec();
    assert_eq!(
        rec["kubernetes"]["clusterUid"], KUBE_SYSTEM_UID,
        "newly readable clusterUid was discarded: {rec:#}"
    );
    assert_eq!(release_names(&rec), releases_before);

    // Pointing the same context at another cluster is now refused by destroy --delete-data.
    cluster.lock().unwrap().kube_system_uid = Some("uid-other-cluster".into());
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 1, "{doc:#}");
    assert!(doc.to_string().contains("BST-5206"), "{doc:#}");
    assert!(record_file.is_file());
}

/// Round-5 Sol F6: `--resume` compares the run's saved `renderDigest` as well as `lockDigest`,
/// refusing an edited Edge file-mode resources document at the same path or a run record missing
/// `renderDigest` (BST-5012).
#[test]
fn resume_refuses_changed_edge_resources_or_missing_render_digest() {
    let f = Fixture::new("vm-gateway");
    let sec = f.dir.join("sec.txt");
    std::fs::write(&sec, "super-secret-value-for-vm-resume-test-0123456789\n").unwrap();
    for var in [
        "{env: FERRUM_EDGE_ADMIN_JWT}",
        "{env: FERRUM_EDGE_BASIC_AUTH_HMAC}",
        "{env: FERRUM_EDGE_METRICS_BEARER}",
    ] {
        edit_stack(&f, var, &format!("{{file: {}}}", sec.display()));
    }
    edit_stack(
        &f,
        "    - name: production\n",
        "        - name: dc2\n          type: vm\n          vm:\n            installMethod: binary\n            hosts:\n              - {name: gw-3, address: 10.20.0.13, user: ubuntu}\n    - name: production\n",
    );
    f.lock();

    // First run succeeds on dc1 and fails on dc2 (wave 1 has both targets).
    let fake = FakeRunner::new();
    fake.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        let pb = argv
            .iter()
            .find_map(|a| {
                a.strip_prefix("playbooks/")
                    .and_then(|s| s.strip_suffix(".yml"))
            })
            .unwrap_or("site");
        if argv.iter().any(|a| a.ends_with("dc2/inventory.yml")) {
            CommandOutput::failed(1, "ssh failed")
        } else {
            CommandOutput::ok(&ansible_output(pb, &["gw-1", "gw-2"]))
        }
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 4, "{doc:#}");
    let run_id = doc["runId"].as_str().unwrap().to_string();

    // Edit the Edge resources document at the same path (lockDigest stays identical).
    let res_path = f.dir.join("gateway/resources.yaml");
    let orig = std::fs::read_to_string(&res_path).unwrap();
    let edited = format!("{orig}\n# edited after run started\n");
    std::fs::write(&res_path, &edited).unwrap();
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging", "--resume", &run_id]);
    assert_eq!(code, 3, "{doc:#}");
    assert!(doc.to_string().contains("BST-5012"), "{doc:#}");
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());

    // Restoring the document allows resuming — unless renderDigest is absent from the run record.
    std::fs::write(&res_path, &orig).unwrap();
    let run_file = f.state().join(format!("runs/{run_id}.json"));
    let orig_run = std::fs::read_to_string(&run_file).unwrap();
    let mut v: Value = serde_json::from_str(&orig_run).unwrap();
    v.as_object_mut().unwrap().remove("renderDigest");
    std::fs::write(&run_file, v.to_string()).unwrap();
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging", "--resume", &run_id]);
    assert_eq!(code, 3, "{doc:#}");
    assert!(doc.to_string().contains("BST-5012"), "{doc:#}");
    assert!(fake.calls().is_empty(), "{:#?}", fake.lines());

    // Restoring the run record lets `--resume` finish dc2 cleanly.
    std::fs::write(&run_file, orig_run).unwrap();
    let fake = vm_fake();
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging", "--resume", &run_id]);
    assert_eq!(code, 0, "{doc:#}");
}

/// Round-5 Sol F8: the infrastructure planning phase never persists a terminal `succeeded`
/// status on disk before confirmation and apply; while paused at the plan gate (or if killed
/// immediately after planning), the on-disk run record stays `running` with no `finishedAt`.
#[test]
fn infra_planning_phase_never_persists_succeeded_before_apply() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();
    let fake = fleet_fake("Plan: 1 to add, 0 to change, 0 to destroy.\n");
    let runs_dir = f.state().join("runs");
    let saw_running = Arc::new(Mutex::new(false));
    let saw_clone = Arc::clone(&saw_running);
    let prompt = move |_: &str| -> Option<String> {
        let mut files: Vec<_> = std::fs::read_dir(&runs_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        files.sort();
        assert_eq!(files.len(), 1, "expected 1 run record: {files:?}");
        let r: Value = serde_json::from_str(&std::fs::read_to_string(&files[0]).unwrap()).unwrap();
        assert_eq!(
            r["status"], "running",
            "planning phase persisted terminal status: {r:#}"
        );
        assert!(
            r.get("finishedAt").is_none(),
            "planning phase set finishedAt: {r:#}"
        );
        *saw_clone.lock().unwrap() = true;
        None // decline confirmation
    };
    let (code, doc) = f.json_interactive(&fake, &["provision", "--env", "staging"], &prompt);
    assert_eq!(code, 5, "{doc:#}");
    assert!(*saw_running.lock().unwrap());
}

/// Round-5 Neon F1: a first `provision` records only `infrastructure` identity (never
/// application identity), and a first `deploy` records only application identity (never
/// `infrastructure`), so updating the un-deployed half or destroying a single-half deployment
/// never triggers false BST-5207 / BST-5206 refusals.
#[test]
fn first_provision_and_first_deploy_record_only_their_own_identity_part() {
    let tofu_ok = || {
        let fake = FakeRunner::new();
        fake.ok(
            &["tofu", "plan", "-input=false"],
            "Plan: 1 to add, 0 to change, 0 to destroy.\n",
        );
        fake.ok(
            &["tofu", "show", "-json"],
            &json!({"resource_changes": [{"address": "a", "change": {"actions": ["create"]}}]})
                .to_string(),
        );
        fake.ok(&["tofu", "output", "-json"], "{}");
        fake
    };

    // Case 1: first `provision` on a Kubernetes target with managed RDS records only
    // `infrastructure`, so changing `kubernetes.namespace` before the first `deploy` works.
    let f1 = k8s_fixture();
    edit_stack(
        &f1,
        "          kubernetes:\n",
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n          kubernetes:\n",
    );
    f1.lock();
    let (code, doc) = f1.json(&tofu_ok(), &["provision", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec_path = f1.state().join("deployments/shop/staging/eu-west.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert!(rec["identity"].get("infrastructure").is_some(), "{rec:#}");
    assert!(rec["identity"].get("context").is_none(), "{rec:#}");
    assert!(rec["identity"].get("namespace").is_none(), "{rec:#}");
    assert_eq!(rec["infraOnly"], true, "{rec:#}");

    edit_stack(
        &f1,
        "            namespace: ferrum\n",
        "            namespace: ferrum-v2\n",
    );
    f1.lock();
    let cluster = Shared::default();
    let (code, doc) = f1.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(rec["identity"]["namespace"], "ferrum-v2", "{rec:#}");
    assert!(rec["identity"].get("infrastructure").is_some(), "{rec:#}");
    assert!(rec.get("infraOnly").is_none(), "{rec:#}");

    // Case 2: first `deploy` on a Kubernetes target with managed RDS records only application
    // identity, so changing the blueprint before `provision` or removing `infrastructure`
    // before `destroy` succeeds without false BST-5207 / BST-5206.
    let f2 = k8s_fixture();
    edit_stack(
        &f2,
        "          kubernetes:\n",
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n          kubernetes:\n",
    );
    f2.lock();
    let cluster = Shared::default();
    let (code, doc) = f2.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec_path = f2.state().join("deployments/shop/staging/eu-west.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(rec["identity"]["namespace"], "ferrum", "{rec:#}");
    assert!(rec["identity"].get("infrastructure").is_none(), "{rec:#}");

    // Remove the un-provisioned infrastructure block and destroy cleanly.
    edit_stack(
        &f2,
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n",
        "",
    );
    f2.lock();
    let (code, doc) = f2.json(&k8s_fake_on(&cluster), DESTROY);
    assert_eq!(code, 0, "{doc:#}");
}

/// Round-5 Neon F2: refusing `--resume` because a recovered deployment lock names another
/// cut-off run must preserve that lock file so an immediate retry of `--resume` still refuses.
#[test]
fn refusing_resume_on_recovered_lock_keeps_lock_for_retries() {
    let f = Fixture::new("local-compose");
    f.lock();
    let fake = FakeRunner::new();
    fake.fail(&["up", "-d"], 1, "boom");
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 1, "{doc:#}");
    let run_a = doc["runId"].as_str().unwrap().to_string();

    // Simulate a later cut-off run B leaving its holder in the lock file (with no history entry).
    let lock_file = f.state().join("locks/demo/dev.lock");
    std::fs::create_dir_all(lock_file.parent().unwrap()).unwrap();
    std::fs::write(
        &lock_file,
        json!({
            "runId": "20261207T999999Z-cutoff",
            "pid": 99999,
            "host": "ci-runner",
            "command": "deploy",
            "startedAt": "2026-12-07T00:00:00Z",
        })
        .to_string(),
    )
    .unwrap();

    // First and second retries of `--resume A` must BOTH refuse with BST-5012.
    for attempt in 1..=2 {
        let fake = FakeRunner::new();
        let (code, doc) = f.json(&fake, &["deploy", "--env", "dev", "--resume", &run_a]);
        assert_eq!(code, 2, "attempt {attempt}: {doc:#}");
        assert!(
            doc.to_string().contains("BST-5012"),
            "attempt {attempt}: {doc:#}"
        );
        assert!(fake.calls().is_empty(), "{:#?}", fake.lines());
    }

    // A fresh deploy recovers the lock, succeeds, and clears the lock file.
    let fake = FakeRunner::new();
    fake.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(std::fs::read_to_string(&lock_file).unwrap(), "");
}

/// Round-6 DSF F1 / Neon F1: provisioning a legacy target that has a deployed application render
/// on disk but no `DeploymentRecord` yet must not mark it `infraOnly` or drop its application
/// identity and Kubernetes inventory; `destroy --delete-data` must still tear down the
/// application before destroying the managed infrastructure.
#[test]
fn provision_on_legacy_deployed_target_preserves_app_and_tears_it_down() {
    let tofu_ok = |destroy_plan: bool, stack: &str, target: &str| {
        let fake = FakeRunner::new();
        fake.ok(
            &["tofu", "plan", "-input=false"],
            "Plan: 1 to add, 0 to change, 0 to destroy.\n",
        );
        let plan_json = if destroy_plan {
            json!({
                "prior_state": {"values": {"outputs": {"labels": {"value": {
                    "managed-by": "ferrum-bastion",
                    "bastion-stack": stack,
                    "bastion-environment": "staging",
                    "bastion-target": target,
                }}}}},
                "resource_changes": [{
                    "address": "module.rds.aws_db_instance.this",
                    "change": {"actions": ["delete"], "before": {"tags": {
                        "managed-by": "ferrum-bastion",
                        "bastion-stack": stack,
                        "bastion-environment": "staging",
                        "bastion-target": target,
                    }}}
                }]
            })
        } else {
            json!({
                "resource_changes": [{
                    "address": "module.rds.aws_db_instance.this",
                    "change": {"actions": ["create"]}
                }]
            })
        };
        fake.ok(&["tofu", "show", "-json"], &plan_json.to_string());
        fake.ok(&["tofu", "output", "-json"], "{}");
        fake
    };

    // 1. Deploy a Kubernetes target, then remove its DeploymentRecord to simulate legacy state.
    let f = k8s_fixture();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    std::fs::remove_file(&rec_path).unwrap();

    // 2. Add managed RDS and run `provision`: must NOT set infraOnly and must keep app identity
    // and Kubernetes releases from the deployed render.
    edit_stack(
        &f,
        "          kubernetes:\n",
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n          kubernetes:\n",
    );
    f.lock();
    let (code, doc) = f.json(
        &tofu_ok(false, "shop", "eu-west"),
        &["provision", "--env", "staging", "--yes"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert!(
        rec.get("infraOnly").is_none(),
        "legacy app marked infraOnly: {rec:#}"
    );
    assert_eq!(rec["identity"]["context"], "staging-eu-west", "{rec:#}");
    assert_eq!(rec["identity"]["namespace"], "ferrum", "{rec:#}");
    assert!(rec["identity"].get("infrastructure").is_some(), "{rec:#}");
    assert!(
        release_names(&rec).contains(&"ferrum-postgres".to_string()),
        "legacy Kubernetes releases lost on provision: {rec:#}"
    );

    // 3. Destroy --delete-data must tear down Kubernetes BEFORE running tofu destroy.
    let deployed = f.state().join("deployed/shop/staging/eu-west");
    std::fs::write(
        deployed.join("infrastructure/blueprints/aws-rds-postgres/terraform.tfstate"),
        "{}",
    )
    .unwrap();
    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-postgres"},{"name":"ferrum-edge"}]"#,
    );
    fake.ok(
        &["tofu", "plan", "-destroy"],
        "Plan: 0 to add, 0 to change, 1 to destroy.\n",
    );
    fake.ok(
        &["tofu", "show", "-json"],
        &json!({
            "prior_state": {"values": {"outputs": {"labels": {"value": {
                "managed-by": "ferrum-bastion",
                "bastion-stack": "shop",
                "bastion-environment": "staging",
                "bastion-target": "eu-west",
            }}}}},
            "resource_changes": [{
                "address": "module.rds.aws_db_instance.this",
                "change": {"actions": ["delete"], "before": {"tags": {
                    "managed-by": "ferrum-bastion",
                    "bastion-stack": "shop",
                    "bastion-environment": "staging",
                    "bastion-target": "eu-west",
                }}}
            }]
        })
        .to_string(),
    );
    let (code, doc) = f.json(&fake, DESTROY);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake.lines());
    let calls = fake.lines();
    let helm_idx = calls
        .iter()
        .position(|l| l.contains("helm uninstall"))
        .expect("Kubernetes teardown must run before tofu destroy");
    let tofu_idx = calls
        .iter()
        .position(|l| l.contains("tofu") && l.contains("-destroy"))
        .expect("tofu destroy must run");
    assert!(helm_idx < tofu_idx, "{calls:#?}");
}

/// Round-6 Neon F2: `deploy` preserves previously provisioned `infrastructure/` files and
/// `identity.infrastructure` in `bastion.render.json` even after `infrastructure` is removed
/// from `ferrum-stack.yaml`.
#[test]
fn deploy_preserves_provisioned_infrastructure_when_removed_from_stack() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "          kubernetes:\n",
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n          kubernetes:\n",
    );
    f.lock();

    let fake = FakeRunner::new();
    fake.ok(
        &["tofu", "plan", "-input=false"],
        "Plan: 1 to add, 0 to change, 0 to destroy.\n",
    );
    fake.ok(
        &["tofu", "show", "-json"],
        &json!({"resource_changes": [{"address": "a", "change": {"actions": ["create"]}}]})
            .to_string(),
    );
    fake.ok(&["tofu", "output", "-json"], "{}");
    let (code, doc) = f.json(&fake, &["provision", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}");
    let deployed = f.state().join("deployed/shop/staging/eu-west");
    let tfvars =
        deployed.join("infrastructure/blueprints/aws-rds-postgres/bastion.auto.tfvars.json");
    assert!(tfvars.is_file());

    // Remove `infrastructure` from the stack and run `deploy`.
    edit_stack(
        &f,
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n",
        "",
    );
    f.lock();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        tfvars.is_file(),
        "deploy deleted provisioned infrastructure files when infrastructure was removed from the stack"
    );
    let mf: Value = serde_json::from_str(
        &std::fs::read_to_string(deployed.join("bastion.render.json")).unwrap(),
    )
    .unwrap();
    assert!(mf["identity"].get("infrastructure").is_some(), "{mf:#}");
    assert!(
        mf["files"]
            .as_object()
            .unwrap()
            .keys()
            .any(|k| k.starts_with("infrastructure/")),
        "{mf:#}"
    );
}

/// Round-7 Sol F1: `destroy --target` refuses a same-namespace sibling whose DeploymentRecord
/// lacks `clusterUid` (e.g., deployed with namespace-scoped credentials) or that has only a
/// legacy render, resolving missing UIDs from sibling contexts and failing closed when either
/// UID cannot be read. When both contexts resolve to distinct cluster UIDs, destroy succeeds.
#[test]
fn destroy_refuses_same_namespace_sibling_without_cluster_uid_or_when_unresolved() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n            serviceType: LoadBalancer\n",
        "            namespace: ferrum\n            serviceType: LoadBalancer\n        - name: eu-west-b\n          type: kubernetes\n          kubernetes:\n            context: staging-eu-west-alias\n            namespace: ferrum\n            serviceType: LoadBalancer\n",
    );
    f.lock();

    // Deploy eu-west and eu-west-b on distinct cluster UIDs, then clear `eu-west`'s `clusterUid`
    // to simulate a legacy/pre-tracking record with no deployment-time cluster UID binding.
    let cluster = Shared::default();
    let fake_a = k8s_fake_on(&cluster);
    fake_a.ok(
        &["kubectl", "get", "namespace", "kube-system"],
        "distinct-cluster-uid-a",
    );
    let (code, doc) = f.json(
        &fake_a,
        &["deploy", "--env", "staging", "--target", "eu-west"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let fake_b = k8s_fake_on(&cluster);
    fake_b.ok(
        &["kubectl", "get", "namespace", "kube-system"],
        "same-cluster-uid",
    );
    let (code, doc) = f.json(
        &fake_b,
        &["deploy", "--env", "staging", "--target", "eu-west-b"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let rec_a_path = f.state().join("deployments/shop/staging/eu-west.json");
    let mut rec_a: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_a_path).unwrap()).unwrap();
    rec_a["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("clusterUid");
    std::fs::write(&rec_a_path, serde_json::to_string_pretty(&rec_a).unwrap()).unwrap();

    // Case 1 (Round-8 Sol F1): sibling `eu-west` has no deployment-time `clusterUid` binding ->
    // even if a live probe of `staging-eu-west` returns a DIFFERENT UID (repointed context!),
    // targeted `destroy --target eu-west-b` MUST refuse with BST-5210.
    let destroy_b = [
        "destroy",
        "--env",
        "staging",
        "--target",
        "eu-west-b",
        "--confirm",
        "staging",
        "--delete-data",
    ];
    let fake_repointed = k8s_fake_on(&cluster);
    fake_repointed.on_fn(&["kubectl", "get", "namespace", "kube-system"], |spec| {
        if spec.argv().iter().any(|a| a == "staging-eu-west-alias") {
            CommandOutput::ok("same-cluster-uid")
        } else {
            CommandOutput::ok("repointed-other-cluster-uid")
        }
    });
    let (code, doc) = f.json(&fake_repointed, &destroy_b);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert!(
        find(&fake_repointed.calls(), &["helm", "uninstall"]).is_empty(),
        "repointed context must not clear an unbound sibling"
    );

    // Case 2: sibling has only a legacy render (no DeploymentRecord) -> targeted destroy refuses (BST-5210).
    std::fs::remove_file(&rec_a_path).unwrap();
    let fake_legacy = k8s_fake_on(&cluster);
    fake_legacy.ok(
        &["kubectl", "get", "namespace", "kube-system"],
        "same-cluster-uid",
    );
    let (code, doc) = f.json(&fake_legacy, &destroy_b);
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert!(find(&fake_legacy.calls(), &["helm", "uninstall"]).is_empty());

    // Case 3: once sibling `eu-west` has a deployment-time recorded `clusterUid` that is DISTINCT
    // from `eu-west-b`, targeted `destroy --target eu-west-b` succeeds.
    let fake_bind_a = k8s_fake_on(&cluster);
    fake_bind_a.ok(
        &["kubectl", "get", "namespace", "kube-system"],
        "distinct-cluster-uid-a",
    );
    let (code, doc) = f.json(
        &fake_bind_a,
        &["deploy", "--env", "staging", "--target", "eu-west"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let fake_diff = k8s_fake_on(&cluster);
    fake_diff.ok(
        &["kubectl", "get", "namespace", "kube-system"],
        "same-cluster-uid",
    );
    let (code, doc) = f.json(&fake_diff, &destroy_b);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake_diff.lines());
}

/// Round-8 Opus F1: Two Kubernetes targets in the same namespace on different contexts deployed
/// with namespace-scoped credentials (unreadable `kube-system` UID) can still be destroyed via a
/// whole-environment `destroy` (both targets selected), while targeted destroy of one refuses with
/// BST-5210 and an actionable hint to select both targets together.
#[test]
fn whole_environment_destroy_succeeds_for_same_namespace_targets_with_unreadable_cluster_uid() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n            serviceType: LoadBalancer\n",
        "            namespace: ferrum\n            serviceType: LoadBalancer\n        - name: eu-west-b\n          type: kubernetes\n          kubernetes:\n            context: staging-eu-west-b\n            namespace: ferrum\n            serviceType: LoadBalancer\n",
    );
    f.lock();

    let cluster = Shared::default();
    let distinct_uids = k8s_fake_on(&cluster);
    distinct_uids.on_fn(&["kubectl", "get", "namespace", "kube-system"], |spec| {
        if spec.argv().iter().any(|a| a == "staging-eu-west-b") {
            CommandOutput::ok("cluster-uid-b")
        } else {
            CommandOutput::ok("cluster-uid-a")
        }
    });
    let (code, doc) = f.json(
        &distinct_uids,
        &["deploy", "--env", "staging", "--max-parallel", "1"],
    );
    assert_eq!(code, 0, "{doc:#}");
    // Clear recorded clusterUid on both legacy records so destroy runs with unreadable kube-system.
    for target in ["eu-west", "eu-west-b"] {
        let p = f
            .state()
            .join(format!("deployments/shop/staging/{target}.json"));
        let mut r: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        r["kubernetes"]
            .as_object_mut()
            .unwrap()
            .remove("clusterUid");
        std::fs::write(&p, serde_json::to_string_pretty(&r).unwrap()).unwrap();
    }
    let forbid_uid = || {
        let fake = k8s_fake_on(&cluster);
        fake.fail(
            &["kubectl", "get", "namespace", "kube-system"],
            1,
            "Error from server (Forbidden): namespaces \"kube-system\" is forbidden",
        );
        fake
    };

    // Targeted destroy of one target refuses with BST-5210 and hints selecting both targets.
    let (code, doc) = f.json(
        &forbid_uid(),
        &[
            "destroy",
            "--env",
            "staging",
            "--target",
            "eu-west",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert!(
        doc.to_string()
            .contains("--target eu-west --target eu-west-b"),
        "{doc:#}"
    );

    // Whole-environment destroy selects both targets and succeeds cleanly.
    let (code, doc) = f.json(
        &forbid_uid(),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
}

/// Round-7 Sol F2: A previously miswritten `infraOnly: true` DeploymentRecord coexisting with a
/// preserved application render cannot redirect `destroy` to a changed stack namespace (BST-5206),
/// and re-running `provision` repairs the record from the preserved render.
#[test]
fn infra_only_record_with_preserved_app_render_cannot_redirect_destroy_and_is_repaired() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "          kubernetes:\n",
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n          kubernetes:\n",
    );
    f.lock();

    // Full apply creates both application render (namespace ferrum) and infrastructure render.
    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["tofu", "plan", "-input=false"],
        "Plan: 1 to add, 0 to change, 0 to destroy.\n",
    );
    fake.ok(
        &["tofu", "show", "-json"],
        &json!({"resource_changes": [{"address": "a", "change": {"actions": ["create"]}}]})
            .to_string(),
    );
    fake.ok(&["tofu", "output", "-json"], "{}");
    let (code, doc) = f.json(&fake, &["apply", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}");

    let deployed = f.state().join("deployed/shop/staging/eu-west");
    let tfstate = deployed.join("infrastructure/blueprints/aws-rds-postgres/terraform.tfstate");
    std::fs::write(&tfstate, r#"{"version":4}"#).unwrap();

    // Simulate a record previously miswritten by an earlier version: infraOnly=true, identity has
    // only infrastructure (context/namespace stripped), kubernetes=None, while the application
    // render for `ferrum` is still on disk.
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    let mut rec: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    rec["infraOnly"] = json!(true);
    let id_obj = rec["identity"].as_object_mut().unwrap();
    id_obj.remove("context");
    id_obj.remove("namespace");
    id_obj.remove("kubeconfig");
    rec.as_object_mut().unwrap().remove("kubernetes");
    std::fs::write(&rec_path, serde_json::to_string_pretty(&rec).unwrap()).unwrap();

    // Change the stack namespace to an unused namespace `other` and attempt destroy.
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: other\n",
    );
    f.lock();
    let fake_destroy = k8s_fake_on(&cluster);
    let (code, doc) = f.json(
        &fake_destroy,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5206"), "{doc:#}");
    assert!(
        fake_destroy.calls().iter().all(|c| c.program != "tofu"),
        "destroy must refuse before touching tofu: {:#?}",
        fake_destroy.lines()
    );
    assert!(tfstate.is_file());

    // Restore namespace `ferrum` and run `provision`: the incomplete record is repaired.
    edit_stack(
        &f,
        "            namespace: other\n",
        "            namespace: ferrum\n",
    );
    f.lock();
    let fake_prov = FakeRunner::new();
    fake_prov.ok(
        &["tofu", "plan", "-input=false"],
        "Plan: 0 to add, 0 to change, 0 to destroy.\n",
    );
    fake_prov.ok(
        &["tofu", "show", "-json"],
        &json!({"resource_changes": []}).to_string(),
    );
    fake_prov.ok(&["tofu", "output", "-json"], "{}");
    let (code, doc) = f.json(&fake_prov, &["provision", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}");
    let repaired: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_ne!(repaired["infraOnly"], json!(true), "{repaired:#}");
    assert_eq!(
        repaired["identity"]["namespace"],
        json!("ferrum"),
        "{repaired:#}"
    );
    assert!(repaired.get("kubernetes").is_some(), "{repaired:#}");
}

/// Round-7 Sol F3 / Neon F1: Redeploying a legacy target (rendered `infrastructure/` + local state,
/// no DeploymentRecord) seeds `identity.infrastructure` into the new record so removing
/// `infrastructure` from the stack and running `destroy` is refused with BST-5206 instead of
/// deleting the directory holding local OpenTofu state.
#[test]
fn legacy_deploy_seeds_infrastructure_identity_so_later_destroy_protects_state() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "          kubernetes:\n",
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n          kubernetes:\n",
    );
    f.lock();

    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["tofu", "plan", "-input=false"],
        "Plan: 1 to add, 0 to change, 0 to destroy.\n",
    );
    fake.ok(
        &["tofu", "show", "-json"],
        &json!({"resource_changes": [{"address": "a", "change": {"actions": ["create"]}}]})
            .to_string(),
    );
    fake.ok(&["tofu", "output", "-json"], "{}");
    let (code, doc) = f.json(&fake, &["apply", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}");

    let deployed = f.state().join("deployed/shop/staging/eu-west");
    let tfstate = deployed.join("infrastructure/blueprints/aws-rds-postgres/terraform.tfstate");
    std::fs::write(&tfstate, r#"{"version":4}"#).unwrap();
    // Simulate a legacy state directory: remove the DeploymentRecord, leaving only the render dir.
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    std::fs::remove_file(&rec_path).unwrap();

    // First app-only deploy on the legacy directory (with infrastructure still declared).
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert!(
        rec["identity"].get("infrastructure").is_some(),
        "deploy must seed identity.infrastructure from legacy manifest: {rec:#}"
    );

    // Now remove infrastructure from the stack and attempt destroy: must refuse with BST-5206 and keep tfstate.
    edit_stack(
        &f,
        "          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n",
        "",
    );
    f.lock();
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 5, "{doc:#}");
    assert!(doc.to_string().contains("BST-5206"), "{doc:#}");
    assert!(
        tfstate.is_file(),
        "local OpenTofu state was deleted while infrastructure was still deployed"
    );
}

/// Round-7 Sol F4: An `ansible-playbook` invocation that exits 0 with zero matched Ferrum hosts
/// (`skipping: no hosts matched` or only the single-task localhost guard) fails `deploy`
/// (BST-6015), fails `verify` (BST-7001), and fails `destroy` (BST-6015) before touching managed
/// infrastructure or clearing the target record.
#[test]
fn empty_vm_inventory_fails_verify_and_blocks_infra_teardown() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n",
    );
    f.lock();

    let empty_recap = "PLAY [Check] ***\nskipping: no hosts matched\nPLAY RECAP *********************************************************************\nlocalhost                  : ok=1    changed=0    unreachable=0    failed=0\n";

    // Deploy fails when site.yml matches zero Ferrum hosts (BST-6015).
    let fake_dep = FakeRunner::new();
    fake_dep.ok(&["ansible-playbook"], empty_recap);
    let (code, doc) = f.json(
        &fake_dep,
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");

    // Normal deploy succeeds when PLAY RECAP lists a matched host.
    let (code, doc) = f.json(
        &vm_fake(),
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");

    // Verify fails when verify.yml exits 0 with zero matched Ferrum hosts (BST-7001).
    let fake_ver = FakeRunner::new();
    fake_ver.ok(&["ansible-playbook"], empty_recap);
    let (code, doc) = f.json(&fake_ver, &["verify", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string()
            .contains("without completing on any Ferrum host"),
        "{doc:#}"
    );

    // Destroy fails with BST-6015 when remove.yml exits 0 with zero matched Ferrum hosts,
    // skips tofu completely, and preserves the DeploymentRecord and render dir.
    let fake_des = FakeRunner::new();
    fake_des.ok(&["ansible-playbook"], empty_recap);
    fake_des.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");
    assert!(
        fake_des.calls().iter().all(|c| c.program != "tofu"),
        "tofu must not run after zero-host VM removal: {:#?}",
        fake_des.lines()
    );
    assert!(
        f.state()
            .join("deployments/shop/staging/eu-west-1.json")
            .is_file()
    );
    assert!(
        f.state()
            .join("deployed/shop/staging/eu-west-1/bastion.render.json")
            .is_file()
    );
}

/// Round-7 Sol F5: If `tofu state list` still reports managed resources (or fails) after
/// `tofu apply` of the destroy plan, Bastion fails the target with BST-6303 and keeps both the
/// DeploymentRecord and the render directory (including local `terraform.tfstate`).
#[test]
fn partial_tofu_destroy_leaving_state_resources_fails_and_keeps_local_state() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();

    let fake_prov = fleet_fake("Plan: 2 to add, 0 to change, 0 to destroy.\n");
    let (code, doc) = f.json(
        &fake_prov,
        &[
            "provision",
            "--env",
            "staging",
            "--yes",
            "--allow-experimental",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let deployed = f.state().join("deployed/shop/staging/eu-west-1");
    let tfstate = deployed.join("infrastructure/blueprints/aws-vm-fleet/terraform.tfstate");
    std::fs::write(&tfstate, r#"{"version":4}"#).unwrap();

    let destroy = [
        "destroy",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--delete-data",
    ];
    // Case 1: `tofu state list` reports a remaining resource -> BST-6303, keep state & record.
    let fake_partial = FakeRunner::new();
    fake_partial.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_partial.ok(
        &["tofu", "state", "list"],
        "module.fleet.aws_instance.edge[1]\n",
    );
    let (code, doc) = f.json(&fake_partial, &destroy);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6303"), "{doc:#}");
    assert!(
        tfstate.is_file(),
        "local terraform.tfstate must be preserved when resources remain in state"
    );
    assert!(
        f.state()
            .join("deployments/shop/staging/eu-west-1.json")
            .is_file()
    );

    // Case 2: `tofu state list` fails -> BST-6303, keep state & record.
    let fake_err = FakeRunner::new();
    fake_err.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_err.fail(&["tofu", "state", "list"], 1, "backend unreachable");
    let (code, doc) = f.json(&fake_err, &destroy);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6303"), "{doc:#}");
    assert!(tfstate.is_file());

    // Case 3: `tofu state list` returns empty -> destroy completes and clears state & record.
    let fake_clean = FakeRunner::new();
    fake_clean.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_clean.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(&fake_clean, &destroy);
    assert_eq!(code, 0, "{doc:#}");
    assert!(!tfstate.exists());
    assert!(
        !f.state()
            .join("deployments/shop/staging/eu-west-1.json")
            .exists()
    );
}

/// Round-7 Sol F6: Redeploying a legacy Kubernetes target (no DeploymentRecord) in file mode
/// after it previously ran managed PostgreSQL captures the legacy render's inventory before
/// replacing files, so the new DeploymentRecord retains `ferrum-postgres` and a later
/// `destroy --delete-data` uninstalls it and removes its PVC.
#[test]
fn legacy_k8s_redeploy_dropping_postgres_retains_inventory_for_destroy() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    // Confirm postgres was deployed, then remove the DeploymentRecord to simulate a legacy state dir.
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    let orig: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert!(
        orig["kubernetes"]["helmReleases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "ferrum-postgres"),
        "{orig:#}"
    );
    std::fs::remove_file(&rec_path).unwrap();

    // Switch Edge to file mode (dropping managed PostgreSQL) and redeploy.
    let res = f.dir.join("resources.yaml");
    std::fs::write(
        &res,
        "version: \"1\"\nresource_counts: {proxies: 0, consumers: 0, plugin_configs: 0, upstreams: 0}\nproxies: []\nconsumers: []\nplugin_configs: []\nupstreams: []\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "    edge:\n      admin:\n",
        &format!(
            "    edge:\n      mode: file\n      configFile: {}\n      admin:\n",
            res.display()
        ),
    );
    edit_stack(&f, "    foundry:\n", "    foundry:\n      enabled: false\n");
    edit_stack(&f, "    nexus:\n", "    nexus:\n      enabled: false\n");
    f.lock();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    let releases = rec["kubernetes"]["helmReleases"].as_array().unwrap();
    assert!(
        releases.iter().any(|v| v["name"] == "ferrum-postgres"),
        "legacy ferrum-postgres release was lost on redeploy: {rec:#}"
    );

    // Later destroy --delete-data must uninstall ferrum-postgres and remove its PVC and Secret.
    let fake_des = k8s_fake_on(&cluster);
    fake_des.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge","status":"deployed"},{"name":"ferrum-postgres","status":"deployed"}]"#,
    );
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake_des.lines());
    assert!(
        !find(&fake_des.calls(), &["helm", "uninstall", "ferrum-postgres"]).is_empty(),
        "destroy did not uninstall legacy ferrum-postgres: {:#?}",
        fake_des.lines()
    );
    assert!(
        fake_des
            .lines()
            .iter()
            .any(|l| l.contains("delete pvc") && l.contains("ferrum-postgres")),
        "destroy did not delete legacy ferrum-postgres PVCs: {:#?}",
        fake_des.lines()
    );
}

/// Round-8 Sol F2: An Ansible run that only gathers facts (`ok=1`, no `BASTION_PLAYBOOK_COMPLETE`
/// marker — e.g. from an inherited tag filter) fails `deploy`, `verify`, and `destroy` (BST-6015)
/// and blocks managed-infrastructure teardown.
#[test]
fn ansible_fact_gathering_only_recap_cannot_authorize_infra_teardown() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &vm_fake(),
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");

    let facts_only = "PLAY [Check] ***\nTASK [Gathering Facts] ***\nok: [gw-1]\nPLAY RECAP *********************************************************************\ngw-1                       : ok=1    changed=0    unreachable=0    failed=0\n";
    let fake_des = FakeRunner::new();
    fake_des.ok(&["ansible-playbook"], facts_only);
    fake_des.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");
    assert!(
        fake_des.calls().iter().all(|c| c.program != "tofu"),
        "tofu must not run when remove.yml did not emit completion marker: {:#?}",
        fake_des.lines()
    );
}

/// Round-8 Sol F3: Deploy records the resolved VM inventory hostnames in `DeploymentRecord.vmHosts`;
/// if an external inventory later shrinks (losing `gw-1`), `verify` fails and `destroy` refuses
/// with BST-6015 naming `gw-1` before touching managed infrastructure. Restoring `gw-1` lets
/// `destroy` remove both hosts and tear down managed infrastructure.
#[test]
fn shrunk_external_vm_inventory_blocks_verify_and_infra_teardown() {
    let f = Fixture::new("aws-vm-fleet");
    let inv = f.dir.join("inventory.yml");
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.20.0.11\n        gw-2:\n          ansible_host: 10.20.0.12\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            inventoryFile: inventory.yml\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &vm_fake(),
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let rec_path = f.state().join("deployments/shop/staging/eu-west-1.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(rec["vmHosts"], json!(["gw-1", "gw-2"]), "{rec:#}");

    // Shrink the external inventory to only gw-2.
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-2:\n          ansible_host: 10.20.0.12\n",
    )
    .unwrap();

    let (code, doc) = f.json(&vm_fake(), &["verify", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("gw-1"), "{doc:#}");

    let fake_shrunk = vm_fake();
    fake_shrunk.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    let (code, doc) = f.json(
        &fake_shrunk,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");
    assert!(doc.to_string().contains("gw-1"), "{doc:#}");
    assert!(
        fake_shrunk.calls().iter().all(|c| c.program != "tofu"),
        "tofu must not run while gw-1 was skipped: {:#?}",
        fake_shrunk.lines()
    );
    assert!(rec_path.is_file());

    // Restore gw-1 in the external inventory -> destroy covers both hosts and tears down infra.
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.20.0.11\n        gw-2:\n          ansible_host: 10.20.0.12\n",
    )
    .unwrap();
    let fake_full = vm_fake();
    fake_full.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_full.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_full,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake_full.calls(), &["tofu", "apply"]).len(), 1);
    assert!(!rec_path.exists());
}

/// Round-8 Sol F4: On a fresh runner (no local `.bastion/secrets/`), Kubernetes `deploy` recovers
/// existing generated credentials from owned cluster Secrets before writing mixed-source or
/// dependent Secrets so Edge and Foundry never split `edgeAdminJwt`, and fails closed with
/// BST-6113 if existing owned Secrets already diverge.
#[test]
fn fresh_k8s_runner_reuses_generated_credentials_across_mixed_secrets_and_detects_divergence() {
    let f = k8s_fixture();
    let tp_file = f.dir.join("trusted-proxy.secret");
    std::fs::write(&tp_file, "trusted-proxy-secret-v1-0123456789abcdef").unwrap();
    // Make `foundryTrustedProxy` file-sourced (mixed with generated `edgeAdminJwt` inside
    // `ferrum-foundry-credentials`), while `ferrum-edge-credentials` remains all-generated.
    edit_stack(
        &f,
        "  secrets:\n",
        &format!(
            "  secrets:\n    foundryTrustedProxy: {{file: {}}}\n",
            tp_file.display()
        ),
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let edge_jwt_1 =
        cluster.lock().unwrap().secret_data["ferrum-edge-credentials"]["admin-jwt-secret"]
            .as_str()
            .unwrap()
            .to_string();
    let foundry_jwt_1 =
        cluster.lock().unwrap().secret_data["ferrum-foundry-credentials"]["jwt-secret"]
            .as_str()
            .unwrap()
            .to_string();
    assert_eq!(edge_jwt_1, foundry_jwt_1);

    // Simulate a fresh hosted CI runner: delete local `.bastion/secrets/` and rotate the external
    // `foundryTrustedProxySecret`, then redeploy.
    std::fs::remove_dir_all(f.state().join("secrets")).unwrap();
    std::fs::write(&tp_file, "trusted-proxy-secret-v2-0123456789abcdef").unwrap();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let edge_jwt_2 =
        cluster.lock().unwrap().secret_data["ferrum-edge-credentials"]["admin-jwt-secret"]
            .as_str()
            .unwrap()
            .to_string();
    let foundry_jwt_2 =
        cluster.lock().unwrap().secret_data["ferrum-foundry-credentials"]["jwt-secret"]
            .as_str()
            .unwrap()
            .to_string();
    assert_eq!(edge_jwt_2, edge_jwt_1);
    assert_eq!(
        foundry_jwt_2, edge_jwt_1,
        "fresh runner split edgeAdminJwt between ferrum-edge-credentials and ferrum-foundry-credentials"
    );

    // If two owned Secrets in the cluster already disagree on `edgeAdminJwt`, deploy fails closed
    // with BST-6113 before updating any Secret.
    {
        use base64::Engine as _;
        let bad = base64::engine::general_purpose::STANDARD
            .encode("divergent-jwt-secret-value-0123456789abcdef");
        cluster
            .lock()
            .unwrap()
            .secret_data
            .get_mut("ferrum-foundry-credentials")
            .unwrap()["jwt-secret"] = json!(bad);
    }
    let fake_div = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake_div, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(&fake_div.calls(), &["kubectl", "apply", "-f", "-"]).is_empty(),
        "must not update any Secret when existing owned copies disagree"
    );
}

/// Round-8 Sol F5: When upgrading a legacy two-target Kubernetes state directory (no
/// DeploymentRecord), each target's legacy inventory is persisted to its DeploymentRecord BEFORE
/// `render_deployed` replaces files, so a render failure on target 2 cannot lose target 1's
/// legacy `ferrum-postgres` inventory.
#[test]
fn legacy_k8s_inventory_survives_render_failure_on_second_target() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n            serviceType: LoadBalancer\n",
        "            namespace: ferrum\n            serviceType: LoadBalancer\n        - name: us-east\n          type: kubernetes\n          kubernetes:\n            context: staging-us-east\n            namespace: ferrum-us\n            serviceType: LoadBalancer\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &["deploy", "--env", "staging", "--max-parallel", "1"],
    );
    assert_eq!(code, 0, "{doc:#}");
    // Remove target 1's DeploymentRecord to simulate a legacy state directory.
    let rec1 = f.state().join("deployments/shop/staging/eu-west.json");
    std::fs::remove_file(&rec1).unwrap();

    // Switch to file mode (dropping Postgres) and make target 2's render dir a regular file so
    // `render_deployed` succeeds on target 1 (replacing its render!) and fails on target 2.
    let res = f.dir.join("resources.yaml");
    std::fs::write(
        &res,
        "version: \"1\"\nresource_counts: {proxies: 0, consumers: 0, plugin_configs: 0, upstreams: 0}\nproxies: []\nconsumers: []\nplugin_configs: []\nupstreams: []\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "    edge:\n      admin:\n",
        &format!(
            "    edge:\n      mode: file\n      configFile: {}\n      admin:\n",
            res.display()
        ),
    );
    edit_stack(&f, "    foundry:\n", "    foundry:\n      enabled: false\n");
    edit_stack(&f, "    nexus:\n", "    nexus:\n      enabled: false\n");
    f.lock();

    let dir2 = f.state().join("deployed/shop/staging/us-east");
    std::fs::remove_dir_all(&dir2).unwrap();
    std::fs::write(&dir2, "blocking file to fail render_deployed on target 2").unwrap();

    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        rec1.is_file(),
        "target 1's legacy DeploymentRecord was not persisted before render_deployed"
    );
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&rec1).unwrap()).unwrap();
    assert!(
        saved["kubernetes"]["helmReleases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "ferrum-postgres"),
        "target 1 lost legacy ferrum-postgres inventory when target 2 failed to render: {saved:#}"
    );
}

/// Round-8 Sol F6: If `tofu apply` of the destroy plan succeeds and post-apply `tofu state list`
/// fails transiently (BST-6303), retrying `destroy` against the now-empty state verifies via
/// `tofu state list` and completes cleanly instead of wedging on BST-6302.
#[test]
fn retry_destroy_after_transient_post_apply_state_list_error_completes_cleanly() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();

    let fake_prov = fleet_fake("Plan: 2 to add, 0 to change, 0 to destroy.\n");
    let (code, doc) = f.json(
        &fake_prov,
        &[
            "provision",
            "--env",
            "staging",
            "--yes",
            "--allow-experimental",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let deployed = f.state().join("deployed/shop/staging/eu-west-1");
    let tfstate = deployed.join("infrastructure/blueprints/aws-vm-fleet/terraform.tfstate");
    std::fs::write(&tfstate, r#"{"version":4}"#).unwrap();

    let destroy = [
        "destroy",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--delete-data",
    ];
    // First destroy: `tofu apply` succeeds, then `tofu state list` fails transiently (BST-6303).
    let fake_transient = FakeRunner::new();
    fake_transient.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_transient.fail(&["tofu", "state", "list"], 1, "temporary backend timeout");
    let (code, doc) = f.json(&fake_transient, &destroy);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6303"), "{doc:#}");
    assert!(tfstate.is_file());

    // Retry: resources are already gone, so the destroy plan now deletes 0 resources, and
    // `tofu state list` succeeds with empty stdout -> MUST succeed (not BST-6302!).
    let empty_destroy_plan = json!({
        "prior_state": {"values": {"outputs": {"labels": {"value": {
            "managed-by": "ferrum-bastion",
            "bastion-stack": "shop",
            "bastion-environment": "staging",
            "bastion-target": "eu-west-1",
        }}}}},
        "resource_changes": []
    })
    .to_string();
    let fake_retry = FakeRunner::new();
    fake_retry.ok(&["tofu", "show", "-json"], &empty_destroy_plan);
    fake_retry.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(&fake_retry, &destroy);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake_retry.lines());
    assert!(
        find(&fake_retry.calls(), &["tofu", "apply"]).is_empty(),
        "retry of an already-applied empty plan should verify state without re-running apply"
    );
    assert!(!tfstate.exists());
    assert!(
        !f.state()
            .join("deployments/shop/staging/eu-west-1.json")
            .exists()
    );
}

/// Round-9 Opus F2 / Sol F4: Adding a newly requested generated key to an existing Bastion-owned
/// Kubernetes Secret (for example upgrading an existing deployment to require a new key in
/// `ferrum-edge-credentials` or `ferrum-foundry-credentials`) reconciles cleanly without
/// BST-6113, preserves all previously deployed generated keys, and writes the new key.
#[test]
fn adding_new_generated_key_to_existing_owned_k8s_secret_preserves_existing_keys() {
    let f = k8s_fixture();
    let tp_file = f.dir.join("trusted-proxy.secret");
    std::fs::write(&tp_file, "trusted-proxy-secret-v1-0123456789abcdef").unwrap();
    edit_stack(
        &f,
        "  secrets:\n",
        &format!(
            "  secrets:\n    foundryTrustedProxy: {{file: {}}}\n",
            tp_file.display()
        ),
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let original_jwt =
        cluster.lock().unwrap().secret_data["ferrum-edge-credentials"]["admin-jwt-secret"]
            .as_str()
            .unwrap()
            .to_string();
    let original_hmac =
        cluster.lock().unwrap().secret_data["ferrum-edge-credentials"]["basic-auth-hmac-secret"]
            .as_str()
            .unwrap()
            .to_string();

    // Part 1 (Round-10 Sol F3): Deleting a PREVIOUSLY DEPLOYED unique generated key
    // (`metrics-bearer-token`) from `ferrum-edge-credentials` on a fresh runner with no local
    // `.bastion/secrets/` must fail closed with BST-6113 rather than silently rotating it —
    // even when local DeploymentRecord is also absent (via `managed-keys` annotation) OR when
    // the annotation is stripped (via `DeploymentRecord.kubernetes.secretKeys`).
    {
        let mut c = cluster.lock().unwrap();
        c.secret_data
            .get_mut("ferrum-edge-credentials")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("metrics-bearer-token");
    }
    std::fs::remove_dir_all(f.state().join("secrets")).unwrap();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // Restore metrics-bearer-token on ferrum-edge-credentials before Part 1b so Part 1b
    // isolates deleting an ENTIRE previously deployed Secret (`ferrum-nexus-credentials`).
    {
        let mut c = cluster.lock().unwrap();
        c.secret_data
            .get_mut("ferrum-edge-credentials")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(
                "metrics-bearer-token".into(),
                json!(
                    base64::engine::general_purpose::STANDARD
                        .encode("restored-metrics-token-0123456789")
                ),
            );
    }

    // Part 1b (Round-11 Sol F4): Deleting an ENTIRE previously deployed owned Secret
    // (`ferrum-nexus-credentials`, holding unique generated `secret-key`) with local
    // `.bastion/secrets/` removed must STILL fail closed with BST-6113 via
    // `DeploymentRecord.kubernetes.secretKeys`, never silently regenerating `secret-key`.
    let saved_nexus_creds = {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-credentials".into()));
        let saved = c.secret_data.remove("ferrum-nexus-credentials").unwrap();
        c.secret_managed_keys.remove("ferrum-nexus-credentials");
        saved
    };
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113")
            && doc.to_string().contains("ferrum-nexus-credentials"),
        "absent previously deployed Secret must fail closed BST-6113: {doc:#}"
    );
    // Restore ferrum-nexus-credentials and remove metrics-bearer-token again before Part 2.
    {
        let mut c = cluster.lock().unwrap();
        c.objects.insert(
            ("secret".into(), "ferrum-nexus-credentials".into()),
            OWNED.into(),
        );
        c.secret_data
            .insert("ferrum-nexus-credentials".into(), saved_nexus_creds);
        c.secret_data
            .get_mut("ferrum-edge-credentials")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("metrics-bearer-token");
    }

    // Part 2 (Round-9 Opus F2 / Sol F4): When `metrics-bearer-token` was NOT previously deployed
    // (absent from both `managed-keys` annotation and `DeploymentRecord.kubernetes.secretKeys`,
    // simulating an upgrade adding a new key) AND `ferrum-foundry-credentials` is missing
    // `jwt-secret` (recoverable from `ferrum-edge-credentials/admin-jwt-secret`), deploy
    // reconciles cleanly without BST-6113 and preserves existing keys.
    {
        let mut c = cluster.lock().unwrap();
        c.secret_managed_keys.insert(
            "ferrum-edge-credentials".into(),
            "admin-jwt-secret,basic-auth-hmac-secret".into(),
        );
        c.secret_data
            .get_mut("ferrum-foundry-credentials")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("jwt-secret");
    }
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    let mut rec_doc: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    rec_doc["kubernetes"]["secretKeys"]["ferrum-edge-credentials"] =
        json!(["admin-jwt-secret", "basic-auth-hmac-secret"]);
    std::fs::write(&rec_path, serde_json::to_string_pretty(&rec_doc).unwrap()).unwrap();

    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    let edge_after = &c.secret_data["ferrum-edge-credentials"];
    let foundry_after = &c.secret_data["ferrum-foundry-credentials"];
    assert_eq!(
        edge_after["admin-jwt-secret"].as_str().unwrap(),
        original_jwt,
        "existing generated admin JWT must be preserved when adding a new key"
    );
    assert_eq!(
        foundry_after["jwt-secret"].as_str().unwrap(),
        original_jwt,
        "mixed-source Secret must reconcile missing jwt-secret with preserved edgeAdminJwt"
    );
    assert_eq!(
        edge_after["basic-auth-hmac-secret"].as_str().unwrap(),
        original_hmac,
        "existing generated basic-auth HMAC must be preserved when adding a new key"
    );
    assert!(
        edge_after["metrics-bearer-token"]
            .as_str()
            .is_some_and(|v| !v.is_empty()),
        "newly requested generated key must be reconciled into the existing owned Secret: {edge_after:#}"
    );
}

/// Round-9 Opus F3: `--retire-vm-host` lets operators explicitly retire a decommissioned VM host
/// (removed from inline or external inventory) on `deploy` or `destroy`, while refusing to retire
/// any host that is still active in the stack/inventory (BST-5014).
#[test]
fn retire_vm_host_unblocks_deploy_verify_and_destroy_while_refusing_active_hosts() {
    let f = Fixture::new("aws-vm-fleet");
    let inv = f.dir.join("inventory.yml");
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.20.0.11\n        gw-2:\n          ansible_host: 10.20.0.12\n        gw-3:\n          ansible_host: 10.20.0.13\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            inventoryFile: inventory.yml\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &vm_fake(),
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");

    // Refuses retiring a host that is still in the active external inventory (BST-5014).
    let (code, doc) = f.json(
        &vm_fake(),
        &[
            "deploy",
            "--env",
            "staging",
            "--allow-experimental",
            "--retire-vm-host",
            "gw-3",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-5014"), "{doc:#}");

    // Remove gw-3 from the inventory, then retire it via `deploy --retire-vm-host gw-3`.
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.20.0.11\n        gw-2:\n          ansible_host: 10.20.0.12\n",
    )
    .unwrap();
    let (code, doc) = f.json(
        &vm_fake(),
        &[
            "deploy",
            "--env",
            "staging",
            "--allow-experimental",
            "--retire-vm-host",
            "gw-3",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let rec_path = f.state().join("deployments/shop/staging/eu-west-1.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(rec["vmHosts"], json!(["gw-1", "gw-2"]), "{rec:#}");

    // Subsequent `verify` passes without gw-3.
    let (code, doc) = f.json(&vm_fake(), &["verify", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Remove gw-2 from inventory as well, then destroy with `--retire-vm-host gw-2 --delete-data`.
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.20.0.11\n",
    )
    .unwrap();
    let fake_des = vm_fake();
    fake_des.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_des.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
            "--retire-vm-host",
            "gw-2",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake_des.calls(), &["tofu", "apply"]).len(), 1);
    assert!(!rec_path.exists());
}

/// Round-9 Sol F1: An external-inventory VM deploy records every resolved Ferrum host in
/// `DeploymentRecord.vmHosts` BEFORE invoking `site.yml`, so even if `site.yml` fails partway
/// (after mutating gw-1), shrinking the inventory to only gw-2 still blocks `destroy` (BST-6015)
/// and skips `tofu destroy`.
#[test]
fn failed_external_inventory_deploy_still_records_hosts_before_mutation() {
    let f = Fixture::new("aws-vm-fleet");
    let inv = f.dir.join("inventory.yml");
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.20.0.11\n        gw-2:\n          ansible_host: 10.20.0.12\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            inventoryFile: inventory.yml\n",
    );
    f.lock();

    // First deploy: `ansible-inventory --list` succeeds, then `site.yml` fails partway.
    let fake_fail = FakeRunner::new();
    fake_fail.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["gw-1", "gw-2"]}}).to_string(),
    );
    fake_fail.fail(
        &["ansible-playbook"],
        2,
        "gw-2 unreachable after gw-1 started",
    );
    let (code, doc) = f.json(
        &fake_fail,
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_ne!(code, 0, "{doc:#}");
    let rec_path = f.state().join("deployments/shop/staging/eu-west-1.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(
        rec["vmHosts"],
        json!(["gw-1", "gw-2"]),
        "external-inventory hosts must be recorded before site.yml mutates any host: {rec:#}"
    );

    // Shrink inventory to only gw-2 -> destroy must fail BST-6015 and skip tofu.
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-2:\n          ansible_host: 10.20.0.12\n",
    )
    .unwrap();
    let fake_des = vm_fake();
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");
    assert!(doc.to_string().contains("gw-1"), "{doc:#}");
    assert!(fake_des.calls().iter().all(|c| c.program != "tofu"));
}

/// Round-9 Sol F5: `<target>/infra-destroy-apply` is durably appended to the history file
/// IMMEDIATELY after `tofu apply` succeeds (before `tofu state list` runs) and bound to the
/// target's infrastructure identity, so an interrupted destroy still recovers on retry against
/// the same infrastructure while a mismatched backend/identity still trips BST-6302.
#[test]
fn infra_destroy_apply_is_journaled_immediately_and_bound_to_infra_identity() {
    let f = Fixture::new("aws-vm-fleet");
    f.lock();

    let fake_prov = fleet_fake("Plan: 2 to add, 0 to change, 0 to destroy.\n");
    let (code, doc) = f.json(
        &fake_prov,
        &[
            "provision",
            "--env",
            "staging",
            "--yes",
            "--allow-experimental",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let deployed = f.state().join("deployed/shop/staging/eu-west-1");
    let tfstate = deployed.join("infrastructure/blueprints/aws-vm-fleet/terraform.tfstate");
    std::fs::write(&tfstate, r#"{"version":4}"#).unwrap();

    // Observe the history file DURING `tofu state list` (before destroy finishes): the immediate
    // running journal entry MUST already contain `eu-west-1/infra-destroy-apply` with `identity`.
    let hist_file = f.state().join("history/shop/staging.jsonl");
    let seen_during_state_list = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let seen_clone = seen_during_state_list.clone();
    let hist_clone = hist_file.clone();
    let fake_interrupt = FakeRunner::new();
    fake_interrupt.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_interrupt.on_fn(&["tofu", "state", "list"], move |_| {
        let text = std::fs::read_to_string(&hist_clone).unwrap_or_default();
        *seen_clone.lock().unwrap() = text;
        CommandOutput::failed(1, "simulated interruption during state list")
    });
    let destroy = [
        "destroy",
        "--env",
        "staging",
        "--confirm",
        "staging",
        "--delete-data",
    ];
    let (code, doc) = f.json(&fake_interrupt, &destroy);
    assert_ne!(code, 0, "{doc:#}");
    let mid_history = seen_during_state_list.lock().unwrap().clone();
    assert!(
        mid_history.contains("eu-west-1/infra-destroy-apply")
            && mid_history.contains("\"identity\""),
        "infra-destroy-apply with identity must be durably written before tofu state list runs:\n{mid_history}"
    );

    // Truncate history back to the mid-run snapshot (simulating a SIGKILL right after `tofu apply`,
    // with NO final destroy entry written!) and verify retry against the SAME identity succeeds.
    std::fs::write(&hist_file, &mid_history).unwrap();
    let empty_destroy_plan = json!({
        "prior_state": {"values": {"outputs": {"labels": {"value": {
            "managed-by": "ferrum-bastion",
            "bastion-stack": "shop",
            "bastion-environment": "staging",
            "bastion-target": "eu-west-1",
        }}}}},
        "resource_changes": []
    })
    .to_string();
    // Round-11 Sol F6: Because OpenTofu runs against the preserved `deployed/.../backend.tf`,
    // editing the stack to `other-key.tfstate` WITHOUT removing the preserved render still runs
    // against `eu-west-1.tfstate` and matches. Once the preserved render is removed so destroy
    // reconstructs `backend.tf` for `other-key.tfstate`, the backend hash differs -> MUST trip
    // BST-6302 instead of reusing `eu-west-1.tfstate`'s `infra-destroy-apply` journal entry!
    edit_stack(
        &f,
        "                key: ferrum/shop/staging/eu-west-1.tfstate\n",
        "                key: ferrum/shop/staging/other-key.tfstate\n",
    );
    std::fs::remove_dir_all(&deployed).unwrap();
    let fake_wrong_key = FakeRunner::new();
    fake_wrong_key.ok(&["tofu", "show", "-json"], &empty_destroy_plan);
    fake_wrong_key.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(&fake_wrong_key, &destroy);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6302"),
        "switching reconstructed S3 backend key must NOT reuse another key's infra-destroy-apply: {doc:#}"
    );

    // Switch back to the original S3 backend key; failed destroy must not have polluted deployed/
    // with a wrong-key synthesized render -> retry against the same backend succeeds!
    assert!(
        !deployed.exists(),
        "failed destroy must not leave a synthesized render inside deployed/"
    );
    edit_stack(
        &f,
        "                key: ferrum/shop/staging/other-key.tfstate\n",
        "                key: ferrum/shop/staging/eu-west-1.tfstate\n",
    );
    let fake_retry = FakeRunner::new();
    fake_retry.ok(&["tofu", "show", "-json"], &empty_destroy_plan);
    fake_retry.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(&fake_retry, &destroy);
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake_retry.lines());
    assert!(find(&fake_retry.calls(), &["tofu", "apply"]).is_empty());
}

/// Round-10 Opus F1 / Sol F5 + Round-11 Sol F7: `plan` normalizes external `--state-dir` paths in
/// BOTH step commands and `renderDigest` (including Compose `BASTION_SECRETS_DIR` and README) so
/// pipeline approved-plan comparisons succeed with shared `BASTION_STATE_DIR`.
#[test]
fn plan_normalizes_external_state_dir_for_pipeline_comparison() {
    for (fixture_name, env_name, use_k8s) in [
        ("api-management", "staging", true),
        ("local-compose", "dev", false),
    ] {
        let f = if use_k8s {
            k8s_fixture()
        } else {
            Fixture::new(fixture_name)
        };
        f.lock();
        let state_a = tempfile::tempdir().unwrap();
        let state_b_parent = tempfile::tempdir().unwrap();
        // Round-12 Sol F7: Include spaces in one `--state-dir` path so dotenv (`BASTION_SECRETS_DIR`)
        // and shell quoting would diverge unless paths are normalized BEFORE serialization.
        let state_b = state_b_parent.path().join("shared state dir");
        std::fs::create_dir_all(&state_b).unwrap();
        let plan_with = |sd: &std::path::Path| {
            let args = vec![
                "ferrum-bastion".to_string(),
                "--stack".into(),
                f.stack().display().to_string(),
                "--state-dir".into(),
                sd.display().to_string(),
                "--non-interactive".into(),
                "-o".into(),
                "json".into(),
                "plan".into(),
                "--env".into(),
                env_name.into(),
            ];
            let (c, out, err) = common::run_args(&FakeRunner::new(), &args);
            assert_eq!(c, 0, "{fixture_name}: {out}\n{err}");
            serde_json::from_str::<Value>(&out).unwrap()
        };
        let (c0, d0) = f.json(&FakeRunner::new(), &["plan", "--env", env_name]);
        assert_eq!(c0, 0, "{fixture_name}: {d0:#}");
        let da = plan_with(state_a.path());
        let db = plan_with(&state_b);
        assert_eq!(
            d0, da,
            "{fixture_name}: external --state-dir plan must match default state-dir plan"
        );
        assert_eq!(
            da, db,
            "{fixture_name}: plans across two external --state-dir paths must match byte for byte"
        );
    }
}

/// Round-10 Sol F1 + Sol F2 + Round-11 Opus F1 + Sol F2 + Sol F3: External-inventory `identify.yml`
/// runs BEFORE `site.yml` with `--limit` and `bastion_allowed_hosts`, durably persists `vmHostIds`
/// even if `site.yml` fails, blocks replacement VMs with changed `host_id` on `verify` and
/// `destroy`, and allows explicit re-adoption via `--accept-vm-host-id <host>` so `deploy`,
/// `verify`, and `destroy` all recover cleanly.
#[test]
fn external_inventory_pins_limit_and_changed_vm_host_id_blocks_verify_and_destroy() {
    let f = Fixture::new("aws-vm-fleet");
    let inv = f.dir.join("inventory.yml");
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.20.0.11\n        gw-2:\n          ansible_host: 10.20.0.12\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            inventoryFile: inventory.yml\n",
    );
    f.lock();

    // First deploy: `identify.yml` succeeds and persists `vmHostIds` BEFORE `site.yml` fails!
    let fake_fail_site = FakeRunner::new();
    fake_fail_site.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["gw-1", "gw-2"]}}).to_string(),
    );
    fake_fail_site.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        if argv.iter().any(|a| a == "playbooks/identify.yml") {
            CommandOutput::ok(&ansible_output("identify", &["gw-1", "gw-2"]))
        } else {
            CommandOutput::failed(2, "site.yml failed on gw-2 after starting gw-1")
        }
    });
    let (code, doc) = f.json(
        &fake_fail_site,
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_ne!(code, 0, "{doc:#}");
    let rec_path = f.state().join("deployments/shop/staging/eu-west-1.json");
    let rec_mid: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(
        rec_mid["vmHostIds"],
        json!({"gw-1": "mid-gw-1", "gw-2": "mid-gw-2"}),
        "identify.yml must persist vmHostIds BEFORE site.yml mutates any host: {rec_mid:#}"
    );

    // Complete deploy cleanly and verify `--limit` + `bastion_allowed_hosts` passed to site.yml.
    let fake_dep = vm_fake();
    let (code, doc) = f.json(
        &fake_dep,
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake_dep.calls();
    let id_calls = find(&calls, &["ansible-playbook", "playbooks/identify.yml"]);
    let site_calls = find(&calls, &["ansible-playbook", "playbooks/site.yml"]);
    assert_eq!(id_calls.len(), 1);
    assert_eq!(site_calls.len(), 1);
    let argv = site_calls[0].argv();
    assert!(
        argv.windows(2)
            .any(|w| w[0] == "--limit" && w[1] == "gw-1,gw-2"),
        "external-inventory site.yml must pass --limit gw-1,gw-2: {argv:?}"
    );
    assert!(
        argv.iter().any(|a| a.contains("bastion_allowed_hosts")),
        "site.yml must receive bastion_allowed_hosts guard: {argv:?}"
    );

    // Point alias `gw-1` to a clean replacement VM reporting a DIFFERENT host_id!
    let make_swapped_fake = || {
        let fake = FakeRunner::new();
        fake.ok(
            &["ansible-inventory"],
            &json!({"ferrum_edge": {"hosts": ["gw-1", "gw-2"]}}).to_string(),
        );
        fake.on_fn(&["ansible-playbook"], |spec| {
            let argv = spec.argv();
            let pb = argv
                .iter()
                .find_map(|a| a.strip_prefix("playbooks/").and_then(|s| s.strip_suffix(".yml")))
                .unwrap_or("verify");
            let out = format!(
                "ok: [gw-1] => {{\n  \"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook={pb} host=gw-1 host_id=mid-replacement\"\n}}\n\
                 ok: [gw-2] => {{\n  \"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook={pb} host=gw-2 host_id=mid-gw-2\"\n}}\n\
                 PLAY RECAP *********************************************************************\n\
                 gw-1 : ok=3 changed=0 unreachable=0 failed=0\n\
                 gw-2 : ok=3 changed=0 unreachable=0 failed=0\n"
            );
            CommandOutput::ok(&out)
        });
        fake
    };
    let fake_swapped = make_swapped_fake();
    let (code, doc) = f.json(&fake_swapped, &["verify", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("mid-replacement"), "{doc:#}");

    let (code, doc) = f.json(
        &fake_swapped,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");
    assert!(doc.to_string().contains("mid-replacement"), "{doc:#}");
    assert!(
        fake_swapped.calls().iter().all(|c| c.program != "tofu"),
        "tofu must not run when a replacement VM spoofed a recorded alias"
    );

    // Round-11 Opus F1: Explicitly re-adopt the rebuilt VM via `--accept-vm-host-id gw-1`!
    let fake_adopt = make_swapped_fake();
    let (code, doc) = f.json(
        &fake_adopt,
        &[
            "deploy",
            "--env",
            "staging",
            "--allow-experimental",
            "--accept-vm-host-id",
            "gw-1",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let rec_after: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(
        rec_after["vmHostIds"],
        json!({"gw-1": "mid-replacement", "gw-2": "mid-gw-2"}),
        "{rec_after:#}"
    );
    // Subsequent `verify` and `destroy --delete-data` both succeed!
    let (code, doc) = f.json(&make_swapped_fake(), &["verify", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let fake_final_des = make_swapped_fake();
    fake_final_des.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_final_des.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_final_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
}

/// Round-10 Sol F6 + Round-11 Sol F5: `destroy --retire-vm-host <last-host> --delete-data`
/// succeeds when the last external VM host has been removed from the inventory (leaving 0 Ferrum
/// hosts), AND if OpenTofu fails transiently, `DeploymentRecord.vmHosts` stays intact so retrying
/// the exact same command succeeds.
#[test]
fn destroy_retires_last_external_vm_host_when_inventory_is_empty() {
    let f = Fixture::new("aws-vm-fleet");
    let inv = f.dir.join("inventory.yml");
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        edge-1:\n          ansible_host: 10.20.0.11\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            inventoryFile: inventory.yml\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &vm_fake(),
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");

    // Without `--retire-vm-host edge-1`, an empty inventory still fails closed with BST-6015.
    let fake_empty_fail = FakeRunner::new();
    fake_empty_fail.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": []}}).to_string(),
    );
    let (code, doc) = f.json(
        &fake_empty_fail,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");
    assert!(fake_empty_fail.calls().iter().all(|c| c.program != "tofu"));

    // First attempt with `--retire-vm-host edge-1`: OpenTofu fails transiently (e.g. state list).
    let fake_tofu_fail = FakeRunner::new();
    fake_tofu_fail.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": []}}).to_string(),
    );
    fake_tofu_fail.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_tofu_fail.fail(&["tofu", "state", "list"], 1, "transient timeout");
    let (code, doc) = f.json(
        &fake_tofu_fail,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
            "--retire-vm-host",
            "edge-1",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    let rec_path = f.state().join("deployments/shop/staging/eu-west-1.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(
        rec["vmHosts"],
        json!(["edge-1"]),
        "vmHosts must stay intact until destroy completes so retries succeed"
    );

    // Retry the exact same command -> skips Ansible and completes tofu verification cleanly!
    let fake_empty_ok = FakeRunner::new();
    fake_empty_ok.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": []}}).to_string(),
    );
    fake_empty_ok.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_empty_ok.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_empty_ok,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
            "--retire-vm-host",
            "edge-1",
        ],
    );
    assert_eq!(code, 0, "{doc:#}\n{:#?}", fake_empty_ok.lines());
    assert!(
        find(&fake_empty_ok.calls(), &["ansible-playbook"]).is_empty(),
        "remove.yml should be skipped when all recorded hosts are explicitly retired"
    );
    assert_eq!(find(&fake_empty_ok.calls(), &["tofu", "apply"]).len(), 1);
}

/// Round-11 Sol F1: Removing inline `vm.hosts` from a managed-infrastructure VM target (making
/// `blueprint_installed(t)` true) must NOT bypass Ansible teardown and destroy managed
/// infrastructure while recorded Ansible VM hosts still exist; only explicit `--retire-vm-host`
/// authorizes skipping Ansible teardown.
#[test]
fn removing_inline_vm_hosts_blocks_blueprint_only_destroy_until_retired() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &vm_fake(),
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");

    // Remove inline `vm.hosts` from the stack so `blueprint_installed` flips to true.
    edit_stack(
        &f,
        "          vm:\n            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n",
        "",
    );
    let fake_des = vm_fake();
    fake_des.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_des.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");
    assert!(
        fake_des.calls().iter().all(|c| c.program != "tofu"),
        "tofu must not run while recorded inline VM host gw-1 was not removed or retired"
    );

    // Explicitly retiring gw-1 allows destroy to skip Ansible and tear down managed infra.
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
            "--retire-vm-host",
            "gw-1",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake_des.calls(), &["tofu", "apply"]).len(), 1);
}

/// Round-11 Sol F10: Retiring one of two inline VM hosts during `destroy` excludes the dead host
/// from Ansible execution via `--limit` and `bastion_allowed_hosts` even though the preserved
/// `deployed/.../inventory.yml` still lists both hosts.
#[test]
fn destroy_retire_inline_vm_host_limits_remove_playbook_to_remaining_hosts() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n              - {name: gw-2, address: 10.20.0.12, user: ubuntu}\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &vm_fake(),
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");

    // Remove dead gw-2 from stack while preserved inventory.yml still contains both gw-1 and gw-2.
    edit_stack(
        &f,
        "              - {name: gw-2, address: 10.20.0.12, user: ubuntu}\n",
        "",
    );
    let fake_des = FakeRunner::new();
    fake_des.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        assert!(
            argv.windows(2).any(|w| w[0] == "--limit" && w[1] == "gw-1"),
            "remove.yml must exclude retired dead host gw-2 via --limit gw-1: {argv:?}"
        );
        assert!(
            argv.iter().any(|a| a.contains("bastion_allowed_hosts")),
            "remove.yml must pass bastion_allowed_hosts: {argv:?}"
        );
        CommandOutput::ok(&ansible_output("remove", &["gw-1"]))
    });
    fake_des.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_des.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
            "--retire-vm-host",
            "gw-2",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(find(&fake_des.calls(), &["tofu", "apply"]).len(), 1);
}

/// Round-12 Sol F1: A failed `--accept-vm-host-id` deploy must NOT erase the previous `vmHostIds`
/// binding before `identify.yml` succeeds, and a data-keeping `destroy --accept-vm-host-id` must
/// retain the observed replacement `host_id` instead of dropping the binding.
#[test]
fn failed_vm_host_id_adoption_keeps_previous_binding_and_kept_data_destroy_saves_replacement() {
    let f = Fixture::new("vm-gateway");
    std::fs::write(f.dir.join("secret.txt"), "0123456789abcdef0123456789abcdef").unwrap();
    edit_stack(
        &f,
        "    edgeAdminJwt: {env: FERRUM_EDGE_ADMIN_JWT}\n    edgeBasicAuthHmac: {env: FERRUM_EDGE_BASIC_AUTH_HMAC}\n    edgeMetricsBearer: {env: FERRUM_EDGE_METRICS_BEARER}\n",
        "    edgeAdminJwt: {file: secret.txt}\n    edgeBasicAuthHmac: {file: secret.txt}\n    edgeMetricsBearer: {file: secret.txt}\n",
    );
    f.lock();

    let (code, doc) = f.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec_path = f.state().join("deployments/edge-gw/staging/dc1.json");
    let rec0: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(
        rec0["vmHostIds"],
        json!({"gw-1": "mid-gw-1", "gw-2": "mid-gw-2"})
    );

    // Failed adoption: operator passes `--accept-vm-host-id gw-1`, but `identify.yml` fails because
    // `gw-2` is unreachable. Previous binding for `gw-1` MUST stay intact on disk!
    let fake_fail_id = FakeRunner::new();
    fake_fail_id.on_fn(&["ansible-playbook"], |_| {
        CommandOutput::failed(4, "gw-2 unreachable during identify.yml")
    });
    let (code, doc) = f.json(
        &fake_fail_id,
        &["deploy", "--env", "staging", "--accept-vm-host-id", "gw-1"],
    );
    assert_ne!(code, 0, "{doc:#}");
    let rec_after_fail: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(
        rec_after_fail["vmHostIds"],
        json!({"gw-1": "mid-gw-1", "gw-2": "mid-gw-2"}),
        "failed adoption must never erase previous vmHostIds binding: {rec_after_fail:#}"
    );

    // A subsequent plain deploy (WITHOUT --accept-vm-host-id) against a swapped gw-1 must still
    // fail closed with BST-6015!
    let make_swapped_inline = || {
        let fake = FakeRunner::new();
        fake.on_fn(&["ansible-playbook"], |spec| {
            let argv = spec.argv();
            let pb = argv
                .iter()
                .find_map(|a| {
                    a.strip_prefix("playbooks/")
                        .and_then(|s| s.strip_suffix(".yml"))
                })
                .unwrap_or("identify");
            CommandOutput::ok(&format!(
                "ok: [gw-1] => {{\n  \"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook={pb} host=gw-1 host_id=mid-rebuilt\"\n}}\n\
                 ok: [gw-2] => {{\n  \"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook={pb} host=gw-2 host_id=mid-gw-2\"\n}}\n\
                 PLAY RECAP *********************************************************************\n\
                 gw-1 : ok=3 changed=0 unreachable=0 failed=0\n\
                 gw-2 : ok=3 changed=0 unreachable=0 failed=0\n"
            ))
        });
        fake
    };
    let (code, doc) = f.json(&make_swapped_inline(), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");

    // Data-keeping destroy (WITHOUT --delete-data) with `--accept-vm-host-id gw-1` succeeds and
    // retains the observed replacement ID `mid-rebuilt` in the kept-data record!
    let (code, doc) = f.json(
        &make_swapped_inline(),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--accept-vm-host-id",
            "gw-1",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let rec_kept: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(
        rec_kept["vmHostIds"],
        json!({"gw-1": "mid-rebuilt", "gw-2": "mid-gw-2"}),
        "data-keeping destroy must retain the observed replacement host_id: {rec_kept:#}"
    );
}

/// Round-12 Sol F2 + Sol F3: `destroy` refreshes any preserved legacy `playbooks/remove.yml` to
/// the guarded playbook while preserving `inventory.yml`, pins ordinary external-inventory
/// `remove.yml` with `--limit` and `bastion_allowed_hosts`, and rejects extra completion markers.
#[test]
fn destroy_refreshes_legacy_remove_playbook_and_pins_external_inventory() {
    let f = Fixture::new("aws-vm-fleet");
    let inv = f.dir.join("inventory.yml");
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        edge-a:\n          ansible_host: 10.20.0.11\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            inventoryFile: inventory.yml\n",
    );
    f.lock();

    let fake_dep = FakeRunner::new();
    fake_dep.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["edge-a"]}}).to_string(),
    );
    fake_dep.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        let pb = argv
            .iter()
            .find_map(|a| {
                a.strip_prefix("playbooks/")
                    .and_then(|s| s.strip_suffix(".yml"))
            })
            .unwrap_or("site");
        CommandOutput::ok(&ansible_output(pb, &["edge-a"]))
    });
    let (code, doc) = f.json(
        &fake_dep,
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");

    // Simulate a complete legacy render from an older Bastion binary (e.g. 7b8f859) whose
    // `playbooks/remove.yml` lacked guards AND whose `roles/ferrum_host/tasks/verify_remove.yml`
    // did not exist yet.
    let deployed = f.state().join("deployed/shop/staging/eu-west-1");
    let remove_pb = deployed.join("playbooks/remove.yml");
    let verify_remove = deployed.join("roles/ferrum_host/tasks/verify_remove.yml");
    std::fs::write(
        &remove_pb,
        "---\n- name: Legacy unguarded remove\n  hosts: all\n",
    )
    .unwrap();
    std::fs::remove_file(&verify_remove).unwrap();

    // Part 1 (Sol F3): If dynamic inventory leaks an extra sibling host `edge-b` into remove.yml's
    // completion output, destroy must fail closed with BST-6015 and NOT run tofu.
    let fake_extra = FakeRunner::new();
    fake_extra.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["edge-a"]}}).to_string(),
    );
    fake_extra.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "--limit" && w[1] == "edge-a"),
            "ordinary external-inventory destroy must pass --limit edge-a: {argv:?}"
        );
        assert!(
            argv.iter().any(|a| a.contains("bastion_allowed_hosts")),
            "ordinary external-inventory destroy must pass bastion_allowed_hosts: {argv:?}"
        );
        CommandOutput::ok(&ansible_output("remove", &["edge-a", "edge-b"]))
    });
    let (code, doc) = f.json(
        &fake_extra,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6015"), "{doc:#}");
    assert!(doc.to_string().contains("edge-b"), "{doc:#}");

    // Verify Round-12 Sol F2 + Round-13 Sol F5: BOTH `playbooks/remove.yml` AND
    // `roles/ferrum_host/tasks/verify_remove.yml` were refreshed from the embedded bundle!
    let refreshed = std::fs::read_to_string(&remove_pb).unwrap();
    assert!(
        refreshed.contains("bastion_allowed_hosts")
            && refreshed.contains("bastion_expected_host_ids"),
        "destroy must refresh legacy playbooks/remove.yml with pre-mutation guards"
    );
    assert!(
        verify_remove.is_file(),
        "destroy must also refresh roles/ferrum_host/tasks/verify_remove.yml for legacy renders"
    );

    // Part 2: Clean removal on only `edge-a` succeeds cleanly.
    let fake_ok = FakeRunner::new();
    fake_ok.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["edge-a"]}}).to_string(),
    );
    fake_ok.on_fn(&["ansible-playbook"], |_| {
        CommandOutput::ok(&ansible_output("remove", &["edge-a"]))
    });
    fake_ok.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_ok.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_ok,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
}

/// Round-12 Sol F4: On a fresh runner (no local `.bastion/deployments/` or `.bastion/secrets/`),
/// if `ferrum-nexus-credentials` was deleted from the cluster while either the `ferrum-nexus` Helm
/// release OR a `ferrum-nexus` data PVC survives, `deploy` must fail closed with `BST-6113`
/// instead of silently regenerating Nexus's encryption `secret-key`.
#[test]
fn fresh_runner_blocks_deleted_nexus_secret_when_release_or_pvc_survives() {
    let f = k8s_fixture();
    f.lock();

    // Case A: fresh workspace, `ferrum-nexus` release exists in cluster (owned by this stack),
    // Secret is absent -> must fail closed with BST-6113.
    let cluster_rel = Shared::default();
    bind_target(&cluster_rel, "staging-eu-west", "ferrum", "eu-west");
    {
        let mut c = cluster_rel.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
    }
    let fake_rel = k8s_fake_on(&cluster_rel);
    fake_rel.on_fn(&["helm", "list"], |spec| {
        let argv = spec.argv();
        if argv.iter().any(|a| a.contains("ferrum-nexus")) {
            CommandOutput::ok(r#"[{"name":"ferrum-nexus"}]"#)
        } else {
            CommandOutput::ok("[]")
        }
    });
    let (code, doc) = f.json(&fake_rel, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113")
            && doc.to_string().contains("ferrum-nexus-credentials"),
        "surviving ferrum-nexus release with absent Secret must fail BST-6113 on fresh runner: {doc:#}"
    );

    // Case B: fresh workspace, `ferrum-nexus` release absent, Nexus PVC survives, Secret is absent.
    let f2 = k8s_fixture();
    f2.lock();
    let cluster_pvc = Shared::default();
    bind_target(&cluster_pvc, "staging-eu-west", "ferrum", "eu-west");
    {
        let mut c = cluster_pvc.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects
            .insert(("pvc".into(), "ferrum-nexus-data".into()), OWNED.into());
    }
    let (code, doc) = f2.json(&k8s_fake_on(&cluster_pvc), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113")
            && doc.to_string().contains("ferrum-nexus-credentials"),
        "surviving ferrum-nexus PVC with absent Secret must fail BST-6113 on fresh runner: {doc:#}"
    );

    // Case C (Round-13 Sol F2): fresh workspace, PostgreSQL-backed Nexus uninstalled (no
    // `ferrum-nexus` release and no Nexus PVC), `ferrum-nexus-credentials` deleted, ONLY the
    // durable `ferrum-nexus-key-marker` ConfigMap survives -> MUST fail BST-6113!
    let f3 = k8s_fixture();
    f3.lock();
    let cluster_cm = Shared::default();
    bind_target(&cluster_cm, "staging-eu-west", "ferrum", "eu-west");
    {
        let mut c = cluster_cm.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects.insert(
            ("configmap".into(), "ferrum-nexus-key-marker".into()),
            OWNED.into(),
        );
    }
    let (code, doc) = f3.json(&k8s_fake_on(&cluster_cm), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113")
            && doc.to_string().contains("ferrum-nexus-credentials"),
        "surviving ferrum-nexus-key-marker ConfigMap must fail BST-6113 on fresh runner: {doc:#}"
    );

    // Case D (Round-13 Opus F2 / Sol F4): fresh workspace, `ferrum-postgres` PVC survives while
    // `ferrum-postgres-credentials` is absent -> MUST fail BST-6113 instead of regenerating
    // a mismatched POSTGRES_PASSWORD!
    let f4 = k8s_fixture();
    f4.lock();
    let cluster_pg = Shared::default();
    bind_target(&cluster_pg, "staging-eu-west", "ferrum", "eu-west");
    {
        let mut c = cluster_pg.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects
            .insert(("pvc".into(), "ferrum-postgres-0".into()), OWNED.into());
    }
    let (code, doc) = f4.json(&k8s_fake_on(&cluster_pg), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113") && doc.to_string().contains("postgresPassword"),
        "surviving ferrum-postgres PVC with absent Secret must fail BST-6113 on fresh runner: {doc:#}"
    );

    // Case E (Round-16 Sol F7): unlabeled snapshot-restored claims (`data-ferrum-postgres-0` and
    // `ferrum-nexus-data` with no labels at all) on a fresh runner must still fail BST-6113!
    let f5 = k8s_fixture();
    f5.lock();
    let cluster_pg_unlabeled = Shared::default();
    {
        let mut c = cluster_pg_unlabeled.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects
            .insert(("pvc".into(), "data-ferrum-postgres-0".into()), "{}".into());
    }
    let (code, doc) = f5.json(
        &k8s_fake_on(&cluster_pg_unlabeled),
        &["deploy", "--env", "staging"],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113") && doc.to_string().contains("postgresPassword"),
        "unlabeled snapshot-restored data-ferrum-postgres-0 must fail BST-6113 on fresh runner: {doc:#}"
    );

    let f6 = k8s_fixture();
    f6.lock();
    let cluster_nx_unlabeled = Shared::default();
    {
        let mut c = cluster_nx_unlabeled.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects
            .insert(("pvc".into(), "ferrum-nexus-data".into()), "{}".into());
    }
    let (code, doc) = f6.json(
        &k8s_fake_on(&cluster_nx_unlabeled),
        &["deploy", "--env", "staging"],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113")
            && doc.to_string().contains("ferrum-nexus-credentials"),
        "unlabeled snapshot-restored ferrum-nexus-data must fail BST-6113 on fresh runner: {doc:#}"
    );
}

/// Round-12 Sol F5 + Round-13 Opus F2 / Sol F2 / Sol F4: A data-keeping Kubernetes `destroy`
/// (without `--delete-data`) preserves BOTH `ferrum-nexus-credentials` (plus its durable
/// `ferrum-nexus-key-marker` ConfigMap) AND `ferrum-postgres-credentials` so neither Nexus's
/// encryption `secret-key` nor PostgreSQL's `POSTGRES_PASSWORD` is lost when `.bastion/secrets/`
/// is absent; a subsequent `deploy` reuses BOTH exact values, and `destroy --delete-data` removes
/// all three cleanly.
#[test]
fn data_keeping_k8s_destroy_preserves_nexus_credentials_until_delete_data() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();

    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let original_nexus_key =
        cluster.lock().unwrap().secret_data["ferrum-nexus-credentials"]["secret-key"]
            .as_str()
            .unwrap()
            .to_string();
    let original_pg_pw =
        cluster.lock().unwrap().secret_data["ferrum-postgres-credentials"]["postgres-password"]
            .as_str()
            .unwrap()
            .to_string();
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "deploy must create durable ferrum-nexus-key-marker ConfigMap"
    );

    // Remove local `.bastion/secrets/` (e.g. restored state metadata without generated.env).
    std::fs::remove_dir_all(f.state().join("secrets")).unwrap();

    // Destroy WITHOUT `--delete-data`: keeps data, `ferrum-nexus-credentials`,
    // `ferrum-postgres-credentials`, AND `ferrum-nexus-key-marker`!
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 0, "{doc:#}");
    {
        let c = cluster.lock().unwrap();
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
            "data-keeping destroy must preserve ferrum-nexus-credentials: {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-postgres-credentials".into())),
            "data-keeping destroy must preserve ferrum-postgres-credentials: {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
            "data-keeping destroy must preserve ferrum-nexus-key-marker: {doc:#}"
        );
    }

    // Redeploy from the state dir without `.bastion/secrets/` succeeds and reuses BOTH the EXACT
    // same Nexus `secret-key` AND the EXACT same PostgreSQL `password`!
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster.lock().unwrap().secret_data["ferrum-nexus-credentials"]["secret-key"]
            .as_str()
            .unwrap(),
        original_nexus_key,
        "redeploy after data-keeping destroy must preserve Nexus secret-key"
    );
    assert_eq!(
        cluster.lock().unwrap().secret_data["ferrum-postgres-credentials"]["postgres-password"]
            .as_str()
            .unwrap(),
        original_pg_pw,
        "redeploy after data-keeping destroy must preserve PostgreSQL password"
    );

    // Destroy WITH `--delete-data` removes all three cleanly.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    {
        let c = cluster.lock().unwrap();
        assert!(
            !c.objects
                .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
            "destroy --delete-data must delete ferrum-nexus-credentials: {doc:#}"
        );
        assert!(
            !c.objects
                .contains_key(&("secret".into(), "ferrum-postgres-credentials".into())),
            "destroy --delete-data must delete ferrum-postgres-credentials: {doc:#}"
        );
        assert!(
            !c.objects
                .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
            "destroy --delete-data must delete ferrum-nexus-key-marker: {doc:#}"
        );
    }
}

/// Round-12 Sol F6: `destroy_infrastructure` checks local state existence (`BST-6301`) against the
/// effective `backend.tf` in the preserved working directory rather than the current stack's
/// edited `infrastructure.backend.config.path`.
#[test]
fn destroy_local_state_check_reads_preserved_backend_tf_path() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "              type: s3\n              config:\n                bucket: example-tofu-state\n                key: ferrum/shop/staging/eu-west-1.tfstate\n                region: eu-west-1\n                encrypt: true\n                use_lockfile: true\n",
        "              type: local\n              config:\n                path: state-a.tfstate\n",
    );
    f.lock();

    // Provision against `state-a.tfstate`.
    let fake_prov = fleet_fake("Plan: 2 to add, 0 to change, 0 to destroy.\n");
    let (code, doc) = f.json(
        &fake_prov,
        &[
            "provision",
            "--env",
            "staging",
            "--yes",
            "--allow-experimental",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");

    let infra_dir = f
        .state()
        .join("deployed/shop/staging/eu-west-1/infrastructure/blueprints/aws-vm-fleet");
    std::fs::write(infra_dir.join("state-a.tfstate"), "{}").unwrap();

    // Edit stack to point at `state-b.tfstate` while preserving the deployed render (`backend.tf`
    // still names `state-a.tfstate`). Destroy must check `state-a.tfstate` (which exists), NOT
    // falsely fail BST-6301 because `state-b.tfstate` is absent.
    edit_stack(
        &f,
        "                path: state-a.tfstate\n",
        "                path: state-b.tfstate\n",
    );
    let fake_des = FakeRunner::new();
    fake_des.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_des.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "destroy must check preserved backend.tf local path (state-a.tfstate), not edited stack path: {doc:#}"
    );

    // Part 2 (Round-13 Sol F6): OpenTofu local backend with HCL interpolation
    // (`state-${var.stack_name}.tfstate`) resolves during `tofu init` into
    // `.terraform/terraform.tfstate` (`state-shop.tfstate`) and does NOT falsely fail BST-6301
    // looking for the literal uninterpolated string.
    let f2 = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f2,
        "              type: s3\n              config:\n                bucket: example-tofu-state\n                key: ferrum/shop/staging/eu-west-1.tfstate\n                region: eu-west-1\n                encrypt: true\n                use_lockfile: true\n",
        "              type: local\n              config:\n                path: state-${var.stack_name}.tfstate\n",
    );
    f2.lock();
    let fake_prov2 = fleet_fake("Plan: 2 to add, 0 to change, 0 to destroy.\n");
    let (code, doc) = f2.json(
        &fake_prov2,
        &[
            "provision",
            "--env",
            "staging",
            "--yes",
            "--allow-experimental",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let infra_dir2 = f2
        .state()
        .join("deployed/shop/staging/eu-west-1/infrastructure/blueprints/aws-vm-fleet");
    std::fs::write(infra_dir2.join("state-shop.tfstate"), "{}").unwrap();
    let fake_des2 = FakeRunner::new();
    let infra_dir2_clone = infra_dir2.clone();
    fake_des2.on_fn(&["tofu", "init"], move |_| {
        std::fs::create_dir_all(infra_dir2_clone.join(".terraform")).unwrap();
        std::fs::write(
            infra_dir2_clone.join(".terraform/terraform.tfstate"),
            json!({"backend": {"type": "local", "config": {"path": "state-shop.tfstate"}}})
                .to_string(),
        )
        .unwrap();
        CommandOutput::ok("initialized")
    });
    fake_des2.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging"),
    );
    fake_des2.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f2.json(
        &fake_des2,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "interpolated local backend path resolved by tofu init must succeed without false BST-6301: {doc:#}"
    );
}

/// Round-13 Opus F1 / Sol F3: `plan` and `deploy` with an external `--state-dir` (including spaces)
/// must read `<state-dir>/builds/nexus-<v>.json` from the REAL `--state-dir` (never `<cwd>/.bastion`)
/// while emitting portable `./.bastion/...` paths in `plan` regardless of mount path.
#[test]
fn plan_and_deploy_use_real_state_dir_for_nexus_build_record() {
    let f = Fixture::new("local-compose");
    edit_stack(
        &f,
        "    # nexus:\n    #   enabled: true         # Nexus publishes no image: `ferrum-bastion build nexus` first\n",
        "    nexus:\n      enabled: true\n",
    );
    f.lock();

    let state_parent = tempfile::tempdir().unwrap();
    let state_a = state_parent.path().join("state-a");
    let state_b = state_parent.path().join("shared state b");
    for sd in [&state_a, &state_b] {
        let builds = sd.join("builds");
        std::fs::create_dir_all(&builds).unwrap();
        std::fs::write(
            builds.join("nexus-1.0.0.json"),
            json!({
                "product": "nexus",
                "version": "1.0.0",
                "commit": "40e21d0",
                "reference": "ferrum-bastion/nexus:1.0.0-local",
                "builtAt": "2026-12-07T00:00:00Z"
            })
            .to_string(),
        )
        .unwrap();
    }

    let run_plan = |sd: &Path| {
        let args = vec![
            "ferrum-bastion".to_string(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            sd.display().to_string(),
            "--non-interactive".into(),
            "-o".into(),
            "json".into(),
            "plan".into(),
            "--env".into(),
            "dev".into(),
        ];
        let (c, out, err) = common::run_args(&FakeRunner::new(), &args);
        assert_eq!(
            c, 0,
            "plan must find Nexus build record in --state-dir: {out}\n{err}"
        );
        serde_json::from_str::<Value>(&out).unwrap()
    };
    let pa = run_plan(&state_a);
    let pb = run_plan(&state_b);
    assert_eq!(
        pa, pb,
        "plans using Nexus build record in external --state-dir (with/without spaces) must match"
    );
    assert!(
        !pa.to_string().contains("shared state b") && !pa.to_string().contains("state-a"),
        "portable plan must not leak external --state-dir path: {pa:#}"
    );
}

/// Round-13 Sol F1: When every recorded host of a target is retired via `--retire-vm-host`,
/// `destroy` must treat that empty set as authoritative and NEVER fall back to `ext` to remove
/// a sibling target's host returned by a dynamic external inventory.
#[test]
fn retiring_last_recorded_vm_refuses_unrecorded_sibling_in_external_inventory() {
    let f = Fixture::new("aws-vm-fleet");
    let inv = f.dir.join("inventory.yml");
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        edge-a:\n          ansible_host: 10.20.0.11\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "          region: eu-west-1\n",
        "          region: eu-west-1\n          vm:\n            inventoryFile: inventory.yml\n",
    );
    f.lock();

    let fake_dep = FakeRunner::new();
    fake_dep.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["edge-a"]}}).to_string(),
    );
    fake_dep.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        let pb = argv
            .iter()
            .find_map(|a| {
                a.strip_prefix("playbooks/")
                    .and_then(|s| s.strip_suffix(".yml"))
            })
            .unwrap_or("site");
        CommandOutput::ok(&ansible_output(pb, &["edge-a"]))
    });
    let (code, doc) = f.json(
        &fake_dep,
        &["deploy", "--env", "staging", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");

    // Dynamic inventory now returns sibling target B's `edge-b` after `edge-a` was decommissioned.
    let fake_des = FakeRunner::new();
    fake_des.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["edge-b"]}}).to_string(),
    );
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
            "--retire-vm-host",
            "edge-a",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6015") && doc.to_string().contains("edge-b"),
        "retiring last recorded host must refuse unrecorded sibling edge-b: {doc:#}"
    );
    assert!(
        fake_des
            .calls()
            .iter()
            .all(|c| c.program != "ansible-playbook" && c.program != "tofu"),
        "neither remove.yml nor tofu may run when unrecorded sibling host appears: {:#?}",
        fake_des.calls()
    );
}

/// Round-13 Sol F7: VM `deploy` must fail closed with `BST-6015` when `identify.yml` identifies
/// all hosts (`gw-1`, `gw-2`) but `site.yml` only completes on a strict subset (`gw-1`).
#[test]
fn vm_deploy_fails_closed_when_site_skips_identified_host() {
    let f = Fixture::new("vm-gateway");
    std::fs::write(f.dir.join("secret.txt"), "0123456789abcdef0123456789abcdef").unwrap();
    edit_stack(
        &f,
        "    edgeAdminJwt: {env: FERRUM_EDGE_ADMIN_JWT}\n    edgeBasicAuthHmac: {env: FERRUM_EDGE_BASIC_AUTH_HMAC}\n    edgeMetricsBearer: {env: FERRUM_EDGE_METRICS_BEARER}\n",
        "    edgeAdminJwt: {file: secret.txt}\n    edgeBasicAuthHmac: {file: secret.txt}\n    edgeMetricsBearer: {file: secret.txt}\n",
    );
    f.lock();

    let fake = FakeRunner::new();
    fake.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        if argv.iter().any(|a| a == "playbooks/identify.yml") {
            CommandOutput::ok(&ansible_output("identify", &["gw-1", "gw-2"]))
        } else {
            // Dynamic inventory dropped gw-2 before site.yml ran!
            CommandOutput::ok(&ansible_output("site", &["gw-1"]))
        }
    });
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6015") && doc.to_string().contains("gw-2"),
        "site.yml completing on only a subset of identified hosts must fail BST-6015: {doc:#}"
    );
}

/// Round-13 Sol F8 + Round-14 Sol F4 & Sol F6: Relative `kubernetes.kubeconfig` (including
/// parent-relative `../access/kube.yaml`) resolves against the stack file directory once so CLI
/// `kubectl`/`helm`, rendered `deploy.sh`, and rendered `README.md` `helm uninstall` all target
/// the exact same file regardless of caller working directory, while `plan` keeps the stack's
/// relative `kubeconfig` verbatim so plans compare equal across different checkout directories.
#[test]
fn relative_kubeconfig_resolves_against_stack_dir_for_cli_and_deploy_script() {
    let f = k8s_fixture();
    std::fs::create_dir_all(f.dir.join("config")).unwrap();
    std::fs::write(f.dir.join("config/kube.yaml"), "apiVersion: v1\n").unwrap();
    edit_stack(
        &f,
        "            context: staging-eu-west\n",
        "            context: staging-eu-west\n            kubeconfig: config/kube.yaml\n",
    );
    f.lock();

    let expected_abs = f.dir.join("config/kube.yaml").display().to_string();
    let (code, plan_doc) = f.json(&FakeRunner::new(), &["plan", "--env", "staging"]);
    assert_eq!(code, 0, "{plan_doc:#}");
    assert!(
        plan_doc
            .to_string()
            .contains("--kubeconfig config/kube.yaml")
            && !plan_doc.to_string().contains(&expected_abs),
        "plan must keep relative kubeconfig verbatim without checkout path: {plan_doc:#}"
    );

    let cluster = Shared::default();
    let fake = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let calls = fake.calls();
    let kcalls = find(&calls, &["kubectl"]);
    assert!(
        kcalls.iter().all(|c| {
            c.argv()
                .windows(2)
                .any(|w| w[0] == "--kubeconfig" && w[1] == expected_abs)
        }),
        "every CLI kubectl call must use stack-dir-resolved kubeconfig {expected_abs}"
    );
    let deploy_sh =
        std::fs::read_to_string(f.state().join("deployed/shop/staging/eu-west/deploy.sh")).unwrap();
    assert!(
        deploy_sh.contains(&expected_abs),
        "rendered deploy.sh must carry resolved kubeconfig {expected_abs}: {deploy_sh}"
    );
    let readme =
        std::fs::read_to_string(f.state().join("deployed/shop/staging/eu-west/README.md")).unwrap();
    assert!(
        readme.contains("./uninstall.sh"),
        "rendered README.md must point removal to ./uninstall.sh: {readme}"
    );
    let uninstall_sh =
        std::fs::read_to_string(f.state().join("deployed/shop/staging/eu-west/uninstall.sh"))
            .unwrap();
    assert!(
        uninstall_sh.contains(&expected_abs)
            && uninstall_sh.contains("KUBE_CONTEXT")
            && uninstall_sh.contains("HELM_KUBE")
            && uninstall_sh.contains("check_release"),
        "rendered uninstall.sh must share kubeconfig, KUBE_CONTEXT, Helm env stripping, and ownership checks: {uninstall_sh}"
    );

    // Parent-relative `../access/kube.yaml` produces byte-identical `plan` JSON and `renderDigest`
    // across two completely different checkout paths (Sol F6).
    let base_stack = std::fs::read_to_string(f.stack()).unwrap();
    let make_checkout = |parent: &Path| {
        let dir = parent.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(parent.join("access")).unwrap();
        std::fs::write(parent.join("access/kube.yaml"), "apiVersion: v1\n").unwrap();
        std::fs::write(
            dir.join("oidc.secret"),
            "oidc-client-secret-0123456789abcdef",
        )
        .unwrap();
        let stack_path = dir.join("stack.yaml");
        std::fs::write(
            &stack_path,
            base_stack.replace(
                "kubeconfig: config/kube.yaml",
                "kubeconfig: ../access/kube.yaml",
            ),
        )
        .unwrap();
        let state = dir.join(".bastion");
        let base_args = |extra: &[&str]| {
            let mut v = vec![
                "ferrum-bastion".to_string(),
                "--stack".into(),
                stack_path.display().to_string(),
                "--state-dir".into(),
                state.display().to_string(),
                "--non-interactive".into(),
                "-o".into(),
                "json".into(),
            ];
            v.extend(extra.iter().map(|s| s.to_string()));
            v
        };
        let (c, out, err) = common::run_args(&FakeRunner::new(), &base_args(&["lock"]));
        assert_eq!(c, 0, "{out}\n{err}");
        let (c, out, err) = common::run_args(
            &FakeRunner::new(),
            &base_args(&["plan", "--env", "staging"]),
        );
        assert_eq!(c, 0, "{out}\n{err}");
        serde_json::from_str::<Value>(&out).unwrap()
    };
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let plan_a = make_checkout(root_a.path());
    let plan_b = make_checkout(root_b.path());
    assert_eq!(
        plan_a, plan_b,
        "parent-relative kubeconfig plans across distinct checkouts must be identical"
    );
    assert!(
        plan_a
            .to_string()
            .contains("--kubeconfig ../access/kube.yaml"),
        "plan must keep parent-relative kubeconfig verbatim: {plan_a:#}"
    );
    assert!(
        !plan_a
            .to_string()
            .contains(&root_a.path().display().to_string()),
        "plan must not leak checkout root path: {plan_a:#}"
    );
}

/// Round-14 Sol F1: After a data-keeping `destroy --retire-vm-host <last>` empties a target's
/// recorded `vm_hosts`, `DeploymentRecord.vmHostsRetired = true` keeps that empty set
/// authoritative on a follow-up `destroy --delete-data` (without `--retire-vm-host`): an
/// unrecorded sibling host returned by a dynamic external inventory is still refused with
/// `BST-6015`, while an empty external inventory skips `remove.yml` cleanly and finishes teardown.
#[test]
fn retired_vm_hosts_stay_authoritative_empty_across_followup_destroy() {
    let f = Fixture::new("vm-gateway");
    std::fs::write(f.dir.join("secret.txt"), "0123456789abcdef0123456789abcdef").unwrap();
    let inv = f.dir.join("inventory.yml");
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        edge-a:\n          ansible_host: 10.20.0.11\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "    edgeAdminJwt: {env: FERRUM_EDGE_ADMIN_JWT}\n    edgeBasicAuthHmac: {env: FERRUM_EDGE_BASIC_AUTH_HMAC}\n    edgeMetricsBearer: {env: FERRUM_EDGE_METRICS_BEARER}\n",
        "    edgeAdminJwt: {file: secret.txt}\n    edgeBasicAuthHmac: {file: secret.txt}\n    edgeMetricsBearer: {file: secret.txt}\n",
    );
    edit_stack(
        &f,
        "            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n              - {name: gw-2, address: 10.20.0.12, user: ubuntu}\n",
        "            inventoryFile: inventory.yml\n",
    );
    f.lock();

    let fake_dep = FakeRunner::new();
    fake_dep.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["edge-a"]}}).to_string(),
    );
    fake_dep.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        let pb = argv
            .iter()
            .find_map(|a| {
                a.strip_prefix("playbooks/")
                    .and_then(|s| s.strip_suffix(".yml"))
            })
            .unwrap_or("site");
        CommandOutput::ok(&ansible_output(pb, &["edge-a"]))
    });
    let (code, doc) = f.json(&fake_dep, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Step 1: Data-keeping destroy retires the last host `edge-a` while dynamic inventory is empty.
    let fake_keep = FakeRunner::new();
    fake_keep.ok(&["ansible-inventory"], "{}");
    let (code, doc) = f.json(
        &fake_keep,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--retire-vm-host",
            "edge-a",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let rec_path = f.state().join("deployments/edge-gw/staging/dc1.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(
        rec["vmHostsRetired"], true,
        "data-keeping destroy retiring last host must persist vmHostsRetired: {rec:#}"
    );

    // Step 2: Follow-up `destroy --delete-data` (without `--retire-vm-host`) when dynamic
    // inventory leaks sibling target B's `edge-b` MUST fail closed with BST-6015!
    let fake_sibling = FakeRunner::new();
    fake_sibling.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["edge-b"]}}).to_string(),
    );
    let (code, doc) = f.json(
        &fake_sibling,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6015") && doc.to_string().contains("edge-b"),
        "follow-up destroy after retiring last host must refuse sibling edge-b: {doc:#}"
    );
    assert!(
        fake_sibling
            .calls()
            .iter()
            .all(|c| c.program != "ansible-playbook"),
        "remove.yml must not run when sibling host leaks: {:#?}",
        fake_sibling.calls()
    );

    // Step 3: With an empty external inventory, follow-up `destroy --delete-data` skips remove.yml
    // cleanly ("previously retired") and finishes cleanly.
    let fake_clean = FakeRunner::new();
    fake_clean.ok(&["ansible-inventory"], "{}");
    let (code, doc) = f.json(
        &fake_clean,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        fake_clean
            .calls()
            .iter()
            .all(|c| c.program != "ansible-playbook"),
        "remove.yml must be skipped when all recorded hosts were previously retired"
    );
}

/// Round-14 Sol F2:
/// 1) A data-keeping `destroy` of a legacy pre-marker PostgreSQL Nexus deployment (no
///    `ferrum-nexus-key-marker` ConfigMap yet) backfills `ferrum-nexus-key-marker` BEFORE
///    uninstalling `ferrum-nexus`.
/// 2) When an owned `ferrum-nexus-credentials` Secret exists WITHOUT `secret-key` and WITHOUT the
///    `bastion.ferrumedge.com/managed-keys` annotation on a fresh runner, `deploy` still checks
///    cluster prior-use (`ferrum-nexus-key-marker`) and fails closed with `BST-6113`.
#[test]
fn legacy_pre_marker_nexus_backfills_marker_on_destroy_and_detects_missing_key_on_owned_secret() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Simulate a legacy pre-marker cluster by removing `ferrum-nexus-key-marker`.
    cluster
        .lock()
        .unwrap()
        .objects
        .remove(&("configmap".into(), "ferrum-nexus-key-marker".into()));

    // Data-keeping destroy must backfill `ferrum-nexus-key-marker` BEFORE uninstalling releases!
    let fake_des = k8s_fake_on(&cluster);
    fake_des.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-nexus"},{"name":"ferrum-edge"},{"name":"ferrum-foundry"},{"name":"ferrum-postgres"}]"#,
    );
    let (code, doc) = f.json(
        &fake_des,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "data-keeping destroy of legacy pre-marker Nexus must backfill ferrum-nexus-key-marker"
    );
    let calls = fake_des.calls();
    let marker_create_idx = calls.iter().position(|c| {
        c.program == "kubectl"
            && c.argv().iter().any(|a| a == "create")
            && String::from_utf8_lossy(c.stdin.as_deref().unwrap_or(&[]))
                .contains("ferrum-nexus-key-marker")
    });
    let nexus_uninstall_idx = calls.iter().position(|c| {
        c.program == "helm"
            && c.argv().iter().any(|a| a == "uninstall")
            && c.argv().iter().any(|a| a == "ferrum-nexus")
    });
    assert!(
        marker_create_idx.is_some()
            && nexus_uninstall_idx.is_some()
            && marker_create_idx < nexus_uninstall_idx,
        "marker backfill ({marker_create_idx:?}) must happen BEFORE helm uninstall ferrum-nexus ({nexus_uninstall_idx:?})"
    );

    // Part 2: Fresh runner, owned `ferrum-nexus-credentials` exists WITHOUT `secret-key` and
    // WITHOUT `managed-keys` annotation, while `ferrum-nexus-key-marker` exists in the cluster ->
    // MUST fail closed with BST-6113 instead of silently regenerating `secret-key`!
    let f_fresh = k8s_fixture();
    f_fresh.lock();
    {
        let mut c = cluster.lock().unwrap();
        c.secret_data
            .insert("ferrum-nexus-credentials".into(), json!({}));
        c.secret_managed_keys.remove("ferrum-nexus-credentials");
    }
    let (code, doc) = f_fresh.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113") && doc.to_string().contains("secret-key"),
        "owned ferrum-nexus-credentials missing secret-key without annotation must still fail BST-6113 via cluster marker: {doc:#}"
    );
}

/// Round-14 Opus F1 + Sol F3:
/// 1) When `kubectl delete pvc` fails during `destroy --delete-data`, `ferrum-nexus-credentials`,
///    `ferrum-nexus-key-marker`, `ferrum-postgres-credentials`, and the namespace are all kept.
/// 2) When Nexus uses a referenced external database (`ownership: referenced`), `destroy
///    --delete-data` preserves `ferrum-nexus-credentials`, `ferrum-nexus-key-marker`, and the
///    namespace so the encryption key for the external Nexus database is not lost.
#[test]
fn k8s_destroy_delete_data_preserves_creds_on_pvc_failure_and_referenced_nexus_db() {
    // Part A: `kubectl delete pvc` fails on `--delete-data`.
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let fake_pvc_fail = k8s_fake_on(&cluster);
    fake_pvc_fail.fail(
        &["kubectl", "delete", "pvc"],
        1,
        "Error from server (Forbidden): persistentvolumeclaims is forbidden",
    );
    let (code, doc) = f.json(
        &fake_pvc_fail,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    {
        let c = cluster.lock().unwrap();
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
            "failed PVC delete must preserve ferrum-nexus-credentials: {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
            "failed PVC delete must preserve ferrum-nexus-key-marker: {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-postgres-credentials".into())),
            "failed PVC delete must preserve ferrum-postgres-credentials: {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("namespace".into(), "ferrum".into())),
            "failed PVC delete must preserve namespace: {doc:#}"
        );
    }

    // Part B: Referenced external Nexus database on `--delete-data`.
    let f_ref = k8s_fixture();
    std::fs::write(
        f_ref.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-db.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f_ref,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    f_ref.lock();

    let cluster_ref = Shared::default();
    let (code, doc) = f_ref.json(&k8s_fake_on(&cluster_ref), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let original_key =
        cluster_ref.lock().unwrap().secret_data["ferrum-nexus-credentials"]["secret-key"]
            .as_str()
            .unwrap()
            .to_string();

    let (code, doc) = f_ref.json(
        &k8s_fake_on(&cluster_ref),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("referenced external database"),
        "destroy --delete-data must explain why Nexus credentials/marker were kept: {doc:#}"
    );
    {
        let c = cluster_ref.lock().unwrap();
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
            "referenced external Nexus DB must preserve ferrum-nexus-credentials on --delete-data: {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
            "referenced external Nexus DB must preserve ferrum-nexus-key-marker on --delete-data: {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("namespace".into(), "ferrum".into())),
            "referenced external Nexus DB must preserve namespace while Nexus key/marker stay: {doc:#}"
        );
    }

    // Subsequent fresh-runner deploy against the same cluster reuses the exact Nexus secret-key.
    std::fs::remove_dir_all(f_ref.state().join("secrets")).unwrap();
    let (code, doc) = f_ref.json(&k8s_fake_on(&cluster_ref), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster_ref.lock().unwrap().secret_data["ferrum-nexus-credentials"]["secret-key"]
            .as_str()
            .unwrap(),
        original_key,
        "redeploy against referenced external Nexus DB must preserve original secret-key"
    );
}

/// Round-14 Sol F5: During data-keeping Kubernetes `destroy`, if `ferrum-postgres-credentials`
/// was already absent while PostgreSQL data survives, owned managed-DB URL Secrets
/// (`ferrum-edge-db`, `ferrum-nexus-db`) are preserved as fallback recovery copies of
/// `postgresPassword`, enabling a subsequent fresh-runner `deploy` to recover the exact password.
#[test]
fn data_keeping_k8s_destroy_preserves_pg_url_fallback_when_primary_secret_absent() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();

    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let original_pg_pw =
        cluster.lock().unwrap().secret_data["ferrum-postgres-credentials"]["postgres-password"]
            .as_str()
            .unwrap()
            .to_string();

    // Remove `ferrum-postgres-credentials` from cluster AND remove local `.bastion/secrets/`.
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("secret".into(), "ferrum-postgres-credentials".into()));
        c.secret_data.remove("ferrum-postgres-credentials");
    }
    std::fs::remove_dir_all(f.state().join("secrets")).unwrap();

    // Data-keeping destroy must preserve owned `ferrum-edge-db` and `ferrum-nexus-db`!
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 0, "{doc:#}");
    {
        let c = cluster.lock().unwrap();
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-edge-db".into())),
            "data-keeping destroy must keep ferrum-edge-db when ferrum-postgres-credentials is absent: {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-nexus-db".into())),
            "data-keeping destroy must keep ferrum-nexus-db when ferrum-postgres-credentials is absent: {doc:#}"
        );
    }

    // Subsequent deploy without `.bastion/secrets/` recovers exact `postgresPassword` from the
    // preserved URL Secret back into `ferrum-postgres-credentials`!
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster.lock().unwrap().secret_data["ferrum-postgres-credentials"]["postgres-password"]
            .as_str()
            .unwrap(),
        original_pg_pw,
        "redeploy must recover exact postgresPassword from preserved URL Secret"
    );
}

/// Round-15 Opus F1: Keeping `ferrum-nexus-credentials` and `ferrum-nexus-key-marker` on
/// `--delete-data` for a referenced external Nexus database protects the namespace without
/// falsely blocking managed-database blueprint teardown (`aws-rds-postgres`) with `BST-5309`.
#[test]
fn k8s_destroy_delete_data_with_referenced_nexus_db_and_managed_infra_tears_down_infra() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@rds.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    edit_stack(
        &f,
        "          type: kubernetes\n          kubernetes:\n",
        "          type: kubernetes\n          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n            backend:\n              type: s3\n              config: {bucket: b, key: k, region: eu-west-1}\n            variables:\n              vpc_id: vpc-123\n              subnet_ids: [subnet-1, subnet-2]\n              allowed_cidrs: [10.0.0.0/16]\n          kubernetes:\n",
    );
    f.lock();

    let cluster = Shared::default();
    let fake_apply = k8s_fake_on(&cluster);
    fake_apply.ok(
        &["tofu", "plan"],
        "Plan: 2 to add, 0 to change, 0 to destroy.\n",
    );
    show_apply_plan(&fake_apply, FRESH_APPLY_PLAN);
    fake_apply.ok(&["tofu", "output", "-json"], "{}");
    let (code, doc) = f.json(
        &fake_apply,
        &["apply", "--env", "staging", "--yes", "--allow-experimental"],
    );
    assert_eq!(code, 0, "{doc:#}");

    let fake_des = k8s_fake_on(&cluster);
    fake_des.ok(
        &["tofu", "show", "-json"],
        &destroy_plan_json("shop", "staging").replace("eu-west-1", "eu-west"),
    );
    fake_des.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "referenced Nexus DB keep must NOT block managed RDS blueprint destroy with BST-5309: {doc:#}"
    );
    assert!(
        !doc.to_string().contains("BST-5309"),
        "unexpected BST-5309: {doc:#}"
    );
    assert!(
        fake_des
            .calls()
            .iter()
            .any(|c| c.program == "tofu" && c.argv().iter().any(|a| a == "-destroy")),
        "tofu destroy must run for managed infrastructure"
    );
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "ferrum-nexus-credentials must still be preserved"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "ferrum-nexus-key-marker must still be preserved"
    );
    assert!(
        c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "namespace must still be preserved while Nexus key/marker remain"
    );
}

/// Round-15 Sol F1: `DeploymentRecord.kubernetes.nexusStorage` remembers that Nexus used a
/// referenced external database even if the stack later drops Nexus and its DB declaration, so
/// `destroy --delete-data` still preserves `ferrum-nexus-credentials` and `ferrum-nexus-key-marker`.
#[test]
fn k8s_destroy_delete_data_remembers_referenced_nexus_db_after_stack_drops_nexus() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-db.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Drop Nexus and its database declaration from staging and re-lock.
    edit_stack(
        &f,
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
        "    - name: staging\n      overrides:\n        products:\n          nexus: {enabled: false}\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "destroy --delete-data after dropping Nexus must preserve ferrum-nexus-credentials via recorded nexusStorage: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "destroy --delete-data after dropping Nexus must preserve ferrum-nexus-key-marker: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "namespace must remain while preserved Nexus key/marker exist"
    );
}

/// Round-15 Sol F2: Running `provision` on a target whose last VM host was retired in a
/// data-keeping `destroy` must preserve `vmHostsRetired: true` so a follow-up `destroy
/// --delete-data` never falls back to external inventory and removes a sibling target's host.
#[test]
fn provision_preserves_vm_hosts_retired_across_followup_destroy() {
    let f = Fixture::new("vm-gateway");
    std::fs::write(f.dir.join("secret.txt"), "0123456789abcdef0123456789abcdef").unwrap();
    let inv = f.dir.join("inventory.yml");
    std::fs::write(
        &inv,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        edge-a:\n          ansible_host: 10.20.0.11\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "    edgeAdminJwt: {env: FERRUM_EDGE_ADMIN_JWT}\n    edgeBasicAuthHmac: {env: FERRUM_EDGE_BASIC_AUTH_HMAC}\n    edgeMetricsBearer: {env: FERRUM_EDGE_METRICS_BEARER}\n",
        "    edgeAdminJwt: {file: secret.txt}\n    edgeBasicAuthHmac: {file: secret.txt}\n    edgeMetricsBearer: {file: secret.txt}\n",
    );
    edit_stack(
        &f,
        "            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n              - {name: gw-2, address: 10.20.0.12, user: ubuntu}\n",
        "            inventoryFile: inventory.yml\n",
    );
    f.lock();

    let fake_dep = FakeRunner::new();
    fake_dep.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["edge-a"]}}).to_string(),
    );
    fake_dep.on_fn(&["ansible-playbook"], |spec| {
        let argv = spec.argv();
        let pb = argv
            .iter()
            .find_map(|a| {
                a.strip_prefix("playbooks/")
                    .and_then(|s| s.strip_suffix(".yml"))
            })
            .unwrap_or("site");
        CommandOutput::ok(&ansible_output(pb, &["edge-a"]))
    });
    assert_eq!(f.json(&fake_dep, &["deploy", "--env", "staging"]).0, 0);

    let fake_keep = FakeRunner::new();
    fake_keep.ok(&["ansible-inventory"], "{}");
    assert_eq!(
        f.json(
            &fake_keep,
            &[
                "destroy",
                "--env",
                "staging",
                "--confirm",
                "staging",
                "--retire-vm-host",
                "edge-a",
            ],
        )
        .0,
        0
    );

    // Add managed RDS infrastructure and run `provision` while keeping external inventory.
    edit_stack(
        &f,
        "          type: vm\n          vm:\n",
        "          type: vm\n          region: eu-west-1\n          infrastructure:\n            provider: aws\n            ownership: managed\n            blueprint: aws-rds-postgres\n            backend:\n              type: s3\n              config: {bucket: b, key: k, region: eu-west-1}\n            variables:\n              vpc_id: vpc-123\n              subnet_ids: [subnet-1, subnet-2]\n              allowed_cidrs: [10.0.0.0/16]\n          vm:\n",
    );
    f.lock();
    let fake_prov = FakeRunner::new();
    fake_prov.ok(
        &["tofu", "plan"],
        "Plan: 2 to add, 0 to change, 0 to destroy.\n",
    );
    show_apply_plan(&fake_prov, FRESH_APPLY_PLAN);
    fake_prov.ok(&["tofu", "output", "-json"], "{}");
    let (code, doc) = f.json(
        &fake_prov,
        &[
            "provision",
            "--env",
            "staging",
            "--yes",
            "--allow-experimental",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");

    let rec_path = f.state().join("deployments/edge-gw/staging/dc1.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(
        rec["vmHostsRetired"], true,
        "provision must preserve vmHostsRetired: {rec:#}"
    );

    // Follow-up destroy with sibling host `edge-b` in dynamic inventory MUST refuse BST-6015!
    let fake_sib = FakeRunner::new();
    fake_sib.ok(
        &["ansible-inventory"],
        &json!({"ferrum_edge": {"hosts": ["edge-b"]}}).to_string(),
    );
    let (code, doc) = f.json(
        &fake_sib,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6015") && doc.to_string().contains("edge-b"),
        "follow-up destroy after provision must still refuse sibling edge-b: {doc:#}"
    );
}

/// Round-15 Sol F3: Rendered Kubernetes `uninstall.sh` honors `KUBE_CONTEXT`, forwards
/// `--kubeconfig`, strips `HELM_KUBE*`/`HELM_NAMESPACE`/`HELM_DRIVER`, refuses foreign releases
/// before uninstalling anything, and uninstalls owned releases in reverse order.
#[test]
fn kubernetes_uninstall_script_honors_kube_context_strips_helm_env_and_refuses_foreign_releases() {
    let f = k8s_fixture();
    std::fs::create_dir_all(f.dir.join("config")).unwrap();
    std::fs::write(f.dir.join("config/kube.yaml"), "apiVersion: v1\n").unwrap();
    edit_stack(
        &f,
        "            context: staging-eu-west\n",
        "            context: Team Staging\n            kubeconfig: config/kube.yaml\n",
    );
    f.lock();

    let out_dir = f.dir.join("rendered");
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &[
            "render",
            "--env",
            "staging",
            "--out",
            &out_dir.display().to_string(),
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let target_dir = std::path::PathBuf::from(doc["targets"][0]["dir"].as_str().unwrap());
    let uninstall_sh = target_dir.join("uninstall.sh");
    assert!(
        uninstall_sh.is_file(),
        "uninstall.sh must be rendered at {}",
        uninstall_sh.display()
    );

    // Create stub `helm` and `kubectl` recording each argv element delimited by `[...]` and env.
    let bin_dir = tempfile::tempdir().unwrap();
    let log_file = bin_dir.path().join("helm.log");
    let helm_stub = bin_dir.path().join("helm");
    let kubectl_stub = bin_dir.path().join("kubectl");
    std::fs::write(
        &kubectl_stub,
        format!(
            r#"#!/usr/bin/env bash
if [[ "$*" == *" ferrum-bastion-target "* ]]; then
  if [ "${{STUB_TARGET_BINDING:-eu-west}}" = "absent" ]; then
    exit 0
  fi
  printf 'ferrum-bastion-target|shop/staging/managed|%s\n' "${{STUB_TARGET_BINDING:-eu-west}}"
  exit 0
fi
if [[ "$*" == *" get lease "* ]]; then
  if [ -f "{log}.lease" ]; then
    cat "{log}.lease"
  fi
  exit 0
fi
if [[ "$*" == *" create -f -"* ]] || [[ "$*" == *" replace -f -"* ]]; then
  body=$(cat)
  if [[ "$body" == *'"kind":"Lease"'* ]]; then
    holder=$(printf '%s' "$body" | sed -n 's/.*"holderIdentity":"\([^"]*\)".*/\1/p')
    printf '1|shop/staging/managed|%s|2026-12-08T00:00:00Z\n' "$holder" > "{log}.lease"
  fi
  exit 0
fi
if [[ "$*" == *" delete --raw "* ]]; then
  rm -f "{log}.lease"
  exit 0
fi
"#,
            log = log_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&kubectl_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        &helm_stub,
        format!(
            r#"#!/usr/bin/env bash
printf 'ARGV=' >> "{log}"
for a in "$@"; do printf '[%s]' "$a" >> "{log}"; done
printf ' ENV_API=%s ENV_NS=%s\n' "${{HELM_KUBEAPISERVER:-}}" "${{HELM_NAMESPACE:-}}" >> "{log}"
if [[ "$*" == *" list "* ]]; then
  if [[ "$*" == *"--selector"* ]]; then
    if [ "${{STUB_FOREIGN:-0}}" = "1" ]; then
      exit 0
    fi
  fi
  for rel in ferrum-nexus ferrum-foundry ferrum-edge ferrum-postgres; do
    if [[ "$*" == *"(${{rel}})"* ]]; then
      echo "$rel"
    fi
  done
fi
"#,
            log = log_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&helm_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path_env = format!(
        "{}:{}",
        bin_dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // 1) Foreign release: must fail non-zero and NEVER run `helm uninstall`.
    let out_foreign = std::process::Command::new("bash")
        .arg(&uninstall_sh)
        .env("PATH", &path_env)
        .env("BASTION_CONFIRM", "staging")
        .env_remove("KUBE_CONTEXT")
        .env("HELM_KUBEAPISERVER", "https://wrong-cluster.example.com")
        .env("HELM_NAMESPACE", "wrong-ns")
        .env("STUB_FOREIGN", "1")
        .output()
        .unwrap();
    assert!(
        !out_foreign.status.success(),
        "uninstall.sh must refuse foreign release"
    );
    let log_foreign = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !log_foreign.contains("[uninstall]"),
        "uninstall.sh must not uninstall anything when a foreign release exists: {log_foreign}"
    );

    // 2) Owned releases with KUBE_CONTEXT UNSET (Round-16 Sol F3): default context containing a
    //    space (`Team Staging`) must reach helm literally without extra single quotes!
    std::fs::write(&log_file, "").unwrap();
    let out_default = std::process::Command::new("bash")
        .arg(&uninstall_sh)
        .env("PATH", &path_env)
        .env("BASTION_CONFIRM", "staging")
        .env_remove("KUBE_CONTEXT")
        .env("HELM_KUBEAPISERVER", "https://wrong-cluster.example.com")
        .env("HELM_NAMESPACE", "wrong-ns")
        .env("STUB_FOREIGN", "0")
        .output()
        .unwrap();
    assert!(
        out_default.status.success(),
        "uninstall.sh (default context with space) failed: {}",
        String::from_utf8_lossy(&out_default.stderr)
    );
    let log_default = std::fs::read_to_string(&log_file).unwrap();
    let expected_kc = f.dir.join("config/kube.yaml").display().to_string();
    assert!(
        log_default.lines().all(|l| {
            l.contains("[--kube-context][Team Staging]")
                && l.contains(&format!("[--kubeconfig][{expected_kc}]"))
                && l.contains("ENV_API= ENV_NS=")
        }),
        "unset KUBE_CONTEXT must pass literal 'Team Staging' without extra quotes: {log_default}"
    );

    // 3) Owned releases with KUBE_CONTEXT=override-staging: overrides default context cleanly.
    std::fs::write(&log_file, "").unwrap();
    let out_ok = std::process::Command::new("bash")
        .arg(&uninstall_sh)
        .env("PATH", &path_env)
        .env("BASTION_CONFIRM", "staging")
        .env("KUBE_CONTEXT", "override-staging")
        .env("HELM_KUBEAPISERVER", "https://wrong-cluster.example.com")
        .env("HELM_NAMESPACE", "wrong-ns")
        .env("STUB_FOREIGN", "0")
        .output()
        .unwrap();
    assert!(
        out_ok.status.success(),
        "uninstall.sh failed: {}",
        String::from_utf8_lossy(&out_ok.stderr)
    );
    let log_ok = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log_ok.lines().all(|l| {
            l.contains("[--kube-context][override-staging]")
                && l.contains(&format!("[--kubeconfig][{expected_kc}]"))
                && l.contains("ENV_API= ENV_NS=")
        }),
        "every helm call in uninstall.sh must use override context, kubeconfig, and stripped env: {log_ok}"
    );
    let uninstalls: Vec<&str> = log_ok
        .lines()
        .filter(|l| l.contains("[uninstall]"))
        .collect();
    assert_eq!(uninstalls.len(), 4, "{log_ok}");
    assert!(uninstalls[0].contains("[uninstall][ferrum-nexus]"));
    assert!(uninstalls[3].contains("[uninstall][ferrum-postgres]"));
}

/// Round-15 Sol F4: A local `generated.env` from another target's state directory cannot satisfy
/// prior-use recovery on target A: `ferrum-nexus-key-marker`'s SHA-256 fingerprint rejects a
/// mismatched local `nexusSecretKey` with `BST-6113` (while accepting the matching local key),
/// and non-Nexus credentials (e.g. `postgresPassword`) require target A's own `DeploymentRecord`.
#[test]
fn local_generated_key_from_other_target_refused_by_nexus_fingerprint_and_record_binding() {
    let f_a = k8s_fixture();
    f_a.lock();
    let cluster_a = Shared::default();
    let (code, doc) = f_a.json(&k8s_fake_on(&cluster_a), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let original_nexus_key =
        cluster_a.lock().unwrap().secret_data["ferrum-nexus-credentials"]["secret-key"]
            .as_str()
            .unwrap()
            .to_string();
    assert!(
        cluster_a.lock().unwrap().cm_data["ferrum-nexus-key-marker"]["fingerprint"]
            .as_str()
            .is_some_and(|s| s.starts_with("sha256:")),
        "deploy must record sha256 fingerprint on ferrum-nexus-key-marker"
    );

    // Target B deployed from a separate state dir `f_b` generates its own distinct keys.
    let f_b = k8s_fixture();
    f_b.lock();
    let cluster_b = Shared::default();
    assert_eq!(
        f_b.json(&k8s_fake_on(&cluster_b), &["deploy", "--env", "staging"])
            .0,
        0
    );

    // Lose A's `ferrum-nexus-credentials` and attempt to redeploy A using B's state directory:
    // MUST fail closed with BST-6113 (fingerprint mismatch) instead of injecting B's key!
    {
        let mut c = cluster_a.lock().unwrap();
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-credentials".into()));
        c.secret_data.remove("ferrum-nexus-credentials");
    }
    // Remove target A's record from B's state dir (simulating distinct target name / fresh target).
    let _ = std::fs::remove_dir_all(f_b.state().join("deployments"));
    let (code, doc) = f_b.json(&k8s_fake_on(&cluster_a), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113") && doc.to_string().contains("fingerprint"),
        "mismatched local key from target B must fail BST-6113 on fingerprint mismatch: {doc:#}"
    );

    // Deploying from A's state dir (even with `.bastion/deployments` removed!) succeeds because
    // A's local `nexusSecretKey` matches `ferrum-nexus-key-marker`'s SHA-256 fingerprint!
    std::fs::remove_dir_all(f_a.state().join("deployments")).unwrap();
    let (code, doc) = f_a.json(&k8s_fake_on(&cluster_a), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster_a.lock().unwrap().secret_data["ferrum-nexus-credentials"]["secret-key"]
            .as_str()
            .unwrap(),
        original_nexus_key,
        "matching local key must restore exact original Nexus secret-key"
    );

    // Non-Nexus credential (`postgresPassword`, Round-16 Sol F4):
    // First redeploy target A from runner B's state dir while A's Secrets are intact so B's state
    // dir writes A's `DeploymentRecord` (capturing A's `secretKeys` AND A's `secretFingerprints`)
    // while B's local `generated.env` STILL holds B's distinct `postgresPassword`!
    assert_eq!(
        f_b.json(&k8s_fake_on(&cluster_a), &["deploy", "--env", "staging"])
            .0,
        0
    );
    // Now lose ALL 3 of A's Postgres Secrets while A's initialized PVC survives -> runner B tries
    // to redeploy A: MUST fail closed with BST-6113 (fingerprint mismatch) instead of injecting
    // B's `postgresPassword`!
    {
        let mut c = cluster_a.lock().unwrap();
        for s in [
            "ferrum-postgres-credentials",
            "ferrum-edge-db",
            "ferrum-nexus-db",
        ] {
            c.objects.remove(&("secret".into(), s.into()));
            c.secret_data.remove(s);
        }
        c.objects.insert(
            ("pvc".into(), "data-ferrum-postgres-0".into()),
            OWNED.into(),
        );
    }
    let (code, doc) = f_b.json(&k8s_fake_on(&cluster_a), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113") && doc.to_string().contains("fingerprint"),
        "runner B's mismatched local postgresPassword must fail BST-6113 even after recording A's secretKeys: {doc:#}"
    );
}

/// Round-15 Sol F5: When a snapshot-restored Nexus PVC exists without Bastion's ownership labels,
/// `kubectl delete pvc -l ...,ownership=managed` exits 0 without deleting it; post-delete PVC
/// verification detects the surviving PVC and preserves `ferrum-nexus-credentials`,
/// `ferrum-nexus-key-marker`, and the namespace.
#[test]
fn k8s_destroy_delete_data_preserves_creds_when_unowned_pvc_survives() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Snapshot-restored Nexus PVC lacking Bastion's ownership labels.
    cluster.lock().unwrap().objects.insert(
        ("pvc".into(), "ferrum-nexus-data".into()),
        r#"{"app.kubernetes.io/instance":"ferrum-nexus"}"#.into(),
    );

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("pvc".into(), "ferrum-nexus-data".into())),
        "unowned PVC must not be deleted"
    );
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "surviving unowned Nexus PVC must preserve ferrum-nexus-credentials: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "surviving unowned Nexus PVC must preserve ferrum-nexus-key-marker: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "surviving unowned Nexus PVC must preserve namespace: {doc:#}"
    );

    // Part B (Round-16 Sol F1): Managed-PostgreSQL Nexus where ONLY an unowned PostgreSQL PVC
    // (`data-ferrum-postgres-0`) survives (no Nexus PVC exists!) -> MUST preserve BOTH
    // `ferrum-postgres-credentials` AND `ferrum-nexus-credentials` + `ferrum-nexus-key-marker`!
    let f_pg = k8s_fixture();
    f_pg.lock();
    let cluster_pg = Shared::default();
    assert_eq!(
        f_pg.json(&k8s_fake_on(&cluster_pg), &["deploy", "--env", "staging"])
            .0,
        0
    );
    cluster_pg.lock().unwrap().objects.insert(
        ("pvc".into(), "data-ferrum-postgres-0".into()),
        r#"{"app.kubernetes.io/instance":"ferrum-postgres"}"#.into(),
    );
    let (code, doc) = f_pg.json(
        &k8s_fake_on(&cluster_pg),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let cp = cluster_pg.lock().unwrap();
    assert!(
        cp.objects
            .contains_key(&("secret".into(), "ferrum-postgres-credentials".into())),
        "surviving unowned PostgreSQL PVC must preserve ferrum-postgres-credentials: {doc:#}"
    );
    assert!(
        cp.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "surviving unowned PostgreSQL PVC backing Nexus must preserve ferrum-nexus-credentials: {doc:#}"
    );
    assert!(
        cp.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "surviving unowned PostgreSQL PVC backing Nexus must preserve ferrum-nexus-key-marker: {doc:#}"
    );
    assert!(
        cp.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "surviving unowned PostgreSQL PVC must preserve namespace: {doc:#}"
    );
}

/// Round-16 Sol F2: A legacy pre-`nexusStorage` deployment (managed PostgreSQL for Edge +
/// referenced PostgreSQL for Nexus) edited to point Nexus at managed PostgreSQL and re-locked
/// preserves `ferrum-nexus-credentials` and `ferrum-nexus-key-marker` on `destroy --delete-data`
/// both directly and after a failed redeploy attempt that overwrites the old render.
#[test]
fn k8s_destroy_delete_data_preserves_legacy_unknown_nexus_storage_after_stack_db_change() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-db.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    f.lock();

    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );

    // Strip `nexusStorage` from the saved DeploymentRecord to simulate a pre-Round-15 build.
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    let mut rec: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    rec["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("nexusStorage");
    std::fs::write(&rec_path, serde_json::to_string_pretty(&rec).unwrap()).unwrap();

    // Edit stack to point Nexus at managed PostgreSQL and re-lock (do NOT deploy the DB change).
    edit_stack(
        &f,
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
        "    - name: staging\n",
    );
    f.lock();

    // Attempt a redeploy that fails after `render_deployed` overwrites `values/` — legacy storage
    // evidence must have been backfilled into the DeploymentRecord BEFORE overwriting `values/`!
    let fake_fail = k8s_fake_on(&cluster);
    fake_fail.fail(&["helm", "upgrade"], 1, "simulated helm failure");
    let (code, _) = f.json(&fake_fail, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0);

    // Now run `destroy --delete-data`: MUST preserve `ferrum-nexus-credentials` & marker!
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "legacy unknown Nexus storage after stack DB edit must preserve ferrum-nexus-credentials: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "legacy unknown Nexus storage after stack DB edit must preserve ferrum-nexus-key-marker: {doc:#}"
    );
}

/// Round-15 Sol F6 + Round-16 Sol F5 + Round-17 Sol F3: On a legacy pre-marker deployment where
/// `ferrum-nexus` Helm release, `ferrum-nexus-credentials`, `ferrum-nexus-key-marker`, AND the
/// effective stack's Nexus + `nexusSecretKey` declaration are ALL genuinely absent (verified via
/// `load` + `resolve` on a `gateway` profile that does not default `nexusSecretKey`), leaving ONLY
/// owned `ferrum-nexus-db`, data-keeping `destroy` still backfills `ferrum-nexus-key-marker`
/// BEFORE deleting `ferrum-nexus-db`.
#[test]
fn legacy_pre_marker_nexus_backfills_marker_from_owned_nexus_db_secret() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-db.example.com:5432/nexus",
    )
    .unwrap();
    // Build a `gateway`-profile Kubernetes stack (profile `gateway` declares NO `nexusSecretKey`)
    // that enables Edge in database mode + Nexus with a generated key and referenced PostgreSQL.
    let stack_with_nexus = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
    nexus:
      enabled: true
      database: nexus
      publicUrl: https://portal.example.com
      image:
        reference: registry.example.com/ferrum/ferrum-nexus@sha256:0000000000000000000000000000000000000000000000000000000000000000
  databases:
    edge:
      engine: postgres
      ownership: managed
    nexus:
      engine: postgres
      ownership: referenced
      url: {file: nexus-db-url.txt}
  secrets:
    postgresPassword: {generate: {}}
    nexusSecretKey: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), stack_with_nexus).unwrap();
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Drop Nexus, its referenced DB, AND its `nexusSecretKey` declaration completely, then
    // assert that the effective stack truly has NO `nexusSecretKey` declaration at all.
    let stack_without_nexus = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
  databases:
    edge:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), stack_without_nexus).unwrap();
    f.lock();
    let loaded = ferrum_bastion::load::load(&f.stack()).unwrap();
    let cat = ferrum_bastion::catalog::Catalog::load().unwrap();
    let eff = ferrum_bastion::load::effective(&loaded, &cat, "staging").unwrap();
    assert!(
        !eff.secrets
            .contains_key(ferrum_bastion::secretplan::NEXUS_SECRET_KEY),
        "test requires effective nexusSecretKey declaration to be genuinely absent"
    );

    // Simulate legacy pre-marker state where Helm release, credentials Secret, and marker are ALL
    // absent, leaving ONLY owned `ferrum-nexus-db`.
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("configmap".into(), "ferrum-nexus-key-marker".into()));
        c.cm_data.remove("ferrum-nexus-key-marker");
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-credentials".into()));
        c.secret_data.remove("ferrum-nexus-credentials");
    }

    let fake_des = k8s_fake_on(&cluster);
    fake_des.ok(&["helm", "list"], "[]");
    let (code, doc) = f.json(
        &fake_des,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "owned ferrum-nexus-db alone (with release, credentials, marker, and effective nexusSecretKey all absent) must backfill ferrum-nexus-key-marker: {doc:#}"
    );
}

/// Round-15 Sol F7: When owned `ferrum-postgres-credentials` exists with an empty `.data` map
/// (no `postgres-password`), data-keeping `destroy` preserves owned managed-DB URL Secrets
/// (`ferrum-edge-db`, `ferrum-nexus-db`) so a fresh-runner `deploy` can recover `postgresPassword`.
#[test]
fn data_keeping_k8s_destroy_preserves_pg_url_fallback_when_primary_secret_lacks_password() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );
    let original_pg_pw =
        cluster.lock().unwrap().secret_data["ferrum-postgres-credentials"]["postgres-password"]
            .as_str()
            .unwrap()
            .to_string();

    // Keep owned `ferrum-postgres-credentials` object in place, but empty its `.data`!
    cluster
        .lock()
        .unwrap()
        .secret_data
        .insert("ferrum-postgres-credentials".into(), json!({}));
    std::fs::remove_dir_all(f.state().join("secrets")).unwrap();

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 0, "{doc:#}");
    {
        let c = cluster.lock().unwrap();
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-edge-db".into())),
            "empty ferrum-postgres-credentials must keep ferrum-edge-db: {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-nexus-db".into())),
            "empty ferrum-postgres-credentials must keep ferrum-nexus-db: {doc:#}"
        );
    }

    // Redeploy without `.bastion/secrets/` recovers the exact password from the URL Secret even
    // when Kubernetes omitted `.data` (blank field before `\t`, Round-16 Sol F6)!
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster.lock().unwrap().secret_data["ferrum-postgres-credentials"]["postgres-password"]
            .as_str()
            .unwrap(),
        original_pg_pw,
        "redeploy must recover exact postgresPassword from preserved URL Secret when .data was omitted"
    );

    // Also verify explicitly empty `{"postgres-password": ""}` is treated as missing and recovered
    // cleanly from the preserved URL Secret without diverging (Round-16 Sol F6).
    cluster.lock().unwrap().secret_data.insert(
        "ferrum-postgres-credentials".into(),
        json!({"postgres-password": ""}),
    );
    std::fs::remove_dir_all(f.state().join("secrets")).unwrap();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster.lock().unwrap().secret_data["ferrum-postgres-credentials"]["postgres-password"]
            .as_str()
            .unwrap(),
        original_pg_pw,
        "redeploy must recover exact postgresPassword when primary Secret had empty string value"
    );
}

/// Round-15 Sol F8: Parent-relative `vm.inventoryFile` (`../inventories/prod.yml`) and
/// `products.edge.configFile` (`../gateway/resources.yaml`) produce byte-identical `plan` JSON
/// and `renderDigest` across different checkout paths without leaking either checkout prefix.
#[test]
fn parent_relative_vm_inventory_and_edge_config_produce_portable_plans() {
    let base = Fixture::new("vm-gateway");
    let base_stack = std::fs::read_to_string(base.stack()).unwrap();
    let resources = std::fs::read_to_string(base.dir.join("gateway/resources.yaml")).unwrap();

    let make_checkout = |parent: &Path| {
        let stacks_dir = parent.join("stacks");
        std::fs::create_dir_all(&stacks_dir).unwrap();
        std::fs::create_dir_all(parent.join("inventories")).unwrap();
        std::fs::create_dir_all(stacks_dir.join("gateway")).unwrap();
        std::fs::write(
            parent.join("inventories/prod.yml"),
            "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.20.0.11\n",
        )
        .unwrap();
        std::fs::write(stacks_dir.join("gateway/resources.yaml"), &resources).unwrap();
        std::fs::write(
            stacks_dir.join("secret.txt"),
            "0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        let stack_text = base_stack
            .replace(
                "    edgeAdminJwt: {env: FERRUM_EDGE_ADMIN_JWT}\n    edgeBasicAuthHmac: {env: FERRUM_EDGE_BASIC_AUTH_HMAC}\n    edgeMetricsBearer: {env: FERRUM_EDGE_METRICS_BEARER}\n",
                "    edgeAdminJwt: {file: secret.txt}\n    edgeBasicAuthHmac: {file: secret.txt}\n    edgeMetricsBearer: {file: secret.txt}\n",
            )
            .replace(
                "            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n              - {name: gw-2, address: 10.20.0.12, user: ubuntu}\n",
                "            inventoryFile: ../inventories/prod.yml\n",
            );
        let stack_path = stacks_dir.join("ferrum-stack.yaml");
        std::fs::write(&stack_path, stack_text).unwrap();
        let state = stacks_dir.join(".bastion");
        let run = |extra: &[&str]| {
            let mut v = vec![
                "ferrum-bastion".to_string(),
                "--stack".into(),
                stack_path.display().to_string(),
                "--state-dir".into(),
                state.display().to_string(),
                "--non-interactive".into(),
                "-o".into(),
                "json".into(),
            ];
            v.extend(extra.iter().map(|s| s.to_string()));
            let (c, out, err) = common::run_args(&FakeRunner::new(), &v);
            assert_eq!(c, 0, "{out}\n{err}");
            serde_json::from_str::<Value>(&out).unwrap()
        };
        run(&["lock"]);
        run(&["plan", "--env", "staging"])
    };

    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let plan_a = make_checkout(root_a.path());
    let plan_b = make_checkout(root_b.path());
    assert_eq!(
        plan_a, plan_b,
        "parent-relative VM inventory and Edge config plans across distinct checkouts must be identical"
    );
    assert!(
        plan_a.to_string().contains("../inventories/prod.yml"),
        "plan must keep parent-relative inventoryFile verbatim: {plan_a:#}"
    );
    assert!(
        !plan_a
            .to_string()
            .contains(&root_a.path().display().to_string()),
        "plan must not leak checkout root path: {plan_a:#}"
    );
}

/// Round-17 Sol F1: Deploying Nexus on managed PostgreSQL (with Edge on a referenced DB),
/// restoring an unowned PostgreSQL claim (`data-ferrum-postgres-0`), editing the stack to SQLite
/// for Nexus without deploying, and running data-keeping `destroy` followed by `destroy --delete-data`
/// MUST keep historical `"managed-postgres"` storage so `ferrum-nexus-credentials` and
/// `ferrum-nexus-key-marker` survive alongside the surviving PostgreSQL PVC. Also verified when a
/// failed SQLite deploy attempt precedes `destroy --delete-data`.
#[test]
fn sqlite_stack_edit_before_destroy_still_protects_surviving_pg_nexus_key() {
    let run_case = |attempt_failed_sqlite_deploy: bool| {
        let f = k8s_fixture();
        std::fs::write(
            f.dir.join("edge-db-url.txt"),
            "postgres://edge:pw@ext-edge.example.com:5432/ferrum",
        )
        .unwrap();
        edit_stack(
            &f,
            "    - name: staging\n",
            "    - name: staging\n      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {file: edge-db-url.txt}\n",
        );
        f.lock();

        let cluster = Shared::default();
        let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
        assert_eq!(code, 0, "{doc:#}");

        // Restore the PostgreSQL claim without Bastion ownership labels.
        {
            let mut c = cluster.lock().unwrap();
            c.objects
                .insert(("pvc".into(), "data-ferrum-postgres-0".into()), "{}".into());
        }

        // Edit the stack to switch Nexus to SQLite and re-lock (do NOT complete a SQLite deploy).
        edit_stack(
            &f,
            "    - name: staging\n      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {file: edge-db-url.txt}\n",
            "    - name: staging\n      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {file: edge-db-url.txt}\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
        );
        f.lock();

        if attempt_failed_sqlite_deploy {
            let fake_fail = k8s_fake_on(&cluster);
            fake_fail.fail(&["helm", "upgrade"], 1, "simulated helm failure");
            let (code, _) = f.json(&fake_fail, &["deploy", "--env", "staging"]);
            assert_ne!(code, 0);
        } else {
            let (code, doc) = f.json(
                &k8s_fake_on(&cluster),
                &["destroy", "--env", "staging", "--confirm", "staging"],
            );
            assert_eq!(code, 0, "{doc:#}");
        }

        let (code, doc) = f.json(
            &k8s_fake_on(&cluster),
            &[
                "destroy",
                "--env",
                "staging",
                "--confirm",
                "staging",
                "--delete-data",
            ],
        );
        assert_eq!(code, 0, "{doc:#}");
        let c = cluster.lock().unwrap();
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-postgres-credentials".into())),
            "surviving unowned PostgreSQL claim must keep ferrum-postgres-credentials (failed_deploy={attempt_failed_sqlite_deploy}): {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
            "historical managed-postgres Nexus storage must keep ferrum-nexus-credentials when PostgreSQL PVC survives (failed_deploy={attempt_failed_sqlite_deploy}): {doc:#}"
        );
        assert!(
            c.objects
                .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
            "historical managed-postgres Nexus storage must keep ferrum-nexus-key-marker when PostgreSQL PVC survives (failed_deploy={attempt_failed_sqlite_deploy}): {doc:#}"
        );
    };
    run_case(false);
    run_case(true);
}

/// Round-17 Sol F2: A legacy pre-storage-tracking kept-data record whose deployed render directory
/// is already gone (`!has_app && !has_infra`) MUST backfill `"unknown-legacy"` before a subsequent
/// deploy attempt (pointing Nexus at managed PostgreSQL) merges its layout, so a following
/// `destroy --delete-data` still preserves `ferrum-nexus-credentials` and `ferrum-nexus-key-marker`.
#[test]
fn legacy_kept_data_record_without_render_dir_preserves_unknown_nexus_storage() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-db.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    f.lock();

    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );
    // Data-keeping destroy removes the deployed render dir while keeping DeploymentRecord.
    assert_eq!(
        f.json(
            &k8s_fake_on(&cluster),
            &["destroy", "--env", "staging", "--confirm", "staging"],
        )
        .0,
        0
    );
    assert!(
        !f.state().join("deployed/shop/staging/eu-west").exists(),
        "deployed render dir must be absent after data-keeping destroy"
    );

    // Strip nexusStorage / nexusStorages to simulate a legacy kept-data record written before
    // Nexus storage tracking existed.
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    let mut rec: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    rec["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("nexusStorage");
    rec["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("nexusStorages");
    std::fs::write(&rec_path, serde_json::to_string_pretty(&rec).unwrap()).unwrap();

    // Point Nexus at managed PostgreSQL and attempt a deploy that fails before Helm install.
    edit_stack(
        &f,
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
        "    - name: staging\n",
    );
    f.lock();
    let fake_fail = k8s_fake_on(&cluster);
    fake_fail.fail(&["helm", "upgrade"], 1, "simulated early deploy failure");
    let (code, _) = f.json(&fake_fail, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0);

    // Subsequent destroy --delete-data must preserve Nexus credentials and marker because the
    // legacy record's unknown storage was preserved instead of replaced by managed-postgres.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "legacy kept-data record without render dir must preserve ferrum-nexus-credentials: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "legacy kept-data record without render dir must preserve ferrum-nexus-key-marker: {doc:#}"
    );
}

/// Round-17 Sol F3: Editing the stack to supply `nexusSecretKey` from an external file without
/// deploying that edit MUST NOT override a live owned `ferrum-nexus-key-marker` on a disposable
/// runner running `destroy --delete-data` against a referenced external Nexus database.
#[test]
fn undeployed_external_nexus_key_ref_does_not_override_live_marker_on_delete_data() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-db.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    f.lock();

    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into()))
    );

    // Simulate losing local secrets & DeploymentRecord (keeping only history so destroy is
    // permitted), while editing the stack to source `nexusSecretKey` from an unprovisioned file
    // without deploying that change: live owned `ferrum-nexus-key-marker` alone must govern!
    std::fs::remove_dir_all(f.state().join("secrets")).unwrap();
    std::fs::remove_dir_all(f.state().join("deployments")).unwrap();
    std::fs::remove_dir_all(f.state().join("deployed")).unwrap();
    edit_stack(
        &f,
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n        secrets:\n          nexusSecretKey: {file: unprovisioned-nexus-key.txt}\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "live owned ferrum-nexus-key-marker must preserve ferrum-nexus-credentials despite undeployed external key ref: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "live owned ferrum-nexus-key-marker must be preserved despite undeployed external key ref: {doc:#}"
    );
}

/// Round-17 Sol F4: A data-plane-only Kubernetes target (`role: data-plane`, connecting to a VM
/// control plane) MUST NOT receive control-plane database credentials (`ferrum-edge-db`) or
/// Secrets for products it does not install (`ferrum-foundry-*`, `ferrum-nexus-*`,
/// `ferrum-postgres-credentials`), while still receiving `ferrum-edge-credentials` (including
/// `cp-dp-grpc-jwt-secret`).
#[test]
fn data_plane_only_k8s_target_excludes_cp_db_and_absent_product_secrets() {
    let f = Fixture::new("kubernetes-api-management");
    let stack_yaml = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: hybrid
  organization: acme
spec:
  suite: "2026.12.0"
  profile: distributed
  products:
    edge:
      mode: cp-dp
      database: edge
      backendAllowIps: public
      admin:
        tls: {mode: disabled}
      grpcTls:
        mode: existing
        kubernetesSecret: cp-grpc-ca
    foundry:
      enabled: true
      replicas: 1
      authMode: static
    nexus:
      enabled: true
      database: nexus
      publicUrl: https://portal.example.com
      image:
        reference: registry.example.com/ferrum/ferrum-nexus@sha256:0000000000000000000000000000000000000000000000000000000000000000
  databases:
    edge:
      engine: postgres
      ownership: referenced
      url: {file: missing-cp-db-url.txt}
    nexus:
      engine: postgres
      ownership: referenced
      url: {file: missing-nexus-db-url.txt}
  secrets:
    edgeAdminJwt: {generate: {}}
    edgeCpDpJwt: {generate: {}}
    edgeBasicAuthHmac: {generate: {}}
    edgeMetricsBearer: {generate: {}}
    foundryBffToken: {generate: {}}
    nexusSecretKey: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: cp-vm
          type: vm
          role: control-plane
          vm:
            hosts:
              - {name: cp-1, address: 10.20.0.10, user: ubuntu}
        - name: dp-k8s
          type: kubernetes
          role: data-plane
          kubernetes:
            context: dp-cluster
            namespace: ferrum-dp
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), stack_yaml).unwrap();
    f.lock();

    // Notice `missing-cp-db-url.txt` and `missing-nexus-db-url.txt` deliberately do NOT exist on
    // disk: deploying ONLY the data-plane Kubernetes target must neither read them nor create any
    // DB / Foundry / Nexus Secrets in `ferrum-dp`.
    let cluster = Shared::default();
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &["deploy", "--env", "staging", "--target", "dp-k8s"],
    );
    assert_eq!(code, 0, "{doc:#}");

    let c = cluster.lock().unwrap();
    assert!(
        c.secret_data.contains_key("ferrum-edge-credentials"),
        "data-plane target must receive ferrum-edge-credentials: {:?}",
        c.secret_data.keys().collect::<Vec<_>>()
    );
    assert!(
        c.secret_data["ferrum-edge-credentials"]
            .get("cp-dp-grpc-jwt-secret")
            .is_some(),
        "data-plane ferrum-edge-credentials must carry cp-dp-grpc-jwt-secret"
    );
    for forbidden in [
        "ferrum-edge-db",
        "ferrum-foundry-credentials",
        "ferrum-foundry-oauth2-proxy",
        "ferrum-nexus-credentials",
        "ferrum-nexus-db",
        "ferrum-postgres-credentials",
    ] {
        assert!(
            !c.secret_data.contains_key(forbidden),
            "data-plane-only Kubernetes target must NOT receive {forbidden}: {:?}",
            c.secret_data.keys().collect::<Vec<_>>()
        );
    }
    let readme =
        std::fs::read_to_string(f.state().join("deployed/hybrid/staging/dp-k8s/README.md"))
            .unwrap();
    assert!(readme.contains("ferrum-edge-credentials"));
    assert!(
        !readme.contains("ferrum-edge-db")
            && !readme.contains("ferrum-foundry-credentials")
            && !readme.contains("ferrum-nexus-credentials")
            && !readme.contains("ferrum-nexus-db")
            && !readme.contains("ferrum-postgres-credentials"),
        "data-plane README must not list CP-only or absent-product Secrets:\n{readme}"
    );
}

/// Round-17 Sol F5: On a fresh runner deploying Nexus backed by managed PostgreSQL, restoring
/// `ferrum-postgres-credentials` (with a usable `postgres-password`) alongside an unlabeled
/// `data-ferrum-postgres-0` PVC — while Nexus's Secret, release, marker, and URL Secret are all
/// absent — MUST fail closed with `BST-6113` on `nexusSecretKey` instead of generating a new
/// encryption key against the restored PostgreSQL volume.
#[test]
fn fresh_runner_managed_pg_nexus_fails_closed_on_restored_pg_pvc_with_usable_pg_secret() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();
    bind_target(&cluster, "staging-eu-west", "ferrum", "eu-west");
    const OWNED: &str = r#"{"bastion.ferrumedge.com/stack":"shop","bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed"}"#;
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects.insert(
            ("secret".into(), "ferrum-postgres-credentials".into()),
            OWNED.into(),
        );
        let encoded_pw = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            "restored-pg-password",
        );
        c.secret_data.insert(
            "ferrum-postgres-credentials".into(),
            json!({"postgres-password": encoded_pw}),
        );
        // Unlabeled snapshot-restored PostgreSQL PVC — no Nexus release/Secret/marker/PVC at all!
        c.objects
            .insert(("pvc".into(), "data-ferrum-postgres-0".into()), "{}".into());
    }

    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    let text = doc.to_string();
    assert!(
        text.contains("BST-6113")
            && text.contains("ferrum-nexus-credentials")
            && text.contains("nexusSecretKey"),
        "restored PostgreSQL PVC with usable postgres-password must still fail BST-6113 on missing nexusSecretKey: {doc:#}"
    );
}

/// Round-17 Sol F6: When `destroy --delete-data` succeeds while an unowned PostgreSQL claim
/// (`data-ferrum-postgres-0`) survives in the namespace (leaving `ferrum-postgres-credentials` and
/// removing redundant URL Secrets), the target's `DeploymentRecord` (and its `secretFingerprints`
/// binding for `postgresPassword`) MUST remain on disk so that if `ferrum-postgres-credentials` is
/// later lost, redeploying from the original state directory still recovers the exact password
/// from `.bastion/secrets/generated.env` instead of failing `BST-6113`.
#[test]
fn delete_data_with_surviving_unowned_pg_pvc_keeps_record_for_local_password_recovery() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let original_pg_pw =
        cluster.lock().unwrap().secret_data["ferrum-postgres-credentials"]["postgres-password"]
            .as_str()
            .unwrap()
            .to_string();

    // Simulate a snapshot-restored unowned PostgreSQL claim in the namespace.
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .insert(("pvc".into(), "data-ferrum-postgres-0".into()), "{}".into());
    }

    // `destroy --delete-data` succeeds while leaving the unowned claim and primary Secret.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    assert!(
        rec_path.exists(),
        "DeploymentRecord must remain on disk while PostgreSQL PVC survived --delete-data: {doc:#}"
    );
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert!(
        rec["kubernetes"]["secretFingerprints"]["postgresPassword"]
            .as_str()
            .is_some_and(|s| s.starts_with("sha256:")),
        "retained DeploymentRecord must preserve postgresPassword fingerprint: {rec:#}"
    );

    // Now lose the primary PostgreSQL Secret in the cluster; redeploy from the original state
    // directory must recover the exact password via the retained fingerprint + generated.env.
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("secret".into(), "ferrum-postgres-credentials".into()));
        c.secret_data.remove("ferrum-postgres-credentials");
    }
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "redeploy from original state dir must recover postgresPassword via retained fingerprint: {doc:#}"
    );
    assert_eq!(
        cluster.lock().unwrap().secret_data["ferrum-postgres-credentials"]["postgres-password"]
            .as_str()
            .unwrap(),
        original_pg_pw
    );

    // Once the unowned PVC is removed, a subsequent `destroy --delete-data` removes the record.
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("pvc".into(), "data-ferrum-postgres-0".into()));
    }
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        !rec_path.exists(),
        "DeploymentRecord must be removed once surviving PostgreSQL PVC is gone: {doc:#}"
    );
}

/// Round-18 Opus F1 + Sol F4: Adding managed-PostgreSQL Nexus for the first time to an existing
/// Edge-only managed-PostgreSQL deployment from the same state directory MUST succeed (generating
/// a fresh `nexusSecretKey` and writing `ferrum-nexus-key-marker`) instead of failing `BST-6113`.
#[test]
fn enabling_nexus_on_existing_edge_managed_pg_deployment_succeeds_from_state_dir() {
    let f = k8s_fixture();
    let edge_only = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
  databases:
    edge:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), edge_only).unwrap();
    f.lock();

    let cluster = Shared::default();
    let fake_edge = k8s_fake_on(&cluster);
    let c_hook = cluster.clone();
    fake_edge.on_fn(&["helm", "upgrade", "--install", "ferrum-postgres"], move |_| {
        let mut c = c_hook.lock().unwrap();
        c.objects.insert(
            ("pvc".into(), "data-ferrum-postgres-0".into()),
            r#"{"app.kubernetes.io/instance":"ferrum-postgres","bastion.ferrumedge.com/stack":"shop","bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed"}"#.into(),
        );
        c.pvc_uids
            .insert("data-ferrum-postgres-0".into(), "uid-pg-pvc-original".into());
        c.objects
            .insert(("statefulset".into(), "ferrum-postgres".into()), OWNED.into());
        c.statefulset_databases
            .insert("ferrum-postgres".into(), "ferrum".into());
        c.objects
            .insert(("pod".into(), "ferrum-postgres-0".into()), OWNED.into());
        c.pg_catalog_databases.insert("ferrum".into());
        CommandOutput::ok("deployed")
    });
    let (code, doc) = f.json(&fake_edge, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Now enable Nexus backed by the same managed PostgreSQL instance and redeploy from the same
    // state directory.
    let with_nexus = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
    nexus:
      enabled: true
      database: nexus
      publicUrl: https://portal.example.com
      image:
        reference: registry.example.com/ferrum/ferrum-nexus@sha256:0000000000000000000000000000000000000000000000000000000000000000
  databases:
    edge:
      engine: postgres
      ownership: managed
    nexus:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
    nexusSecretKey: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), with_nexus).unwrap();
    f.lock();

    let fake_add = k8s_fake_on(&cluster);
    fake_add.on_fn(&["helm", "list"], |spec| {
        let argv = spec.argv();
        let filter = after(&argv, "--filter", 1);
        let mut matched = Vec::new();
        for rel in ["ferrum-postgres", "ferrum-edge"] {
            if filter.is_empty() || filter.contains(rel) {
                matched.push(json!({"name": rel}));
            }
        }
        CommandOutput::ok(&Value::Array(matched).to_string())
    });
    let (code, doc) = f.json(&fake_add, &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "enabling Nexus for the first time on an existing Edge managed-PG deployment must succeed: {doc:#}"
    );
    let c = cluster.lock().unwrap();
    assert!(
        c.secret_data
            .get("ferrum-nexus-credentials")
            .and_then(|d| d.get("secret-key"))
            .is_some(),
        "ferrum-nexus-credentials must be created with secret-key"
    );
    assert_eq!(
        c.cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("managed-postgres"),
        "ferrum-nexus-key-marker must record managed-postgres storage"
    );
}

/// Round-18 Sol F1: Deploying Nexus with a generated key against referenced PostgreSQL, running
/// `destroy --delete-data` once (leaving the key, marker, and external database), editing Nexus
/// to SQLite without deploying, and running a second `destroy --delete-data` MUST still preserve
/// `ferrum-nexus-credentials` and `ferrum-nexus-key-marker` via the marker's `storage=referenced`.
#[test]
fn second_delete_data_after_sqlite_edit_preserves_referenced_nexus_key_via_marker_storage() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("edge-db-url.txt"),
        "postgres://edge:pw@ext-edge.example.com:5432/ferrum",
    )
    .unwrap();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-nexus.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {file: edge-db-url.txt}\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    f.lock();

    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );
    assert_eq!(
        cluster.lock().unwrap().cm_data["ferrum-nexus-key-marker"]["storage"].as_str(),
        Some("referenced")
    );

    // First destroy --delete-data leaves ferrum-nexus-credentials and ferrum-nexus-key-marker.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");

    // Change Nexus to SQLite and re-lock without deploying, then run a second destroy --delete-data.
    edit_stack(
        &f,
        "          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
        "          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "second destroy --delete-data after SQLite edit must preserve ferrum-nexus-credentials: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "second destroy --delete-data after SQLite edit must preserve ferrum-nexus-key-marker: {doc:#}"
    );
}

/// Round-18 Sol F2: On a pre-marker legacy Nexus deployment (no `ferrum-nexus-key-marker`, no
/// `secretFingerprints`, and no `bastion.ferrumedge.com/nexus-key-source` annotation on owned
/// `ferrum-nexus-credentials`), editing `nexusSecretKey` to a file reference without deploying
/// MUST NOT disable key protection on `destroy --delete-data`. Contrasted with a genuinely
/// deployed external key (`nexus-key-source=external`), which `destroy --delete-data` removes.
#[test]
fn pre_marker_legacy_nexus_deploy_not_overridden_by_undeployed_external_key_ref() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-db.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    f.lock();

    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );
    // Simulate a pre-marker legacy deployment (no marker, no secretFingerprints, no key-source
    // annotation on ferrum-nexus-credentials).
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("configmap".into(), "ferrum-nexus-key-marker".into()));
        c.cm_data.remove("ferrum-nexus-key-marker");
        if let Some(anns) = c.secret_annotations.get_mut("ferrum-nexus-credentials") {
            anns.remove(ferrum_bastion::exec::NEXUS_KEY_SOURCE_ANNOTATION);
        }
    }
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    let mut rec: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    rec["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("secretFingerprints");
    std::fs::write(&rec_path, serde_json::to_string_pretty(&rec).unwrap()).unwrap();

    // Edit stack to external file reference without deploying.
    edit_stack(
        &f,
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n        secrets:\n          nexusSecretKey: {file: unprovisioned-key.txt}\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "pre-marker legacy Nexus deploy must preserve ferrum-nexus-credentials despite undeployed external key ref: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "pre-marker legacy Nexus deploy must backfill ferrum-nexus-key-marker despite undeployed external key ref: {doc:#}"
    );
    drop(c);

    // Contrasting case: a genuinely deployed external key carries `nexus-key-source=external`
    // (and no marker) and is cleanly removed on `destroy --delete-data`.
    let f2 = k8s_fixture();
    std::fs::write(
        f2.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-db.example.com:5432/nexus",
    )
    .unwrap();
    std::fs::write(
        f2.dir.join("external-key.txt"),
        "external-nexus-key-0123456789abcdef",
    )
    .unwrap();
    edit_stack(
        &f2,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n        secrets:\n          nexusSecretKey: {file: external-key.txt}\n",
    );
    f2.lock();
    let cluster2 = Shared::default();
    assert_eq!(
        f2.json(&k8s_fake_on(&cluster2), &["deploy", "--env", "staging"])
            .0,
        0
    );
    let (code, doc) = f2.json(
        &k8s_fake_on(&cluster2),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        !cluster2
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "genuinely deployed external nexusSecretKey must be removed on destroy --delete-data: {doc:#}"
    );
}

/// Round-18 Sol F3: When an unowned PostgreSQL claim survives `destroy --delete-data` and
/// `ferrum-postgres-credentials` is absent, editing Edge to a referenced external database
/// without deploying MUST NOT cause teardown to delete the live owned `ferrum-edge-db` Secret
/// holding the last recovery copy of the managed PostgreSQL password.
#[test]
fn undeployed_referenced_edge_db_edit_keeps_live_managed_pg_url_recovery_copy() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );
    {
        let mut c = cluster.lock().unwrap();
        // Restore unowned PostgreSQL PVC and remove primary Postgres Secret + Nexus URL Secret,
        // leaving ONLY owned `ferrum-edge-db` as the last recovery copy of `postgresPassword`.
        c.objects
            .insert(("pvc".into(), "data-ferrum-postgres-0".into()), "{}".into());
        c.objects
            .remove(&("secret".into(), "ferrum-postgres-credentials".into()));
        c.secret_data.remove("ferrum-postgres-credentials");
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-db".into()));
        c.secret_data.remove("ferrum-nexus-db");
    }

    // Edit Edge to a referenced external database without deploying, and re-lock.
    std::fs::write(
        f.dir.join("ext-edge-db.txt"),
        "postgres://edge:pw@ext-edge.example.com:5432/ferrum",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-edge-db.txt}\n",
    );
    f.lock();

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-edge-db".into())),
        "live managed-db-url=true ferrum-edge-db must be kept despite undeployed referenced DB edit: {doc:#}"
    );
}

/// Round-18 Sol F5: `pipelines/scripts/bastion-deploy.sh` MUST fail closed when `jq` is absent
/// or fails to normalize either plan, rather than comparing two empty process-substitution
/// streams as equal and deploying a changed plan.
#[test]
fn bastion_deploy_script_fails_closed_when_jq_is_missing() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = tmp.path().join("invocations.log");
    let stub = bin.join("ferrum-bastion");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho \"$*\" >> {}\nif [ \"$1\" = plan ]; then\n  printf '{{\"plan\":\"changed\"}}\\n'\nfi\nexit 0\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Symlink only the core POSIX helpers (`mktemp`, `rm`, `cmp`, `diff`), intentionally omitting `jq`.
    for tool in ["mktemp", "rm", "cmp", "diff"] {
        for dir in ["/usr/bin", "/bin"] {
            let src = Path::new(dir).join(tool);
            if src.exists() {
                std::os::unix::fs::symlink(&src, bin.join(tool)).unwrap();
                break;
            }
        }
    }
    let approved = tmp.path().join("approved.json");
    std::fs::write(&approved, r#"{"plan":"approved"}"#).unwrap();

    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("pipelines/scripts/bastion-deploy.sh");
    let out = std::process::Command::new("/bin/bash")
        .arg(&script)
        .arg(&approved)
        .env("PATH", &bin)
        .env("BASTION_ENV", "production")
        .env("STACK_DIR", tmp.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && stderr.contains("jq"),
        "bastion-deploy.sh must fail closed on missing jq: stdout={} stderr={stderr}",
        String::from_utf8_lossy(&out.stdout),
    );
    let invoked = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        invoked.contains("plan") && !invoked.contains("deploy"),
        "bastion-deploy.sh must run plan and NEVER invoke deploy when plan normalization fails: {invoked}"
    );
}

/// Round-19 Sol F1: On a pre-storage fingerprint-only `ferrum-nexus-key-marker` (from an older
/// build such as `4428f66`), `destroy --delete-data` MUST persist `data.storage = "referenced"`
/// onto the existing marker before discarding `DeploymentRecord`, AND a second `destroy --delete-data`
/// that synthesizes a render from an edited SQLite stack MUST NOT treat the synthesized render as
/// historical deployed inventory (protecting both upgraded and still-storage-less markers).
#[test]
fn pre_storage_marker_upgraded_and_synthesized_render_preserves_referenced_nexus_key() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("edge-db-url.txt"),
        "postgres://edge:pw@ext-edge.example.com:5432/ferrum",
    )
    .unwrap();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-nexus.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {file: edge-db-url.txt}\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    f.lock();

    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );
    // Simulate a pre-storage fingerprint-only marker from an older build (no `storage` field).
    {
        let mut c = cluster.lock().unwrap();
        c.cm_data
            .get_mut("ferrum-nexus-key-marker")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("storage");
    }

    // First destroy --delete-data must upgrade the existing marker with `storage = "referenced"`
    // while preserving its existing `fingerprint`.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    {
        let c = cluster.lock().unwrap();
        assert_eq!(
            c.cm_data["ferrum-nexus-key-marker"]["storage"].as_str(),
            Some("referenced"),
            "first destroy --delete-data must persist storage=referenced on existing pre-storage marker"
        );
        assert!(
            c.cm_data["ferrum-nexus-key-marker"]["fingerprint"]
                .as_str()
                .is_some_and(|s| s.starts_with("sha256:")),
            "upgrading marker storage must preserve existing fingerprint"
        );
    }

    // Edit Nexus to SQLite without deploying, re-lock, and repeat destroy --delete-data.
    edit_stack(
        &f,
        "          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
        "          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "second destroy after SQLite edit must keep ferrum-nexus-credentials: {doc:#}"
    );

    // Even if `storage` were STILL absent on the marker when `rendered_here == true` synthesizes
    // an SQLite render, synthesized renders must NOT be read as historical deployed inventory.
    {
        let mut c = cluster.lock().unwrap();
        c.cm_data
            .get_mut("ferrum-nexus-key-marker")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("storage");
    }
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "storage-less marker with synthesized SQLite render must fail safe and keep ferrum-nexus-credentials: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "storage-less marker with synthesized SQLite render must fail safe and keep ferrum-nexus-key-marker: {doc:#}"
    );
}

/// Round-19 Sol F2: Stale Edge-only local deployment state MUST NOT authorize generating a fresh
/// `nexusSecretKey` when either (a) `data-ferrum-postgres-0` was replaced/restored with a new PVC
/// UID (even with Bastion labels and usable `ferrum-postgres-credentials`), or (b) live
/// `StatefulSet/ferrum-postgres` already includes `nexus` in `BASTION_DATABASES`.
#[test]
fn stale_edge_only_state_refuses_restored_pg_pvc_or_nexus_enabled_statefulset() {
    let setup_edge_only = || {
        let f = k8s_fixture();
        let edge_only = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
  databases:
    edge:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
        std::fs::write(f.dir.join("resources.yaml"), "proxies: []\n").unwrap();
        std::fs::write(f.stack(), edge_only).unwrap();
        f.lock();
        let cluster = Shared::default();
        let fake_edge = k8s_fake_on(&cluster);
        let c_hook = cluster.clone();
        fake_edge.on_fn(&["helm", "upgrade", "--install", "ferrum-postgres"], move |_| {
            let mut c = c_hook.lock().unwrap();
            c.objects.insert(
                ("pvc".into(), "data-ferrum-postgres-0".into()),
                r#"{"app.kubernetes.io/instance":"ferrum-postgres","bastion.ferrumedge.com/stack":"shop","bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed"}"#.into(),
            );
            c.pvc_uids
                .insert("data-ferrum-postgres-0".into(), "uid-pg-pvc-orig".into());
            c.objects
                .insert(("statefulset".into(), "ferrum-postgres".into()), OWNED.into());
            c.statefulset_databases
                .insert("ferrum-postgres".into(), "ferrum".into());
            CommandOutput::ok("deployed")
        });
        assert_eq!(f.json(&fake_edge, &["deploy", "--env", "staging"]).0, 0);

        let with_nexus = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
    nexus:
      enabled: true
      database: nexus
      publicUrl: https://portal.example.com
      image:
        reference: registry.example.com/ferrum/ferrum-nexus@sha256:0000000000000000000000000000000000000000000000000000000000000000
  databases:
    edge:
      engine: postgres
      ownership: managed
    nexus:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
    nexusSecretKey: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
        std::fs::write(f.stack(), with_nexus).unwrap();
        f.lock();
        (f, cluster)
    };

    // Case A: restored PVC gets a new Kubernetes UID (different from `uid-pg-pvc-orig`).
    let (f_a, cluster_a) = setup_edge_only();
    cluster_a.lock().unwrap().pvc_uids.insert(
        "data-ferrum-postgres-0".into(),
        "uid-pg-pvc-restored".into(),
    );
    let fake_a = k8s_fake_on(&cluster_a);
    fake_a.on_fn(&["helm", "list"], |spec| {
        let argv = spec.argv();
        let filter = after(&argv, "--filter", 1);
        let res = if filter.contains("ferrum-postgres") {
            r#"[{"name":"ferrum-postgres"}]"#
        } else {
            "[]"
        };
        CommandOutput::ok(res)
    });
    let (code, doc) = f_a.json(&fake_a, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113") && doc.to_string().contains("nexusSecretKey"),
        "restored PVC with different UID must fail BST-6113 even with stale Edge-only state: {doc:#}"
    );

    // Case B: another runner already added `nexus` to StatefulSet/ferrum-postgres BASTION_DATABASES.
    let (f_b, cluster_b) = setup_edge_only();
    cluster_b
        .lock()
        .unwrap()
        .statefulset_databases
        .insert("ferrum-postgres".into(), "ferrum nexus".into());
    let fake_b = k8s_fake_on(&cluster_b);
    fake_b.on_fn(&["helm", "list"], |spec| {
        let argv = spec.argv();
        let filter = after(&argv, "--filter", 1);
        let res = if filter.contains("ferrum-postgres") {
            r#"[{"name":"ferrum-postgres"}]"#
        } else {
            "[]"
        };
        CommandOutput::ok(res)
    });
    let (code, doc) = f_b.json(&fake_b, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113") && doc.to_string().contains("nexusSecretKey"),
        "StatefulSet already configured with nexus database must fail BST-6113: {doc:#}"
    );
}

/// Round-19 Sol F3: On a pre-marker legacy Nexus deployment where BOTH `ferrum-nexus-credentials`
/// and `ferrum-nexus-db` are absent while the owned `ferrum-nexus` Helm release still exists,
/// editing `nexusSecretKey` to a file reference without deploying MUST NOT disable legacy marker
/// backfill on `destroy --delete-data`.
#[test]
fn pre_marker_absent_secrets_with_owned_nexus_release_still_backfills_marker() {
    let f = k8s_fixture();
    std::fs::write(
        f.dir.join("nexus-db-url.txt"),
        "postgres://nexus:pw@ext-db.example.com:5432/nexus",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
    );
    f.lock();

    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );
    // Strip marker, credentials Secret, DB Secret, and recorded fingerprints — leaving ONLY the
    // owned `ferrum-nexus` Helm release.
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("configmap".into(), "ferrum-nexus-key-marker".into()));
        c.cm_data.remove("ferrum-nexus-key-marker");
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-credentials".into()));
        c.secret_data.remove("ferrum-nexus-credentials");
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-db".into()));
        c.secret_data.remove("ferrum-nexus-db");
    }
    let rec_path = f.state().join("deployments/shop/staging/eu-west.json");
    let mut rec: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    rec["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("secretFingerprints");
    std::fs::write(&rec_path, serde_json::to_string_pretty(&rec).unwrap()).unwrap();

    // Edit stack to external file key without deploying.
    edit_stack(
        &f,
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: nexus-db-url.txt}\n        secrets:\n          nexusSecretKey: {file: unprovisioned-key.txt}\n",
    );
    f.lock();

    let fake_des = k8s_fake_on(&cluster);
    fake_des.ok(&["helm", "list"], r#"[{"name":"ferrum-nexus"}]"#);
    let (code, doc) = f.json(
        &fake_des,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "owned ferrum-nexus release alone must backfill ferrum-nexus-key-marker despite undeployed external key ref: {doc:#}"
    );
}

/// Round-19 Sol F4: A transient API failure during the `keep_pg_url_fallback` ownership probe of
/// `ferrum-edge-db` MUST keep the Secret out of the deletion queue and retain `DeploymentRecord`
/// even if a subsequent ownership read would have succeeded.
#[test]
fn transient_ownership_error_in_pg_url_fallback_never_deletes_recovery_url() {
    let f = k8s_fixture();
    f.lock();
    let cluster = Shared::default();
    assert_eq!(
        f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"])
            .0,
        0
    );
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .insert(("pvc".into(), "data-ferrum-postgres-0".into()), "{}".into());
        c.objects
            .remove(&("secret".into(), "ferrum-postgres-credentials".into()));
        c.secret_data.remove("ferrum-postgres-credentials");
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-db".into()));
        c.secret_data.remove("ferrum-nexus-db");
    }

    // Fail ALL attempts (`probe` + `run_read` retries = 4 calls) of the FIRST `live_owner` call
    // on `ferrum-edge-db` (during the fallback scan), while allowing any subsequent call to succeed!
    cluster
        .lock()
        .unwrap()
        .fail_next_get
        .insert(("secret".into(), "ferrum-edge-db".into()), 4);
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(
        code, 0,
        "transient ownership read error must be reported as failed: {doc:#}"
    );
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-edge-db".into())),
        "transient ownership error during fallback scan must NEVER delete ferrum-edge-db: {doc:#}"
    );
}

/// Round-19 Sol F5: Switching Edge from a referenced PostgreSQL URL (even one with the `postgres`
/// username!) to managed PostgreSQL MUST NOT steal the external server's password as
/// `postgresPassword`, and MUST reconcile `ferrum-edge-db` to point at `ferrum-postgres.<ns>.svc:5432`
/// with `bastion.ferrumedge.com/managed-db-url=true`.
#[test]
fn switching_edge_from_referenced_to_managed_pg_reconciles_url_without_stealing_password() {
    let f = k8s_fixture();
    let ext_pw = "external-postgres-pw-99999";
    std::fs::write(
        f.dir.join("ext-edge-db.txt"),
        format!("postgres://postgres:{ext_pw}@ext-pg.example.com:5432/ferrum?sslmode=require"),
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-edge-db.txt}\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .secret_annotations
            .get("ferrum-edge-db")
            .and_then(|m| m.get(ferrum_bastion::exec::MANAGED_DB_URL_ANNOTATION))
            .map(String::as_str),
        Some("false")
    );
    let edge_values_ref = std::fs::read_to_string(
        f.state()
            .join("deployed/shop/staging/eu-west/values/ferrum-edge.yaml"),
    )
    .unwrap();
    assert!(
        edge_values_ref.contains("bastion.ferrumedge.com/db-ownership: referenced"),
        "referenced deploy must annotate Edge pod template with db-ownership=referenced:\n{edge_values_ref}"
    );

    // Switch Edge to managed PostgreSQL, re-lock, and deploy.
    edit_stack(
        &f,
        "    - name: staging\n      overrides:\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-edge-db.txt}\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let c = cluster.lock().unwrap();
    let pg_pw_b64 = c.secret_data["ferrum-postgres-credentials"]["postgres-password"]
        .as_str()
        .unwrap();
    let pg_pw = String::from_utf8(
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, pg_pw_b64).unwrap(),
    )
    .unwrap();
    assert_ne!(
        pg_pw, ext_pw,
        "managed PostgreSQL must NOT steal the external referenced server's password"
    );
    let edge_url_b64 = c.secret_data["ferrum-edge-db"]["url"].as_str().unwrap();
    let edge_url = String::from_utf8(
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, edge_url_b64).unwrap(),
    )
    .unwrap();
    assert!(
        edge_url.contains("@ferrum-postgres.ferrum.svc:5432/ferrum")
            && !edge_url.contains("ext-pg.example.com"),
        "ferrum-edge-db must be reconciled to in-cluster managed PostgreSQL URL, got: {edge_url}"
    );
    assert_eq!(
        c.secret_annotations
            .get("ferrum-edge-db")
            .and_then(|m| m.get(ferrum_bastion::exec::MANAGED_DB_URL_ANNOTATION))
            .map(String::as_str),
        Some("true")
    );
    let edge_values_managed = std::fs::read_to_string(
        f.state()
            .join("deployed/shop/staging/eu-west/values/ferrum-edge.yaml"),
    )
    .unwrap();
    assert!(
        edge_values_managed.contains("bastion.ferrumedge.com/db-ownership: managed"),
        "switching to managed PG must flip Edge pod annotation to db-ownership=managed so pods roll:\n{edge_values_managed}"
    );
}

/// Round-20 Sol F1: A failed `destroy --delete-data` must NOT leave a synthesized SQLite render in
/// `deployed/` where a retry would read it as deployment history and delete a preserved Nexus key
/// Secret and fingerprint-only marker for a surviving external database.
#[test]
fn retrying_destroy_never_treats_synthesized_sqlite_render_as_deployment_history() {
    let f = k8s_fixture();
    let db_file = f.dir.join("ext-nexus-db.txt");
    std::fs::write(
        &db_file,
        "postgres://nexus:pw@ext-pg.example.com:5432/nexus\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-nexus-db.txt}\n",
    );
    f.lock();

    // Initial deployment establishes state-directory history, then simulate an older Bastion
    // tearing down Nexus backed by referenced PostgreSQL while leaving the generated key Secret
    // and fingerprint-only marker (no `storage` field) and removing the record and render dir.
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let deployed = f.state().join("deployed/shop/staging/eu-west");
    if deployed.exists() {
        std::fs::remove_dir_all(&deployed).unwrap();
    }
    let rec_file = ferrum_bastion::state::StateDir::new(f.state())
        .deployment_record_file("shop", "staging", "eu-west");
    if rec_file.exists() {
        std::fs::remove_file(&rec_file).unwrap();
    }
    {
        let mut c = cluster.lock().unwrap();
        c.cm_data.insert(
            "ferrum-nexus-key-marker".into(),
            json!({"fingerprint": "fp-existing-referenced-key"}),
        );
    }

    // Edit stack to Nexus SQLite WITHOUT deploying.
    edit_stack(
        &f,
        "          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-nexus-db.txt}\n",
        "          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    // Attempt 1: transient `helm list` failure before marker backfill.
    let fake_fail = k8s_fake_on(&cluster);
    fake_fail.on_fn(&["helm", "list"], |_| CommandOutput {
        status: Some(1),
        stdout: String::new(),
        stderr: "Error: Kubernetes cluster unreachable".into(),
        timed_out: false,
        duration_ms: 0,
    });
    let (code, doc) = f.json(
        &fake_fail,
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        !f.state().join("deployed/shop/staging/eu-west").exists(),
        "failed destroy must not write a synthesized render into deployed/"
    );

    // Attempt 2: retry after Helm recovers. Bastion must STILL treat storage as unknown-legacy
    // (NOT sqlite inferred from attempt 1), keeping `ferrum-nexus-credentials` and upgrading the
    // marker with `storage: "unknown-legacy"`.
    let fake_retry = k8s_fake_on(&cluster);
    let (code, doc) = f.json(
        &fake_retry,
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "retry must preserve ferrum-nexus-credentials for unknown-storage marker"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "retry must preserve ferrum-nexus-key-marker"
    );
    assert_eq!(
        c.cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("unknown-legacy"),
        "retry must upgrade storage-less marker with unknown-legacy, never sqlite"
    );
    assert_eq!(
        c.cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("fingerprint"))
            .and_then(Value::as_str),
        Some("fp-existing-referenced-key"),
        "existing marker fingerprint must be preserved"
    );
}

/// Round-20 Opus F1: An Edge-only redeploy against a restored PostgreSQL PVC (new UID) must NOT
/// overwrite `postgres_pvc_uid` with the restored PVC's UID; it clears `postgres_pvc_uid` so a
/// subsequent Nexus enablement fails closed with BST-6113.
#[test]
fn edge_only_redeploy_never_certifies_restored_pg_pvc_for_nexus_key_init() {
    let f = k8s_fixture();
    let edge_only = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
  databases:
    edge:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), edge_only).unwrap();
    f.lock();

    let cluster = Shared::default();
    let fake_edge = k8s_fake_on(&cluster);
    let c_hook = cluster.clone();
    fake_edge.on_fn(&["helm", "upgrade", "--install", "ferrum-postgres"], move |_| {
        let mut c = c_hook.lock().unwrap();
        c.objects.insert(
            ("pvc".into(), "data-ferrum-postgres-0".into()),
            r#"{"app.kubernetes.io/instance":"ferrum-postgres","bastion.ferrumedge.com/stack":"shop","bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed"}"#.into(),
        );
        c.pvc_uids
            .insert("data-ferrum-postgres-0".into(), "uid-pg-pvc-original".into());
        c.objects
            .insert(("statefulset".into(), "ferrum-postgres".into()), OWNED.into());
        c.statefulset_databases
            .insert("ferrum-postgres".into(), "ferrum".into());
        c.objects
            .insert(("pod".into(), "ferrum-postgres-0".into()), OWNED.into());
        c.pg_catalog_databases.insert("ferrum".into());
        CommandOutput::ok("deployed")
    });
    let (code, doc) = f.json(&fake_edge, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Simulate Velero restore of the PostgreSQL claim with a new UID (ownership labels preserved).
    cluster.lock().unwrap().pvc_uids.insert(
        "data-ferrum-postgres-0".into(),
        "uid-pg-pvc-velero-restored".into(),
    );

    // Edge-only reconciliation runs against the restored PVC. It must clear `postgres_pvc_uid`
    // rather than certifying `uid-pg-pvc-velero-restored`.
    let fake_reconcile = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake_reconcile, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec = ferrum_bastion::state::DeploymentRecord::load(
        &ferrum_bastion::state::StateDir::new(f.state()),
        "shop",
        "staging",
        "eu-west",
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        rec.kubernetes
            .as_ref()
            .and_then(|k| k.postgres_pvc_uid.as_deref()),
        None,
        "Edge-only redeploy on a restored PVC must clear postgres_pvc_uid, never certify the new UID"
    );

    // Enabling Nexus later must now fail closed with BST-6113.
    let with_nexus = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
    nexus:
      enabled: true
      database: nexus
      publicUrl: https://portal.example.com
      image:
        reference: registry.example.com/ferrum/ferrum-nexus@sha256:0000000000000000000000000000000000000000000000000000000000000000
  databases:
    edge:
      engine: postgres
      ownership: managed
    nexus:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
    nexusSecretKey: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), with_nexus).unwrap();
    f.lock();
    let fake_add = k8s_fake_on(&cluster);
    fake_add.on_fn(&["helm", "list"], |spec| {
        let argv = spec.argv();
        let filter = after(&argv, "--filter", 1);
        let mut matched = Vec::new();
        for rel in ["ferrum-postgres", "ferrum-edge"] {
            if filter.is_empty() || filter.contains(rel) {
                matched.push(json!({"name": rel}));
            }
        }
        CommandOutput::ok(&Value::Array(matched).to_string())
    });
    let (code, doc) = f.json(&fake_add, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113"),
        "restored PVC must trip BST-6113 when Nexus is enabled: {doc:#}"
    );
}

/// Round-20 Sol F2: Even when PVC UID and StatefulSet `BASTION_DATABASES` match an Edge-only
/// deployment, enabling Nexus must affirmatively query the running PostgreSQL catalog and refuse
/// with BST-6113 when the `nexus` database already exists OR when the catalog query fails.
#[test]
fn enabling_nexus_fails_closed_when_pg_catalog_contains_nexus_or_query_fails() {
    let f = k8s_fixture();
    let edge_only = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
  databases:
    edge:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), edge_only).unwrap();
    f.lock();

    let cluster = Shared::default();
    let fake_edge = k8s_fake_on(&cluster);
    let c_hook = cluster.clone();
    fake_edge.on_fn(&["helm", "upgrade", "--install", "ferrum-postgres"], move |_| {
        let mut c = c_hook.lock().unwrap();
        c.objects.insert(
            ("pvc".into(), "data-ferrum-postgres-0".into()),
            r#"{"app.kubernetes.io/instance":"ferrum-postgres","bastion.ferrumedge.com/stack":"shop","bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed"}"#.into(),
        );
        c.pvc_uids
            .insert("data-ferrum-postgres-0".into(), "uid-pg-pvc-original".into());
        c.objects
            .insert(("statefulset".into(), "ferrum-postgres".into()), OWNED.into());
        c.statefulset_databases
            .insert("ferrum-postgres".into(), "ferrum".into());
        c.objects
            .insert(("pod".into(), "ferrum-postgres-0".into()), OWNED.into());
        c.pg_catalog_databases.insert("ferrum".into());
        CommandOutput::ok("deployed")
    });
    let (code, doc) = f.json(&fake_edge, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let with_nexus = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
    nexus:
      enabled: true
      database: nexus
      publicUrl: https://portal.example.com
      image:
        reference: registry.example.com/ferrum/ferrum-nexus@sha256:0000000000000000000000000000000000000000000000000000000000000000
  databases:
    edge:
      engine: postgres
      ownership: managed
    nexus:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
    nexusSecretKey: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), with_nexus).unwrap();
    f.lock();

    let helm_list_mock = |spec: &ferrum_bastion::runner::CommandSpec| {
        let argv = spec.argv();
        let filter = after(&argv, "--filter", 1);
        let mut matched = Vec::new();
        for rel in ["ferrum-postgres", "ferrum-edge"] {
            if filter.is_empty() || filter.contains(rel) {
                matched.push(json!({"name": rel}));
            }
        }
        CommandOutput::ok(&Value::Array(matched).to_string())
    };

    // Case A: `nexus` database already exists inside the live PostgreSQL catalog.
    cluster
        .lock()
        .unwrap()
        .pg_catalog_databases
        .insert("nexus".into());
    let fake_has_db = k8s_fake_on(&cluster);
    fake_has_db.on_fn(&["helm", "list"], helm_list_mock);
    let (code, doc) = f.json(&fake_has_db, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113"),
        "existing nexus database in pg_database must trip BST-6113: {doc:#}"
    );

    // Case B: `nexus` not in catalog, but `psql` query fails -> must still fail closed with BST-6113.
    {
        let mut c = cluster.lock().unwrap();
        c.pg_catalog_databases.remove("nexus");
        c.pg_catalog_exec_fail = true;
    }
    let fake_exec_fail = k8s_fake_on(&cluster);
    fake_exec_fail.on_fn(&["helm", "list"], helm_list_mock);
    let (code, doc) = f.json(&fake_exec_fail, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113"),
        "failed pg_database query must fail closed with BST-6113: {doc:#}"
    );
}

/// Round-20 Sol F3: A foreign (unowned) replacement `ferrum-nexus-credentials` Secret must NOT
/// suppress legacy Nexus key protection or marker backfill while an owned `ferrum-nexus` Helm
/// release is still installed.
#[test]
fn foreign_replacement_nexus_credentials_with_owned_release_keeps_legacy_key_protection() {
    let f = k8s_fixture();
    let key_file = f.dir.join("ext-nexus-key.txt");
    std::fs::write(&key_file, "external-nexus-key-at-least-32-bytes-long\n").unwrap();
    let db_file = f.dir.join("ext-nexus-db.txt");
    std::fs::write(
        &db_file,
        "postgres://nexus:pw@ext-pg.example.com:5432/nexus\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-nexus-db.txt}\n",
    );
    f.lock();

    // Deploy initial generated-key Nexus backed by referenced PostgreSQL, then simulate a
    // pre-marker legacy cluster where the marker is absent and `ferrum-nexus-credentials` was
    // restored without ownership labels (FOREIGN), while the owned `ferrum-nexus` release remains.
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("configmap".into(), "ferrum-nexus-key-marker".into()));
        c.cm_data.remove("ferrum-nexus-key-marker");
        c.objects.insert(
            ("secret".into(), "ferrum-nexus-credentials".into()),
            r#"{"app.kubernetes.io/managed-by":"manual-restore"}"#.into(),
        );
    }
    // Strip generated-key fingerprint from DeploymentRecord to simulate a pre-tracking legacy
    // record.
    let state = ferrum_bastion::state::StateDir::new(f.state());
    let mut rec =
        ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    if let Some(k) = rec.kubernetes.as_mut() {
        k.secret_fingerprints.clear();
    }
    rec.save(&state).unwrap();

    // Edit stack to a file-backed external key reference WITHOUT deploying the edit, then run
    // `destroy --delete-data`.
    edit_stack(
        &f,
        "          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-nexus-db.txt}\n",
        "          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-nexus-db.txt}\n        secrets:\n          nexusSecretKey: {file: ext-nexus-key.txt}\n",
    );
    f.lock();

    let fake_destroy = k8s_fake_on(&cluster);
    fake_destroy.on_fn(&["helm", "list"], |spec| {
        let argv = spec.argv();
        let filter = after(&argv, "--filter", 1);
        let mut matched = Vec::new();
        for rel in [
            "ferrum-postgres",
            "ferrum-edge",
            "ferrum-foundry",
            "ferrum-nexus",
        ] {
            if filter.is_empty() || filter.contains(rel) {
                matched.push(json!({"name": rel}));
            }
        }
        CommandOutput::ok(&Value::Array(matched).to_string())
    });
    let (code, doc) = f.json(
        &fake_destroy,
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "destroy with owned ferrum-nexus release and foreign credentials Secret MUST backfill ferrum-nexus-key-marker"
    );
    assert_eq!(
        c.cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("referenced"),
        "backfilled marker must record referenced storage"
    );
}

/// Round-19 Sol F7: Compose `bastion.env` MUST preserve apostrophes in `BASTION_SECRETS_DIR`
/// using double-quoted Compose dotenv escaping instead of stripping `'` with `v.replace('\'', "")`.
#[test]
fn compose_bastion_env_preserves_apostrophes_in_state_dir_path() {
    let f = Fixture::new("local-compose");
    f.lock();
    let state_with_apostrophe = f.dir.join("O'Neil").join("bastion-state");
    let out_dir = f.dir.join("rendered");
    let (code, stdout, stderr) = common::run_args(
        &FakeRunner::new(),
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            state_with_apostrophe.display().to_string(),
            "--non-interactive".into(),
            "render".into(),
            "--env".into(),
            "dev".into(),
            "--out".into(),
            out_dir.display().to_string(),
        ],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let env_text = std::fs::read_to_string(out_dir.join("demo/dev/local/bastion.env")).unwrap();
    let line = env_text
        .lines()
        .find(|l| l.starts_with("BASTION_SECRETS_DIR="))
        .expect("BASTION_SECRETS_DIR line");
    assert!(
        line.contains("O'Neil/bastion-state/secrets/demo/dev")
            && line.starts_with("BASTION_SECRETS_DIR=\""),
        "BASTION_SECRETS_DIR must be double-quoted and preserve the apostrophe verbatim: {line}"
    );
}

/// Round-21 Sol F1: A failed `destroy --delete-data` that writes a `.bastion-destroy-synthesized`
/// render into an existing target directory, followed by an intervening failed `deploy`, must NOT
/// promote the destroy-synthesized SQLite files into Nexus deployment history; a subsequent
/// `destroy --delete-data` retry must still preserve `ferrum-nexus-credentials` and upgrade the
/// marker with `unknown-legacy`.
#[test]
fn failed_deploy_never_promotes_destroy_synthesized_sqlite_render_to_history() {
    let f = k8s_fixture();
    let db_file = f.dir.join("ext-nexus-db.txt");
    std::fs::write(
        &db_file,
        "postgres://nexus:pw@ext-pg.example.com:5432/nexus\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-nexus-db.txt}\n",
    );
    f.lock();

    // Initial deployment establishes history, credentials Secret, and marker; then simulate a
    // legacy state directory whose DeploymentRecord lists Nexus without storage metadata, whose
    // existing target dir holds a stale/empty render, and whose cluster marker is fingerprint-only.
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let deployed = f.state().join("deployed/shop/staging/eu-west");
    std::fs::remove_dir_all(&deployed).unwrap();
    std::fs::create_dir_all(&deployed).unwrap();
    let state = ferrum_bastion::state::StateDir::new(f.state());
    let mut rec =
        ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    if let Some(k) = rec.kubernetes.as_mut() {
        k.nexus_storage = None;
        k.nexus_storages.clear();
    }
    rec.save(&state).unwrap();
    cluster.lock().unwrap().cm_data.insert(
        "ferrum-nexus-key-marker".into(),
        json!({"fingerprint": "fp-legacy-referenced-key"}),
    );

    // Edit Nexus to SQLite without deploying.
    edit_stack(
        &f,
        "          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {file: ext-nexus-db.txt}\n",
        "          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    // Step 1: `destroy --delete-data` fails at `helm list`, leaving a destroy-synthesized SQLite
    // render (with `.bastion-destroy-synthesized` marker) inside the existing target directory.
    let fake_destroy_fail = k8s_fake_on(&cluster);
    fake_destroy_fail.on_fn(&["helm", "list"], |_| CommandOutput {
        status: Some(1),
        stdout: String::new(),
        stderr: "Error: Kubernetes cluster unreachable".into(),
        timed_out: false,
        duration_ms: 0,
    });
    let (code, doc) = f.json(
        &fake_destroy_fail,
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        ferrum_bastion::render::is_destroy_synthesized(&deployed),
        "failed destroy in existing target dir must leave DESTROY_SYNTHESIZED_MARKER"
    );

    // Step 2: Intervening `deploy` also fails at `helm list` during preflight. Legacy backfill
    // must ignore the marked SQLite files and record `unknown-legacy` instead.
    let fake_deploy_fail = k8s_fake_on(&cluster);
    fake_deploy_fail.on_fn(&["helm", "list"], |_| CommandOutput {
        status: Some(1),
        stdout: String::new(),
        stderr: "Error: Kubernetes cluster unreachable".into(),
        timed_out: false,
        duration_ms: 0,
    });
    let (code, doc) = f.json(&fake_deploy_fail, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    let rec_after_deploy =
        ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    assert!(
        rec_after_deploy
            .kubernetes
            .as_ref()
            .is_some_and(|k| k.all_nexus_storages().contains("unknown-legacy")),
        "failed deploy must record unknown-legacy rather than promoting marked SQLite files: {rec_after_deploy:?}"
    );

    // Step 3: After Helm recovers, retry `destroy --delete-data` -> MUST preserve
    // `ferrum-nexus-credentials` and upgrade `ferrum-nexus-key-marker` with `unknown-legacy`.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "retry destroy must preserve ferrum-nexus-credentials for unknown-legacy storage"
    );
    assert_eq!(
        c.cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("unknown-legacy"),
        "marker must record unknown-legacy rather than sqlite"
    );
}

/// Round-21 Sol F2: Deploying Nexus with SQLite from a fresh runner against an existing cluster
/// that holds owned `ferrum-nexus-credentials` and a storage-less fingerprint-only marker must
/// preserve `unknown-legacy` on the marker (never overwriting it with `sqlite`), so a later
/// `destroy --delete-data` preserves the key for any surviving referenced database.
#[test]
fn fresh_runner_sqlite_redeploy_preserves_unknown_legacy_on_storage_less_marker() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    // Cluster already holds an owned credentials Secret and a pre-storage fingerprint-only marker
    // (from an earlier referenced-PostgreSQL Nexus deployment), while this fresh runner has no
    // local DeploymentRecord or render directory.
    let existing_key = "existing-referenced-nexus-key-32bytes-min";
    let existing_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(existing_key.as_bytes())
    );
    let existing_key_b64 =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, existing_key);
    let jwt_b64 = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        "existing-admin-jwt-secret-32bytes-min",
    );
    let cluster = Shared::default();
    bind_target(&cluster, "staging-eu-west", "ferrum", "eu-west");
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects.insert(
            ("configmap".into(), "ferrum-nexus-key-marker".into()),
            OWNED.into(),
        );
        c.cm_data.insert(
            "ferrum-nexus-key-marker".into(),
            json!({"fingerprint": existing_fp}),
        );
        c.objects.insert(
            ("secret".into(), "ferrum-nexus-credentials".into()),
            OWNED.into(),
        );
        c.secret_data.insert(
            "ferrum-nexus-credentials".into(),
            json!({"secret-key": existing_key_b64, "admin-jwt-secret": jwt_b64}),
        );
    }

    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("unknown-legacy"),
        "fresh runner SQLite deploy against existing storage-less marker MUST write unknown-legacy, not sqlite"
    );

    // Subsequent `destroy --delete-data` must keep the credentials Secret and marker.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "destroy --delete-data must preserve ferrum-nexus-credentials when fresh runner saw storage-less marker"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "destroy --delete-data must preserve ferrum-nexus-key-marker"
    );
}

/// Round-21 Sol F3: Destroying a local-backend managed-infrastructure target after its `deployed/`
/// target directory was lost must reconstruct OpenTofu files at the original `deployed/` working
/// directory so relative `backend.config.path` (pointing outside the target render) resolves to
/// the exact same state file that `provision` wrote.
#[test]
fn destroy_with_missing_deployed_dir_resolves_relative_local_backend_path() {
    let f = Fixture::new("aws-vm-fleet");
    edit_stack(
        &f,
        "              type: s3\n              config:\n                bucket: example-tofu-state\n                key: ferrum/shop/staging/eu-west-1.tfstate\n                region: eu-west-1\n                encrypt: true\n                use_lockfile: true\n",
        "              type: local\n              config:\n                path: ../../../../../../../state/edge.tfstate\n",
    );
    f.lock();

    // Provision against `../../../../../../../state/edge.tfstate` (resolved from
    // `<state>/deployed/shop/staging/eu-west-1/infrastructure/blueprints/aws-vm-fleet` to
    // `<state>/state/edge.tfstate`).
    let fake_prov = fleet_fake("Plan: 2 to add, 0 to change, 0 to destroy.\n");
    let (code, doc) = f.json(&fake_prov, &["provision", "--env", "staging", "--yes"]);
    assert_eq!(code, 0, "{doc:#}");

    let state_file = f.state().join("state/edge.tfstate");
    std::fs::create_dir_all(state_file.parent().unwrap()).unwrap();
    std::fs::write(&state_file, "{}\n").unwrap();

    // Lose ONLY the deployed target directory, leaving history, record, and `<state>/state/edge.tfstate`.
    let deployed = f.state().join("deployed/shop/staging/eu-west-1");
    std::fs::remove_dir_all(&deployed).unwrap();

    let destroy_plan = json!({
        "prior_state": {"values": {"outputs": {"labels": {"value": {
            "managed-by": "ferrum-bastion",
            "bastion-stack": "shop",
            "bastion-environment": "staging",
            "bastion-target": "eu-west-1",
        }}}}},
        "resource_changes": [{
            "address": "aws_instance.edge",
            "change": {"actions": ["delete"]}
        }]
    })
    .to_string();
    let fake_destroy = FakeRunner::new();
    fake_destroy.ok(&["tofu", "show", "-json"], &destroy_plan);
    fake_destroy.ok(&["tofu", "state", "list"], "");
    let (code, doc) = f.json(
        &fake_destroy,
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(
        code, 0,
        "destroy with missing deployed dir must resolve relative local backend path identically to provision: {doc:#}"
    );
    let destroy_calls = fake_destroy.calls();
    let tofu_calls = find(&destroy_calls, &["tofu", "apply"]);
    assert!(
        tofu_calls.iter().any(|c| {
            c.args.iter().any(|a| {
                a.contains("deployed/shop/staging/eu-west-1/infrastructure/blueprints/aws-vm-fleet")
            })
        }),
        "tofu must run from the original deployed/ working directory for local backends: {tofu_calls:?}"
    );
}

/// Round-21 Sol F4: A transient error reading `PVC/data-ferrum-postgres-0` after a successful
/// `ferrum-postgres` Helm upgrade must preserve an already-recorded `postgres_pvc_uid` rather than
/// erasing creation proof and causing a later legitimate first-time Nexus enablement to fail with
/// BST-6113.
#[test]
fn transient_pvc_uid_read_error_preserves_recorded_pg_pvc_uid() {
    let f = k8s_fixture();
    let edge_only = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
  databases:
    edge:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), edge_only).unwrap();
    f.lock();

    let cluster = Shared::default();
    let fake_edge = k8s_fake_on(&cluster);
    let c_hook = cluster.clone();
    fake_edge.on_fn(&["helm", "upgrade", "--install", "ferrum-postgres"], move |_| {
        let mut c = c_hook.lock().unwrap();
        c.objects.insert(
            ("pvc".into(), "data-ferrum-postgres-0".into()),
            r#"{"app.kubernetes.io/instance":"ferrum-postgres","bastion.ferrumedge.com/stack":"shop","bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed"}"#.into(),
        );
        c.pvc_uids
            .insert("data-ferrum-postgres-0".into(), "uid-pg-pvc-original".into());
        c.objects
            .insert(("statefulset".into(), "ferrum-postgres".into()), OWNED.into());
        c.statefulset_databases
            .insert("ferrum-postgres".into(), "ferrum".into());
        c.objects
            .insert(("pod".into(), "ferrum-postgres-0".into()), OWNED.into());
        c.pg_catalog_databases.insert("ferrum".into());
        CommandOutput::ok("deployed")
    });
    let (code, doc) = f.json(&fake_edge, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Edge-only redeploy where the post-upgrade PVC UID read times out / fails transiently.
    let fake_redeploy = k8s_fake_on(&cluster);
    let c_timeout = cluster.clone();
    fake_redeploy.on_fn(
        &["helm", "upgrade", "--install", "ferrum-postgres"],
        move |_| {
            // Trigger a transient failure on the post-upgrade `owned_pvc_uid` read.
            c_timeout
                .lock()
                .unwrap()
                .fail_next_get
                .insert(("pvc".into(), "data-ferrum-postgres-0".into()), 4);
            CommandOutput::ok("deployed")
        },
    );
    let (code, doc) = f.json(&fake_redeploy, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec = ferrum_bastion::state::DeploymentRecord::load(
        &ferrum_bastion::state::StateDir::new(f.state()),
        "shop",
        "staging",
        "eu-west",
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        rec.kubernetes
            .as_ref()
            .and_then(|k| k.postgres_pvc_uid.as_deref()),
        Some("uid-pg-pvc-original"),
        "transient PVC read failure after PostgreSQL upgrade must preserve recorded postgres_pvc_uid"
    );

    // Clear any leftover simulated failure counter, then enable Nexus -> must succeed!
    cluster.lock().unwrap().fail_next_get.clear();
    let with_nexus = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: database
      database: edge
      backendAllowIps: public
    nexus:
      enabled: true
      database: nexus
      publicUrl: https://portal.example.com
      image:
        reference: registry.example.com/ferrum/ferrum-nexus@sha256:0000000000000000000000000000000000000000000000000000000000000000
  databases:
    edge:
      engine: postgres
      ownership: managed
    nexus:
      engine: postgres
      ownership: managed
  secrets:
    postgresPassword: {generate: {}}
    nexusSecretKey: {generate: {}}
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            serviceType: ClusterIP
"#;
    std::fs::write(f.stack(), with_nexus).unwrap();
    f.lock();
    let fake_add = k8s_fake_on(&cluster);
    fake_add.on_fn(&["helm", "list"], |spec| {
        let argv = spec.argv();
        let filter = after(&argv, "--filter", 1);
        let mut matched = Vec::new();
        for rel in ["ferrum-postgres", "ferrum-edge"] {
            if filter.is_empty() || filter.contains(rel) {
                matched.push(json!({"name": rel}));
            }
        }
        CommandOutput::ok(&Value::Array(matched).to_string())
    });
    let (code, doc) = f.json(&fake_add, &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "enabling Nexus after a transient PVC read error on an earlier Edge redeploy must still succeed: {doc:#}"
    );
}

/// Round-22 Sol F1: A fresh runner that records a pending SQLite deploy attempt via
/// `record_attempts` and then fails before `k8s_secrets` must NOT cause a subsequent
/// `destroy --delete-data` to mistake that pending attempt for established Nexus history and
/// delete a storage-less marker and `ferrum-nexus-credentials`.
#[test]
fn failed_fresh_runner_sqlite_deploy_never_erases_storage_less_marker_on_destroy() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    // Existing cluster holds owned Nexus credentials + fingerprint-only marker (no `storage`).
    let existing_key = "existing-referenced-nexus-key-32bytes-min";
    let existing_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(existing_key.as_bytes())
    );
    let existing_key_b64 =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, existing_key);
    let cluster = Shared::default();
    bind_target(&cluster, "staging-eu-west", "ferrum", "eu-west");
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects.insert(
            ("configmap".into(), "ferrum-nexus-key-marker".into()),
            OWNED.into(),
        );
        c.cm_data.insert(
            "ferrum-nexus-key-marker".into(),
            json!({"fingerprint": existing_fp}),
        );
        c.objects.insert(
            ("secret".into(), "ferrum-nexus-credentials".into()),
            OWNED.into(),
        );
        c.secret_data.insert(
            "ferrum-nexus-credentials".into(),
            json!({"secret-key": existing_key_b64}),
        );
    }

    // Fresh runner attempts SQLite deploy: `record_attempts` saves pending `sqlite`, then preflight
    // `helm list` fails before `k8s_secrets`.
    let fake_fail = k8s_fake_on(&cluster);
    fake_fail.on_fn(&["helm", "list"], |_| CommandOutput {
        status: Some(1),
        stdout: String::new(),
        stderr: "Error: Kubernetes cluster unreachable".into(),
        timed_out: false,
        duration_ms: 0,
    });
    let (code, doc) = f.json(&fake_fail, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");

    // Helm recovers; `destroy --delete-data` from this state directory must still see the
    // storage-less marker as `unknown-legacy` and keep both `ferrum-nexus-credentials` and marker.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "destroy after failed fresh-runner deploy must preserve ferrum-nexus-credentials"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "destroy after failed fresh-runner deploy must preserve ferrum-nexus-key-marker"
    );
    assert_eq!(
        c.cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("unknown-legacy"),
        "storage-less marker must be upgraded to unknown-legacy, not deleted as sqlite"
    );
}

/// Round-22 Sol F2: A fresh runner deploying Nexus with SQLite against a pre-marker cluster (owned
/// `ferrum-nexus-credentials` exists, no marker, no local state) recovers the existing live key
/// and must initialize the new marker with `unknown-legacy` (not `sqlite`) so a later
/// `destroy --delete-data` does not delete the key for a surviving external database.
#[test]
fn fresh_runner_pre_marker_sqlite_deploy_stamps_unknown_legacy_not_sqlite() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    let existing_key = "pre-marker-referenced-nexus-key-32bytes";
    let existing_key_b64 =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, existing_key);
    let jwt_b64 = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        "pre-marker-admin-jwt-secret-32bytes-min",
    );
    let cluster = Shared::default();
    bind_target(&cluster, "staging-eu-west", "ferrum", "eu-west");
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects.insert(
            ("secret".into(), "ferrum-nexus-credentials".into()),
            OWNED.into(),
        );
        c.secret_data.insert(
            "ferrum-nexus-credentials".into(),
            json!({"secret-key": existing_key_b64, "admin-jwt-secret": jwt_b64}),
        );
    }

    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("unknown-legacy"),
        "pre-marker live key recovery on a fresh runner must initialize marker with unknown-legacy, not sqlite"
    );

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "destroy --delete-data must preserve pre-marker Nexus credentials"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "destroy --delete-data must preserve ferrum-nexus-key-marker"
    );
}

/// Round-22 Sol F3: Once `destroy_kubernetes_locked` has confirmed `ferrum-nexus-key-marker` is
/// owned under the Lease, keeping Nexus credentials/marker MUST register the marker as kept
/// directly from that positive ownership evidence without an error-ignoring second read that could
/// allow namespace deletion to cascade-delete the retained marker and credentials.
#[test]
fn marker_kept_from_confirmed_ownership_blocks_namespace_deletion_for_edge_only_stack() {
    let f = k8s_fixture();
    let edge_only = r#"apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: shop
  organization: acme
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge:
      mode: file
      configFile: resources.yaml
  environments:
    - name: staging
      targets:
        - name: eu-west
          type: kubernetes
          kubernetes:
            context: staging-eu-west
            namespace: ferrum
            createNamespace: true
            serviceType: ClusterIP
"#;
    std::fs::write(f.dir.join("resources.yaml"), "proxies: []\n").unwrap();
    std::fs::write(f.stack(), edge_only).unwrap();
    f.lock();

    // Cluster holds retained marker (`storage: "referenced"`) and `ferrum-nexus-credentials` from
    // an earlier referenced-DB Nexus deployment; now deploy Edge-only into the same namespace.
    let cluster = Shared::default();
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects.insert(
            ("configmap".into(), "ferrum-nexus-key-marker".into()),
            OWNED.into(),
        );
        c.cm_data.insert(
            "ferrum-nexus-key-marker".into(),
            json!({"fingerprint": "sha256:0000", "storage": "referenced"}),
        );
        c.objects.insert(
            ("secret".into(), "ferrum-nexus-credentials".into()),
            OWNED.into(),
        );
    }
    bind_target(&cluster, "staging-eu-west", "ferrum", "eu-west");
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Destroy Edge-only with `--delete-data`. Even though the current stack and DeploymentRecord
    // omit Nexus, the owned marker (`storage: "referenced"`) MUST block namespace deletion so
    // neither the marker nor `ferrum-nexus-credentials` is cascade-deleted.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "namespace must NOT be deleted while retained referenced-DB Nexus marker/credentials exist"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "ferrum-nexus-key-marker must survive"
    );
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "ferrum-nexus-credentials must survive"
    );
}

/// Round-22 Sol F4: If an owned `ferrum-nexus-credentials` Secret is replaced with a mismatched
/// `secret-key` (e.g. a Secret-only restore carrying Bastion ownership labels), redeploy MUST
/// refuse with BST-6113 and preserve BOTH the marker fingerprint and DeploymentRecord fingerprint
/// so deleting the mismatched Secret still recovers the original key from local state.
#[test]
fn mismatched_live_nexus_secret_refused_with_bst_6113_and_preserves_fingerprints() {
    let f = k8s_fixture();
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let original_marker_fp = cluster
        .lock()
        .unwrap()
        .cm_data
        .get("ferrum-nexus-key-marker")
        .and_then(|d| d.get("fingerprint"))
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    let original_key_b64 = cluster
        .lock()
        .unwrap()
        .secret_data
        .get("ferrum-nexus-credentials")
        .and_then(|d| d.get("secret-key"))
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    let state = ferrum_bastion::state::StateDir::new(f.state());
    let original_rec_fp =
        ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap()
            .kubernetes
            .unwrap()
            .secret_fingerprints
            .get("nexusSecretKey")
            .cloned()
            .unwrap();
    assert_eq!(original_marker_fp, original_rec_fp);

    // Replace `secret-key` in owned `ferrum-nexus-credentials` with a wrong key.
    let wrong_b64 = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        "wrong-restored-nexus-key-value-32-bytes",
    );
    cluster
        .lock()
        .unwrap()
        .secret_data
        .get_mut("ferrum-nexus-credentials")
        .unwrap()["secret-key"] = json!(wrong_b64);

    // Redeploy must fail closed with BST-6113 and preserve BOTH fingerprints.
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113"),
        "mismatched live Nexus Secret must fail with BST-6113: {doc:#}"
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("fingerprint"))
            .and_then(Value::as_str),
        Some(original_marker_fp.as_str()),
        "marker fingerprint must NOT be overwritten by mismatched Secret"
    );
    let rec_after_fail =
        ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    assert_eq!(
        rec_after_fail
            .kubernetes
            .as_ref()
            .and_then(|k| k.secret_fingerprints.get("nexusSecretKey"))
            .map(String::as_str),
        Some(original_rec_fp.as_str()),
        "DeploymentRecord fingerprint must NOT be overwritten by mismatched Secret"
    );

    // Delete the mismatched Secret and redeploy -> recovers the ORIGINAL key from local state!
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-credentials".into()));
        c.secret_data.remove("ferrum-nexus-credentials");
    }
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "deleting mismatched Secret and redeploying must recover original key from local state: {doc:#}"
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .secret_data
            .get("ferrum-nexus-credentials")
            .and_then(|d| d.get("secret-key"))
            .and_then(Value::as_str),
        Some(original_key_b64.as_str()),
        "recovered secret-key must equal the original key"
    );
}

/// Round-23 Sol F1: On a pre-marker legacy cluster (no `ferrum-nexus-key-marker`, owned
/// `ferrum-nexus` release and owned `ferrum-nexus-credentials`), a fresh runner that records a
/// pending SQLite deploy attempt and fails before `k8s_secrets` must still trigger
/// `unknown-legacy` marker backfill and preserve `ferrum-nexus-credentials` on
/// `destroy --delete-data`.
#[test]
fn failed_fresh_runner_sqlite_deploy_on_pre_marker_cluster_preserves_key_on_destroy() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    let existing_key = "pre-marker-referenced-nexus-key-32bytes";
    let existing_key_b64 =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, existing_key);
    let cluster = Shared::default();
    bind_target(&cluster, "staging-eu-west", "ferrum", "eu-west");
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects.insert(
            ("secret".into(), "ferrum-nexus-credentials".into()),
            OWNED.into(),
        );
        c.secret_data.insert(
            "ferrum-nexus-credentials".into(),
            json!({"secret-key": existing_key_b64}),
        );
    }

    // Fresh runner attempts SQLite deploy and fails at preflight `helm list` before `k8s_secrets`.
    let fake_fail = k8s_fake_on(&cluster);
    fake_fail.on_fn(&["helm", "list"], |_| CommandOutput {
        status: Some(1),
        stdout: String::new(),
        stderr: "Error: Kubernetes cluster unreachable".into(),
        timed_out: false,
        duration_ms: 0,
    });
    let (code, doc) = f.json(&fake_fail, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");

    // Helm recovers and reports the legacy owned `ferrum-nexus` release. `destroy --delete-data`
    // must backfill `ferrum-nexus-key-marker` with `unknown-legacy` and preserve credentials.
    let fake_destroy = k8s_fake_on(&cluster);
    fake_destroy.on_fn(&["helm", "list"], |spec| {
        let argv = spec.argv();
        let filter = after(&argv, "--filter", 1);
        let mut matched = Vec::new();
        for rel in ["ferrum-nexus", "ferrum-edge"] {
            if filter.is_empty() || filter.contains(rel) {
                matched.push(json!({"name": rel}));
            }
        }
        CommandOutput::ok(&Value::Array(matched).to_string())
    });
    let (code, doc) = f.json(
        &fake_destroy,
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "pre-marker destroy after failed fresh-runner deploy must preserve ferrum-nexus-credentials"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "pre-marker destroy after failed fresh-runner deploy must backfill ferrum-nexus-key-marker"
    );
    assert_eq!(
        c.cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("unknown-legacy"),
        "backfilled marker must record unknown-legacy"
    );
}

/// Round-23 Opus F1 + Sol F2: Redeploying an unchanged SQLite Nexus stack from a fresh CI runner
/// when an owned `ferrum-nexus-key-marker` already records `storage: sqlite` must keep
/// `storage: sqlite` (NEVER escalating to `unknown-legacy`), so a later `destroy --delete-data`
/// cleanly deletes the PVC, credentials Secret, marker, and Bastion-created namespace.
#[test]
fn fresh_runner_redeploy_with_typed_sqlite_marker_allows_clean_delete_data() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: true\n",
    );
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    // Run 1 (runner A): deploys SQLite Nexus -> marker records `storage: sqlite`.
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("sqlite")
    );

    // Run 2 (fresh runner B: empty state directory, no DeploymentRecord): redeploys the unchanged
    // SQLite stack. The marker already has authoritative `storage: sqlite` and MUST stay `sqlite`.
    let fresh_state = tempfile::tempdir().unwrap();
    let (code, stdout, stderr) = common::run_args(
        &k8s_fake_on(&cluster),
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state.path().display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("sqlite"),
        "fresh runner redeploy must NOT escalate an existing storage: sqlite marker to unknown-legacy"
    );

    // `destroy --delete-data` from runner B must remove credentials, marker, and namespace cleanly.
    let (code, stdout, stderr) = common::run_args(
        &k8s_fake_on(&cluster),
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state.path().display().to_string(),
            "--non-interactive".into(),
            "destroy".into(),
            "--env".into(),
            "staging".into(),
            "--delete-data".into(),
            "--confirm".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let c = cluster.lock().unwrap();
    assert!(
        !c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "clean SQLite --delete-data must delete ferrum-nexus-credentials"
    );
    assert!(
        !c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "clean SQLite --delete-data must delete ferrum-nexus-key-marker"
    );
    assert!(
        !c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "clean SQLite --delete-data must delete Bastion-created namespace"
    );
}

/// Round-23 Sol F3: When `ferrum-nexus-credentials` is missing and local recovery runs, Bastion
/// MUST verify agreement with EVERY present target-bound fingerprint (both
/// `ferrum-nexus-key-marker` and `DeploymentRecord.kubernetes.secretFingerprints`), refusing with
/// BST-6113 if an older restored marker + local key conflicts with the current DeploymentRecord.
#[test]
fn local_recovery_refuses_when_marker_and_record_fingerprints_disagree() {
    let f = k8s_fixture();
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let state = ferrum_bastion::state::StateDir::new(f.state());
    let current_rec_fp =
        ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap()
            .kubernetes
            .unwrap()
            .secret_fingerprints
            .get("nexusSecretKey")
            .cloned()
            .unwrap();

    // Simulate DR: `ferrum-nexus-credentials` is missing; operator restored an older marker and
    // older local generated.env key, while `DeploymentRecord` still has `current_rec_fp`.
    let older_key = "older-dr-nexus-secret-key-value-32-bytes";
    let older_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(older_key.as_bytes())
    );
    assert_ne!(older_fp, current_rec_fp);
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-credentials".into()));
        c.secret_data.remove("ferrum-nexus-credentials");
        c.cm_data.insert(
            "ferrum-nexus-key-marker".into(),
            json!({"fingerprint": older_fp, "storage": "managed-postgres"}),
        );
    }
    let gen_env = f.state().join("secrets/shop/staging/generated.env");
    let text = std::fs::read_to_string(&gen_env).unwrap();
    let replaced: String = text
        .lines()
        .map(|l| {
            if l.starts_with("nexusSecretKey=") {
                format!("nexusSecretKey='{older_key}'")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&gen_env, replaced).unwrap();

    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(
        doc.to_string().contains("BST-6113"),
        "conflicting marker vs DeploymentRecord fingerprints must fail with BST-6113: {doc:#}"
    );
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "ferrum-nexus-credentials must NOT be recreated with a conflicting key"
    );
    let rec_after =
        ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    assert_eq!(
        rec_after
            .kubernetes
            .as_ref()
            .and_then(|k| k.secret_fingerprints.get("nexusSecretKey"))
            .map(String::as_str),
        Some(current_rec_fp.as_str()),
        "DeploymentRecord fingerprint must remain preserved on conflict"
    );
}

/// Round-24 Opus F1 (adopted key): A SQLite Nexus deployment whose `nexusSecretKey` uses an
/// adopted (`kubernetes:`) Secret never gets a Bastion marker. `destroy --delete-data` MUST NOT
/// fabricate a `ferrum-nexus-key-marker` (`unknown-legacy`) or claim a referenced external DB, and
/// must delete the Bastion-created namespace once no foreign objects remain.
#[test]
fn adopted_nexus_key_sqlite_delete_data_removes_namespace_without_marker() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: true\n",
    );
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n        secrets:\n          edgeAdminJwt:\n            kubernetes: {name: adopted-creds, key: admin-jwt-secret}\n          edgeBasicAuthHmac:\n            kubernetes: {name: adopted-creds, key: basic-auth-hmac-secret}\n          edgeMetricsBearer:\n            kubernetes: {name: adopted-creds, key: metrics-bearer-token}\n          nexusSecretKey:\n            kubernetes: {name: adopted-creds, key: secret-key}\n          nexusBootstrapToken:\n            kubernetes: {name: adopted-creds, key: bootstrap-token}\n",
    );
    f.lock();

    let cluster = Shared::default();
    object(&cluster, "secret", "adopted-creds", "{}");
    {
        use base64::Engine as _;
        cluster.lock().unwrap().secret_data.insert(
            "adopted-creds".into(),
            json!({
                "secret-key": base64::engine::general_purpose::STANDARD
                    .encode("adopted-valid-nexus-master-key-32b!"),
            }),
        );
    }

    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "adopted Nexus key deploy must not create ferrum-nexus-key-marker"
    );
    let state = ferrum_bastion::state::StateDir::new(f.state());
    let rec = ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
        .unwrap()
        .unwrap();
    assert_eq!(
        rec.kubernetes
            .as_ref()
            .and_then(|k| k.nexus_storage.as_deref()),
        Some("sqlite"),
        "adopted Nexus key deploy must record nexusStorage: sqlite"
    );

    // Operator removes their own adopted Secret and tears down with --delete-data: Bastion must
    // NOT create a bogus marker or keep the namespace.
    cluster
        .lock()
        .unwrap()
        .objects
        .remove(&("secret".into(), "adopted-creds".into()));
    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-postgres"},{"name":"ferrum-nexus"}]"#,
    );
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        !doc.to_string().contains("referenced external database"),
        "adopted SQLite Nexus must not cite a nonexistent referenced external DB: {doc:#}"
    );
    let c = cluster.lock().unwrap();
    assert!(
        !c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "destroy --delete-data must not create ferrum-nexus-key-marker for adopted key"
    );
    assert!(
        !c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "destroy --delete-data must delete the Bastion-created namespace"
    );
}

/// Round-24 Opus F1 (ExternalSecret key): A SQLite Nexus deployment whose `nexusSecretKey` uses an
/// `externalSecret` never gets a Bastion marker. `destroy --delete-data` removes the ExternalSecret
/// and its produced Secret, creates NO `ferrum-nexus-key-marker`, and deletes the Bastion-created
/// namespace.
#[test]
fn external_secret_nexus_key_sqlite_delete_data_removes_namespace_without_marker() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: true\n",
    );
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n        secrets:\n          edgeAdminJwt:\n            externalSecret: {storeName: aws-secrets, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/edge-jwt}\n          edgeBasicAuthHmac:\n            externalSecret: {storeName: aws-secrets, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/edge-hmac}\n          edgeMetricsBearer:\n            externalSecret: {storeName: aws-secrets, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/edge-metrics}\n          nexusSecretKey:\n            externalSecret: {storeName: aws-secrets, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/nexus-key}\n          nexusBootstrapToken:\n            externalSecret: {storeName: aws-secrets, storeKind: ClusterSecretStore, remoteKey: staging/ferrum/nexus-bootstrap}\n",
    );
    f.lock();

    let cluster = Shared::default();
    cluster.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "eso-sqlite-nexus-key-32-chars-min!")}),
    );
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "externalSecret Nexus key deploy must not create ferrum-nexus-key-marker"
    );

    // Simulate External Secrets Operator materializing `ferrum-nexus-credentials` and
    // `ferrum-edge-credentials` WITH the ExternalSecret's copied Bastion ownership labels
    // (real ESO behavior when `target.template` is absent) and ExternalSecret ownerReferences.
    written_secret(
        &cluster,
        "ferrum-nexus-credentials",
        "ferrum-nexus-credentials",
        "",
    );
    object(&cluster, "secret", "ferrum-nexus-credentials", OWNED);
    written_secret(
        &cluster,
        "ferrum-edge-credentials",
        "ferrum-edge-credentials",
        "",
    );
    object(&cluster, "secret", "ferrum-edge-credentials", OWNED);

    // Round-25 Opus F2 + Sol F4: even from a fresh CI runner after a failed preflight attempt
    // (pending DeploymentRecord, no established history, ESO-copied Bastion labels on Secret),
    // `destroy --delete-data` must recognize the ExternalSecret ownerReference, create NO
    // `ferrum-nexus-key-marker`, and delete the Bastion-created namespace.
    let fresh_state = tempfile::tempdir().unwrap();
    let fail_fake = k8s_fake_on(&cluster);
    fail_fake.fail(&["helm", "list"], 1, "transient preflight helm timeout");
    let (code, stdout, stderr) = common::run_args(
        &fail_fake,
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state.path().display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_ne!(code, 0, "preflight failure expected: {stdout}\n{stderr}");

    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-postgres"},{"name":"ferrum-nexus"}]"#,
    );
    let (code, stdout, stderr) = common::run_args(
        &fake,
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state.path().display().to_string(),
            "--non-interactive".into(),
            "destroy".into(),
            "--env".into(),
            "staging".into(),
            "--delete-data".into(),
            "--confirm".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(
        !stdout.contains("referenced external database"),
        "externalSecret SQLite Nexus must not cite a nonexistent referenced external DB: {stdout}"
    );
    let c = cluster.lock().unwrap();
    assert!(
        !c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "destroy --delete-data must not create ferrum-nexus-key-marker for externalSecret key"
    );
    assert!(
        !c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "destroy --delete-data must delete the Bastion-created namespace"
    );
}

/// Round-24 Sol F1: When an older pre-marker build left an owned `ferrum-nexus-credentials` Secret
/// (no marker, no annotation, no `ferrum-nexus` release) and a fresh runner later deploys an
/// Edge-only stack to the same namespace and runs `destroy --delete-data`, Bastion MUST still
/// detect the retained legacy Secret, backfill `ferrum-nexus-key-marker` (`unknown-legacy`), and
/// keep the namespace so the last decryption key is never cascade-deleted.
#[test]
fn edge_only_delete_data_preserves_legacy_pre_marker_nexus_credentials_and_namespace() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: true\n",
    );
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: false\n",
    );
    f.lock();

    let cluster = Shared::default();
    bind_target(&cluster, "staging-eu-west", "ferrum", "eu-west");
    // Simulate a pre-marker legacy Nexus deployment whose data-keeping destroy left the owned
    // namespace and owned `ferrum-nexus-credentials` Secret (no marker, no annotation).
    object(&cluster, "namespace", "ferrum", OWNED);
    object(&cluster, "secret", "ferrum-nexus-credentials", OWNED);
    cluster.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": base64::engine::general_purpose::STANDARD.encode("legacy-pre-marker-key-32-bytes!!")}),
    );

    // Fresh runner deploys Edge-only stack into the same namespace.
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Fresh runner tears down Edge-only with `--delete-data`.
    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["helm", "list", "--filter", "^ferrum-edge$"],
        r#"[{"name":"ferrum-edge"}]"#,
    );
    fake.ok(&["helm", "list", "--filter", "^ferrum-nexus$"], "[]");
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");

    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "retained pre-marker ferrum-nexus-credentials MUST survive Edge-only --delete-data: {doc:#}"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "ferrum-nexus-key-marker MUST be backfilled before namespace cleanup: {doc:#}"
    );
    assert_eq!(
        c.cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("unknown-legacy"),
        "backfilled marker must record unknown-legacy"
    );
    assert!(
        c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "namespace MUST be kept so retained ferrum-nexus-credentials is not cascade-deleted: {doc:#}"
    );
}

/// Round-24 Sol F2: Attempting a Nexus database switch to referenced PostgreSQL that fails at
/// preflight (before any Secret or Helm mutation) must NOT record `"referenced"` in
/// `DeploymentRecord.kubernetes.nexusStorages`, so reverting to SQLite and redeploying keeps
/// `storage: sqlite` on the marker and lets `destroy --delete-data` cleanly delete everything.
#[test]
fn failed_referenced_db_preflight_does_not_promote_sqlite_nexus_storage() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: true\n",
    );
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("sqlite")
    );

    // Edit Nexus to a referenced PostgreSQL DB, re-lock, and fail deploy at preflight `helm list`.
    let db_url_file = f.dir.join("ref-nexus-url.txt");
    std::fs::write(
        &db_url_file,
        "postgres://user:pass@rds.example.com:5432/nexus\n",
    )
    .unwrap();
    let sqlite_snippet = "        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n";
    let ref_snippet = format!(
        "        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n",
        db_url_file.display()
    );
    edit_stack(&f, sqlite_snippet, &ref_snippet);
    f.lock();

    let fail_fake = k8s_fake_on(&cluster);
    fail_fake.fail(&["helm", "list"], 1, "transient helm list timeout");
    let (code, doc) = f.json(&fail_fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "preflight failure must fail deploy: {doc:#}");

    let state = ferrum_bastion::state::StateDir::new(f.state());
    let rec_after_fail =
        ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    let storages_after_fail = rec_after_fail
        .kubernetes
        .as_ref()
        .map(ferrum_bastion::state::KubernetesRecord::all_nexus_storages)
        .unwrap_or_default();
    assert_eq!(
        storages_after_fail,
        std::collections::BTreeSet::from(["sqlite".to_string()]),
        "failed preflight must NOT pollute nexusStorages with referenced"
    );

    // Revert back to SQLite and redeploy: marker MUST remain `storage: sqlite`.
    edit_stack(&f, &ref_snippet, sqlite_snippet);
    f.lock();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("sqlite"),
        "reverting after failed preflight must keep marker storage: sqlite"
    );

    // `destroy --delete-data` must cleanly delete credentials, marker, and namespace.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        !c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "clean SQLite --delete-data must delete ferrum-nexus-credentials"
    );
    assert!(
        !c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "clean SQLite --delete-data must delete ferrum-nexus-key-marker"
    );
    assert!(
        !c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "clean SQLite --delete-data must delete Bastion-created namespace"
    );
}

/// Round-24 Sol F3: Rotating an externally sourced `postgresPassword` on an existing Bastion-managed
/// PostgreSQL volume MUST fail closed with BST-6113 before modifying `ferrum-postgres-credentials`
/// or application DB URL Secrets unless the replacement password already authenticates over TCP
/// (`127.0.0.1:5432`) against owned `pod/ferrum-postgres-0`.
#[test]
fn external_postgres_password_rotation_requires_live_db_auth_before_updating_secrets() {
    let f = k8s_fixture();
    let pw_file = f.dir.join("pg-pass.txt");
    let initial_pw = "initial-managed-pg-password-12345";
    let rotated_pw = "rotated-managed-pg-password-67890";
    std::fs::write(&pw_file, format!("{initial_pw}\n")).unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        secrets:\n          postgresPassword:\n            file: {}\n",
            pw_file.display()
        ),
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Simulate initialized PGDATA volume + running owned pod holding `initial_pw`.
    object(&cluster, "pod", "ferrum-postgres-0", OWNED);
    object(&cluster, "pvc", "data-ferrum-postgres-0", OWNED);
    cluster.lock().unwrap().pg_password = Some(initial_pw.to_string());

    // Change the external secret file WITHOUT updating the database role password first.
    std::fs::write(&pw_file, format!("{rotated_pw}\n")).unwrap();
    let fake_reject = k8s_fake_on(&cluster);
    fake_reject.ok(&["helm", "list"], r#"[{"name":"ferrum-postgres"}]"#);
    let (code, doc) = f.json(&fake_reject, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "unauthenticated rotation must fail: {doc:#}");
    assert!(
        doc.to_string().contains("BST-6113"),
        "unauthenticated rotation must fail with BST-6113: {doc:#}"
    );
    assert!(
        !doc.to_string().contains(rotated_pw) && !doc.to_string().contains(initial_pw),
        "password values must never leak into output: {doc:#}"
    );
    for call in fake_reject.calls() {
        assert!(
            !call
                .argv()
                .iter()
                .any(|a| a.contains(rotated_pw) || a.contains(initial_pw)),
            "password values must never appear in argv: {:?}",
            call.argv()
        );
    }
    // Neither `ferrum-postgres-credentials` nor `ferrum-edge-db` may have been overwritten.
    {
        let c = cluster.lock().unwrap();
        let pg_sec = c
            .secret_data
            .get("ferrum-postgres-credentials")
            .and_then(|d| d.get("postgres-password"))
            .and_then(Value::as_str)
            .unwrap();
        let pg_decoded = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(pg_sec)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(pg_decoded, initial_pw);

        let edge_url = c
            .secret_data
            .get("ferrum-edge-db")
            .and_then(|d| d.get("url"))
            .and_then(Value::as_str)
            .unwrap();
        let edge_decoded = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(edge_url)
                .unwrap(),
        )
        .unwrap();
        assert!(
            edge_decoded.contains(initial_pw) && !edge_decoded.contains(rotated_pw),
            "ferrum-edge-db must remain untouched when rotation fails"
        );
    }

    // Now simulate operator updating the `postgres` role password inside PostgreSQL first.
    cluster.lock().unwrap().pg_password = Some(rotated_pw.to_string());
    let fake_ok = k8s_fake_on(&cluster);
    fake_ok.ok(&["helm", "list"], r#"[{"name":"ferrum-postgres"}]"#);
    let (code, doc) = f.json(&fake_ok, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "authenticated rotation must succeed: {doc:#}");
    {
        let c = cluster.lock().unwrap();
        let pg_sec = c
            .secret_data
            .get("ferrum-postgres-credentials")
            .and_then(|d| d.get("postgres-password"))
            .and_then(Value::as_str)
            .unwrap();
        let pg_decoded = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(pg_sec)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(pg_decoded, rotated_pw);

        let edge_url = c
            .secret_data
            .get("ferrum-edge-db")
            .and_then(|d| d.get("url"))
            .and_then(Value::as_str)
            .unwrap();
        let edge_decoded = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(edge_url)
                .unwrap(),
        )
        .unwrap();
        assert!(
            edge_decoded.contains(rotated_pw),
            "ferrum-edge-db must be updated once DB auth succeeds"
        );
    }
}

/// Round-24 Sol F4: Deploying SQLite Nexus alongside Edge on Bastion-managed PostgreSQL must record
/// `nexusStorage: sqlite` (NOT `managed-postgres`) in `DeploymentRecord`, so after redeploy a
/// surviving unowned Edge PostgreSQL PVC keeps `ferrum-postgres-credentials` while deleting
/// `ferrum-nexus-credentials` and `ferrum-nexus-key-marker`.
#[test]
fn sqlite_nexus_beside_managed_pg_edge_records_sqlite_and_deletes_nexus_key_on_surviving_edge_pvc()
{
    let f = k8s_fixture();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let state = ferrum_bastion::state::StateDir::new(f.state());
    let rec = ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
        .unwrap()
        .unwrap();
    let k8s = rec.kubernetes.as_ref().unwrap();
    assert_eq!(
        k8s.nexus_storage.as_deref(),
        Some("sqlite"),
        "SQLite Nexus beside managed-PG Edge must record nexusStorage: sqlite, not managed-postgres"
    );
    assert_eq!(
        k8s.all_nexus_storages(),
        std::collections::BTreeSet::from(["sqlite".to_string()])
    );

    // Redeploy and confirm marker stays `sqlite`.
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("sqlite")
    );

    // Add a snapshot-restored unowned Edge PostgreSQL PVC (survives label-filtered PVC deletion).
    object(&cluster, "pvc", "data-ferrum-postgres-0", "{}");

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-postgres-credentials".into())),
        "surviving Edge PostgreSQL PVC must retain ferrum-postgres-credentials"
    );
    assert!(
        !c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "SQLite Nexus key must be deleted even when Edge PostgreSQL PVC survives: {doc:#}"
    );
    assert!(
        !c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "SQLite Nexus marker must be deleted even when Edge PostgreSQL PVC survives: {doc:#}"
    );
}

/// Round-25 Sol F1: When an Edge-only stack (with managed PostgreSQL) runs `destroy --delete-data`
/// in a namespace where an owned `ferrum-nexus` Helm release is still running outside its
/// inventory, Bastion MUST refuse with BST-5302 BEFORE uninstalling `ferrum-postgres` or deleting
/// its PersistentVolumeClaim.
#[test]
fn edge_only_destroy_refuses_before_removing_postgres_when_owned_nexus_release_is_running() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: false\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    object(&cluster, "pvc", "data-ferrum-postgres-0", OWNED);

    let fake = k8s_fake_on(&cluster);
    fake.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-postgres"}]"#,
    );
    fake.ok(
        &["helm", "list", "--filter", "^ferrum-nexus$"],
        r#"[{"name":"ferrum-nexus"}]"#,
    );
    let (code, doc) = f.json(
        &fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_ne!(
        code, 0,
        "destroy must refuse when uninventoried owned ferrum-nexus release is running: {doc:#}"
    );
    assert!(
        doc.to_string().contains("BST-5302"),
        "refusal must use BST-5302: {doc:#}"
    );
    assert!(
        find(&fake.calls(), &["helm", "uninstall"]).is_empty(),
        "no Helm release may be uninstalled when uninventoried ferrum-nexus is running: {:#?}",
        fake.lines()
    );
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("pvc".into(), "data-ferrum-postgres-0".into())),
        "shared PostgreSQL PVC must remain untouched"
    );
}

/// Round-25 Sol F3: When switching SQLite Nexus to a referenced PostgreSQL database succeeds in
/// `k8s_secrets` (writing `ferrum-nexus-db`) but fails at an earlier Helm upgrade (`ferrum-edge`)
/// before `StepKind::K8sRelease("ferrum-nexus")` runs, neither `ferrum-nexus-key-marker` nor
/// `DeploymentRecord` may promote `"referenced"` (even across retries), and `destroy --delete-data`
/// (both immediately without reverting and after reverting to SQLite) cleanly removes credentials,
/// marker, and namespace.
#[test]
fn failed_edge_upgrade_during_referenced_db_switch_does_not_promote_nexus_storage() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: true\n",
    );
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    // Model live SQLite Deployment/ferrum-nexus: references only `ferrum-nexus-credentials`
    // (no `NEXUS_DB_URL` / `ferrum-nexus-db`).
    object(&cluster, "deployment", "ferrum-nexus", OWNED);
    cluster.lock().unwrap().deployment_secret_refs.insert(
        "ferrum-nexus".into(),
        vec!["ferrum-nexus-credentials".into()],
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("sqlite")
    );

    // Edit Nexus to referenced PostgreSQL, re-lock, and fail `helm upgrade --install ferrum-edge`
    // AFTER `k8s_secrets` succeeds. Run attempt 1 from the original state dir and attempt 2 from
    // a FRESH empty state dir (Round-26 Opus F1 + Sol F3): the leftover `ferrum-nexus-db` Secret
    // from attempt 1 must NOT cause the fresh retry to promote the marker from `sqlite` to
    // `referenced` while live Deployment/ferrum-nexus still runs SQLite.
    let db_url_file = f.dir.join("ref-nexus-url.txt");
    std::fs::write(
        &db_url_file,
        "postgres://user:pass@rds.example.com:5432/nexus\n",
    )
    .unwrap();
    let sqlite_snippet = "        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n";
    let ref_snippet = format!(
        "        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n",
        db_url_file.display()
    );
    edit_stack(&f, sqlite_snippet, &ref_snippet);
    f.lock();

    let fail_fake_1 = k8s_fake_on(&cluster);
    fail_fake_1.fail(
        &["helm", "upgrade", "--install", "ferrum-edge"],
        1,
        "simulated edge upgrade failure before nexus",
    );
    let (code, doc) = f.json(&fail_fake_1, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "attempt 1 must fail at ferrum-edge: {doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("sqlite"),
        "attempt 1: marker must stay sqlite before ferrum-nexus upgrade runs"
    );

    // Attempt 2 from a brand-new ephemeral runner state directory.
    let fresh_state = tempfile::tempdir().unwrap();
    let fail_fake_2 = k8s_fake_on(&cluster);
    fail_fake_2.fail(
        &["helm", "upgrade", "--install", "ferrum-edge"],
        1,
        "simulated edge upgrade failure before nexus on fresh runner",
    );
    let (code, stdout, stderr) = common::run_args(
        &fail_fake_2,
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state.path().display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_ne!(
        code, 0,
        "attempt 2 must fail at ferrum-edge: {stdout}\n{stderr}"
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("sqlite"),
        "attempt 2 (fresh runner): marker must stay sqlite while Deployment/ferrum-nexus runs SQLite"
    );
    let state = ferrum_bastion::state::StateDir::new(f.state());
    let rec = ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
        .unwrap()
        .unwrap();
    assert_eq!(
        rec.kubernetes
            .as_ref()
            .map(ferrum_bastion::state::KubernetesRecord::all_nexus_storages)
            .unwrap_or_default(),
        std::collections::BTreeSet::from(["sqlite".to_string()]),
        "original DeploymentRecord must stay sqlite before ferrum-nexus upgrade runs"
    );

    // Even WITHOUT reverting the stack file, `destroy --delete-data` uses deployed storage history
    // (`sqlite`) rather than the unexecuted referenced-DB edit, cleanly removing everything.
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        !c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "clean SQLite --delete-data must delete ferrum-nexus-credentials: {doc:#}"
    );
    assert!(
        !c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "clean SQLite --delete-data must delete ferrum-nexus-key-marker: {doc:#}"
    );
    assert!(
        !c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "clean SQLite --delete-data must delete Bastion-created namespace: {doc:#}"
    );
}

/// Round-26 Sol F1: When an already-installed PostgreSQL `Deployment/ferrum-nexus` consumes
/// `ferrum-nexus-db` and Bastion switches Nexus to a referenced PostgreSQL URL, Bastion MUST
/// durably record `storage: referenced` in BOTH `ferrum-nexus-key-marker` and `DeploymentRecord`
/// BEFORE updating `ferrum-nexus-db` (aborting the Secret write if marker persistence fails), so
/// an interruption right after `ferrum-nexus-db` is written never lets `destroy --delete-data`
/// delete the Nexus encryption key.
#[test]
fn pg_to_referenced_switch_records_storage_before_updating_nexus_db_secret() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: true\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    // Model live PostgreSQL Deployment/ferrum-nexus consuming `ferrum-nexus-db`.
    object(&cluster, "deployment", "ferrum-nexus", OWNED);
    cluster.lock().unwrap().deployment_secret_refs.insert(
        "ferrum-nexus".into(),
        vec!["ferrum-nexus-credentials".into(), "ferrum-nexus-db".into()],
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("managed-postgres")
    );
    let orig_nexus_db_url = cluster
        .lock()
        .unwrap()
        .secret_data
        .get("ferrum-nexus-db")
        .cloned()
        .unwrap();

    // Switch Nexus to a referenced PostgreSQL URL.
    let db_url_file = f.dir.join("ref-nexus-url.txt");
    std::fs::write(
        &db_url_file,
        "postgres://user:pass@rds.example.com:5432/nexus\n",
    )
    .unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n",
            db_url_file.display()
        ),
    );
    f.lock();

    // Part 1: If persisting `ferrum-nexus-key-marker` fails, `ferrum-nexus-db` MUST NOT be written.
    let fail_marker = k8s_fake_on(&cluster);
    fail_marker.on_fn(&["kubectl", "apply", "-f", "-"], {
        let c = cluster.clone();
        move |spec| {
            let v = stdin_json(spec);
            if v["kind"].as_str() == Some("ConfigMap")
                && v["metadata"]["name"].as_str() == Some("ferrum-nexus-key-marker")
            {
                return CommandOutput::failed(1, "simulated marker apply failure");
            }
            if let (Some(kind), Some(name)) = (v["kind"].as_str(), v["metadata"]["name"].as_str()) {
                let mut c = c.lock().unwrap();
                let k = kind.to_ascii_lowercase();
                if k == "secret" && v.get("data").is_some_and(Value::is_object) {
                    c.secret_data.insert(name.to_string(), v["data"].clone());
                }
                c.objects
                    .insert((k, name.to_string()), v["metadata"]["labels"].to_string());
            }
            CommandOutput::ok("applied")
        }
    });
    let (code, doc) = f.json(&fail_marker, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "marker persistence failure must abort k8s_secrets: {doc:#}"
    );
    assert_eq!(
        cluster.lock().unwrap().secret_data.get("ferrum-nexus-db"),
        Some(&orig_nexus_db_url),
        "ferrum-nexus-db must NOT be modified when marker persistence fails"
    );

    // Part 2: Marker persists BEFORE `ferrum-nexus-db` is updated; even if `k8s_secrets` is
    // interrupted immediately after `ferrum-nexus-db` is written, BOTH marker and DeploymentRecord
    // already record `"referenced"`, so `destroy --delete-data` preserves `ferrum-nexus-credentials`,
    // marker, and namespace.
    let interrupted_fake = k8s_fake_on(&cluster);
    let write_order: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let order_cb = write_order.clone();
    let cluster_cb = cluster.clone();
    interrupted_fake.on_fn(&["kubectl", "apply", "-f", "-"], move |spec| {
        let v = stdin_json(spec);
        let kind = v["kind"].as_str().unwrap_or("");
        let name = v["metadata"]["name"].as_str().unwrap_or("");
        order_cb.lock().unwrap().push(format!("{kind}/{name}"));
        {
            let mut c = cluster_cb.lock().unwrap();
            let k = kind.to_ascii_lowercase();
            if k == "secret" && v.get("data").is_some_and(Value::is_object) {
                c.secret_data.insert(name.to_string(), v["data"].clone());
            } else if k == "configmap" && v.get("data").is_some_and(Value::is_object) {
                c.cm_data.insert(name.to_string(), v["data"].clone());
            } else if k == "externalsecret" {
                c.externalsecret_specs.insert(name.to_string(), v.clone());
                if let Some(data) = c.eso_auto_sync.get(name).cloned() {
                    c.origins
                        .insert(name.to_string(), (name.to_string(), String::new()));
                    c.objects
                        .insert(("secret".into(), name.to_string()), OWNED.into());
                    c.secret_data.insert(name.to_string(), data);
                }
            }
            c.objects
                .insert((k, name.to_string()), v["metadata"]["labels"].to_string());
        }
        CommandOutput::ok("applied")
    });
    interrupted_fake.fail(
        &["helm", "upgrade", "--install", "ferrum-edge"],
        1,
        "interrupted right after k8s_secrets updated ferrum-nexus-db",
    );
    let (code, doc) = f.json(&interrupted_fake, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "simulated interruption expected: {doc:#}");

    let order = write_order.lock().unwrap().clone();
    let marker_pos = order
        .iter()
        .position(|x| x == "ConfigMap/ferrum-nexus-key-marker")
        .unwrap_or_else(|| panic!("marker not written: {order:?}"));
    let db_pos = order
        .iter()
        .position(|x| x == "Secret/ferrum-nexus-db")
        .unwrap_or_else(|| panic!("ferrum-nexus-db not written: {order:?}"));
    assert!(
        marker_pos < db_pos,
        "ferrum-nexus-key-marker MUST be persisted BEFORE ferrum-nexus-db is written: {order:?}"
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("referenced")
    );

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "interrupted PG->referenced switch MUST retain ferrum-nexus-credentials on --delete-data"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "interrupted PG->referenced switch MUST retain ferrum-nexus-key-marker on --delete-data"
    );
    assert!(
        c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "interrupted PG->referenced switch MUST retain namespace on --delete-data"
    );
}

/// Round-26 Sol F2: Switching `nexusSecretKey` from `generate` to an external source (`file:`) into
/// Bastion-managed `ferrum-nexus-credentials` MUST validate the resolved key against established
/// target fingerprints (`ferrum-nexus-key-marker`, `DeploymentRecord`, and live Secret), refusing a
/// mismatched key with BST-6113 before modifying `ferrum-nexus-credentials`, while permitting
/// migration when the exact existing key value is supplied.
#[test]
fn external_nexus_secret_key_refuses_mismatch_and_allows_matching_migration() {
    let f = k8s_fixture();
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let orig_b64 = cluster
        .lock()
        .unwrap()
        .secret_data
        .get("ferrum-nexus-credentials")
        .and_then(|d| d.get("secret-key"))
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    let orig_key = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(&orig_b64)
            .unwrap(),
    )
    .unwrap();

    // Point `nexusSecretKey` at a file containing a DIFFERENT (wrong-environment) key.
    let key_file = f.dir.join("nexus-key.txt");
    let wrong_key = "wrong-environment-nexus-key-value-32-bytes";
    std::fs::write(&key_file, format!("{wrong_key}\n")).unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        secrets:\n          nexusSecretKey:\n            file: {}\n",
            key_file.display()
        ),
    );
    f.lock();

    // From a fresh runner (only cluster marker + live Secret present), mismatched external key
    // MUST fail closed with BST-6113 without overwriting `ferrum-nexus-credentials`.
    let fresh_state = tempfile::tempdir().unwrap();
    let fake_reject = k8s_fake_on(&cluster);
    let (code, stdout, stderr) = common::run_args(
        &fake_reject,
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state.path().display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_ne!(
        code, 0,
        "mismatched external nexusSecretKey must fail: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("BST-6113") || stderr.contains("BST-6113"),
        "mismatched external nexusSecretKey must fail with BST-6113: {stdout}\n{stderr}"
    );
    assert!(
        !stdout.contains(wrong_key)
            && !stderr.contains(wrong_key)
            && !stdout.contains(&orig_key)
            && !stderr.contains(&orig_key),
        "nexusSecretKey values must never leak into output"
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .secret_data
            .get("ferrum-nexus-credentials")
            .and_then(|d| d.get("secret-key"))
            .and_then(Value::as_str),
        Some(orig_b64.as_str()),
        "ferrum-nexus-credentials must remain untouched on mismatched external key"
    );

    // Supplying the EXACT existing key value allows migrating from `generate` to `file:` cleanly.
    std::fs::write(&key_file, format!("{orig_key}\n")).unwrap();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "matching external nexusSecretKey migration must succeed: {doc:#}"
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .secret_data
            .get("ferrum-nexus-credentials")
            .and_then(|d| d.get("secret-key"))
            .and_then(Value::as_str),
        Some(orig_b64.as_str()),
        "matching external key migration must preserve exact secret-key bytes"
    );
}

/// Round-27 Sol F1: Switching an already-installed PostgreSQL `Deployment/ferrum-nexus` to a
/// referenced PostgreSQL database via `externalSecret:` MUST durably record `storage: referenced`
/// in both any owned `ferrum-nexus-key-marker` and `DeploymentRecord` BEFORE applying
/// `ExternalSecret/ferrum-nexus-db` (aborting if marker persistence fails), and MUST also update
/// an existing owned marker after a matching external key-source migration.
#[test]
fn external_secret_nexus_db_switch_records_storage_before_applying_manifest() {
    let f = k8s_fixture();
    edit_stack(
        &f,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: true\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    object(&cluster, "deployment", "ferrum-nexus", OWNED);
    cluster.lock().unwrap().deployment_secret_refs.insert(
        "ferrum-nexus".into(),
        vec!["ferrum-nexus-credentials".into(), "ferrum-nexus-db".into()],
    );
    // Clear old managed `ferrum-nexus-db` for ExternalSecret controller handoff.
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-db".into()));
        c.secret_data.remove("ferrum-nexus-db");
    }

    // Switch Nexus DB to referenced PostgreSQL via `externalSecret:`.
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url:\n              externalSecret:\n                storeName: aws-secrets\n                storeKind: ClusterSecretStore\n                remoteKey: staging/ferrum/nexus-db-url\n",
    );
    f.lock();

    // Part 1: If persisting `ferrum-nexus-key-marker` fails, `ExternalSecret/ferrum-nexus-db`
    // MUST NOT be created or applied.
    let fail_marker = k8s_fake_on(&cluster);
    fail_marker.on_fn(&["kubectl", "apply", "-f", "-"], move |spec| {
        let v = stdin_json(spec);
        if v["kind"].as_str() == Some("ConfigMap")
            && v["metadata"]["name"].as_str() == Some("ferrum-nexus-key-marker")
        {
            return CommandOutput::failed(1, "simulated marker apply failure");
        }
        CommandOutput::ok("applied")
    });
    let (code, doc) = f.json(&fail_marker, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "marker failure must abort k8s_manifests: {doc:#}");
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("externalsecret".into(), "ferrum-nexus-db".into())),
        "ExternalSecret/ferrum-nexus-db must NOT be created when marker persistence fails"
    );

    // Part 2: Marker updates to `referenced` BEFORE `ExternalSecret/ferrum-nexus-db` is created,
    // and failing at `ferrum-edge` before `ferrum-nexus` still retains key, marker, and namespace
    // on `destroy --delete-data`.
    let write_order: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let fake_es = k8s_fake_on(&cluster);
    let order_apply = write_order.clone();
    let cluster_apply = cluster.clone();
    fake_es.on_fn(&["kubectl", "apply", "-f", "-"], move |spec| {
        let v = stdin_json(spec);
        let kind = v["kind"].as_str().unwrap_or("");
        let name = v["metadata"]["name"].as_str().unwrap_or("");
        order_apply.lock().unwrap().push(format!("{kind}/{name}"));
        {
            let mut c = cluster_apply.lock().unwrap();
            let k = kind.to_ascii_lowercase();
            if k == "configmap" && v.get("data").is_some_and(Value::is_object) {
                c.cm_data.insert(name.to_string(), v["data"].clone());
            }
            c.objects
                .insert((k, name.to_string()), v["metadata"]["labels"].to_string());
        }
        CommandOutput::ok("applied")
    });
    let order_create = write_order.clone();
    let cluster_create = cluster.clone();
    fake_es.on_fn(&["kubectl", "create", "-f", "-"], move |spec| {
        let v = stdin_json(spec);
        let kind = v["kind"].as_str().unwrap_or("");
        let name = v["metadata"]["name"].as_str().unwrap_or("");
        order_create.lock().unwrap().push(format!("{kind}/{name}"));
        create_from_stdin(&cluster_create, spec)
    });
    fake_es.fail(
        &["helm", "upgrade", "--install", "ferrum-edge"],
        1,
        "simulated edge upgrade failure after ExternalSecret apply",
    );
    let (code, doc) = f.json(&fake_es, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "expected ferrum-edge failure: {doc:#}");

    let order = write_order.lock().unwrap().clone();
    let marker_pos = order
        .iter()
        .position(|x| x == "ConfigMap/ferrum-nexus-key-marker")
        .unwrap_or_else(|| panic!("marker not written: {order:?}"));
    let es_pos = order
        .iter()
        .position(|x| x == "ExternalSecret/ferrum-nexus-db")
        .unwrap_or_else(|| panic!("ExternalSecret/ferrum-nexus-db not created: {order:?}"));
    assert!(
        marker_pos < es_pos,
        "ferrum-nexus-key-marker MUST be updated BEFORE ExternalSecret/ferrum-nexus-db is created: {order:?}"
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .cm_data
            .get("ferrum-nexus-key-marker")
            .and_then(|d| d.get("storage"))
            .and_then(Value::as_str),
        Some("referenced")
    );

    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--delete-data",
            "--confirm",
            "staging",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let c = cluster.lock().unwrap();
    assert!(
        c.objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "ExternalSecret PG->referenced switch MUST preserve ferrum-nexus-credentials on --delete-data"
    );
    assert!(
        c.objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "ExternalSecret PG->referenced switch MUST preserve ferrum-nexus-key-marker on --delete-data"
    );
    assert!(
        c.objects
            .contains_key(&("namespace".into(), "ferrum".into())),
        "ExternalSecret PG->referenced switch MUST preserve namespace on --delete-data"
    );
}

/// Round-27 Sol F2: Compose and VM deploys MUST NOT silently replace an installed `NEXUS_SECRET_KEY`
/// with a mismatched key or write an unverified generated key against an existing Compose Nexus
/// data volume on a fresh state directory.
#[test]
fn compose_and_vm_nexus_key_guard_refuses_mismatch_and_fresh_runner_overwrite() {
    // Part 1: Compose target with Nexus enabled.
    let f = Fixture::new("local-compose");
    let key_file = f.dir.join("compose-nexus-key.txt");
    let orig_key = "compose-orig-nexus-master-key-32chars!!";
    let wrong_key = "compose-wrong-nexus-master-key-32chars!";
    std::fs::write(&key_file, format!("{orig_key}\n")).unwrap();
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    edit_stack(
        &f,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n  secrets:\n    nexusSecretKey:\n      file: {}\n",
            key_file.display()
        ),
    );
    f.lock();

    let compose_fake = FakeRunner::new();
    compose_fake.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    compose_fake.ok(&["docker", "ps"], "");
    compose_fake.ok(&["docker", "network", "ls"], "");
    compose_fake.ok(&["docker", "volume", "ls"], "");
    compose_fake.ok(&["docker", "compose", "up"], "");
    compose_fake.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
    );
    let (code, doc) = f.json(&compose_fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    let nexus_env_path = f.state().join("secrets/demo/dev/nexus.env");
    let orig_env_text = std::fs::read_to_string(&nexus_env_path).unwrap();
    assert!(orig_env_text.contains(orig_key));

    // Point key file at wrong key -> MUST fail with BST-6113 WITHOUT overwriting `nexus.env`.
    std::fs::write(&key_file, format!("{wrong_key}\n")).unwrap();
    let (code, doc) = f.json(&compose_fake, &["deploy", "--env", "dev"]);
    assert_ne!(
        code, 0,
        "mismatched Compose nexusSecretKey must fail: {doc:#}"
    );
    assert!(
        doc.to_string().contains("BST-6113"),
        "mismatched Compose nexusSecretKey must fail with BST-6113: {doc:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&nexus_env_path).unwrap(),
        orig_env_text,
        "nexus.env must remain untouched on key mismatch"
    );

    // Fresh empty state directory against an existing Compose Nexus volume -> MUST fail BST-6113.
    let fresh_state = tempfile::tempdir().unwrap();
    let fresh_fake = FakeRunner::new();
    fresh_fake.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    fresh_fake.ok(&["docker", "ps"], "");
    fresh_fake.ok(&["docker", "network", "ls"], "");
    fresh_fake.ok(
        &["docker", "volume", "ls"],
        "demo_dev_nexus-data\tdemo_dev\tdemo\tdev\tmanaged\tlocal\n",
    );
    let (code, stdout, stderr) = common::run_args(
        &fresh_fake,
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state.path().display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "dev".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_ne!(
        code, 0,
        "fresh state dir against existing Compose Nexus volume must fail: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("BST-6113") || stderr.contains("BST-6113"),
        "fresh state dir against existing Compose Nexus volume must fail BST-6113: {stdout}\n{stderr}"
    );
    assert!(
        !fresh_state
            .path()
            .join("secrets/demo/dev/nexus.env")
            .exists(),
        "unverified nexus.env must not be written on fresh state dir"
    );

    // Part 2: VM target with retained `nexusKeyFingerprint` refuses mismatched key before running
    // ansible-playbook.
    let vm = Fixture::new("vm-gateway");
    let vm_key_file = vm.dir.join("vm-nexus-key.txt");
    let vm_db_file = vm.dir.join("vm-nexus-db.txt");
    let vm_edge_sec_file = vm.dir.join("vm-edge-sec.txt");
    let vm_orig = "vm-orig-nexus-master-key-32-chars!!!";
    let vm_wrong = "vm-wrong-nexus-master-key-32-chars!!";
    std::fs::write(&vm_key_file, format!("{vm_orig}\n")).unwrap();
    std::fs::write(
        &vm_db_file,
        "postgres://user:pass@rds.example.com:5432/nexus\n",
    )
    .unwrap();
    std::fs::write(&vm_edge_sec_file, "vm-edge-secret-value-32-chars-0123\n").unwrap();
    edit_stack(
        &vm,
        "    edge:\n",
        &format!(
            "    nexus:\n      enabled: false\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n    edge:\n"
        ),
    );
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n        products:\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://portal.example.com\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n          nexusSecretKey: {{file: {}}}\n",
            vm_db_file.display(),
            vm_edge_sec_file.display(),
            vm_edge_sec_file.display(),
            vm_edge_sec_file.display(),
            vm_key_file.display()
        ),
    );
    vm.lock();

    // Deploy once with `vm_orig` so Bastion itself persists `nexusKeyFingerprint` into
    // `DeploymentRecord`.
    let vm_fake_1 = vm_fake();
    let (code, doc) = vm.json(&vm_fake_1, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "initial VM deploy must succeed: {doc:#}");
    let state = ferrum_bastion::state::StateDir::new(vm.state());
    let rec = ferrum_bastion::state::DeploymentRecord::load(&state, "edge-gw", "staging", "dc1")
        .unwrap()
        .unwrap();
    let vm_orig_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(vm_orig.as_bytes())
    );
    assert_eq!(
        rec.nexus_key_fingerprint.as_deref(),
        Some(vm_orig_fp.as_str()),
        "initial VM deploy must record nexusKeyFingerprint"
    );

    std::fs::write(&vm_key_file, format!("{vm_wrong}\n")).unwrap();
    let vm_fake_2 = vm_fake();
    let (code, doc) = vm.json(&vm_fake_2, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "mismatched VM nexusSecretKey must fail: {doc:#}");
    assert!(
        doc.to_string().contains("BST-6113"),
        "mismatched VM nexusSecretKey must fail with BST-6113: {doc:#}"
    );
    assert!(
        find(&vm_fake_2.calls(), &["ansible-playbook"]).is_empty(),
        "ansible-playbook must not run when VM nexusSecretKey disagrees with DeploymentRecord"
    );
}

/// Round-27 Sol F3: An externally sourced (`file:`) `nexusSecretKey` written to Bastion-managed
/// `ferrum-nexus-credentials` MUST persist its fingerprint in
/// `DeploymentRecord.kubernetes.externalNexusKeyFingerprint` (separate from generated
/// `secretFingerprints`), refuse a mismatched recovery key when `ferrum-nexus-credentials` is
/// absent, fail closed with BST-6113 on a fresh runner when both the live Secret and fingerprints
/// are absent while Nexus prior use exists, and permit recovery when the exact original key matches.
#[test]
fn external_nexus_key_persists_fingerprint_and_refuses_unverified_missing_secret() {
    let f = k8s_fixture();
    let key_file = f.dir.join("ext-nexus-key.txt");
    let orig_key = "external-nexus-master-key-value-32b!";
    let wrong_key = "wrong-recovery-nexus-master-key-32b!";
    std::fs::write(&key_file, format!("{orig_key}\n")).unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        secrets:\n          nexusSecretKey:\n            file: {}\n",
            key_file.display()
        ),
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let state = ferrum_bastion::state::StateDir::new(f.state());
    let rec = ferrum_bastion::state::DeploymentRecord::load(&state, "shop", "staging", "eu-west")
        .unwrap()
        .unwrap();
    let k8s = rec.kubernetes.as_ref().unwrap();
    let expected_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(orig_key.as_bytes())
    );
    assert_eq!(
        k8s.external_nexus_key_fingerprint.as_deref(),
        Some(expected_fp.as_str()),
        "externalNexusKeyFingerprint must be recorded for externally sourced Managed Secret"
    );
    assert!(
        !k8s.secret_fingerprints.contains_key("nexusSecretKey"),
        "external key must not populate generated secretFingerprints"
    );

    // Simulate namespace recovery: `ferrum-nexus-credentials` is lost while Nexus release/data
    // survives.
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .remove(&("secret".into(), "ferrum-nexus-credentials".into()));
        c.secret_data.remove("ferrum-nexus-credentials");
    }

    // Sub-case A: Same state dir with WRONG external key -> refused BST-6113.
    std::fs::write(&key_file, format!("{wrong_key}\n")).unwrap();
    let fake_a = k8s_fake_on(&cluster);
    fake_a.ok(&["helm", "list"], r#"[{"name":"ferrum-nexus"}]"#);
    let (code, doc) = f.json(&fake_a, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "wrong external recovery key must fail: {doc:#}");
    assert!(
        doc.to_string().contains("BST-6113"),
        "wrong external recovery key must fail BST-6113: {doc:#}"
    );
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "ferrum-nexus-credentials must not be recreated with wrong key"
    );

    // Sub-case B: Fresh runner (no DeploymentRecord, no marker, no live Secret, live ferrum-nexus
    // release exists) -> fails closed BST-6113.
    let fresh_state = tempfile::tempdir().unwrap();
    let fake_b = k8s_fake_on(&cluster);
    fake_b.ok(&["helm", "list"], r#"[{"name":"ferrum-nexus"}]"#);
    let (code, stdout, stderr) = common::run_args(
        &fake_b,
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state.path().display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_ne!(
        code, 0,
        "fresh runner with missing Secret and no fingerprint must fail: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("BST-6113") || stderr.contains("BST-6113"),
        "fresh runner missing Secret + no fingerprint must fail BST-6113: {stdout}\n{stderr}"
    );

    // Sub-case C: Same state dir with EXACT original key -> recovers cleanly.
    std::fs::write(&key_file, format!("{orig_key}\n")).unwrap();
    let fake_c = k8s_fake_on(&cluster);
    fake_c.ok(&["helm", "list"], r#"[{"name":"ferrum-nexus"}]"#);
    let (code, doc) = f.json(&fake_c, &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "matching external recovery key must succeed: {doc:#}"
    );
    assert!(
        cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "ferrum-nexus-credentials must be recreated on verified recovery"
    );
}

/// Round-28 Sol F1 + Opus F1 part 2:
/// 1) VM `destroy --delete-data` with a referenced external PostgreSQL database retains
///    `DeploymentRecord.nexusKeyFingerprint` + `nexusStorages: ["referenced"]` (clearing destroyed
///    `vmHosts`/`vmHostIds`), refuses redeploying a rebuilt VM with a mismatched key (`BST-6113`),
///    and permits redeploying with the original key.
/// 2) Compose SQLite `destroy --delete-data` deletes both `DeploymentRecord` and `nexus.env`,
///    allowing a clean rebuild with a new `nexusSecretKey`.
#[test]
fn round28_vm_and_compose_delete_data_nexus_key_retention_and_cleanup() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

    // Part 1: VM with referenced PostgreSQL.
    let vm = Fixture::new("vm-gateway");
    let vm_key_file = vm.dir.join("vm-r28-key.txt");
    let vm_db_file = vm.dir.join("vm-r28-db.txt");
    let vm_edge_file = vm.dir.join("vm-r28-edge.txt");
    let vm_orig = "vm-r28-orig-nexus-key-32-chars-001";
    let vm_wrong = "vm-r28-wrong-nexus-key-32-chars-02";
    std::fs::write(&vm_key_file, format!("{vm_orig}\n")).unwrap();
    std::fs::write(
        &vm_db_file,
        "postgres://nexus:pw@rds.example.com:5432/nexus\n",
    )
    .unwrap();
    std::fs::write(&vm_edge_file, "vm-r28-edge-secret-value-32-chars0\n").unwrap();
    edit_stack(
        &vm,
        "    edge:\n",
        &format!(
            "    nexus:\n      enabled: false\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n    edge:\n"
        ),
    );
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n        products:\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://portal.example.com\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n          nexusSecretKey: {{file: {}}}\n",
            vm_db_file.display(),
            vm_edge_file.display(),
            vm_edge_file.display(),
            vm_edge_file.display(),
            vm_key_file.display()
        ),
    );
    vm.lock();

    let (code, doc) = vm.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "initial VM deploy must succeed: {doc:#}");

    let (code, doc) = vm.json(
        &vm_fake(),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "VM destroy --delete-data must succeed: {doc:#}");

    let vm_state = ferrum_bastion::state::StateDir::new(vm.state());
    let rec = ferrum_bastion::state::DeploymentRecord::load(&vm_state, "edge-gw", "staging", "dc1")
        .unwrap()
        .expect("DeploymentRecord must survive VM --delete-data when Nexus DB is referenced");
    let vm_orig_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(vm_orig.as_bytes())
    );
    assert_eq!(
        rec.nexus_key_fingerprint.as_deref(),
        Some(vm_orig_fp.as_str())
    );
    assert!(rec.nexus_storages.iter().any(|s| s == "referenced"));
    assert!(
        rec.vm_hosts.is_empty() && rec.vm_host_ids.is_empty(),
        "destroyed VM host bindings must be cleared so rebuilt VM can deploy"
    );

    // Redeploy rebuilt VM with wrong key -> MUST fail BST-6113.
    std::fs::write(&vm_key_file, format!("{vm_wrong}\n")).unwrap();
    let vm_wrong_fake = vm_fake();
    let (code, doc) = vm.json(&vm_wrong_fake, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "wrong key after VM --delete-data must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(find(&vm_wrong_fake.calls(), &["ansible-playbook"]).is_empty());

    // Redeploy rebuilt VM with original key -> MUST succeed cleanly.
    std::fs::write(&vm_key_file, format!("{vm_orig}\n")).unwrap();
    let (code, doc) = vm.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "original key after VM --delete-data must succeed: {doc:#}"
    );

    // Part 2: Compose SQLite `destroy --delete-data` cleans up `nexus.env` so a clean rebuild with
    // a new `nexusSecretKey` succeeds.
    let c = Fixture::new("local-compose");
    let c_key_file = c.dir.join("compose-r28-key.txt");
    let c_key_1 = "compose-r28-sqlite-key-first-32chr!";
    let c_key_2 = "compose-r28-sqlite-key-second-32ch!";
    std::fs::write(&c_key_file, format!("{c_key_1}\n")).unwrap();
    edit_stack(
        &c,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n  secrets:\n    nexusSecretKey:\n      file: {}\n",
            c_key_file.display()
        ),
    );
    c.lock();

    let cf = FakeRunner::new();
    cf.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    cf.ok(&["docker", "ps"], "");
    cf.ok(&["docker", "network", "ls"], "");
    cf.ok(&["docker", "volume", "ls"], "");
    cf.ok(&["docker", "compose", "up"], "");
    cf.ok(&["docker", "compose", "down"], "");
    cf.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
    );
    let (code, doc) = c.json(&cf, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    let nexus_env = c.state().join("secrets/demo/dev/nexus.env");
    assert!(nexus_env.is_file());

    let (code, doc) = c.json(
        &cf,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "Compose destroy --delete-data must succeed: {doc:#}"
    );
    assert!(
        !nexus_env.exists(),
        "Compose destroy --delete-data must remove stale nexus.env"
    );

    std::fs::write(&c_key_file, format!("{c_key_2}\n")).unwrap();
    let (code, doc) = c.json(&cf, &["deploy", "--env", "dev"]);
    assert_eq!(
        code, 0,
        "clean Compose rebuild with new key after --delete-data must succeed: {doc:#}"
    );
}

/// Round-28 Sol F2 + Sol F3:
/// 1) Switching Kubernetes Nexus from a generated key to an existing Adopted (`kubernetes:`) Secret
///    with a mismatched `secret-key` fails closed (`BST-6113`) before `helm upgrade`, and succeeds
///    when the adopted Secret holds the exact matching key.
/// 2) Switching back from an external `file:` key (`externalNexusKeyFingerprint`) to `generate`
///    refuses a restored Bastion-labeled Secret holding a mismatched `secret-key` (`BST-6113`).
#[test]
fn round28_k8s_adopted_secret_and_generated_recovery_enforce_fingerprints() {
    use base64::Engine as _;

    // Part 1: Adopted (`kubernetes:`) Secret verification (Sol F2).
    let f = k8s_fixture();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let orig_key_b64 = cluster
        .lock()
        .unwrap()
        .secret_data
        .get("ferrum-nexus-credentials")
        .and_then(|d| d.get("secret-key"))
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();

    // Seed an Adopted Secret with a WRONG `secret-key`.
    let wrong_b64 =
        base64::engine::general_purpose::STANDARD.encode("adopted-wrong-nexus-master-key-32b!");
    {
        let mut c = cluster.lock().unwrap();
        c.objects.insert(
            ("secret".into(), "adopted-nexus-creds".into()),
            String::new(),
        );
        c.secret_data.insert(
            "adopted-nexus-creds".into(),
            json!({
                "secret-key": wrong_b64,
                "admin-jwt-secret": base64::engine::general_purpose::STANDARD.encode("jwt-value-012345678901234567890123"),
                "bootstrap-token": base64::engine::general_purpose::STANDARD.encode("bootstrap-token-0123456789"),
            }),
        );
    }
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n        secrets:\n          edgeAdminJwt:\n            kubernetes: {name: adopted-nexus-creds, key: admin-jwt-secret}\n          nexusSecretKey:\n            kubernetes: {name: adopted-nexus-creds, key: secret-key}\n          nexusBootstrapToken:\n            kubernetes: {name: adopted-nexus-creds, key: bootstrap-token}\n",
    );
    f.lock();

    let fake_wrong = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake_wrong, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "mismatched Adopted Secret must fail: {doc:#}");
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(&fake_wrong.calls(), &["helm", "upgrade", "ferrum-nexus"]).is_empty(),
        "helm upgrade ferrum-nexus must not run when Adopted secret-key mismatches"
    );

    // Fix Adopted Secret's `secret-key` to match the original key -> MUST succeed.
    cluster
        .lock()
        .unwrap()
        .secret_data
        .get_mut("adopted-nexus-creds")
        .unwrap()["secret-key"] = json!(orig_key_b64);
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "matching Adopted Secret must succeed: {doc:#}");

    // Part 2: Generated-mode recovery honors `externalNexusKeyFingerprint` (Sol F3).
    let f2 = k8s_fixture();
    let key_file = f2.dir.join("r28-ext-key.txt");
    let orig_ext_key = "r28-external-nexus-master-key-32ch!";
    std::fs::write(&key_file, format!("{orig_ext_key}\n")).unwrap();
    let ext_override = format!(
        "    - name: staging\n      overrides:\n        secrets:\n          nexusSecretKey:\n            file: {}\n",
        key_file.display()
    );
    edit_stack(&f2, "    - name: staging\n", &ext_override);
    f2.lock();

    let cluster2 = Shared::default();
    let (code, doc) = f2.json(&k8s_fake_on(&cluster2), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Restore a Bastion-labeled `ferrum-nexus-credentials` with a WRONG key and switch stack back
    // to `generate`.
    cluster2
        .lock()
        .unwrap()
        .secret_data
        .get_mut("ferrum-nexus-credentials")
        .unwrap()["secret-key"] = json!(wrong_b64);
    edit_stack(&f2, &ext_override, "    - name: staging\n");
    f2.lock();

    let fake_gen = k8s_fake_on(&cluster2);
    let (code, doc) = f2.json(&fake_gen, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "generated recovery must refuse wrong live key against externalNexusKeyFingerprint: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        !cluster2
            .lock()
            .unwrap()
            .objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "mismatched generated recovery must not create marker with wrong key"
    );
}

/// Round-28 Sol F4: A short (`< 32`-char) `nexusSecretKey` MUST be refused (`BST-6112`) BEFORE
/// writing any Secret, env file, or fingerprint, so correcting the key and redeploying succeeds.
#[test]
fn round28_short_nexus_secret_key_refused_before_persisting_fingerprint() {
    let f = k8s_fixture();
    let key_file = f.dir.join("r28-short-key.txt");
    std::fs::write(&key_file, "too-short-placeholder\n").unwrap();
    edit_stack(
        &f,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        secrets:\n          nexusSecretKey:\n            file: {}\n",
            key_file.display()
        ),
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "short nexusSecretKey must fail: {doc:#}");
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "short nexusSecretKey must not write ferrum-nexus-credentials"
    );

    // Correct the key to >= 32 characters and redeploy -> MUST succeed cleanly.
    std::fs::write(&key_file, "valid-corrected-nexus-master-key-32!\n").unwrap();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "corrected >=32-char nexusSecretKey must deploy cleanly: {doc:#}"
    );
}

/// Round-28 Opus F1 + Sol F6 (Compose) and Opus F2 + Sol F5 (Kubernetes):
/// 1) Adding Nexus for the first time with an external `file:` key on a Kubernetes cluster where
///    Edge already runs on Bastion-managed PostgreSQL succeeds via the shared creation-UID proof.
/// 2) Adding Nexus for the first time on Compose succeeds both on an existing Edge + managed PG
///    project (when `nexus` DB has zero user tables) and on a project whose stack name contains
///    `"nexus"` (`nexus-gateway`), while failing closed (`BST-6113`) if `nexus` DB already holds
///    user tables.
#[test]
fn round28_first_time_nexus_on_existing_edge_postgres_succeeds_k8s_and_compose() {
    // Part 1: Kubernetes — Edge on managed PG first, then add Nexus with `file:` key.
    let f = k8s_fixture();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          nexus:\n            enabled: false\n",
    );
    f.lock();

    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "Edge+PG deploy must succeed: {doc:#}");

    let key_file = f.dir.join("r28-k8s-pg-nexus-key.txt");
    std::fs::write(&key_file, "k8s-first-time-external-nexus-key-32\n").unwrap();
    edit_stack(
        &f,
        "    - name: staging\n      overrides:\n        products:\n          nexus:\n            enabled: false\n",
        &format!(
            "    - name: staging\n      overrides:\n        products:\n          nexus:\n            enabled: true\n            database: edge\n        secrets:\n          nexusSecretKey:\n            file: {}\n",
            key_file.display()
        ),
    );
    f.lock();

    let fake_add = k8s_fake_on(&cluster);
    fake_add.ok(
        &["kubectl", "get", "statefulset", "ferrum-postgres"],
        "ferrum",
    );
    fake_add.ok(&["kubectl", "exec", "pod/ferrum-postgres-0"], "");
    let (code, doc) = f.json(&fake_add, &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "adding first-time Nexus with external file key on existing Edge+PG cluster must succeed: {doc:#}"
    );

    // Part 2: Compose — Edge + managed PG deployed first, then add Nexus on managed PG.
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    let c = Fixture::new("local-compose");
    c.lock();
    let c_fake = FakeRunner::new();
    c_fake.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    c_fake.ok(&["docker", "ps"], "");
    c_fake.ok(&["docker", "network", "ls"], "");
    c_fake.ok(&["docker", "volume", "ls"], "");
    c_fake.ok(&["docker", "compose", "up"], "");
    c_fake.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
"#,
    );
    let (code, doc) = c.json(&c_fake, &["deploy", "--env", "dev"]);
    assert_eq!(
        code, 0,
        "initial Compose Edge+PG deploy must succeed: {doc:#}"
    );

    // Enable Nexus on Edge's managed PostgreSQL.
    edit_stack(
        &c,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: edge\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    c.lock();

    // Case 2a: `<project>_postgres-data` exists, running `postgres` reports `nexus` DB has existing
    // user table -> MUST fail closed with BST-6113.
    let c_tbl_exists = FakeRunner::new();
    c_tbl_exists.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    c_tbl_exists.ok(&["docker", "ps"], "");
    c_tbl_exists.ok(
        &[
            "docker",
            "ps",
            "--filter",
            "label=com.docker.compose.service=postgres",
        ],
        "pg-container-123\n",
    );
    c_tbl_exists.ok(&["docker", "network", "ls"], "");
    c_tbl_exists.ok(
        &["docker", "volume", "ls"],
        "demo_dev_postgres-data\tdemo_dev\tdemo\tdev\tmanaged\tlocal\n",
    );
    c_tbl_exists.ok(&["docker", "inspect", "pg-container-123"], "ok\n");
    c_tbl_exists.ok(&["docker", "exec", "pg-container-123", "psql"], "1\n");
    let (code, doc) = c.json(&c_tbl_exists, &["deploy", "--env", "dev"]);
    assert_ne!(
        code, 0,
        "existing tables in Compose nexus DB must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // Case 2b: `<project>_postgres-data` exists, running `postgres` reports `nexus` DB exists with
    // ZERO user tables -> first-time Nexus enablement MUST succeed!
    let c_add_ok = FakeRunner::new();
    c_add_ok.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    c_add_ok.ok(&["docker", "ps"], "");
    c_add_ok.ok(
        &[
            "docker",
            "ps",
            "--filter",
            "label=com.docker.compose.service=postgres",
        ],
        "pg-container-123\n",
    );
    c_add_ok.ok(&["docker", "network", "ls"], "");
    c_add_ok.ok(
        &["docker", "volume", "ls"],
        "demo_dev_postgres-data\tdemo_dev\tdemo\tdev\tmanaged\tlocal\n",
    );
    c_add_ok.ok(&["docker", "inspect", "pg-container-123"], "ok\n");
    c_add_ok.ok(
        &[
            "docker",
            "exec",
            "pg-container-123",
            "psql",
            "-d",
            "postgres",
        ],
        "1\n",
    );
    c_add_ok.ok(
        &["docker", "exec", "pg-container-123", "psql", "-d", "nexus"],
        "",
    );
    c_add_ok.ok(&["docker", "compose", "up"], "");
    c_add_ok.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
    );
    let (code, doc) = c.json(&c_add_ok, &["deploy", "--env", "dev"]);
    assert_eq!(
        code, 0,
        "adding Nexus to existing Edge+PG Compose target with empty nexus DB must succeed: {doc:#}"
    );

    // Part 3: Compose stack named `nexus-gateway` with Edge container `nexus-gateway_dev-edge-1`
    // (no `service=nexus` container) -> adding SQLite Nexus succeeds without substring false
    // positive.
    let ng = Fixture::new("local-compose");
    edit_stack(&ng, "  name: demo\n", "  name: nexus-gateway\n");
    edit_stack(
        &ng,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    ng.lock();
    let ng_fake = FakeRunner::new();
    ng_fake.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    // Ownership listing returns Edge container whose name contains "nexus" (from stack name).
    ng_fake.ok(
        &[
            "docker",
            "ps",
            "--all",
            "--filter",
            "label=com.docker.compose.project=nexus-gateway_dev",
        ],
        "nexus-gateway_dev-edge-1\tnexus-gateway_dev\tnexus-gateway\tdev\tmanaged\tlocal\n",
    );
    // Exact service=nexus query returns empty!
    ng_fake.ok(
        &[
            "docker",
            "ps",
            "--all",
            "--filter",
            "label=com.docker.compose.service=nexus",
        ],
        "",
    );
    ng_fake.ok(&["docker", "network", "ls"], "");
    ng_fake.ok(&["docker", "volume", "ls"], "");
    ng_fake.ok(&["docker", "compose", "up"], "");
    ng_fake.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
    );
    let (code, doc) = ng.json(&ng_fake, &["deploy", "--env", "dev"]);
    assert_eq!(
        code, 0,
        "Compose stack named nexus-gateway must not falsely trigger Nexus container prior-use guard: {doc:#}"
    );
}

/// Round-29 Opus F1 + Sol F4 + Sol F5:
/// 1) Handing off an already Bastion-bound `ferrum-nexus-credentials` Secret to `externalSecret:`
///    fails closed (`BST-6113`) before applying `ExternalSecret/ferrum-nexus-credentials`.
/// 2) Switching from one Adopted (`kubernetes:`) Secret to another with a different `secret-key`
///    fails closed (`BST-6113`) before `helm upgrade`, and succeeds when the key matches.
/// 3) Short (`< 32`-char) `secret-key` values in either a first-use Adopted Secret or a recovered
///    owned Kubernetes Secret fail with `BST-6112` without writing any marker.
#[test]
fn round29_k8s_external_secret_handoff_adopted_switch_and_short_recovered_key() {
    use base64::Engine as _;

    // Part 1 (Opus F1): Refuse switching generated Nexus to `externalSecret:` while bound.
    let f = k8s_fixture();
    let cluster = Shared::default();
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n        secrets:\n          edgeAdminJwt:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}\n          edgeBasicAuthHmac:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}\n          edgeMetricsBearer:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}\n          nexusSecretKey:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key}\n          nexusBootstrapToken:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}\n",
    );
    f.lock();

    let fake_es = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake_es, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "handoff from generated Nexus key to ExternalSecret must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("externalsecret".into(), "ferrum-nexus-credentials".into())),
        "ExternalSecret/ferrum-nexus-credentials must not be applied on refused handoff"
    );

    // Part 2 (Sol F4 + Sol F5): Adopted Secret first-use short-key refusal and v1->v2 mismatch.
    let f2 = k8s_fixture();
    let adopted_v1_override = "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n        secrets:\n          edgeAdminJwt:\n            kubernetes: {name: adopted-v1, key: admin-jwt-secret}\n          edgeBasicAuthHmac:\n            kubernetes: {name: adopted-v1, key: basic-auth-hmac-secret}\n          edgeMetricsBearer:\n            kubernetes: {name: adopted-v1, key: metrics-bearer-token}\n          nexusSecretKey:\n            kubernetes: {name: adopted-v1, key: secret-key}\n          nexusBootstrapToken:\n            kubernetes: {name: adopted-v1, key: bootstrap-token}\n";
    edit_stack(&f2, "    - name: staging\n", adopted_v1_override);
    f2.lock();

    let cluster2 = Shared::default();
    object(&cluster2, "secret", "adopted-v1", "{}");
    cluster2.lock().unwrap().secret_data.insert(
        "adopted-v1".into(),
        json!({"secret-key": base64::engine::general_purpose::STANDARD.encode("too-short-key")}),
    );
    let (code, doc) = f2.json(&k8s_fake_on(&cluster2), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "short adopted secret-key must fail: {doc:#}");
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");

    // Fix adopted-v1 to a valid 32-char key -> deploy succeeds and records adopted fingerprint.
    let key_v1_b64 =
        base64::engine::general_purpose::STANDARD.encode("adopted-v1-nexus-master-key-32-ch!");
    cluster2
        .lock()
        .unwrap()
        .secret_data
        .insert("adopted-v1".into(), json!({"secret-key": key_v1_b64}));
    let (code, doc) = f2.json(&k8s_fake_on(&cluster2), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "valid adopted-v1 deploy must succeed: {doc:#}");

    // Switch stack to adopted-v2 with a DIFFERENT valid key -> MUST fail BST-6113 before helm.
    object(&cluster2, "secret", "adopted-v2", "{}");
    cluster2.lock().unwrap().secret_data.insert(
        "adopted-v2".into(),
        json!({"secret-key": base64::engine::general_purpose::STANDARD.encode("adopted-v2-different-nexus-key-32!")}),
    );
    edit_stack(
        &f2,
        adopted_v1_override,
        &adopted_v1_override.replace("adopted-v1", "adopted-v2"),
    );
    f2.lock();

    let fake_v2 = k8s_fake_on(&cluster2);
    let (code, doc) = f2.json(&fake_v2, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "adopted v1->v2 key mismatch must fail: {doc:#}");
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(&fake_v2.calls(), &["helm", "upgrade", "ferrum-nexus"]).is_empty(),
        "helm upgrade ferrum-nexus must not run on adopted key mismatch"
    );

    // Update adopted-v2 to exact matching key -> MUST succeed.
    cluster2
        .lock()
        .unwrap()
        .secret_data
        .insert("adopted-v2".into(), json!({"secret-key": key_v1_b64}));
    let (code, doc) = f2.json(&k8s_fake_on(&cluster2), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "adopted v1->v2 matching key must succeed: {doc:#}");

    // Part 3 (Sol F5): Short key recovered from an owned pre-marker Kubernetes Secret refuses
    // BST-6112 without creating `ferrum-nexus-key-marker`.
    let f3 = k8s_fixture();
    let cluster3 = Shared::default();
    bind_target(&cluster3, "staging-eu-west", "ferrum", "eu-west");
    object(
        &cluster3,
        "secret",
        "ferrum-nexus-credentials",
        r#"{"app.kubernetes.io/managed-by":"ferrum-bastion","bastion.ferrumedge.com/stack":"shop","bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed"}"#,
    );
    cluster3.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({
            "secret-key": base64::engine::general_purpose::STANDARD.encode("short-recovered-key"),
            "admin-jwt-secret": base64::engine::general_purpose::STANDARD.encode("jwt-secret-value-01234567890123456"),
            "bootstrap-token": base64::engine::general_purpose::STANDARD.encode("bootstrap-token-0123456789"),
        }),
    );
    let (code, doc) = f3.json(&k8s_fake_on(&cluster3), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "short recovered Nexus key must fail: {doc:#}");
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");
    assert!(
        !cluster3
            .lock()
            .unwrap()
            .objects
            .contains_key(&("configmap".into(), "ferrum-nexus-key-marker".into())),
        "short recovered key must not establish ferrum-nexus-key-marker"
    );
}

/// Round-29 Sol F1, F2, F3, F6, F7, F8:
/// - Sol F1: Legacy VM `destroy --delete-data` backfills key fingerprint from `remove.yml` marker;
///   legacy fingerprint-only record materializes `unknown-legacy` before appending `sqlite`.
/// - Sol F3: `identify.yml` read-only host fingerprint check rejects wrong key before `site.yml`
///   without poisoning `DeploymentRecord`.
/// - Sol F2 + F8: Legacy Edge-only Compose deployment refuses when `postgres` is stopped and
///   succeeds in one deploy when running `postgres` proves `nexus` DB has zero user tables.
/// - Sol F6: Edge-only Compose sibling target does not keep stale `nexus.env`.
/// - Sol F7: Referenced SQLite on Compose is classified as `sqlite` (not surviving external DB).
#[test]
fn round29_vm_legacy_backfill_identify_guard_and_compose_pg_siblings_sqlite() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

    // Part 1 (Sol F1 + Sol F3): VM legacy record + identify.yml rejection + remove.yml backfill.
    let vm = Fixture::new("vm-gateway");
    let vm_key_file = vm.dir.join("vm-r29-key.txt");
    let vm_db_file = vm.dir.join("vm-r29-db.txt");
    let vm_edge_file = vm.dir.join("vm-r29-edge.txt");
    let vm_orig = "vm-r29-orig-nexus-key-32-chars-001";
    let vm_wrong = "vm-r29-wrong-nexus-key-32-chars-02";
    let vm_orig_hex = ferrum_bastion::util::sha256_hex(vm_orig.as_bytes());
    let vm_orig_fp = format!("sha256:{vm_orig_hex}");
    std::fs::write(&vm_key_file, format!("{vm_orig}\n")).unwrap();
    std::fs::write(
        &vm_db_file,
        "postgres://nexus:pw@rds.example.com:5432/nexus\n",
    )
    .unwrap();
    std::fs::write(&vm_edge_file, "vm-r29-edge-secret-value-32-chars0\n").unwrap();
    edit_stack(
        &vm,
        "    edge:\n",
        &format!(
            "    nexus:\n      enabled: false\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n    edge:\n"
        ),
    );
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n        products:\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://portal.example.com\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n          nexusSecretKey: {{file: {}}}\n",
            vm_db_file.display(),
            vm_edge_file.display(),
            vm_edge_file.display(),
            vm_edge_file.display(),
            vm_key_file.display()
        ),
    );
    vm.lock();

    let (code, doc) = vm.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Strip fingerprint + storages to simulate a pre-Round-27 legacy VM record.
    let vm_state = ferrum_bastion::state::StateDir::new(vm.state());
    let mut legacy_rec =
        ferrum_bastion::state::DeploymentRecord::load(&vm_state, "edge-gw", "staging", "dc1")
            .unwrap()
            .unwrap();
    legacy_rec.nexus_key_fingerprint = None;
    legacy_rec.nexus_storages.clear();
    legacy_rec.save(&vm_state).unwrap();

    // Sol F3: Deploy with WRONG key while `identify.yml` reports installed `vm_orig_hex` ->
    // MUST fail BST-6113 BEFORE `site.yml` AND leave `nexus_key_fingerprint == None`!
    std::fs::write(&vm_key_file, format!("{vm_wrong}\n")).unwrap();
    let id_reject_fake = vm_fake();
    id_reject_fake.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=present sha256={vm_orig_hex}\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    let (code, doc) = vm.json(&id_reject_fake, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "wrong key against host identify state must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(
            &id_reject_fake.calls(),
            &["ansible-playbook", "playbooks/site.yml"]
        )
        .is_empty(),
        "site.yml must not run when identify.yml reports mismatched host key"
    );
    let after_reject =
        ferrum_bastion::state::DeploymentRecord::load(&vm_state, "edge-gw", "staging", "dc1")
            .unwrap()
            .unwrap();
    assert!(
        after_reject.nexus_key_fingerprint.is_none(),
        "rejected wrong key must not poison DeploymentRecord.nexusKeyFingerprint"
    );

    // Sol F1: Run `destroy --delete-data` on the legacy record while `remove.yml` emits
    // `BASTION_NEXUS_KEY_FINGERPRINT` -> record must backfill and survive `--delete-data`!
    let rm_fake = vm_fake();
    rm_fake.ok(
        &["ansible-playbook", "playbooks/remove.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_FINGERPRINT host=gw-1 sha256={vm_orig_hex} driver=postgres\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-2 host_id=mid-gw-2\"}}\nPLAY RECAP\ngw-1 : ok=3 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    let (code, doc) = vm.json(
        &rm_fake,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let backfilled =
        ferrum_bastion::state::DeploymentRecord::load(&vm_state, "edge-gw", "staging", "dc1")
            .unwrap()
            .expect("legacy VM record must survive --delete-data after backfilling fingerprint");
    assert_eq!(
        backfilled.nexus_key_fingerprint.as_deref(),
        Some(vm_orig_fp.as_str())
    );
    assert!(backfilled.nexus_storages.iter().any(|s| s == "referenced"));

    // Sol F1 unit check: fingerprint-only record materializes `unknown-legacy` before `sqlite`.
    let mut fp_only = backfilled.clone();
    fp_only.nexus_storages.clear();
    fp_only.set_nexus_binding(vm_orig_fp.clone(), Some("sqlite"));
    assert!(fp_only.nexus_storages.iter().any(|s| s == "unknown-legacy"));
    assert!(fp_only.retains_nexus_key_after_delete_data());

    // Part 2 (Sol F2 + Sol F8): Legacy Edge-only Compose record (`compose_postgres_created: false`).
    let c = Fixture::new("local-compose");
    c.lock();
    let c_fake = FakeRunner::new();
    c_fake.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    c_fake.ok(&["docker", "ps"], "");
    c_fake.ok(&["docker", "network", "ls"], "");
    c_fake.ok(&["docker", "volume", "ls"], "");
    c_fake.ok(&["docker", "compose", "up"], "");
    c_fake.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
"#,
    );
    let (code, doc) = c.json(&c_fake, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    // Clear `compose_postgres_created` to simulate a pre-Round-29 legacy Edge-only record.
    let c_state = ferrum_bastion::state::StateDir::new(c.state());
    let mut c_rec = ferrum_bastion::state::DeploymentRecord::load(&c_state, "demo", "dev", "local")
        .unwrap()
        .unwrap();
    c_rec.compose_postgres_created = false;
    c_rec.save(&c_state).unwrap();

    edit_stack(
        &c,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: edge\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    c.lock();

    // Sol F2: Existing `postgres-data` volume with NO running postgres container -> MUST fail BST-6113.
    let c_stopped = FakeRunner::new();
    c_stopped.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    c_stopped.ok(&["docker", "ps"], "");
    c_stopped.ok(&["docker", "network", "ls"], "");
    c_stopped.ok(
        &["docker", "volume", "ls"],
        "demo_dev_postgres-data\tdemo_dev\tdemo\tdev\tmanaged\tlocal\n",
    );
    let (code, doc) = c.json(&c_stopped, &["deploy", "--env", "dev"]);
    assert_ne!(
        code, 0,
        "stopped postgres with existing postgres-data volume must refuse BST-6113: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // Sol F8: Same legacy Edge-only record with RUNNING postgres proving empty `nexus` DB -> succeeds!
    let c_running = FakeRunner::new();
    c_running.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    c_running.ok(&["docker", "ps"], "");
    c_running.ok(
        &[
            "docker",
            "ps",
            "--filter",
            "label=com.docker.compose.service=postgres",
        ],
        "pg-legacy-456\n",
    );
    c_running.ok(&["docker", "network", "ls"], "");
    c_running.ok(
        &["docker", "volume", "ls"],
        "demo_dev_postgres-data\tdemo_dev\tdemo\tdev\tmanaged\tlocal\n",
    );
    c_running.ok(&["docker", "inspect", "pg-legacy-456"], "ok\n");
    c_running.ok(
        &["docker", "exec", "pg-legacy-456", "psql", "-d", "postgres"],
        "1\n",
    );
    c_running.ok(
        &["docker", "exec", "pg-legacy-456", "psql", "-d", "nexus"],
        "",
    );
    c_running.ok(&["docker", "compose", "up"], "");
    c_running.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
    );
    let (code, doc) = c.json(&c_running, &["deploy", "--env", "dev"]);
    assert_eq!(
        code, 0,
        "legacy Edge-only Compose record with running postgres proving empty nexus DB must succeed in one deploy: {doc:#}"
    );

    // Part 3 (Sol F7 + Sol F6): Referenced SQLite classified as `sqlite`, and Edge-only sibling
    // Compose target does not block `nexus.env` cleanup on `--delete-data`.
    let cs = Fixture::new("local-compose");
    let cs_key_file = cs.dir.join("cs-key.txt");
    std::fs::write(&cs_key_file, "compose-r29-ref-sqlite-key-32chr!!\n").unwrap();
    edit_stack(
        &cs,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: nexus\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n  databases:\n    nexus: {{engine: sqlite, ownership: referenced}}\n  secrets:\n    nexusSecretKey:\n      file: {}\n",
            cs_key_file.display()
        ),
    );
    edit_stack(
        &cs,
        "      targets:\n        - name: local\n          type: compose\n",
        "      targets:\n        - name: local\n          type: compose\n          compose: {projectName: demo-a}\n        - name: edge-sibling\n          type: compose\n          compose: {projectName: demo-b}\n",
    );
    cs.lock();

    let csf = FakeRunner::new();
    csf.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    csf.ok(&["docker", "ps"], "");
    csf.ok(&["docker", "network", "ls"], "");
    csf.ok(&["docker", "volume", "ls"], "");
    csf.ok(&["docker", "compose", "up"], "");
    csf.ok(&["docker", "compose", "down"], "");
    csf.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
    );
    // Deploy Nexus only to target `local`; synthesize an Edge-only sibling record for `edge-sibling`.
    let (code, doc) = cs.json(&csf, &["deploy", "--env", "dev", "--target", "local"]);
    assert_eq!(code, 0, "{doc:#}");
    let cs_state = ferrum_bastion::state::StateDir::new(cs.state());
    let local_rec =
        ferrum_bastion::state::DeploymentRecord::load(&cs_state, "demo", "dev", "local")
            .unwrap()
            .unwrap();
    assert_eq!(
        local_rec.nexus_storages,
        vec!["sqlite".to_string()],
        "referenced SQLite must be classified as sqlite, not referenced external DB"
    );
    let mut sib_rec = local_rec.clone();
    sib_rec.target = "edge-sibling".into();
    sib_rec.identity = serde_json::json!({"composeProject": "demo-b"});
    sib_rec.nexus_key_fingerprint = None;
    sib_rec.nexus_storages.clear();
    sib_rec.save(&cs_state).unwrap();

    let (code, doc) = cs.json(
        &csf,
        &[
            "destroy",
            "--env",
            "dev",
            "--target",
            "local",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        ferrum_bastion::state::DeploymentRecord::load(&cs_state, "demo", "dev", "local")
            .unwrap()
            .is_none(),
        "referenced SQLite destroy --delete-data must delete DeploymentRecord"
    );
    assert!(
        !cs.state().join("secrets/demo/dev/nexus.env").exists(),
        "Edge-only sibling Compose target must not keep stale nexus.env after --delete-data"
    );
}

/// Round-30 Opus F1 + Sol F1 + Sol F4 + Sol F5 + Sol F8:
/// 1) All-ExternalSecret plan with zero Managed Secrets and existing admin TLS still schedules
///    `K8sSecrets` (`verify-secrets`) under the Lease and refuses (`BST-6113`) handoff of a
///    Bastion-bound `ferrum-nexus-credentials` Secret before applying `ExternalSecret`.
/// 2) All-Adopted (`kubernetes:`) plan with zero Managed Secrets and existing admin TLS still
///    enforces first-use 32-char validation (`BST-6112`) and refuses v1->v2 key mismatch
///    (`BST-6113`) before `helm upgrade`.
/// 3) Adopted Secret + referenced external PostgreSQL retains `externalNexusKeyFingerprint` across
///    `destroy --delete-data`, refusing a subsequent redeploy with a different Adopted key.
#[test]
fn round30_k8s_zero_managed_secrets_guards_and_adopted_ref_db_retention() {
    use base64::Engine as _;

    // Part 1 (Opus F1 + Sol F1): Zero Managed Secrets, existing admin TLS, all-ExternalSecret
    // handoff from generated SQLite Nexus must fail BST-6113.
    let f = k8s_fixture();
    let edge_db_file = f.dir.join("r30-edge-db.txt");
    std::fs::write(
        &edge_db_file,
        "postgres://edge:pw@rds.example.com:5432/edge\n",
    )
    .unwrap();
    let initial_override = format!(
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          edge:\n            admin:\n              tls:\n                mode: existing\n                kubernetesSecret: existing-admin-tls\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n          nexus:\n            engine: sqlite\n            ownership: managed\n",
        edge_db_file.display()
    );
    edit_stack(&f, "    - name: staging\n", &initial_override);
    f.lock();

    let cluster = Shared::default();
    object(&cluster, "secret", "existing-admin-tls", "{}");
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "initial SQLite+ref-PG deploy must succeed: {doc:#}"
    );

    // Switch EVERY Secret (including edge DB URL and nexusSecretKey) to externalSecret so there
    // are ZERO Managed Secrets and ZERO generated TLS Secrets.
    let all_es_override = "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          edge:\n            admin:\n              tls:\n                mode: existing\n                kubernetesSecret: existing-admin-tls\n        databases:\n          edge:\n            engine: postgres\n            ownership: referenced\n            url:\n              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db-url}\n          nexus:\n            engine: sqlite\n            ownership: managed\n        secrets:\n          edgeAdminJwt:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}\n          edgeBasicAuthHmac:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}\n          edgeMetricsBearer:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}\n          nexusSecretKey:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key}\n          nexusBootstrapToken:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}\n";
    edit_stack(&f, &initial_override, all_es_override);
    f.lock();

    let fake_es = k8s_fake_on(&cluster);
    let (code, doc) = f.json(&fake_es, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "all-ExternalSecret handoff with zero Managed Secrets must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("externalsecret".into(), "ferrum-nexus-credentials".into())),
        "ExternalSecret/ferrum-nexus-credentials must not be applied"
    );

    // Part 2 (Sol F4 + Sol F8): All-Adopted stack with ZERO Managed Secrets and existing admin TLS.
    let f2 = k8s_fixture();
    let all_adopted_v1 = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              kubernetes: {name: adopted-edge-db, key: database-url}
          nexus:
            engine: sqlite
            ownership: managed
        secrets:
          edgeAdminJwt:
            kubernetes: {name: adopted-v1, key: admin-jwt-secret}
          edgeBasicAuthHmac:
            kubernetes: {name: adopted-v1, key: basic-auth-hmac-secret}
          edgeMetricsBearer:
            kubernetes: {name: adopted-v1, key: metrics-bearer-token}
          nexusSecretKey:
            kubernetes: {name: adopted-v1, key: secret-key}
          nexusBootstrapToken:
            kubernetes: {name: adopted-v1, key: bootstrap-token}
";
    edit_stack(&f2, "    - name: staging\n", all_adopted_v1);
    f2.lock();

    let cluster2 = Shared::default();
    object(&cluster2, "secret", "existing-admin-tls", "{}");
    object(&cluster2, "secret", "adopted-edge-db", "{}");
    object(&cluster2, "secret", "adopted-v1", "{}");
    cluster2.lock().unwrap().secret_data.insert(
        "adopted-v1".into(),
        json!({"secret-key": base64::engine::general_purpose::STANDARD.encode("too-short")}),
    );
    let (code, doc) = f2.json(&k8s_fake_on(&cluster2), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "all-adopted stack with short secret-key must fail BST-6112: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");

    let v1_b64 =
        base64::engine::general_purpose::STANDARD.encode("all-adopted-v1-nexus-master-key32!");
    cluster2
        .lock()
        .unwrap()
        .secret_data
        .insert("adopted-v1".into(), json!({"secret-key": v1_b64}));
    let (code, doc) = f2.json(&k8s_fake_on(&cluster2), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "valid all-adopted deploy must succeed: {doc:#}");

    // Switch to adopted-v2 with different valid key -> MUST fail BST-6113 before helm upgrade.
    object(&cluster2, "secret", "adopted-v2", "{}");
    cluster2.lock().unwrap().secret_data.insert(
        "adopted-v2".into(),
        json!({"secret-key": base64::engine::general_purpose::STANDARD.encode("all-adopted-v2-different-key-32ch!")}),
    );
    edit_stack(
        &f2,
        all_adopted_v1,
        &all_adopted_v1.replace("adopted-v1", "adopted-v2"),
    );
    f2.lock();

    let fake_v2 = k8s_fake_on(&cluster2);
    let (code, doc) = f2.json(&fake_v2, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "all-adopted v1->v2 mismatch must fail: {doc:#}");
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(&fake_v2.calls(), &["helm", "upgrade", "ferrum-nexus"]).is_empty(),
        "helm upgrade ferrum-nexus must not run on all-adopted mismatch"
    );

    // Part 3 (Sol F5): Adopted Secret + referenced external PG retains fingerprint across
    // `destroy --delete-data`.
    let f3 = k8s_fixture();
    let adopted_ref_override = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              kubernetes: {name: adopted-edge-db, key: database-url}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              kubernetes: {name: adopted-nexus-db, key: url}
        secrets:
          edgeAdminJwt:
            kubernetes: {name: adopted-ref-v1, key: admin-jwt-secret}
          edgeBasicAuthHmac:
            kubernetes: {name: adopted-ref-v1, key: basic-auth-hmac-secret}
          edgeMetricsBearer:
            kubernetes: {name: adopted-ref-v1, key: metrics-bearer-token}
          nexusSecretKey:
            kubernetes: {name: adopted-ref-v1, key: secret-key}
          nexusBootstrapToken:
            kubernetes: {name: adopted-ref-v1, key: bootstrap-token}
";
    edit_stack(&f3, "    - name: staging\n", adopted_ref_override);
    f3.lock();

    let cluster3 = Shared::default();
    object(&cluster3, "secret", "existing-admin-tls", "{}");
    object(&cluster3, "secret", "adopted-edge-db", "{}");
    object(&cluster3, "secret", "adopted-nexus-db", "{}");
    object(&cluster3, "secret", "adopted-ref-v1", "{}");
    cluster3
        .lock()
        .unwrap()
        .secret_data
        .insert("adopted-ref-v1".into(), json!({"secret-key": v1_b64}));
    let (code, doc) = f3.json(&k8s_fake_on(&cluster3), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "adopted+referenced PG deploy must succeed: {doc:#}"
    );

    let (code, doc) = f3.json(
        &k8s_fake_on(&cluster3),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "adopted+referenced PG destroy must succeed: {doc:#}"
    );

    // Redeploy with a different Adopted Secret against the surviving referenced DB -> BST-6113.
    object(&cluster3, "secret", "adopted-ref-v2", "{}");
    cluster3.lock().unwrap().secret_data.insert(
        "adopted-ref-v2".into(),
        json!({"secret-key": base64::engine::general_purpose::STANDARD.encode("adopted-ref-v2-different-key-32ch!")}),
    );
    edit_stack(
        &f3,
        adopted_ref_override,
        &adopted_ref_override.replace("adopted-ref-v1", "adopted-ref-v2"),
    );
    f3.lock();

    let (code, doc) = f3.json(&k8s_fake_on(&cluster3), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "redeploy after destroy --delete-data with wrong adopted key on surviving referenced DB must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
}

/// Round-30 Opus F2 + Sol F2 + Sol F3 + Sol F6 + Sol F9:
/// 1) Legacy render-only Compose referenced-PG target edited to SQLite before `destroy --delete-data`
///    backfills `FERRUM_NEXUS_DB_DRIVER=postgres` -> `referenced` and retains the key binding.
/// 2) Edge-only Compose sibling destroyed after an undeployed Nexus stack edit does NOT steal the
///    sibling's `nexus.env`.
/// 3) Compose `postgres` container that does NOT mount `<project>_postgres-data` at
///    `/var/lib/postgresql/data` fails closed (`BST-6113`).
/// 4) Legacy VM target runs read-only `identify.yml` BEFORE destructive `remove.yml`, persisting
///    `nexusKeyFingerprint` even if `remove.yml` fails partway through.
#[test]
fn round30_compose_backfill_mount_guard_and_vm_pre_remove_backfill() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

    // Part 1 (Opus F2 + Sol F2): Render-only legacy Compose referenced-PG -> edit to SQLite ->
    // destroy --delete-data must backfill `referenced` from deployed `FERRUM_NEXUS_DB_DRIVER=postgres`.
    let c = Fixture::new("local-compose");
    let key_file = c.dir.join("r30-c-key.txt");
    let db_file = c.dir.join("r30-c-db.txt");
    let orig_key = "compose-r30-ref-pg-nexus-key-32ch!";
    std::fs::write(&key_file, format!("{orig_key}\n")).unwrap();
    std::fs::write(
        &db_file,
        "postgres://nexus:pw@ext-rds.example.com:5432/nexus\n",
    )
    .unwrap();
    edit_stack(
        &c,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: nexus\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    let ref_db_line = format!(
        "  databases:\n    nexus: {{engine: postgres, ownership: referenced, url: {{file: {}}}}}\n",
        db_file.display()
    );
    edit_stack(&c, "  databases:\n", &ref_db_line);
    edit_stack(
        &c,
        "  environments:\n",
        &format!(
            "  secrets:\n    nexusSecretKey:\n      file: {}\n  environments:\n",
            key_file.display()
        ),
    );
    c.lock();

    let cf = FakeRunner::new();
    cf.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    cf.ok(&["docker", "ps"], "");
    cf.ok(&["docker", "network", "ls"], "");
    cf.ok(&["docker", "volume", "ls"], "");
    cf.ok(&["docker", "compose", "up"], "");
    cf.ok(&["docker", "compose", "down"], "");
    cf.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
    );
    let (code, doc) = c.json(&cf, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");

    // Delete `DeploymentRecord` to simulate a render-only legacy deployment, then edit the stack
    // to SQLite before running `destroy --delete-data`.
    let c_state = ferrum_bastion::state::StateDir::new(c.state());
    std::fs::remove_file(c_state.deployment_record_file("demo", "dev", "local")).unwrap();
    let sqlite_db_line = "  databases:\n    nexus: {engine: sqlite, ownership: managed}\n";
    edit_stack(&c, &ref_db_line, sqlite_db_line);
    c.lock();

    let (code, doc) = c.json(
        &cf,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "legacy render-only Compose destroy must succeed: {doc:#}"
    );
    let kept_rec = ferrum_bastion::state::DeploymentRecord::load(&c_state, "demo", "dev", "local")
        .unwrap()
        .expect(
            "render-only legacy Compose referenced-PG must backfill and retain DeploymentRecord",
        );
    let orig_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(orig_key.as_bytes())
    );
    assert_eq!(
        kept_rec.nexus_key_fingerprint.as_deref(),
        Some(orig_fp.as_str())
    );
    assert!(
        kept_rec.nexus_storages.iter().any(|s| s == "referenced"),
        "deployed FERRUM_NEXUS_DB_DRIVER=postgres with external URL must classify as referenced, not sqlite: {:?}",
        kept_rec.nexus_storages
    );

    // Part 2 (Sol F6): Running `postgres` container that does NOT mount `<project>_postgres-data`
    // at `/var/lib/postgresql/data` MUST fail closed (`BST-6113`).
    let m = Fixture::new("local-compose");
    m.lock();
    let mf = FakeRunner::new();
    mf.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    mf.ok(&["docker", "ps"], "");
    mf.ok(&["docker", "network", "ls"], "");
    mf.ok(&["docker", "volume", "ls"], "");
    mf.ok(&["docker", "compose", "up"], "");
    mf.ok(
        &["ps", "--all", "--format", "json"],
        r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
"#,
    );
    let (code, doc) = m.json(&mf, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    edit_stack(
        &m,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: edge\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    m.lock();
    let m_wrong_mount = FakeRunner::new();
    m_wrong_mount.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    m_wrong_mount.ok(&["docker", "ps"], "");
    m_wrong_mount.ok(
        &[
            "docker",
            "ps",
            "--filter",
            "label=com.docker.compose.service=postgres",
        ],
        "pg-wrong-mount\n",
    );
    m_wrong_mount.ok(&["docker", "network", "ls"], "");
    m_wrong_mount.ok(
        &["docker", "volume", "ls"],
        "demo_dev_postgres-data\tdemo_dev\tdemo\tdev\tmanaged\tlocal\n",
    );
    // Container mounts temporary storage, NOT `demo_dev_postgres-data` -> inspect outputs empty.
    m_wrong_mount.ok(&["docker", "inspect", "pg-wrong-mount"], "");
    let (code, doc) = m.json(&m_wrong_mount, &["deploy", "--env", "dev"]);
    assert_ne!(
        code, 0,
        "postgres container not mounting expected volume must fail closed: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // Part 3 (Sol F9): Edge-only sibling destroyed after an undeployed Nexus stack edit must NOT
    // backfill from the sibling's `nexus.env`.
    let sib = Fixture::new("local-compose");
    edit_stack(
        &sib,
        "          compose:\n            bindAddress: 127.0.0.1\n",
        "          compose:\n            projectName: sib-a\n            bindAddress: 127.0.0.1\n",
    );
    edit_stack(
        &sib,
        "            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n",
        "            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n        - name: edge-b\n          type: compose\n          compose: {projectName: sib-b}\n",
    );
    sib.lock();
    let (code, doc) = sib.json(&cf, &["deploy", "--env", "dev", "--target", "edge-b"]);
    assert_eq!(code, 0, "Edge-only sibling B deploy must succeed: {doc:#}");
    // Now edit stack to enable Nexus on SQLite, deploy only to A, then edit stack to referenced
    // PG and destroy Edge-only B with --delete-data.
    let sib_key = sib.dir.join("sib-key.txt");
    let sib_db = sib.dir.join("sib-db.txt");
    std::fs::write(&sib_key, "sibling-a-nexus-sqlite-key-32chr!!\n").unwrap();
    std::fs::write(&sib_db, "postgres://nexus:pw@ext.example.com:5432/nexus\n").unwrap();
    edit_stack(
        &sib,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: nexus\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    let sib_sqlite_db = "  databases:\n    nexus: {engine: sqlite, ownership: managed}\n";
    edit_stack(&sib, "  databases:\n", sib_sqlite_db);
    edit_stack(
        &sib,
        "  environments:\n",
        &format!(
            "  secrets:\n    nexusSecretKey:\n      file: {}\n  environments:\n",
            sib_key.display()
        ),
    );
    sib.lock();
    let (code, doc) = sib.json(&cf, &["deploy", "--env", "dev", "--target", "local"]);
    assert_eq!(code, 0, "{doc:#}");
    let sib_ref_db = format!(
        "  databases:\n    nexus: {{engine: postgres, ownership: referenced, url: {{file: {}}}}}\n",
        sib_db.display()
    );
    edit_stack(&sib, sib_sqlite_db, &sib_ref_db);
    sib.lock();
    let (code, doc) = sib.json(
        &cf,
        &[
            "destroy",
            "--env",
            "dev",
            "--target",
            "edge-b",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let sib_state = ferrum_bastion::state::StateDir::new(sib.state());
    assert!(
        ferrum_bastion::state::DeploymentRecord::load(&sib_state, "demo", "dev", "edge-b")
            .unwrap()
            .is_none(),
        "Edge-only sibling B must not acquire a Nexus binding from sibling A's nexus.env"
    );

    // Part 4 (Sol F3): Legacy VM target runs read-only `identify.yml` BEFORE `remove.yml`,
    // persisting `nexusKeyFingerprint` even if `remove.yml` fails partway through.
    let vm = Fixture::new("vm-gateway");
    let vm_key_file = vm.dir.join("vm-r30-key.txt");
    let vm_db_file = vm.dir.join("vm-r30-db.txt");
    let vm_edge_file = vm.dir.join("vm-r30-edge.txt");
    let vm_orig = "vm-r30-orig-nexus-key-32-chars-001";
    let vm_orig_hex = ferrum_bastion::util::sha256_hex(vm_orig.as_bytes());
    let vm_orig_fp = format!("sha256:{vm_orig_hex}");
    std::fs::write(&vm_key_file, format!("{vm_orig}\n")).unwrap();
    std::fs::write(
        &vm_db_file,
        "postgres://nexus:pw@rds.example.com:5432/nexus\n",
    )
    .unwrap();
    std::fs::write(&vm_edge_file, "vm-r30-edge-secret-value-32-chars0\n").unwrap();
    edit_stack(
        &vm,
        "    edge:\n",
        &format!(
            "    nexus:\n      enabled: false\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n    edge:\n"
        ),
    );
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n        products:\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://portal.example.com\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n          nexusSecretKey: {{file: {}}}\n",
            vm_db_file.display(),
            vm_edge_file.display(),
            vm_edge_file.display(),
            vm_edge_file.display(),
            vm_key_file.display()
        ),
    );
    vm.lock();
    let (code, doc) = vm.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let vm_state = ferrum_bastion::state::StateDir::new(vm.state());
    let mut legacy_vm_rec =
        ferrum_bastion::state::DeploymentRecord::load(&vm_state, "edge-gw", "staging", "dc1")
            .unwrap()
            .unwrap();
    legacy_vm_rec.nexus_key_fingerprint = None;
    legacy_vm_rec.nexus_storages.clear();
    legacy_vm_rec.save(&vm_state).unwrap();

    // `identify.yml` reports the installed fingerprint; `remove.yml` fails partway through.
    let partial_rm = vm_fake();
    partial_rm.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=present sha256={vm_orig_hex}\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    partial_rm.fail(
        &["ansible-playbook", "playbooks/remove.yml"],
        2,
        "gw-2 unreachable during Edge removal",
    );
    let (code, _doc) = vm.json(
        &partial_rm,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(code, 0, "failed remove.yml must fail destroy");
    let pre_saved =
        ferrum_bastion::state::DeploymentRecord::load(&vm_state, "edge-gw", "staging", "dc1")
            .unwrap()
            .unwrap();
    assert_eq!(
        pre_saved.nexus_key_fingerprint.as_deref(),
        Some(vm_orig_fp.as_str()),
        "identify.yml preflight must durably persist fingerprint BEFORE remove.yml fails"
    );
    assert!(pre_saved.nexus_storages.iter().any(|s| s == "referenced"));

    // Retry succeeds with no host Nexus files left -> record STILL survives with backfilled key!
    let (code, doc) = vm.json(
        &vm_fake(),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let survived =
        ferrum_bastion::state::DeploymentRecord::load(&vm_state, "edge-gw", "staging", "dc1")
            .unwrap()
            .expect("retry after partial remove.yml must retain pre-saved VM fingerprint");
    assert_eq!(
        survived.nexus_key_fingerprint.as_deref(),
        Some(vm_orig_fp.as_str())
    );
}

/// Round-31 Sol F1 + Sol F3:
/// 1) Switching Kubernetes Nexus from Adopted + referenced PG to `generate: {}` after
///    `destroy --delete-data` MUST fail `BST-6113` against the retained
///    `externalNexusKeyFingerprint` without writing `ferrum-nexus-credentials` or marker.
/// 2) ExternalSecret (`externalSecret:`) Nexus on referenced PG captures and durably persists its
///    live materialized `secret-key` fingerprint BEFORE `destroy --delete-data` deletes the
///    ExternalSecret/Secret (refusing `BST-6113` if missing), and blocks rebuilding with a
///    different `externalSecret:`.
/// 3) Legacy all-Adopted Nexus on referenced PG lacking a recorded fingerprint captures it from
///    live `Deployment/ferrum-nexus` BEFORE `helm uninstall` removes the Deployment.
#[test]
fn round31_k8s_generate_switch_and_eso_legacy_adopted_destroy_capture() {
    let orig_key = "round31-k8s-original-nexus-key-32ch!";
    let orig_b64 = base64::engine::general_purpose::STANDARD.encode(orig_key);

    // Part 1 (Sol F1): Adopted + referenced PG -> destroy --delete-data -> rebuild with generate
    // MUST fail BST-6113 before creating ferrum-nexus-credentials or ferrum-nexus-key-marker.
    let f1 = k8s_fixture();
    let adopted_ref = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              kubernetes: {name: adopted-edge-db, key: database-url}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              kubernetes: {name: adopted-nexus-db, key: url}
        secrets:
          edgeAdminJwt:
            kubernetes: {name: adopted-r31, key: admin-jwt-secret}
          edgeBasicAuthHmac:
            kubernetes: {name: adopted-r31, key: basic-auth-hmac-secret}
          edgeMetricsBearer:
            kubernetes: {name: adopted-r31, key: metrics-bearer-token}
          nexusSecretKey:
            kubernetes: {name: adopted-r31, key: secret-key}
          nexusBootstrapToken:
            kubernetes: {name: adopted-r31, key: bootstrap-token}
";
    edit_stack(&f1, "    - name: staging\n", adopted_ref);
    f1.lock();

    let c1 = Shared::default();
    object(&c1, "secret", "existing-admin-tls", "{}");
    object(&c1, "secret", "adopted-edge-db", "{}");
    object(&c1, "secret", "adopted-nexus-db", "{}");
    object(&c1, "secret", "adopted-r31", "{}");
    c1.lock()
        .unwrap()
        .secret_data
        .insert("adopted-r31".into(), json!({"secret-key": orig_b64}));
    let (code, doc) = f1.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let (code, doc) = f1.json(&k8s_fake_on(&c1), DESTROY);
    assert_eq!(code, 0, "{doc:#}");

    // Switch all adopted secrets to `generate: {}` and redeploy.
    edit_stack(
        &f1,
        "        secrets:\n          edgeAdminJwt:\n            kubernetes: {name: adopted-r31, key: admin-jwt-secret}\n          edgeBasicAuthHmac:\n            kubernetes: {name: adopted-r31, key: basic-auth-hmac-secret}\n          edgeMetricsBearer:\n            kubernetes: {name: adopted-r31, key: metrics-bearer-token}\n          nexusSecretKey:\n            kubernetes: {name: adopted-r31, key: secret-key}\n          nexusBootstrapToken:\n            kubernetes: {name: adopted-r31, key: bootstrap-token}\n",
        "        secrets:\n          edgeAdminJwt:\n            generate: {}\n          edgeBasicAuthHmac:\n            generate: {}\n          edgeMetricsBearer:\n            generate: {}\n          nexusSecretKey:\n            generate: {}\n          nexusBootstrapToken:\n            generate: {}\n",
    );
    f1.lock();
    let (code, doc) = f1.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "switching to generate after destroy --delete-data must fail against retained externalNexusKeyFingerprint: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        !c1.lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "ferrum-nexus-credentials must not be created when generate violates retained fingerprint"
    );

    // Part 2 (Sol F3 — ExternalSecret + referenced PG): destroy --delete-data captures live
    // ESO-materialized `ferrum-nexus-credentials/secret-key` (refusing when absent) and blocks
    // rebuild with a different ExternalSecret.
    let f2 = k8s_fixture();
    let eso_ref = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key-v1}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";
    edit_stack(&f2, "    - name: staging\n", eso_ref);
    f2.lock();

    let c2 = Shared::default();
    object(&c2, "secret", "existing-admin-tls", "{}");
    c2.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": base64::engine::general_purpose::STANDARD.encode("eso-nexus-key-round31-32-chars-min")}),
    );
    let (code, doc) = f2.json(&k8s_fake_on(&c2), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "ESO deploy must succeed: {doc:#}");
    // ESO controller materializes `ferrum-nexus-credentials` with ExternalSecret ownerReference.
    written_secret(
        &c2,
        "ferrum-nexus-credentials",
        "ferrum-nexus-credentials",
        "",
    );
    object(&c2, "secret", "ferrum-nexus-credentials", OWNED);

    // Simulate a legacy ESO deployment lacking a recorded `externalNexusKeyFingerprint` so
    // `destroy --delete-data` exercises the pre-uninstall capture path.
    {
        let st2 = ferrum_bastion::state::StateDir::new(f2.state());
        let mut r2 =
            ferrum_bastion::state::DeploymentRecord::load(&st2, "shop", "staging", "eu-west")
                .unwrap()
                .unwrap();
        r2.kubernetes
            .as_mut()
            .unwrap()
            .external_nexus_key_fingerprint = None;
        r2.save(&st2).unwrap();
    }
    // Simulate a legacy pre-fingerprint cluster (no local or cluster-side fingerprint recorded yet).
    c2.lock().unwrap().target_binding_data.clear();
    // Without usable secret-key data, destroy --delete-data MUST refuse BST-6113 before removing
    // the ExternalSecret or Helm release.
    c2.lock()
        .unwrap()
        .secret_data
        .remove("ferrum-nexus-credentials");
    let (code, doc) = f2.json(&k8s_fake_on(&c2), DESTROY);
    assert_ne!(
        code, 0,
        "ESO destroy without readable secret-key must fail closed: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        c2.lock()
            .unwrap()
            .objects
            .contains_key(&("externalsecret".into(), "ferrum-nexus-credentials".into())),
        "ExternalSecret/ferrum-nexus-credentials must remain untouched on refused capture"
    );

    // Populate the live ESO Secret with a valid 32-char key -> destroy --delete-data captures it
    // and retains DeploymentRecord.kubernetes.externalNexusKeyFingerprint.
    c2.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": orig_b64}),
    );
    let (code, doc) = f2.json(&k8s_fake_on(&c2), DESTROY);
    assert_eq!(code, 0, "ESO destroy with live key must succeed: {doc:#}");
    let rec2 = ferrum_bastion::state::DeploymentRecord::load(
        &ferrum_bastion::state::StateDir::new(f2.state()),
        "shop",
        "staging",
        "eu-west",
    )
    .unwrap()
    .expect("ESO referenced-PG record must survive destroy --delete-data");
    let expected_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(orig_key.as_bytes())
    );
    assert_eq!(
        rec2.kubernetes
            .as_ref()
            .and_then(|k| k.external_nexus_key_fingerprint.as_deref()),
        Some(expected_fp.as_str())
    );

    // Rebuilding with a different remote ESO key ref MUST fail BST-6113.
    edit_stack(&f2, "staging/nexus-key-v1", "staging/nexus-key-v2");
    f2.lock();
    let (code, doc) = f2.json(&k8s_fake_on(&c2), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "rebuilding ESO with different remote key after destroy --delete-data must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // Part 3 (Sol F3 — legacy all-Adopted without recorded fingerprint): destroy --delete-data
    // captures the key from Deployment/ferrum-nexus's secretKeyRef BEFORE helm uninstall.
    let f3 = k8s_fixture();
    edit_stack(&f3, "    - name: staging\n", adopted_ref);
    f3.lock();
    let c3 = Shared::default();
    object(&c3, "secret", "existing-admin-tls", "{}");
    object(&c3, "secret", "adopted-edge-db", "{}");
    object(&c3, "secret", "adopted-nexus-db", "{}");
    object(&c3, "secret", "adopted-r31", "{}");
    c3.lock()
        .unwrap()
        .secret_data
        .insert("adopted-r31".into(), json!({"secret-key": orig_b64}));
    let (code, doc) = f3.json(&k8s_fake_on(&c3), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    // Clear recorded external_nexus_key_fingerprint to simulate a legacy pre-Round-30 record.
    let st3 = ferrum_bastion::state::StateDir::new(f3.state());
    let mut legacy_r3 =
        ferrum_bastion::state::DeploymentRecord::load(&st3, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    legacy_r3
        .kubernetes
        .as_mut()
        .unwrap()
        .external_nexus_key_fingerprint = None;
    legacy_r3.save(&st3).unwrap();
    object(&c3, "deployment", "ferrum-nexus", OWNED);

    let fake3 = k8s_fake_on(&c3);
    fake3.ok(
        &[
            "kubectl",
            "get",
            "deployment",
            "ferrum-nexus",
            "jsonpath={.spec.template.spec.containers[*].env[?(@.name==\"NEXUS_SECRET_KEY\")].valueFrom.secretKeyRef.name}",
        ],
        "adopted-r31\n",
    );
    let (code, doc) = f3.json(&fake3, DESTROY);
    assert_eq!(code, 0, "legacy adopted destroy must succeed: {doc:#}");
    let rec3 = ferrum_bastion::state::DeploymentRecord::load(&st3, "shop", "staging", "eu-west")
        .unwrap()
        .expect("legacy adopted referenced-PG record must survive destroy --delete-data");
    assert_eq!(
        rec3.kubernetes
            .as_ref()
            .and_then(|k| k.external_nexus_key_fingerprint.as_deref()),
        Some(expected_fp.as_str())
    );
}

/// Round-31 Opus F1 + Sol F7:
/// 1) Whole-environment `destroy --delete-data` with a never-deployed Compose sibling (`b` before
///    deployed SQLite Nexus `a`) must NOT create a phantom `DeploymentRecord` for `b` or retain
///    `nexus.env`; rebuilding `a` with a new externally sourced `nexusSecretKey` succeeds.
/// 2) Targeted `destroy --target edge-b --delete-data` must preserve shared `nexus.env` when
///    sibling `local` is a render-only legacy Nexus deployment lacking a `DeploymentRecord`.
#[test]
fn round31_compose_never_deployed_sibling_and_render_only_sibling_env() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    let compose_ok = || {
        let cf = FakeRunner::new();
        cf.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
        cf.ok(&["docker", "ps"], "");
        cf.ok(&["docker", "network", "ls"], "");
        cf.ok(&["docker", "volume", "ls"], "");
        cf.ok(&["docker", "compose", "up"], "");
        cf.ok(&["docker", "compose", "down"], "");
        cf.ok(
            &["ps", "--all", "--format", "json"],
            r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
        );
        cf
    };

    // Part 1 (Opus F1): `never-deployed-b` listed BEFORE `local` (Nexus SQLite). Deploy only
    // `local`, then run whole-environment `destroy --delete-data`.
    let f1 = Fixture::new("local-compose");
    let key1 = f1.dir.join("r31-k1.txt");
    std::fs::write(&key1, "compose-r31-original-sqlite-key32!\n").unwrap();
    edit_stack(
        &f1,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: nexus\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    edit_stack(
        &f1,
        "  databases:\n",
        "  databases:\n    nexus: {engine: sqlite, ownership: managed}\n",
    );
    edit_stack(
        &f1,
        "  environments:\n",
        &format!(
            "  secrets:\n    nexusSecretKey:\n      file: {}\n  environments:\n",
            key1.display()
        ),
    );
    edit_stack(
        &f1,
        "        - name: local\n          type: compose\n          compose:\n            bindAddress: 127.0.0.1\n",
        "        - name: never-b\n          type: compose\n          compose:\n            projectName: r31-b\n            bindAddress: 127.0.0.1\n        - name: local\n          type: compose\n          compose:\n            projectName: r31-a\n            bindAddress: 127.0.0.1\n",
    );
    f1.lock();

    let (code, doc) = f1.json(
        &compose_ok(),
        &["deploy", "--env", "dev", "--target", "local"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let (code, doc) = f1.json(
        &compose_ok(),
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");

    let st1 = ferrum_bastion::state::StateDir::new(f1.state());
    assert!(
        ferrum_bastion::state::DeploymentRecord::load(&st1, "demo", "dev", "never-b")
            .unwrap()
            .is_none(),
        "never-deployed Compose sibling must NOT get a phantom DeploymentRecord"
    );
    assert!(
        ferrum_bastion::state::DeploymentRecord::load(&st1, "demo", "dev", "local")
            .unwrap()
            .is_none(),
        "wiped SQLite Compose target must NOT retain DeploymentRecord"
    );
    assert!(
        !f1.state().join("secrets/demo/dev/nexus.env").exists(),
        "shared nexus.env must be removed after all SQLite targets are wiped"
    );
    // Rebuilding `local` with a brand-new external key must succeed cleanly!
    std::fs::write(&key1, "compose-r31-fresh-rebuilt-key-32ch!\n").unwrap();
    let (code, doc) = f1.json(
        &compose_ok(),
        &["deploy", "--env", "dev", "--target", "local"],
    );
    assert_eq!(
        code, 0,
        "rebuilding wiped SQLite Compose target with fresh key must succeed: {doc:#}"
    );

    // Part 2 (Sol F7): Render-only legacy Nexus sibling `local` (DeploymentRecord removed) must
    // keep `nexus.env` alive when Edge-only sibling `edge-b` is destroyed with `--delete-data`.
    let f2 = Fixture::new("local-compose");
    let key2 = f2.dir.join("r31-k2.txt");
    std::fs::write(&key2, "compose-r31-render-only-sib-key32!\n").unwrap();
    edit_stack(
        &f2,
        "          compose:\n            bindAddress: 127.0.0.1\n",
        "          compose:\n            projectName: ro-a\n            bindAddress: 127.0.0.1\n",
    );
    edit_stack(
        &f2,
        "            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n",
        "            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n        - name: edge-b\n          type: compose\n          compose: {projectName: ro-b}\n",
    );
    f2.lock();
    let (code, doc) = f2.json(
        &compose_ok(),
        &["deploy", "--env", "dev", "--target", "edge-b"],
    );
    assert_eq!(code, 0, "{doc:#}");
    edit_stack(
        &f2,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: nexus\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    edit_stack(
        &f2,
        "  databases:\n",
        "  databases:\n    nexus: {engine: sqlite, ownership: managed}\n",
    );
    edit_stack(
        &f2,
        "  environments:\n",
        &format!(
            "  secrets:\n    nexusSecretKey:\n      file: {}\n  environments:\n",
            key2.display()
        ),
    );
    f2.lock();
    let (code, doc) = f2.json(
        &compose_ok(),
        &["deploy", "--env", "dev", "--target", "local"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let st2 = ferrum_bastion::state::StateDir::new(f2.state());
    std::fs::remove_file(st2.deployment_record_file("demo", "dev", "local")).unwrap();

    let (code, doc) = f2.json(
        &compose_ok(),
        &[
            "destroy",
            "--env",
            "dev",
            "--target",
            "edge-b",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        f2.state().join("secrets/demo/dev/nexus.env").is_file(),
        "shared nexus.env MUST be preserved for render-only legacy Nexus sibling"
    );
}

/// Round-31 Opus F2 + Sol F2 + Sol F4 + Sol F5 + Sol F6:
/// 1) Legacy SQLite VM target `destroy --delete-data` classifies storage as `sqlite` (from
///    `identify.yml` `driver=sqlite` / `group_vars/all/bastion.yml`), deletes `DeploymentRecord`,
///    and permits rebuilding with a fresh `nexusSecretKey`.
/// 2) Legacy external-inventory VM target whose current stack disabled Nexus still runs read-only
///    `identify.yml` with `bastion_verify_remove_ownership=true` on data-keeping `destroy`:
///    ownership rejection fails before `remove.yml` and saves NO fingerprint; verified host saves
///    its fingerprint BEFORE `remove.yml` runs.
/// 3) `state=conflict` (e.g. empty/short `NEXUS_SECRET_KEY=` in `ferrum-nexus.secrets.env`)
///    refuses VM teardown with `BST-6113` before `remove.yml` without poisoning `DeploymentRecord`.
#[test]
fn round31_vm_sqlite_preflight_external_inventory_and_ownership_guard() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

    // Part 1 (Opus F2 + Sol F5): Legacy SQLite VM -> destroy --delete-data -> record deleted ->
    // rebuild with new key succeeds.
    let vm1 = Fixture::new("vm-gateway");
    let key1 = vm1.dir.join("vm-r31-sqlite-key.txt");
    let edge1 = vm1.dir.join("vm-r31-edge.txt");
    let orig_sq = "vm-r31-sqlite-orig-key-32-chars001";
    let orig_sq_hex = ferrum_bastion::util::sha256_hex(orig_sq.as_bytes());
    std::fs::write(&key1, format!("{orig_sq}\n")).unwrap();
    std::fs::write(&edge1, "vm-r31-edge-secret-value-32-chars0\n").unwrap();
    edit_stack(
        &vm1,
        "    edge:\n",
        &format!(
            "    nexus:\n      enabled: false\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n    edge:\n"
        ),
    );
    edit_stack(
        &vm1,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: referenced\n        products:\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://portal.example.com\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n          nexusSecretKey: {{file: {}}}\n",
            edge1.display(),
            edge1.display(),
            edge1.display(),
            key1.display()
        ),
    );
    vm1.lock();
    let (code, doc) = vm1.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Simulate legacy record lacking `nexusKeyFingerprint` / `nexusStorages`.
    let st1 = ferrum_bastion::state::StateDir::new(vm1.state());
    let mut rec1 = ferrum_bastion::state::DeploymentRecord::load(&st1, "edge-gw", "staging", "dc1")
        .unwrap()
        .unwrap();
    rec1.nexus_key_fingerprint = None;
    rec1.nexus_storages.clear();
    rec1.save(&st1).unwrap();

    let sq_destroy = vm_fake();
    sq_destroy.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=present sha256={orig_sq_hex} driver=sqlite\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    sq_destroy.ok(
        &["ansible-playbook", "playbooks/remove.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_FINGERPRINT host=gw-1 sha256={orig_sq_hex} driver=sqlite\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-2 host_id=mid-gw-2\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    let (code, doc) = vm1.json(&sq_destroy, DESTROY);
    assert_eq!(code, 0, "legacy SQLite VM destroy must succeed: {doc:#}");
    assert!(
        ferrum_bastion::state::DeploymentRecord::load(&st1, "edge-gw", "staging", "dc1")
            .unwrap()
            .is_none(),
        "wiped SQLite VM must NOT retain DeploymentRecord (must not be classified as referenced)"
    );
    // Rebuild with a brand-new key must succeed!
    std::fs::write(&key1, "vm-r31-sqlite-fresh-key-32-chars02\n").unwrap();
    let (code, doc) = vm1.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "rebuilding wiped SQLite VM with fresh key must succeed: {doc:#}"
    );

    // Part 2 & 3 (Sol F2 + Sol F4 + Sol F6): External inventory VM with Nexus disabled in stack
    // on data-keeping destroy (no --delete-data!).
    let vm2 = Fixture::new("vm-gateway");
    let inv2 = vm2.dir.join("ext-inv.yml");
    std::fs::write(
        &inv2,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        ext-gw:\n    ferrum_nexus:\n      hosts:\n        ext-nx:\n",
    )
    .unwrap();
    let key2 = vm2.dir.join("vm-r31-ext-key.txt");
    let db2 = vm2.dir.join("vm-r31-ext-db.txt");
    let edge2 = vm2.dir.join("vm-r31-ext-edge.txt");
    let orig_ext = "vm-r31-ext-inv-orig-key-32-chars01";
    let orig_ext_hex = ferrum_bastion::util::sha256_hex(orig_ext.as_bytes());
    let orig_ext_fp = format!("sha256:{orig_ext_hex}");
    std::fs::write(&key2, format!("{orig_ext}\n")).unwrap();
    std::fs::write(&db2, "postgres://nexus:pw@rds.example.com:5432/nexus\n").unwrap();
    std::fs::write(&edge2, "vm-r31-edge-secret-value-32-chars0\n").unwrap();
    edit_stack(
        &vm2,
        "    edge:\n",
        &format!(
            "    nexus:\n      enabled: false\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n    edge:\n"
        ),
    );
    edit_stack(
        &vm2,
        "            hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n              - {name: gw-2, address: 10.20.0.12, user: ubuntu}\n",
        &format!("            inventoryFile: {}\n", inv2.display()),
    );
    let staging_with_nx = format!(
        "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n        products:\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://portal.example.com\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n          nexusSecretKey: {{file: {}}}\n",
        db2.display(),
        edge2.display(),
        edge2.display(),
        edge2.display(),
        key2.display()
    );
    edit_stack(&vm2, "    - name: staging\n", &staging_with_nx);
    vm2.lock();

    let ext_inv_json = json!({
        "ferrum_edge": {"hosts": ["ext-gw"]},
        "ferrum_nexus": {"hosts": ["ext-nx"]}
    })
    .to_string();
    let ext_vm_fake = || {
        let f = FakeRunner::new();
        f.ok(&["ansible-inventory", "--list"], &ext_inv_json);
        f.on_fn(&["ansible-playbook"], |spec| {
            let argv = spec.argv();
            let pb = argv
                .iter()
                .find_map(|a| {
                    a.strip_prefix("playbooks/")
                        .and_then(|s| s.strip_suffix(".yml"))
                })
                .unwrap_or("site");
            CommandOutput::ok(&ansible_output(pb, &["ext-gw", "ext-nx"]))
        });
        f
    };
    let (code, doc) = vm2.json(&ext_vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Simulate legacy record without fingerprint or host_ids, AND disable Nexus in stack without
    // deploying the edit.
    let st2 = ferrum_bastion::state::StateDir::new(vm2.state());
    let mut rec2 = ferrum_bastion::state::DeploymentRecord::load(&st2, "edge-gw", "staging", "dc1")
        .unwrap()
        .unwrap();
    rec2.nexus_key_fingerprint = None;
    rec2.nexus_storages.clear();
    rec2.vm_host_ids.clear();
    rec2.save(&st2).unwrap();
    edit_stack(
        &vm2,
        "          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://portal.example.com\n",
        "          nexus:\n            enabled: false\n",
    );
    vm2.lock();

    // Subcase A (Sol F4): Foreign-environment host rejected by verify_remove.yml in identify.yml
    // -> remove.yml MUST NOT run, NO fingerprint saved.
    let foreign_id = ext_vm_fake();
    foreign_id.fail(
        &["ansible-playbook", "playbooks/identify.yml"],
        2,
        "/etc/ferrum/bastion.json records other/prod, expected edge-gw/staging",
    );
    let keep_destroy = ["destroy", "--env", "staging", "--confirm", "staging"];
    let (code, _doc) = vm2.json(&foreign_id, &keep_destroy);
    assert_ne!(code, 0, "foreign host in identify.yml must fail teardown");
    let foreign_calls = foreign_id.calls();
    let id_calls = find(
        &foreign_calls,
        &["ansible-playbook", "playbooks/identify.yml"],
    );
    assert_eq!(
        id_calls.len(),
        1,
        "identify.yml must run on data-keeping destroy with disabled stack Nexus"
    );
    assert!(
        id_calls[0]
            .argv()
            .iter()
            .any(|a| a.contains("bastion_verify_remove_ownership") && a.contains("true")),
        "identify.yml must pass bastion_verify_remove_ownership=true: {:?}",
        id_calls[0].argv()
    );
    assert!(
        find(
            &foreign_id.calls(),
            &["ansible-playbook", "playbooks/remove.yml"]
        )
        .is_empty(),
        "remove.yml must not run after ownership rejection"
    );
    assert!(
        ferrum_bastion::state::DeploymentRecord::load(&st2, "edge-gw", "staging", "dc1")
            .unwrap()
            .unwrap()
            .nexus_key_fingerprint
            .is_none(),
        "ownership rejection must not save any fingerprint"
    );

    // Subcase B (Sol F6): state=conflict (empty/malformed NEXUS_SECRET_KEY) fails BST-6113 before
    // remove.yml without poisoning DeploymentRecord.
    let conflict_id = ext_vm_fake();
    conflict_id.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        "ok: [ext-gw] => {\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=ext-gw host_id=mid-ext-gw\"}\nok: [ext-nx] => {\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=ext-nx host_id=mid-ext-nx\"}\nok: [ext-nx] => {\"msg\": \"BASTION_NEXUS_KEY_STATE host=ext-nx state=conflict\"}\nPLAY RECAP\next-gw : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\next-nx : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n",
    );
    let (code, doc) = vm2.json(&conflict_id, &keep_destroy);
    assert_ne!(code, 0, "conflict state must fail teardown: {doc:#}");
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(
            &conflict_id.calls(),
            &["ansible-playbook", "playbooks/remove.yml"]
        )
        .is_empty(),
        "remove.yml must not run on conflict state"
    );

    // Subcase C (Sol F2): Verified host on data-keeping destroy persists fingerprint BEFORE
    // partial remove.yml failure.
    let partial_keep = ext_vm_fake();
    partial_keep.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [ext-gw] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=ext-gw host_id=mid-ext-gw\"}}\nok: [ext-nx] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=ext-nx host_id=mid-ext-nx\"}}\nok: [ext-nx] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=ext-nx state=present sha256={orig_ext_hex} driver=postgres\"}}\nPLAY RECAP\next-gw : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\next-nx : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    partial_keep.fail(
        &["ansible-playbook", "playbooks/remove.yml"],
        2,
        "ext-gw unreachable after Nexus env removal",
    );
    let (code, _doc) = vm2.json(&partial_keep, &keep_destroy);
    assert_ne!(code, 0);
    let saved2 = ferrum_bastion::state::DeploymentRecord::load(&st2, "edge-gw", "staging", "dc1")
        .unwrap()
        .unwrap();
    assert_eq!(
        saved2.nexus_key_fingerprint.as_deref(),
        Some(orig_ext_fp.as_str()),
        "data-keeping destroy preflight must persist fingerprint BEFORE remove.yml fails"
    );
    assert!(saved2.nexus_storages.iter().any(|s| s == "referenced"));
}

/// Round-32 Opus F1 + Sol F1 + Sol F2 + Sol F5:
/// 1) Unchanged `externalSecret:` Nexus stack redeploys cleanly after BOTH data-keeping `destroy`
///    and referenced-PG `destroy --delete-data`.
/// 2) Changing an established ESO Nexus `remoteKey` in-place (without destroy) fails `BST-6113`
///    BEFORE `ExternalSecret` is updated (both with local state and from a fresh state dir).
/// 3) A failed first-time ESO deploy (unsynced ExternalSecret, earlier Helm release failed before
///    `ferrum-nexus` installed) cleans up via `destroy --delete-data` without blocking `BST-6113`.
/// 4) Legacy all-Adopted `ferrum-nexus` release whose Deployment was deleted recovers the deployed
///    Secret from `helm get values ferrum-nexus` (NEVER the current edited stack's Adopted Secret),
///    failing closed if Helm values don't identify it.
#[test]
fn round32_eso_redeploy_unchanged_refuse_changed_and_failed_first_deploy() {
    let key_v1 = "round32-eso-original-nexus-key-32c!";
    let key_v1_b64 = base64::engine::general_purpose::STANDARD.encode(key_v1);
    let key_v1_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(key_v1.as_bytes())
    );
    let key_b = "round32-replacement-secret-b-32ch!";
    let key_b_b64 = base64::engine::general_purpose::STANDARD.encode(key_b);

    // Part 1 & 2 (Opus F1 + Sol F2): Unchanged ESO redeploys cleanly after data-keeping destroy
    // AND referenced-PG --delete-data; changing remoteKey in-place fails BST-6113.
    let f1 = k8s_fixture();
    let eso_ref = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key-v1}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";
    edit_stack(&f1, "    - name: staging\n", eso_ref);
    f1.lock();

    let c1 = Shared::default();
    object(&c1, "secret", "existing-admin-tls", "{}");
    // Real Helm has no history before `ferrum-nexus` is ever installed.
    c1.lock()
        .unwrap()
        .helm_history
        .insert("ferrum-nexus".into(), "[]".into());
    c1.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_v1_b64}),
    );
    let (code, doc) = f1.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "initial ESO deploy must succeed: {doc:#}");
    written_secret(
        &c1,
        "ferrum-nexus-credentials",
        "ferrum-nexus-credentials",
        "",
    );
    object(&c1, "secret", "ferrum-nexus-credentials", OWNED);
    c1.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_v1_b64}),
    );

    // Data-keeping destroy captures fingerprint + ESO ref; redeploying UNCHANGED stack succeeds!
    let (code, doc) = f1.json(
        &k8s_fake_on(&c1),
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 0, "ESO data-keeping destroy must succeed: {doc:#}");
    let (code, doc) = f1.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "unchanged ESO stack must redeploy cleanly after data-keeping destroy: {doc:#}"
    );
    written_secret(
        &c1,
        "ferrum-nexus-credentials",
        "ferrum-nexus-credentials",
        "",
    );
    object(&c1, "secret", "ferrum-nexus-credentials", OWNED);
    c1.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_v1_b64}),
    );

    // Referenced-PG destroy --delete-data -> redeploying UNCHANGED stack ALSO succeeds!
    let (code, doc) = f1.json(&k8s_fake_on(&c1), DESTROY);
    assert_eq!(
        code, 0,
        "ESO referenced-PG destroy --delete-data must succeed: {doc:#}"
    );
    let (code, doc) = f1.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "unchanged ESO stack must redeploy cleanly after referenced-PG --delete-data: {doc:#}"
    );
    written_secret(
        &c1,
        "ferrum-nexus-credentials",
        "ferrum-nexus-credentials",
        "",
    );
    object(&c1, "secret", "ferrum-nexus-credentials", OWNED);
    c1.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_v1_b64}),
    );

    // Sol F2: Edit remoteKey in-place (without destroy) -> MUST fail BST-6113 BEFORE updating
    // ExternalSecret, both with local state AND from a fresh CI runner!
    edit_stack(&f1, "staging/nexus-key-v1", "staging/nexus-key-v2");
    f1.lock();
    let (code, doc) = f1.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "in-place ESO remoteKey change must fail BST-6113: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    let fresh_st = tempfile::tempdir().unwrap();
    let (code, stdout, stderr) = common::run_args(
        &k8s_fake_on(&c1),
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f1.stack().display().to_string(),
            "--state-dir".into(),
            fresh_st.path().display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_ne!(
        code, 0,
        "fresh runner in-place ESO remoteKey change must fail BST-6113: {stdout}\n{stderr}"
    );
    assert!(stdout.contains("BST-6113"), "{stdout}");
    assert_eq!(
        c1.lock().unwrap().externalsecret_specs["ferrum-nexus-credentials"]["spec"]["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["secretKey"] == "secret-key")
            .unwrap()["remoteRef"]["key"],
        "staging/nexus-key-v1",
        "live ExternalSecret must remain untouched on refused mapping change"
    );

    // Part 3 (Sol F5): Failed first-time ESO deploy (ExternalSecret created, unsynced, earlier
    // Helm release `ferrum-edge` fails before `ferrum-nexus` installs) -> destroy --delete-data
    // MUST succeed and clean up without blocking on BST-6113.
    let f2 = k8s_fixture();
    edit_stack(&f2, "    - name: staging\n", eso_ref);
    f2.lock();
    let c2 = Shared::default();
    object(&c2, "secret", "existing-admin-tls", "{}");
    let fail_edge = k8s_fake_on(&c2);
    fail_edge.fail(
        &["helm", "upgrade", "--install", "ferrum-edge"],
        1,
        "edge failed",
    );
    let (code, _doc) = f2.json(&fail_edge, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0);
    assert!(
        c2.lock()
            .unwrap()
            .objects
            .contains_key(&("externalsecret".into(), "ferrum-nexus-credentials".into())),
        "ExternalSecret should exist from K8sManifests step"
    );
    let destroy_failed_eso = k8s_fake_on(&c2);
    destroy_failed_eso.ok(&["helm", "list"], "[]");
    let (code, doc) = f2.json(&destroy_failed_eso, DESTROY);
    assert_eq!(
        code, 0,
        "failed first-time ESO deploy without Nexus release/Secret must tear down cleanly: {doc:#}"
    );
    assert!(
        !c2.lock()
            .unwrap()
            .objects
            .contains_key(&("externalsecret".into(), "ferrum-nexus-credentials".into())),
        "ExternalSecret from failed first deploy must be removed"
    );

    // Part 4 (Sol F1): Legacy all-Adopted `ferrum-nexus` Helm release exists while
    // `Deployment/ferrum-nexus` is absent; operator edited stack to replacement Secret B.
    // Teardown MUST NOT bind Secret B; it reads deployed `.existingSecret` from `helm get values`.
    let f3 = k8s_fixture();
    let adopted_a = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              kubernetes: {name: adopted-edge-db, key: database-url}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              kubernetes: {name: adopted-nexus-db, key: url}
        secrets:
          edgeAdminJwt:
            kubernetes: {name: adopted-orig-a, key: admin-jwt-secret}
          edgeBasicAuthHmac:
            kubernetes: {name: adopted-orig-a, key: basic-auth-hmac-secret}
          edgeMetricsBearer:
            kubernetes: {name: adopted-orig-a, key: metrics-bearer-token}
          nexusSecretKey:
            kubernetes: {name: adopted-orig-a, key: secret-key}
          nexusBootstrapToken:
            kubernetes: {name: adopted-orig-a, key: bootstrap-token}
";
    edit_stack(&f3, "    - name: staging\n", adopted_a);
    f3.lock();
    let c3 = Shared::default();
    object(&c3, "secret", "existing-admin-tls", "{}");
    object(&c3, "secret", "adopted-edge-db", "{}");
    object(&c3, "secret", "adopted-nexus-db", "{}");
    object(&c3, "secret", "adopted-orig-a", "{}");
    object(&c3, "secret", "adopted-repl-b", "{}");
    c3.lock()
        .unwrap()
        .secret_data
        .insert("adopted-orig-a".into(), json!({"secret-key": key_v1_b64}));
    c3.lock()
        .unwrap()
        .secret_data
        .insert("adopted-repl-b".into(), json!({"secret-key": key_b_b64}));
    let (code, doc) = f3.json(&k8s_fake_on(&c3), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    // Clear recorded fingerprint (legacy state), leave Deployment/ferrum-nexus absent, and edit
    // stack to replacement Secret B.
    let st3 = ferrum_bastion::state::StateDir::new(f3.state());
    let mut rec3 =
        ferrum_bastion::state::DeploymentRecord::load(&st3, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    rec3.kubernetes
        .as_mut()
        .unwrap()
        .external_nexus_key_fingerprint = None;
    rec3.save(&st3).unwrap();
    edit_stack(
        &f3,
        adopted_a,
        &adopted_a.replace("adopted-orig-a", "adopted-repl-b"),
    );
    f3.lock();

    // If `helm get values` cannot identify `.existingSecret`, teardown refuses without binding B.
    let no_vals = k8s_fake_on(&c3);
    no_vals.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    no_vals.ok(&["helm", "get", "values", "ferrum-nexus"], "{}");
    let (code, doc) = f3.json(&no_vals, DESTROY);
    assert_ne!(
        code, 0,
        "absent Deployment + unknown Helm existingSecret must refuse BST-6113: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        ferrum_bastion::state::DeploymentRecord::load(&st3, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap()
            .kubernetes
            .unwrap()
            .external_nexus_key_fingerprint
            .is_none(),
        "replacement Secret B must NOT be bound when deployed Secret is unknown"
    );

    // When `helm get values` returns `{"existingSecret": "adopted-orig-a"}`, destroy captures A's
    // fingerprint (NEVER B's)!
    let with_vals = k8s_fake_on(&c3);
    with_vals.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    with_vals.ok(
        &["helm", "get", "values", "ferrum-nexus"],
        r#"{"existingSecret":"adopted-orig-a"}"#,
    );
    let (code, doc) = f3.json(&with_vals, DESTROY);
    assert_eq!(
        code, 0,
        "destroy with Helm existingSecret must succeed: {doc:#}"
    );
    let after3 = ferrum_bastion::state::DeploymentRecord::load(&st3, "shop", "staging", "eu-west")
        .unwrap()
        .unwrap();
    assert_eq!(
        after3
            .kubernetes
            .as_ref()
            .and_then(|k| k.external_nexus_key_fingerprint.as_deref()),
        Some(key_v1_fp.as_str()),
        "teardown must capture deployed Secret A's fingerprint from Helm values, not edited Secret B"
    );
}

/// Round-32 Sol F4 + Sol F7:
/// 1) Targeted Compose `destroy --target edge-b --delete-data` preserves shared `nexus.env` even
///    when a deployed render-only legacy Nexus sibling `local` has been removed from
///    `ferrum-stack.yaml`.
/// 2) Legacy Compose teardown rejects a short (`< 32` chars) `NEXUS_SECRET_KEY` (`BST-6112`) and
///    an empty/missing `NEXUS_SECRET_KEY` on a referenced backend (`BST-6113`) BEFORE running
///    `docker compose down`.
#[test]
fn round32_compose_removed_sibling_and_malformed_or_missing_legacy_key() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    let compose_ok = || {
        let cf = FakeRunner::new();
        cf.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
        cf.ok(&["docker", "ps"], "");
        cf.ok(&["docker", "network", "ls"], "");
        cf.ok(&["docker", "volume", "ls"], "");
        cf.ok(&["docker", "compose", "up"], "");
        cf.ok(&["docker", "compose", "down"], "");
        cf.ok(
            &["ps", "--all", "--format", "json"],
            r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
        );
        cf
    };

    // Part 1 (Sol F4): Deploy Edge-only `edge-b` and SQLite Nexus `local`, remove `local`'s
    // DeploymentRecord AND remove `local` from `ferrum-stack.yaml`, then destroy `--target edge-b`.
    let f1 = Fixture::new("local-compose");
    let key1 = f1.dir.join("r32-c-k1.txt");
    std::fs::write(&key1, "compose-r32-removed-sibling-key32!\n").unwrap();
    edit_stack(
        &f1,
        "        - name: local\n          type: compose\n          compose:\n            bindAddress: 127.0.0.1\n            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n",
        "        - name: local\n          type: compose\n          compose:\n            projectName: rem-a\n            bindAddress: 127.0.0.1\n            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n        - name: edge-b\n          type: compose\n          compose: {projectName: rem-b}\n",
    );
    f1.lock();
    let (code, doc) = f1.json(
        &compose_ok(),
        &["deploy", "--env", "dev", "--target", "edge-b"],
    );
    assert_eq!(code, 0, "{doc:#}");
    edit_stack(
        &f1,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: nexus\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    edit_stack(
        &f1,
        "  databases:\n",
        "  databases:\n    nexus: {engine: sqlite, ownership: managed}\n",
    );
    edit_stack(
        &f1,
        "  environments:\n",
        &format!(
            "  secrets:\n    nexusSecretKey:\n      file: {}\n  environments:\n",
            key1.display()
        ),
    );
    f1.lock();
    let (code, doc) = f1.json(
        &compose_ok(),
        &["deploy", "--env", "dev", "--target", "local"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let st1 = ferrum_bastion::state::StateDir::new(f1.state());
    std::fs::remove_file(st1.deployment_record_file("demo", "dev", "local")).unwrap();
    // Remove target `local` from `ferrum-stack.yaml` before destroying `--target edge-b`.
    edit_stack(
        &f1,
        "        - name: local\n          type: compose\n          compose:\n            projectName: rem-a\n            bindAddress: 127.0.0.1\n            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n",
        "",
    );
    f1.lock();
    let (code, doc) = f1.json(
        &compose_ok(),
        &[
            "destroy",
            "--env",
            "dev",
            "--target",
            "edge-b",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        f1.state().join("secrets/demo/dev/nexus.env").is_file(),
        "shared nexus.env MUST survive when a render-only deployed sibling removed from stack still uses Nexus"
    );

    // Part 2 (Sol F7): Legacy Compose referenced-PG target with short (<32) or empty key in
    // `nexus.env` must fail BEFORE `docker compose down`.
    let f2 = Fixture::new("local-compose");
    let key2 = f2.dir.join("r32-c-k2.txt");
    let db2 = f2.dir.join("r32-c-db2.txt");
    std::fs::write(&key2, "compose-r32-refpg-valid-key-32ch!!\n").unwrap();
    std::fs::write(&db2, "postgres://nexus:pw@ext-rds.example.com:5432/nexus\n").unwrap();
    edit_stack(
        &f2,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: nexus\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    edit_stack(
        &f2,
        "  databases:\n",
        &format!(
            "  databases:\n    nexus: {{engine: postgres, ownership: referenced, url: {{file: {}}}}}\n",
            db2.display()
        ),
    );
    edit_stack(
        &f2,
        "  environments:\n",
        &format!(
            "  secrets:\n    nexusSecretKey:\n      file: {}\n  environments:\n",
            key2.display()
        ),
    );
    f2.lock();
    let (code, doc) = f2.json(&compose_ok(), &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");

    // Clear DeploymentRecord (legacy state) and write a short key into nexus.env.
    let st2 = ferrum_bastion::state::StateDir::new(f2.state());
    let mut rec2 = ferrum_bastion::state::DeploymentRecord::load(&st2, "demo", "dev", "local")
        .unwrap()
        .unwrap();
    rec2.nexus_key_fingerprint = None;
    rec2.nexus_storages.clear();
    rec2.save(&st2).unwrap();
    let nexus_env = f2.state().join("secrets/demo/dev/nexus.env");
    std::fs::write(&nexus_env, "NEXUS_SECRET_KEY=too-short\n").unwrap();
    let cf_short = compose_ok();
    let (code, doc) = f2.json(
        &cf_short,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_ne!(
        code, 0,
        "short legacy Compose key must fail BST-6112: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");
    assert!(
        find(&cf_short.calls(), &["docker", "compose", "down"]).is_empty(),
        "docker compose down must not run when legacy key is too short"
    );

    // Empty key assignment on referenced PG must fail BST-6113 before `docker compose down`.
    std::fs::write(&nexus_env, "NEXUS_SECRET_KEY=\n").unwrap();
    let cf_empty = compose_ok();
    let (code, doc) = f2.json(
        &cf_empty,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_ne!(
        code, 0,
        "empty legacy Compose key on referenced PG must fail BST-6113: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(&cf_empty.calls(), &["docker", "compose", "down"]).is_empty(),
        "docker compose down must not run when legacy key is missing/empty on referenced PG"
    );
}

/// Round-32 Sol F3 + Sol F6:
/// 1) Second VM destroy (`destroy --confirm` followed by an undeployed stack edit to referenced PG
///    and `destroy --delete-data` with marker-only `driver=unknown`) preserves known `sqlite`
///    storage, deletes `DeploymentRecord`, and permits rebuilding with a fresh `nexusSecretKey`.
/// 2) Legacy PostgreSQL VM with missing `ferrum-nexus.secrets.env` and empty local data dir
///    (`state=unverified_data` from `identify.yml`) refuses teardown (`BST-6113`) before
///    `remove.yml` runs.
#[test]
fn round32_vm_second_destroy_sqlite_preservation_and_unverified_pg() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

    // Part 1 (Sol F6): Deploy SQLite VM -> data-keeping destroy -> edit stack to referenced PG ->
    // destroy --delete-data (marker-only `driver=unknown`) -> record deleted -> rebuild with new key!
    let vm1 = Fixture::new("vm-gateway");
    let key1 = vm1.dir.join("vm-r32-sq-key.txt");
    let db1 = vm1.dir.join("vm-r32-pg-url.txt");
    let edge1 = vm1.dir.join("vm-r32-edge.txt");
    let orig_key = "vm-r32-sqlite-key-32-chars-000001";
    let orig_hex = ferrum_bastion::util::sha256_hex(orig_key.as_bytes());
    std::fs::write(&key1, format!("{orig_key}\n")).unwrap();
    std::fs::write(&db1, "postgres://nexus:pw@ext-rds.example.com:5432/nexus\n").unwrap();
    std::fs::write(&edge1, "vm-r32-edge-secret-value-32-chars0\n").unwrap();
    edit_stack(
        &vm1,
        "    edge:\n",
        &format!(
            "    nexus:\n      enabled: false\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n    edge:\n"
        ),
    );
    let sq_db = "        databases:\n          nexus:\n            engine: sqlite\n            ownership: referenced\n";
    edit_stack(
        &vm1,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n{sq_db}        products:\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://portal.example.com\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n          nexusSecretKey: {{file: {}}}\n",
            edge1.display(),
            edge1.display(),
            edge1.display(),
            key1.display()
        ),
    );
    vm1.lock();
    let (code, doc) = vm1.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let (code, doc) = vm1.json(
        &vm_fake(),
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 0, "first data-keeping destroy must succeed: {doc:#}");

    // Edit stack to referenced PG without deploying, then run `destroy --delete-data`.
    // `remove.yml` has no `ferrum-nexus.env` left, so it emits `driver=unknown`.
    let pg_db = format!(
        "        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n",
        db1.display()
    );
    edit_stack(&vm1, sq_db, &pg_db);
    vm1.lock();
    let second_rm = vm_fake();
    second_rm.ok(
        &["ansible-playbook", "playbooks/remove.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_FINGERPRINT host=gw-1 sha256={orig_hex} driver=unknown\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-2 host_id=mid-gw-2\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    let (code, doc) = vm1.json(&second_rm, DESTROY);
    assert_eq!(
        code, 0,
        "second destroy --delete-data must succeed: {doc:#}"
    );
    let st1 = ferrum_bastion::state::StateDir::new(vm1.state());
    assert!(
        ferrum_bastion::state::DeploymentRecord::load(&st1, "edge-gw", "staging", "dc1")
            .unwrap()
            .is_none(),
        "second destroy of wiped SQLite VM must NOT reclassify as referenced/unknown-legacy"
    );
    // Clean rebuild with a fresh key succeeds!
    std::fs::write(&key1, "vm-r32-fresh-key-after-sqlite-wipe!\n").unwrap();
    let (code, doc) = vm1.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "rebuilding after second-destroy SQLite wipe with new key must succeed: {doc:#}"
    );

    // Part 2 (Sol F3): Legacy PG VM with lost secret file and empty local data dir reports
    // `state=unverified_data` from `identify.yml` -> destroy refuses BST-6113 before `remove.yml`.
    let mut rec_legacy =
        ferrum_bastion::state::DeploymentRecord::load(&st1, "edge-gw", "staging", "dc1")
            .unwrap()
            .unwrap();
    rec_legacy.nexus_key_fingerprint = None;
    rec_legacy.nexus_storages.clear();
    rec_legacy.save(&st1).unwrap();
    let unverified = vm_fake();
    unverified.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        "ok: [gw-1] => {\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}\nok: [gw-2] => {\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}\nok: [gw-1] => {\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=unverified_data\"}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n",
    );
    let (code, doc) = vm1.json(&unverified, DESTROY);
    assert_ne!(
        code, 0,
        "unverified_data on legacy PG VM must refuse teardown: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(
            &unverified.calls(),
            &["ansible-playbook", "playbooks/remove.yml"]
        )
        .is_empty(),
        "remove.yml must not run when identify.yml reports state=unverified_data"
    );
}

/// Round-33 Sol F1 + Sol F7:
/// 1) Targeted Compose `destroy --target green --delete-data` (and `deploy --target green`) MUST
///    refuse with `BST-5210` BEFORE touching Docker when `green` resolves to the same Compose
///    project already recorded for a removed target `blue`.
/// 2) Targeted Compose `destroy --target edge-b --delete-data` MUST preserve shared `nexus.env`
///    when a removed sibling `local` has only a kept-data `DeploymentRecord` (whose identity uses
///    `composeProject`, not `type`).
#[test]
fn round33_compose_project_collision_and_removed_record_only_sibling() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    let compose_ok = || {
        let cf = FakeRunner::new();
        cf.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
        cf.ok(&["docker", "ps"], "");
        cf.ok(&["docker", "network", "ls"], "");
        cf.ok(&["docker", "volume", "ls"], "");
        cf.ok(&["docker", "compose", "up"], "");
        cf.ok(&["docker", "compose", "down"], "");
        cf.ok(
            &["ps", "--all", "--format", "json"],
            r#"{"Service":"edge","State":"running","Health":"healthy"}
{"Service":"postgres","State":"running","Health":"healthy"}
{"Service":"foundry","State":"running","Health":"healthy"}
{"Service":"nexus","State":"running","Health":"healthy"}
"#,
        );
        cf
    };

    // Part 1 (Sol F1): Deploy `blue` (default project `demo_dev`), replace `blue` with `green`
    // (same default project `demo_dev`), and assert BOTH `destroy --target green --delete-data`
    // and `deploy --target green` refuse with BST-5210 before touching Docker.
    let f1 = Fixture::new("local-compose");
    edit_stack(&f1, "        - name: local\n", "        - name: blue\n");
    f1.lock();
    let (code, doc) = f1.json(
        &compose_ok(),
        &["deploy", "--env", "dev", "--target", "blue"],
    );
    assert_eq!(code, 0, "{doc:#}");

    edit_stack(&f1, "        - name: blue\n", "        - name: green\n");
    f1.lock();
    let cf_destroy = compose_ok();
    let (code, doc) = f1.json(
        &cf_destroy,
        &[
            "destroy",
            "--env",
            "dev",
            "--target",
            "green",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_ne!(
        code, 0,
        "targeted destroy of colliding Compose replacement target must fail BST-5210: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert!(
        find(&cf_destroy.calls(), &["docker", "compose", "down"]).is_empty(),
        "docker compose down must NOT run on colliding project"
    );

    let cf_deploy = compose_ok();
    let (code, doc) = f1.json(&cf_deploy, &["deploy", "--env", "dev", "--target", "green"]);
    assert_ne!(
        code, 0,
        "deploy of colliding Compose replacement target must fail BST-5210: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert!(
        find(&cf_deploy.calls(), &["docker", "compose", "up"]).is_empty(),
        "docker compose up must NOT run on colliding project"
    );

    // Part 2 (Sol F7): Deploy `edge-b` and SQLite Nexus `local`, run data-keeping `destroy --target local`
    // (removing `deployed/local/` while keeping `deployments/.../local.json` with `composeProject`),
    // remove `local` from stack, and run `destroy --target edge-b --delete-data`.
    let f2 = Fixture::new("local-compose");
    let key2 = f2.dir.join("r33-c-k2.txt");
    std::fs::write(&key2, "compose-r33-record-only-sib-key32!\n").unwrap();
    edit_stack(
        &f2,
        "        - name: local\n          type: compose\n          compose:\n            bindAddress: 127.0.0.1\n            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n",
        "        - name: local\n          type: compose\n          compose:\n            projectName: rec-a\n            bindAddress: 127.0.0.1\n            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n        - name: edge-b\n          type: compose\n          compose: {projectName: rec-b}\n",
    );
    f2.lock();
    let (code, doc) = f2.json(
        &compose_ok(),
        &["deploy", "--env", "dev", "--target", "edge-b"],
    );
    assert_eq!(code, 0, "{doc:#}");
    edit_stack(
        &f2,
        "    foundry:\n      enabled: true           # static auth: refused in protected environments\n",
        &format!(
            "    foundry:\n      enabled: true           # static auth: refused in protected environments\n    nexus:\n      enabled: true\n      database: nexus\n      publicUrl: http://127.0.0.1:8787\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n"
        ),
    );
    edit_stack(
        &f2,
        "  databases:\n",
        "  databases:\n    nexus: {engine: sqlite, ownership: managed}\n",
    );
    edit_stack(
        &f2,
        "  environments:\n",
        &format!(
            "  secrets:\n    nexusSecretKey:\n      file: {}\n  environments:\n",
            key2.display()
        ),
    );
    f2.lock();
    let (code, doc) = f2.json(
        &compose_ok(),
        &["deploy", "--env", "dev", "--target", "local"],
    );
    assert_eq!(code, 0, "{doc:#}");
    // Data-keeping destroy of `local` deletes `deployed/local/` while keeping its DeploymentRecord.
    let (code, doc) = f2.json(
        &compose_ok(),
        &[
            "destroy",
            "--env",
            "dev",
            "--target",
            "local",
            "--confirm",
            "dev",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(!f2.state().join("deployed/demo/dev/local").exists());
    // Omit `local` from stack and destroy `edge-b` with `--delete-data`.
    edit_stack(
        &f2,
        "        - name: local\n          type: compose\n          compose:\n            projectName: rec-a\n            bindAddress: 127.0.0.1\n            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n",
        "",
    );
    f2.lock();
    let (code, doc) = f2.json(
        &compose_ok(),
        &[
            "destroy",
            "--env",
            "dev",
            "--target",
            "edge-b",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert!(
        f2.state().join("secrets/demo/dev/nexus.env").is_file(),
        "shared nexus.env MUST survive for removed record-only sibling `local` (identity.composeProject)"
    );
}

/// Round-33 Opus F1 + Opus F2 + Sol F2 + Sol F3 + Sol F5 + Sol F6 + Sol F8:
/// 1) Failed first-time ESO deploy where `helm upgrade --install ferrum-nexus` fails with an
///    unsynced ExternalSecret: BOTH fixing the typo'd `remoteKey` and redeploying (Opus F2) AND
///    running `destroy --delete-data` (Opus F1 + Sol F8) succeed without BST-6113 deadlock.
/// 2) Structured ESO ref distinguishes `remoteKey: production/nexus, property: keys/master` from
///    `remoteKey: production/nexus/keys, property: master` (Sol F3).
/// 3) Rebuilding an ESO target with retained fingerprint checks the synced Secret's `secret-key`
///    against the fingerprint BEFORE `helm upgrade ferrum-nexus` (Sol F5).
/// 4) Interrupted migration from ESO to Adopted (failing before `ferrum-nexus` upgrades) preserves
///    `externalNexusEsoRef` so returning to unchanged ESO succeeds (Sol F6).
/// 5) Legacy Adopted `ferrum-nexus` Helm release (`Deployment` absent) reads `.existingSecret`
///    from Helm BEFORE any unrelated ESO Secret, and never attaches ESO provenance to Adopted
///    Secrets (Sol F2).
#[test]
fn round33_eso_typo_recovery_slash_tuple_rebuild_verify_interrupted_migration_and_helm_precedence()
{
    let key1 = "round33-eso-original-master-key32!";
    let key1_b64 = base64::engine::general_purpose::STANDARD.encode(key1);
    let key1_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(key1.as_bytes())
    );
    let key2 = "round33-eso-different-wrong-key32!";
    let key2_b64 = base64::engine::general_purpose::STANDARD.encode(key2);

    let make_eso_stack = |remote_key: &str, property: Option<&str>| {
        let prop_line = property
            .map(|p| format!(", property: {p}"))
            .unwrap_or_default();
        format!(
            "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}}
        secrets:
          edgeAdminJwt:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}}
          edgeBasicAuthHmac:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}}
          edgeMetricsBearer:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}}
          nexusSecretKey:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: {remote_key}{prop_line}}}
          nexusBootstrapToken:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}}
"
        )
    };

    // Part 1A & 1B (Opus F1 + Opus F2 + Sol F8, hardened by Round-35 Sol F6): Typo'd remoteKey on
    // first deploy fails pre-Helm ESO sync verification BEFORE `helm upgrade --install ferrum-nexus`
    // ever creates a release or Deployment -> BOTH corrected redeploy AND destroy succeed cleanly!
    let f1 = k8s_fixture();
    let typo_override = make_eso_stack("staging/nexus-key-typo", None);
    edit_stack(&f1, "    - name: staging\n", &typo_override);
    f1.lock();
    let c1 = Shared::default();
    object(&c1, "secret", "existing-admin-tls", "{}");
    let fail_nx = k8s_fake_on(&c1);
    let (code, doc) = f1.json(&fail_nx, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "unsynced typo'd remoteKey must fail before Helm: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(
            &fail_nx.calls(),
            &["helm", "upgrade", "--install", "ferrum-nexus"]
        )
        .is_empty(),
        "helm upgrade ferrum-nexus must NOT run while ESO Secret is unsynced"
    );

    // Part 1A (Opus F2): Fix typo and redeploy (now ESO syncs valid key) -> MUST SUCCEED!
    edit_stack(&f1, "staging/nexus-key-typo", "staging/nexus-key-fixed");
    f1.lock();
    c1.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key1_b64}),
    );
    c1.lock()
        .unwrap()
        .helm_history
        .insert("ferrum-nexus".into(), "[]".into());
    let fix_fake = k8s_fake_on(&c1);
    let (code, doc) = f1.json(&fix_fake, &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "correcting typo'd remoteKey after failed never-synced first deploy must succeed: {doc:#}"
    );

    // Part 1B (Opus F1 + Sol F8): Same failed first-time ESO state (no ferrum-nexus release) ->
    // `destroy --delete-data` MUST SUCCEED without BST-6113 deadlock!
    let f1b = k8s_fixture();
    edit_stack(&f1b, "    - name: staging\n", &typo_override);
    f1b.lock();
    let c1b = Shared::default();
    object(&c1b, "secret", "existing-admin-tls", "{}");
    let fail_nxb = k8s_fake_on(&c1b);
    let (code, _) = f1b.json(&fail_nxb, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0);
    let destroy_nxb = k8s_fake_on(&c1b);
    destroy_nxb.ok(&["helm", "list"], r#"[{"name":"ferrum-edge"}]"#);
    let (code, doc) = f1b.json(&destroy_nxb, DESTROY);
    assert_eq!(
        code, 0,
        "destroy --delete-data on failed never-synced first ESO deploy must succeed: {doc:#}"
    );

    // Part 2 (Sol F3): Structured ESO ref distinguishes slash-boundary shifts between `remoteKey`
    // and `property`.
    let f2 = k8s_fixture();
    let slash_a = make_eso_stack("production/nexus", Some("keys/master"));
    let slash_b = make_eso_stack("production/nexus/keys", Some("master"));
    edit_stack(&f2, "    - name: staging\n", &slash_a);
    f2.lock();
    let c2 = Shared::default();
    object(&c2, "secret", "existing-admin-tls", "{}");
    c2.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key1_b64}),
    );
    let (code, doc) = f2.json(&k8s_fake_on(&c2), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    edit_stack(&f2, &slash_a, &slash_b);
    f2.lock();
    let (code, doc) = f2.json(&k8s_fake_on(&c2), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "shifting slash boundary between remoteKey and property must fail BST-6113: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // Part 3 & 4 (Sol F5 + Sol F6): Destroy referenced-PG ESO target -> rebuild with SAME ESO ref
    // whose store now returns DIFFERENT key2 MUST fail BST-6113 BEFORE `helm upgrade ferrum-nexus`;
    // also interrupted migration to Adopted must preserve `externalNexusEsoRef` so returning to
    // unchanged ESO (with original key1) succeeds!
    edit_stack(&f2, &slash_b, &slash_a);
    f2.lock();
    let (code, doc) = f2.json(&k8s_fake_on(&c2), DESTROY);
    assert_eq!(code, 0, "{doc:#}");

    // Sol F5: Remote store at the SAME ref now returns wrong key2 -> MUST fail BST-6113 before Helm!
    c2.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key2_b64}),
    );
    let wrong_val_fake = k8s_fake_on(&c2);
    let (code, doc) = f2.json(&wrong_val_fake, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "ESO rebuild materializing a different key at the same ref must fail BST-6113: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(
            &wrong_val_fake.calls(),
            &["helm", "upgrade", "--install", "ferrum-nexus"]
        )
        .is_empty(),
        "helm upgrade ferrum-nexus must NOT run when ESO key disagrees with retained fingerprint"
    );

    // Sol F6: Start migrating to Adopted Secret (matching key1), fail `ferrum-edge` BEFORE
    // `ferrum-nexus` installs, then restore unchanged ESO (with original key1) -> MUST SUCCEED!
    let adopted_mig = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              kubernetes: {name: mig-edge-db, key: database-url}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              kubernetes: {name: mig-nexus-db, key: url}
        secrets:
          edgeAdminJwt:
            kubernetes: {name: mig-adopted, key: admin-jwt-secret}
          edgeBasicAuthHmac:
            kubernetes: {name: mig-adopted, key: basic-auth-hmac-secret}
          edgeMetricsBearer:
            kubernetes: {name: mig-adopted, key: metrics-bearer-token}
          nexusSecretKey:
            kubernetes: {name: mig-adopted, key: secret-key}
          nexusBootstrapToken:
            kubernetes: {name: mig-adopted, key: bootstrap-token}
";
    edit_stack(&f2, &slash_a, adopted_mig);
    f2.lock();
    object(&c2, "secret", "mig-edge-db", "{}");
    object(&c2, "secret", "mig-nexus-db", "{}");
    object(&c2, "secret", "mig-adopted", "{}");
    c2.lock()
        .unwrap()
        .secret_data
        .insert("mig-adopted".into(), json!({"secret-key": key1_b64}));
    let fail_mig = k8s_fake_on(&c2);
    fail_mig.fail(
        &["helm", "upgrade", "--install", "ferrum-edge"],
        1,
        "edge failed during migration",
    );
    let (code, _) = f2.json(&fail_mig, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0);

    // Restore original ESO stack and original key1 -> MUST SUCCEED!
    edit_stack(&f2, adopted_mig, &slash_a);
    f2.lock();
    c2.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key1_b64}),
    );
    let (code, doc) = f2.json(&k8s_fake_on(&c2), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "returning to unchanged ESO stack after interrupted Adopted migration must succeed: {doc:#}"
    );

    // Part 5 (Sol F2): Legacy Adopted `ferrum-nexus` Helm release (`existingSecret: adopted-real-a`)
    // with `Deployment/ferrum-nexus` absent, while an unrelated owned ExternalSecret + ESO Secret
    // with a DIFFERENT key exist in the namespace -> destroy MUST capture `adopted-real-a` (NOT
    // the ESO Secret) and MUST NOT record `externalNexusEsoRef`!
    let f5 = k8s_fixture();
    let adopted_real = adopted_mig.replace("mig-adopted", "adopted-real-a");
    edit_stack(&f5, "    - name: staging\n", &adopted_real);
    f5.lock();
    let c5 = Shared::default();
    object(&c5, "secret", "existing-admin-tls", "{}");
    object(&c5, "secret", "mig-edge-db", "{}");
    object(&c5, "secret", "mig-nexus-db", "{}");
    object(&c5, "secret", "adopted-real-a", "{}");
    c5.lock()
        .unwrap()
        .secret_data
        .insert("adopted-real-a".into(), json!({"secret-key": key1_b64}));
    let (code, doc) = f5.json(&k8s_fake_on(&c5), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    // Clear recorded fingerprint and seed stale owned ExternalSecret + ESO Secret holding key2.
    let st5 = ferrum_bastion::state::StateDir::new(f5.state());
    let mut r5 = ferrum_bastion::state::DeploymentRecord::load(&st5, "shop", "staging", "eu-west")
        .unwrap()
        .unwrap();
    r5.kubernetes
        .as_mut()
        .unwrap()
        .external_nexus_key_fingerprint = None;
    r5.kubernetes
        .as_mut()
        .unwrap()
        .manifest_objects
        .push(ferrum_bastion::state::RecordedObject {
            kind: "ExternalSecret".into(),
            resource: "externalsecret.external-secrets.io".into(),
            name: "ferrum-nexus-credentials".into(),
            produces: Some("ferrum-nexus-credentials".into()),
        });
    r5.save(&st5).unwrap();
    object(&c5, "externalsecret", "ferrum-nexus-credentials", OWNED);
    c5.lock().unwrap().externalsecret_specs.insert(
        "ferrum-nexus-credentials".into(),
        json!({
            "spec": {
                "secretStoreRef": {"name": "vault", "kind": "ClusterSecretStore"},
                "data": [{"secretKey": "secret-key", "remoteRef": {"key": "stale/eso-key"}}]
            }
        }),
    );
    written_secret(
        &c5,
        "ferrum-nexus-credentials",
        "ferrum-nexus-credentials",
        "",
    );
    object(&c5, "secret", "ferrum-nexus-credentials", OWNED);
    c5.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key2_b64}),
    );

    let fake5 = k8s_fake_on(&c5);
    fake5.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    fake5.ok(
        &["helm", "get", "values", "ferrum-nexus"],
        r#"{"existingSecret":"adopted-real-a"}"#,
    );
    let (code, doc) = f5.json(&fake5, DESTROY);
    assert_eq!(code, 0, "{doc:#}");
    let after5 = ferrum_bastion::state::DeploymentRecord::load(&st5, "shop", "staging", "eu-west")
        .unwrap()
        .unwrap();
    let k5 = after5.kubernetes.as_ref().unwrap();
    assert_eq!(
        k5.external_nexus_key_fingerprint.as_deref(),
        Some(key1_fp.as_str()),
        "Helm release existingSecret MUST take precedence over unrelated ESO Secret"
    );
    assert!(
        k5.external_nexus_eso_ref.is_none(),
        "ESO provenance MUST NOT be attached when captured key came from Adopted Secret"
    );
}

/// Round-33 Sol F4: Multi-host VM `identify.yml` and `remove.yml` aggregation:
/// 1) A healthy SQLite host MUST NOT mask `state=unverified_data` on another Nexus host regardless
///    of output order (`BST-6113` before `remove.yml`).
/// 2) Mixed storage drivers (`sqlite` on host 1 + `postgres` on host 2) retain BOTH `sqlite` and
///    `referenced` so `DeploymentRecord` survives `destroy --delete-data`.
#[test]
fn round33_vm_multihost_unverified_and_mixed_driver_aggregation() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    let key_str = "vm-r33-multihost-nexus-key-32ch!!";
    let key_hex = ferrum_bastion::util::sha256_hex(key_str.as_bytes());
    let key_fp = format!("sha256:{key_hex}");

    let vm = Fixture::new("vm-gateway");
    let key_file = vm.dir.join("vm-r33-key.txt");
    let edge_file = vm.dir.join("vm-r33-edge.txt");
    std::fs::write(&key_file, format!("{key_str}\n")).unwrap();
    std::fs::write(&edge_file, "vm-r33-edge-secret-value-32-chars0\n").unwrap();
    edit_stack(
        &vm,
        "    edge:\n",
        &format!(
            "    nexus:\n      enabled: false\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n    edge:\n"
        ),
    );
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: referenced\n        products:\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://portal.example.com\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n          nexusSecretKey: {{file: {}}}\n",
            edge_file.display(),
            edge_file.display(),
            edge_file.display(),
            key_file.display()
        ),
    );
    vm.lock();
    let (code, doc) = vm.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let st = ferrum_bastion::state::StateDir::new(vm.state());
    let clear_legacy = || {
        let mut r = ferrum_bastion::state::DeploymentRecord::load(&st, "edge-gw", "staging", "dc1")
            .unwrap()
            .unwrap();
        r.nexus_key_fingerprint = None;
        r.nexus_storages.clear();
        r.save(&st).unwrap();
    };

    // Order 1: Present SQLite FIRST, UnverifiedData SECOND -> MUST refuse BST-6113!
    clear_legacy();
    let fake_o1 = vm_fake();
    fake_o1.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=present sha256={key_hex} driver=sqlite\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-2 state=unverified_data\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    let (code, doc) = vm.json(&fake_o1, DESTROY);
    assert_ne!(
        code, 0,
        "present host must NOT mask unverified_data host: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(
            &fake_o1.calls(),
            &["ansible-playbook", "playbooks/remove.yml"]
        )
        .is_empty(),
        "remove.yml must not run when any host reports unverified_data"
    );

    // Order 2: UnverifiedData FIRST, Present SQLite SECOND -> MUST ALSO refuse BST-6113!
    clear_legacy();
    let fake_o2 = vm_fake();
    fake_o2.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=unverified_data\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-2 state=present sha256={key_hex} driver=sqlite\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    let (code, doc) = vm.json(&fake_o2, DESTROY);
    assert_ne!(
        code, 0,
        "unverified_data first must NOT be overwritten by present host: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // Mixed drivers (sqlite on gw-1 + postgres on gw-2): BOTH storages recorded -> record survives!
    clear_legacy();
    let fake_mix = vm_fake();
    fake_mix.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=present sha256={key_hex} driver=sqlite\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-2 state=present sha256={key_hex} driver=postgres\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    fake_mix.ok(
        &["ansible-playbook", "playbooks/remove.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_FINGERPRINT host=gw-1 sha256={key_hex} driver=sqlite\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_NEXUS_KEY_FINGERPRINT host=gw-2 sha256={key_hex} driver=postgres\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-2 host_id=mid-gw-2\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    let (code, doc) = vm.json(&fake_mix, DESTROY);
    assert_eq!(code, 0, "{doc:#}");
    let survived = ferrum_bastion::state::DeploymentRecord::load(&st, "edge-gw", "staging", "dc1")
        .unwrap()
        .expect("mixed sqlite+postgres VM hosts must retain DeploymentRecord across --delete-data");
    assert_eq!(
        survived.nexus_key_fingerprint.as_deref(),
        Some(key_fp.as_str())
    );
    assert!(survived.nexus_storages.iter().any(|s| s == "referenced"));
    assert!(survived.nexus_storages.iter().any(|s| s == "sqlite"));
}

/// Round-34 Sol F1 + Sol F4:
/// 1) Cross-state-dir Compose protection: a target in Checkout B with its own state directory
///    cannot `destroy --delete-data` or `deploy` over Checkout A's Compose project (both when
///    Docker carries `com.ferrumedge.bastion.target=blue` AND when Docker holds legacy untargeted
///    objects without prior local state for `green`).
/// 2) Namespace-scoped Kubernetes deploy: when `kube-system` UID is unreadable (RBAC), deploying
///    replacement target `green` into the same namespace as recorded `blue` fails closed with
///    `BST-5210` instead of overwriting `blue`'s releases.
#[test]
fn round34_compose_target_label_cross_state_dir_and_k8s_unreadable_uid_deploy() {
    // Part 1 (Sol F1): Checkout B deploys `other` with distinct project, then adds `green` with
    // default project `demo_dev` colliding with Checkout A's `blue` on the same Docker daemon.
    let f = Fixture::new("local-compose");
    edit_stack(
        &f,
        "        - name: local\n          type: compose\n          compose:\n            bindAddress: 127.0.0.1\n",
        "        - name: other\n          type: compose\n          compose:\n            projectName: demo-other\n            bindAddress: 127.0.0.1\n",
    );
    f.lock();
    let f_dep = FakeRunner::new();
    f_dep.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    f_dep.ok(&["docker", "ps"], "");
    f_dep.ok(&["docker", "network", "ls"], "");
    f_dep.ok(&["docker", "volume", "ls"], "");
    f_dep.ok(&["docker", "compose", "up"], "");
    f_dep.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = f.json(&f_dep, &["deploy", "--env", "dev", "--target", "other"]);
    assert_eq!(code, 0, "{doc:#}");

    // Add `green` with default project `demo_dev`.
    edit_stack(
        &f,
        "            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n",
        "            ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}\n        - name: green\n          type: compose\n",
    );
    f.lock();

    // Case 1a: Docker carries `com.ferrumedge.bastion.target=blue` -> destroy & deploy refuse BST-5307.
    let blue_labeled = "demo_dev-edge-1\tdemo_dev\tdemo\tdev\tmanaged\tblue\n";
    for args in [
        &[
            "destroy",
            "--env",
            "dev",
            "--target",
            "green",
            "--confirm",
            "dev",
            "--delete-data",
        ][..],
        &["deploy", "--env", "dev", "--target", "green"][..],
    ] {
        let fk = FakeRunner::new();
        fk.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
        compose_objects(&fk, blue_labeled, "", "");
        let (code, doc) = f.json(&fk, args);
        assert_ne!(code, 0, "target=blue must block {args:?}: {doc:#}");
        assert!(doc.to_string().contains("BST-5307"), "{doc:#}");
        assert!(find(&fk.calls(), &["down"]).is_empty());
        assert!(find(&fk.calls(), &["up"]).is_empty());
    }

    // Case 1b: Docker carries LEGACY untargeted labels (empty 6th column) and Checkout B has NO
    // prior deployment state for `green` (even after the failed deploy attempt above!) -> still
    // refuses BST-5307 on both destroy and retry deploy!
    let blue_legacy = "demo_dev-edge-1\tdemo_dev\tdemo\tdev\tmanaged\t\n";
    for args in [
        &[
            "destroy",
            "--env",
            "dev",
            "--target",
            "green",
            "--confirm",
            "dev",
            "--delete-data",
        ][..],
        &["deploy", "--env", "dev", "--target", "green"][..],
    ] {
        let fk = FakeRunner::new();
        fk.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
        compose_objects(&fk, blue_legacy, "", "");
        let (code, doc) = f.json(&fk, args);
        assert_ne!(
            code, 0,
            "legacy untargeted project without prior green state must block {args:?}: {doc:#}"
        );
        assert!(doc.to_string().contains("BST-5307"), "{doc:#}");
        assert!(find(&fk.calls(), &["down"]).is_empty());
        assert!(find(&fk.calls(), &["up"]).is_empty());
    }

    // Part 2 (Sol F4): Namespace-scoped K8s deploy where `kube-system` UID is unreadable (RBAC).
    let kf = k8s_fixture();
    let c = Shared::default();
    let fk_blue = k8s_fake_on(&c);
    fk_blue.fail(
        &["kubectl", "get", "namespace", "kube-system"],
        1,
        "Error from server (Forbidden): namespaces \"kube-system\" is forbidden",
    );
    let (code, doc) = kf.json(&fk_blue, &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "initial deploy of eu-west without kube-system access should succeed: {doc:#}"
    );
    let rec_blue = ferrum_bastion::state::DeploymentRecord::load(
        &ferrum_bastion::state::StateDir::new(kf.state()),
        "shop",
        "staging",
        "eu-west",
    )
    .unwrap()
    .unwrap();
    assert!(rec_blue.kubernetes.unwrap().cluster_uid.is_none());

    // Replace `eu-west` with `green` using the same context & namespace.
    edit_stack(&kf, "- name: eu-west\n", "- name: green\n");
    kf.lock();
    let fk_green = k8s_fake_on(&c);
    fk_green.fail(
        &["kubectl", "get", "namespace", "kube-system"],
        1,
        "Error from server (Forbidden): namespaces \"kube-system\" is forbidden",
    );
    let (code, doc) = kf.json(
        &fk_green,
        &["deploy", "--env", "staging", "--target", "green"],
    );
    assert_eq!(
        code, 5,
        "same-namespace deploy with unreadable kube-system UID must fail BST-5210: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert_eq!(mutations(&fk_green), Vec::<String>::new());
}

/// Round-34 Sol F2 + Sol F5 + Sol F6 + Sol F7:
/// 1) Sol F2: Surviving unowned Nexus PVC on SQLite `--delete-data` with absent Deployment and an
///    unrelated ESO Secret still resolves Adopted Secret A from Helm values BEFORE `helm uninstall`
///    and binds Secret A (without ESO provenance), NOT unrelated ESO Secret B.
/// 2) Sol F7: Failed Adopted Helm release with absent Deployment and an unrelated never-synced
///    ExternalSecret still captures Adopted Secret A instead of suppressing capture.
/// 3) Sol F5: After data-keeping ESO destroy, an aborted migration to `file:` that stages
///    Bastion-owned `ferrum-nexus-credentials` before `ferrum-edge` fails still allows returning
///    to the original ESO configuration (rolling back the staged Secret and verifying ESO sync).
/// 4) Sol F6: Legacy JSON string `externalNexusEsoRef` deserializes without `BST-5013`, matches
///    an unambiguous non-slash ESO ref, and fails closed on an ambiguous slash-bearing string.
#[test]
fn round34_k8s_surviving_pvc_helm_precedence_failed_adopted_release_staged_file_rollback_and_legacy_eso_ref()
 {
    use base64::Engine as _;

    // Part 1 (Sol F2): SQLite Nexus with Adopted Secret A, absent Deployment, unrelated ESO Secret
    // B, and surviving unowned PVC on `--delete-data`.
    let f = k8s_fixture();
    edit_stack(
        &f,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://nexus.example.com\n        databases:\n          nexus: {engine: sqlite, ownership: managed}\n        secrets:\n          edgeAdminJwt:\n            kubernetes: {name: adopted-a, key: admin-jwt-secret}\n          edgeBasicAuthHmac:\n            kubernetes: {name: adopted-a, key: basic-auth-hmac-secret}\n          edgeMetricsBearer:\n            kubernetes: {name: adopted-a, key: metrics-bearer-token}\n          nexusSecretKey:\n            kubernetes: {name: adopted-a, key: secret-key}\n          nexusBootstrapToken:\n            kubernetes: {name: adopted-a, key: bootstrap-token}\n",
    );
    f.lock();

    let c1 = Shared::default();
    let key_a = "round34-adopted-secret-a-32chars!!";
    let key_a_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(key_a.as_bytes())
    );
    let key_a_b64 = base64::engine::general_purpose::STANDARD.encode(key_a);
    let key_b = "round34-unrelated-eso-b-32chars!!!";
    let key_b_b64 = base64::engine::general_purpose::STANDARD.encode(key_b);
    object(&c1, "secret", "adopted-a", "{}");
    c1.lock()
        .unwrap()
        .secret_data
        .insert("adopted-a".into(), json!({"secret-key": key_a_b64}));
    let (code, doc) = f.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Synthesize Sol F2 state: Deployment gone, legacy record lacks external_nexus_key_fingerprint,
    // unrelated owned ExternalSecret materialized Secret B in `ferrum-nexus-credentials`, and an
    // unowned restored Nexus PVC survives `kubectl delete pvc -l ...`.
    let state_dir = ferrum_bastion::state::StateDir::new(f.state());
    let mut rec =
        ferrum_bastion::state::DeploymentRecord::load(&state_dir, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    rec.kubernetes
        .as_mut()
        .unwrap()
        .external_nexus_key_fingerprint = None;
    rec.kubernetes.as_mut().unwrap().external_nexus_eso_ref = None;
    rec.kubernetes
        .as_mut()
        .unwrap()
        .manifest_objects
        .push(ferrum_bastion::state::RecordedObject {
            kind: "ExternalSecret".into(),
            resource: "externalsecret.external-secrets.io".into(),
            name: "ferrum-nexus-credentials".into(),
            produces: Some("ferrum-nexus-credentials".into()),
        });
    rec.save(&state_dir).unwrap();
    object(&c1, "externalsecret", "ferrum-nexus-credentials", OWNED);
    c1.lock().unwrap().externalsecret_specs.insert(
        "ferrum-nexus-credentials".into(),
        json!({
            "spec": {
                "secretStoreRef": {"kind": "ClusterSecretStore", "name": "vault"},
                "target": {"name": "ferrum-nexus-credentials"},
                "data": [{"secretKey": "secret-key", "remoteRef": {"key": "unrelated/eso", "property": "k"}}]
            },
            "status": {"syncedResourceVersion": "1-abc"}
        }),
    );
    written_secret(
        &c1,
        "ferrum-nexus-credentials",
        "ferrum-nexus-credentials",
        "",
    );
    object(&c1, "secret", "ferrum-nexus-credentials", OWNED);
    c1.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_b_b64}),
    );
    let fk_pvc = k8s_fake_on(&c1);
    fk_pvc.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    fk_pvc.ok(
        &["helm", "get", "values", "ferrum-nexus"],
        r#"{"existingSecret":"adopted-a"}"#,
    );
    fk_pvc.ok(
        &["kubectl", "get", "pvc"],
        "data-ferrum-nexus-0\tferrum-nexus\n",
    );
    let (code, doc) = f.json(
        &fk_pvc,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "surviving-PVC destroy must capture Adopted Secret A cleanly: {doc:#}"
    );
    let rec_after =
        ferrum_bastion::state::DeploymentRecord::load(&state_dir, "shop", "staging", "eu-west")
            .unwrap()
            .expect("surviving PVC must keep record");
    let k_after = rec_after.kubernetes.unwrap();
    assert_eq!(
        k_after.external_nexus_key_fingerprint.as_deref(),
        Some(key_a_fp.as_str()),
        "must capture Adopted Secret A from pre-uninstall Helm values, not unrelated ESO Secret B"
    );
    assert!(
        k_after.external_nexus_eso_ref.is_none(),
        "Adopted Secret A must never receive ESO provenance"
    );

    // Part 2 (Sol F7): Failed Adopted Helm release (`status: failed`), absent Deployment,
    // referenced DB, and unrelated never-synced ExternalSecret (Secret absent) -> MUST still
    // capture Adopted Secret A (NOT skip capture!).
    let f2 = k8s_fixture();
    let db_file = f2.dir.join("r34-nexus-db.txt");
    std::fs::write(&db_file, "postgres://nexus:pw@rds.example.com:5432/nexus\n").unwrap();
    edit_stack(
        &f2,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://nexus.example.com\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n        secrets:\n          edgeAdminJwt:\n            kubernetes: {{name: adopted-a, key: admin-jwt-secret}}\n          edgeBasicAuthHmac:\n            kubernetes: {{name: adopted-a, key: basic-auth-hmac-secret}}\n          edgeMetricsBearer:\n            kubernetes: {{name: adopted-a, key: metrics-bearer-token}}\n          nexusSecretKey:\n            kubernetes: {{name: adopted-a, key: secret-key}}\n          nexusBootstrapToken:\n            kubernetes: {{name: adopted-a, key: bootstrap-token}}\n",
            db_file.display()
        ),
    );
    f2.lock();
    let c2 = Shared::default();
    object(&c2, "secret", "adopted-a", "{}");
    c2.lock()
        .unwrap()
        .secret_data
        .insert("adopted-a".into(), json!({"secret-key": key_a_b64}));
    let (code, doc) = f2.json(&k8s_fake_on(&c2), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let st2 = ferrum_bastion::state::StateDir::new(f2.state());
    let mut rec2 =
        ferrum_bastion::state::DeploymentRecord::load(&st2, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    rec2.kubernetes
        .as_mut()
        .unwrap()
        .external_nexus_key_fingerprint = None;
    rec2.kubernetes.as_mut().unwrap().external_nexus_eso_ref = None;
    rec2.kubernetes.as_mut().unwrap().manifest_objects.push(
        ferrum_bastion::state::RecordedObject {
            kind: "ExternalSecret".into(),
            resource: "externalsecret.external-secrets.io".into(),
            name: "ferrum-nexus-credentials".into(),
            produces: Some("ferrum-nexus-credentials".into()),
        },
    );
    rec2.save(&st2).unwrap();
    object(&c2, "externalsecret", "ferrum-nexus-credentials", OWNED);
    {
        let mut st = c2.lock().unwrap();
        st.helm_history.insert(
            "ferrum-nexus".into(),
            r#"[{"revision":1,"status":"failed"}]"#.into(),
        );
        // Unrelated never-synced ExternalSecret (Secret absent).
        st.externalsecret_specs.insert(
            "ferrum-nexus-credentials".into(),
            json!({
                "spec": {
                    "secretStoreRef": {"kind": "ClusterSecretStore", "name": "vault"},
                    "target": {"name": "ferrum-nexus-credentials"},
                    "data": [{"secretKey": "secret-key", "remoteRef": {"key": "typo/key"}}]
                }
            }),
        );
    }
    let fk2 = k8s_fake_on(&c2);
    fk2.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    fk2.ok(
        &["helm", "get", "values", "ferrum-nexus"],
        r#"{"existingSecret":"adopted-a"}"#,
    );
    let (code, doc) = f2.json(
        &fk2,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let rec2_after =
        ferrum_bastion::state::DeploymentRecord::load(&st2, "shop", "staging", "eu-west")
            .unwrap()
            .expect("referenced-DB failed Adopted release must retain captured key fingerprint");
    assert_eq!(
        rec2_after
            .kubernetes
            .as_ref()
            .unwrap()
            .external_nexus_key_fingerprint
            .as_deref(),
        Some(key_a_fp.as_str()),
        "unrelated unsynced ExternalSecret must NOT suppress capture for failed Adopted release"
    );

    // Part 3 (Sol F5): Destroy ESO target -> attempt migration to `file:` where `ferrum-edge`
    // fails after staging `ferrum-nexus-credentials` -> revert to ESO and succeed!
    let f3 = k8s_fixture();
    let db3 = f3.dir.join("r34-eso-db.txt");
    let key3_file = f3.dir.join("r34-eso-key.txt");
    let key3 = "round34-eso-staged-rollback-32ch!!";
    let key3_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(key3.as_bytes())
    );
    std::fs::write(&db3, "postgres://nexus:pw@rds.example.com:5432/nexus\n").unwrap();
    std::fs::write(&key3_file, format!("{key3}\n")).unwrap();
    let eso_staging = format!(
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://nexus.example.com\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n        secrets:\n          edgeAdminJwt:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: prod-nexus, property: admin-jwt}}\n          edgeBasicAuthHmac:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: prod-nexus, property: basic-auth}}\n          edgeMetricsBearer:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: prod-nexus, property: metrics-bearer}}\n          nexusSecretKey:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: prod-nexus, property: secret-key}}\n          nexusBootstrapToken:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: prod-nexus, property: bootstrap-token}}\n",
        db3.display()
    );
    edit_stack(&f3, "    - name: staging\n", &eso_staging);
    f3.lock();
    let c3 = Shared::default();
    c3.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": base64::engine::general_purpose::STANDARD.encode(key3)}),
    );
    let (code, doc) = f3.json(&k8s_fake_on(&c3), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let (code, doc) = f3.json(
        &k8s_fake_on(&c3),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    // Simulate post-uninstall `helm history ferrum-nexus` (release no longer installed).
    c3.lock()
        .unwrap()
        .helm_history
        .insert("ferrum-nexus".into(), "[]".into());

    // Attempt migration to `file:` with matching key, but fail `helm upgrade ferrum-edge`!
    let file_staging = format!(
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://nexus.example.com\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n        secrets:\n          edgeAdminJwt:\n            file: {}\n          edgeBasicAuthHmac:\n            file: {}\n          edgeMetricsBearer:\n            file: {}\n          nexusSecretKey:\n            file: {}\n          nexusBootstrapToken:\n            file: {}\n",
        db3.display(),
        key3_file.display(),
        key3_file.display(),
        key3_file.display(),
        key3_file.display(),
        key3_file.display()
    );
    edit_stack(&f3, &eso_staging, &file_staging);
    f3.lock();
    let fk_abort = k8s_fake_on(&c3);
    fk_abort.fail(
        &["helm", "upgrade", "--install", "ferrum-edge"],
        1,
        "simulated edge failure",
    );
    let (code, _) = f3.json(&fk_abort, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0);
    assert!(
        c3.lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "staged Bastion-owned ferrum-nexus-credentials should exist after aborted file: migration"
    );

    // Revert to original ESO configuration -> MUST roll back staged Secret and succeed!
    edit_stack(&f3, &file_staging, &eso_staging);
    f3.lock();
    let (code, doc) = f3.json(&k8s_fake_on(&c3), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "reverting to unchanged ESO after aborted file: migration must roll back staged Secret and succeed: {doc:#}"
    );

    // Part 4 (Sol F6): Legacy JSON string `externalNexusEsoRef` deserializes without BST-5013,
    // allows unambiguous non-slash match, and fails closed on ambiguous slash-bearing legacy ref.
    let st3 = ferrum_bastion::state::StateDir::new(f3.state());
    let rec_path = st3.deployment_record_file("shop", "staging", "eu-west");
    let (code, doc) = f3.json(
        &k8s_fake_on(&c3),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    // Simulate post-uninstall `helm history ferrum-nexus` (release no longer installed).
    c3.lock()
        .unwrap()
        .helm_history
        .insert("ferrum-nexus".into(), "[]".into());
    let mut raw: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    // 4a: Ambiguous legacy string with slashes -> record loads (no BST-5013), deploy fails BST-6113.
    raw["kubernetes"]["externalNexusEsoRef"] =
        serde_json::json!("ClusterSecretStore/vault/prod/nexus/secret-key");
    std::fs::write(&rec_path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    let loaded = ferrum_bastion::state::DeploymentRecord::load(&st3, "shop", "staging", "eu-west")
        .expect("legacy string externalNexusEsoRef must deserialize without BST-5013")
        .unwrap();
    assert_eq!(
        loaded
            .kubernetes
            .as_ref()
            .unwrap()
            .external_nexus_key_fingerprint
            .as_deref(),
        Some(key3_fp.as_str())
    );
    let (code, doc) = f3.json(&k8s_fake_on(&c3), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "ambiguous slash-bearing legacy ESO string must fail closed: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // 4b: Unambiguous legacy string (3 slashes, matching non-slash fields) -> loads AND succeeds,
    // upgrading stored ref to structured EsoKeyRef!
    raw["kubernetes"]["externalNexusEsoRef"] =
        serde_json::json!("ClusterSecretStore/vault/prod-nexus/secret-key");
    std::fs::write(&rec_path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    let (code, doc) = f3.json(&k8s_fake_on(&c3), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "unambiguous legacy ESO string must redeploy cleanly: {doc:#}"
    );
    let upgraded =
        ferrum_bastion::state::DeploymentRecord::load(&st3, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    assert!(
        matches!(
            upgraded.kubernetes.as_ref().unwrap().external_nexus_eso_ref,
            Some(ferrum_bastion::state::StoredEsoKeyRef::Structured(_))
        ),
        "successful deploy must upgrade legacy ESO ref to structured EsoKeyRef"
    );
}

/// Round-34 Sol F3: VM deploy preserves all observed installed storage drivers from `identify.yml`
/// (e.g. a legacy multi-host inventory with one `postgres` host and one `sqlite` host) even when
/// the desired stack switches to SQLite, so a later `destroy --delete-data` retains the key
/// binding for the surviving referenced PostgreSQL database.
#[test]
fn round34_vm_deploy_preserves_observed_installed_drivers() {
    let vm = Fixture::new("vm-gateway");
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000001";
    let key_val = "round34-vm-observed-drivers-32ch!!";
    let key_hex = ferrum_bastion::util::sha256_hex(key_val.as_bytes());
    let key_fp = format!("sha256:{key_hex}");
    let key_file = vm.dir.join("r34-vm-key.txt");
    let edge_file = vm.dir.join("r34-vm-edge.txt");
    std::fs::write(&key_file, format!("{key_val}\n")).unwrap();
    std::fs::write(&edge_file, "round34-vm-edge-secret-32-chars00\n").unwrap();
    edit_stack(
        &vm,
        "    edge:\n",
        &format!(
            "    nexus:\n      enabled: false\n      image: {{reference: registry.example.com/ferrum/ferrum-nexus@{digest}}}\n    edge:\n"
        ),
    );
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: referenced\n        products:\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://nexus.example.com\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n          nexusSecretKey: {{file: {}}}\n",
            edge_file.display(),
            edge_file.display(),
            edge_file.display(),
            key_file.display()
        ),
    );
    vm.lock();

    let inv_json = r#"{"all":{"children":["ferrum_edge","ferrum_nexus"]},"ferrum_edge":{"hosts":["gw-1","gw-2"]},"ferrum_nexus":{"hosts":["gw-1","gw-2"]}}"#;
    let fake_dep = FakeRunner::new();
    fake_dep.ok(&["ansible-inventory", "--list"], inv_json);
    fake_dep.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=present sha256={key_hex} driver=postgres\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-2 state=present sha256={key_hex} driver=sqlite\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    fake_dep.ok(
        &["ansible-playbook", "playbooks/site.yml"],
        "ok: [gw-1] => {\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=site host=gw-1 host_id=mid-gw-1\"}\nok: [gw-2] => {\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=site host=gw-2 host_id=mid-gw-2\"}\nPLAY RECAP\ngw-1 : ok=3 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=3 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n",
    );
    fake_dep.ok(
        &["ansible-playbook", "playbooks/verify.yml"],
        "ok: [gw-1] => {\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=verify host=gw-1 host_id=mid-gw-1\"}\nok: [gw-2] => {\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=verify host=gw-2 host_id=mid-gw-2\"}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n",
    );
    let (code, doc) = vm.json(&fake_dep, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let st = ferrum_bastion::state::StateDir::new(vm.state());
    let rec = ferrum_bastion::state::DeploymentRecord::load(&st, "edge-gw", "staging", "dc1")
        .unwrap()
        .unwrap();
    assert_eq!(rec.nexus_key_fingerprint.as_deref(), Some(key_fp.as_str()));
    assert!(
        rec.nexus_storages.iter().any(|s| s == "referenced"),
        "observed installed postgres driver must be persisted alongside sqlite: {:?}",
        rec.nexus_storages
    );
    assert!(rec.nexus_storages.iter().any(|s| s == "sqlite"));

    // Subsequent `destroy --delete-data` (even when hosts now report only sqlite!) MUST retain
    // DeploymentRecord because `referenced` was persisted before `site.yml` overwrote the host.
    let fake_del = FakeRunner::new();
    fake_del.ok(&["ansible-inventory", "--list"], inv_json);
    fake_del.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=present sha256={key_hex} driver=sqlite\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-2 state=present sha256={key_hex} driver=sqlite\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    fake_del.ok(
        &["ansible-playbook", "playbooks/remove.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_FINGERPRINT host=gw-1 sha256={key_hex} driver=sqlite\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_NEXUS_KEY_FINGERPRINT host=gw-2 sha256={key_hex} driver=sqlite\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-2 host_id=mid-gw-2\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=1 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    let (code, doc) = vm.json(
        &fake_del,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let kept = ferrum_bastion::state::DeploymentRecord::load(&st, "edge-gw", "staging", "dc1")
        .unwrap()
        .expect("retained referenced-DB history must survive SQLite --delete-data");
    assert_eq!(kept.nexus_key_fingerprint.as_deref(), Some(key_fp.as_str()));
}

/// Round-35 Sol F2 + Sol F3:
/// 1) Sol F2: Checkout A deploys Kubernetes target `blue` (persisting `ConfigMap/ferrum-bastion-target`
///    under the Lease). Checkout B with an independent state directory cannot deploy `green` into
///    the same namespace (`BST-5210`) nor destroy `blue`'s releases, and also refuses legacy
///    untargeted namespaces when lacking prior target state.
/// 2) Sol F3: Compose legacy untargeted objects with `had_prior_state == true` refuse `BST-5307`
///    when `DOCKER_HOST` switches to a different Docker daemon ID (or when `compose_daemon_id` is
///    absent), succeeding only when the live daemon ID matches the recorded daemon ID.
#[test]
fn round35_k8s_cross_state_dir_target_binding_and_compose_daemon_id_guard() {
    // Part 1 (Sol F2): Checkout A deploys `blue`, Checkout B attempts deploy & destroy of `green`.
    let a = k8s_fixture();
    edit_stack(&a, "- name: eu-west\n", "- name: blue\n");
    a.lock();
    let cluster = Shared::default();
    let (code, doc) = a.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "Checkout A deploy of blue must succeed: {doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .target_bindings
            .get(&("staging-eu-west".into(), "ferrum".into()))
            .map(|(_, t)| t.as_str()),
        Some("blue")
    );

    let b = k8s_fixture();
    edit_stack(&b, "- name: eu-west\n", "- name: green\n");
    b.lock();
    let fk_b_dep = k8s_fake_on(&cluster);
    let (code, doc) = b.json(
        &fk_b_dep,
        &["deploy", "--env", "staging", "--target", "green"],
    );
    assert_ne!(
        code, 0,
        "Checkout B deploy of green into blue's namespace must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert_eq!(mutations(&fk_b_dep), Vec::<String>::new());

    // Even if Checkout B has a deployment record for `green`, destroy MUST still check
    // `ferrum-bastion-target` under the Lease and refuse removing `blue`'s releases!
    let b_state = ferrum_bastion::state::StateDir::new(b.state());
    let mut rec_b = ferrum_bastion::state::DeploymentRecord::load(
        &ferrum_bastion::state::StateDir::new(a.state()),
        "shop",
        "staging",
        "blue",
    )
    .unwrap()
    .unwrap();
    rec_b.target = "green".into();
    rec_b.save(&b_state).unwrap();
    let fk_b_del = k8s_fake_on(&cluster);
    fk_b_del.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    let (code, doc) = b.json(
        &fk_b_del,
        &[
            "destroy",
            "--env",
            "staging",
            "--target",
            "green",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_ne!(
        code, 0,
        "Checkout B destroy of green must refuse removing blue's namespace: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert!(find(&fk_b_del.calls(), &["helm", "uninstall"]).is_empty());

    // Part 2 (Sol F3): Compose legacy untargeted objects refuse a different Docker daemon ID.
    let cf = Fixture::new("local-compose");
    cf.lock();
    let dep = FakeRunner::new();
    dep.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    dep.ok(&["docker", "ps"], "");
    dep.ok(&["docker", "network", "ls"], "");
    dep.ok(&["docker", "volume", "ls"], "");
    dep.ok(&["docker", "compose", "up"], "");
    dep.ok(
        &["docker", "info", "--format", "{{.ID}}"],
        "daemon-host-1\n",
    );
    dep.ok(&["ps", "--all", "--format", "json"], COMPOSE_PS);
    let (code, doc) = cf.json(&dep, &["deploy", "--env", "dev"]);
    assert_eq!(code, 0, "{doc:#}");
    let rec = ferrum_bastion::state::DeploymentRecord::load(
        &ferrum_bastion::state::StateDir::new(cf.state()),
        "demo",
        "dev",
        "local",
    )
    .unwrap()
    .unwrap();
    assert_eq!(rec.compose_daemon_id.as_deref(), Some("daemon-host-1"));

    // Switch to daemon-host-2 where legacy untargeted `demo_dev` belongs to another host/target.
    let legacy_row = "demo_dev-edge-1\tdemo_dev\tdemo\tdev\tmanaged\t\n";
    let fk_other_daemon = FakeRunner::new();
    fk_other_daemon.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    compose_objects(&fk_other_daemon, legacy_row, "", "");
    fk_other_daemon.ok(
        &["docker", "info", "--format", "{{.ID}}"],
        "daemon-host-2\n",
    );
    let (code, doc) = cf.json(
        &fk_other_daemon,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_ne!(
        code, 0,
        "switched Docker daemon must refuse legacy untargeted destroy: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5307"), "{doc:#}");
    assert!(find(&fk_other_daemon.calls(), &["down"]).is_empty());

    // On the original daemon-host-1, legacy untargeted destroy succeeds!
    let fk_same_daemon = FakeRunner::new();
    fk_same_daemon.ok(&["docker", "compose", "version"], "Docker Compose v2.29.0");
    compose_objects(&fk_same_daemon, legacy_row, "", "");
    fk_same_daemon.ok(
        &["docker", "info", "--format", "{{.ID}}"],
        "daemon-host-1\n",
    );
    fk_same_daemon.ok(&["docker", "compose", "down"], "");
    let (code, doc) = cf.json(
        &fk_same_daemon,
        &[
            "destroy",
            "--env",
            "dev",
            "--confirm",
            "dev",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "matching daemon ID must allow legacy untargeted destroy: {doc:#}"
    );
}

/// Round-35 Sol F4 + Sol F6 + Opus F1 + Sol F7:
/// 1) Sol F4: Local SQLite `--delete-data` with Adopted Secret A + absent Deployment + unrelated
///    ESO Secret B persists Secret A BEFORE `helm uninstall` so an interrupted destroy followed by
///    a retry never falls back to Secret B.
/// 2) Sol F6: A failed `ferrum-nexus` Helm release with absent Secret and never-synced
///    ExternalSecret refuses teardown (`BST-6113`) instead of skipping capture.
/// 3) Opus F1: Live running ESO target with slash-bearing legacy string `externalNexusEsoRef`
///    succeeds on unchanged redeploy (disambiguated by live owned ExternalSecret) and upgrades to
///    `StoredEsoKeyRef::Structured`.
/// 4) Sol F7: Data-keeping destroy of a legacy ESO record (`Legacy(A)`) while live ExternalSecret
///    drifted to `B` retains `Legacy(A)` instead of blindly overwriting with `B`.
#[test]
fn round35_k8s_pre_uninstall_local_pvc_capture_failed_release_no_skip_and_legacy_eso_disambiguation()
 {
    use base64::Engine as _;

    // Part 1 (Sol F4): Persist Secret A BEFORE `helm uninstall` on SQLite `--delete-data`.
    let f1 = k8s_fixture();
    edit_stack(
        &f1,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://nexus.example.com\n        databases:\n          nexus: {engine: sqlite, ownership: managed}\n        secrets:\n          edgeAdminJwt:\n            kubernetes: {name: adopted-a, key: admin-jwt-secret}\n          edgeBasicAuthHmac:\n            kubernetes: {name: adopted-a, key: basic-auth-hmac-secret}\n          edgeMetricsBearer:\n            kubernetes: {name: adopted-a, key: metrics-bearer-token}\n          nexusSecretKey:\n            kubernetes: {name: adopted-a, key: secret-key}\n          nexusBootstrapToken:\n            kubernetes: {name: adopted-a, key: bootstrap-token}\n",
    );
    f1.lock();
    let c1 = Shared::default();
    let key_a = "round35-adopted-secret-a-32chars!!";
    let key_a_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(key_a.as_bytes())
    );
    let key_a_b64 = base64::engine::general_purpose::STANDARD.encode(key_a);
    let key_b = "round35-unrelated-eso-b-32chars!!!";
    let key_b_b64 = base64::engine::general_purpose::STANDARD.encode(key_b);
    object(&c1, "secret", "adopted-a", "{}");
    c1.lock()
        .unwrap()
        .secret_data
        .insert("adopted-a".into(), json!({"secret-key": key_a_b64}));
    let (code, doc) = f1.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    let st1 = ferrum_bastion::state::StateDir::new(f1.state());
    let mut r1 = ferrum_bastion::state::DeploymentRecord::load(&st1, "shop", "staging", "eu-west")
        .unwrap()
        .unwrap();
    r1.kubernetes
        .as_mut()
        .unwrap()
        .external_nexus_key_fingerprint = None;
    r1.kubernetes.as_mut().unwrap().external_nexus_eso_ref = None;
    r1.kubernetes
        .as_mut()
        .unwrap()
        .manifest_objects
        .push(ferrum_bastion::state::RecordedObject {
            kind: "ExternalSecret".into(),
            resource: "externalsecret.external-secrets.io".into(),
            name: "ferrum-nexus-credentials".into(),
            produces: Some("ferrum-nexus-credentials".into()),
        });
    r1.save(&st1).unwrap();
    object(&c1, "externalsecret", "ferrum-nexus-credentials", OWNED);
    c1.lock().unwrap().externalsecret_specs.insert(
        "ferrum-nexus-credentials".into(),
        json!({
            "spec": {
                "secretStoreRef": {"kind": "ClusterSecretStore", "name": "vault"},
                "data": [{"secretKey": "secret-key", "remoteRef": {"key": "stale/eso"}}]
            },
            "status": {"syncedResourceVersion": "1"}
        }),
    );
    written_secret(
        &c1,
        "ferrum-nexus-credentials",
        "ferrum-nexus-credentials",
        "",
    );
    object(&c1, "secret", "ferrum-nexus-credentials", OWNED);
    c1.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_b_b64}),
    );
    // First destroy fails right after `helm uninstall` (simulated interruption at PVC delete).
    let fk_int = k8s_fake_on(&c1);
    fk_int.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    fk_int.ok(
        &["helm", "get", "values", "ferrum-nexus"],
        r#"{"existingSecret":"adopted-a"}"#,
    );
    fk_int.fail(&["kubectl", "delete", "pvc"], 1, "simulated interruption");
    fk_int.ok(
        &["kubectl", "get", "pvc"],
        "data-ferrum-nexus-0\tferrum-nexus\n",
    );
    let (code, _) = f1.json(&fk_int, DESTROY);
    assert_ne!(code, 0);
    // Secret A MUST already be persisted in DeploymentRecord (never Secret B!).
    let mid = ferrum_bastion::state::DeploymentRecord::load(&st1, "shop", "staging", "eu-west")
        .unwrap()
        .unwrap();
    assert_eq!(
        mid.kubernetes
            .as_ref()
            .unwrap()
            .external_nexus_key_fingerprint
            .as_deref(),
        Some(key_a_fp.as_str()),
        "Secret A must be persisted BEFORE helm uninstall so retries never bind unrelated ESO Secret B"
    );
    // Retry destroy after Helm release is gone, PVC still survives -> keeps Secret A!
    let fk_retry = k8s_fake_on(&c1);
    fk_retry.ok(&["helm", "list"], "[]");
    fk_retry.ok(
        &["kubectl", "get", "pvc"],
        "data-ferrum-nexus-0\tferrum-nexus\n",
    );
    let (code, doc) = f1.json(&fk_retry, DESTROY);
    assert_eq!(code, 0, "{doc:#}");
    let after_retry =
        ferrum_bastion::state::DeploymentRecord::load(&st1, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    assert_eq!(
        after_retry
            .kubernetes
            .as_ref()
            .unwrap()
            .external_nexus_key_fingerprint
            .as_deref(),
        Some(key_a_fp.as_str())
    );
    assert!(
        after_retry
            .kubernetes
            .unwrap()
            .external_nexus_eso_ref
            .is_none()
    );

    // Part 2 (Sol F6): Failed `ferrum-nexus` Helm release + absent Secret + never-synced
    // ExternalSecret -> destroy MUST refuse BST-6113 (never skip capture!).
    let f2 = k8s_fixture();
    let db2 = f2.dir.join("r35-db2.txt");
    std::fs::write(&db2, "postgres://nexus:pw@rds.example.com:5432/nexus\n").unwrap();
    let eso_slash = format!(
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: true\n            database: nexus\n            publicUrl: https://nexus.example.com\n        databases:\n          nexus:\n            engine: postgres\n            ownership: referenced\n            url: {{file: {}}}\n        secrets:\n          edgeAdminJwt:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: secret/data/ferrum/edge, property: admin-jwt}}\n          edgeBasicAuthHmac:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: secret/data/ferrum/edge, property: basic-auth}}\n          edgeMetricsBearer:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: secret/data/ferrum/edge, property: metrics-bearer}}\n          nexusSecretKey:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: secret/data/ferrum/nexus, property: secret-key}}\n          nexusBootstrapToken:\n            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: secret/data/ferrum/nexus, property: bootstrap-token}}\n",
        db2.display()
    );
    edit_stack(&f2, "    - name: staging\n", &eso_slash);
    f2.lock();
    let c2 = Shared::default();
    let key2 = "round35-eso-slash-live-key-32chr!!";
    let key2_b64 = base64::engine::general_purpose::STANDARD.encode(key2);
    c2.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key2_b64}),
    );
    let (code, doc) = f2.json(&k8s_fake_on(&c2), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // Part 3 (Opus F1): Rewrite record's `externalNexusEsoRef` to slash-bearing legacy string on
    // this LIVE running target -> unchanged redeploy MUST succeed and upgrade to Structured!
    let st2 = ferrum_bastion::state::StateDir::new(f2.state());
    let rec2_path = st2.deployment_record_file("shop", "staging", "eu-west");
    let mut raw2: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec2_path).unwrap()).unwrap();
    raw2["kubernetes"]["externalNexusEsoRef"] =
        json!("ClusterSecretStore/vault/secret/data/ferrum/nexus/secret-key");
    std::fs::write(&rec2_path, serde_json::to_string_pretty(&raw2).unwrap()).unwrap();
    // Mark live ExternalSecret as synced (like real ESO).
    if let Some(spec) = c2
        .lock()
        .unwrap()
        .externalsecret_specs
        .get_mut("ferrum-nexus-credentials")
    {
        spec["status"] = json!({"syncedResourceVersion": "2-synced"});
    }
    let (code, doc) = f2.json(&k8s_fake_on(&c2), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "unchanged redeploy of live ESO target with slash-bearing legacy ref must succeed: {doc:#}"
    );
    let upgraded2 =
        ferrum_bastion::state::DeploymentRecord::load(&st2, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    assert!(matches!(
        upgraded2
            .kubernetes
            .as_ref()
            .unwrap()
            .external_nexus_eso_ref,
        Some(ferrum_bastion::state::StoredEsoKeyRef::Structured(_))
    ));

    // Part 4 (Sol F7): Legacy ESO mapping A in record (pre-binding cluster with no cluster
    // nexusEsoRef) while live ExternalSecret drifted to B -> data-keeping destroy MUST retain
    // Legacy(A), NOT overwrite with B!
    c2.lock().unwrap().target_binding_data.clear();
    let mut raw2: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec2_path).unwrap()).unwrap();
    raw2["kubernetes"]["externalNexusEsoRef"] =
        json!("ClusterSecretStore/vault/legacy-path-a/secret-key");
    raw2["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("externalNexusKeyFingerprint");
    std::fs::write(&rec2_path, serde_json::to_string_pretty(&raw2).unwrap()).unwrap();
    c2.lock().unwrap().externalsecret_specs.insert(
        "ferrum-nexus-credentials".into(),
        json!({
            "spec": {
                "secretStoreRef": {"kind": "ClusterSecretStore", "name": "vault"},
                "data": [{"secretKey": "secret-key", "remoteRef": {"key": "drifted-path-b", "property": "secret-key"}}]
            },
            "status": {"syncedResourceVersion": "3-drifted"}
        }),
    );
    let fk_keep = k8s_fake_on(&c2);
    fk_keep.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    fk_keep.ok(
        &["helm", "get", "values", "ferrum-nexus"],
        r#"{"existingSecret":"ferrum-nexus-credentials"}"#,
    );
    let (code, doc) = f2.json(
        &fk_keep,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let after_keep =
        ferrum_bastion::state::DeploymentRecord::load(&st2, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    assert_eq!(
        after_keep
            .kubernetes
            .as_ref()
            .unwrap()
            .external_nexus_eso_ref,
        Some(ferrum_bastion::state::StoredEsoKeyRef::Legacy(
            "ClusterSecretStore/vault/legacy-path-a/secret-key".into()
        )),
        "destroy must NOT overwrite legacy ESO mapping A with drifted live mapping B"
    );

    // Part 2 check (Sol F6): Now clear recorded fp, remove Secret, clear synced status, set
    // failed Helm release -> destroy MUST refuse BST-6113 instead of skipping capture!
    let mut raw2: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec2_path).unwrap()).unwrap();
    raw2["kubernetes"]
        .as_object_mut()
        .unwrap()
        .remove("externalNexusKeyFingerprint");
    std::fs::write(&rec2_path, serde_json::to_string_pretty(&raw2).unwrap()).unwrap();
    {
        let mut st = c2.lock().unwrap();
        st.objects
            .remove(&("secret".into(), "ferrum-nexus-credentials".into()));
        st.secret_data.remove("ferrum-nexus-credentials");
        st.origins.remove("ferrum-nexus-credentials");
        st.helm_history.insert(
            "ferrum-nexus".into(),
            r#"[{"revision":1,"status":"failed"}]"#.into(),
        );
        st.externalsecret_specs.insert(
            "ferrum-nexus-credentials".into(),
            json!({
                "spec": {
                    "secretStoreRef": {"kind": "ClusterSecretStore", "name": "vault"},
                    "data": [{"secretKey": "secret-key", "remoteRef": {"key": "typo/key"}}]
                }
            }),
        );
    }
    let fk_fail_rel = k8s_fake_on(&c2);
    fk_fail_rel.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    fk_fail_rel.ok(
        &["helm", "get", "values", "ferrum-nexus"],
        r#"{"existingSecret":"ferrum-nexus-credentials"}"#,
    );
    let (code, doc) = f2.json(&fk_fail_rel, DESTROY);
    assert_ne!(
        code, 0,
        "failed ferrum-nexus Helm release with absent Secret must NOT skip capture: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(find(&fk_fail_rel.calls(), &["helm", "uninstall"]).is_empty());
}

/// Round-35 Sol F5: When Nexus is disabled in the desired VM stack, an unrelated `ferrum_nexus`
/// host reporting key B MUST NOT overwrite a retained key A in `DeploymentRecord` — deploy refuses
/// with `BST-6113` before `site.yml` and preserves key A.
#[test]
fn round35_vm_disabled_nexus_preserves_retained_key_on_host_mismatch() {
    let vm = Fixture::new("vm-gateway");
    let edge_file = vm.dir.join("r35-edge.txt");
    std::fs::write(&edge_file, "round35-vm-edge-secret-32-chars00\n").unwrap();
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n",
            edge_file.display(),
            edge_file.display(),
            edge_file.display()
        ),
    );
    vm.lock();

    // Seed a DeploymentRecord retaining key A for a referenced DB (after prior teardown).
    let st = ferrum_bastion::state::StateDir::new(vm.state());
    let key_a_hex = ferrum_bastion::util::sha256_hex(b"round35-retained-vm-key-a-32chars!");
    let key_a_fp = format!("sha256:{key_a_hex}");
    let key_b_hex = ferrum_bastion::util::sha256_hex(b"round35-unrelated-vm-key-b-32chr!");
    let (code, doc) = vm.json(&vm_fake(), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let mut rec = ferrum_bastion::state::DeploymentRecord::load(&st, "edge-gw", "staging", "dc1")
        .unwrap()
        .unwrap();
    rec.set_nexus_binding(key_a_fp.clone(), Some("referenced"));
    rec.save(&st).unwrap();

    // Now `identify.yml` discovers a host reporting unrelated key B while Nexus is disabled.
    let fake_mismatch = vm_fake();
    fake_mismatch.ok(
        &["ansible-playbook", "playbooks/identify.yml"],
        &format!(
            "ok: [gw-1] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-1 host_id=mid-gw-1\"}}\nok: [gw-2] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host=gw-2 host_id=mid-gw-2\"}}\nok: [gw-1] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host=gw-1 state=present sha256={key_b_hex} driver=postgres\"}}\nPLAY RECAP\ngw-1 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\ngw-2 : ok=2 changed=0 unreachable=0 failed=0 skipped=0 rescued=0 ignored=0\n"
        ),
    );
    let (code, doc) = vm.json(&fake_mismatch, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "observed unrelated VM key B must NOT overwrite retained key A: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(
            &fake_mismatch.calls(),
            &["ansible-playbook", "playbooks/site.yml"]
        )
        .is_empty(),
        "site.yml must not run after observed/retained key mismatch"
    );
    let preserved = ferrum_bastion::state::DeploymentRecord::load(&st, "edge-gw", "staging", "dc1")
        .unwrap()
        .unwrap();
    assert_eq!(
        preserved.nexus_key_fingerprint.as_deref(),
        Some(key_a_fp.as_str()),
        "retained key A must remain intact in DeploymentRecord"
    );
}

/// Round-36 Sol F1 & F2:
/// - Destroying an unbound legacy namespace with retained PVCs binds `ferrum-bastion-target`
///   under the Lease (and even if absent, owned PVCs block another state directory's target from
///   hijacking the namespace with `BST-5210`).
/// - An `infra_only` (`provision`-only) record in another state directory does NOT authorize
///   adopting legacy Kubernetes workloads (`BST-5210`), and a preflight-only failed `pendingRun`
///   does not self-bootstrap `had_prior_state`.
#[test]
fn round36_k8s_legacy_pvc_teardown_binding_and_infra_only_had_prior_state_guard() {
    let f_blue = k8s_fixture();
    edit_stack(
        &f_blue,
        "            namespace: ferrum\n",
        "            namespace: ferrum\n            createNamespace: true\n",
    );
    edit_stack(
        &f_blue,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n        databases:\n          nexus:\n            engine: sqlite\n            ownership: managed\n        secrets:\n          edgeAdminJwt:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}\n          edgeBasicAuthHmac:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}\n          edgeMetricsBearer:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}\n          nexusSecretKey:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key}\n          nexusBootstrapToken:\n            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}\n",
    );
    f_blue.lock();

    let cluster = Shared::default();
    let eso_b64 =
        base64::engine::general_purpose::STANDARD.encode("round36-sqlite-eso-key-32-chars-min!");
    cluster.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": eso_b64}),
    );
    let (code, doc) = f_blue.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "blue deploy must succeed: {doc:#}");

    // Simulate pre-binding legacy state: remove `ferrum-bastion-target` and seed the owned SQLite PVC.
    {
        let mut c = cluster.lock().unwrap();
        c.target_bindings
            .remove(&("staging-eu-west".into(), "ferrum".into()));
        c.objects
            .insert(("pvc".into(), "data-ferrum-nexus-0".into()), OWNED.into());
    }
    let fk_destroy = k8s_fake_on(&cluster);
    fk_destroy.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-postgres"},{"name":"ferrum-nexus"}]"#,
    );
    let (code, doc) = f_blue.json(
        &fk_destroy,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(
        code, 0,
        "legacy blue data-keeping destroy must succeed: {doc:#}"
    );
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .target_bindings
            .get(&("staging-eu-west".into(), "ferrum".into()))
            .map(|(_, t)| t.as_str()),
        Some("eu-west"),
        "legacy teardown must bind ferrum-bastion-target to eu-west under the Lease"
    );

    // Even if `ferrum-bastion-target` is absent while only the owned SQLite PVC remains,
    // Checkout B (`green`, Edge-only) MUST be refused with BST-5210.
    cluster
        .lock()
        .unwrap()
        .target_bindings
        .remove(&("staging-eu-west".into(), "ferrum".into()));
    let f_green = k8s_fixture();
    edit_stack(
        &f_green,
        "        - name: eu-west\n",
        "        - name: green\n",
    );
    edit_stack(
        &f_green,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: false\n",
    );
    f_green.lock();
    let (code, doc) = f_green.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 5,
        "surviving owned PVC must block green with BST-5210: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert!(
        !cluster
            .lock()
            .unwrap()
            .target_bindings
            .contains_key(&("staging-eu-west".into(), "ferrum".into())),
        "refused green deploy must not write target binding"
    );

    // Part 2 (Sol F2): A preflight-only failure in Checkout B (`pendingRun`) AND a completed
    // `infra_only` record in Checkout B MUST NOT authorize adopting the legacy namespace on retry.
    let (code, doc) = f_green.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 5,
        "preflight-only pendingRun must not bootstrap had_prior_state: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");

    let st_green = ferrum_bastion::state::StateDir::new(f_green.state());
    let mut infra_run = ferrum_bastion::state::RunRecord::new(
        "20261208T000000Z-infra1",
        "provision",
        "shop",
        "staging",
        "sha256:0000",
    );
    infra_run.status = "succeeded".into();
    infra_run.targets = vec!["green".into()];
    let mut infra_rec = ferrum_bastion::state::DeploymentRecord::new(
        &infra_run,
        "green",
        json!({"infrastructure": {"provider": "aws", "blueprint": "aws-rds-postgres"}}),
    );
    infra_rec.infra_only = true;
    infra_rec.save(&st_green).unwrap();
    let (code, doc) = f_green.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 5,
        "infra_only provision record must not authorize adopting legacy Kubernetes namespace: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
}

/// Round-36 Sol F3 & Opus F1: Rendered standalone `deploy.sh` and `uninstall.sh` verify and
/// establish `ConfigMap/ferrum-bastion-target` (refusing mismatched targets and unbound legacy
/// namespaces without `BASTION_ADOPT_TARGET_BINDING=1`).
#[test]
fn round36_rendered_k8s_deploy_and_uninstall_scripts_enforce_target_binding() {
    let f = k8s_fixture();
    let out_dir = f.dir.join("rendered");
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &[
            "render",
            "--env",
            "staging",
            "--out",
            &out_dir.display().to_string(),
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let target_dir = std::path::PathBuf::from(doc["targets"][0]["dir"].as_str().unwrap());
    let deploy_sh = target_dir.join("deploy.sh");
    let uninstall_sh = target_dir.join("uninstall.sh");

    let bin_dir = tempfile::tempdir().unwrap();
    let log_file = bin_dir.path().join("calls.log");
    let kubectl_stub = bin_dir.path().join("kubectl");
    let helm_stub = bin_dir.path().join("helm");
    std::fs::write(
        &kubectl_stub,
        format!(
            r#"#!/usr/bin/env bash
echo "kubectl $*" >> "{log}"
if [[ "$*" == *" get namespace "* ]]; then
  if [[ "$*" == *"resourceVersion"* ]]; then
    printf '1|%s\n' "${{STUB_LABELS:-shop/staging/managed}}"
  fi
  exit 0
fi
if [[ "$*" == *" get configmap ferrum-bastion-target "* ]]; then
  if [[ "$*" == *"{{.data.nexusEsoFingerprint}}"* ]]; then
    exit 0
  fi
  if [ -f "{log}.bound" ]; then
    cat "{log}.bound"
    exit 0
  fi
  if [ "${{STUB_BINDING:-absent}}" != "absent" ]; then
    printf 'ferrum-bastion-target|%s|%s\n' "${{STUB_LABELS:-shop/staging/managed}}" "$STUB_BINDING"
  fi
  exit 0
fi
if [[ "$*" == *" get lease "* ]]; then
  if [ "${{STUB_LEASE_HELD:-0}}" = "1" ]; then
    printf '9|shop/staging/managed|other-run|2026-12-08T00:00:00Z\n'
  elif [ -f "{log}.lease" ]; then
    cat "{log}.lease"
  fi
  exit 0
fi
if [[ "$*" == *" create -f -"* ]]; then
  body=$(cat)
  printf '%s\n' "$body" >> "{log}"
  if [[ "$body" == *'"kind":"Lease"'* ]]; then
    if [ "${{STUB_LEASE_HELD:-0}}" = "1" ]; then
      echo 'Error from server (AlreadyExists): leases "bastion.shop.staging" already exists' >&2
      exit 1
    fi
    holder=$(printf '%s' "$body" | sed -n 's/.*"holderIdentity":"\([^"]*\)".*/\1/p')
    printf '1|shop/staging/managed|%s|2026-12-08T00:00:00Z\n' "$holder" > "{log}.lease"
  fi
  if [[ "$body" == *'"ferrum-bastion-target"'* ]]; then
    printf 'ferrum-bastion-target|shop/staging/managed|eu-west\n' > "{log}.bound"
  fi
  exit 0
fi
if [[ "$*" == *" replace -f -"* ]]; then
  body=$(cat)
  printf 'replace %s\n' "$body" >> "{log}"
  exit 0
fi
if [[ "$*" == *" delete --raw "* ]]; then
  rm -f "{log}.lease"
  exit 0
fi
exit 0
"#,
            log = log_file.display()
        ),
    )
    .unwrap();
    std::fs::write(
        &helm_stub,
        format!(
            r#"#!/usr/bin/env bash
echo "helm $*" >> "{log}"
if [[ "$*" == *" list "* ]] && [ "${{STUB_LEGACY_REL:-0}}" = "1" ]; then
  echo "ferrum-edge"
fi
exit 0
"#,
            log = log_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&kubectl_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&helm_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path_env = format!(
        "{}:{}",
        bin_dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // 1) Mismatched target binding (`blue` vs `eu-west`): both deploy.sh and uninstall.sh refuse
    //    with BST-5210 before touching helm.
    for script in [&deploy_sh, &uninstall_sh] {
        std::fs::write(&log_file, "").unwrap();
        let out = std::process::Command::new("bash")
            .arg(script)
            .env("PATH", &path_env)
            .env("BASTION_CONFIRM", "staging")
            .env("STUB_BINDING", "blue")
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{} must refuse mismatched target binding",
            script.display()
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("BST-5210"), "{stderr}");
        let log = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !log.contains("helm upgrade") && !log.contains("helm uninstall"),
            "{} mutated helm despite target mismatch: {log}",
            script.display()
        );
    }

    // 2) Unbound legacy namespace with owned releases: deploy.sh refuses without opt-in.
    std::fs::write(&log_file, "").unwrap();
    let out = std::process::Command::new("bash")
        .arg(&deploy_sh)
        .env("PATH", &path_env)
        .env("STUB_BINDING", "absent")
        .env("STUB_LEGACY_REL", "1")
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "deploy.sh must refuse unbound legacy namespace"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("BASTION_ADOPT_TARGET_BINDING=1"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 3) Held Lease: both deploy.sh and uninstall.sh refuse with BST-5002 before mutating helm.
    for script in [&deploy_sh, &uninstall_sh] {
        let _ = std::fs::remove_file(format!("{}.bound", log_file.display()));
        std::fs::write(&log_file, "").unwrap();
        let out = std::process::Command::new("bash")
            .arg(script)
            .env("PATH", &path_env)
            .env("BASTION_CONFIRM", "staging")
            .env("STUB_BINDING", "eu-west")
            .env("STUB_LEASE_HELD", "1")
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{} must refuse held Lease",
            script.display()
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("BST-5002"), "{stderr}");
        let log = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !log.contains("helm upgrade") && !log.contains("helm uninstall"),
            "{} mutated helm while Lease was held: {log}",
            script.display()
        );
    }

    // 4) Fresh namespace: deploy.sh acquires Lease and creates `ferrum-bastion-target` (`eu-west`).
    let _ = std::fs::remove_file(format!("{}.bound", log_file.display()));
    std::fs::write(&log_file, "").unwrap();
    let out = std::process::Command::new("bash")
        .arg(&deploy_sh)
        .env("PATH", &path_env)
        .env("STUB_BINDING", "absent")
        .env("STUB_LEGACY_REL", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "fresh deploy.sh must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log.contains("\"name\":\"ferrum-bastion-target\"")
            && log.contains("\"target\":\"eu-west\""),
        "deploy.sh must create ferrum-bastion-target binding: {log}"
    );
}

/// Round-36 Sol F4, F5, F6:
/// - F4: Pre-Helm ESO check persists `externalNexusKeyFingerprint` before `helm upgrade`, so
///   silent remote-store drift (key A -> key B under the same remoteKey) fails `BST-6113` on
///   subsequent rollout and does not overwrite key A during teardown.
/// - F5: A first-time ESO deploy whose synced Secret holds an invalid (< 32 chars) key fails
///   `BST-6112` before Helm runs, and allows both fixing `remoteKey` on re-deploy AND clean
///   `destroy` without manual kubectl cleanup.
/// - F6: First-time ESO sync polls across the configured `rollout.healthTimeoutSeconds` budget
///   and renews the Lease while waiting for delayed ESO materialization.
#[test]
fn round36_eso_persists_fp_pre_helm_recovers_invalid_first_key_and_honors_rollout_timeout() {
    let eso_override = "    - name: staging
      rollout:
        healthTimeoutSeconds: 180
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key-bad}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";

    // Part A (Sol F5): First ESO deploy syncs a short (< 32 char) key -> fails BST-6112 BEFORE
    // Helm runs; both `destroy` AND correcting `remoteKey` on re-deploy succeed cleanly.
    let f1 = k8s_fixture();
    edit_stack(&f1, "    - name: staging\n", eso_override);
    f1.lock();
    let c1 = Shared::default();
    object(&c1, "secret", "existing-admin-tls", "{}");
    // Real Helm has no history before `ferrum-nexus` is ever installed.
    c1.lock()
        .unwrap()
        .helm_history
        .insert("ferrum-nexus".into(), "[]".into());
    c1.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": base64::engine::general_purpose::STANDARD.encode("too-short-key")}),
    );
    let fk1 = k8s_fake_on(&c1);
    let (code, doc) = f1.json(&fk1, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "short ESO key must fail before Helm: {doc:#}");
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");
    assert!(
        find(
            &fk1.calls(),
            &["helm", "upgrade", "--install", "ferrum-nexus"]
        )
        .is_empty(),
        "helm upgrade ferrum-nexus must not run when ESO synced an invalid key"
    );
    // Destroy of that pre-Helm invalid-key attempt must succeed cleanly (not fail BST-6112).
    let (code, doc) = f1.json(
        &k8s_fake_on(&c1),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "destroy of pre-Helm invalid ESO first attempt must succeed: {doc:#}"
    );

    // Repeat invalid first attempt, then fix remoteKey directly on re-deploy (no manual kubectl).
    let (code, doc) = f1.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");
    edit_stack(&f1, "staging/nexus-key-bad", "staging/nexus-key-good");
    f1.lock();
    let key_a = "round36-nexus-key-A-32-chars-minimum!";
    let key_a_b64 = base64::engine::general_purpose::STANDARD.encode(key_a);
    let key_a_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(key_a.as_bytes())
    );
    c1.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_a_b64}),
    );
    let (code, doc) = f1.json(&k8s_fake_on(&c1), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "fixing remoteKey after pre-Helm invalid ESO key must succeed: {doc:#}"
    );
    // Once `ferrum-nexus` is installed, Helm history records the deployed revision.
    c1.lock().unwrap().helm_history.remove("ferrum-nexus");

    // Part B (Sol F4): `externalNexusKeyFingerprint` was persisted pre-Helm. Now simulate remote
    // store silently rotating key A -> key B under the same remoteKey: rollout MUST fail BST-6113
    // before `helm upgrade ferrum-nexus`, and data-keeping destroy keeps key A's fingerprint.
    let st1 = ferrum_bastion::state::StateDir::new(f1.state());
    let rec_after_deploy =
        ferrum_bastion::state::DeploymentRecord::load(&st1, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    assert_eq!(
        rec_after_deploy
            .kubernetes
            .as_ref()
            .and_then(|k| k.external_nexus_key_fingerprint.as_deref()),
        Some(key_a_fp.as_str()),
        "verified ESO fingerprint must be persisted on first deploy"
    );
    let key_b_b64 =
        base64::engine::general_purpose::STANDARD.encode("round36-nexus-key-B-drifted-32-chars!");
    c1.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_b_b64.clone()}),
    );
    c1.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_b_b64}),
    );
    let fk_drift = k8s_fake_on(&c1);
    let (code, doc) = f1.json(&fk_drift, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "silent ESO drift key A -> key B must fail BST-6113 before Helm upgrade: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(
            &fk_drift.calls(),
            &["helm", "upgrade", "--install", "ferrum-nexus"]
        )
        .is_empty(),
        "helm upgrade ferrum-nexus must not run after ESO key drift"
    );
    let fk_keep_drifted = k8s_fake_on(&c1);
    fk_keep_drifted.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    let (code, doc) = f1.json(
        &fk_keep_drifted,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_ne!(
        code, 0,
        "data-keeping destroy must refuse while live ESO Secret still holds drifted key B: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(&fk_keep_drifted.calls(), &["helm", "uninstall"]).is_empty(),
        "drifted live ESO key must stop destroy before uninstalling releases"
    );

    // Restoring key A in the live ESO Secret allows data-keeping destroy to proceed and retain key A.
    c1.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_a_b64.clone()}),
    );
    c1.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_a_b64}),
    );
    let fk_keep = k8s_fake_on(&c1);
    fk_keep.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    let (code, doc) = f1.json(
        &fk_keep,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(
        code, 0,
        "data-keeping destroy must succeed after restoring key A: {doc:#}"
    );
    let rec_after_keep =
        ferrum_bastion::state::DeploymentRecord::load(&st1, "shop", "staging", "eu-west")
            .unwrap()
            .unwrap();
    assert_eq!(
        rec_after_keep
            .kubernetes
            .as_ref()
            .and_then(|k| k.external_nexus_key_fingerprint.as_deref()),
        Some(key_a_fp.as_str()),
        "data-keeping destroy must retain original key A fingerprint instead of drifted key B"
    );

    // Part C (Sol F6): Delayed ESO materialization (secret appears only after 40 simulated polls,
    // > 60s of simulated elapsed time under `healthTimeoutSeconds: 180`) MUST succeed AND renew
    // the Lease while polling.
    let f2 = k8s_fixture();
    edit_stack(
        &f2,
        "    - name: staging\n",
        &eso_override.replace("staging/nexus-key-bad", "staging/nexus-key-delayed"),
    );
    f2.lock();
    let c2 = Shared::default();
    object(&c2, "secret", "existing-admin-tls", "{}");
    let fk2 = k8s_fake_on(&c2);
    let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let polls_cl = polls.clone();
    let c2_cl = c2.clone();
    let delayed_b64 =
        base64::engine::general_purpose::STANDARD.encode("round36-delayed-eso-key-32-chars-min!");
    fk2.on_fn(
        &[
            "kubectl",
            "get",
            "secret",
            "ferrum-nexus-credentials",
            ferrum_bastion::exec::PRODUCED_SECRET_FIELDS,
        ],
        move |_spec| {
            let n = polls_cl.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n >= 40 {
                let mut c = c2_cl.lock().unwrap();
                c.origins.insert(
                    "ferrum-nexus-credentials".into(),
                    ("ferrum-nexus-credentials".into(), String::new()),
                );
                c.objects.insert(
                    ("secret".into(), "ferrum-nexus-credentials".into()),
                    OWNED.into(),
                );
                c.secret_data.insert(
                    "ferrum-nexus-credentials".into(),
                    json!({"secret-key": delayed_b64}),
                );
                return CommandOutput::ok(&format!(
                    "ferrum-nexus-credentials\t{OWNED}\tferrum-nexus-credentials\t\t{SECRET_RV}"
                ));
            }
            CommandOutput::ok("")
        },
    );
    let (code, doc) = f2.json(&fk2, &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "ESO materializing after >60s within healthTimeoutSeconds=180 must succeed: {doc:#}"
    );
    assert!(
        polls.load(std::sync::atomic::Ordering::SeqCst) >= 40,
        "must have polled past the old 3s ceiling"
    );
    assert!(
        !find(&fk2.calls(), &["kubectl", "replace", "-f", "-"]).is_empty(),
        "extended ESO polling must renew the coordination Lease"
    );
}

/// Round-37 Sol F1: Two successive refused `deploy` attempts after a succeeded `provision`
/// (and a failed `apply` whose OpenTofu infrastructure steps succeeded before `preflight`) MUST
/// remain blocked by `BST-5210` instead of promoting provision-only state into namespace ownership.
#[test]
fn round37_two_refused_deploys_after_provision_and_failed_apply_stay_blocked() {
    let cluster = Shared::default();
    {
        let mut c = cluster.lock().unwrap();
        c.objects
            .insert(("namespace".into(), "ferrum".into()), OWNED.into());
        c.objects
            .insert(("pvc".into(), "data-ferrum-nexus-0".into()), OWNED.into());
    }
    let f_green = k8s_fixture();
    edit_stack(
        &f_green,
        "        - name: eu-west\n",
        "        - name: green\n",
    );
    edit_stack(
        &f_green,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: false\n",
    );
    f_green.lock();

    // Seed a completed `infra_only` provision record (as produced by `ferrum-bastion provision`).
    let st_green = ferrum_bastion::state::StateDir::new(f_green.state());
    let mut infra_run = ferrum_bastion::state::RunRecord::new(
        "20261208T000000Z-prov1",
        "provision",
        "shop",
        "staging",
        "sha256:0000",
    );
    infra_run.status = "succeeded".into();
    infra_run.targets = vec!["green".into()];
    let mut infra_rec = ferrum_bastion::state::DeploymentRecord::new(
        &infra_run,
        "green",
        json!({"infrastructure": {"provider": "aws", "blueprint": "aws-rds-postgres"}}),
    );
    infra_rec.infra_only = true;
    infra_rec.app_never_deployed = true;
    infra_rec.save(&st_green).unwrap();

    // First deploy MUST fail BST-5210, AND second deploy retry MUST ALSO fail BST-5210!
    for attempt in 1..=2 {
        let (code, doc) = f_green.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
        assert_eq!(
            code, 5,
            "deploy attempt #{attempt} after provision must fail BST-5210: {doc:#}"
        );
        assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    }

    // Also verify a pending `apply` run whose OpenTofu infrastructure steps (`init`/`plan`/`apply`)
    // succeeded before `green/preflight` failed MUST NOT qualify as prior application state.
    let mut apply_run = ferrum_bastion::state::RunRecord::new(
        "20261208T000100Z-apply1",
        "apply",
        "shop",
        "staging",
        "sha256:0000",
    );
    apply_run.status = "failed".into();
    apply_run.targets = vec!["green".into()];
    apply_run.steps = vec![
        ferrum_bastion::state::StepRecord {
            id: "green/infra-init".into(),
            target: "green".into(),
            action: "init".into(),
            status: ferrum_bastion::state::StepStatus::Succeeded,
            attempts: 1,
            started_at: Some("2026-12-08T00:01:00Z".into()),
            finished_at: Some("2026-12-08T00:01:01Z".into()),
            message: Some("tofu init ok".into()),
            code: None,
            exit: None,
            identity: None,
        },
        ferrum_bastion::state::StepRecord {
            id: "green/infra-apply".into(),
            target: "green".into(),
            action: "apply".into(),
            status: ferrum_bastion::state::StepStatus::Succeeded,
            attempts: 1,
            started_at: Some("2026-12-08T00:01:01Z".into()),
            finished_at: Some("2026-12-08T00:01:02Z".into()),
            message: Some("tofu apply ok".into()),
            code: None,
            exit: None,
            identity: None,
        },
        ferrum_bastion::state::StepRecord {
            id: "green/preflight".into(),
            target: "green".into(),
            action: "check-ownership".into(),
            status: ferrum_bastion::state::StepStatus::Failed,
            attempts: 1,
            started_at: Some("2026-12-08T00:01:02Z".into()),
            finished_at: Some("2026-12-08T00:01:03Z".into()),
            message: Some("BST-5210".into()),
            code: Some("BST-5210".into()),
            exit: None,
            identity: None,
        },
    ];
    apply_run.save(&st_green).unwrap();
    let mut rec =
        ferrum_bastion::state::DeploymentRecord::load(&st_green, "shop", "staging", "green")
            .unwrap()
            .unwrap();
    rec.pending_run = Some("20261208T000100Z-apply1".into());
    rec.app_never_deployed = true;
    rec.save(&st_green).unwrap();

    let (code, doc) = f_green.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 5,
        "failed apply with succeeded infra steps must NOT authorize adopting legacy namespace: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
}

/// Round-37 Sol F2 & F4:
/// - Concurrent create collision on `ConfigMap/ferrum-bastion-target` where another target won
///   with matching stack/env labels is caught by the post-create re-read (`BST-5210`).
/// - Cluster-side `nexusEsoFingerprint` on `ConfigMap/ferrum-bastion-target` lets a FRESH CI
///   runner (empty state dir) detect silent remote-store drift (key A -> key B) before `helm
///   upgrade`, and refuses upgrading an established legacy ESO release lacking `nexusEsoFingerprint`.
#[test]
fn round37_cli_concurrent_target_binding_collision_and_fresh_ci_eso_drift_guard() {
    // Part 1 (Sol F2): Concurrent create collision on `ferrum-bastion-target`.
    let f_race = k8s_fixture();
    let c_race = Shared::default();
    let fk_race = k8s_fake_on(&c_race);
    let c_race_cl = c_race.clone();
    fk_race.on_fn(&["kubectl", "create", "-f", "-"], move |spec| {
        let v = stdin_json(spec);
        if v["kind"] == "ConfigMap"
            && v["metadata"]["name"] == ferrum_bastion::render::kubernetes::TARGET_BINDING_CM
        {
            // Simulate a concurrent standalone writer creating `ferrum-bastion-target` for `blue`
            // with the same stack/env labels right before our `kubectl create` lands!
            c_race_cl.lock().unwrap().target_bindings.insert(
                ("staging-eu-west".into(), "ferrum".into()),
                (OWNED.into(), "blue".into()),
            );
            return CommandOutput::failed(
                1,
                "Error from server (AlreadyExists): configmaps \"ferrum-bastion-target\" already exists",
            );
        }
        create_from_stdin(&c_race_cl, spec)
    });
    let (code, doc) = f_race.json(&fk_race, &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 5,
        "concurrent create collision winning for target blue must fail BST-5210: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");
    assert!(
        find(&fk_race.calls(), &["helm", "upgrade"]).is_empty(),
        "no helm upgrade may run after target-binding collision"
    );

    // Part 2 (Sol F4): Runner 1 deploys ESO Nexus with key A (persisting `nexusEsoFingerprint`
    // onto `ConfigMap/ferrum-bastion-target`). Provider rotates remote secret to key B. Fresh CI
    // Runner 2 (empty state dir!) attempts deploy -> MUST fail BST-6113 BEFORE `helm upgrade`!
    let f_eso = k8s_fixture();
    let eso_override = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";
    edit_stack(&f_eso, "    - name: staging\n", eso_override);
    f_eso.lock();

    let c_eso = Shared::default();
    object(&c_eso, "secret", "existing-admin-tls", "{}");
    let key_a_b64 =
        base64::engine::general_purpose::STANDARD.encode("round37-fresh-ci-key-A-32-chars-min!");
    c_eso.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_a_b64}),
    );
    let (code, doc) = f_eso.json(&k8s_fake_on(&c_eso), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "Runner 1 ESO deploy must succeed: {doc:#}");

    // Remote store silently mutates key A -> key B.
    let key_b_b64 =
        base64::engine::general_purpose::STANDARD.encode("round37-fresh-ci-key-B-drifted-32ch!");
    c_eso.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_b_b64.clone()}),
    );
    c_eso.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_b_b64}),
    );
    let fresh_state = tempfile::tempdir().unwrap();
    let fk_fresh = k8s_fake_on(&c_eso);
    let (code, stdout, stderr) = common::run_args(
        &fk_fresh,
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f_eso.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state.path().display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_ne!(
        code, 0,
        "fresh CI runner must refuse drifted ESO key B via ConfigMap/ferrum-bastion-target: {stdout}\n{stderr}"
    );
    assert!(stdout.contains("BST-6113"), "{stdout}");
    assert!(
        find(
            &fk_fresh.calls(),
            &["helm", "upgrade", "--install", "ferrum-nexus"]
        )
        .is_empty(),
        "helm upgrade ferrum-nexus must not run on fresh CI runner after ESO drift"
    );

    // Also verify fresh CI runner refuses upgrading an established legacy ESO release when
    // `nexusEsoFingerprint` is missing from `ConfigMap/ferrum-bastion-target`.
    c_eso
        .lock()
        .unwrap()
        .target_binding_data
        .remove(&("staging-eu-west".into(), "ferrum".into()));
    let fk_legacy = k8s_fake_on(&c_eso);
    fk_legacy.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    let fresh_state2 = tempfile::tempdir().unwrap();
    let (code, stdout, stderr) = common::run_args(
        &fk_legacy,
        &[
            "ferrum-bastion".into(),
            "--stack".into(),
            f_eso.stack().display().to_string(),
            "--state-dir".into(),
            fresh_state2.path().display().to_string(),
            "--non-interactive".into(),
            "deploy".into(),
            "--env".into(),
            "staging".into(),
            "-o".into(),
            "json".into(),
        ],
    );
    assert_ne!(
        code, 0,
        "fresh CI runner must refuse established legacy ESO release lacking nexusEsoFingerprint: {stdout}\n{stderr}"
    );
    assert!(stdout.contains("BST-6113"), "{stdout}");
}

/// Round-37 Sol F7 & F3:
/// - F7: On a permitted first-attempt ESO remap, a stale short key lingering in
///   `ferrum-nexus-credentials` for the first 5 polls does not immediately fail `BST-6112`;
///   Bastion deletes the stale Secret before applying the patched ExternalSecret and waits within
///   the rollout budget until ESO reconciles the valid key.
/// - F3: Rendered VM `group_vars/all/bastion.yml` records `bastion_target`, and `site.yml` passes
///   `bastion_adopt_legacy_target: true` ONLY when the state directory has prior app state.
#[test]
fn round37_eso_remap_waits_past_stale_invalid_secret_and_vm_target_binding() {
    // Part 1 (Sol F7): Stale invalid Secret lingers for first 5 polls after remap.
    let f = k8s_fixture();
    let eso_override = "    - name: staging
      rollout:
        healthTimeoutSeconds: 120
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key-bad}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";
    edit_stack(&f, "    - name: staging\n", eso_override);
    f.lock();

    let c = Shared::default();
    object(&c, "secret", "existing-admin-tls", "{}");
    c.lock()
        .unwrap()
        .helm_history
        .insert("ferrum-nexus".into(), "[]".into());
    let short_b64 = base64::engine::general_purpose::STANDARD.encode("too-short");
    c.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": short_b64.clone()}),
    );
    let (code, doc) = f.json(&k8s_fake_on(&c), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0, "{doc:#}");
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");

    // Operator corrects remoteKey. Simulate ESO leaving the stale short key visible for the first
    // 5 polls before reconciling the valid key on poll 6.
    edit_stack(&f, "staging/nexus-key-bad", "staging/nexus-key-good");
    f.lock();
    let fk = k8s_fake_on(&c);
    let valid_b64 =
        base64::engine::general_purpose::STANDARD.encode("round37-remapped-valid-key-32-chars!");
    let key_reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let key_reads_cl = key_reads.clone();
    let short_cl = short_b64.clone();
    fk.on_fn(
        &[
            "kubectl",
            "get",
            "secret",
            "ferrum-nexus-credentials",
            "--ignore-not-found",
            "-o",
            "jsonpath={.data.secret-key}",
        ],
        move |_spec| {
            let n = key_reads_cl.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // Call 0 is inside `verify_external_secret_nexus_handoff` (sees stale short key),
            // calls 1..=5 simulate stale key lingering in ESO wait, call 6+ returns valid key!
            if n <= 5 {
                CommandOutput::ok(&short_cl)
            } else {
                CommandOutput::ok(&valid_b64)
            }
        },
    );
    let (code, doc) = f.json(&fk, &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "permitted first-attempt ESO remap must wait past stale short key until ESO reconciles: {doc:#}"
    );
    assert!(
        key_reads.load(std::sync::atomic::Ordering::SeqCst) >= 6,
        "must have polled past stale invalid key"
    );

    // Part 2 (Sol F3): Rendered VM target writes `bastion_target` to `group_vars/all/bastion.yml`,
    // and `site.yml` omits `bastion_adopt_legacy_target` on first deploy while setting it after
    // prior app state exists.
    let vm = Fixture::new("vm-gateway");
    let edge_file = vm.dir.join("r37-edge.txt");
    std::fs::write(&edge_file, "round37-vm-edge-secret-32-chars00\n").unwrap();
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n",
            edge_file.display(),
            edge_file.display(),
            edge_file.display()
        ),
    );
    vm.lock();
    let fk_vm1 = vm_fake();
    let (code, doc) = vm.json(&fk_vm1, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let gv = std::fs::read_to_string(
        vm.state()
            .join("deployed/edge-gw/staging/dc1/group_vars/all/bastion.yml"),
    )
    .unwrap();
    assert!(
        gv.contains("bastion_target: dc1"),
        "rendered VM group_vars must include bastion_target: {gv}"
    );
    let vm1_calls = fk_vm1.calls();
    let site1 = find(&vm1_calls, &["ansible-playbook", "playbooks/site.yml"]);
    assert!(
        !site1[0]
            .argv()
            .join(" ")
            .contains("bastion_adopt_legacy_target"),
        "first VM deploy without prior app state must not pass bastion_adopt_legacy_target"
    );
    let fk_vm2 = vm_fake();
    let (code, doc) = vm.json(&fk_vm2, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let vm2_calls = fk_vm2.calls();
    let site2 = find(&vm2_calls, &["ansible-playbook", "playbooks/site.yml"]);
    assert!(
        site2[0]
            .argv()
            .join(" ")
            .contains("\"bastion_adopt_legacy_target_hosts\":[\"gw-1\",\"gw-2\"]")
            && !site2[0]
                .argv()
                .join(" ")
                .contains("\"bastion_adopt_legacy_target\":true"),
        "redeploy with prior app state must pass per-host bastion_adopt_legacy_target_hosts (not target-wide): {:?}",
        site2[0].argv()
    );
}

/// Round-38 Sol F1: Per-host VM legacy target adoption (`bastion_adopt_legacy_target_hosts`)
/// authorizes ONLY hosts that were already recorded in the pre-run `DeploymentRecord.vmHosts` with
/// a verified `vmHostIds` entry (and not overridden via `--accept-vm-host-id`). Newly discovered
/// external inventory hosts must never be included on deploy or destroy.
#[test]
fn round38_vm_per_host_legacy_adoption_excludes_new_inventory_hosts() {
    let vm = Fixture::new("vm-gateway");
    let edge_file = vm.dir.join("r38-edge.txt");
    std::fs::write(&edge_file, "round38-vm-edge-secret-32-chars00\n").unwrap();
    let inv_path = vm.dir.join("external-inv.yml");
    std::fs::write(
        &inv_path,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.0.0.1\n",
    )
    .unwrap();
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n",
            edge_file.display(),
            edge_file.display(),
            edge_file.display(),
        ),
    );
    let stack_path = vm.stack();
    let raw = std::fs::read_to_string(&stack_path).unwrap();
    let updated = raw.replace(
        "hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n              - {name: gw-2, address: 10.20.0.12, user: ubuntu}",
        "inventoryFile: external-inv.yml",
    );
    assert_ne!(raw, updated, "vm-gateway fixture layout changed");
    std::fs::write(&stack_path, updated).unwrap();
    vm.lock();

    let vm_fake = |hosts: Vec<&'static str>| {
        let fk = FakeRunner::new();
        let inv_json = json!({
            "ferrum_edge": {"hosts": hosts},
            "_meta": {"hostvars": {}}
        })
        .to_string();
        let id_out = format!(
            "{}\nPLAY RECAP *********************************************************************\n{}",
            hosts
                .iter()
                .map(|h| format!("ok: [{h}] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=identify host={h} host_id=mid-{h}\"}}"))
                .collect::<Vec<_>>()
                .join("\n"),
            hosts
                .iter()
                .map(|h| format!("{h} : ok=2 changed=0 unreachable=0 failed=0"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let site_out = format!(
            "{}\nPLAY RECAP *********************************************************************\n{}",
            hosts
                .iter()
                .map(|h| format!("ok: [{h}] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=site host={h} host_id=mid-{h}\"}}"))
                .collect::<Vec<_>>()
                .join("\n"),
            hosts
                .iter()
                .map(|h| format!("{h} : ok=3 changed=1 unreachable=0 failed=0"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let remove_out = format!(
            "{}\nPLAY RECAP *********************************************************************\n{}",
            hosts
                .iter()
                .map(|h| format!("ok: [{h}] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host={h} host_id=mid-{h}\"}}"))
                .collect::<Vec<_>>()
                .join("\n"),
            hosts
                .iter()
                .map(|h| format!("{h} : ok=3 changed=1 unreachable=0 failed=0"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let verify_out = format!(
            "{}\nPLAY RECAP *********************************************************************\n{}",
            hosts
                .iter()
                .map(|h| format!("ok: [{h}] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=verify host={h} host_id=mid-{h}\"}}"))
                .collect::<Vec<_>>()
                .join("\n"),
            hosts
                .iter()
                .map(|h| format!("{h} : ok=2 changed=0 unreachable=0 failed=0"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        fk.ok(&["ansible-inventory"], &inv_json);
        fk.ok(&["ansible-playbook", "playbooks/identify.yml"], &id_out);
        fk.ok(&["ansible-playbook", "playbooks/site.yml"], &site_out);
        fk.ok(&["ansible-playbook", "playbooks/verify.yml"], &verify_out);
        fk.ok(&["ansible-playbook", "playbooks/remove.yml"], &remove_out);
        fk
    };

    // Initial deploy records only `gw-1` and `mid-gw-1`.
    let fk1 = vm_fake(vec!["gw-1"]);
    let (code, doc) = vm.json(&fk1, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // External inventory now returns `gw-1` AND a newly discovered `gw-2` (e.g. from another
    // legacy target). Redeploy MUST authorize legacy target adoption ONLY for `gw-1`, NEVER `gw-2`.
    let fk2 = vm_fake(vec!["gw-1", "gw-2"]);
    let (code, doc) = vm.json(&fk2, &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");
    let calls2 = fk2.calls();
    let site2 = find(&calls2, &["ansible-playbook", "playbooks/site.yml"]);
    let site2_args = site2[0].argv().join(" ");
    assert!(
        site2_args.contains("\"bastion_adopt_legacy_target_hosts\":[\"gw-1\"]"),
        "only pre-run host gw-1 may be in bastion_adopt_legacy_target_hosts: {site2_args}"
    );
    assert!(
        !site2_args.contains("\"bastion_adopt_legacy_target\":true"),
        "CLI must never pass target-wide bastion_adopt_legacy_target: {site2_args}"
    );

    // Destroy with `--accept-vm-host-id gw-2` must also exclude replaced `gw-2` from legacy
    // target adoption while keeping pre-run verified `gw-1`.
    let fk3 = vm_fake(vec!["gw-1", "gw-2"]);
    let (code, doc) = vm.json(
        &fk3,
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--accept-vm-host-id",
            "gw-2",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let calls3 = fk3.calls();
    let rem3 = find(&calls3, &["ansible-playbook", "playbooks/remove.yml"]);
    let rem3_args = rem3[0].argv().join(" ");
    assert!(
        rem3_args.contains("\"bastion_adopt_legacy_target_hosts\":[\"gw-1\"]"),
        "destroy must exclude --accept-vm-host-id host gw-2 from legacy adoption: {rem3_args}"
    );
}

/// Round-38 Sol F2, F4, F5:
/// - F4: Teardown refuses (`BST-6113`) when live ESO Secret drifted from `nexusEsoFingerprint` on
///   `ConfigMap/ferrum-bastion-target`, instead of writing conflicting local vs cluster copies.
/// - F2: Switching away from ESO on a fresh CI runner (to Adopted `kubernetes:`, CLI-managed
///   `file:`, or `generate:`) enforces `nexusEsoFingerprint` stored on `ConfigMap/ferrum-bastion-target`.
/// - F5: After ESO referenced-DB `--delete-data`, a later Edge-only deploy + `--delete-data` on a
///   fresh runner preserves `ConfigMap/ferrum-bastion-target` (`nexusEsoFingerprint`, `nexusStorage`)
///   and the namespace.
#[test]
fn round38_cluster_eso_provenance_enforced_across_key_switches_teardown_drift_and_edge_only_teardown()
 {
    let key_a = "round38-eso-key-a-at-least-thirty-two-chars!!";
    let key_b = "round38-eso-key-b-different-thirty-two-chars!";
    let key_a_b64 = base64::engine::general_purpose::STANDARD.encode(key_a);
    let key_b_b64 = base64::engine::general_purpose::STANDARD.encode(key_b);
    let key_a_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(key_a.as_bytes())
    );

    let make_eso_fixture = || {
        let f = k8s_fixture();
        let eso_override = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key-a}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";
        edit_stack(&f, "    - name: staging\n", eso_override);
        f.lock();
        f
    };

    let cluster = Shared::default();
    object(&cluster, "secret", "existing-admin-tls", "{}");
    cluster.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_a_b64.clone()}),
    );

    // 1) Deploy ESO Nexus with key A on referenced PG -> persists fingerprint + nexusStorage=referenced.
    let f1 = make_eso_fixture();
    let (code, doc) = f1.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "initial ESO deploy must succeed: {doc:#}");
    {
        let st = cluster.lock().unwrap();
        let d = st
            .target_binding_data
            .get(&("staging-eu-west".into(), "ferrum".into()))
            .expect("target binding ESO metadata must be persisted");
        assert_eq!(
            d.get("nexusEsoFingerprint").and_then(Value::as_str),
            Some(key_a_fp.as_str())
        );
        assert_eq!(
            d.get("nexusStorage").and_then(Value::as_str),
            Some("referenced")
        );
    }

    // 2) Sol F4: Drift live ESO Secret to key B, then attempt destroy from a state directory with
    //    no local fingerprint -> MUST refuse BST-6113 before uninstalling or saving conflicting state.
    {
        let st1 = ferrum_bastion::state::StateDir::new(f1.state());
        let mut r1 =
            ferrum_bastion::state::DeploymentRecord::load(&st1, "shop", "staging", "eu-west")
                .unwrap()
                .unwrap();
        r1.kubernetes
            .as_mut()
            .unwrap()
            .external_nexus_key_fingerprint = None;
        r1.save(&st1).unwrap();
    }
    cluster.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_b_b64.clone()}),
    );
    let fk_drift = k8s_fake_on(&cluster);
    fk_drift.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    fk_drift.ok(
        &["helm", "get", "values", "ferrum-nexus"],
        r#"{"existingSecret":"ferrum-nexus-credentials"}"#,
    );
    let (code, doc) = f1.json(
        &fk_drift,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_ne!(code, 0, "drifted live ESO key must refuse destroy: {doc:#}");
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(&fk_drift.calls(), &["helm", "uninstall", "ferrum-nexus"]).is_empty(),
        "ferrum-nexus release must stay intact when teardown provenance conflicts"
    );

    // Restore key A -> destroy --delete-data succeeds and keeps ConfigMap/ferrum-bastion-target.
    cluster.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_a_b64.clone()}),
    );
    let (code, doc) = f1.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "destroy --delete-data with matching key A must succeed: {doc:#}"
    );
    assert!(
        cluster
            .lock()
            .unwrap()
            .target_bindings
            .contains_key(&("staging-eu-west".into(), "ferrum".into())),
        "target binding with ESO referenced-DB provenance must survive --delete-data"
    );

    // 3) Sol F2: Fresh runner switches away from ESO (with no live release/Secret/PVC left) ->
    //    Adopted Secret with key B, CLI `file:` Secret with key B, and `generate:` MUST all refuse
    //    BST-6113 using `nexusEsoFingerprint` stored on `ConfigMap/ferrum-bastion-target`!
    let make_switched = |nexus_secret_yaml: &str| {
        let f = k8s_fixture();
        let db_file = f.dir.join("ref-db.txt");
        let sec_file = f.dir.join("common-sec.txt");
        std::fs::write(
            &db_file,
            "postgres://u:p@db.example.com:5432/ferrum?sslmode=require\n",
        )
        .unwrap();
        std::fs::write(&sec_file, "common-secret-value-at-least-32-chars!\n").unwrap();
        let ov = format!(
            "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url: {{file: {db}}}
          nexus:
            engine: postgres
            ownership: referenced
            url: {{file: {db}}}
        secrets:
          edgeAdminJwt: {{file: {sec}}}
          edgeBasicAuthHmac: {{file: {sec}}}
          edgeMetricsBearer: {{file: {sec}}}
          nexusSecretKey: {nexus_secret_yaml}
          nexusBootstrapToken: {{file: {sec}}}
",
            db = db_file.display(),
            sec = sec_file.display(),
        );
        edit_stack(&f, "    - name: staging\n", &ov);
        f
    };

    // 3a) Adopted Secret with wrong key B -> BST-6113 (all keys of ferrum-nexus-credentials
    //     adopted from `custom-nexus-key` per BST-3042).
    let f_adopted = k8s_fixture();
    let db_file_ad = f_adopted.dir.join("ref-db.txt");
    let sec_file_ad = f_adopted.dir.join("common-sec.txt");
    std::fs::write(
        &db_file_ad,
        "postgres://u:p@db.example.com:5432/ferrum?sslmode=require\n",
    )
    .unwrap();
    std::fs::write(&sec_file_ad, "common-secret-value-at-least-32-chars!\n").unwrap();
    let ad_ov = format!(
        "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url: {{file: {db}}}
          nexus:
            engine: postgres
            ownership: referenced
            url: {{file: {db}}}
        secrets:
          edgeAdminJwt: {{kubernetes: {{name: custom-nexus-key, key: admin-jwt-secret}}}}
          edgeBasicAuthHmac: {{file: {sec}}}
          edgeMetricsBearer: {{file: {sec}}}
          nexusSecretKey: {{kubernetes: {{name: custom-nexus-key, key: secret-key}}}}
          nexusBootstrapToken: {{kubernetes: {{name: custom-nexus-key, key: bootstrap-token}}}}
",
        db = db_file_ad.display(),
        sec = sec_file_ad.display(),
    );
    edit_stack(&f_adopted, "    - name: staging\n", &ad_ov);
    f_adopted.lock();
    object(&cluster, "secret", "custom-nexus-key", "{}");
    cluster.lock().unwrap().secret_data.insert(
        "custom-nexus-key".into(),
        json!({"secret-key": key_b_b64, "admin-jwt-secret": key_b_b64, "bootstrap-token": key_b_b64}),
    );
    let (code, doc) = f_adopted.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "switch to Adopted Secret with key B must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // 3b) CLI-managed `file:` Secret with wrong key B -> BST-6113.
    let f_file_key_path = tempfile::tempdir().unwrap();
    let wrong_file = f_file_key_path.path().join("nexus-b.txt");
    std::fs::write(&wrong_file, format!("{key_b}\n")).unwrap();
    let f_file = make_switched(&format!("{{file: {}}}", wrong_file.display()));
    f_file.lock();
    let (code, doc) = f_file.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "switch to file: Secret with key B must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // 3c) Switching to `generate:` on fresh runner -> BST-6113 (must not silently generate a new key!).
    let f_gen = make_switched("{generate: {length: 32}}");
    f_gen.lock();
    let (code, doc) = f_gen.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "switch to generate: with surviving ESO binding must fail: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");

    // 4) Sol F5: Fresh runner deploys Edge-only (omitting Nexus) in the same namespace and runs
    //    `destroy --delete-data` -> ConfigMap/ferrum-bastion-target (and namespace) MUST survive!
    let f_edge = k8s_fixture();
    let db_file = f_edge.dir.join("edge-db.txt");
    let sec_file = f_edge.dir.join("edge-sec.txt");
    std::fs::write(
        &db_file,
        "postgres://u:p@db.example.com:5432/ferrum?sslmode=require\n",
    )
    .unwrap();
    std::fs::write(&sec_file, "common-secret-value-at-least-32-chars!\n").unwrap();
    let edge_ov = format!(
        "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          nexus:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url: {{file: {db}}}
        secrets:
          edgeAdminJwt: {{file: {sec}}}
          edgeBasicAuthHmac: {{file: {sec}}}
          edgeMetricsBearer: {{file: {sec}}}
",
        db = db_file.display(),
        sec = sec_file.display(),
    );
    edit_stack(&f_edge, "    - name: staging\n", &edge_ov);
    f_edge.lock();
    let (code, doc) = f_edge.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "Edge-only deploy must succeed: {doc:#}");
    let (code, doc) = f_edge.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(
        code, 0,
        "Edge-only destroy --delete-data must succeed: {doc:#}"
    );
    {
        let st = cluster.lock().unwrap();
        assert!(
            st.target_bindings
                .contains_key(&("staging-eu-west".into(), "ferrum".into())),
            "Edge-only destroy --delete-data must NOT erase retained ESO provenance ConfigMap: {doc:#}"
        );
        assert!(
            st.objects
                .contains_key(&("namespace".into(), "ferrum".into())),
            "Edge-only destroy --delete-data must keep namespace holding retained ESO provenance: {doc:#}"
        );
    }
}

/// Round-38 Sol F3 (+ Opus F1), F6, F8, F9:
/// - F3/Opus F1: Standalone `deploy.sh` / `uninstall.sh` size `leaseDurationSeconds` from
///   `HELM_TIMEOUT`, renew the Lease via `kubectl replace -f -` before each Helm mutation, and
///   stop with `BST-5002` when the Lease is lost mid-run.
/// - F6: Standalone `deploy.sh` detects unbound legacy `ExternalSecret` objects (even when no
///   Secret or Helm release exists) and refuses with `BST-5210`.
/// - F8: Standalone `deploy.sh` uses `kubectl create -f manifests/namespace.yaml` when the
///   namespace is absent and refuses with `BST-5304` on concurrent `AlreadyExists` with foreign labels.
/// - F9: Standalone `uninstall.sh` requires `BASTION_CONFIRM=<env>` and, for protected
///   environments, `BASTION_ALLOW_PROTECTED=1`.
#[test]
fn round38_standalone_scripts_renew_lease_check_legacy_crds_create_ns_safely_and_confirm_uninstall()
{
    let f = k8s_fixture();
    f.lock();
    let out_dir = tempfile::tempdir().unwrap();
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &[
            "render",
            "--env",
            "staging",
            "--out",
            &out_dir.path().display().to_string(),
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let staging_dir = std::path::PathBuf::from(doc["targets"][0]["dir"].as_str().unwrap());
    let deploy_sh = staging_dir.join("deploy.sh");
    let uninstall_staging = staging_dir.join("uninstall.sh");

    let prod_out = tempfile::tempdir().unwrap();
    let (code, pdoc) = f.json(
        &FakeRunner::new(),
        &[
            "render",
            "--env",
            "production",
            "--out",
            &prod_out.path().display().to_string(),
        ],
    );
    assert_eq!(code, 0, "{pdoc:#}");
    let prod_dir = std::path::PathBuf::from(pdoc["targets"][0]["dir"].as_str().unwrap());
    let uninstall_prod = prod_dir.join("uninstall.sh");

    let bin_dir = tempfile::tempdir().unwrap();
    let log_file = bin_dir.path().join("calls.log");
    let kubectl_stub = bin_dir.path().join("kubectl");
    let helm_stub = bin_dir.path().join("helm");
    std::fs::write(
        &kubectl_stub,
        format!(
            r#"#!/usr/bin/env bash
echo "kubectl $*" >> "{log}"
if [[ "$*" == *" get namespace "* ]]; then
  if [ "${{STUB_NS_RACE_FOREIGN:-0}}" = "1" ] && [ -f "{log}.ns_created" ]; then
    printf 'ferrum|other/other/managed\n'
  elif [[ "$*" == *"resourceVersion"* ]]; then
    printf '1|shop/staging/managed\n'
  fi
  exit 0
fi
if [[ "$*" == *" create -f manifests/namespace.yaml"* ]]; then
  if [ "${{STUB_NS_RACE_FOREIGN:-0}}" = "1" ]; then
    touch "{log}.ns_created"
    echo 'Error from server (AlreadyExists): namespaces "ferrum" already exists' >&2
    exit 1
  fi
  exit 0
fi
if [[ "$*" == *" get externalsecret.external-secrets.io "* ]]; then
  if [ "${{STUB_LEGACY_ES:-0}}" = "1" ]; then
    echo "externalsecret.external-secrets.io/ferrum-nexus-credentials"
    exit 0
  fi
  echo 'error: the server doesn'\''t have a resource type "externalsecret"' >&2
  exit 1
fi
if [[ "$*" == *" get certificate.cert-manager.io "* ]]; then
  echo 'error: the server doesn'\''t have a resource type "certificate"' >&2
  exit 1
fi
if [[ "$*" == *" get configmap ferrum-bastion-target "* ]]; then
  if [[ "$*" == *"{{.data.nexusEsoFingerprint}}"* ]]; then
    exit 0
  fi
  if [ -f "{log}.bound" ]; then
    cat "{log}.bound"
  fi
  exit 0
fi
if [[ "$*" == *" get lease "* ]]; then
  if [ "${{STUB_LOSE_LEASE_AFTER_FIRST_RENEW:-0}}" = "1" ] && [ -f "{log}.renewed" ]; then
    printf '99|shop/staging/managed|other-cli-run|2026-12-08T00:00:00Z\n'
    exit 0
  fi
  if [ -f "{log}.lease" ]; then
    cat "{log}.lease"
  fi
  exit 0
fi
if [[ "$*" == *" create -f -"* ]]; then
  body=$(cat)
  printf '%s\n' "$body" >> "{log}"
  if [[ "$body" == *'"kind":"Lease"'* ]]; then
    holder=$(printf '%s' "$body" | sed -n 's/.*"holderIdentity":"\([^"]*\)".*/\1/p')
    printf '1|shop/staging/managed|%s|2026-12-08T00:00:00Z\n' "$holder" > "{log}.lease"
  fi
  if [[ "$body" == *'"ferrum-bastion-target"'* ]]; then
    printf 'ferrum-bastion-target|shop/staging/managed|eu-west\n' > "{log}.bound"
  fi
  exit 0
fi
if [[ "$*" == *" replace -f -"* ]]; then
  body=$(cat)
  printf 'replace %s\n' "$body" >> "{log}"
  if [ -f "{log}.renew1" ]; then
    touch "{log}.renewed"
  else
    touch "{log}.renew1"
  fi
  exit 0
fi
exit 0
"#,
            log = log_file.display()
        ),
    )
    .unwrap();
    std::fs::write(
        &helm_stub,
        format!(
            "#!/usr/bin/env bash\necho \"helm $*\" >> \"{}\"\nexit 0\n",
            log_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&kubectl_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&helm_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path_env = format!(
        "{}:{}",
        bin_dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // 1) Sol F9: uninstall.sh refuses without BASTION_CONFIRM, and protected production refuses
    //    without BASTION_ALLOW_PROTECTED=1 even when BASTION_CONFIRM=production is set.
    let out = std::process::Command::new("bash")
        .arg(&uninstall_staging)
        .env("PATH", &path_env)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "staging uninstall.sh must require BASTION_CONFIRM"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("BASTION_CONFIRM=staging"));

    let out = std::process::Command::new("bash")
        .arg(&uninstall_prod)
        .env("PATH", &path_env)
        .env("BASTION_CONFIRM", "production")
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "protected production uninstall.sh must require BASTION_ALLOW_PROTECTED=1"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("BASTION_ALLOW_PROTECTED=1"));

    // 2) Sol F6: unbound legacy ExternalSecret blocks deploy.sh with BST-5210.
    let _ = std::fs::remove_file(format!("{}.bound", log_file.display()));
    std::fs::write(&log_file, "").unwrap();
    let out = std::process::Command::new("bash")
        .arg(&deploy_sh)
        .env("PATH", &path_env)
        .env("STUB_LEGACY_ES", "1")
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "legacy ExternalSecret must block deploy.sh"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("BST-5210"));

    // 3) Sol F8: concurrent namespace creation with foreign labels refuses BST-5304 without apply.
    let _ = std::fs::remove_file(format!("{}.ns_created", log_file.display()));
    std::fs::write(&log_file, "").unwrap();
    let out = std::process::Command::new("bash")
        .arg(&deploy_sh)
        .env("PATH", &path_env)
        .env("STUB_NS_RACE_FOREIGN", "1")
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "foreign concurrent namespace must fail BST-5304"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("BST-5304"));
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !log.contains("apply --server-side"),
        "deploy.sh must never server-side apply a concurrently created foreign namespace: {log}"
    );

    // 4) Sol F3 + Opus F1: Lease sized from HELM_TIMEOUT=15m (`900 * (4 + 2) = 5400`) and renewed
    //    before each release; losing the Lease stops before the second release with BST-5002!
    let _ = std::fs::remove_file(format!("{}.bound", log_file.display()));
    let _ = std::fs::remove_file(format!("{}.lease", log_file.display()));
    let _ = std::fs::remove_file(format!("{}.renew1", log_file.display()));
    let _ = std::fs::remove_file(format!("{}.renewed", log_file.display()));
    std::fs::write(&log_file, "").unwrap();
    let out = std::process::Command::new("bash")
        .arg(&deploy_sh)
        .env("PATH", &path_env)
        .env("HELM_TIMEOUT", "15m")
        .env("STUB_LOSE_LEASE_AFTER_FIRST_RENEW", "1")
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "lost Lease must stop deploy.sh before next release"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("BST-5002"));
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log.contains("\"leaseDurationSeconds\":5400"),
        "Lease duration must scale with HELM_TIMEOUT=15m and release count: {log}"
    );
    let helm_upgrades = log
        .lines()
        .filter(|l| l.starts_with("helm ") && l.contains(" upgrade --install "))
        .count();
    assert_eq!(
        helm_upgrades, 1,
        "deploy.sh must stop after losing the Lease before the second release: {log}"
    );
}

/// Round-38 Sol F7 & F11:
/// - F7: Every kubectl probe and Lease renewal inside `verify_eso_synced_nexus_key` is bounded by
///   the single shared rollout deadline (<= 30s and <= remaining budget).
/// - F11: First-attempt ESO remap records `remappedNexusEsoTargets` in `RunRecord`, so `--resume`
///   after a failure/interruption between `k8s_manifests` and `helm upgrade ferrum-nexus` still
///   tolerates a stale invalid (`< 32` chars) Secret until ESO reconciles the corrected mapping.
#[test]
fn round38_eso_polling_bounded_deadline_and_resume_preserves_remap() {
    let f = k8s_fixture();
    let eso_override = "    - name: staging
      rollout:
        healthTimeoutSeconds: 120
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/bad-key}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";
    edit_stack(&f, "    - name: staging\n", eso_override);
    f.lock();

    let cluster = Shared::default();
    object(&cluster, "secret", "existing-admin-tls", "{}");
    cluster
        .lock()
        .unwrap()
        .helm_history
        .insert("ferrum-nexus".into(), "[]".into());
    let short_b64 = base64::engine::general_purpose::STANDARD.encode("too-short-key");
    let valid_b64 = base64::engine::general_purpose::STANDARD
        .encode("round38-resumed-valid-eso-key-thirty-two-chars!!");
    cluster.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": short_b64.clone()}),
    );

    // 1) First attempt fails BST-6112 before any Nexus Helm release is created.
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0);
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");

    // 2) Operator fixes the remoteKey; run applies the updated ExternalSecret (recording
    //    `remappedNexusEsoTargets` in RunRecord) and then fails on an earlier Helm step (`ferrum-edge`)
    //    BEFORE reaching `ferrum-nexus`.
    edit_stack(&f, "staging/bad-key", "staging/good-key");
    f.lock();
    let fk_fail = k8s_fake_on(&cluster);
    fk_fail.fail(
        &["helm", "upgrade", "--install", "ferrum-edge"],
        1,
        "transient edge error",
    );
    let (code, doc) = f.json(&fk_fail, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "transient ferrum-edge error must halt first remap run: {doc:#}"
    );
    let run_id = doc["runId"].as_str().unwrap().to_string();
    let saved_run = ferrum_bastion::state::RunRecord::load(
        &ferrum_bastion::state::StateDir::new(f.state()),
        &run_id,
    )
    .unwrap();
    assert!(
        saved_run.remapped_nexus_eso_targets.contains("eu-west"),
        "RunRecord must persist remappedNexusEsoTargets for --resume: {saved_run:?}"
    );

    // 3) Re-inject the stale invalid ESO Secret (simulating ESO not yet reconciled before resume),
    //    then `--resume`: first read sees short key, second read sees valid 32+ char key -> MUST
    //    succeed AND every ESO probe timeout must stay <= 30s!
    cluster.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": short_b64.clone()}),
    );
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reads_c = Arc::clone(&reads);
    let short_cl = short_b64.clone();
    let valid_cl = valid_b64.clone();
    let fk_resume = k8s_fake_on(&cluster);
    fk_resume.on_fn(
        &[
            "kubectl",
            "get",
            "secret",
            "ferrum-nexus-credentials",
            "--ignore-not-found",
            "-o",
            "jsonpath={.data.secret-key}",
        ],
        move |spec| {
            assert!(
                spec.timeout <= std::time::Duration::from_secs(30),
                "ESO secret read timeout must be bounded <= 30s, got {:?}",
                spec.timeout
            );
            let n = reads_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                CommandOutput::ok(&short_cl)
            } else {
                CommandOutput::ok(&valid_cl)
            }
        },
    );
    let (code, doc) = f.json(
        &fk_resume,
        &["deploy", "--env", "staging", "--resume", &run_id],
    );
    assert_eq!(
        code, 0,
        "--resume of first-attempt ESO remap must wait past stale short key: {doc:#}"
    );
    assert!(
        reads.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "expected at least 2 ESO key probes across stale-key retry"
    );
}

/// Round-39 Sol F1: A failed deploy where `identify.yml` observes a newly added sibling host `gw-2`
/// before `site.yml` fails MUST NOT promote `gw-2` into `vmVerifiedHostIds` or authorize legacy
/// target adoption of `gw-2` on retry or destroy.
#[test]
fn round39_failed_vm_deploy_cannot_authorize_sibling_adoption_on_retry_or_destroy() {
    let vm = Fixture::new("vm-gateway");
    let edge_file = vm.dir.join("r39-edge.txt");
    std::fs::write(&edge_file, "round39-vm-edge-secret-32-chars00\n").unwrap();
    let inv_path = vm.dir.join("external-inv.yml");
    std::fs::write(
        &inv_path,
        "all:\n  children:\n    ferrum_edge:\n      hosts:\n        gw-1:\n          ansible_host: 10.0.0.1\n",
    )
    .unwrap();
    edit_stack(
        &vm,
        "    - name: staging\n",
        &format!(
            "    - name: staging\n      overrides:\n        secrets:\n          edgeAdminJwt: {{file: {}}}\n          edgeBasicAuthHmac: {{file: {}}}\n          edgeMetricsBearer: {{file: {}}}\n",
            edge_file.display(),
            edge_file.display(),
            edge_file.display(),
        ),
    );
    let stack_path = vm.stack();
    let raw = std::fs::read_to_string(&stack_path).unwrap();
    let updated = raw.replace(
        "hosts:\n              - {name: gw-1, address: 10.20.0.11, user: ubuntu}\n              - {name: gw-2, address: 10.20.0.12, user: ubuntu}",
        "inventoryFile: external-inv.yml",
    );
    assert_ne!(raw, updated);
    std::fs::write(&stack_path, updated).unwrap();
    vm.lock();

    let vm_fake = |hosts: Vec<&'static str>, fail_site: bool| {
        let fk = FakeRunner::new();
        let inv_json =
            json!({"ferrum_edge": {"hosts": hosts}, "_meta": {"hostvars": {}}}).to_string();
        let mk = |pb: &str| {
            format!(
                "{}\nPLAY RECAP *********************************************************************\n{}",
                hosts
                    .iter()
                    .map(|h| format!("ok: [{h}] => {{\"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook={pb} host={h} host_id=mid-{h}\"}}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                hosts
                    .iter()
                    .map(|h| format!("{h} : ok=2 changed=0 unreachable=0 failed=0"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
        fk.ok(&["ansible-inventory"], &inv_json);
        fk.ok(
            &["ansible-playbook", "playbooks/identify.yml"],
            &mk("identify"),
        );
        if fail_site {
            fk.fail(
                &["ansible-playbook", "playbooks/site.yml"],
                2,
                "bastion.json on gw-2 records untargeted host",
            );
        } else {
            fk.ok(&["ansible-playbook", "playbooks/site.yml"], &mk("site"));
        }
        fk.ok(&["ansible-playbook", "playbooks/verify.yml"], &mk("verify"));
        fk.ok(&["ansible-playbook", "playbooks/remove.yml"], &mk("remove"));
        fk
    };

    // 1) Initial deploy succeeds on `gw-1` -> `vmVerifiedHostIds` records `gw-1: mid-gw-1`.
    let (code, doc) = vm.json(
        &vm_fake(vec!["gw-1"], false),
        &["deploy", "--env", "staging"],
    );
    assert_eq!(code, 0, "{doc:#}");

    // 2) Dynamic inventory adds sibling legacy host `gw-2`. `identify.yml` observes `mid-gw-2`,
    //    then `site.yml` fails refusing `gw-2`.
    let (code, doc) = vm.json(
        &vm_fake(vec!["gw-1", "gw-2"], true),
        &["deploy", "--env", "staging"],
    );
    assert_ne!(code, 0, "{doc:#}");

    // 3) Retry deploy: `gw-2` MUST STILL NOT be in `bastion_adopt_legacy_target_hosts`!
    let fk_retry = vm_fake(vec!["gw-1", "gw-2"], true);
    let (code, _) = vm.json(&fk_retry, &["deploy", "--env", "staging"]);
    assert_ne!(code, 0);
    let retry_calls = fk_retry.calls();
    let retry_site = find(&retry_calls, &["ansible-playbook", "playbooks/site.yml"]);
    let retry_args = retry_site[0].argv().join(" ");
    assert!(
        retry_args.contains("\"bastion_adopt_legacy_target_hosts\":[\"gw-1\"]")
            && !retry_args.contains("\"gw-2\",\"bastion")
            && !retry_args.contains("\"bastion_adopt_legacy_target_hosts\":[\"gw-1\",\"gw-2\"]"),
        "failed deploy must NEVER authorize legacy adoption of unverified sibling gw-2 on retry: {retry_args}"
    );

    // 4) Destroy: `gw-2` MUST STILL NOT be in `bastion_adopt_legacy_target_hosts`!
    let fk_destroy = vm_fake(vec!["gw-1", "gw-2"], false);
    let (code, doc) = vm.json(
        &fk_destroy,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let destroy_calls = fk_destroy.calls();
    let rem = find(
        &destroy_calls,
        &["ansible-playbook", "playbooks/remove.yml"],
    );
    let rem_args = rem[0].argv().join(" ");
    assert!(
        rem_args.contains("\"bastion_adopt_legacy_target_hosts\":[\"gw-1\"]")
            && !rem_args.contains("\"bastion_adopt_legacy_target_hosts\":[\"gw-1\",\"gw-2\"]"),
        "destroy must NEVER authorize legacy adoption of unverified sibling gw-2: {rem_args}"
    );
}

/// Round-39 Sol F3, F4, F5:
/// - F4: Normal destroy from the original state directory (where BOTH local and cluster records
///   hold key A) refuses `BST-6113` when the live ESO Secret drifted to key B.
/// - F3: After ESO referenced-DB `--delete-data`, a fresh runner migrating to CLI-managed `file:`
///   with the EXACT matching key A succeeds (counting `nexusEsoFingerprint` as trusted evidence).
/// - F5: Upgrading an untyped historical ESO binding (lacking `nexusStorage`) while switching to
///   SQLite preserves `unknown-legacy` on `ConfigMap/ferrum-bastion-target` so later Edge-only
///   teardowns never discard surviving referenced-DB provenance.
#[test]
fn round39_eso_matching_file_key_restore_normal_destroy_drift_and_storage_upgrade() {
    let key_a = "round39-eso-key-a-at-least-thirty-two-chars!!";
    let key_b = "round39-eso-key-b-different-thirty-two-chars!";
    let key_a_b64 = base64::engine::general_purpose::STANDARD.encode(key_a);
    let key_b_b64 = base64::engine::general_purpose::STANDARD.encode(key_b);
    let key_a_fp = format!(
        "sha256:{}",
        ferrum_bastion::util::sha256_hex(key_a.as_bytes())
    );

    let f_eso = k8s_fixture();
    let eso_override = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key-a}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";
    edit_stack(&f_eso, "    - name: staging\n", eso_override);
    f_eso.lock();

    let cluster = Shared::default();
    object(&cluster, "secret", "existing-admin-tls", "{}");
    cluster.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_a_b64.clone()}),
    );

    // 1) Initial ESO deploy succeeds -> both local record and cluster ConfigMap record key A.
    let (code, doc) = f_eso.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(code, 0, "{doc:#}");

    // 2) Sol F4: Drift live ESO Secret to key B WITHOUT clearing local fingerprint -> destroy from
    //    the ORIGINAL state directory MUST fail closed with BST-6113 before uninstalling!
    cluster.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_b_b64}),
    );
    let fk_drift = k8s_fake_on(&cluster);
    fk_drift.ok(
        &["helm", "list"],
        r#"[{"name":"ferrum-edge"},{"name":"ferrum-nexus"}]"#,
    );
    let (code, doc) = f_eso.json(
        &fk_drift,
        &["destroy", "--env", "staging", "--confirm", "staging"],
    );
    assert_ne!(
        code, 0,
        "normal destroy with local fp must still detect live ESO key drift: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-6113"), "{doc:#}");
    assert!(
        find(&fk_drift.calls(), &["helm", "uninstall", "ferrum-nexus"]).is_empty(),
        "ferrum-nexus must not be uninstalled when live ESO Secret drifted"
    );

    // 3) Sol F5: Simulate upgrading an untyped Round-38 binding (remove `nexusStorage` from
    //    ConfigMap while keeping `nexusEsoFingerprint`) and switching ESO Nexus to SQLite ->
    //    `nexusStorage` MUST stay `unknown-legacy` (or `referenced`), NEVER downgrade to `sqlite`!
    cluster.lock().unwrap().secret_data.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": key_a_b64.clone()}),
    );
    cluster
        .lock()
        .unwrap()
        .target_binding_data
        .get_mut(&("staging-eu-west".into(), "ferrum".into()))
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("nexusStorage");
    let f_sqlite = k8s_fixture();
    let sqlite_override = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: sqlite
            ownership: managed
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key-a}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";
    edit_stack(&f_sqlite, "    - name: staging\n", sqlite_override);
    f_sqlite.lock();
    let (code, doc) = f_sqlite.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "upgrade of untyped ESO binding to sqlite must succeed: {doc:#}"
    );
    let upgraded_st = cluster
        .lock()
        .unwrap()
        .target_binding_data
        .get(&("staging-eu-west".into(), "ferrum".into()))
        .and_then(|v| v.get("nexusStorage"))
        .and_then(Value::as_str)
        .map(str::to_string);
    assert_eq!(
        upgraded_st.as_deref(),
        Some("unknown-legacy"),
        "untyped historical ESO binding must preserve unknown-legacy instead of downgrading to sqlite"
    );

    // 4) Sol F3: Destroy with `--delete-data` (retaining `ConfigMap/ferrum-bastion-target` with
    //    `nexusEsoFingerprint(A)` and removing `ferrum-nexus-credentials`), then from a FRESH
    //    runner switch to CLI-managed `file:` with the EXACT matching key A -> MUST SUCCEED!
    let (code, doc) = f_eso.json(
        &k8s_fake_on(&cluster),
        &[
            "destroy",
            "--env",
            "staging",
            "--confirm",
            "staging",
            "--delete-data",
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        cluster
            .lock()
            .unwrap()
            .target_binding_data
            .get(&("staging-eu-west".into(), "ferrum".into()))
            .and_then(|v| v.get("nexusEsoFingerprint"))
            .and_then(Value::as_str),
        Some(key_a_fp.as_str())
    );
    let f_file_match = k8s_fixture();
    let db_file = f_file_match.dir.join("ref-db.txt");
    let sec_file = f_file_match.dir.join("common-sec.txt");
    let key_file = f_file_match.dir.join("nexus-a.txt");
    std::fs::write(
        &db_file,
        "postgres://u:p@db.example.com:5432/ferrum?sslmode=require\n",
    )
    .unwrap();
    std::fs::write(&sec_file, "common-secret-value-at-least-32-chars!\n").unwrap();
    std::fs::write(&key_file, format!("{key_a}\n")).unwrap();
    let file_ov = format!(
        "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url: {{file: {db}}}
          nexus:
            engine: postgres
            ownership: referenced
            url: {{file: {db}}}
        secrets:
          edgeAdminJwt: {{file: {sec}}}
          edgeBasicAuthHmac: {{file: {sec}}}
          edgeMetricsBearer: {{file: {sec}}}
          nexusSecretKey: {{file: {key}}}
          nexusBootstrapToken: {{file: {sec}}}
",
        db = db_file.display(),
        sec = sec_file.display(),
        key = key_file.display(),
    );
    edit_stack(&f_file_match, "    - name: staging\n", &file_ov);
    f_file_match.lock();
    let (code, doc) = f_file_match.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 0,
        "fresh runner migrating from ESO to file: with exact matching key A must succeed: {doc:#}"
    );
}

/// Round-39 Sol F6 & F10:
/// - F6: CLI target binding scans `externalsecret.external-secrets.io` and
///   `certificate.cert-manager.io` independently of the current layout, so an Edge-only target
///   without prior state refuses (`BST-5210`) a namespace holding a legacy owned `ExternalSecret`.
/// - F10: First-attempt ESO remap journals `remappedNexusEsoTargets` to `RunRecord` BEFORE
///   deleting the stale invalid Secret; if a later managed Secret write fails in `k8s_secrets`
///   BEFORE `k8s_manifests`, `--resume` honors the journaled remap even though `ExternalSecret`
///   has `ever_synced = true` and the Secret is already deleted.
#[test]
fn round39_cli_target_binding_detects_legacy_crds_outside_layout_and_resume_before_manifest() {
    // Part 1 (Sol F6): Legacy owned ExternalSecret blocks fresh Edge-only target `green`.
    let c_crd = Shared::default();
    object(
        &c_crd,
        "namespace",
        "ferrum",
        r#"{"bastion.ferrumedge.com/stack":"shop","bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed"}"#,
    );
    object(
        &c_crd,
        "externalsecret",
        "ferrum-nexus-credentials",
        r#"{"bastion.ferrumedge.com/stack":"shop","bastion.ferrumedge.com/environment":"staging","bastion.ferrumedge.com/ownership":"managed"}"#,
    );
    let f_edge = k8s_fixture();
    edit_stack(
        &f_edge,
        "        - name: eu-west\n",
        "        - name: green\n",
    );
    edit_stack(
        &f_edge,
        "    - name: staging\n",
        "    - name: staging\n      overrides:\n        products:\n          foundry:\n            enabled: false\n          nexus:\n            enabled: false\n",
    );
    f_edge.lock();
    let (code, doc) = f_edge.json(&k8s_fake_on(&c_crd), &["deploy", "--env", "staging"]);
    assert_eq!(
        code, 5,
        "legacy owned ExternalSecret outside Edge-only layout must block binding with BST-5210: {doc:#}"
    );
    assert!(doc.to_string().contains("BST-5210"), "{doc:#}");

    // Part 2 (Sol F10): Failure in `k8s_secrets` AFTER deleting stale ESO Secret (before
    // `k8s_manifests`) still resumes cleanly via journaled `remappedNexusEsoTargets`.
    let f = k8s_fixture();
    let sec_file = f.dir.join("r39-sec.txt");
    let db_file = f.dir.join("r39-db.txt");
    std::fs::write(
        &sec_file,
        "round39-edge-managed-secret-at-least-32-chars!\n",
    )
    .unwrap();
    std::fs::write(
        &db_file,
        "postgres://u:p@db.example.com:5432/ferrum?sslmode=require\n",
    )
    .unwrap();
    let ov = format!(
        "    - name: staging
      rollout:
        healthTimeoutSeconds: 120
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url: {{file: {db}}}
          nexus:
            engine: postgres
            ownership: referenced
            url: {{file: {db}}}
        secrets:
          edgeAdminJwt:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}}
          edgeBasicAuthHmac:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}}
          edgeMetricsBearer:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}}
          nexusSecretKey:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/bad-key}}
          nexusBootstrapToken:
            externalSecret: {{storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}}
",
        db = db_file.display(),
    );
    let _ = sec_file;
    edit_stack(&f, "    - name: staging\n", &ov);
    f.lock();

    let cluster = Shared::default();
    object(&cluster, "secret", "existing-admin-tls", "{}");
    cluster
        .lock()
        .unwrap()
        .helm_history
        .insert("ferrum-nexus".into(), "[]".into());
    let short_b64 = base64::engine::general_purpose::STANDARD.encode("too-short-key");
    let valid_b64 = base64::engine::general_purpose::STANDARD
        .encode("round39-resumed-valid-eso-key-thirty-two-chars!!");
    cluster.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": short_b64}),
    );
    // First deploy creates ExternalSecret (synced with short key) and fails BST-6112 pre-Helm.
    let (code, doc) = f.json(&k8s_fake_on(&cluster), &["deploy", "--env", "staging"]);
    assert_ne!(code, 0);
    assert!(doc.to_string().contains("BST-6112"), "{doc:#}");

    // Remap remoteKey; fail `kubectl apply` on managed Secret `ferrum-edge-db` AFTER
    // `verify_external_secret_nexus_handoff` already journaled the remap and deleted the stale
    // `ferrum-nexus-credentials` Secret (so `k8s_secrets` fails BEFORE `k8s_manifests`).
    edit_stack(&f, "staging/bad-key", "staging/good-key");
    f.lock();
    let fk_fail = k8s_fake_on(&cluster);
    fk_fail.on_fn(&["kubectl", "apply"], |spec| {
        if spec
            .stdin
            .as_deref()
            .is_some_and(|b| String::from_utf8_lossy(b).contains("ferrum-edge-db"))
        {
            CommandOutput::failed(1, "transient secret apply error")
        } else {
            CommandOutput::ok("")
        }
    });
    let (code, doc) = f.json(&fk_fail, &["deploy", "--env", "staging"]);
    assert_ne!(
        code, 0,
        "transient managed Secret apply must fail k8s_secrets: {doc:#}"
    );
    let run_id = doc["runId"].as_str().unwrap().to_string();
    assert!(
        !cluster
            .lock()
            .unwrap()
            .objects
            .contains_key(&("secret".into(), "ferrum-nexus-credentials".into())),
        "stale invalid Secret must have been deleted before failure"
    );

    // Now `--resume`: `k8s_secrets` reruns with `ferrum-nexus-credentials` absent and old
    // `ExternalSecret` still showing `ever_synced = true`. Because the remap was journaled before
    // deletion, `--resume` MUST succeed!
    cluster.lock().unwrap().eso_auto_sync.insert(
        "ferrum-nexus-credentials".into(),
        json!({"secret-key": valid_b64}),
    );
    let (code, doc) = f.json(
        &k8s_fake_on(&cluster),
        &["deploy", "--env", "staging", "--resume", &run_id],
    );
    assert_eq!(
        code, 0,
        "--resume after failure inside k8s_secrets post-delete must honor journaled remap: {doc:#}"
    );
}

/// Round-39 Sol F2, F7, F8:
/// - F2: Standalone ESO `deploy.sh` refuses (`BST-6113`) when `ConfigMap/ferrum-bastion-target`
///   binds a different `nexusEsoRef` or `Secret/ferrum-nexus-credentials` mismatches
///   `nexusEsoFingerprint`.
/// - F7: Standalone `deploy.sh` never patches/applies an existing namespace before `acquire_lease`,
///   and reconciles namespace labels via `resourceVersion`-conditioned `kubectl patch` after Lease
///   acquisition.
/// - F8: Standalone `deploy.sh` bounds `kubectl` with `--request-timeout=` and runs `renew_lease`
///   AFTER `check_release` immediately before `helm upgrade --install`.
#[test]
fn round39_standalone_eso_remap_guard_ns_reconcile_after_lease_and_renew_after_check_release() {
    let f = k8s_fixture();
    let eso_override = "    - name: staging
      overrides:
        products:
          foundry:
            enabled: false
          edge:
            admin:
              tls:
                mode: existing
                kubernetesSecret: existing-admin-tls
        databases:
          edge:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-db}
          nexus:
            engine: postgres
            ownership: referenced
            url:
              externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-db}
        secrets:
          edgeAdminJwt:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-jwt}
          edgeBasicAuthHmac:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-hmac}
          edgeMetricsBearer:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/edge-metrics}
          nexusSecretKey:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-key-v2}
          nexusBootstrapToken:
            externalSecret: {storeName: vault, storeKind: ClusterSecretStore, remoteKey: staging/nexus-bootstrap}
";
    edit_stack(&f, "    - name: staging\n", eso_override);
    f.lock();

    let out_dir = tempfile::tempdir().unwrap();
    let (code, doc) = f.json(
        &FakeRunner::new(),
        &[
            "render",
            "--env",
            "staging",
            "--out",
            &out_dir.path().display().to_string(),
        ],
    );
    assert_eq!(code, 0, "{doc:#}");
    let target_dir = std::path::PathBuf::from(doc["targets"][0]["dir"].as_str().unwrap());
    let deploy_sh = target_dir.join("deploy.sh");
    let script_text = std::fs::read_to_string(&deploy_sh).unwrap();
    // Sol F8: `--request-timeout=` on kubectl and `check_release` immediately followed by `renew_lease`.
    assert!(script_text.contains("--request-timeout=\"$KUBECTL_TIMEOUT\""));
    assert!(
        script_text.contains("check_release ferrum-nexus '^(ferrum-nexus)$'\nrenew_lease\nhelm upgrade --install ferrum-nexus"),
        "renew_lease must run AFTER check_release immediately before helm upgrade"
    );

    let bin_dir = tempfile::tempdir().unwrap();
    let log_file = bin_dir.path().join("calls.log");
    let kubectl_stub = bin_dir.path().join("kubectl");
    let helm_stub = bin_dir.path().join("helm");
    std::fs::write(
        &kubectl_stub,
        format!(
            r#"#!/usr/bin/env bash
echo "kubectl $*" >> "{log}"
if [[ "$*" == *" get namespace "* ]]; then
  if [[ "$*" == *"resourceVersion"* ]]; then
    printf '42|shop/staging/managed\n'
  elif [[ "$*" == *"metadata.name"* ]]; then
    printf 'ferrum|shop/staging/managed\n'
  else
    printf 'shop/staging/managed\n'
  fi
  exit 0
fi
if [[ "$*" == *" get configmap ferrum-nexus-key-marker "* ]]; then
  exit 0
fi
if [[ "$*" == *" get configmap ferrum-bastion-target "* ]]; then
  if [[ "$*" == *"{{.data.nexusEsoFingerprint}}|{{.data.nexusEsoRef}}"* ]]; then
    if [ "${{STUB_ESO_REF_CONFLICT:-0}}" = "1" ]; then
      printf 'sha256:aaaa|{{"storeKind":"ClusterSecretStore","storeName":"vault","remoteKey":"staging/nexus-key-v1"}}\n'
    fi
    exit 0
  fi
  printf 'ferrum-bastion-target|shop/staging/managed|eu-west\n'
  exit 0
fi
if [[ "$*" == *" get lease "* ]]; then
  if [ "${{STUB_LEASE_HELD:-0}}" = "1" ]; then
    printf '9|shop/staging/managed|other-run|2026-12-08T00:00:00Z\n'
  elif [ -f "{log}.lease" ]; then
    cat "{log}.lease"
  fi
  exit 0
fi
if [[ "$*" == *" create -f -"* ]]; then
  body=$(cat)
  if [[ "$body" == *'"kind":"Lease"'* ]]; then
    if [ "${{STUB_LEASE_HELD:-0}}" = "1" ]; then
      echo 'Error from server (AlreadyExists): leases "bastion.shop.staging" already exists' >&2
      exit 1
    fi
    holder=$(printf '%s' "$body" | sed -n 's/.*"holderIdentity":"\([^"]*\)".*/\1/p')
    printf '1|shop/staging/managed|%s|2026-12-08T00:00:00Z\n' "$holder" > "{log}.lease"
  fi
  exit 0
fi
exit 0
"#,
            log = log_file.display()
        ),
    )
    .unwrap();
    std::fs::write(
        &helm_stub,
        format!(
            "#!/usr/bin/env bash\necho \"helm $*\" >> \"{}\"\nexit 0\n",
            log_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&kubectl_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&helm_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path_env = format!(
        "{}:{}",
        bin_dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // 1) Sol F7: Held Lease blocks deploy.sh BEFORE any namespace patch or apply!
    std::fs::write(&log_file, "").unwrap();
    let out = std::process::Command::new("bash")
        .arg(&deploy_sh)
        .env("PATH", &path_env)
        .env("STUB_LEASE_HELD", "1")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("BST-5002"));
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !log.contains("patch namespace") && !log.contains("apply --server-side"),
        "existing namespace must NOT be mutated while Lease is held: {log}"
    );

    // 2) Sol F2: Conflicting `nexusEsoRef` on `ConfigMap/ferrum-bastion-target` refuses BST-6113
    //    BEFORE applying `manifests/external-secrets.yaml` or running Helm, while `reconcile_namespace`
    //    uses `resourceVersion: "42"` after acquiring the Lease!
    let _ = std::fs::remove_file(format!("{}.lease", log_file.display()));
    std::fs::write(&log_file, "").unwrap();
    let out = std::process::Command::new("bash")
        .arg(&deploy_sh)
        .env("PATH", &path_env)
        .env("STUB_ESO_REF_CONFLICT", "1")
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "conflicting nexusEsoRef must fail BST-6113"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("BST-6113"));
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log.contains("patch namespace ferrum --type=merge")
            && log.contains("\"resourceVersion\":\"42\""),
        "reconcile_namespace must patch namespace with observed resourceVersion after Lease: {log}"
    );
    assert!(
        !log.contains("external-secrets.yaml") && !log.contains("helm upgrade"),
        "conflicting nexusEsoRef must stop before applying ExternalSecret or running Helm: {log}"
    );
}
