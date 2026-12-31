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
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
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

/// Why a target's checks verify nothing: none failed and none passed (every check had to be
/// skipped, for example every endpoint of a fleet behind an internal load balancer). `None` when
/// a check passed or failed. Such a target is reported not verified (`skipped`), never `ok`.
pub fn unverified(checks: &[Check]) -> Option<String> {
    if checks.iter().any(|c| c.ok || c.failed()) {
        return None;
    }
    let skipped: Vec<String> = checks
        .iter()
        .filter(|c| c.skipped)
        .map(|c| format!("{} ({})", c.name, c.detail))
        .collect();
    Some(if skipped.is_empty() {
        "not verified: no check ran".to_string()
    } else {
        format!(
            "not verified: no check passed; skipped: {}",
            skipped.join("; ")
        )
    })
}

/// What a step that did not fail reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    /// The step did its work.
    Done(String),
    /// The step could not do its work from this machine (a verification in which no check
    /// passed): recorded `skipped` with the reason, never as succeeded.
    Skipped(String),
}

/// Discovery of the resource types listed in a namespace Bastion created before it is deleted
/// (`destroy --delete-data`): every namespaced type the API server can list, custom resources
/// included. Anything of those types without this stack environment's ownership labels keeps
/// the namespace.
pub const NAMESPACE_DISCOVERY: &[&str] = &[
    "api-resources",
    "--verbs=list",
    "--namespaced",
    "-o",
    "name",
];

/// The listing of one namespace's objects: kind, name, uid, deletion timestamp, `type` (Secrets),
/// owner uids and labels. Never Secret data.
pub const NAMESPACE_LISTING: &str = r#"jsonpath={range .items[*]}{.kind}{"\t"}{.metadata.name}{"\t"}{.metadata.uid}{"\t"}{.metadata.deletionTimestamp}{"\t"}{.type}{"\t"}{.metadata.ownerReferences[*].uid}{"\t"}{.metadata.labels}{"\n"}{end}"#;

/// Strip ANSI CSI escape sequences (`ESC [ ... <letter>`) so recap parsing stays reliable even if
/// color escapes appear in Ansible output.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Annotation placed on Bastion-managed Kubernetes Secrets listing the sorted comma-separated
/// key names written by Bastion (no secret values), so even a stateless fresh runner can tell
/// whether a missing generated key was previously deployed (BST-6113) vs newly introduced.
pub const MANAGED_KEYS_ANNOTATION: &str = "bastion.ferrumedge.com/managed-keys";

/// Name prefix for Bastion-owned immutable Secrets pinning a verified ESO `NEXUS_SECRET_KEY`.
pub const NEXUS_PINNED_SECRET_PREFIX: &str = "ferrum-nexus-key-";

/// Deterministic DNS-1123 Secret name for an immutable pinned `NEXUS_SECRET_KEY` matching
/// `fingerprint` (`"sha256:<hex>"`).
pub fn nexus_pinned_key_secret_name(fingerprint: &str) -> Option<String> {
    let hex = fingerprint.strip_prefix("sha256:")?;
    if hex.len() < 12 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!(
        "{NEXUS_PINNED_SECRET_PREFIX}{}",
        hex[..12].to_ascii_lowercase()
    ))
}

/// Non-secret annotation on owned `ferrum-nexus-credentials` recording whether the deployed
/// `secret-key` came from Bastion generation (`"generated"`) or an external reference
/// (`"external"`), so an undeployed external key reference in the stack never overrides a
/// pre-marker legacy Nexus deployment on teardown.
pub const NEXUS_KEY_SOURCE_ANNOTATION: &str = "bastion.ferrumedge.com/nexus-key-source";

/// Non-secret annotation on owned `ferrum-edge-db` / `ferrum-nexus-db` recording whether the
/// deployed URL carries the managed PostgreSQL password (`"true"`) or a referenced external
/// database URL (`"false"`), so an undeployed stack edit never deletes the last password
/// recovery copy while PostgreSQL data survives.
pub const MANAGED_DB_URL_ANNOTATION: &str = "bastion.ferrumedge.com/managed-db-url";

/// Whether a `kubernetes:` reference of the stack (a secret or a database URL) reads `key` of
/// Secret `secret` directly: that key is in use although no layout places it in the Secret
/// Bastion writes, so it is never pruned as stale.
fn directly_referenced(eff: &crate::model::Effective, secret: &str, key: &str) -> bool {
    let reads =
        |r: &SecretRef| matches!(r, SecretRef::Kubernetes(k) if k.name == secret && k.key == key);
    eff.secrets.values().any(reads)
        || eff
            .databases
            .values()
            .any(|d| d.url.as_ref().is_some_and(reads))
}

/// Keys Bastion removes from an owned managed Secret once the layout no longer places them there
/// ([`Executor::prune_stale_secret_keys`]): the control plane's admin keys, which must not stay in
/// a namespace that now runs only data planes. Other keys a layout stops placing are left alone,
/// since releases the layout no longer lists may still read them.
const PRUNABLE_SECRET_KEYS: &[(&str, &str)] = &[
    ("ferrum-edge-credentials", "admin-jwt-secret"),
    ("ferrum-edge-credentials", "admin-jwt-viewer-secret"),
];

/// Whether `key` of the managed Secret `s` is one of [`PRUNABLE_SECRET_KEYS`] that the layout no
/// longer places in `s` and that no `kubernetes:` reference of the stack reads.
fn prunable(eff: &crate::model::Effective, s: &secretplan::K8sSecret, key: &str) -> bool {
    PRUNABLE_SECRET_KEYS
        .iter()
        .any(|(n, k)| *n == s.name && *k == key)
        && !s.keys.iter().any(|d| d.key == key)
        && !directly_referenced(eff, s.name, key)
}

/// Whether the layout leaves out of the managed Secret `s` a key that [`prunable`] may remove.
fn may_hold_prunable_keys(s: &secretplan::K8sSecret) -> bool {
    PRUNABLE_SECRET_KEYS
        .iter()
        .any(|(n, k)| *n == s.name && !s.keys.iter().any(|d| d.key == *k))
}

/// Generated credentials recovered from live managed Secrets, and which Secrets need rewriting.
struct RecoveredK8sSecrets {
    /// Generated value by generator name.
    values: BTreeMap<String, SecretValue>,
    /// Secrets missing a key the layout places in them.
    missing_keys_in: BTreeSet<String>,
    /// Per Secret, keys Bastion wrote (managed-keys annotation) that the layout no longer places
    /// in it. They stay until every release has rolled onto the new layout
    /// ([`Executor::prune_stale_secret_keys`]), so pods of the previous rollout can still start.
    stale_keys_in: BTreeMap<String, BTreeSet<String>>,
}

/// Read a managed Secret's `.data` map and `bastion.ferrumedge.com/managed-keys` annotation
/// together (`<json>\t<comma-separated keys>`).
pub const SECRET_DATA_AND_KEYS_FIELDS: &str =
    r#"jsonpath={.data}{"\t"}{.metadata.annotations.bastion\.ferrumedge\.com/managed-keys}"#;

/// Read a Secret's key names (no values) and its managed-keys annotation
/// (`<space-separated keys>\t<comma-separated keys>`).
pub const SECRET_KEYS_FIELDS: &str = r#"go-template={{range $k, $v := .data}}{{$k}} {{end}}{{"\t"}}{{with .metadata.annotations}}{{with index . "bastion.ferrumedge.com/managed-keys"}}{{.}}{{end}}{{end}}"#;

/// Read non-secret metadata (`fingerprint\tstorage`) from `ferrum-nexus-key-marker`.
pub const NEXUS_MARKER_META_FIELDS: &str = r#"jsonpath={.data.fingerprint}{"\t"}{.data.storage}"#;

/// Parse `ansible-inventory --list` JSON and return every hostname belonging to any Ferrum group
/// (`ferrum_edge`, `ferrum_cp`, `ferrum_dp`, `ferrum_foundry`, `ferrum_nexus`), following nested
/// `children` groups. Refuses hostnames containing Ansible host-pattern metacharacters so
/// `--limit` can safely target the exact resolved host set.
/// Parse `ansible-inventory --list` JSON and return `(all_ferrum_hosts, non_empty_ferrum_groups)`.
pub type InventoryGroupMembers = BTreeMap<String, BTreeSet<String>>;

pub fn parse_ansible_inventory_group_members(
    stdout: &str,
) -> Result<(BTreeSet<String>, InventoryGroupMembers)> {
    const FERRUM_GROUPS: &[&str] = &[
        "ferrum_edge",
        "ferrum_cp",
        "ferrum_dp",
        "ferrum_foundry",
        "ferrum_nexus",
    ];
    let root: serde_json::Map<String, Value> =
        serde_json::from_str(stdout.trim()).map_err(|e| {
            BastionError::failure(
                "BST-6015",
                format!("ansible-inventory --list returned invalid JSON: {e}"),
            )
        })?;
    fn collect(
        root: &serde_json::Map<String, Value>,
        group: &str,
        seen: &mut BTreeSet<String>,
        out: &mut BTreeSet<String>,
    ) {
        if !seen.insert(group.to_string()) {
            return;
        }
        let Some(obj) = root.get(group).and_then(Value::as_object) else {
            return;
        };
        if let Some(hosts) = obj.get("hosts").and_then(Value::as_array) {
            for h in hosts.iter().filter_map(Value::as_str) {
                if !h.is_empty() {
                    out.insert(h.to_string());
                }
            }
        }
        if let Some(children) = obj.get("children").and_then(Value::as_array) {
            for c in children.iter().filter_map(Value::as_str) {
                collect(root, c, seen, out);
            }
        }
    }
    let mut hosts = BTreeSet::new();
    let mut group_members = BTreeMap::new();
    for g in FERRUM_GROUPS {
        let mut g_seen = BTreeSet::new();
        let mut g_hosts = BTreeSet::new();
        collect(&root, g, &mut g_seen, &mut g_hosts);
        if !g_hosts.is_empty() {
            hosts.extend(g_hosts.iter().cloned());
            group_members.insert((*g).to_string(), g_hosts);
        }
    }
    for h in &hosts {
        let unsafe_host = h.starts_with('-')
            || h.chars().any(|c| {
                c.is_whitespace()
                    || matches!(
                        c,
                        ',' | ':' | '*' | '?' | '[' | ']' | '!' | '&' | '~' | ';' | '@'
                    )
            });
        if unsafe_host {
            return Err(BastionError::failure(
                "BST-6015",
                format!(
                    "external VM inventory hostname '{h}' contains characters unsafe for Ansible --limit"
                ),
            ));
        }
    }
    Ok((hosts, group_members))
}

pub fn parse_ansible_inventory_groups(
    stdout: &str,
) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    let (hosts, members) = parse_ansible_inventory_group_members(stdout)?;
    Ok((hosts, members.into_keys().collect()))
}

/// Parse `ansible-inventory --list` JSON and return `(all_ferrum_hosts, has_nexus_hosts)`.
pub fn parse_ansible_inventory_hosts_with_nexus(stdout: &str) -> Result<(BTreeSet<String>, bool)> {
    let (hosts, groups) = parse_ansible_inventory_groups(stdout)?;
    Ok((hosts, groups.contains("ferrum_nexus")))
}

pub fn parse_ansible_inventory_hosts(stdout: &str) -> Result<BTreeSet<String>> {
    Ok(parse_ansible_inventory_hosts_with_nexus(stdout)?.0)
}

/// Parse hosts (and optional `host_id` machine identities) that completed a Bastion lifecycle
/// playbook (`site`, `verify`, or `remove`). Requires BOTH:
/// 1. An untagged `BASTION_PLAYBOOK_COMPLETE playbook=<playbook> host=<host> [host_id=<id>]`
///    marker emitted by the playbook's final play (prevents inherited tag filters or
///    `Gathering Facts`-only runs from looking like a succeeded lifecycle run), AND
/// 2. A clean `PLAY RECAP` line for `<host>` with `ok > 0`, `failed=0`, and `unreachable=0`.
pub fn ansible_completed_host_ids(
    stdout: &str,
    playbook: &str,
) -> BTreeMap<String, Option<String>> {
    let clean = strip_ansi(stdout);
    let mut recap_ok = BTreeSet::new();
    let mut marked: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut in_recap = false;
    let needle = format!("BASTION_PLAYBOOK_COMPLETE playbook={playbook} host=");
    for line in clean.lines() {
        let trimmed = line.trim();
        if let Some(idx) = trimmed.find(&needle) {
            let rest = &trimmed[idx + needle.len()..];
            let host: String = rest
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != ',')
                .collect();
            if !host.is_empty() {
                let host_id = rest.find("host_id=").and_then(|hi| {
                    let id: String = rest[hi + "host_id=".len()..]
                        .chars()
                        .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != ',')
                        .collect();
                    (!id.is_empty()).then_some(id)
                });
                marked
                    .entry(host)
                    .and_modify(|e| {
                        if e.is_none() {
                            *e = host_id.clone();
                        }
                    })
                    .or_insert(host_id);
            }
        }
        if trimmed.starts_with("PLAY RECAP") {
            in_recap = true;
            continue;
        }
        if !in_recap || trimmed.is_empty() {
            continue;
        }
        let Some((host, stats)) = trimmed.split_once(':') else {
            continue;
        };
        let host = host.trim();
        if host.is_empty() {
            continue;
        }
        let stat = |k: &str| {
            stats
                .split_whitespace()
                .find_map(|tok| tok.strip_prefix(k))
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0)
        };
        let ok = stat("ok=");
        let failed = stat("failed=");
        let unreachable = stat("unreachable=");
        if ok > 0 && failed == 0 && unreachable == 0 {
            recap_ok.insert(host.to_string());
        }
    }
    marked
        .into_iter()
        .filter(|(h, _)| recap_ok.contains(h))
        .collect()
}

/// Convenience view of [`ansible_completed_host_ids`] returning only the completed hostnames.
pub fn ansible_completed_hosts(stdout: &str, playbook: &str) -> BTreeSet<String> {
    ansible_completed_host_ids(stdout, playbook)
        .into_keys()
        .collect()
}

/// Extract per-product completion markers (`BASTION_PRODUCT_COMPLETE playbook=<playbook>
/// product=<group> host=<host>`) emitted by `site.yml` product plays (`ferrum_foundry`,
/// `ferrum_nexus`), filtered to hosts that also reported a clean `PLAY RECAP` (`ok > 0`,
/// `failed=0`, `unreachable=0`).
pub fn ansible_completed_products(
    stdout: &str,
    playbook: &str,
) -> BTreeMap<String, BTreeSet<String>> {
    let clean = strip_ansi(stdout);
    let mut recap_ok = BTreeSet::new();
    let mut marked: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut in_recap = false;
    let needle = format!("BASTION_PRODUCT_COMPLETE playbook={playbook} product=");
    for line in clean.lines() {
        let trimmed = line.trim();
        if let Some(idx) = trimmed.find(&needle) {
            let rest = &trimmed[idx + needle.len()..];
            let product: String = rest
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != ',')
                .collect();
            let host = rest.find("host=").map(|hi| {
                rest[hi + "host=".len()..]
                    .chars()
                    .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != ',')
                    .collect::<String>()
            });
            if !product.is_empty()
                && let Some(h) = host
                && !h.is_empty()
            {
                marked.entry(product).or_default().insert(h);
            }
        }
        if trimmed.starts_with("PLAY RECAP") {
            in_recap = true;
            continue;
        }
        if !in_recap || trimmed.is_empty() {
            continue;
        }
        let Some((host, stats)) = trimmed.split_once(':') else {
            continue;
        };
        let host = host.trim();
        if host.is_empty() {
            continue;
        }
        let stat = |k: &str| {
            stats
                .split_whitespace()
                .find_map(|tok| tok.strip_prefix(k))
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0)
        };
        if stat("ok=") > 0 && stat("failed=") == 0 && stat("unreachable=") == 0 {
            recap_ok.insert(host.to_string());
        }
    }
    marked
        .into_iter()
        .map(|(prod, hosts)| {
            (
                prod,
                hosts
                    .into_iter()
                    .filter(|h| recap_ok.contains(h))
                    .collect::<BTreeSet<_>>(),
            )
        })
        .filter(|(_, hosts)| !hosts.is_empty())
        .collect()
}

/// Compare machine identities reported by Ansible against previously recorded `vm_host_ids`.
/// Returns `Some(detail)` describing the first host whose reported identity changed or went
/// missing, so a clean replacement VM reusing an existing alias fails closed.
pub fn vm_host_id_mismatch(
    recorded: &BTreeMap<String, String>,
    completed: &BTreeMap<String, Option<String>>,
    retired: &[String],
) -> Option<String> {
    for (host, expected_id) in recorded {
        if retired.iter().any(|r| r == host) {
            continue;
        }
        if let Some(got) = completed.get(host) {
            match got.as_deref() {
                Some(id) if id == expected_id => {}
                Some(id) => {
                    return Some(format!(
                        "VM host '{host}' reported machine identity '{id}', expected '{expected_id}' (alias may point to a different machine)"
                    ));
                }
                None => {
                    return Some(format!(
                        "VM host '{host}' did not report its machine identity (expected '{expected_id}')"
                    ));
                }
            }
        }
    }
    None
}

/// Discovered types that are never listed: Events (records about other objects, which are
/// listed themselves) and the virtual metrics API (`*.metrics.k8s.io`, read-only views of pods).
pub fn ignored_namespace_resource(resource: &str) -> bool {
    resource == "events"
        || resource == "events.events.k8s.io"
        || resource.ends_with(".metrics.k8s.io")
}

/// How long `destroy --delete-data` waits for the garbage collector to remove objects whose
/// owner it just deleted (ReplicaSets and Pods of a Deployment, ControllerRevisions, EndpointSlices
/// and Endpoints of a Service) before it gives up and keeps the namespace.
pub const NAMESPACE_GC_WAIT: Duration = Duration::from_secs(30);
const NAMESPACE_GC_POLL: Duration = Duration::from_secs(3);

/// Names of the Secrets Bastion creates in a target's namespace: managed credential Secrets and
/// generated TLS material (with its CA-only Secret).
pub fn managed_secret_names(lay: &kubernetes::Layout) -> Vec<String> {
    let mut names: Vec<String> = lay
        .secrets
        .iter()
        .filter(|x| x.mode == K8sSecretMode::Managed)
        .map(|x| x.name.to_string())
        .collect();
    for g in &lay.generated_tls {
        names.push(g.name.clone());
        if let Some(ca) = &g.ca_secret {
            names.push(ca.clone());
        }
    }
    names
}

/// What Bastion reads of a Secret that a controller writes for one of its rendered objects:
/// its name, labels, the names of its ExternalSecret owners and cert-manager's
/// `certificate-name` annotation. Never its data, never another annotation
/// (`last-applied-configuration` can hold values).
pub const PRODUCED_SECRET_FIELDS: &str = r#"jsonpath={.metadata.name}{"\t"}{.metadata.labels}{"\t"}{.metadata.ownerReferences[?(@.kind=="ExternalSecret")].name}{"\t"}{.metadata.annotations.cert-manager\.io/certificate-name}{"\t"}{.metadata.resourceVersion}"#;

/// One object of a rendered manifest that Bastion applies with `kubectl` (an ExternalSecret or
/// a cert-manager Certificate of `manifests/`).
#[derive(Debug, Clone)]
pub struct RenderedObject {
    /// `ExternalSecret`, `Certificate`, ...
    pub kind: String,
    /// The type as kubectl takes it: `<kind>.<group>` (`externalsecret.external-secrets.io`),
    /// or the lowercase kind for the core group.
    pub resource: String,
    pub name: String,
    /// The Secret its controller writes: `spec.target.name` of an ExternalSecret (its own name
    /// when unset), `spec.secretName` of a Certificate.
    pub produces: Option<String>,
    pub doc: Value,
}

impl RenderedObject {
    pub fn display(&self, ns: &str) -> String {
        format!("{} {ns}/{}", self.kind, self.name)
    }
}

/// The objects of a rendered multi-document manifest (`---` separators, header comments) of
/// namespace `ns`. A document without kind, apiVersion or name, or for another namespace, is
/// an error (BST-6014): what is applied or deleted is never guessed.
pub fn parse_rendered_objects(text: &str, ns: &str, file: &str) -> Result<Vec<RenderedObject>> {
    let bad = |why: String| BastionError::failure("BST-6014", format!("{file}: {why}"));
    let mut docs = vec![String::new()];
    for line in text.lines() {
        if line.trim_end() == "---" {
            docs.push(String::new());
        } else if let Some(d) = docs.last_mut() {
            d.push_str(line);
            d.push('\n');
        }
    }
    let mut objects = Vec::new();
    for d in docs {
        let doc = crate::util::parse_yaml(&d, file).map_err(|e| bad(e.message))?;
        if doc.is_null() {
            continue;
        }
        let field = |p: &str| doc.pointer(p).and_then(Value::as_str).unwrap_or("");
        let (kind, api, name) = (
            field("/kind"),
            field("/apiVersion"),
            field("/metadata/name"),
        );
        if kind.is_empty() || api.is_empty() || name.is_empty() {
            return Err(bad(
                "a document lacks kind, apiVersion or metadata.name".into()
            ));
        }
        let at = field("/metadata/namespace");
        if !at.is_empty() && at != ns {
            return Err(bad(format!(
                "{kind} {name} is for namespace {at}, not {ns}"
            )));
        }
        let resource = match api.split_once('/') {
            Some((group, _)) => format!("{}.{group}", kind.to_ascii_lowercase()),
            None => kind.to_ascii_lowercase(),
        };
        let produces = match kind {
            "ExternalSecret" => Some(
                doc.pointer("/spec/target/name")
                    .and_then(Value::as_str)
                    .unwrap_or(name)
                    .to_string(),
            ),
            "Certificate" => doc
                .pointer("/spec/secretName")
                .and_then(Value::as_str)
                .map(str::to_string),
            _ => None,
        };
        objects.push(RenderedObject {
            kind: kind.to_string(),
            resource,
            name: name.to_string(),
            produces,
            doc: doc.clone(),
        });
    }
    Ok(objects)
}

/// Who wrote a Secret that a rendered object's controller writes, from
/// [`PRODUCED_SECRET_FIELDS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretOrigin {
    Absent,
    /// Carries this stack environment's ownership labels.
    Ours,
    /// Exists without them: the ExternalSecrets that own it and the Certificate cert-manager
    /// issued it for (empty when none), and the resourceVersion of the read.
    Other {
        external_secrets: Vec<String>,
        certificate: String,
        resource_version: String,
    },
}

impl SecretOrigin {
    /// Written by `o`'s controller for `o` (by ExternalSecret owner name or cert-manager's
    /// certificate-name annotation).
    pub fn written_for(&self, o: &RenderedObject) -> bool {
        match self {
            SecretOrigin::Other {
                external_secrets,
                certificate,
                ..
            } => match o.kind.as_str() {
                "ExternalSecret" => external_secrets.contains(&o.name),
                "Certificate" => *certificate == o.name,
                _ => false,
            },
            _ => false,
        }
    }
}

/// Parse the output of `kubectl get secret <name> --ignore-not-found -o` [`PRODUCED_SECRET_FIELDS`].
pub fn parse_secret_origin(
    eff: &crate::model::Effective,
    name: &str,
    stdout: &str,
) -> Result<SecretOrigin> {
    let text = stdout.trim_end_matches(['\n', '\r']);
    if text.trim().is_empty() {
        return Ok(SecretOrigin::Absent);
    }
    let f: Vec<&str> = text.split('\t').collect();
    if f.len() != 5 {
        return Err(BastionError::failure(
            "BST-6011",
            format!(
                "cannot read the origin of Secret {name}: expected 5 fields, got {}",
                f.len()
            ),
        ));
    }
    let head = format!("{}\t{}", f[0], f[1]);
    if parse_live_owner(eff, "secret", name, &head)? == LiveOwner::Ours {
        return Ok(SecretOrigin::Ours);
    }
    Ok(SecretOrigin::Other {
        external_secrets: f[2].split_whitespace().map(str::to_string).collect(),
        certificate: f[3].trim().to_string(),
        resource_version: f[4].trim().to_string(),
    })
}

/// Non-secret cluster-side ESO Nexus key provenance persisted on `ConfigMap/ferrum-bastion-target`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetBindingEsoMeta {
    pub fingerprint: Option<String>,
    pub eso_ref: Option<crate::state::EsoKeyRef>,
    pub nexus_storage: Option<String>,
}

pub(crate) fn merge_target_binding_nexus_storage(
    existing: Option<&str>,
    incoming: Option<&str>,
) -> Option<String> {
    let rank = |s: &str| match s {
        "referenced" => 4,
        "unknown-legacy" => 3,
        "managed-postgres" => 2,
        "sqlite" => 1,
        _ => 0,
    };
    match (existing, incoming) {
        (Some(a), Some(b)) => Some(if rank(a) >= rank(b) { a } else { b }.to_string()),
        (Some(a), None) => Some(a.to_string()),
        (None, Some(b)) => Some(b.to_string()),
        (None, None) => None,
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
    /// VM inventory aliases explicitly approved via `--accept-vm-host-id` for this run.
    /// Their previous `vmHostIds` bindings stay intact on disk until `identify.yml` succeeds
    /// and observes the replacement machine identities.
    pub accept_vm_host_ids: BTreeSet<String>,
    /// Targets whose first-attempt `ExternalSecret/ferrum-nexus-credentials` remote mapping was
    /// remapped during this run (so `verify_eso_synced_nexus_key` tolerates a stale invalid
    /// Secret until ESO reconciles the updated mapping within the rollout budget).
    pub remapped_nexus_eso: std::sync::Mutex<BTreeSet<String>>,
    /// Per external-inventory VM target, the enabled Ferrum product groups (`ferrum_foundry`,
    /// `ferrum_nexus`) verified during preflight that must remain populated when `site.yml`
    /// runs and emit `BASTION_PRODUCT_COMPLETE` markers before the target can succeed.
    pub required_vm_groups: BTreeMap<String, Vec<String>>,
    /// Per selected Ansible VM target, the exact preflight-approved `ferrum_nexus` host set
    /// (empty when that target is not authorized to deploy Nexus). Verified again on live
    /// inventory resolution before `identify.yml`/`site.yml` and passed as
    /// `bastion_allowed_nexus_hosts` so a dynamic inventory change cannot add Nexus writers.
    pub allowed_vm_nexus_hosts: BTreeMap<String, Vec<String>>,
    /// Standalone `verify` and `drift`: the deployment they check. Its gateway endpoints and VM
    /// hosts are those of the run that deployed it; the outputs file and the deployment record
    /// may already hold those of a later run that failed. `None` in a run, which checks its own.
    pub checked: Option<&'a crate::baseline::Deployed>,
    pub log: &'a (dyn Fn(&str) + Sync),
}

/// Last `n` lines of tool output, redacted. Redaction runs on the whole text first, so a
/// secret spanning several lines (a PEM key) is matched before the text is cut.
pub fn tail(redactor: &Redactor, text: &str, n: usize) -> String {
    let redacted = redactor.redact(text);
    let lines: Vec<&str> = redacted.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

/// First line of output whose beginning was not kept ([`CommandSpec::diagnostics_only`]).
const TRUNCATED: &str = "[earlier output truncated]";

/// In place of truncated output of which no part is known to be free of secret values.
const LEFT_OUT: &str =
    "[output left out: it was truncated, and what is left may hold part of a secret value]";

/// What Helm says about a release whose newest revision is `pending-*`.
const HELM_PENDING: &str = "another operation (install/upgrade/rollback) is in progress";

/// The last lines of a failed command's output, redacted; never a sensitive stdout. When the
/// lines shown reach back to where the output was cut, [`TRUNCATED`] or [`LEFT_OUT`] says so.
fn failure_detail(redactor: &Redactor, spec: &CommandSpec, out: &CommandOutput) -> String {
    fn kept<'t>(redactor: &Redactor, text: &'t str, truncated: bool) -> Cow<'t, str> {
        if !truncated {
            return Cow::Borrowed(text);
        }
        match redactor.after_cut(text) {
            Some(rest) => Cow::Owned(format!("{TRUNCATED}\n{rest}")),
            None => Cow::Borrowed(LEFT_OUT),
        }
    }
    let stdout = if spec.sensitive_stdout {
        Cow::Borrowed("")
    } else {
        kept(redactor, &out.stdout, out.stdout_truncated)
    };
    let stderr = kept(redactor, &out.stderr, out.stderr_truncated);
    tail(redactor, &format!("{stdout}\n{stderr}"), 15)
}

/// Name of the coordination Lease of a stack environment: `bastion.<stack>.<env>`. Stack and
/// environment are DNS labels (no dots), so distinct pairs never share a Lease.
pub fn lease_name(stack: &str, env: &str) -> String {
    format!("bastion.{stack}.{env}")
}

/// API path of a Lease, for `kubectl delete --raw` (namespace and name are DNS names: nothing to
/// escape).
pub fn lease_path(ns: &str, name: &str) -> String {
    format!("/apis/coordination.k8s.io/v1/namespaces/{ns}/leases/{name}")
}

/// `DeleteOptions` body that deletes an object only at `resource_version` (409 Conflict
/// otherwise).
pub fn lease_delete_options(resource_version: &str) -> Vec<u8> {
    json!({
        "kind": "DeleteOptions",
        "apiVersion": "v1",
        "preconditions": {"resourceVersion": resource_version},
    })
    .to_string()
    .into_bytes()
}

/// Detect the compose CLI: `docker compose` (plugin) or the standalone `docker-compose`.
/// The labels `docker` prints for each object of a Compose project listing, after its name:
/// the Compose project, then Bastion's stack, environment, ownership and target labels.
const COMPOSE_LABEL_FIELDS: &str = "\t{{.Label \"com.docker.compose.project\"}}\t{{.Label \"com.ferrumedge.bastion.stack\"}}\t{{.Label \"com.ferrumedge.bastion.environment\"}}\t{{.Label \"com.ferrumedge.bastion.ownership\"}}\t{{.Label \"com.ferrumedge.bastion.target\"}}";

/// How long one `docker` listing of a Compose project may take.
const COMPOSE_LISTING_TIMEOUT: Duration = Duration::from_secs(60);

/// The `docker` listings (kind, argv after `docker`) that find what `docker compose up` or
/// `down` of Compose project `project` acts on: its containers (by the project label), and all
/// networks and volumes, which [`parse_compose_listing`] narrows to the project's (Compose would
/// use a same-named network or volume it did not create, whatever its labels). Each line is the
/// name and [`COMPOSE_LABEL_FIELDS`], tab-separated; names and labels only.
pub fn compose_listings(project: &str) -> Vec<(&'static str, Vec<String>)> {
    let row = |name: &str| format!("{{{{{name}}}}}{COMPOSE_LABEL_FIELDS}");
    vec![
        (
            "container",
            vec![
                "ps".into(),
                "--all".into(),
                "--filter".into(),
                format!("label=com.docker.compose.project={project}"),
                "--format".into(),
                row(".Names"),
            ],
        ),
        (
            "network",
            vec![
                "network".into(),
                "ls".into(),
                "--format".into(),
                row(".Name"),
            ],
        ),
        (
            "volume",
            vec![
                "volume".into(),
                "ls".into(),
                "--format".into(),
                row(".Name"),
            ],
        ),
    ]
}

/// The `docker` listing (argv after `docker`) of Compose project `project`'s containers with the
/// networks each is attached to: full container ID, name, networks (comma-separated, empty when
/// none), the Compose one-off label and [`COMPOSE_LABEL_FIELDS`], tab-separated. Read by
/// [`parse_detached_containers`].
pub fn compose_network_listing(project: &str) -> Vec<String> {
    vec![
        "container".into(),
        "ls".into(),
        "--all".into(),
        "--no-trunc".into(),
        "--filter".into(),
        format!("label=com.docker.compose.project={project}"),
        "--format".into(),
        format!(
            "{{{{.ID}}}}\t{{{{.Names}}}}\t{{{{.Networks}}}}\t{{{{.Label \"com.docker.compose.oneoff\"}}}}{COMPOSE_LABEL_FIELDS}"
        ),
    ]
}

/// The containers of Compose project `project` in a [`compose_network_listing`] output that carry
/// this target's ownership labels and are attached to no network at all. Compose attaches every
/// container it creates to its networks (a `network_mode: none` or `host` service is listed as
/// `none` / `host`), so an empty list means Docker dropped the attachment, as it does when
/// publishing a port fails during start. `docker compose up` keeps such a container (its
/// configuration did not change) and it can never reach the project's other services again.
/// `docker compose run` one-off containers (`com.docker.compose.oneoff=True`) are never picked:
/// `up` does not manage or recreate them. Returns (container ID, name) pairs; the ID is what gets
/// removed, so a container created under the same name after the listing is never touched. A
/// line that is not nine tab-separated fields, or has no container ID, is an error (BST-6013).
pub fn parse_detached_containers(
    eff: &crate::model::Effective,
    target_name: &str,
    project: &str,
    text: &str,
) -> Result<Vec<(String, String)>> {
    let mut detached = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let f: Vec<&str> = line.split('\t').collect();
        let [id, name, networks, oneoff, proj, stack, env, own, target] = f[..] else {
            return Err(BastionError::failure(
                "BST-6013",
                format!(
                    "cannot read the container networks of Compose project {project}: unexpected line '{}'",
                    line.chars().take(120).collect::<String>()
                ),
            ));
        };
        let owned = !oneoff.trim().eq_ignore_ascii_case("true")
            && proj == project
            && stack == eff.stack()
            && env == eff.env.name
            && own == "managed"
            && target == target_name;
        if owned && networks.trim().is_empty() {
            let id = id.trim();
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(BastionError::failure(
                    "BST-6013",
                    format!(
                        "cannot read the container networks of Compose project {project}: no container ID for {}",
                        name.trim()
                    ),
                ));
            }
            detached.push((id.to_string(), name.trim().to_string()));
        }
    }
    Ok(detached)
}

/// The objects of Compose project `project` in a [`compose_listings`] output of `kind`: how
/// many there are, those without this target's ownership labels (as `kind name (detail)`), and
/// whether any legacy object carried matching stack/environment/ownership labels without a
/// `com.ferrumedge.bastion.target` label. An object is the project's when it carries the project
/// label, when it has no project label and is named `<project>_*`, or when its name is one of
/// `names`, the names the project's Compose files give their networks and volumes
/// ([`compose_resource_names`]), whatever project label it carries: `up` would use it and
/// `down --volumes` would delete it. A line that is not six tab-separated fields is an error
/// (BST-6013): what the project holds is never guessed.
pub fn parse_compose_listing(
    eff: &crate::model::Effective,
    target_name: &str,
    project: &str,
    kind: &str,
    text: &str,
    names: &BTreeSet<String>,
) -> Result<(usize, Vec<String>, bool)> {
    let prefix = format!("{project}_");
    let mut found = 0;
    let mut foreign = Vec::new();
    let mut saw_legacy_untargeted = false;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let f: Vec<&str> = line.split('\t').collect();
        let [name, proj, stack, env, own, target] = f[..] else {
            return Err(BastionError::failure(
                "BST-6013",
                format!(
                    "cannot read the {kind}s of Compose project {project}: unexpected line '{}'",
                    line.chars().take(120).collect::<String>()
                ),
            ));
        };
        let name = name.trim();
        if !(proj == project
            || (proj.is_empty() && name.starts_with(&prefix))
            || names.contains(name))
        {
            continue;
        }
        found += 1;
        if stack == eff.stack() && env == eff.env.name && own == "managed" {
            if target == target_name {
                continue;
            }
            if target.is_empty() {
                saw_legacy_untargeted = true;
                continue;
            }
        }
        let labels = if stack.is_empty() && env.is_empty() && own.is_empty() && target.is_empty() {
            "no Bastion ownership labels".to_string()
        } else if target.is_empty() {
            format!("labels stack={stack}, environment={env}, ownership={own}")
        } else {
            format!("labels stack={stack}, environment={env}, ownership={own}, target={target}")
        };
        let detail = if proj.is_empty() || proj == project {
            labels
        } else {
            format!("Compose project {proj}, {labels}")
        };
        foreign.push(format!("{kind} {name} ({detail})"));
    }
    Ok((found, foreign, saw_legacy_untargeted))
}

/// The Compose files `docker compose` loads from render directory `dir`: `COMPOSE_FILE` of
/// `bastion.env` (`:`-separated), else `compose.yaml` and, when present, `compose.override.yaml`.
fn compose_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let env_path = dir.join(compose::ENV_FILE);
    let env = std::fs::read_to_string(&env_path).map_err(|e| {
        BastionError::failure(
            "BST-6013",
            format!("cannot read {}: {e}", env_path.display()),
        )
    })?;
    let listed = env
        .lines()
        .filter_map(|l| l.trim().strip_prefix("COMPOSE_FILE="))
        .next_back()
        .map(|v| v.trim().trim_matches('"').trim_matches('\''));
    Ok(match listed {
        Some(v) if !v.is_empty() => v
            .split(':')
            .filter(|f| !f.is_empty())
            .map(|f| dir.join(f))
            .collect(),
        _ => {
            let mut files = vec![dir.join("compose.yaml")];
            let over = dir.join("compose.override.yaml");
            if over.exists() {
                files.push(over);
            }
            files
        }
    })
}

/// The names of the networks and volumes Compose project `project` uses, as Compose resolves
/// them from the Compose files of render directory `dir` (see [`compose_files`]): a top-level
/// network or volume is `name:` when set, else `<project>_<key>`; external ones are skipped
/// (Compose neither creates nor removes them). The project's default network
/// (`<project>_default`) is always included. A file that cannot be read or parsed, or a name
/// Compose would interpolate, is an error (BST-6013): the names are never guessed.
pub fn compose_resource_names(dir: &Path, project: &str) -> Result<BTreeSet<String>> {
    let unreadable = |what: String| BastionError::failure("BST-6013", what);
    let mut names = BTreeSet::from([format!("{project}_default")]);
    for file in compose_files(dir)? {
        let text = std::fs::read_to_string(&file)
            .map_err(|e| unreadable(format!("cannot read {}: {e}", file.display())))?;
        let doc: Value = serde_norway::from_str(&text).map_err(|e| {
            unreadable(format!(
                "cannot read the Compose file {}: {e}",
                file.display()
            ))
        })?;
        for section in ["networks", "volumes"] {
            let entries = match doc.get(section) {
                None | Some(Value::Null) => continue,
                Some(Value::Object(m)) => m,
                Some(_) => {
                    return Err(unreadable(format!(
                        "cannot read the Compose file {}: top-level {section} is not a map",
                        file.display()
                    )));
                }
            };
            for (key, spec) in entries {
                if spec
                    .get("external")
                    .is_some_and(|x| x != &Value::Bool(false))
                {
                    continue;
                }
                let name = match spec.get("name") {
                    None | Some(Value::Null) => format!("{project}_{key}"),
                    Some(Value::String(n)) if !n.contains('$') => n.clone(),
                    Some(other) => {
                        return Err(unreadable(format!(
                            "cannot resolve the name of {section} {key} in {} ({other}): Bastion does not interpolate Compose names",
                            file.display()
                        )));
                    }
                };
                names.insert(name);
            }
        }
    }
    Ok(names)
}

/// Classify Nexus's configured database storage mode for a non-Kubernetes target (Compose or VM):
/// `"referenced"`, `"managed-postgres"`, or `"sqlite"`, returning `None` when Nexus is disabled
/// or `target` is Kubernetes. SQLite is always classified as `"sqlite"` (it has no external URL
/// and lives on the local volume/directory regardless of `ownership`).
pub fn non_k8s_nexus_storage_mode(
    eff: &crate::model::Effective,
    target: &crate::model::Target,
) -> Option<&'static str> {
    if !eff.nexus_enabled() || target.kind == TargetType::Kubernetes {
        return None;
    }
    let Some(db_key) = eff.products.nexus.database.as_deref() else {
        return Some("sqlite");
    };
    match eff.databases.get(db_key) {
        Some(d) if d.engine == crate::model::DbEngine::Sqlite => Some("sqlite"),
        Some(d) if d.ownership == crate::model::Ownership::Referenced => Some("referenced"),
        Some(d)
            if d.ownership == crate::model::Ownership::Managed
                && d.engine == crate::model::DbEngine::Postgres =>
        {
            Some("managed-postgres")
        }
        _ => Some("referenced"),
    }
}

/// Enforce Nexus's minimum 32-character requirement for `NEXUS_SECRET_KEY` without printing the
/// secret value (`BST-6112`).
pub fn validate_nexus_key_length(what: &str, key: &str) -> Result<()> {
    let len = key.chars().count();
    if len < 32 {
        return Err(BastionError::usage(
            "BST-6112",
            format!(
                "{what} is too short for NEXUS_SECRET_KEY: Ferrum Nexus requires at least 32 characters (got {len})"
            ),
        )
        .with_hint(crate::secrets::nexus_key_length_hint()));
    }
    Ok(())
}

/// Structured ExternalSecret mapping for `nexusSecretKey` when configured via `externalSecret:`.
pub fn nexus_eso_ref(eff: &crate::model::Effective) -> Option<crate::state::EsoKeyRef> {
    match eff.secrets.get(secretplan::NEXUS_SECRET_KEY) {
        Some(SecretRef::ExternalSecret(e)) => Some(crate::state::EsoKeyRef {
            store_kind: e.store_kind().to_string(),
            store_name: e.store_name.clone(),
            remote_key: e.remote_key.clone(),
            property: e
                .property
                .as_deref()
                .filter(|p| !p.is_empty())
                .map(str::to_string),
        }),
        _ => None,
    }
}

/// Parse the structured `secret-key` ExternalSecret mapping and whether ESO has ever synced from a
/// Kubernetes `ExternalSecret` JSON document.
fn parse_external_secret_nexus_info(json_text: &str) -> Option<(crate::state::EsoKeyRef, bool)> {
    let v: Value = serde_json::from_str(json_text.trim()).ok()?;
    let spec = v.get("spec")?.as_object()?;
    let top_store = spec.get("secretStoreRef").and_then(Value::as_object);
    let data = spec.get("data")?.as_array()?;
    let item = data
        .iter()
        .find(|e| e.get("secretKey").and_then(Value::as_str) == Some("secret-key"))?
        .as_object()?;
    let item_store = item
        .get("sourceRef")
        .and_then(|s| s.get("storeRef"))
        .and_then(Value::as_object);
    let store = item_store.or(top_store)?;
    let store_name = store.get("name").and_then(Value::as_str)?.trim();
    if store_name.is_empty() {
        return None;
    }
    let store_kind = store
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(crate::model::DEFAULT_STORE_KIND);
    let remote = item.get("remoteRef")?.as_object()?;
    let remote_key = remote.get("key").and_then(Value::as_str)?.trim();
    if remote_key.is_empty() {
        return None;
    }
    let property = remote
        .get("property")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    let status = v.get("status").and_then(Value::as_object);
    let ever_synced = status.is_some_and(|st| {
        st.get("syncedResourceVersion")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
            || st
                .get("refreshTime")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            || st
                .get("conditions")
                .and_then(Value::as_array)
                .is_some_and(|cs| {
                    cs.iter().any(|c| {
                        c.get("type").and_then(Value::as_str) == Some("Ready")
                            && c.get("status").and_then(Value::as_str) == Some("True")
                    })
                })
    });
    Some((
        crate::state::EsoKeyRef {
            store_kind: store_kind.to_string(),
            store_name: store_name.to_string(),
            remote_key: remote_key.to_string(),
            property,
        },
        ever_synced,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnsibleNexusKeyState {
    Present {
        fingerprint: String,
        drivers: Vec<Option<String>>,
    },
    Conflict,
    UnverifiedData,
    Fresh,
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parse and aggregate ALL `BASTION_NEXUS_KEY_STATE` lines emitted across Nexus hosts by read-only
/// `playbooks/identify.yml`. Strictly fail-closed regardless of host output order:
/// `Conflict` (or disagreeing fingerprints across hosts) > `UnverifiedData` > `Present` > `Fresh`.
pub fn parse_ansible_nexus_key_state(stdout: &str) -> Option<AnsibleNexusKeyState> {
    let mut saw_unverified = false;
    let mut saw_fresh = false;
    let mut agreed_fp: Option<String> = None;
    let mut drivers: Vec<Option<String>> = Vec::new();
    for line in stdout.lines() {
        let Some(pos) = line.find("BASTION_NEXUS_KEY_STATE ") else {
            continue;
        };
        let rest = &line[pos + "BASTION_NEXUS_KEY_STATE ".len()..];
        let mut state: Option<&str> = None;
        let mut sha: Option<&str> = None;
        let mut driver: Option<&str> = None;
        for tok in rest.split_whitespace() {
            let tok = tok.trim_matches(|c: char| c == '"' || c == '\'' || c == ',' || c == '}');
            if let Some(v) = tok.strip_prefix("state=") {
                state = Some(v);
            } else if let Some(v) = tok.strip_prefix("sha256=") {
                sha = Some(v);
            } else if let Some(v) = tok.strip_prefix("driver=")
                && !v.is_empty()
                && v != "unknown"
            {
                driver = Some(v);
            }
        }
        match state {
            Some("conflict") => return Some(AnsibleNexusKeyState::Conflict),
            Some("present") => {
                let Some(hex) = sha.filter(|h| is_sha256_hex(h)) else {
                    return Some(AnsibleNexusKeyState::Conflict);
                };
                let fp = format!("sha256:{}", hex.to_ascii_lowercase());
                if let Some(prev) = agreed_fp.as_deref()
                    && prev != fp
                {
                    return Some(AnsibleNexusKeyState::Conflict);
                }
                agreed_fp = Some(fp);
                drivers.push(driver.map(str::to_string));
            }
            Some("unverified_data") => {
                saw_unverified = true;
            }
            Some("fresh") => {
                saw_fresh = true;
            }
            _ => {}
        }
    }
    if saw_unverified {
        return Some(AnsibleNexusKeyState::UnverifiedData);
    }
    if let Some(fingerprint) = agreed_fp {
        return Some(AnsibleNexusKeyState::Present {
            fingerprint,
            drivers,
        });
    }
    if saw_fresh {
        return Some(AnsibleNexusKeyState::Fresh);
    }
    None
}

/// Parse and aggregate ALL `BASTION_NEXUS_KEY_FINGERPRINT host=<h> sha256=<64hex> driver=<driver>`
/// lines emitted by `ansible/roles/ferrum_nexus/tasks/remove.yml` before deleting files.
/// Fails closed (`BST-6113`) if two hosts report disagreeing fingerprints.
pub fn parse_ansible_nexus_key_fingerprints(stdout: &str) -> Result<Option<(String, Vec<String>)>> {
    let mut agreed_fp: Option<String> = None;
    let mut drivers: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let Some(pos) = line.find("BASTION_NEXUS_KEY_FINGERPRINT ") else {
            continue;
        };
        let rest = &line[pos + "BASTION_NEXUS_KEY_FINGERPRINT ".len()..];
        let mut sha: Option<&str> = None;
        let mut driver = "unknown".to_string();
        for tok in rest.split_whitespace() {
            let tok = tok.trim_matches(|c: char| c == '"' || c == '\'' || c == ',' || c == '}');
            if let Some(v) = tok.strip_prefix("sha256=") {
                sha = Some(v);
            } else if let Some(v) = tok.strip_prefix("driver=")
                && !v.is_empty()
            {
                driver = v.to_string();
            }
        }
        if let Some(hex) = sha.filter(|h| is_sha256_hex(h)) {
            let fp = format!("sha256:{}", hex.to_ascii_lowercase());
            if let Some(prev) = agreed_fp.as_deref()
                && prev != fp
            {
                return Err(BastionError::failure(
                    "BST-6113",
                    "VM hosts reported conflicting NEXUS_SECRET_KEY fingerprints during removal; refusing to discard disagreement",
                ));
            }
            agreed_fp = Some(fp);
            drivers.push(driver);
        }
    }
    Ok(agreed_fp.map(|fp| (fp, drivers)))
}

/// Return the recorded managed-PostgreSQL PVC creation UID when `prev_k8s` proves this state
/// directory previously deployed managed PostgreSQL on this target and has NEVER deployed Nexus
/// (`ferrum-nexus-credentials` keys, generated/external `nexusSecretKey` fingerprint, or recorded
/// Nexus storage). Shared by both generated-mode recovery and external `nexusSecretKey` guards so
/// first-time Nexus enablement on an existing Edge + managed-PostgreSQL cluster can verify live
/// ownership, PVC UID equality, and `pg_database` catalog absence.
fn known_pg_without_nexus_pvc_uid(
    prev_k8s: Option<&crate::state::KubernetesRecord>,
) -> Option<String> {
    prev_k8s.and_then(|k| {
        let has_pg = k
            .secret_fingerprints
            .contains_key(secretplan::POSTGRES_PASSWORD)
            || k.secret_keys.contains_key("ferrum-postgres-credentials");
        let has_nexus = k.secret_keys.contains_key("ferrum-nexus-credentials")
            || k.secret_fingerprints
                .contains_key(secretplan::NEXUS_SECRET_KEY)
            || k.external_nexus_key_fingerprint.is_some()
            || !k.all_nexus_storages().is_empty();
        if has_pg && !has_nexus {
            k.postgres_pvc_uid.clone()
        } else {
            None
        }
    })
}

/// Classify Nexus's configured Kubernetes database storage mode (`"referenced"`,
/// `"managed-postgres"`, or `"sqlite"`), returning `None` when Nexus is not in `lay`.
/// Inspects only Nexus's own database and `ferrum-nexus-db` Secret — never whether Edge or
/// another product in `lay` uses Bastion-managed PostgreSQL.
pub fn nexus_storage_mode(
    eff: &crate::model::Effective,
    lay: &kubernetes::Layout,
) -> Option<&'static str> {
    if !lay.releases.iter().any(|r| r.product == "nexus") {
        return None;
    }
    if eff
        .products
        .nexus
        .database
        .as_deref()
        .and_then(|k| eff.databases.get(k))
        .is_some_and(|d| {
            d.engine != crate::model::DbEngine::Sqlite
                && d.ownership == crate::model::Ownership::Referenced
        })
        || lay.secrets.iter().any(|sec| {
            sec.name == "ferrum-nexus-db"
                && sec
                    .keys
                    .iter()
                    .any(|k| matches!(k.source, KeySource::DatabaseUrl(_)))
        })
    {
        Some("referenced")
    } else if eff.nexus_database().is_some_and(|(_, d)| {
        d.engine == crate::model::DbEngine::Postgres
            && d.ownership == crate::model::Ownership::Managed
    }) || lay.secrets.iter().any(|sec| {
        sec.name == "ferrum-nexus-db"
            && sec
                .keys
                .iter()
                .any(|k| matches!(k.source, KeySource::ManagedDatabaseUrl { .. }))
    }) {
        Some("managed-postgres")
    } else {
        Some("sqlite")
    }
}

pub fn detect_compose(runner: &dyn Runner) -> Result<Vec<String>> {
    // An operator interrupt during a probe stops the run; it is not "Compose is missing".
    let interrupted = |e: RunError| BastionError::failure("BST-6005", e.to_string());
    let probe = CommandSpec::new("docker", ["compose", "version"]).timeout(Duration::from_secs(20));
    match runner.run(&probe) {
        Ok(o) if o.success() => return Ok(vec!["docker".into(), "compose".into()]),
        Err(e @ RunError::Interrupted(_)) => return Err(interrupted(e)),
        _ => {}
    }
    let probe = CommandSpec::new("docker-compose", ["version"]).timeout(Duration::from_secs(20));
    match runner.run(&probe) {
        Ok(o) if o.success() => Ok(vec!["docker-compose".into()]),
        Err(e @ RunError::Interrupted(_)) => Err(interrupted(e)),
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
            e @ RunError::Interrupted(_) => BastionError::failure("BST-6005", e.to_string()),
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
            let detail = failure_detail(&self.redactor, spec, &out);
            let err = BastionError::failure(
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
            );
            // Helm refuses every later upgrade of a release that a killed `helm` left pending.
            return Err(
                if spec.program == "helm" && out.stderr.contains(HELM_PENDING) {
                    err.with_hint("if no other Helm runs on this release, an earlier run was killed and left it pending: remove the pending revision as docs/guides/troubleshooting.md says (\"another operation (install/upgrade/rollback) is in progress\"), then deploy again")
                } else {
                    err
                },
            );
        }
        Ok(out)
    }

    /// [`Executor::run`] for a command whose output nobody reads: only the end of it is kept, to
    /// explain a failure.
    pub fn run_for_status(&self, spec: CommandSpec) -> Result<()> {
        self.run(&spec.diagnostics_only()).map(|_| ())
    }

    /// Idempotent read: retried up to twice on failure (never for mutations).
    pub fn run_read(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        let mut last = None;
        for attempt in 0..3 {
            match self.run(spec) {
                Ok(o) => return Ok(o),
                Err(e)
                    if e.exit == crate::error::Exit::MissingDependency || e.code == "BST-6005" =>
                {
                    return Err(e);
                }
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

    /// Resolve eligible Ferrum hosts and populated Ferrum groups from an external Ansible
    /// inventory (`ansible-inventory --list`). Set `allow_empty` only during `destroy` when every
    /// recorded host is explicitly retired. When `tc.dir/ansible.cfg` does not exist yet (for
    /// example during pre-render validation), probes in a temporary scratch directory using the
    /// Resolve eligible Ferrum hosts and per-group host sets from an external Ansible inventory
    /// (`tc.dir/ansible.cfg` when present, otherwise a fresh scratch directory carrying the
    /// candidate embedded `ansible/ansible.cfg`).
    pub fn resolve_external_vm_group_members(
        &self,
        tc: &TargetCtx,
        allow_empty: bool,
    ) -> Result<(BTreeSet<String>, InventoryGroupMembers)> {
        if tc.dir.join("ansible.cfg").is_file() {
            self.resolve_external_vm_group_members_in(tc, &tc.dir, allow_empty)
        } else {
            self.resolve_external_vm_group_members_scratch(tc, allow_empty)
        }
    }

    /// Resolve eligible Ferrum hosts and populated Ferrum groups from an external Ansible
    /// inventory inside `tc.dir` (when `ansible.cfg` is already rendered there) or a fresh
    /// candidate embedded `ansible/ansible.cfg` without modifying `.bastion/deployed`.
    pub fn resolve_external_vm_hosts_with_groups(
        &self,
        tc: &TargetCtx,
        allow_empty: bool,
    ) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
        let (resolved, members) = self.resolve_external_vm_group_members(tc, allow_empty)?;
        Ok((resolved, members.into_keys().collect()))
    }

    /// Resolve eligible Ferrum hosts and per-group host sets from an external Ansible inventory
    /// inside a fresh scratch directory carrying the candidate embedded `ansible.cfg` so
    /// `.bastion/deployed` is never read or modified during preflight.
    pub fn resolve_external_vm_group_members_scratch(
        &self,
        tc: &TargetCtx,
        allow_empty: bool,
    ) -> Result<(BTreeSet<String>, InventoryGroupMembers)> {
        struct ScratchGuard(PathBuf);
        impl Drop for ScratchGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = self
            .ctx
            .state
            .runtime_dir()
            .join(format!("ansible-probe-{}", crate::util::random_hex(4)?));
        let _guard = ScratchGuard(dir.clone());
        let cfg = crate::embedded::get("ansible/ansible.cfg")
            .map(|f| f.contents)
            .unwrap_or(b"[defaults]\nhost_key_checking = true\n");
        let _ = runtime_file(&dir, "ansible.cfg", cfg, 0o600)?;
        let inv_spec = tc.ansible_inventory_in(self.ctx, &dir);
        let inv_out = self.probe(&inv_spec)?;
        if inv_out.timed_out || !inv_out.success() {
            return Err(BastionError::failure(
                "BST-6015",
                format!(
                    "ansible-inventory --list failed ({}): refusing to proceed without resolving external inventory coverage",
                    self.redactor.redact(inv_out.stderr.trim())
                ),
            ));
        }
        let (resolved, members) = parse_ansible_inventory_group_members(&inv_out.stdout)?;
        if resolved.is_empty() && !allow_empty {
            return Err(BastionError::failure(
                "BST-6015",
                "external VM inventory defines no hosts in any Ferrum group (ferrum_edge, ferrum_cp, ferrum_dp, ferrum_foundry, ferrum_nexus)",
            ));
        }
        Ok((resolved, members))
    }

    /// Resolve eligible Ferrum hosts and populated Ferrum groups from an external Ansible
    /// inventory inside a fresh scratch directory carrying the candidate embedded `ansible.cfg`
    /// so `.bastion/deployed` is never read or modified during preflight.
    pub fn resolve_external_vm_hosts_with_groups_scratch(
        &self,
        tc: &TargetCtx,
        allow_empty: bool,
    ) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
        let (resolved, members) =
            self.resolve_external_vm_group_members_scratch(tc, allow_empty)?;
        Ok((resolved, members.into_keys().collect()))
    }

    /// Resolve eligible Ferrum hosts and per-group host sets from an external Ansible inventory
    /// using `workdir` and `workdir/ansible.cfg`.
    pub fn resolve_external_vm_group_members_in(
        &self,
        tc: &TargetCtx,
        workdir: &Path,
        allow_empty: bool,
    ) -> Result<(BTreeSet<String>, InventoryGroupMembers)> {
        let inv_spec = tc.ansible_inventory_in(self.ctx, workdir);
        let inv_out = self.probe(&inv_spec)?;
        if inv_out.timed_out || !inv_out.success() {
            return Err(BastionError::failure(
                "BST-6015",
                format!(
                    "ansible-inventory --list failed ({}): refusing to proceed without resolving external inventory coverage",
                    self.redactor.redact(inv_out.stderr.trim())
                ),
            ));
        }
        let (resolved, members) = parse_ansible_inventory_group_members(&inv_out.stdout)?;
        if resolved.is_empty() && !allow_empty {
            return Err(BastionError::failure(
                "BST-6015",
                "external VM inventory defines no hosts in any Ferrum group (ferrum_edge, ferrum_cp, ferrum_dp, ferrum_foundry, ferrum_nexus)",
            ));
        }
        Ok((resolved, members))
    }

    /// Resolve eligible Ferrum hosts and populated Ferrum groups from an external Ansible
    /// inventory using `workdir` and `workdir/ansible.cfg`.
    pub fn resolve_external_vm_hosts_with_groups_in(
        &self,
        tc: &TargetCtx,
        workdir: &Path,
        allow_empty: bool,
    ) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
        let (resolved, members) =
            self.resolve_external_vm_group_members_in(tc, workdir, allow_empty)?;
        Ok((resolved, members.into_keys().collect()))
    }

    /// Resolve eligible Ferrum hosts (and whether `ferrum_nexus` has any host) from an external
    /// Ansible inventory (`ansible-inventory --list`). Set `allow_empty` only during `destroy`
    /// when every recorded host is explicitly retired.
    pub fn resolve_external_vm_hosts_with_nexus(
        &self,
        tc: &TargetCtx,
        allow_empty: bool,
    ) -> Result<(BTreeSet<String>, bool)> {
        let (resolved, groups) = self.resolve_external_vm_hosts_with_groups(tc, allow_empty)?;
        Ok((resolved, groups.contains("ferrum_nexus")))
    }

    /// Resolve eligible Ferrum hosts from an external Ansible inventory (`ansible-inventory --list`).
    /// Set `allow_empty` only during `destroy` when every recorded host is explicitly retired.
    pub fn resolve_external_vm_hosts(
        &self,
        tc: &TargetCtx,
        allow_empty: bool,
    ) -> Result<BTreeSet<String>> {
        Ok(self
            .resolve_external_vm_hosts_with_nexus(tc, allow_empty)?
            .0)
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
            e @ RunError::Interrupted(_) => BastionError::failure("BST-6005", e.to_string()),
        })
    }

    pub fn run_step(
        &self,
        tc: &TargetCtx,
        s: &Step,
        shared_run: &crate::state::RunJournal,
    ) -> Result<StepOutcome> {
        let done: Result<String> = match &s.kind {
            StepKind::Verify => return self.verify_step(tc),
            StepKind::InfraInit | StepKind::InfraPlan | StepKind::InfraApply => {
                self.infra_step(tc, &s.kind)
            }
            StepKind::ComposeSecrets => self.compose_secrets(tc),
            StepKind::ComposeUp => {
                self.compose_ownership(tc)?;
                self.compose_network_subnet(tc)?;
                self.compose_nexus_build(tc)?;
                let recreated = self.compose_remove_detached(tc)?;
                if !recreated.is_empty() {
                    // Removal can take a stop grace period: check again that the project holds
                    // only this target's objects before `up --remove-orphans` acts on all of it.
                    self.compose_ownership(tc)?;
                }
                self.run_for_status(tc.compose_up()).map_err(|e| {
                    if e.message.contains("Pool overlaps") {
                        let subnet = compose::network_subnet(self.ctx.eff, &tc.target);
                        e.with_hint(format!(
                            "another Docker network on this host overlaps this project's network {subnet} (another Compose project or stack, or a network created outside Bastion); set compose.networkSubnet on target {} to a free range, re-lock and deploy again",
                            tc.target.name
                        ))
                    } else {
                        e
                    }
                })?;
                let daemon_id = self.docker_daemon_id()?;
                let uses_pg = compose::profiles(self.ctx.eff).contains(&"postgres");
                if (uses_pg || daemon_id.is_some())
                    && let Some(mut rec) = crate::state::DeploymentRecord::load(
                        self.ctx.state,
                        self.ctx.stack(),
                        self.ctx.env(),
                        &tc.target.name,
                    )?
                {
                    if uses_pg {
                        rec.compose_postgres_created = true;
                    }
                    if let Some(id) = daemon_id {
                        rec.compose_daemon_id = Some(id);
                    }
                    rec.save(self.ctx.state)?;
                }
                let project = compose::project_name(self.ctx.eff, &tc.target);
                Ok(if recreated.is_empty() {
                    format!("compose project {project} is up")
                } else {
                    format!(
                        "compose project {project} is up (recreated {}: attached to no network after an earlier failed start)",
                        recreated.join(", ")
                    )
                })
            }
            StepKind::K8sPreflight => self.k8s_preflight(tc),
            StepKind::K8sNamespace => self.k8s_namespace(tc),
            StepKind::K8sLease => {
                let msg = self.k8s_lease(tc)?;
                let lay = self.layout(tc)?;
                self.verify_or_bind_k8s_target(tc, lay, true, None)?;
                Ok(msg)
            }
            StepKind::K8sSecrets => self.k8s_secrets(tc, shared_run),
            StepKind::K8sManifests => self.k8s_manifests(tc),
            StepKind::K8sConfig => self.k8s_config(tc),
            StepKind::K8sRelease(name) => {
                let l = tc
                    .layout
                    .as_ref()
                    .ok_or_else(|| BastionError::failure("BST-6010", "no layout"))?;
                let rel = l.releases.iter().find(|r| &r.name == name).ok_or_else(|| {
                    BastionError::failure("BST-6010", format!("unknown release {name}"))
                })?;
                self.check_release_owner(tc, l, name)?;
                let mut helm_sets: Vec<String> = Vec::new();
                if rel.product == "nexus" {
                    // For EVERY ESO-backed Nexus deploy (both first-time installs and rebuilds
                    // against surviving data), wait briefly for External Secrets Operator to
                    // materialize an ESO-owned `ferrum-nexus-credentials/secret-key` (validating
                    // `>= 32` chars and matching any retained `external_nexus_key_fingerprint`)
                    // BEFORE installing/upgrading `ferrum-nexus`. Then stage the verified key into
                    // a Bastion-owned `immutable: true` Secret (`ferrum-nexus-key-<fp12>`) and pin
                    // `NEXUS_SECRET_KEY` to it via `--set secretKeySecret=...` so ESO refreshes of
                    // `ferrum-nexus-credentials` keep rotating `admin-jwt-secret` / `smtp-password`
                    // without ever injecting an unverified `NEXUS_SECRET_KEY` into Nexus pods.
                    if let Some(eso_ref) = nexus_eso_ref(self.ctx.eff) {
                        let rec_fp = crate::state::DeploymentRecord::load(
                            self.ctx.state,
                            self.ctx.stack(),
                            self.ctx.env(),
                            &tc.target.name,
                        )?
                        .and_then(|r| r.kubernetes)
                        .and_then(|k| k.external_nexus_key_fingerprint);
                        let cm_meta = self.target_binding_eso_metadata(tc)?;
                        let cm_fp = cm_meta.fingerprint;
                        let expected_fp = match (rec_fp, cm_fp) {
                            (Some(a), Some(b)) if a != b => {
                                return Err(BastionError::failure(
                                    "BST-6113",
                                    format!(
                                        "refusing to deploy ferrum-nexus on target {}: local DeploymentRecord and ConfigMap {}/{} record conflicting ESO Nexus key fingerprints",
                                        tc.target.name,
                                        l.namespace,
                                        kubernetes::TARGET_BINDING_CM
                                    ),
                                )
                                .with_hint(
                                    "verify which NEXUS_SECRET_KEY matches the surviving Nexus database before redeploying",
                                ));
                            }
                            (Some(a), _) => Some(a),
                            (None, Some(b)) => Some(b),
                            (None, None) => None,
                        };
                        if expected_fp.is_none()
                            && !tc.had_prior_state
                            && (self.helm_nexus_release_exists(tc)?
                                || self.owned_nexus_deployment_secret_key_secret(tc)?.is_some()
                                || self.nexus_has_pvc(tc)?)
                        {
                            return Err(BastionError::failure(
                                "BST-6113",
                                format!(
                                    "refusing to upgrade established ESO-backed ferrum-nexus on target {} from a fresh state directory: neither ConfigMap {}/{} nor local state records nexusEsoFingerprint to verify the remote store has not drifted",
                                    tc.target.name,
                                    l.namespace,
                                    kubernetes::TARGET_BINDING_CM
                                ),
                            )
                            .with_hint(
                                "run from the state directory that deployed this target so Bastion can backfill nexusEsoFingerprint onto ConfigMap ferrum-bastion-target, or verify and record the original key fingerprint before upgrading",
                            ));
                        }
                        let retry_stale_invalid = self
                            .remapped_nexus_eso
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .contains(&tc.target.name);
                        let (verified_fp, verified_key) = self.verify_eso_synced_nexus_key(
                            tc,
                            &l.namespace,
                            expected_fp.as_deref(),
                            retry_stale_invalid,
                        )?;
                        // Persist the verified fingerprint and ESO mapping BEFORE `helm upgrade`
                        // can start a Nexus pod with this key — in BOTH `DeploymentRecord` and
                        // `ConfigMap/ferrum-bastion-target` — so later rollouts (including from
                        // fresh CI runners) and teardowns detect silent remote-store drift even if
                        // Helm subsequently fails.
                        // Merge historical local Nexus storages alongside the current layout's
                        // storage mode so upgrading or switching from a referenced database to
                        // SQLite never downgrades cluster-side `nexusStorage` provenance.
                        let mut merged_eso_storage =
                            nexus_storage_mode(self.ctx.eff, l).map(str::to_string);
                        if let Some(rec) = crate::state::DeploymentRecord::load(
                            self.ctx.state,
                            self.ctx.stack(),
                            self.ctx.env(),
                            &tc.target.name,
                        )? && let Some(k) = rec.kubernetes.as_ref()
                        {
                            for st in k.all_nexus_storages() {
                                merged_eso_storage = merge_target_binding_nexus_storage(
                                    merged_eso_storage.as_deref(),
                                    Some(st.as_str()),
                                );
                            }
                        }
                        self.persist_target_binding_eso_metadata(
                            tc,
                            &l.namespace,
                            &verified_fp,
                            Some(&eso_ref),
                            merged_eso_storage.as_deref(),
                        )?;
                        if let Some(mut rec) = crate::state::DeploymentRecord::load(
                            self.ctx.state,
                            self.ctx.stack(),
                            self.ctx.env(),
                            &tc.target.name,
                        )? && let Some(k) = rec.kubernetes.as_mut()
                        {
                            if k.external_nexus_key_fingerprint.is_none() {
                                k.external_nexus_key_fingerprint = Some(verified_fp.clone());
                            }
                            if k.external_nexus_eso_ref.is_none() {
                                k.external_nexus_eso_ref =
                                    Some(crate::state::StoredEsoKeyRef::Structured(eso_ref));
                            }
                            rec.save(self.ctx.state)?;
                        }
                        let pinned = self.ensure_immutable_nexus_eso_key_secret(
                            tc,
                            &l.namespace,
                            &verified_fp,
                            &verified_key,
                        )?;
                        helm_sets.push(format!("secretKeySecret={pinned}"));
                    }
                    if let Some(st) = nexus_storage_mode(self.ctx.eff, l) {
                        self.record_nexus_storage_durable(
                            tc,
                            &l.namespace,
                            st,
                            None,
                            self.uses_generated_nexus_key(l),
                            false,
                            false,
                        )?;
                    }
                }
                let pre_upgrade_pvc_absent = if rel.product == "postgres" {
                    matches!(
                        self.live_owner(tc, "pvc", "data-ferrum-postgres-0"),
                        Ok(LiveOwner::Absent)
                    )
                } else {
                    false
                };
                let force_conflicts = self.helm_release_server_side(tc, &rel.name)?;
                self.run_for_status(tc.helm_upgrade_with_sets(rel, &helm_sets, force_conflicts))?;
                if l.releases.last().is_some_and(|r| &r.name == name) {
                    self.prune_stale_secret_keys(tc, l)?;
                }
                if rel.product == "nexus"
                    && let Some(mut rec) = crate::state::DeploymentRecord::load(
                        self.ctx.state,
                        self.ctx.stack(),
                        self.ctx.env(),
                        &tc.target.name,
                    )?
                    && let Some(k) = rec.kubernetes.as_mut()
                {
                    // Update or clear `external_nexus_eso_ref` ONLY once `helm upgrade
                    // ferrum-nexus` actually succeeds, so an interrupted migration never leaves
                    // the target unable to return to its unchanged ESO configuration.
                    k.external_nexus_eso_ref =
                        nexus_eso_ref(self.ctx.eff).map(crate::state::StoredEsoKeyRef::Structured);
                    rec.save(self.ctx.state)?;
                }
                if rel.product == "postgres"
                    && let Some(mut rec) = crate::state::DeploymentRecord::load(
                        self.ctx.state,
                        self.ctx.stack(),
                        self.ctx.env(),
                        &tc.target.name,
                    )?
                    && let Some(k) = rec.kubernetes.as_mut()
                {
                    // Only certify `postgres_pvc_uid` when this run actually created
                    // `data-ferrum-postgres-0` (absent before the Helm upgrade) and no different
                    // UID was previously recorded. Clear on affirmative absence, foreign
                    // ownership, or UID mismatch; preserve any existing recorded UID on a
                    // transient read error so a timeout does not erase valid creation proof.
                    if let Ok(live_uid) = self.owned_pvc_uid(tc, "data-ferrum-postgres-0") {
                        let next_uid = if pre_upgrade_pvc_absent {
                            match (&k.postgres_pvc_uid, &live_uid) {
                                (None, Some(uid)) => Some(uid.clone()),
                                (Some(prev), Some(uid)) if prev == uid => Some(uid.clone()),
                                _ => None,
                            }
                        } else {
                            match (&k.postgres_pvc_uid, &live_uid) {
                                (Some(prev), Some(uid)) if prev == uid => Some(uid.clone()),
                                _ => None,
                            }
                        };
                        if k.postgres_pvc_uid != next_uid {
                            k.postgres_pvc_uid = next_uid;
                            rec.save(self.ctx.state)?;
                        }
                    }
                }
                Ok(format!("release {name} deployed"))
            }
            StepKind::VmSecrets => {
                let env = self.vm_env(&tc.target)?;
                self.verify_vm_nexus_secret_key(tc, &env)?;
                Ok(format!("{} secret variables resolved", env.len()))
            }
            StepKind::VmPlaybook => {
                if !tc.dir.join(render::vm::PLAYBOOK).is_file() {
                    return Err(BastionError::missing(
                        "BST-6120",
                        "the Ansible bundle (ansible/playbooks/site.yml) is not part of this ferrum-bastion build; VM targets cannot be deployed",
                    ));
                }
                // Before mutating any host:
                // 1. For external inventories, resolve eligible Ferrum hosts via
                //    `ansible-inventory --list` and persist them in DeploymentRecord.vmHosts,
                //    pinning both `--limit` and `bastion_allowed_hosts` so a dynamic inventory
                //    change (or vanished host alias matching a group) can never mutate an
                //    unrecorded host.
                // 2. Run read-only `playbooks/identify.yml` first to verify and durably record
                //    every host's non-empty machine identity (`vmHostIds`) BEFORE `site.yml`
                //    mutates any host.
                let pre_run_rec = crate::state::DeploymentRecord::load(
                    self.ctx.state,
                    self.ctx.stack(),
                    self.ctx.env(),
                    &tc.target.name,
                )?;
                let mut expected_host_ids = pre_run_rec
                    .as_ref()
                    .map(|r| r.vm_host_ids.clone())
                    .unwrap_or_default();
                let pre_run_verified_ids = pre_run_rec
                    .as_ref()
                    .map(crate::state::DeploymentRecord::resolved_vm_verified_host_ids)
                    .unwrap_or_default();
                let is_external = tc
                    .target
                    .vm
                    .as_ref()
                    .and_then(|v| v.inventory_file.as_ref())
                    .is_some();
                let required_groups: Vec<String> = self
                    .required_vm_groups
                    .get(&tc.target.name)
                    .cloned()
                    .unwrap_or_default();
                let allowed_nexus_hosts: Option<Vec<String>> =
                    self.allowed_vm_nexus_hosts.get(&tc.target.name).cloned();
                let mut live_nexus_hosts: Vec<String> = Vec::new();
                let allowed_hosts: BTreeSet<String> = if is_external {
                    let (resolved, resolved_members) =
                        self.resolve_external_vm_group_members(tc, false)?;
                    let resolved_groups: BTreeSet<String> =
                        resolved_members.keys().cloned().collect();
                    for req_g in &required_groups {
                        if !resolved_groups.contains(req_g) {
                            return Err(BastionError::failure(
                                "BST-3075",
                                format!(
                                    "external VM target {} no longer defines any host in required Ferrum product group `{req_g}`",
                                    tc.target.name
                                ),
                            )
                            .with_hint(format!(
                                "ensure the external Ansible inventory keeps at least one host in `{req_g}` for this rollout"
                            )));
                        }
                    }
                    live_nexus_hosts = resolved_members
                        .get("ferrum_nexus")
                        .map(|s| s.iter().cloned().collect())
                        .unwrap_or_default();
                    if let Some(approved) = &allowed_nexus_hosts {
                        let mut sorted_approved = approved.clone();
                        sorted_approved.sort();
                        sorted_approved.dedup();
                        if live_nexus_hosts != sorted_approved {
                            return Err(BastionError::failure(
                                "BST-3076",
                                format!(
                                    "external VM target {} changed `ferrum_nexus` membership after preflight (live: [{}], approved: [{}]); refusing to start an unapproved Nexus writer",
                                    tc.target.name,
                                    live_nexus_hosts.join(", "),
                                    sorted_approved.join(", ")
                                ),
                            )
                            .with_hint("keep `ferrum_nexus` membership stable and at most one host across preflight and rollout"));
                        }
                    }
                    if let Some(mut rec) = crate::state::DeploymentRecord::load(
                        self.ctx.state,
                        self.ctx.stack(),
                        self.ctx.env(),
                        &tc.target.name,
                    )? {
                        for h in &resolved {
                            if !rec.vm_hosts.contains(h) {
                                rec.vm_hosts.push(h.clone());
                            }
                        }
                        rec.vm_hosts.sort();
                        if self.ctx.eff.nexus_enabled() && tc.target.runs_cp() {
                            for h in &live_nexus_hosts {
                                if !rec.vm_nexus_hosts.contains(h) {
                                    rec.vm_nexus_hosts.push(h.clone());
                                }
                            }
                            rec.vm_nexus_hosts.sort();
                        }
                        rec.save(self.ctx.state)?;
                    }
                    resolved
                } else {
                    if let Some(v) = tc.target.vm.as_ref() {
                        live_nexus_hosts = v
                            .hosts
                            .iter()
                            .filter(|h| {
                                render::vm::host_groups(self.ctx.eff, &tc.target, &h.groups)
                                    .iter()
                                    .any(|g| g == "ferrum_nexus")
                            })
                            .map(|h| h.name.clone())
                            .collect();
                        live_nexus_hosts.sort();
                        live_nexus_hosts.dedup();
                    }
                    tc.target
                        .vm
                        .as_ref()
                        .map(|v| v.hosts.iter().map(|h| h.name.clone()).collect())
                        .unwrap_or_default()
                };
                let vm_runs_nexus = self.ctx.eff.nexus_enabled()
                    && tc.target.runs_cp()
                    && !live_nexus_hosts.is_empty();
                let limit = is_external
                    .then(|| allowed_hosts.iter().cloned().collect::<Vec<_>>().join(","));
                let accept_list: Vec<String> = self.accept_vm_host_ids.iter().cloned().collect();
                let mut identify_expected_ids = expected_host_ids.clone();
                for h in &self.accept_vm_host_ids {
                    identify_expected_ids.remove(h);
                }
                // Authorize legacy untargeted host adoption ONLY per host whose ownership was
                // already verified by a SUCCEEDED `site.yml` converge (`vmVerifiedHostIds`) with
                // a matching pre-run machine identity (excluding newly discovered hosts whose
                // `identify.yml` succeeded before `site.yml` failed, and excluding hosts replaced
                // via `--accept-vm-host-id`).
                let legacy_adopt_hosts: Vec<String> = if tc.had_prior_state {
                    allowed_hosts
                        .iter()
                        .filter(|h| {
                            pre_run_verified_ids.get(*h).is_some_and(|vid| {
                                !vid.is_empty() && identify_expected_ids.get(*h) == Some(vid)
                            })
                        })
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                let build_guard_vars = |ids: &BTreeMap<String, String>| -> Value {
                    let mut m = serde_json::Map::new();
                    if !allowed_hosts.is_empty() {
                        m.insert(
                            "bastion_allowed_hosts".into(),
                            json!(allowed_hosts.iter().collect::<Vec<_>>()),
                        );
                    }
                    if !ids.is_empty() {
                        m.insert("bastion_expected_host_ids".into(), json!(ids));
                    }
                    if !legacy_adopt_hosts.is_empty() {
                        m.insert(
                            "bastion_adopt_legacy_target_hosts".into(),
                            json!(legacy_adopt_hosts),
                        );
                    }
                    if !required_groups.is_empty() {
                        m.insert("bastion_required_groups".into(), json!(required_groups));
                    }
                    if let Some(approved_nexus) = &allowed_nexus_hosts {
                        m.insert("bastion_allowed_nexus_hosts".into(), json!(approved_nexus));
                    }
                    Value::Object(m)
                };
                let mut identified_before_site = false;
                let mut identified_nexus_state: Option<AnsibleNexusKeyState> = None;
                if tc.dir.join(render::vm::IDENTIFY_PLAYBOOK).is_file() {
                    let guard = build_guard_vars(&identify_expected_ids);
                    let id_spec = tc.ansible_with_opts(
                        self.ctx,
                        render::vm::IDENTIFY_PLAYBOOK,
                        &[],
                        Some(&guard),
                        limit.as_deref(),
                    );
                    let id_out = self.run(&id_spec)?;
                    identified_nexus_state = parse_ansible_nexus_key_state(&id_out.stdout);
                    let identified = ansible_completed_host_ids(&id_out.stdout, "identify");
                    if identified.is_empty() {
                        return Err(BastionError::failure(
                            "BST-6015",
                            "playbook identify.yml exited 0 without reporting any Ferrum host identity (missing BASTION_PLAYBOOK_COMPLETE marker or PLAY RECAP entry)",
                        ));
                    }
                    let id_names: BTreeSet<String> = identified.keys().cloned().collect();
                    let missing: Vec<String> =
                        allowed_hosts.difference(&id_names).cloned().collect();
                    if !missing.is_empty() {
                        return Err(BastionError::failure(
                            "BST-6015",
                            format!(
                                "playbook identify.yml did not report machine identities for host(s) {}: refusing to mutate hosts",
                                missing.join(", ")
                            ),
                        ));
                    }
                    let extra: Vec<String> = id_names.difference(&allowed_hosts).cloned().collect();
                    if !extra.is_empty() && !allowed_hosts.is_empty() {
                        return Err(BastionError::failure(
                            "BST-6015",
                            format!(
                                "playbook identify.yml matched unrecorded host(s) {}: refusing to mutate hosts",
                                extra.join(", ")
                            ),
                        ));
                    }
                    let missing_id_hosts: Vec<String> = identified
                        .iter()
                        .filter(|(_, id)| id.as_deref().is_none_or(str::is_empty))
                        .map(|(h, _)| h.clone())
                        .collect();
                    if !missing_id_hosts.is_empty() {
                        return Err(BastionError::failure(
                            "BST-6015",
                            format!(
                                "VM host(s) {} did not report a stable machine identity (host_id); refusing to mutate hosts",
                                missing_id_hosts.join(", ")
                            ),
                        ));
                    }
                    if let Some(mismatch) =
                        vm_host_id_mismatch(&expected_host_ids, &identified, &accept_list)
                    {
                        return Err(BastionError::failure("BST-6015", mismatch).with_hint(
                            "confirm the previous VM is stopped and pass --accept-vm-host-id <host> to adopt the rebuilt machine under this alias",
                        ));
                    }
                    // Durably record all discovered host identities (including accepted
                    // replacements) ONLY AFTER identify.yml succeeds on the full host set and
                    // BEFORE `site.yml` mutates any host. Materialize `vm_verified_host_ids`
                    // first so newly discovered IDs can never be misclassified as verified legacy
                    // bindings.
                    if let Some(mut rec) = crate::state::DeploymentRecord::load(
                        self.ctx.state,
                        self.ctx.stack(),
                        self.ctx.env(),
                        &tc.target.name,
                    )? {
                        let verified = rec.resolved_vm_verified_host_ids();
                        rec.vm_verified_host_ids = Some(verified);
                        for (h, id) in &identified {
                            if !rec.vm_hosts.contains(h) {
                                rec.vm_hosts.push(h.clone());
                            }
                            if let Some(host_id) = id {
                                rec.vm_host_ids.insert(h.clone(), host_id.clone());
                                expected_host_ids.insert(h.clone(), host_id.clone());
                            }
                        }
                        rec.vm_hosts.sort();
                        rec.save(self.ctx.state)?;
                    }
                    identified_before_site = true;
                }
                let site_expected_ids = if identified_before_site {
                    &expected_host_ids
                } else {
                    &identify_expected_ids
                };
                let guard = build_guard_vars(site_expected_ids);
                // site.yml rolls the Edge plays one host at a time (`serial`), so its run time
                // grows with the host count: allow the per-host timeout for every host.
                let rolling = u32::try_from(allowed_hosts.len().max(1)).unwrap_or(u32::MAX);
                let mut spec = tc.ansible_with_opts(
                    self.ctx,
                    render::vm::PLAYBOOK,
                    &[],
                    Some(&guard),
                    limit.as_deref(),
                );
                spec = spec.timeout(tc.timeout.saturating_mul(rolling));
                let vm_env = self.vm_env(&tc.target)?;
                let vm_nexus_fp = if vm_runs_nexus {
                    self.verify_vm_nexus_secret_key(tc, &vm_env)?
                } else {
                    None
                };
                let vm_nexus_st = if vm_runs_nexus {
                    non_k8s_nexus_storage_mode(self.ctx.eff, &tc.target)
                } else {
                    None
                };
                // Verify incoming NEXUS_SECRET_KEY against any read-only host-side state reported
                // by `identify.yml` BEFORE mutating `DeploymentRecord` or running `site.yml`, so a
                // key that Ansible would reject on a legacy VM can never poison the CLI record.
                // Also capture every observed installed storage driver so switching a legacy host
                // from referenced PostgreSQL to SQLite never loses the referenced-DB history.
                let mut pre_persist_vm_nexus_fp = false;
                let mut observed_vm_drivers: Vec<&'static str> = Vec::new();
                let mut observed_vm_fp: Option<String> = None;
                if let Some(AnsibleNexusKeyState::Present {
                    fingerprint: host_fp,
                    drivers,
                }) = identified_nexus_state.as_ref()
                {
                    observed_vm_fp = Some(host_fp.clone());
                    if drivers.is_empty() {
                        observed_vm_drivers.push("unknown-legacy");
                    } else {
                        for drv in drivers {
                            let mapped = match drv.as_deref() {
                                Some("sqlite") => "sqlite",
                                Some(d) if !d.is_empty() => "referenced",
                                _ => "unknown-legacy",
                            };
                            if !observed_vm_drivers.contains(&mapped) {
                                observed_vm_drivers.push(mapped);
                            }
                        }
                    }
                }
                if let Some(fp) = vm_nexus_fp.as_deref() {
                    match identified_nexus_state.as_ref() {
                        Some(AnsibleNexusKeyState::Present {
                            fingerprint: host_fp,
                            ..
                        }) => {
                            if host_fp != fp {
                                return Err(BastionError::failure(
                                    "BST-6113",
                                    format!(
                                        "refusing to deploy VM target {}: incoming nexusSecretKey does not match the NEXUS_SECRET_KEY installed on the Nexus host",
                                        tc.target.name
                                    ),
                                )
                                .with_hint(
                                    "supply the original nexusSecretKey value; replacing it makes existing Nexus encrypted settings unreadable",
                                ));
                            }
                            pre_persist_vm_nexus_fp = true;
                        }
                        Some(AnsibleNexusKeyState::Conflict) => {
                            return Err(BastionError::failure(
                                "BST-6113",
                                format!(
                                    "refusing to deploy VM target {}: the Nexus host has conflicting or malformed NEXUS_SECRET_KEY state between ferrum-nexus.secrets.env and .bastion-nexus-key.sha256",
                                    tc.target.name
                                ),
                            )
                            .with_hint(
                                "reconcile ferrum-nexus.secrets.env and .bastion-nexus-key.sha256 on the Nexus host before redeploying",
                            ));
                        }
                        Some(AnsibleNexusKeyState::UnverifiedData) => {
                            return Err(BastionError::failure(
                                "BST-6113",
                                format!(
                                    "refusing to deploy VM target {}: Nexus data directory on the host already holds files without an installed ferrum-nexus.secrets.env or retained key fingerprint marker",
                                    tc.target.name
                                ),
                            )
                            .with_hint(
                                "restore the original ferrum-nexus.secrets.env on the Nexus host before redeploying",
                            ));
                        }
                        Some(AnsibleNexusKeyState::Fresh) => {
                            pre_persist_vm_nexus_fp = true;
                        }
                        None => {}
                    }
                }
                // When Nexus is disabled in the desired stack (`vm_nexus_fp` is None) yet
                // `identify.yml` observed an installed Nexus key on a host, verify it does not
                // conflict with a retained key binding in `DeploymentRecord` BEFORE updating the
                // record or running `site.yml` (preventing an unrelated host from overwriting a
                // retained referenced-DB key).
                if vm_nexus_fp.is_none()
                    && let Some(host_fp) = observed_vm_fp.as_deref()
                    && let Some(rec) = crate::state::DeploymentRecord::load(
                        self.ctx.state,
                        self.ctx.stack(),
                        self.ctx.env(),
                        &tc.target.name,
                    )?
                    && let Some(retained_fp) = rec.nexus_key_fingerprint.as_deref()
                    && retained_fp != host_fp
                {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "refusing to deploy VM target {}: discovered Nexus host holds a NEXUS_SECRET_KEY fingerprint that differs from the retained key binding in the deployment record",
                            tc.target.name
                        ),
                    )
                    .with_hint(
                        "check that the inventory points to the expected Nexus host(s) rather than an unrelated installation, and reconcile NEXUS_SECRET_KEY before redeploying",
                    ));
                }
                // Only persist the Nexus key binding before `site.yml` once `identify.yml`
                // affirmatively verified the host state (matching installed key or fresh host);
                // otherwise persist after `site.yml` succeeds so a host-side rejection never
                // records an unverified key. Preserve every observed installed driver alongside
                // the desired stack driver before `site.yml` overwrites host configs.
                if (pre_persist_vm_nexus_fp || (vm_nexus_fp.is_none() && observed_vm_fp.is_some()))
                    && let Some(fp) = vm_nexus_fp.as_deref().or(observed_vm_fp.as_deref())
                    && let Some(mut rec) = crate::state::DeploymentRecord::load(
                        self.ctx.state,
                        self.ctx.stack(),
                        self.ctx.env(),
                        &tc.target.name,
                    )?
                {
                    if observed_vm_drivers.is_empty() {
                        rec.set_nexus_binding(fp.to_string(), vm_nexus_st);
                    } else {
                        for st in &observed_vm_drivers {
                            rec.set_nexus_binding(fp.to_string(), Some(st));
                        }
                        if let Some(st) = vm_nexus_st {
                            rec.add_nexus_storage(st);
                        }
                    }
                    if observed_vm_fp.is_some() {
                        rec.nexus_attempted = Some(true);
                    }
                    rec.save(self.ctx.state)?;
                }
                for (k, v) in vm_env {
                    spec = spec.env(&k, v.expose());
                }
                let o = self.run(&spec)?;
                let completed = ansible_completed_host_ids(&o.stdout, "site");
                if completed.is_empty() {
                    return Err(BastionError::failure(
                        "BST-6015",
                        "playbook site.yml exited 0 without completing on any Ferrum host (missing BASTION_PLAYBOOK_COMPLETE marker or PLAY RECAP entry)",
                    ));
                }
                let completed_names: BTreeSet<String> = completed.keys().cloned().collect();
                let missing: Vec<String> = allowed_hosts
                    .difference(&completed_names)
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    return Err(BastionError::failure(
                        "BST-6015",
                        format!(
                            "playbook site.yml did not complete on identified VM host(s) {}: refusing to treat partial VM rollout as succeeded",
                            missing.join(", ")
                        ),
                    ));
                }
                let extra: Vec<String> = completed_names
                    .difference(&allowed_hosts)
                    .cloned()
                    .collect();
                if !extra.is_empty() && !allowed_hosts.is_empty() {
                    return Err(BastionError::failure(
                        "BST-6015",
                        format!(
                            "playbook site.yml completed on unexpected host(s) {}: refusing to record unrecorded host(s)",
                            extra.join(", ")
                        ),
                    ));
                }
                if !required_groups.is_empty() {
                    let completed_products = ansible_completed_products(&o.stdout, "site");
                    for req_g in &required_groups {
                        let covered = completed_products
                            .get(req_g)
                            .is_some_and(|hosts| hosts.iter().any(|h| completed_names.contains(h)));
                        if !covered {
                            return Err(BastionError::failure(
                                "BST-6015",
                                format!(
                                    "playbook site.yml exited 0 without completing required Ferrum product group `{req_g}` on any allowed host of target {} (missing BASTION_PRODUCT_COMPLETE marker)",
                                    tc.target.name
                                ),
                            ));
                        }
                    }
                }
                // Verify machine identities match any recorded binding and merge converged hosts.
                let site_exempt: &[String] = if identified_before_site {
                    &[]
                } else {
                    &accept_list
                };
                if let Some(mut rec) = crate::state::DeploymentRecord::load(
                    self.ctx.state,
                    self.ctx.stack(),
                    self.ctx.env(),
                    &tc.target.name,
                )? {
                    if let Some(mismatch) =
                        vm_host_id_mismatch(&rec.vm_host_ids, &completed, site_exempt)
                    {
                        return Err(BastionError::failure("BST-6015", mismatch).with_hint(
                            "confirm the previous VM is stopped and pass --accept-vm-host-id <host> to adopt the rebuilt machine under this alias",
                        ));
                    }
                    let mut verified = rec.resolved_vm_verified_host_ids();
                    for (h, id) in &completed {
                        if !rec.vm_hosts.contains(h) {
                            rec.vm_hosts.push(h.clone());
                        }
                        if let Some(host_id) = id {
                            rec.vm_host_ids.insert(h.clone(), host_id.clone());
                            if !host_id.is_empty() {
                                verified.insert(h.clone(), host_id.clone());
                            }
                        }
                    }
                    rec.vm_verified_host_ids = Some(verified);
                    rec.vm_hosts.sort();
                    for st in &observed_vm_drivers {
                        rec.add_nexus_storage(st);
                    }
                    if let Some(fp) = vm_nexus_fp {
                        rec.set_nexus_binding(fp, vm_nexus_st);
                    } else if let Some(st) = vm_nexus_st {
                        rec.add_nexus_storage(st);
                    }
                    rec.save(self.ctx.state)?;
                }
                Ok(format!(
                    "playbook site.yml completed ({} host(s))",
                    completed.len()
                ))
            }
        };
        done.map(StepOutcome::Done)
    }

    /// The verify step: failed when a check failed (BST-7001); `skipped` (not verified, never
    /// succeeded) when no check passed and none failed, so a deployment whose every check had to
    /// be skipped does not read as verified.
    fn verify_step(&self, tc: &TargetCtx) -> Result<StepOutcome> {
        let checks = self.verify_target(tc)?;
        let list = |cs: &[&Check]| {
            cs.iter()
                .map(|c| format!("{} ({})", c.name, c.detail))
                .collect::<Vec<_>>()
                .join("; ")
        };
        let failed: Vec<&Check> = checks.iter().filter(|c| c.failed()).collect();
        if !failed.is_empty() {
            return Err(BastionError::failure(
                "BST-7001",
                format!("verification failed: {}", list(&failed)),
            ));
        }
        if let Some(why) = unverified(&checks) {
            return Ok(StepOutcome::Skipped(why));
        }
        let skipped: Vec<&Check> = checks.iter().filter(|c| c.skipped).collect();
        let passed = checks.iter().filter(|c| c.ok).count();
        Ok(StepOutcome::Done(if skipped.is_empty() {
            format!("{passed} checks passed")
        } else {
            format!("{passed} checks passed; skipped: {}", list(&skipped))
        }))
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

    /// Read a single key's unquoted value from an existing Compose env file (`KEY=value`,
    /// `KEY='value'`, or `KEY="value"`), returning `Ok(None)` when absent and registering any read
    /// value with the redactor. Fails closed with `BST-6113` if an existing file cannot be read.
    pub fn read_compose_env_key(&self, path: &Path, key: &str) -> Result<Option<SecretValue>> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "could not read existing Compose env file {}: {e}",
                        path.display()
                    ),
                ));
            }
        };
        let prefix = format!("{key}=");
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix(&prefix) {
                let raw = rest.trim();
                let val = if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
                    raw[1..raw.len() - 1].to_string()
                } else if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
                    raw[1..raw.len() - 1].replace("\\n", "\n")
                } else {
                    raw.to_string()
                };
                if !val.is_empty() {
                    let sv = SecretValue::new(val);
                    self.redactor.add_secret(&sv);
                    return Ok(Some(sv));
                }
            }
        }
        Ok(None)
    }

    /// Return `Ok(true)` iff Docker already holds an existing Nexus service container or Nexus
    /// data volume for Compose target `tc`'s project (failing closed with `BST-6113` if Docker or
    /// PostgreSQL cannot be queried). Containers are matched by exact Compose service label
    /// (`com.docker.compose.service=nexus`), never by substring on the project-prefixed name. An
    /// existing `<project>_postgres-data` volume is allowed on first-time Nexus enablement ONLY
    /// when `DeploymentRecord` proves this state directory deployed managed PostgreSQL without
    /// Nexus (`compose_postgres_created && nexus_key_fingerprint.is_none() && nexus_storages.is_empty()`)
    /// AND any running `postgres` container confirms the `nexus` database has no user tables.
    fn compose_nexus_prior_use(&self, tc: &TargetCtx) -> Result<bool> {
        let project = compose::project_name(self.ctx.eff, &tc.target);
        let nexus_vol = format!("{project}_nexus-data");
        let pg_vol = format!("{project}_postgres-data");
        let nexus_uses_compose_pg = self
            .ctx
            .eff
            .products
            .nexus
            .database
            .as_deref()
            .is_some_and(|k| compose::is_managed_postgres(self.ctx.eff, k));
        let nexus_ps = CommandSpec::new(
            "docker",
            [
                "ps",
                "--all",
                "--filter",
                &format!("label=com.docker.compose.project={project}"),
                "--filter",
                "label=com.docker.compose.service=nexus",
                "--format",
                "{{.Names}}",
            ],
        )
        .timeout(COMPOSE_LISTING_TIMEOUT);
        let ps_out = self.run_read(&nexus_ps).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "could not inspect existing Compose nexus containers for project {project} before writing nexus.env: {}",
                    e.message
                ),
            )
        })?;
        if ps_out.stdout.lines().any(|l| !l.trim().is_empty()) {
            return Ok(true);
        }
        let vol_spec = CommandSpec::new("docker", ["volume", "ls", "--format", "{{.Name}}"])
            .timeout(COMPOSE_LISTING_TIMEOUT);
        let vol_out = self.run_read(&vol_spec).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "could not inspect existing Compose volumes for project {project} before writing nexus.env: {}",
                    e.message
                ),
            )
        })?;
        let mut saw_pg_vol = false;
        for line in vol_out.stdout.lines() {
            let name = line.split('\t').next().unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            if name == nexus_vol {
                return Ok(true);
            }
            if nexus_uses_compose_pg && name == pg_vol {
                saw_pg_vol = true;
            }
        }
        if !saw_pg_vol {
            return Ok(false);
        }
        let known_pg_without_nexus = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )?
        .is_some_and(|r| {
            // Accept both modern records (`compose_postgres_created`) and legacy pre-Round-29
            // records from a completed deployment (`pending_run != Some(run_id)` or `data_kept_by`)
            // provided no Nexus key or storage was ever recorded; the live PostgreSQL table check
            // below is mandatory in all cases.
            let previously_deployed = r.compose_postgres_created
                || r.data_kept_by.is_some()
                || r.pending_run.as_deref() != Some(r.run_id.as_str());
            previously_deployed && r.nexus_key_fingerprint.is_none() && r.nexus_storages.is_empty()
        });
        if !known_pg_without_nexus {
            return Ok(true);
        }
        // Require a running managed PostgreSQL container mounting this project's volume and
        // affirmatively confirm that the `nexus` database either does not exist or contains zero
        // user tables (`postgres-init` creates the empty `nexus` database on every
        // `postgres`-profile `up`). Never skip the catalog check when PostgreSQL is stopped.
        let pg_ps = CommandSpec::new(
            "docker",
            [
                "ps",
                "--filter",
                &format!("label=com.docker.compose.project={project}"),
                "--filter",
                "label=com.docker.compose.service=postgres",
                "--filter",
                "status=running",
                "--format",
                "{{.ID}}",
            ],
        )
        .timeout(COMPOSE_LISTING_TIMEOUT);
        let pg_ps_out = self.run_read(&pg_ps).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "could not inspect running Compose postgres container for project {project}: {}",
                    e.message
                ),
            )
        })?;
        let Some(pg_cid) = pg_ps_out
            .stdout
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
        else {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to write an unverified NEXUS_SECRET_KEY for Compose project {project}: volume {pg_vol} exists while no running postgres container is available to verify that database {} has no existing Nexus tables",
                    compose::NEXUS_DB_NAME
                ),
            )
            .with_hint(
                "start the Compose postgres service (for example deploy Edge without Nexus first) so Bastion can inspect the nexus database, or restore .bastion/secrets/<stack>/<env>/nexus.env",
            ));
        };
        // Verify that the running `postgres` container actually mounts the expected named volume
        // `<project>_postgres-data` at `/var/lib/postgresql/data` before trusting its catalog query.
        let mount_fmt = format!(
            "{{{{range .Mounts}}}}{{{{if and (eq .Type \"volume\") (eq .Name \"{pg_vol}\") (eq .Destination \"/var/lib/postgresql/data\")}}}}ok{{{{end}}}}{{{{end}}}}"
        );
        let mount_spec = CommandSpec::new("docker", ["inspect", "--format", &mount_fmt, pg_cid])
            .timeout(COMPOSE_LISTING_TIMEOUT);
        let mount_out = self.run_read(&mount_spec).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "could not verify volume mount of Compose postgres container {pg_cid} for project {project}: {}",
                    e.message
                ),
            )
        })?;
        if mount_out.stdout.trim() != "ok" {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to trust catalog check from Compose postgres container {pg_cid} for project {project}: container does not mount volume {pg_vol} at /var/lib/postgresql/data"
                ),
            )
            .with_hint(
                "start the Compose postgres service mounting the project's postgres-data volume so Bastion can inspect the nexus database, or restore .bastion/secrets/<stack>/<env>/nexus.env",
            ));
        }
        let db_sql = format!(
            "SELECT 1 FROM pg_database WHERE datname = '{}'",
            compose::NEXUS_DB_NAME
        );
        let db_check = CommandSpec::new(
            "docker",
            [
                "exec", pg_cid, "psql", "-X", "-U", "ferrum", "-d", "postgres", "-tAc", &db_sql,
            ],
        )
        .timeout(COMPOSE_LISTING_TIMEOUT);
        let db_out = self.run_read(&db_check).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "could not inspect Compose PostgreSQL databases for project {project} before initializing Nexus: {}",
                    e.message
                ),
            )
        })?;
        if db_out.stdout.trim() != "1" {
            return Ok(false);
        }
        let tbl_check = CommandSpec::new(
            "docker",
            [
                "exec",
                pg_cid,
                "psql",
                "-X",
                "-U",
                "ferrum",
                "-d",
                compose::NEXUS_DB_NAME,
                "-tAc",
                "SELECT 1 FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema') LIMIT 1",
            ],
        )
        .timeout(COMPOSE_LISTING_TIMEOUT);
        let tbl_out = self.run_read(&tbl_check).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "could not inspect Compose PostgreSQL tables in database {} for project {project} before initializing Nexus: {}",
                    compose::NEXUS_DB_NAME,
                    e.message
                ),
            )
        })?;
        Ok(!tbl_out.stdout.trim().is_empty())
    }

    /// Verify incoming `BASTION_SECRET_NEXUS_SECRET_KEY` for a VM target against any retained
    /// `DeploymentRecord.nexus_key_fingerprint`, failing closed with `BST-6113` on mismatch.
    fn verify_vm_nexus_secret_key(
        &self,
        tc: &TargetCtx,
        env: &[(String, SecretValue)],
    ) -> Result<Option<String>> {
        let Some((_, key_val)) = env
            .iter()
            .find(|(k, _)| k == "BASTION_SECRET_NEXUS_SECRET_KEY")
        else {
            return Ok(None);
        };
        let incoming_fp = format!(
            "sha256:{}",
            crate::util::sha256_hex(key_val.expose().as_bytes())
        );
        if let Some(rec) = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )? && let Some(exp) = rec.nexus_key_fingerprint.as_deref()
            && exp != incoming_fp
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to deploy VM target {}: incoming nexusSecretKey does not match the fingerprint recorded in the deployment record",
                    tc.target.name
                ),
            )
            .with_hint(
                "supply the original nexusSecretKey value; replacing it makes existing Nexus encrypted settings unreadable",
            ));
        }
        Ok(Some(incoming_fp))
    }

    /// Write the compose secret env files (contract section 2) with mode 0600.
    pub fn compose_secrets(&self, tc: &TargetCtx) -> Result<String> {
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
        let mut prepared: Vec<(&str, Vec<(&str, SecretValue)>)> = Vec::new();
        let mut deployed_nexus_fp: Option<String> = None;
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
                    ("nexus.env", "NEXUS_SMTP_PASSWORD") => {
                        r.secret(eff, secretplan::NEXUS_SMTP_PASSWORD)?
                    }
                    (
                        "nexus.env",
                        k @ ("NEXUS_SMTP_HOST" | "NEXUS_SMTP_PORT" | "NEXUS_SMTP_SECURE"
                        | "NEXUS_SMTP_USER" | "NEXUS_EMAIL_FROM"),
                    ) => match compose::nexus_smtp_setting(eff, k) {
                        Some(v) => SecretValue::new(v),
                        None => continue,
                    },
                    ("edge.env", k @ ("FERRUM_ADMIN_READ_ONLY" | "FERRUM_ADMIN_JWT_AUDIENCE"))
                    | ("foundry.env", k @ "FERRUM_JWT_AUDIENCE")
                    | ("nexus.env", k @ "FERRUM_ADMIN_JWT_AUDIENCE") => {
                        match compose::edge_admin_setting(eff, file, k) {
                            Some(v) => SecretValue::new(v),
                            None => continue,
                        }
                    }
                    ("nexus.env", "NEXUS_DB_URL") => {
                        let key = eff.products.nexus.database.clone().unwrap_or_default();
                        self.compose_db_url("nexus", &key)?
                    }
                    _ => continue,
                };
                entries.push((k, v));
            }
            if *file == "nexus.env"
                && let Some((_, key_val)) = entries.iter().find(|(k, _)| *k == "NEXUS_SECRET_KEY")
            {
                let incoming_fp = format!(
                    "sha256:{}",
                    crate::util::sha256_hex(key_val.expose().as_bytes())
                );
                let existing_env_fp = self
                    .read_compose_env_key(&dir.join("nexus.env"), "NEXUS_SECRET_KEY")?
                    .map(|sv| {
                        format!("sha256:{}", crate::util::sha256_hex(sv.expose().as_bytes()))
                    });
                if let Some(exp) = existing_env_fp.as_deref()
                    && exp != incoming_fp
                {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "refusing to overwrite {}: incoming nexusSecretKey does not match the installed NEXUS_SECRET_KEY",
                            dir.join("nexus.env").display()
                        ),
                    )
                    .with_hint(
                        "supply the original nexusSecretKey value; replacing it makes existing Nexus encrypted settings unreadable",
                    ));
                }
                let record_fp = crate::state::DeploymentRecord::load(
                    self.ctx.state,
                    self.ctx.stack(),
                    self.ctx.env(),
                    &tc.target.name,
                )?
                .and_then(|rec| rec.nexus_key_fingerprint);
                if let Some(exp) = record_fp.as_deref()
                    && exp != incoming_fp
                {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "refusing to write {}: incoming nexusSecretKey does not match the fingerprint recorded in the deployment record for target {}",
                            dir.join("nexus.env").display(),
                            tc.target.name
                        ),
                    )
                    .with_hint(
                        "supply the original nexusSecretKey value; replacing it makes existing Nexus encrypted settings unreadable",
                    ));
                }
                if existing_env_fp.is_none()
                    && record_fp.is_none()
                    && self.compose_nexus_prior_use(tc)?
                {
                    let project = compose::project_name(eff, &tc.target);
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "refusing to write an unverified NEXUS_SECRET_KEY for Compose project {project}: existing Nexus container or data volume found with no installed nexus.env or recorded key fingerprint"
                        ),
                    )
                    .with_hint(
                        "restore .bastion/secrets/<stack>/<env>/nexus.env or deploy from the state directory that created this project",
                    ));
                }
                deployed_nexus_fp = Some(incoming_fp);
            }
            prepared.push((*file, entries));
        }
        for (file, entries) in prepared {
            secrets::write_env_file(&dir, file, &entries)?;
            written.push(file);
        }
        if let Some(fp) = deployed_nexus_fp
            && let Some(mut rec) = crate::state::DeploymentRecord::load(
                self.ctx.state,
                self.ctx.stack(),
                self.ctx.env(),
                &tc.target.name,
            )?
        {
            rec.set_nexus_binding(fp, non_k8s_nexus_storage_mode(eff, &tc.target));
            rec.save(self.ctx.state)?;
        }
        Ok(format!(
            "wrote {} in {} (0600)",
            written.join(", "),
            dir.display()
        ))
    }

    /// Ownership check of the Compose project of `tc` (read-only), right before `up` or
    /// `down`, which act on the whole project: every container, network and volume
    /// [`compose_listings`] finds must carry this stack environment's ownership labels, or the
    /// command is refused (BST-5307): another deployment that uses the same project name (an
    /// explicit `compose.projectName`, or a project started by hand) is never recreated or
    /// removed. Networks and volumes are matched by the exact names the project's Compose files
    /// resolve to as well ([`compose_resource_names`]), whatever Compose project label they
    /// carry. Returns how many objects the project has.
    /// Return the current Docker daemon's unique engine ID (`docker info --format '{{.ID}}'`), or
    /// `Ok(None)` when empty/unreported.
    pub fn docker_daemon_id(&self) -> Result<Option<String>> {
        let spec = CommandSpec::new("docker", ["info", "--format", "{{.ID}}"])
            .timeout(COMPOSE_LISTING_TIMEOUT);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Ok(None);
        }
        let id = out.stdout.trim();
        Ok((!id.is_empty()).then(|| id.to_string()))
    }

    /// Refuse (BST-2006) a locally built Nexus image whose tag no longer names the build that
    /// `bastion.env` was rendered from: a later `build nexus --tag` can reuse the tag for another
    /// commit, and Compose runs whatever it names. Both the tag and the expected image ID come
    /// from the rendered file, so a build record replaced meanwhile changes nothing. A registry
    /// digest needs no such check.
    fn compose_nexus_build(&self, tc: &TargetCtx) -> Result<()> {
        if !compose::profiles(self.ctx.eff).contains(&"nexus") {
            return Ok(());
        }
        let file = tc.dir.join(compose::ENV_FILE);
        let env =
            std::fs::read_to_string(&file).map_err(|e| BastionError::io(file.display(), e))?;
        let value = |k: &str| {
            env.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
                .map(|v| v.trim_matches('\'').to_string())
        };
        let image = value("FERRUM_NEXUS_IMAGE").unwrap_or_default();
        if image.contains("@sha256:") {
            return Ok(());
        }
        let version = self.ctx.product_version("nexus").unwrap_or_default();
        let recorded = value(compose::NEXUS_IMAGE_ID);
        let spec = CommandSpec::new(
            "docker",
            ["image", "inspect", "--format", "{{.Id}}", image.as_str()],
        )
        .timeout(COMPOSE_LISTING_TIMEOUT);
        let out = self.probe(&spec)?;
        let actual = (!out.timed_out && out.success()).then(|| out.stdout.trim().to_string());
        let why = match (&recorded, &actual) {
            (Some(want), Some(got)) if want == got => return Ok(()),
            (_, None) => format!("the local image {image} cannot be read"),
            (None, _) => format!("the build record of Nexus {version} names no image ID"),
            (Some(want), Some(got)) => {
                format!("{image} is now image {got}, not the {want} that was built")
            }
        };
        Err(BastionError::compat(
            "BST-2006",
            format!("the local Nexus {version} image is not known to be the recorded build: {why}"),
        )
        .with_hint("run `ferrum-bastion build nexus` again, then deploy"))
    }

    /// Refuse (BST-6016) when the project's existing `bastion` network has another subnet than
    /// the one rendered for it. Compose 2.24, and later versions for a network it created
    /// without a configuration hash, reuse an existing network whatever its subnet, while Edge
    /// would allow its admin API (and Nexus trust proxies) from the rendered one.
    fn compose_network_subnet(&self, tc: &TargetCtx) -> Result<()> {
        let project = compose::project_name(self.ctx.eff, &tc.target);
        let network = format!("{project}_bastion");
        let want = compose::network_subnet(self.ctx.eff, &tc.target);
        let spec = CommandSpec::new(
            "docker",
            [
                "network",
                "inspect",
                "--format",
                "{{range .IPAM.Config}}{{.Subnet}} {{end}}",
                network.as_str(),
            ],
        )
        .timeout(COMPOSE_LISTING_TIMEOUT);
        let out = self.probe(&spec)?;
        let unverified = |why: String| {
            BastionError::failure(
                "BST-6016",
                format!("cannot read the subnet of Compose network {network}: {why}"),
            )
            .with_hint(
                "check that the Docker daemon answers (`docker network inspect`) and deploy again",
            )
        };
        if out.timed_out {
            return Err(unverified("docker network inspect timed out".into()));
        }
        if !out.success() {
            // Only Docker's own answer for this network proves it absent.
            let err = out.stderr.to_ascii_lowercase();
            let name = network.to_ascii_lowercase();
            if err.contains(&format!("network {name} not found"))
                || err.contains(&format!("no such network: {name}"))
            {
                return Ok(());
            }
            return Err(unverified(
                out.stderr
                    .lines()
                    .next()
                    .unwrap_or("docker network inspect failed")
                    .trim()
                    .to_string(),
            ));
        }
        let have: Vec<&str> = out.stdout.split_whitespace().collect();
        let Some(first) = have.first() else {
            return Ok(());
        };
        if have.iter().any(|h| crate::validate::cidrs_equal(h, &want)) {
            return Ok(());
        }
        Err(BastionError::failure(
            "BST-6016",
            format!(
                "Compose network {network} has subnet {} but target {} now renders {want}: Compose may keep the existing network, and Edge would then allow its admin API from the wrong range",
                have.join(", "),
                tc.target.name
            ),
        )
        .with_hint(format!(
            "set compose.networkSubnet: {first} on target {} to keep the existing network, or destroy the target (volumes are kept without --delete-data) and deploy again to move it to {want}; then re-lock",
            tc.target.name
        )))
    }

    pub fn compose_ownership(&self, tc: &TargetCtx) -> Result<usize> {
        let project = compose::project_name(self.ctx.eff, &tc.target);
        let names = compose_resource_names(&tc.dir, &project)?;
        let mut found = 0;
        let mut foreign = Vec::new();
        let mut saw_legacy_untargeted = false;
        for (kind, args) in compose_listings(&project) {
            let spec = CommandSpec::new("docker", args).timeout(COMPOSE_LISTING_TIMEOUT);
            let out = self.run_read(&spec)?;
            let (n, f, legacy) = parse_compose_listing(
                self.ctx.eff,
                &tc.target.name,
                &project,
                kind,
                &out.stdout,
                &names,
            )?;
            found += n;
            foreign.extend(f);
            saw_legacy_untargeted |= legacy;
        }
        if !foreign.is_empty() {
            let shown: Vec<&String> = foreign.iter().take(5).collect();
            let more = if foreign.len() > shown.len() {
                format!(" and {} more", foreign.len() - shown.len())
            } else {
                String::new()
            };
            return Err(BastionError::policy(
                "BST-5307",
                format!(
                    "Compose project {project} holds objects not created by Bastion for {}/{}: {}{more}",
                    self.ctx.stack(),
                    self.ctx.env(),
                    shown
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
            .with_hint(format!(
                "`docker compose up` and `down` act on the whole project, so Bastion never runs them on a project it does not own: set `compose.projectName` on this target to a name no other deployment uses, or remove that project yourself (`docker compose --project-name {project} down`) after checking it"
            )));
        }
        if saw_legacy_untargeted {
            if !tc.had_prior_state {
                return Err(BastionError::policy(
                    "BST-5307",
                    format!(
                        "Compose project {project} holds legacy untargeted Bastion objects for {}/{} and this state directory has no prior deployment state for target {}: refusing to mutate or delete a project that may belong to another target",
                        self.ctx.stack(),
                        self.ctx.env(),
                        tc.target.name
                    ),
                )
                .with_hint(format!(
                    "run from the state directory that deployed Compose project {project}, or set a distinct `compose.projectName` on target {}",
                    tc.target.name
                )));
            }
            let recorded_daemon = crate::state::DeploymentRecord::load(
                self.ctx.state,
                self.ctx.stack(),
                self.ctx.env(),
                &tc.target.name,
            )?
            .and_then(|r| r.compose_daemon_id);
            let live_daemon = self.docker_daemon_id()?;
            match (recorded_daemon.as_deref(), live_daemon.as_deref()) {
                (Some(rec_id), Some(cur_id)) if rec_id == cur_id => {}
                (Some(rec_id), Some(cur_id)) => {
                    return Err(BastionError::policy(
                        "BST-5307",
                        format!(
                            "Compose project {project} holds legacy untargeted Bastion objects on Docker daemon {cur_id}, but target {} was recorded on Docker daemon {rec_id}: refusing to mutate or delete a legacy project on another Docker daemon",
                            tc.target.name
                        ),
                    )
                    .with_hint(format!(
                        "switch DOCKER_HOST / Docker context back to daemon {rec_id}, or explicitly migrate/remove Compose project {project} on daemon {cur_id} first"
                    )));
                }
                _ => {
                    return Err(BastionError::policy(
                        "BST-5307",
                        format!(
                            "Compose project {project} holds legacy untargeted Bastion objects without a verifiable Docker daemon binding for target {}: refusing to mutate or delete a legacy project whose daemon identity cannot be proven",
                            tc.target.name
                        ),
                    )
                    .with_hint(format!(
                        "verify you are targeting the intended Docker daemon and migrate Compose project {project} by recreating it with target label com.ferrumedge.bastion.target={} (or remove it explicitly with `docker compose --project-name {project} down`)",
                        tc.target.name
                    )));
                }
            }
        }
        Ok(found)
    }

    /// Remove the containers of this target's Compose project that are attached to no network
    /// ([`parse_detached_containers`]) so that the following `docker compose up` creates them
    /// again with their networks. Only containers carrying this target's ownership labels are
    /// touched (and [`Self::compose_ownership`] has already refused a project holding anything
    /// else); volumes, networks and every attached container are left alone. Containers are
    /// addressed by the full ID read in the listing, never by name, and stopped with `docker stop`
    /// first, so a running one gets its configured stop grace period (`stop_grace_period`) rather
    /// than a kill. Returns the names removed.
    fn compose_remove_detached(&self, tc: &TargetCtx) -> Result<Vec<String>> {
        let project = compose::project_name(self.ctx.eff, &tc.target);
        let spec = CommandSpec::new("docker", compose_network_listing(&project))
            .timeout(COMPOSE_LISTING_TIMEOUT);
        let out = self.run_read(&spec)?;
        let detached =
            parse_detached_containers(self.ctx.eff, &tc.target.name, &project, &out.stdout)?;
        for (id, _) in &detached {
            // `docker stop` waits the container's own stop timeout (Compose sets it from
            // stop_grace_period) before it kills; bound the command by the deploy timeout.
            self.run_for_status(
                CommandSpec::new("docker", ["stop", id.as_str()]).timeout(tc.timeout),
            )?;
            self.run_for_status(
                CommandSpec::new("docker", ["rm", id.as_str()]).timeout(COMPOSE_LISTING_TIMEOUT),
            )?;
        }
        Ok(detached.into_iter().map(|(_, name)| name).collect())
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
        lease_name(self.ctx.stack(), self.ctx.env())
    }

    /// Ownership of a live object, read from its name and labels only (never Secret data):
    /// absent, labelled for this stack environment, or anything else. A type the API server
    /// does not have (the custom resource of a controller that is not installed) holds no
    /// object: absent.
    pub fn live_owner(&self, tc: &TargetCtx, kind: &str, name: &str) -> Result<LiveOwner> {
        let out = self.read_tolerating_missing_type(&tc.kubectl(&[
            "get",
            kind,
            name,
            "--ignore-not-found",
            "-o",
            r#"jsonpath={.metadata.name}{"\t"}{.metadata.labels}"#,
        ]))?;
        match out {
            Some(out) => parse_live_owner(self.ctx.eff, kind, name, &out.stdout),
            None => Ok(LiveOwner::Absent),
        }
    }

    /// [`Executor::run_read`], except that a type the API server does not have is `None`.
    fn read_tolerating_missing_type(&self, spec: &CommandSpec) -> Result<Option<CommandOutput>> {
        let first = self.probe(spec)?;
        if !first.timed_out && first.success() {
            return Ok(Some(first));
        }
        if !first.timed_out && missing_resource_type(&first.stderr) {
            return Ok(None);
        }
        self.run_read(spec).map(Some)
    }

    /// Who wrote the Secret `name` (labels, ExternalSecret owners, cert-manager annotation;
    /// never its data).
    /// `kubectl label secret <name> <ownership labels> --resource-version <rv>`: give Secret
    /// `name` this stack environment's ownership labels, only while it is still at the
    /// resourceVersion `rv` of the read that showed who wrote it (Conflict otherwise), and
    /// without `--overwrite` (a different value of one of those labels fails). Used before a
    /// Certificate is deleted, so its Secret, which cert-manager leaves behind, is still known
    /// to be Bastion's when deleting it has to be retried.
    pub fn claim_secret(&self, tc: &TargetCtx, name: &str, rv: &str) -> CommandSpec {
        let mut args = vec!["label", "secret", name, "--resource-version", rv];
        args.extend(tc.owner_selector.split(',').filter(|l| !l.is_empty()));
        tc.kubectl(&args)
    }

    pub fn secret_origin(&self, tc: &TargetCtx, name: &str) -> Result<SecretOrigin> {
        let out = self.run_read(&tc.kubectl(&[
            "get",
            "secret",
            name,
            "--ignore-not-found",
            "-o",
            PRODUCED_SECRET_FIELDS,
        ]))?;
        parse_secret_origin(self.ctx.eff, name, &out.stdout)
    }

    /// Return `Ok(true)` iff Secret `secret_name` carries an `ownerReferences` entry of kind
    /// `ExternalSecret` named `es_name` AND that `ExternalSecret` carries this stack
    /// environment's ownership labels — even when External Secrets Operator copied those Bastion
    /// labels onto the produced Secret. Returns `Ok(false)` without querying the ExternalSecret
    /// CRD when the Secret has no matching `ExternalSecret` owner reference.
    /// Bounded single-attempt variant of [`Self::secret_owned_by_external_secret`] that caps each
    /// Bounded single-attempt variant of `secret_owned_by_external_secret` that recomputes the
    /// remaining timeout before EACH kubectl read from a shared rollout deadline without internal
    /// retries so ESO polling loops never overrun their rollout budget or delay Lease renewals.
    fn secret_owned_by_external_secret_until(
        &self,
        tc: &TargetCtx,
        secret_name: &str,
        es_name: &str,
        next_timeout: &dyn Fn() -> Result<Duration>,
    ) -> Result<bool> {
        let t1 = next_timeout()?;
        let spec = tc
            .kubectl(&[
                "get",
                "secret",
                secret_name,
                "--ignore-not-found",
                "-o",
                PRODUCED_SECRET_FIELDS,
            ])
            .timeout(t1);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6011",
                format!(
                    "could not read owner references of Secret {secret_name}: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let text = out.stdout.trim_end_matches(['\n', '\r']);
        if text.trim().is_empty() {
            return Ok(false);
        }
        let f: Vec<&str> = text.split('\t').collect();
        if f.len() != 5 {
            return Err(BastionError::failure(
                "BST-6011",
                format!(
                    "cannot read the owner references of Secret {secret_name}: expected 5 fields, got {}",
                    f.len()
                ),
            ));
        }
        if !f[2].split_whitespace().any(|n| n == es_name) {
            return Ok(false);
        }
        let t2 = next_timeout()?;
        let es_spec = tc
            .kubectl(&[
                "get",
                "externalsecret.external-secrets.io",
                es_name,
                "--ignore-not-found",
                "-o",
                "jsonpath={.metadata.name}\t{.metadata.labels}",
            ])
            .timeout(t2);
        let es_out = self.probe(&es_spec)?;
        if es_out.timed_out || !es_out.success() {
            return Err(BastionError::failure(
                "BST-6011",
                format!(
                    "could not verify ownership of ExternalSecret {es_name}: {}",
                    self.redactor.redact(es_out.stderr.trim())
                ),
            ));
        }
        Ok(matches!(
            parse_live_owner(
                self.ctx.eff,
                "externalsecret.external-secrets.io",
                es_name,
                &es_out.stdout
            )?,
            LiveOwner::Ours
        ))
    }

    pub fn secret_owned_by_external_secret(
        &self,
        tc: &TargetCtx,
        secret_name: &str,
        es_name: &str,
    ) -> Result<bool> {
        let out = self.run_read(&tc.kubectl(&[
            "get",
            "secret",
            secret_name,
            "--ignore-not-found",
            "-o",
            PRODUCED_SECRET_FIELDS,
        ]))?;
        let text = out.stdout.trim_end_matches(['\n', '\r']);
        if text.trim().is_empty() {
            return Ok(false);
        }
        let f: Vec<&str> = text.split('\t').collect();
        if f.len() != 5 {
            return Err(BastionError::failure(
                "BST-6011",
                format!(
                    "cannot read the owner references of Secret {secret_name}: expected 5 fields, got {}",
                    f.len()
                ),
            ));
        }
        if !f[2].split_whitespace().any(|n| n == es_name) {
            return Ok(false);
        }
        Ok(matches!(
            self.live_owner(tc, "externalsecret.external-secrets.io", es_name)?,
            LiveOwner::Ours
        ))
    }

    /// The objects of the rendered manifests `files` (relative to the target directory),
    /// without the namespace manifest.
    pub fn rendered_objects(
        &self,
        tc: &TargetCtx,
        files: &[String],
    ) -> Result<Vec<RenderedObject>> {
        let lay = self.layout(tc)?;
        let mut objects = Vec::new();
        for f in files.iter().filter(|f| !f.ends_with("namespace.yaml")) {
            let path = tc.dir.join(f);
            let text =
                std::fs::read_to_string(&path).map_err(|e| BastionError::io(path.display(), e))?;
            objects.extend(parse_rendered_objects(&text, &lay.namespace, f)?);
        }
        Ok(objects)
    }

    /// The manifests of `manifests/` in the target directory as rendered (what a deployment of
    /// this directory applied), without the namespace manifest; none when there is no such
    /// directory.
    pub fn deployed_manifests(&self, tc: &TargetCtx) -> Result<Vec<String>> {
        let dir = tc.dir.join("manifests");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let entries = std::fs::read_dir(&dir).map_err(|e| BastionError::io(dir.display(), e))?;
        let mut files = Vec::new();
        for e in entries {
            let e = e.map_err(|e| BastionError::io(dir.display(), e))?;
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".yaml") && name != "namespace.yaml" {
                files.push(format!("manifests/{name}"));
            }
        }
        files.sort();
        Ok(files)
    }

    /// Ownership check of a rendered object before it is applied: one without this stack
    /// environment's labels is refused (BST-5305), and so is a Secret its controller would
    /// write that Bastion did not create and that controller did not write for this very
    /// object (BST-5306): the External Secrets Operator and cert-manager overwrite a
    /// same-named Secret (the former then deletes it along with the ExternalSecret).
    pub fn check_rendered(
        &self,
        tc: &TargetCtx,
        ns: &str,
        o: &RenderedObject,
    ) -> Result<LiveOwner> {
        let owner = self.live_owner(tc, &o.resource, &o.name)?;
        if let LiveOwner::Foreign(d) = &owner {
            return Err(self.foreign_rendered(ns, o, d));
        }
        let Some(secret) = &o.produces else {
            return Ok(owner);
        };
        let origin = self.secret_origin(tc, secret)?;
        if let SecretOrigin::Other {
            external_secrets,
            certificate,
            ..
        } = &origin
            && !(owner == LiveOwner::Ours && origin.written_for(o))
        {
            let mut by = Vec::new();
            if !external_secrets.is_empty() {
                by.push(format!(
                    "owned by ExternalSecret {}",
                    external_secrets.join(", ")
                ));
            }
            if !certificate.is_empty() {
                by.push(format!("issued for Certificate {certificate}"));
            }
            if by.is_empty() {
                by.push("no Bastion ownership labels".into());
            } else if owner == LiveOwner::Absent {
                by.push(format!("{} does not exist", o.display(ns)));
            }
            return Err(self.foreign_produced(ns, o, secret, &by.join("; ")));
        }
        Ok(owner)
    }

    /// Apply the rendered ExternalSecrets and Certificates (`manifests/`), each only after
    /// [`Executor::check_rendered`]: created when absent (`kubectl create`, so a concurrent
    /// creator makes it fail), server-side applied when it carries this stack environment's
    /// ownership labels, never written otherwise.
    pub fn k8s_manifests(&self, tc: &TargetCtx) -> Result<String> {
        let lay = self.layout(tc)?;
        let ns = lay.namespace.as_str();
        let objects = self.rendered_objects(tc, &lay.manifests)?;
        let mut done = Vec::new();
        for o in &objects {
            self.check_rendered(tc, ns, o)?;
            // Before applying an ExternalSecret that materializes `ferrum-nexus-db` while an
            // already-installed PostgreSQL `Deployment/ferrum-nexus` consumes that Secret, durably
            // persist the new storage backend in BOTH any owned `ferrum-nexus-key-marker` and
            // `DeploymentRecord` so an interruption before `StepKind::K8sRelease("ferrum-nexus")`
            // cannot leave destroy unaware of a newly active referenced database.
            if o.kind == "ExternalSecret"
                && o.produces.as_deref() == Some("ferrum-nexus-db")
                && self.owned_nexus_deployment_consumes_secret(tc, "ferrum-nexus-db")?
                && let Some(st) = nexus_storage_mode(self.ctx.eff, lay)
            {
                self.record_nexus_storage_durable(
                    tc,
                    ns,
                    st,
                    None,
                    self.uses_generated_nexus_key(lay),
                    false,
                    false,
                )?;
            }
            if o.kind == "ExternalSecret"
                && o.produces.as_deref() == Some("ferrum-nexus-credentials")
                && let Some(eso_ref) = nexus_eso_ref(self.ctx.eff)
            {
                self.transition_legacy_eso_nexus_to_immutable_pin(tc, lay, &eso_ref)?;
            }
            self.put_owned(
                tc,
                (&o.resource, &o.name, &o.display(ns)),
                o.doc.to_string().into_bytes(),
                true,
                &|d| self.foreign_rendered(ns, o, d),
            )?;
            done.push(format!("{} {}", o.kind, o.name));
        }
        Ok(format!("applied {}", done.join(", ")))
    }

    fn not_ours(&self, code: &str, what: &str, detail: &str, hint: &str) -> BastionError {
        BastionError::policy(
            code,
            format!(
                "{what} exists and was not created by Bastion for {}/{} ({detail})",
                self.ctx.stack(),
                self.ctx.env()
            ),
        )
        .with_hint(hint.to_string())
    }

    fn foreign_namespace(&self, ns: &str, detail: &str) -> BastionError {
        self.not_ours(
            "BST-5301",
            &format!("namespace {ns}"),
            detail,
            "Bastion never takes over a namespace it did not create: set `kubernetes.createNamespace: false` on this target to deploy into the existing namespace (Bastion then never modifies or deletes the namespace object), or choose another namespace",
        )
    }

    fn foreign_secret(&self, ns: &str, name: &str, detail: &str) -> BastionError {
        self.not_ours(
            "BST-5303",
            &format!("Secret {ns}/{name}"),
            detail,
            "Bastion never overwrites or adopts a Secret it did not create: remove or rename that Secret, or deploy to another namespace",
        )
    }

    fn foreign_config_map(&self, ns: &str, detail: &str) -> BastionError {
        self.not_ours(
            "BST-5304",
            &format!("ConfigMap {ns}/{}", kubernetes::CONFIG_MAP),
            detail,
            "Bastion never overwrites or adopts a ConfigMap it did not create (for example one managed by hand or by GitForgeOps): remove or rename that ConfigMap, or deploy to another namespace",
        )
    }

    fn foreign_rendered(&self, ns: &str, o: &RenderedObject, detail: &str) -> BastionError {
        self.not_ours(
            "BST-5305",
            &o.display(ns),
            detail,
            &format!(
                "Bastion never overwrites or adopts a {} it did not create: remove or rename that object, or deploy to another namespace",
                o.kind
            ),
        )
    }

    fn foreign_produced(
        &self,
        ns: &str,
        o: &RenderedObject,
        secret: &str,
        detail: &str,
    ) -> BastionError {
        BastionError::policy(
            "BST-5306",
            format!(
                "Secret {ns}/{secret}, which {} writes, exists and was neither created by Bastion for {}/{} nor written for that {} ({detail})",
                o.display(ns),
                self.ctx.stack(),
                self.ctx.env(),
                o.kind
            ),
        )
        .with_hint(format!(
            "Bastion never hands a Secret it did not create to a controller (the {} would overwrite it): remove or rename that Secret, or deploy to another namespace",
            if o.kind == "Certificate" {
                "cert-manager"
            } else {
                "External Secrets Operator"
            }
        ))
    }

    fn foreign_release(&self, tc: &TargetCtx, ns: &str, name: &str) -> BastionError {
        self.not_ours(
            "BST-5302",
            &format!("Helm release {ns}/{name}"),
            &format!("it lacks the release labels {}", tc.owner_selector),
            "adopting existing releases is not implemented: uninstall or rename that release, or deploy this target to another namespace",
        )
    }

    /// Ownership preflight of a Kubernetes target (read-only), before its first change to the
    /// cluster: the namespace when Bastion creates it (BST-5301), every Helm release of the
    /// layout (BST-5302), every Secret Bastion manages (BST-5303), the Edge resources
    /// ConfigMap (BST-5304), and the rendered ExternalSecrets and Certificates (BST-5305) with
    /// the Secrets their controllers write (BST-5306). The checks of the later steps stay: they
    /// catch objects created between this preflight and the step.
    /// Verify (and on deploy, persist under the Lease) the namespace's target binding ConfigMap
    /// (`ferrum-bastion-target`), preventing another checkout/state directory targeting the same
    /// stack, environment, and namespace under a different target name from overwriting or
    /// destroying live workloads (BST-5210).
    pub fn verify_or_bind_k8s_target(
        &self,
        tc: &TargetCtx,
        lay: &kubernetes::Layout,
        allow_create: bool,
        known_live_owned: Option<bool>,
    ) -> Result<()> {
        let ns = lay.namespace.as_str();
        match self.live_owner(tc, "configmap", kubernetes::TARGET_BINDING_CM)? {
            LiveOwner::Foreign(d) => Err(self.not_ours(
                "BST-5304",
                &format!("ConfigMap {ns}/{}", kubernetes::TARGET_BINDING_CM),
                &d,
                "Bastion never overwrites or adopts a ConfigMap it did not create: remove or rename that ConfigMap, or deploy to another namespace",
            )),
            LiveOwner::Ours => {
                let spec = tc.kubectl(&[
                    "get",
                    "configmap",
                    kubernetes::TARGET_BINDING_CM,
                    "-o",
                    "jsonpath={.data.target}",
                ]);
                let out = self.run_read(&spec)?;
                let bound = out.stdout.trim();
                if bound == tc.target.name {
                    return Ok(());
                }
                Err(BastionError::policy(
                    "BST-5210",
                    format!(
                        "namespace {ns} is already bound to target '{}' for {}/{}, not '{}': refusing to mutate or destroy another target's workloads",
                        if bound.is_empty() { "<unreadable>" } else { bound },
                        self.ctx.stack(),
                        self.ctx.env(),
                        tc.target.name
                    ),
                )
                .with_hint(format!(
                    "give target {} its own namespace, destroy target '{}' first, or if you intentionally renamed the target, update ConfigMap {ns}/{} data.target after verifying ownership (see docs/guides/troubleshooting.md)",
                    tc.target.name,
                    if bound.is_empty() { "the existing target" } else { bound },
                    kubernetes::TARGET_BINDING_CM
                )))
            }
            LiveOwner::Absent => {
                if !tc.had_prior_state {
                    let has_legacy_owned = match known_live_owned {
                        Some(v) => v,
                        None => self.has_live_owned_k8s_resources(tc, lay)?,
                    };
                    if has_legacy_owned {
                        return Err(BastionError::policy(
                            "BST-5210",
                            format!(
                                "namespace {ns} holds legacy untargeted Bastion resources for {}/{} and this state directory has no prior deployment state for target '{}': refusing to adopt or destroy a namespace that may belong to another target",
                                self.ctx.stack(),
                                self.ctx.env(),
                                tc.target.name
                            ),
                        )
                        .with_hint(format!(
                            "run from the state directory that deployed namespace {ns} so Bastion can write target binding ConfigMap {}, or for pre-binding Bastion-labelled Helm releases verify namespace ownership and create ConfigMap {ns}/{} with Bastion ownership labels and data.target={} (see docs/guides/troubleshooting.md), or give target {} its own namespace",
                            kubernetes::TARGET_BINDING_CM,
                            kubernetes::TARGET_BINDING_CM,
                            tc.target.name,
                            tc.target.name
                        )));
                    }
                }
                if allow_create {
                    let doc = json!({
                        "apiVersion": "v1",
                        "kind": "ConfigMap",
                        "metadata": {
                            "name": kubernetes::TARGET_BINDING_CM,
                            "namespace": ns,
                            "labels": render::k8s_labels(self.ctx.eff),
                        },
                        "data": {
                            "target": tc.target.name,
                        },
                    })
                    .to_string()
                    .into_bytes();
                    self.put_owned(
                        tc,
                        (
                            "configmap",
                            kubernetes::TARGET_BINDING_CM,
                            &format!("ConfigMap {ns}/{}", kubernetes::TARGET_BINDING_CM),
                        ),
                        doc,
                        false,
                        &|d| {
                            self.not_ours(
                                "BST-5304",
                                &format!("ConfigMap {ns}/{}", kubernetes::TARGET_BINDING_CM),
                                d,
                                "Bastion never overwrites or adopts a ConfigMap it did not create: remove or rename that ConfigMap, or deploy to another namespace",
                            )
                        },
                    )?;
                    // Re-read `.data.target` after `put_owned` so a concurrent standalone/CLI
                    // writer that raced to create `ferrum-bastion-target` for another target with
                    // the same stack/environment labels is always caught and refused (BST-5210).
                    let check_spec = tc.kubectl(&[
                        "get",
                        "configmap",
                        kubernetes::TARGET_BINDING_CM,
                        "-o",
                        "jsonpath={.data.target}",
                    ]);
                    let check_out = self.run_read(&check_spec)?;
                    let bound = check_out.stdout.trim();
                    if bound != tc.target.name {
                        return Err(BastionError::policy(
                            "BST-5210",
                            format!(
                                "namespace {ns} was concurrently bound to target '{}' for {}/{}, not '{}': refusing to mutate or destroy another target's workloads",
                                if bound.is_empty() { "<unreadable>" } else { bound },
                                self.ctx.stack(),
                                self.ctx.env(),
                                tc.target.name
                            ),
                        )
                        .with_hint(format!(
                            "give target {} its own namespace, or destroy target '{}' first",
                            tc.target.name,
                            if bound.is_empty() { "the existing target" } else { bound }
                        )));
                    }
                }
                Ok(())
            }
        }
    }

    /// Read cluster-side ESO Nexus key provenance (`nexusEsoFingerprint`, `nexusEsoRef`,
    /// `nexusStorage`) stored on owned `ConfigMap/ferrum-bastion-target` so fresh CI runners
    /// without a local `DeploymentRecord` still detect silent remote-store drift, key-source
    /// switches, and surviving referenced-database provenance across Edge-only teardowns.
    pub fn target_binding_eso_metadata(&self, tc: &TargetCtx) -> Result<TargetBindingEsoMeta> {
        if self.live_owner(tc, "configmap", kubernetes::TARGET_BINDING_CM)? != LiveOwner::Ours {
            return Ok(TargetBindingEsoMeta::default());
        }
        let spec = tc.kubectl(&[
            "get",
            "configmap",
            kubernetes::TARGET_BINDING_CM,
            "--ignore-not-found",
            "-o",
            "jsonpath={.data.nexusEsoFingerprint}\t{.data.nexusEsoRef}\t{.data.nexusStorage}",
        ]);
        let out = self.run_read(&spec)?;
        let raw = out.stdout.trim_end_matches(['\n', '\r']);
        if raw.is_empty() {
            return Ok(TargetBindingEsoMeta::default());
        }
        let mut parts = raw.splitn(3, '\t');
        let fingerprint = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let eso_ref = match parts.next().map(str::trim).filter(|s| !s.is_empty()) {
            Some(j) => match serde_json::from_str::<crate::state::EsoKeyRef>(j) {
                Ok(r) => Some(r),
                Err(e) => {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "ConfigMap {} contains unreadable nexusEsoRef metadata ({e}); refusing to proceed without trustworthy ESO provenance",
                            kubernetes::TARGET_BINDING_CM
                        ),
                    ));
                }
            },
            None => None,
        };
        let nexus_storage = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok(TargetBindingEsoMeta {
            fingerprint,
            eso_ref,
            nexus_storage,
        })
    }

    /// Persist verified non-secret ESO Nexus key provenance (`nexusEsoFingerprint`, `nexusEsoRef`,
    /// `nexusStorage`) onto owned `ConfigMap/ferrum-bastion-target` (verifying ownership,
    /// `data.target` match, and agreement with any already-recorded fingerprint/ref first) so fresh
    /// CI runners retain cluster-side drift protection across rollouts and teardowns.
    pub fn persist_target_binding_eso_metadata(
        &self,
        tc: &TargetCtx,
        ns: &str,
        fp: &str,
        eso_ref: Option<&crate::state::EsoKeyRef>,
        nexus_storage: Option<&str>,
    ) -> Result<()> {
        if self.live_owner(tc, "configmap", kubernetes::TARGET_BINDING_CM)? != LiveOwner::Ours {
            return Ok(());
        }
        let target_out = self.run_read(&tc.kubectl(&[
            "get",
            "configmap",
            kubernetes::TARGET_BINDING_CM,
            "-o",
            "jsonpath={.data.target}",
        ]))?;
        let bound = target_out.stdout.trim();
        if bound != tc.target.name {
            return Err(BastionError::policy(
                "BST-5210",
                format!(
                    "namespace {ns} is bound to target '{}', not '{}': refusing to update {}",
                    if bound.is_empty() {
                        "<unreadable>"
                    } else {
                        bound
                    },
                    tc.target.name,
                    kubernetes::TARGET_BINDING_CM
                ),
            ));
        }
        let existing = self.target_binding_eso_metadata(tc)?;
        if let Some(existing_fp) = existing.fingerprint.as_deref()
            && existing_fp != fp
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "ConfigMap {ns}/{} already records a different nexusEsoFingerprint for target {}; refusing to overwrite or diverge cluster ESO key provenance",
                    kubernetes::TARGET_BINDING_CM,
                    tc.target.name
                ),
            )
            .with_hint(
                "restore the original NEXUS_SECRET_KEY in the remote secret store before redeploying or destroying",
            ));
        }
        if let (Some(existing_ref), Some(new_ref)) = (existing.eso_ref.as_ref(), eso_ref)
            && existing_ref != new_ref
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "ConfigMap {ns}/{} already records a different nexusEsoRef for target {}; refusing to overwrite cluster ESO mapping provenance",
                    kubernetes::TARGET_BINDING_CM,
                    tc.target.name
                ),
            ));
        }
        // An existing ESO binding written before `nexusStorage` existed carries implicit unknown
        // storage history: preserve that uncertainty as `unknown-legacy` so switching to `sqlite`
        // or `managed-postgres` cannot downgrade a surviving referenced database's provenance.
        let effective_existing_storage = match (
            existing.fingerprint.as_deref(),
            existing.nexus_storage.as_deref(),
        ) {
            (Some(_), None) => Some("unknown-legacy"),
            (_, st) => st,
        };
        let merged_storage =
            merge_target_binding_nexus_storage(effective_existing_storage, nexus_storage);
        let mut data = serde_json::Map::new();
        data.insert("target".into(), json!(tc.target.name));
        data.insert("nexusEsoFingerprint".into(), json!(fp));
        if let Some(r) = eso_ref.or(existing.eso_ref.as_ref()) {
            let encoded = serde_json::to_string(r).map_err(|e| {
                BastionError::failure("BST-6010", format!("serialize nexusEsoRef: {e}"))
            })?;
            data.insert("nexusEsoRef".into(), json!(encoded));
        }
        if let Some(st) = merged_storage {
            data.insert("nexusStorage".into(), json!(st));
        }
        let doc = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {
                "name": kubernetes::TARGET_BINDING_CM,
                "namespace": ns,
                "labels": render::k8s_labels(self.ctx.eff),
            },
            "data": Value::Object(data),
        })
        .to_string()
        .into_bytes();
        self.run_for_status(tc.kubectl_apply(&["-"]).stdin(doc))?;
        Ok(())
    }

    /// True when the namespace already holds any Bastion-owned Helm release, ConfigMap, Secret,
    /// PersistentVolumeClaim, or rendered manifest object for this stack/environment (used to gate
    /// adopting legacy untargeted namespaces when `ferrum-bastion-target` is absent).
    fn has_live_owned_k8s_resources(
        &self,
        tc: &TargetCtx,
        lay: &kubernetes::Layout,
    ) -> Result<bool> {
        if !self.helm_releases(tc, ".*", true)?.is_empty() {
            return Ok(true);
        }
        for (pvc_name, _) in self.list_pvcs_with_instance(tc)? {
            if self.live_owner(tc, "pvc", &pvc_name)? == LiveOwner::Ours {
                return Ok(true);
            }
        }
        for cm in [kubernetes::CONFIG_MAP, kubernetes::NEXUS_KEY_MARKER_CM] {
            if self.live_owner(tc, "configmap", cm)? == LiveOwner::Ours {
                return Ok(true);
            }
        }
        let mut secrets = managed_secret_names(lay);
        for standard in [
            "ferrum-edge-credentials",
            secretplan::EDGE_DP_CREDENTIALS,
            "ferrum-postgres-credentials",
            "ferrum-foundry-credentials",
            "ferrum-nexus-credentials",
        ] {
            if !secrets.iter().any(|s| s == standard) {
                secrets.push(standard.to_string());
            }
        }
        for s in secrets {
            if self.live_owner(tc, "secret", &s)? == LiveOwner::Ours {
                return Ok(true);
            }
        }
        for o in self.rendered_objects(tc, &lay.manifests)? {
            if self.live_owner(tc, &o.resource, &o.name)? == LiveOwner::Ours {
                return Ok(true);
            }
        }
        // Also scan both controller CRD types independently of the current layout so a legacy
        // ExternalSecret or Certificate left by an interrupted deploy of another target cannot be
        // overlooked by an Edge-only target without prior state.
        let selector = render::owner_selector(self.ctx.eff);
        for crd in [
            "externalsecret.external-secrets.io",
            "certificate.cert-manager.io",
        ] {
            let spec = tc.kubectl(&["get", crd, "-l", &selector, "-o", "name"]);
            let out = self.probe(&spec)?;
            if out.timed_out {
                return Err(BastionError::failure(
                    "BST-5304",
                    format!(
                        "timed out inspecting legacy {crd} objects in namespace {}",
                        lay.namespace
                    ),
                ));
            }
            if !out.success() {
                let err_l = out.stderr.to_ascii_lowercase();
                if err_l.contains("the server doesn't have a resource type")
                    || err_l.contains("no matches for kind")
                    || err_l.contains("could not find the requested resource")
                {
                    continue;
                }
                return Err(BastionError::failure(
                    "BST-5304",
                    format!(
                        "could not inspect legacy {crd} objects in namespace {}: {}",
                        lay.namespace,
                        self.redactor.redact(out.stderr.trim())
                    ),
                ));
            }
            if !out.stdout.trim().is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// True when any `ferrum-nexus` PVC (by `app.kubernetes.io/instance` or claim name) exists in
    /// the target namespace.
    pub fn nexus_has_pvc(&self, tc: &TargetCtx) -> Result<bool> {
        let pvcs = self.list_pvcs_with_instance(tc)?;
        Ok(pvcs
            .iter()
            .any(|(n, inst)| inst == "ferrum-nexus" || n.contains("ferrum-nexus")))
    }

    pub fn k8s_preflight(&self, tc: &TargetCtx) -> Result<String> {
        let lay = self.layout(tc)?;
        let ns = lay.namespace.as_str();
        if lay.create_namespace {
            match self.live_owner(tc, "namespace", ns)? {
                LiveOwner::Foreign(d) => return Err(self.foreign_namespace(ns, &d)),
                LiveOwner::Absent => {
                    return Ok(format!(
                        "namespace {ns} does not exist yet: nothing can conflict"
                    ));
                }
                LiveOwner::Ours => {}
            }
        }
        // Fail fast before mutating anything if the namespace is bound to another target or holds
        // legacy untargeted Bastion resources without prior local state for this target (BST-5210).
        self.verify_or_bind_k8s_target(tc, lay, false, None)?;
        let names: Vec<&str> = lay.releases.iter().map(|r| r.name.as_str()).collect();
        if !names.is_empty() {
            let filter = exact_filter(&names);
            let present = self.helm_releases(tc, &filter, false)?;
            let owned = self.helm_releases(tc, &filter, true)?;
            if let Some(name) = names
                .iter()
                .find(|n| present.iter().any(|p| p == *n) && !owned.iter().any(|o| o == *n))
            {
                return Err(self.foreign_release(tc, ns, name));
            }
        }
        let secrets = managed_secret_names(lay);
        for name in &secrets {
            if let LiveOwner::Foreign(d) = self.live_owner(tc, "secret", name)? {
                return Err(self.foreign_secret(ns, name, &d));
            }
        }
        let mut checked = format!("{} Helm releases, {} Secrets", names.len(), secrets.len());
        if lay.config_file.is_some() {
            if let LiveOwner::Foreign(d) =
                self.live_owner(tc, "configmap", kubernetes::CONFIG_MAP)?
            {
                return Err(self.foreign_config_map(ns, &d));
            }
            checked.push_str(&format!(", ConfigMap {}", kubernetes::CONFIG_MAP));
        }
        if self.uses_generated_nexus_key(lay)
            && let LiveOwner::Foreign(d) =
                self.live_owner(tc, "configmap", kubernetes::NEXUS_KEY_MARKER_CM)?
        {
            return Err(self.not_ours(
                "BST-5304",
                &format!("ConfigMap {ns}/{}", kubernetes::NEXUS_KEY_MARKER_CM),
                &d,
                "Bastion never overwrites or adopts a ConfigMap it did not create: remove or rename that ConfigMap, or deploy to another namespace",
            ));
        }
        let objects = self.rendered_objects(tc, &lay.manifests)?;
        for o in &objects {
            self.check_rendered(tc, ns, o)?;
        }
        if !objects.is_empty() {
            let names: Vec<String> = objects
                .iter()
                .map(|o| format!("{} {}", o.kind, o.name))
                .collect();
            checked.push_str(&format!(
                ", {} and the Secrets they write",
                names.join(", ")
            ));
        }
        Ok(format!(
            "no object of another owner in namespace {ns} ({checked} checked)"
        ))
    }

    fn command_failed(&self, spec: &CommandSpec, out: &CommandOutput) -> BastionError {
        BastionError::failure(
            "BST-6004",
            format!(
                "{} failed: {}",
                spec.display(),
                tail(&self.redactor, &out.stderr, 10)
            ),
        )
    }

    /// Create the namespace when absent; update it only when it carries this stack
    /// environment's ownership labels. Any other namespace is refused (BST-5301).
    pub fn k8s_namespace(&self, tc: &TargetCtx) -> Result<String> {
        let lay = self.layout(tc)?;
        let ns = lay.namespace.as_str();
        let file = tc
            .dir
            .join("manifests/namespace.yaml")
            .display()
            .to_string();
        let update = || -> Result<String> {
            self.run_for_status(tc.kubectl_apply(&[&file]))?;
            Ok(format!("namespace {ns} (created by Bastion) updated"))
        };
        match self.live_owner(tc, "namespace", ns)? {
            LiveOwner::Ours => update(),
            LiveOwner::Foreign(d) => Err(self.foreign_namespace(ns, &d)),
            LiveOwner::Absent => {
                let spec = tc.kubectl(&["create", "-f", &file]);
                let out = self.probe(&spec)?;
                if out.success() {
                    return Ok(format!("namespace {ns} created"));
                }
                if !already_exists(&out.stderr) {
                    return Err(self.command_failed(&spec, &out));
                }
                // Created concurrently: decide on what is there now.
                match self.live_owner(tc, "namespace", ns)? {
                    LiveOwner::Ours => update(),
                    LiveOwner::Foreign(d) => Err(self.foreign_namespace(ns, &d)),
                    LiveOwner::Absent => Err(BastionError::failure(
                        "BST-6011",
                        format!("namespace {ns} was created and removed concurrently; retry"),
                    )),
                }
            }
        }
    }

    /// Names of the Helm releases of this target's namespace matching `filter` (a regular
    /// expression), optionally only those labelled for this stack environment. Every release
    /// state is listed (Helm 3 and 4 both lack a single "all" flag). Output that is not a JSON
    /// release list is an error: release ownership is never guessed.
    pub fn helm_releases(
        &self,
        tc: &TargetCtx,
        filter: &str,
        owned_only: bool,
    ) -> Result<Vec<String>> {
        let mut args = vec![
            "list",
            "--deployed",
            "--failed",
            "--pending",
            "--uninstalling",
            "--uninstalled",
            "--filter",
            filter,
            "--output",
            "json",
        ];
        if owned_only {
            args.extend(["--selector", tc.owner_selector.as_str()]);
        }
        let spec = tc.helm(&args);
        let out = self.run_read(&spec)?;
        parse_helm_list(&out.stdout).ok_or_else(|| {
            BastionError::failure(
                "BST-6012",
                format!(
                    "{} printed no JSON release list; release ownership cannot be established",
                    spec.display()
                ),
            )
        })
    }

    /// Whether Helm last applied release `name` server-side (Helm 4, `applyMethod: ssa`): its
    /// upgrade then needs `--force-conflicts`, or a field another manager took over (for example
    /// `.spec.replicas` after `kubectl scale`) fails the redeploy instead of being restored as
    /// Helm 3's three-way merge restores it (issue #33). `false` for Helm 3 metadata (no
    /// `applyMethod`), a release not installed yet and a Helm without `get metadata`. Any other
    /// failure is retried (a timeout, bounded at 30s, is not), then fails closed (BST-6004):
    /// guessing would either reproduce the conflict or pass a flag Helm rejects.
    fn helm_release_server_side(&self, tc: &TargetCtx, name: &str) -> Result<bool> {
        // A bounded read: a stalled API server must not eat the Lease the upgrade runs under.
        let spec = tc
            .helm(&["get", "metadata", name, "--output", "json"])
            .timeout(tc.timeout.min(Duration::from_secs(30)));
        let mut detail = String::new();
        for attempt in 0..3u64 {
            let out = self.probe(&spec)?;
            if out.success() && !out.timed_out {
                return Ok(crate::plan::helm_metadata_server_side(&out.stdout));
            }
            if !out.timed_out
                && (out.stderr.contains("release: not found")
                    || out.stderr.contains("unknown command"))
            {
                return Ok(false);
            }
            if out.timed_out {
                detail = format!("timed out after {}s", spec.timeout.as_secs());
                break;
            }
            detail = self.redactor.redact(out.stderr.trim());
            if attempt < 2 && !self.runner.simulated_clock() {
                std::thread::sleep(Duration::from_millis(500 * (attempt + 1)));
            }
        }
        Err(BastionError::failure(
            "BST-6004",
            format!(
                "{} failed: {detail}; Bastion needs the release's apply method before upgrading it",
                spec.display()
            ),
        ))
    }

    /// Refuse to upgrade a same-named release Bastion did not install (BST-5302): `helm upgrade
    /// --install` would otherwise silently take it over.
    fn check_release_owner(
        &self,
        tc: &TargetCtx,
        lay: &kubernetes::Layout,
        name: &str,
    ) -> Result<()> {
        let filter = exact_filter(&[name]);
        if !self
            .helm_releases(tc, &filter, false)?
            .iter()
            .any(|n| n == name)
        {
            return Ok(());
        }
        if self
            .helm_releases(tc, &filter, true)?
            .iter()
            .any(|n| n == name)
        {
            return Ok(());
        }
        Err(self.foreign_release(tc, &lay.namespace, name))
    }

    /// Whether a Lease carries this stack environment's ownership labels. One that does not is
    /// never acquired, renewed or released, expired or not, and `--force-unlock` does not change
    /// that ([`Self::foreign_lease`]): another controller may use the name.
    fn owns_lease(&self, l: &LeaseState) -> bool {
        render::owns(self.ctx.eff, &l.labels)
    }

    /// The refusal of a Lease without this stack environment's ownership labels (BST-5308).
    fn foreign_lease(&self, ns: &str, name: &str, l: &LeaseState) -> BastionError {
        let detail = l
            .labels
            .as_object()
            .map(foreign_label_detail)
            .unwrap_or_else(|| "no Bastion ownership labels".into());
        self.not_ours(
            "BST-5308",
            &format!("Lease {ns}/{name}"),
            &detail,
            "Bastion never takes over, renews or deletes a Lease it did not create, even an expired one or with --force-unlock: check what uses that Lease, then remove or rename it yourself, or deploy this target to another namespace",
        )
    }

    fn read_lease(&self, tc: &TargetCtx, ns: &str, name: &str) -> Result<Option<LeaseState>> {
        self.read_lease_spec(
            ns,
            name,
            tc.kubectl(&["get", "lease", name, "--ignore-not-found", "-o", "json"]),
        )
    }

    fn read_lease_spec(
        &self,
        ns: &str,
        name: &str,
        spec: CommandSpec,
    ) -> Result<Option<LeaseState>> {
        let out = self.run_read(&spec)?;
        if out.stdout.trim().is_empty() {
            return Ok(None);
        }
        parse_lease(&out.stdout).map(Some).ok_or_else(|| {
            BastionError::failure(
                "BST-5003",
                format!(
                    "Lease {ns}/{name} could not be read (not a Lease with metadata.resourceVersion); it is not treated as free"
                ),
            )
            .with_hint("inspect it with kubectl; delete it by hand only if no deployment is running")
        })
    }

    /// The run holding the Lease when it is live and held by another run.
    pub fn lease_blocker(&self, tc: &TargetCtx) -> Result<Option<String>> {
        let lay = self.layout(tc)?;
        Ok(self
            .read_lease(tc, &lay.namespace, &self.lease_name())?
            .filter(|l| l.held_by_other(&self.run_id, Utc::now().epoch_seconds))
            .map(|l| l.holder))
    }

    fn lease_doc(&self, ns: &str, name: &str, secs: u64, prev: Option<&LeaseState>) -> Vec<u8> {
        let now = Utc::now().micro_time();
        let mut meta =
            json!({"name": name, "namespace": ns, "labels": render::k8s_labels(self.ctx.eff)});
        let mut transitions = 0;
        let mut acquired = now.clone();
        if let Some(p) = prev {
            meta["resourceVersion"] = json!(p.resource_version);
            transitions = p.transitions + i64::from(p.holder != self.run_id);
            // A renewal keeps the time this run acquired the Lease.
            if p.holder == self.run_id
                && let Some(a) = &p.acquire_time
            {
                acquired = a.clone();
            }
        }
        json!({
            "apiVersion": "coordination.k8s.io/v1",
            "kind": "Lease",
            "metadata": meta,
            "spec": {"holderIdentity": self.run_id, "leaseDurationSeconds": secs, "acquireTime": acquired, "renewTime": now, "leaseTransitions": transitions},
        })
        .to_string()
        .into_bytes()
    }

    /// Lease duration: long enough for the longest single step of a target (a Helm release
    /// waits up to the timeout; verification probes every release), since the Lease is renewed
    /// before each step.
    fn lease_secs(tc: &TargetCtx, lay: &kubernetes::Layout) -> u64 {
        tc.timeout
            .as_secs()
            .saturating_mul(lay.releases.len().max(1) as u64 + 2)
            .max(300)
    }

    /// Acquire the coordination Lease (cluster-side deployment lock) atomically: a new Lease
    /// with `kubectl create` (AlreadyExists: someone else got there first, re-read), an expired
    /// one (or any with `--force-unlock`) with `kubectl replace` carrying the observed
    /// `resourceVersion`, so a concurrent taker makes exactly one of the two fail (BST-5002).
    /// An existing Lease without this stack environment's ownership labels is refused, expired
    /// or not and with `--force-unlock` too (BST-5308); the replace carries the resourceVersion
    /// of the read that checked them.
    pub fn k8s_lease(&self, tc: &TargetCtx) -> Result<String> {
        let lay = self.layout(tc)?;
        let ns = lay.namespace.as_str();
        let name = self.lease_name();
        let secs = Self::lease_secs(tc, lay);
        let held = |holder: &str| {
            BastionError::failure(
                "BST-5002",
                format!(
                    "Lease {ns}/{name} is held by run {holder} (context {})",
                    lay.context
                ),
            )
            .with_hint("wait for that deployment, or pass --force-unlock if it is known to be dead")
        };
        for _ in 0..3 {
            match self.read_lease(tc, ns, &name)? {
                None => {
                    let spec = tc
                        .kubectl(&["create", "-f", "-"])
                        .stdin(self.lease_doc(ns, &name, secs, None));
                    let out = self.probe(&spec)?;
                    if out.success() {
                        return Ok(format!("Lease {name} held by run {}", self.run_id));
                    }
                    if !already_exists(&out.stderr) {
                        return Err(self.command_failed(&spec, &out));
                    }
                }
                Some(l) => {
                    if !self.owns_lease(&l) {
                        return Err(self.foreign_lease(ns, &name, &l));
                    }
                    if l.held_by_other(&self.run_id, Utc::now().epoch_seconds) && !self.force_unlock
                    {
                        return Err(held(&l.holder));
                    }
                    let spec = tc.kubectl(&["replace", "-f", "-"]).stdin(self.lease_doc(
                        ns,
                        &name,
                        secs,
                        Some(&l),
                    ));
                    let out = self.probe(&spec)?;
                    if out.success() {
                        let how = if l.holder.is_empty() || l.holder == self.run_id {
                            String::new()
                        } else {
                            format!(" (taken over from run {})", l.holder)
                        };
                        return Ok(format!("Lease {name} held by run {}{how}", self.run_id));
                    }
                    if is_conflict(&out.stderr) {
                        return Err(held("another run that updated it concurrently"));
                    }
                    if !is_not_found(&out.stderr) {
                        return Err(self.command_failed(&spec, &out));
                    }
                }
            }
        }
        Err(held("another run (the Lease changed concurrently)"))
    }

    /// Renew the Lease before a step: re-read it and, when this run still holds it, `kubectl
    /// replace` it with the observed `resourceVersion` and a new renewTime. A Lease this run no
    /// longer holds (another run took it after it expired, or with `--force-unlock`), that is
    /// gone, or that changed concurrently (Conflict) stops the run before the step (BST-5002,
    /// "Lease lost"): another run may be changing the cluster. A Lease without this stack
    /// environment's ownership labels is not renewed (BST-5308).
    pub fn k8s_renew_lease(&self, tc: &TargetCtx) -> Result<()> {
        let lay = self.layout(tc)?;
        let ns = lay.namespace.as_str();
        let name = self.lease_name();
        let lost = |why: &str| {
            BastionError::failure(
                "BST-5002",
                format!(
                    "Lease {ns}/{name} lost: {why}; run {} stopped before its next change",
                    self.run_id
                ),
            )
            .with_hint("another run took this stack environment's Lease (after it expired, or with --force-unlock) and may be changing the cluster: check that run before deploying or destroying again")
        };
        let l = match self.read_lease(tc, ns, &name)? {
            None => return Err(lost("it no longer exists")),
            Some(l) if !self.owns_lease(&l) => return Err(self.foreign_lease(ns, &name, &l)),
            Some(l) if l.holder != self.run_id => {
                return Err(lost(&format!(
                    "it is held by {}",
                    if l.holder.is_empty() {
                        "no run".to_string()
                    } else {
                        format!("run {}", l.holder)
                    }
                )));
            }
            Some(l) => l,
        };
        let spec = tc.kubectl(&["replace", "-f", "-"]).stdin(self.lease_doc(
            ns,
            &name,
            Self::lease_secs(tc, lay),
            Some(&l),
        ));
        let out = self.probe(&spec)?;
        if out.success() {
            return Ok(());
        }
        if is_conflict(&out.stderr) || is_not_found(&out.stderr) {
            return Err(lost("it changed concurrently"));
        }
        Err(self.command_failed(&spec, &out))
    }

    fn read_lease_bounded(
        &self,
        tc: &TargetCtx,
        ns: &str,
        name: &str,
        timeout: Duration,
    ) -> Result<Option<LeaseState>> {
        let spec = tc
            .kubectl(&["get", "lease", name, "--ignore-not-found", "-o", "json"])
            .timeout(timeout);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(self.command_failed(&spec, &out));
        }
        if out.stdout.trim().is_empty() {
            return Ok(None);
        }
        parse_lease(&out.stdout).map(Some).ok_or_else(|| {
            BastionError::failure(
                "BST-5003",
                format!(
                    "Lease {ns}/{name} could not be read (not a Lease with metadata.resourceVersion); it is not treated as free"
                ),
            )
            .with_hint("inspect it with kubectl; delete it by hand only if no deployment is running")
        })
    }

    /// Bounded single-attempt Lease renewal used inside rollout polling loops so neither the read
    /// nor the replace can trigger internal retries or exceed the shared rollout deadline.
    fn k8s_renew_lease_until(
        &self,
        tc: &TargetCtx,
        next_timeout: &dyn Fn() -> Result<Duration>,
    ) -> Result<()> {
        let lay = self.layout(tc)?;
        let ns = lay.namespace.as_str();
        let name = self.lease_name();
        let lost = |why: &str| {
            BastionError::failure(
                "BST-5002",
                format!(
                    "Lease {ns}/{name} lost: {why}; run {} stopped before its next change",
                    self.run_id
                ),
            )
            .with_hint("another run took this stack environment's Lease (after it expired, or with --force-unlock) and may be changing the cluster: check that run before deploying or destroying again")
        };
        let t1 = next_timeout()?;
        let l = match self.read_lease_bounded(tc, ns, &name, t1)? {
            None => return Err(lost("it no longer exists")),
            Some(l) if !self.owns_lease(&l) => return Err(self.foreign_lease(ns, &name, &l)),
            Some(l) if l.holder != self.run_id => {
                return Err(lost(&format!(
                    "it is held by {}",
                    if l.holder.is_empty() {
                        "no run".to_string()
                    } else {
                        format!("run {}", l.holder)
                    }
                )));
            }
            Some(l) => l,
        };
        let t2 = next_timeout()?;
        let spec = tc
            .kubectl(&["replace", "-f", "-"])
            .stdin(self.lease_doc(ns, &name, Self::lease_secs(tc, lay), Some(&l)))
            .timeout(t2);
        let out = self.probe(&spec)?;
        if out.success() {
            return Ok(());
        }
        if is_conflict(&out.stderr) || is_not_found(&out.stderr) {
            return Err(lost("it changed concurrently"));
        }
        Err(self.command_failed(&spec, &out))
    }

    /// Release the Lease: deleted only when a fresh read shows this run still holds it, and only
    /// at the resourceVersion of that read (a DELETE with a precondition), so a run that took the
    /// Lease over between the read and the delete keeps it (Conflict: left in place). A Lease
    /// without this stack environment's ownership labels is left in place (BST-5308). Returns
    /// whether it was deleted (`false`: absent, held by another run, or changed since the read).
    pub fn k8s_release_lease(&self, tc: &TargetCtx) -> Result<bool> {
        let name = self.lease_name();
        let Some(ns) = tc.layout.as_ref().map(|l| l.namespace.clone()) else {
            return Ok(false);
        };
        // Runs after an operator interrupt too, so an interrupted deployment does not leave the
        // Lease blocking the next one until it expires.
        let cleanup = |args: &[&str]| {
            tc.kubectl(args)
                .timeout(Duration::from_secs(30))
                .after_interrupt()
        };
        let get = cleanup(&["get", "lease", &name, "--ignore-not-found", "-o", "json"]);
        let res = match self.read_lease_spec(&ns, &name, get) {
            Ok(Some(l)) if !self.owns_lease(&l) => Err(self.foreign_lease(&ns, &name, &l)),
            Ok(Some(l)) if l.holder == self.run_id => {
                let spec = cleanup(&["delete", "--raw", &lease_path(&ns, &name), "-f", "-"])
                    .stdin(lease_delete_options(&l.resource_version));
                match self.probe(&spec) {
                    Ok(out) if out.success() => Ok(true),
                    Ok(out) if is_conflict(&out.stderr) => {
                        (self.log)(&format!(
                            "Lease {name} changed after run {} read it (another run took it over): left in place",
                            self.run_id
                        ));
                        Ok(false)
                    }
                    Ok(out) if is_not_found(&out.stderr) => Ok(false),
                    Ok(out) => Err(self.command_failed(&spec, &out)),
                    Err(e) => Err(e),
                }
            }
            Ok(Some(l)) => {
                (self.log)(&format!(
                    "Lease {name} is held by run {}, not {}: left in place",
                    l.holder, self.run_id
                ));
                Ok(false)
            }
            Ok(None) => Ok(false),
            Err(e) => Err(e),
        };
        if let Err(e) = &res {
            (self.log)(&format!("Lease {name} not released: {}", e.message));
        }
        res
    }

    fn key_value(
        &self,
        lay: &kubernetes::Layout,
        secret: &str,
        src: &KeySource,
        recovered: &BTreeMap<String, SecretValue>,
    ) -> Result<(SecretValue, bool)> {
        let eff = self.ctx.eff;
        let generated = |n: &str| matches!(eff.secrets.get(n), Some(SecretRef::Generate(_)));
        Ok(match src {
            KeySource::Secret(n) => {
                if let Some(v) = recovered.get(*n) {
                    (v.clone(), generated(n))
                } else {
                    (self.resolver.secret(eff, n)?, generated(n))
                }
            }
            KeySource::DatabaseUrl(db) => (self.resolver.database_url(eff, db)?, false),
            KeySource::ManagedDatabaseUrl { .. } => {
                let database = if secret == "ferrum-nexus-db" {
                    "nexus"
                } else {
                    "ferrum"
                };
                let pw = if let Some(v) = recovered.get(secretplan::POSTGRES_PASSWORD) {
                    v.clone()
                } else {
                    self.resolver.secret(eff, secretplan::POSTGRES_PASSWORD)?
                };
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

    /// Recover Bastion-generated secret values from existing owned Secrets in the cluster before
    /// creating or updating any Secret. This prevents a fresh runner (without `.bastion/secrets/`)
    /// from keeping an all-generated Secret (e.g. `ferrum-edge-credentials`) while writing a
    /// newly generated value into a mixed-source or newly added dependent Secret (e.g.
    /// `ferrum-foundry-credentials`).
    ///
    /// Also returns the set of existing owned Secret names that are missing at least one expected
    /// generated key (for example when enabling Nexus adds `basic-auth-hmac-secret` to an existing
    /// `ferrum-edge-credentials`): those Secrets are updated to add the new key while preserving
    /// every recovered existing key. Fails closed with BST-6113 if an owned Secret cannot be read,
    /// has malformed values, or disagrees with another owned Secret on the same generated secret.
    fn recover_generated_k8s_secrets(
        &self,
        tc: &TargetCtx,
        lay: &kubernetes::Layout,
    ) -> Result<RecoveredK8sSecrets> {
        let eff = self.ctx.eff;
        let ns = lay.namespace.as_str();
        let gen_name_for = |src: &KeySource| -> Option<&'static str> {
            match src {
                KeySource::Secret(n)
                    if matches!(eff.secrets.get(*n), Some(SecretRef::Generate(_))) =>
                {
                    Some(*n)
                }
                KeySource::ManagedDatabaseUrl { .. }
                    if matches!(
                        eff.secrets.get(secretplan::POSTGRES_PASSWORD),
                        Some(SecretRef::Generate(_))
                    ) =>
                {
                    Some(secretplan::POSTGRES_PASSWORD)
                }
                _ => None,
            }
        };
        let prev_k8s = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )?
        .and_then(|r| r.kubernetes);
        let known_pg_without_nexus_pvc_uid = known_pg_without_nexus_pvc_uid(prev_k8s.as_ref());
        let recorded_ext_nexus_fp = prev_k8s
            .as_ref()
            .and_then(|k| k.external_nexus_key_fingerprint.clone());
        let (recorded_keys, recorded_fps): (
            BTreeMap<String, Vec<String>>,
            BTreeMap<String, String>,
        ) = prev_k8s
            .map(|k| (k.secret_keys, k.secret_fingerprints))
            .unwrap_or_default();
        let mut found: BTreeMap<String, (SecretValue, String)> = BTreeMap::new();
        let mut missing_keys_in: BTreeSet<String> = BTreeSet::new();
        let mut stale_keys_in: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        // (secret_name, key_name, gen_name, previously_deployed)
        let mut missing_entries: Vec<(String, String, &'static str, bool)> = Vec::new();
        for s in &lay.secrets {
            if s.mode != K8sSecretMode::Managed {
                continue;
            }
            let gen_keys: Vec<(&str, &KeySource, &'static str)> = s
                .keys
                .iter()
                .filter_map(|k| gen_name_for(&k.source).map(|gn| (k.key, &k.source, gn)))
                .collect();
            if gen_keys.is_empty() {
                // No generated value to recover, but keys Bastion wrote that the layout no longer
                // places here (for example the control plane's admin keys in a namespace that now
                // runs only data planes) must still be found, so the Secret's re-apply keeps them
                // listed as managed until `prune_stale_secret_keys` removes them.
                if may_hold_prunable_keys(s) {
                    let stale = self.live_stale_keys(tc, s)?;
                    if !stale.is_empty() {
                        stale_keys_in.insert(s.name.to_string(), stale);
                    }
                }
                continue;
            }
            match self.live_owner(tc, "secret", s.name)? {
                LiveOwner::Absent => {
                    // If DeploymentRecord.kubernetes.secretKeys already recorded deployed keys for
                    // this Secret (for example the Secret was accidentally deleted while persistent
                    // data remains), OR if cluster-side prior-use evidence exists for Nexus or
                    // managed PostgreSQL on a fresh runner without local state, still subject its
                    // generated keys to the recovery / BST-6113 check so an unrecoverable
                    // data-coupled credential (`nexusSecretKey`, `postgresPassword`) is never
                    // silently regenerated.
                    let rec_keys = recorded_keys.get(s.name);
                    let mut nexus_prior_use: Option<bool> = None;
                    let mut postgres_prior_use: Option<bool> = None;
                    for (k_name, _, gen_name) in gen_keys {
                        let in_record = rec_keys.is_some_and(|ks| ks.iter().any(|x| x == k_name));
                        let has_recorded_nexus_fp = gen_name == secretplan::NEXUS_SECRET_KEY
                            && (recorded_fps.contains_key(gen_name)
                                || recorded_ext_nexus_fp.is_some());
                        let prev_deployed = if in_record || has_recorded_nexus_fp {
                            true
                        } else if gen_name == secretplan::NEXUS_SECRET_KEY {
                            if let Some(cached) = nexus_prior_use {
                                cached
                            } else {
                                let has_prior = self.nexus_prior_use_in_cluster(
                                    tc,
                                    ns,
                                    lay,
                                    known_pg_without_nexus_pvc_uid.as_deref(),
                                )?;
                                nexus_prior_use = Some(has_prior);
                                has_prior
                            }
                        } else if gen_name == secretplan::POSTGRES_PASSWORD {
                            if let Some(cached) = postgres_prior_use {
                                cached
                            } else {
                                let has_prior = self.postgres_prior_use_in_cluster(tc, ns)?;
                                postgres_prior_use = Some(has_prior);
                                has_prior
                            }
                        } else {
                            false
                        };
                        if prev_deployed {
                            missing_entries.push((
                                s.name.to_string(),
                                k_name.to_string(),
                                gen_name,
                                true,
                            ));
                        }
                    }
                    continue;
                }
                LiveOwner::Foreign(d) => return Err(self.foreign_secret(ns, s.name, &d)),
                LiveOwner::Ours => {}
            }
            let spec = tc.kubectl(&["get", "secret", s.name, "-o", SECRET_DATA_AND_KEYS_FIELDS]);
            let o = self.probe(&spec)?;
            if o.timed_out || !o.success() {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "could not read owned Secret {ns}/{} to reuse its generated credentials: {}",
                        s.name,
                        self.redactor.redact(o.stderr.trim())
                    ),
                ));
            }
            let (data_part, keys_part) = o
                .stdout
                .trim_end_matches(&['\r', '\n'][..])
                .split_once('\t')
                .unwrap_or((o.stdout.trim(), ""));
            // Kubernetes omits `.data` when a Secret has an empty data map, so jsonpath prints an
            // empty field before `\t`; treat blank `.data` as an empty map while still refusing
            // malformed non-empty JSON.
            let data_trimmed = data_part.trim();
            let map: serde_json::Map<String, Value> = if data_trimmed.is_empty() {
                serde_json::Map::new()
            } else {
                serde_json::from_str(data_trimmed).map_err(|_| {
                    BastionError::failure(
                        "BST-6113",
                        format!(
                            "owned Secret {ns}/{} returned unreadable .data; refusing to update Secrets",
                            s.name
                        ),
                    )
                })?
            };
            let live_managed_keys: BTreeSet<&str> = keys_part
                .split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .collect();
            // A key Bastion wrote (it is in the managed-keys annotation) that this layout no longer
            // places in the Secret, for example the control plane's admin keys after a target became
            // data-plane only, must leave the cluster, not linger in a Secret the remaining pods
            // can read. Keys Bastion never managed are left alone.
            let stale: BTreeSet<String> = map
                .keys()
                .filter(|k| live_managed_keys.contains(k.as_str()) && prunable(eff, s, k))
                .cloned()
                .collect();
            if !stale.is_empty() {
                stale_keys_in.insert(s.name.to_string(), stale);
            }
            let url_managed_ann = if s.name == "ferrum-edge-db" || s.name == "ferrum-nexus-db" {
                self.secret_annotation(tc, s.name, MANAGED_DB_URL_ANNOTATION)?
            } else {
                None
            };
            let managed_host_marker = format!("@{}.{ns}.svc:5432/", kubernetes::POSTGRES_RELEASE);
            let rec_for_secret = recorded_keys.get(s.name);
            let mut nexus_prior_use: Option<bool> = None;
            let mut postgres_prior_use: Option<bool> = None;
            for (k_name, src, gen_name) in gen_keys {
                let decoded_nonempty = match map.get(k_name).and_then(Value::as_str) {
                    None => None,
                    Some(raw_b64) if raw_b64.trim().is_empty() => None,
                    Some(raw_b64) => {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(raw_b64)
                            .map_err(|_| {
                                BastionError::failure(
                                    "BST-6113",
                                    format!(
                                        "owned Secret {ns}/{}/{k_name} is not valid base64; refusing to update Secrets",
                                        s.name
                                    ),
                                )
                            })?;
                        let raw_val = String::from_utf8(bytes).map_err(|_| {
                            BastionError::failure(
                                "BST-6113",
                                format!(
                                    "owned Secret {ns}/{}/{k_name} is not valid UTF-8; refusing to update Secrets",
                                    s.name
                                ),
                            )
                        })?;
                        if raw_val.is_empty() {
                            None
                        } else {
                            Some(raw_val)
                        }
                    }
                };
                let Some(raw_val) = decoded_nonempty else {
                    let has_recorded_nexus_fp = gen_name == secretplan::NEXUS_SECRET_KEY
                        && (recorded_fps.contains_key(gen_name) || recorded_ext_nexus_fp.is_some());
                    let mut prev_deployed = live_managed_keys.contains(k_name)
                        || rec_for_secret.is_some_and(|ks| ks.iter().any(|x| x == k_name))
                        || has_recorded_nexus_fp;
                    if !prev_deployed {
                        if gen_name == secretplan::NEXUS_SECRET_KEY {
                            prev_deployed = if let Some(cached) = nexus_prior_use {
                                cached
                            } else {
                                let has_prior = self.nexus_prior_use_in_cluster(
                                    tc,
                                    ns,
                                    lay,
                                    known_pg_without_nexus_pvc_uid.as_deref(),
                                )?;
                                nexus_prior_use = Some(has_prior);
                                has_prior
                            };
                        } else if gen_name == secretplan::POSTGRES_PASSWORD {
                            prev_deployed = if let Some(cached) = postgres_prior_use {
                                cached
                            } else {
                                let has_prior = self.postgres_prior_use_in_cluster(tc, ns)?;
                                postgres_prior_use = Some(has_prior);
                                has_prior
                            };
                        }
                    }
                    missing_entries.push((
                        s.name.to_string(),
                        k_name.to_string(),
                        gen_name,
                        prev_deployed,
                    ));
                    continue;
                };
                let raw_sv = SecretValue::new(raw_val.clone());
                self.redactor.add_secret(&raw_sv);
                let val = match src {
                    KeySource::ManagedDatabaseUrl { .. } => {
                        // A live owned URL Secret whose provenance is explicitly referenced
                        // (`managed-db-url=false`) or whose host is not the in-cluster managed
                        // PostgreSQL Service holds an external database URL, NOT Bastion's managed
                        // PostgreSQL password. Exclude it from password recovery and mark the
                        // Secret for update so transitioning to managed PostgreSQL never leaves
                        // workloads pointed at the external server or steals its password.
                        let is_external_url = url_managed_ann.as_deref() == Some("false")
                            || !raw_val.contains(&managed_host_marker);
                        if is_external_url {
                            let prev_deployed = if let Some(cached) = postgres_prior_use {
                                cached
                            } else {
                                let has_prior = self.postgres_prior_use_in_cluster(tc, ns)?;
                                postgres_prior_use = Some(has_prior);
                                has_prior
                            };
                            missing_entries.push((
                                s.name.to_string(),
                                k_name.to_string(),
                                gen_name,
                                prev_deployed,
                            ));
                            continue;
                        }
                        let pw = raw_val
                            .strip_prefix("postgres://postgres:")
                            .and_then(|rest| rest.split_once(&managed_host_marker).map(|(pw, _)| pw))
                            .filter(|pw| !pw.is_empty())
                            .ok_or_else(|| {
                                BastionError::failure(
                                    "BST-6113",
                                    format!(
                                        "owned Secret {ns}/{}/{k_name} does not match managed database URL format; refusing to update Secrets",
                                        s.name
                                    ),
                                )
                            })?;
                        let sv = SecretValue::new(pw.to_string());
                        self.redactor.add_secret(&sv);
                        sv
                    }
                    _ => raw_sv,
                };
                let loc = format!("{ns}/{}/{k_name}", s.name);
                if let Some((prev_val, prev_loc)) = found.get(gen_name) {
                    if prev_val.expose() != val.expose() {
                        return Err(BastionError::failure(
                            "BST-6113",
                            format!(
                                "owned Secrets {prev_loc} and {loc} disagree on generated secret {gen_name}; refusing to update Secrets while existing copies diverge"
                            ),
                        )
                        .with_hint(
                            "align or delete the divergent Secret in the namespace and rerun deploy",
                        ));
                    }
                } else {
                    found.insert(gen_name.to_string(), (val, loc));
                }
            }
        }
        // Any missing key that was previously deployed AND cannot be recovered from another owned
        // Secret or a local generated.env value cryptographically bound to THIS target fails closed
        // (BST-6113) instead of silently rotating live credentials or injecting another target's
        // local value. A local generated.env entry is accepted ONLY when its SHA-256 matches the
        // target's recorded fingerprint (from `ferrum-nexus-key-marker` or this target's own
        // `DeploymentRecord.kubernetes.secretFingerprints`); key names alone are never sufficient.
        let mut cached_marker_fp: Option<Option<String>> = None;
        let mut cached_cm_eso_fp: Option<Option<String>> = None;
        // Before accepting a live recovered generated `nexusSecretKey` (e.g. from a Secret-only
        // restore that preserved ownership labels but restored the wrong key), verify it against
        // any existing target-bound fingerprint in `ferrum-nexus-key-marker`, `ferrum-bastion-target`,
        // or `DeploymentRecord` so redeploy never silently overwrites any recovery fingerprint with
        // a mismatched key.
        if let Some((live_val, live_loc)) = found.get(secretplan::NEXUS_SECRET_KEY) {
            let live_fp = format!(
                "sha256:{}",
                crate::util::sha256_hex(live_val.expose().as_bytes())
            );
            let marker_fp = self.nexus_key_marker_fingerprint(tc, ns)?;
            cached_marker_fp = Some(marker_fp);
            let cm_fp = self.target_binding_eso_metadata(tc)?.fingerprint;
            cached_cm_eso_fp = Some(cm_fp);
            if let Some(exp) = cached_marker_fp.as_ref().and_then(|o| o.as_deref())
                && exp != live_fp
            {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "owned Secret {live_loc} holds a nexusSecretKey that does not match the fingerprint recorded in ConfigMap {ns}/{} for target {}; refusing to accept the mismatched Secret or overwrite the recorded recovery fingerprint",
                        kubernetes::NEXUS_KEY_MARKER_CM,
                        tc.target.name
                    ),
                )
                .with_hint(
                    "restore the ferrum-nexus-credentials Secret matching the Nexus database, or delete the mismatched Secret to recover from the state directory that deployed this target",
                ));
            }
            if let Some(exp) = cached_cm_eso_fp.as_ref().and_then(|o| o.as_deref())
                && exp != live_fp
            {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "owned Secret {live_loc} holds a nexusSecretKey that does not match nexusEsoFingerprint recorded in ConfigMap {ns}/{} for target {}; refusing to accept the mismatched Secret",
                        kubernetes::TARGET_BINDING_CM,
                        tc.target.name
                    ),
                )
                .with_hint(
                    "restore the ferrum-nexus-credentials Secret matching the Nexus database, or supply the original nexusSecretKey value",
                ));
            }
            if let Some(exp) = recorded_fps.get(secretplan::NEXUS_SECRET_KEY)
                && exp != &live_fp
            {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "owned Secret {live_loc} holds a nexusSecretKey that does not match the fingerprint recorded in the deployment record for target {}; refusing to accept the mismatched Secret or overwrite the recorded recovery fingerprint",
                        tc.target.name
                    ),
                )
                .with_hint(
                    "restore the ferrum-nexus-credentials Secret matching the Nexus database, or delete the mismatched Secret to recover from the state directory that deployed this target",
                ));
            }
            if let Some(exp) = recorded_ext_nexus_fp.as_deref()
                && exp != live_fp
            {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "owned Secret {live_loc} holds a nexusSecretKey that does not match the previously deployed external key fingerprint recorded in the deployment record for target {}; refusing to accept the mismatched Secret or overwrite the recorded recovery fingerprint",
                        tc.target.name
                    ),
                )
                .with_hint(
                    "restore the ferrum-nexus-credentials Secret matching the Nexus database, or supply the original nexusSecretKey value",
                ));
            }
        }
        for (secret_name, k_name, gen_name, prev_deployed) in missing_entries {
            if prev_deployed && !found.contains_key(gen_name) {
                let local_val = self.resolver.store.get_generated(gen_name)?;
                let local_ok = match local_val {
                    None => false,
                    Some(sv) => {
                        self.redactor.add_secret(&sv);
                        let actual_fp =
                            format!("sha256:{}", crate::util::sha256_hex(sv.expose().as_bytes()));
                        let expected_fps: Vec<&str> = if gen_name == secretplan::NEXUS_SECRET_KEY {
                            let marker_fp = match &cached_marker_fp {
                                Some(fp) => fp.as_deref(),
                                None => {
                                    let fp = self.nexus_key_marker_fingerprint(tc, ns)?;
                                    cached_marker_fp = Some(fp);
                                    cached_marker_fp.as_ref().and_then(|o| o.as_deref())
                                }
                            };
                            let cm_fp = match &cached_cm_eso_fp {
                                Some(fp) => fp.as_deref(),
                                None => {
                                    let fp = self.target_binding_eso_metadata(tc)?.fingerprint;
                                    cached_cm_eso_fp = Some(fp);
                                    cached_cm_eso_fp.as_ref().and_then(|o| o.as_deref())
                                }
                            };
                            let mut fps = Vec::new();
                            if let Some(fp) = marker_fp {
                                fps.push(fp);
                            }
                            if let Some(fp) = cm_fp {
                                fps.push(fp);
                            }
                            if let Some(fp) = recorded_fps.get(gen_name).map(String::as_str) {
                                fps.push(fp);
                            }
                            if let Some(fp) = recorded_ext_nexus_fp.as_deref() {
                                fps.push(fp);
                            }
                            fps
                        } else {
                            recorded_fps
                                .get(gen_name)
                                .map(String::as_str)
                                .into_iter()
                                .collect()
                        };
                        if expected_fps.is_empty() {
                            false
                        } else if expected_fps.iter().all(|exp| *exp == actual_fp) {
                            true
                        } else {
                            return Err(BastionError::failure(
                                "BST-6113",
                                format!(
                                    "local generated secret {gen_name} in this state directory does not match every fingerprint recorded for target {}: refusing to replace {ns}/{secret_name}/{k_name} with a conflicting credential",
                                    tc.target.name
                                ),
                            )
                            .with_hint(
                                "restore the missing Secret from backup, or run from the state directory that deployed this target",
                            ));
                        }
                    }
                };
                if !local_ok {
                    let hint = if gen_name == secretplan::NEXUS_SECRET_KEY {
                        "restore the missing Secret or key from backup, run from the state directory that deployed this target, or if enabling Nexus for the first time against an existing PostgreSQL volume from a fresh runner supply nexusSecretKey via an explicit external secret reference"
                    } else {
                        "restore the missing Secret or key from backup, or run from the state directory that deployed this target"
                    };
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "owned Secret {ns}/{secret_name} is missing previously deployed generated key '{k_name}' ({gen_name}), and no copy bound to target {} (matching its recorded fingerprint) could be recovered from another owned Secret or local state; refusing to silently regenerate it",
                            tc.target.name
                        ),
                    )
                    .with_hint(hint));
                }
            }
            missing_keys_in.insert(secret_name);
        }
        Ok(RecoveredK8sSecrets {
            values: found.into_iter().map(|(k, (v, _))| (k, v)).collect(),
            missing_keys_in,
            stale_keys_in,
        })
    }

    /// Whether this Kubernetes layout manages `ferrum-nexus-credentials` with a Bastion-generated
    /// `nexusSecretKey`.
    fn uses_generated_nexus_key(&self, lay: &kubernetes::Layout) -> bool {
        matches!(
            self.ctx.eff.secrets.get(secretplan::NEXUS_SECRET_KEY),
            Some(SecretRef::Generate(_))
        ) && lay.secrets.iter().any(|s| {
            s.mode == K8sSecretMode::Managed
                && s.keys
                    .iter()
                    .any(|k| matches!(k.source, KeySource::Secret(secretplan::NEXUS_SECRET_KEY)))
        })
    }

    /// Cluster-side prior-use check for Ferrum Nexus when `ferrum-nexus-credentials` is absent
    /// and local `DeploymentRecord.kubernetes.secretKeys` has no entry (e.g. a fresh CI runner).
    /// Returns `Ok(true)` if the durable `ferrum-nexus-key-marker` ConfigMap (covers SQLite,
    /// managed PostgreSQL, and referenced PostgreSQL), the `ferrum-nexus` Helm release, an owned
    /// `ferrum-nexus-db` Secret, any Nexus data PVC, OR (when Nexus uses managed PostgreSQL) an
    /// existing `ferrum-postgres` release or PostgreSQL PVC exists in `ns`, UNLESS affirmative
    /// live cluster evidence proves the PostgreSQL claim is the exact unmodified Edge-only claim
    /// created by this state directory (matching recorded PVC UID, owned PVC and release, owned
    /// `StatefulSet/ferrum-postgres` whose `BASTION_DATABASES` does not contain `nexus`).
    fn nexus_prior_use_in_cluster(
        &self,
        tc: &TargetCtx,
        ns: &str,
        lay: &kubernetes::Layout,
        known_pg_without_nexus_pvc_uid: Option<&str>,
    ) -> Result<bool> {
        if self.target_binding_eso_metadata(tc)?.fingerprint.is_some() {
            return Ok(true);
        }
        match self.live_owner(tc, "configmap", kubernetes::NEXUS_KEY_MARKER_CM) {
            Ok(LiveOwner::Ours) => return Ok(true),
            Ok(LiveOwner::Foreign(d)) => {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "ConfigMap {ns}/{} exists without this stack environment's ownership labels ({d}) while ferrum-nexus-credentials is absent; refusing to silently regenerate nexusSecretKey",
                        kubernetes::NEXUS_KEY_MARKER_CM
                    ),
                ));
            }
            Ok(LiveOwner::Absent) => {}
            Err(e) => {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "could not check ConfigMap {ns}/{} while ferrum-nexus-credentials is absent: {}",
                        kubernetes::NEXUS_KEY_MARKER_CM,
                        e.message
                    ),
                ));
            }
        }
        let releases = self
            .helm_releases(tc, "^ferrum-nexus$", false)
            .map_err(|e| {
                BastionError::failure(
                    "BST-6113",
                    format!(
                        "could not check for an existing ferrum-nexus release in {ns} while ferrum-nexus-credentials is absent: {}",
                        e.message
                    ),
                )
            })?;
        if !releases.is_empty() {
            return Ok(true);
        }
        if matches!(
            self.live_owner(tc, "secret", "ferrum-nexus-db")?,
            LiveOwner::Ours
        ) {
            return Ok(true);
        }
        let pvcs = self.list_pvcs_with_instance(tc).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "could not check for existing ferrum-nexus PVCs in {ns} while ferrum-nexus-credentials is absent: {}",
                    e.message
                ),
            )
        })?;
        if pvcs
            .iter()
            .any(|(n, inst)| inst == "ferrum-nexus" || n.contains("ferrum-nexus"))
        {
            return Ok(true);
        }
        let uses_managed_pg = lay.secrets.iter().any(|s| {
            s.name == "ferrum-nexus-db"
                && s.keys
                    .iter()
                    .any(|k| matches!(k.source, KeySource::ManagedDatabaseUrl { .. }))
        });
        if uses_managed_pg {
            let pg_pvcs: Vec<&str> = pvcs
                .iter()
                .filter(|(n, inst)| inst == "ferrum-postgres" || n.contains("ferrum-postgres"))
                .map(|(n, _)| n.as_str())
                .collect();
            let pg_releases = self
                .helm_releases(tc, "^ferrum-postgres$", false)
                .map_err(|e| {
                    BastionError::failure(
                        "BST-6113",
                        format!(
                            "could not check for an existing ferrum-postgres release in {ns} while ferrum-nexus-credentials is absent: {}",
                            e.message
                        ),
                    )
                })?;
            if !pg_pvcs.is_empty() || !pg_releases.is_empty() {
                if let Some(expected_uid) = known_pg_without_nexus_pvc_uid {
                    let single_expected_pvc = pg_pvcs == ["data-ferrum-postgres-0"];
                    let owned_pg_rel = !self
                        .helm_releases(tc, "^ferrum-postgres$", true)
                        .map_err(|e| {
                            BastionError::failure(
                                "BST-6113",
                                format!(
                                    "could not verify ferrum-postgres release ownership in {ns}: {}",
                                    e.message
                                ),
                            )
                        })?
                        .is_empty();
                    let live_uid = self.owned_pvc_uid(tc, "data-ferrum-postgres-0")?;
                    let live_dbs = self.owned_postgres_statefulset_databases(tc)?;
                    let verified_pre_nexus_pg = single_expected_pvc
                        && owned_pg_rel
                        && live_uid.as_deref() == Some(expected_uid)
                        && live_dbs.as_ref().is_some_and(|dbs| {
                            !dbs.is_empty() && !dbs.iter().any(|d| d == "nexus")
                        })
                        && self.owned_postgres_has_database(tc, "nexus")? == Some(false);
                    if verified_pre_nexus_pg {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Return the Kubernetes `.metadata.uid` of `pvc_name` iff it exists and carries this stack
    /// environment's ownership labels; `Ok(None)` when absent or foreign.
    pub fn owned_pvc_uid(&self, tc: &TargetCtx, pvc_name: &str) -> Result<Option<String>> {
        if !matches!(self.live_owner(tc, "pvc", pvc_name)?, LiveOwner::Ours) {
            return Ok(None);
        }
        let spec = tc.kubectl(&[
            "get",
            "pvc",
            pvc_name,
            "--ignore-not-found",
            "-o",
            "jsonpath={.metadata.uid}",
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "could not read uid of PVC {pvc_name}: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let uid = out.stdout.trim();
        Ok((!uid.is_empty()).then(|| uid.to_string()))
    }

    /// Read the non-secret `BASTION_DATABASES` env var from owned `StatefulSet/ferrum-postgres`.
    /// Returns `Ok(None)` when absent, foreign, or unset.
    fn owned_postgres_statefulset_databases(&self, tc: &TargetCtx) -> Result<Option<Vec<String>>> {
        if !matches!(
            self.live_owner(tc, "statefulset", kubernetes::POSTGRES_RELEASE)?,
            LiveOwner::Ours
        ) {
            return Ok(None);
        }
        let spec = tc.kubectl(&[
            "get",
            "statefulset",
            kubernetes::POSTGRES_RELEASE,
            "--ignore-not-found",
            "-o",
            r#"jsonpath={.spec.template.spec.containers[0].env[?(@.name=="BASTION_DATABASES")].value}"#,
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "could not read BASTION_DATABASES from StatefulSet/{}: {}",
                    kubernetes::POSTGRES_RELEASE,
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let dbs: Vec<String> = out.stdout.split_whitespace().map(str::to_string).collect();
        Ok((!dbs.is_empty()).then_some(dbs))
    }

    /// Affirmatively query the running owned PostgreSQL pod (`pod/ferrum-postgres-0`) catalog
    /// (`pg_database`) for `db`. Returns:
    /// - `Ok(Some(false))` ONLY when `pod/ferrum-postgres-0` is owned by this stack environment
    ///   and `psql` exits 0 with empty output (affirmatively confirming `db` does not exist);
    /// - `Ok(Some(true))` when `psql` returns non-empty output (the database exists);
    /// - `Ok(None)` when the pod is absent/foreign, `db` is invalid, or the query fails (callers
    ///   fail closed).
    fn owned_postgres_has_database(&self, tc: &TargetCtx, db: &str) -> Result<Option<bool>> {
        if db.is_empty()
            || !db
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            return Ok(None);
        }
        if !matches!(
            self.live_owner(tc, "pod", "ferrum-postgres-0")?,
            LiveOwner::Ours
        ) {
            return Ok(None);
        }
        let sql = format!("SELECT 1 FROM pg_database WHERE datname = '{db}'");
        let spec = tc.kubectl(&[
            "exec",
            "pod/ferrum-postgres-0",
            "-c",
            "postgres",
            "--",
            "psql",
            "-v",
            "ON_ERROR_STOP=1",
            "--username",
            "postgres",
            "--dbname",
            "postgres",
            "-tAc",
            &sql,
        ]);
        let Ok(out) = self.probe(&spec) else {
            return Ok(None);
        };
        if out.timed_out || !out.success() {
            return Ok(None);
        }
        Ok(Some(!out.stdout.trim().is_empty()))
    }

    /// Verify that `password` authenticates as role `postgres` via password authentication
    /// (`PGREQUIREAUTH=scram-sha-256,md5,password`) against owned `pod/ferrum-postgres-0`'s
    /// non-loopback pod IP (so `postgres:alpine`'s default loopback `trust` rule never bypasses
    /// password verification), passing the password only on standard input (never argv).
    fn owned_postgres_accepts_password(
        &self,
        tc: &TargetCtx,
        password: &SecretValue,
    ) -> Result<bool> {
        if password.expose().contains(['\n', '\r']) {
            return Ok(false);
        }
        if !matches!(
            self.live_owner(tc, "pod", "ferrum-postgres-0")?,
            LiveOwner::Ours
        ) {
            return Ok(false);
        }
        let ip_spec = tc.kubectl(&[
            "get",
            "pod",
            "ferrum-postgres-0",
            "--ignore-not-found",
            "-o",
            "jsonpath={.status.podIP}",
        ]);
        let ip_out = self.probe(&ip_spec)?;
        if ip_out.timed_out || !ip_out.success() {
            return Ok(false);
        }
        let pod_ip = ip_out.stdout.trim();
        let Ok(parsed_ip) = pod_ip.parse::<std::net::IpAddr>() else {
            return Ok(false);
        };
        if parsed_ip.is_loopback() {
            return Ok(false);
        }
        let mut stdin_bytes = password.expose().as_bytes().to_vec();
        stdin_bytes.push(b'\n');
        let spec = tc
            .kubectl(&[
                "exec",
                "-i",
                "pod/ferrum-postgres-0",
                "-c",
                "postgres",
                "--",
                "/bin/sh",
                "-ec",
                "IFS= read -r PGPASSWORD; export PGPASSWORD PGREQUIREAUTH=scram-sha-256,md5,password; exec psql -w -v ON_ERROR_STOP=1 -h \"$1\" -p 5432 -U postgres -d postgres -tAc 'SELECT 1'",
                "--",
                pod_ip,
            ])
            .stdin(stdin_bytes)
            .sensitive();
        let out = self.probe(&spec)?;
        Ok(!out.timed_out && out.success() && out.stdout.trim() == "1")
    }

    /// Return the Kubernetes Secret name currently referenced by an owned `Deployment/ferrum-nexus`
    /// for `NEXUS_SECRET_KEY` (`valueFrom.secretKeyRef.name`), or `Ok(None)` when no owned
    /// `Deployment/ferrum-nexus` exists. Fails closed with `BST-6113` if reading the Deployment
    /// fails.
    pub fn owned_nexus_deployment_secret_key_secret(
        &self,
        tc: &TargetCtx,
    ) -> Result<Option<String>> {
        if !matches!(
            self.live_owner(tc, "deployment", "ferrum-nexus")?,
            LiveOwner::Ours
        ) {
            return Ok(None);
        }
        let spec = tc.kubectl(&[
            "get",
            "deployment",
            "ferrum-nexus",
            "--ignore-not-found",
            "-o",
            "jsonpath={.spec.template.spec.containers[*].env[?(@.name==\"NEXUS_SECRET_KEY\")].valueFrom.secretKeyRef.name}",
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "could not inspect Deployment/ferrum-nexus NEXUS_SECRET_KEY secret reference: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        Ok(out.stdout.split_whitespace().next().map(str::to_string))
    }

    /// Return `Ok(true)` iff an owned `Deployment/ferrum-nexus` exists in the target namespace and
    /// its pod template references `secret_name` via `valueFrom.secretKeyRef.name` (e.g.
    /// `NEXUS_DB_URL` -> `ferrum-nexus-db`). Fails closed with `BST-6113` if reading the Deployment
    /// fails so an interrupted database switch never skips recording referenced storage.
    fn owned_nexus_deployment_consumes_secret(
        &self,
        tc: &TargetCtx,
        secret_name: &str,
    ) -> Result<bool> {
        if !matches!(
            self.live_owner(tc, "deployment", "ferrum-nexus")?,
            LiveOwner::Ours
        ) {
            return Ok(false);
        }
        let spec = tc.kubectl(&[
            "get",
            "deployment",
            "ferrum-nexus",
            "--ignore-not-found",
            "-o",
            "jsonpath={.spec.template.spec.containers[*].env[*].valueFrom.secretKeyRef.name}",
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "could not inspect Deployment/ferrum-nexus secret references: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        Ok(out.stdout.split_whitespace().any(|n| n == secret_name))
    }

    /// Durably record Nexus database storage `mode` into BOTH `ferrum-nexus-key-marker` (when
    /// `create_marker_fp` is `Some`, `force_create_marker` is `true`, OR an owned
    /// `ferrum-nexus-key-marker` already exists in `ns`, e.g. after migrating from `generate` to
    /// an external source) and `DeploymentRecord.kubernetes`. Returns the merged marker storage if
    /// a marker was written/updated. Fails closed if either persistence step errors.
    #[allow(clippy::too_many_arguments)]
    fn record_nexus_storage_durable(
        &self,
        tc: &TargetCtx,
        ns: &str,
        mode: &str,
        create_marker_fp: Option<&str>,
        force_create_marker: bool,
        preserve_existing_unknown: bool,
        recovered_existing_key: bool,
    ) -> Result<Option<String>> {
        let should_write_marker = create_marker_fp.is_some()
            || force_create_marker
            || matches!(
                self.live_owner(tc, "configmap", kubernetes::NEXUS_KEY_MARKER_CM)?,
                LiveOwner::Ours
            );
        let merged_st = if should_write_marker {
            let (_, st) = self.ensure_nexus_key_marker(
                tc,
                ns,
                create_marker_fp,
                Some(mode),
                preserve_existing_unknown,
                recovered_existing_key,
            )?;
            st
        } else {
            None
        };
        if let Some(mut rec) = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )? && let Some(k) = rec.kubernetes.as_mut()
        {
            k.add_nexus_storage(merged_st.as_deref().unwrap_or(mode));
            k.nexus_storage_pending = false;
            rec.save(self.ctx.state)?;
        }
        Ok(merged_st)
    }

    /// Guard replacing an established Nexus master encryption key (`nexusSecretKey`) when the
    /// current stack supplies it from an external source (`file:`, `env:`, cloud/Vault/SOPS) into a
    /// Bastion-managed `ferrum-nexus-credentials` Secret. Validates the resolved key's SHA-256
    /// fingerprint against `ferrum-nexus-key-marker`, `DeploymentRecord` (both generated and
    /// external fingerprints), and live owned `ferrum-nexus-credentials`, failing closed with
    /// `BST-6113` on mismatch, malformed live data, or missing live Secret + missing fingerprints
    /// while Nexus prior use exists. Allows source migrations and recovery when the exact key
    /// value matches.
    fn verify_external_nexus_secret_key_change(
        &self,
        tc: &TargetCtx,
        lay: &kubernetes::Layout,
    ) -> Result<()> {
        let has_managed_nexus_creds = lay
            .secrets
            .iter()
            .any(|s| s.name == "ferrum-nexus-credentials" && s.mode == K8sSecretMode::Managed);
        if !has_managed_nexus_creds || self.uses_generated_nexus_key(lay) {
            return Ok(());
        }
        let ns = lay.namespace.as_str();
        let incoming = self
            .resolver
            .secret(self.ctx.eff, secretplan::NEXUS_SECRET_KEY)?;
        let incoming_fp = format!(
            "sha256:{}",
            crate::util::sha256_hex(incoming.expose().as_bytes())
        );
        let marker_fp = self.nexus_key_marker_fingerprint(tc, ns)?;
        if let Some(exp) = marker_fp.as_deref()
            && exp != incoming_fp
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to overwrite Secret {ns}/ferrum-nexus-credentials: externally sourced nexusSecretKey does not match the fingerprint recorded in ConfigMap {ns}/{} for target {}",
                    kubernetes::NEXUS_KEY_MARKER_CM,
                    tc.target.name
                ),
            )
            .with_hint(
                "supply the existing nexusSecretKey value when migrating to an external source; rotating nexusSecretKey breaks decryption of existing Nexus settings",
            ));
        }
        let cm_eso_fp = self.target_binding_eso_metadata(tc)?.fingerprint;
        if let Some(exp) = cm_eso_fp.as_deref()
            && exp != incoming_fp
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to overwrite Secret {ns}/ferrum-nexus-credentials: externally sourced nexusSecretKey does not match nexusEsoFingerprint recorded in ConfigMap {ns}/{} for target {}",
                    kubernetes::TARGET_BINDING_CM,
                    tc.target.name
                ),
            )
            .with_hint(
                "supply the existing nexusSecretKey value when migrating away from External Secrets Operator; rotating nexusSecretKey breaks decryption of existing Nexus settings",
            ));
        }
        let prev_k8s = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )?
        .and_then(|r| r.kubernetes);
        let gen_record_fp = prev_k8s.as_ref().and_then(|k| {
            k.secret_fingerprints
                .get(secretplan::NEXUS_SECRET_KEY)
                .cloned()
        });
        if let Some(exp) = gen_record_fp.as_deref()
            && exp != incoming_fp
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to overwrite Secret {ns}/ferrum-nexus-credentials: externally sourced nexusSecretKey does not match the fingerprint recorded in the deployment record for target {}",
                    tc.target.name
                ),
            )
            .with_hint(
                "supply the existing nexusSecretKey value when migrating to an external source; rotating nexusSecretKey breaks decryption of existing Nexus settings",
            ));
        }
        let ext_record_fp = prev_k8s
            .as_ref()
            .and_then(|k| k.external_nexus_key_fingerprint.clone());
        if let Some(exp) = ext_record_fp.as_deref()
            && exp != incoming_fp
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to overwrite Secret {ns}/ferrum-nexus-credentials: externally sourced nexusSecretKey does not match the previously deployed key fingerprint recorded for target {}",
                    tc.target.name
                ),
            )
            .with_hint(
                "supply the existing nexusSecretKey value; rotating nexusSecretKey breaks decryption of existing Nexus settings",
            ));
        }
        let known_pg_uid = known_pg_without_nexus_pvc_uid(prev_k8s.as_ref());
        let has_trusted_fp = marker_fp.is_some()
            || cm_eso_fp.is_some()
            || gen_record_fp.is_some()
            || ext_record_fp.is_some();
        let rec_deployed_secret_key = prev_k8s.as_ref().is_some_and(|k| {
            k.secret_keys
                .get("ferrum-nexus-credentials")
                .is_some_and(|ks| ks.iter().any(|x| x == "secret-key"))
        });
        match self.live_owner(tc, "secret", "ferrum-nexus-credentials")? {
            LiveOwner::Foreign(d) => {
                return Err(self.foreign_secret(ns, "ferrum-nexus-credentials", &d));
            }
            LiveOwner::Ours => {
                let spec = tc
                    .kubectl(&[
                        "get",
                        "secret",
                        "ferrum-nexus-credentials",
                        "-o",
                        "jsonpath={.data.secret-key}",
                    ])
                    .sensitive();
                let out = self.probe(&spec)?;
                if out.timed_out || !out.success() {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "could not read owned Secret {ns}/ferrum-nexus-credentials before updating Nexus credentials: {}",
                            self.redactor.redact(out.stderr.trim())
                        ),
                    ));
                }
                let raw_b64 = out.stdout.trim();
                let live_key_opt = if !raw_b64.is_empty() {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(raw_b64)
                        .map_err(|_| {
                            BastionError::failure(
                                "BST-6113",
                                format!(
                                    "owned Secret {ns}/ferrum-nexus-credentials/secret-key is not valid base64; refusing to overwrite Nexus credentials"
                                ),
                            )
                        })?;
                    let live_key = String::from_utf8(bytes).map_err(|_| {
                        BastionError::failure(
                            "BST-6113",
                            format!(
                                "owned Secret {ns}/ferrum-nexus-credentials/secret-key is not valid UTF-8; refusing to overwrite Nexus credentials"
                            ),
                        )
                    })?;
                    (!live_key.is_empty()).then_some(live_key)
                } else {
                    None
                };
                if let Some(live_key) = live_key_opt {
                    let live_sv = SecretValue::new(live_key);
                    self.redactor.add_secret(&live_sv);
                    let live_fp = format!(
                        "sha256:{}",
                        crate::util::sha256_hex(live_sv.expose().as_bytes())
                    );
                    if live_fp != incoming_fp
                        && (has_trusted_fp
                            || rec_deployed_secret_key
                            || self.nexus_prior_use_in_cluster(
                                tc,
                                ns,
                                lay,
                                known_pg_uid.as_deref(),
                            )?)
                    {
                        return Err(BastionError::failure(
                            "BST-6113",
                            format!(
                                "refusing to replace nexusSecretKey in owned Secret {ns}/ferrum-nexus-credentials while Nexus release or data exists for target {}",
                                tc.target.name
                            ),
                        )
                        .with_hint(
                            "supply the existing nexusSecretKey value when migrating to an external source; rotating nexusSecretKey breaks decryption of existing Nexus settings",
                        ));
                    }
                } else if !has_trusted_fp
                    && (rec_deployed_secret_key
                        || self.nexus_prior_use_in_cluster(tc, ns, lay, known_pg_uid.as_deref())?)
                {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "owned Secret {ns}/ferrum-nexus-credentials is missing secret-key while Nexus prior use exists and no target fingerprint is available to verify the externally sourced nexusSecretKey"
                        ),
                    )
                    .with_hint(
                        "restore the original ferrum-nexus-credentials Secret (or run from the state directory that deployed this target so Bastion can verify the key fingerprint)",
                    ));
                }
            }
            LiveOwner::Absent => {
                if !has_trusted_fp
                    && (rec_deployed_secret_key
                        || self.nexus_prior_use_in_cluster(tc, ns, lay, known_pg_uid.as_deref())?)
                {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "Secret {ns}/ferrum-nexus-credentials is absent while Nexus prior use exists and no target fingerprint is available to verify the externally sourced nexusSecretKey"
                        ),
                    )
                    .with_hint(
                        "restore the original ferrum-nexus-credentials Secret (or run from the state directory that deployed this target so Bastion can verify the key fingerprint)",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Read and validate `secret-key` from a customer-managed (`kubernetes:`) Secret for Nexus,
    /// enforcing the 32-character minimum (`BST-6112`) even on first use and verifying it against
    /// every established target-bound fingerprint (`ferrum-nexus-key-marker`, `DeploymentRecord`,
    /// live owned `ferrum-nexus-credentials`, and the Secret currently referenced by owned
    /// `Deployment/ferrum-nexus`) BEFORE upgrading Nexus. Returns the verified `"sha256:<hex>"`
    /// fingerprint so `DeploymentRecord` retains it for subsequent deploys and migrations.
    fn verify_adopted_nexus_secret_key(
        &self,
        tc: &TargetCtx,
        ns: &str,
        lay: &kubernetes::Layout,
        secret_name: &str,
    ) -> Result<String> {
        let mut expected_fps: Vec<String> = Vec::new();
        if let Some(fp) = self.nexus_key_marker_fingerprint(tc, ns)? {
            expected_fps.push(fp);
        }
        if let Some(fp) = self.target_binding_eso_metadata(tc)?.fingerprint {
            expected_fps.push(fp);
        }
        let prev_k8s = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )?
        .and_then(|r| r.kubernetes);
        let known_pg_uid = known_pg_without_nexus_pvc_uid(prev_k8s.as_ref());
        if let Some(k) = prev_k8s.as_ref() {
            if let Some(fp) = k.secret_fingerprints.get(secretplan::NEXUS_SECRET_KEY) {
                expected_fps.push(fp.clone());
            }
            if let Some(fp) = k.external_nexus_key_fingerprint.as_ref() {
                expected_fps.push(fp.clone());
            }
        }
        let read_secret_key_fp = |sec: &str, context: &str| -> Result<Option<(String, String)>> {
            let spec = tc
                .kubectl(&["get", "secret", sec, "-o", "jsonpath={.data.secret-key}"])
                .sensitive();
            let out = self.probe(&spec)?;
            if out.timed_out || !out.success() {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "could not read secret-key from Secret {ns}/{sec} {context}: {}",
                        self.redactor.redact(out.stderr.trim())
                    ),
                ));
            }
            let raw_b64 = out.stdout.trim();
            if raw_b64.is_empty() {
                return Ok(None);
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(raw_b64)
                .map_err(|_| {
                    BastionError::failure(
                        "BST-6113",
                        format!("Secret {ns}/{sec}/secret-key is not valid base64 ({context})"),
                    )
                })?;
            let val = String::from_utf8(bytes).map_err(|_| {
                BastionError::failure(
                    "BST-6113",
                    format!("Secret {ns}/{sec}/secret-key is not valid UTF-8 ({context})"),
                )
            })?;
            if val.is_empty() {
                return Ok(None);
            }
            let sv = SecretValue::new(val);
            self.redactor.add_secret(&sv);
            let fp = format!("sha256:{}", crate::util::sha256_hex(sv.expose().as_bytes()));
            Ok(Some((sv.expose().to_string(), fp)))
        };
        if secret_name != "ferrum-nexus-credentials"
            && matches!(
                self.live_owner(tc, "secret", "ferrum-nexus-credentials")?,
                LiveOwner::Ours
            )
            && let Some((_, fp)) = read_secret_key_fp(
                "ferrum-nexus-credentials",
                &format!("before switching to adopted Secret {ns}/{secret_name}"),
            )?
        {
            expected_fps.push(fp);
        }
        let live_dep_secret = self.owned_nexus_deployment_secret_key_secret(tc)?;
        let same_live_dep_secret = live_dep_secret.as_deref() == Some(secret_name);
        if let Some(current_sec) = live_dep_secret.as_deref()
            && current_sec != secret_name
            && current_sec != "ferrum-nexus-credentials"
        {
            let Some((_, fp)) = read_secret_key_fp(
                current_sec,
                &format!(
                    "currently mounted by Deployment/ferrum-nexus before switching to {ns}/{secret_name}"
                ),
            )?
            else {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "Secret {ns}/{current_sec} currently referenced by Deployment/ferrum-nexus is missing secret-key; refusing unverified switch to {ns}/{secret_name}"
                    ),
                ));
            };
            expected_fps.push(fp);
        }
        let Some((adopted_key, adopted_fp)) = read_secret_key_fp(
            secret_name,
            "to validate adopted Nexus master encryption key",
        )?
        else {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "adopted Secret {ns}/{secret_name} is missing or has an empty secret-key; Ferrum Nexus requires NEXUS_SECRET_KEY (at least 32 characters)"
                ),
            )
            .with_hint(
                "populate secret-key in the adopted Secret with a valid NEXUS_SECRET_KEY value (matching the original key if Nexus data already exists)",
            ));
        };
        validate_nexus_key_length(
            &format!("Secret {ns}/{secret_name}/secret-key"),
            &adopted_key,
        )?;
        if expected_fps.is_empty()
            && !same_live_dep_secret
            && self.nexus_prior_use_in_cluster(tc, ns, lay, known_pg_uid.as_deref())?
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to bind unverified adopted Secret {ns}/{secret_name} while prior Nexus use exists in namespace {ns} and no target fingerprint or live Nexus Secret is available to verify secret-key"
                ),
            )
            .with_hint(
                "run from the state directory that deployed this target so Bastion can verify the Nexus key fingerprint, or restore the previously bound Secret",
            ));
        }
        if expected_fps.iter().any(|exp| exp != &adopted_fp) {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to switch Nexus to adopted Secret {ns}/{secret_name}: its secret-key does not match the previously bound Nexus master encryption key for target {}",
                    tc.target.name
                ),
            )
            .with_hint(
                "populate the adopted Secret's secret-key with the original NEXUS_SECRET_KEY value; replacing it breaks decryption of existing Nexus settings",
            ));
        }
        Ok(adopted_fp)
    }

    /// Read and validate (`>= 32` chars) `secret-key` from a live Kubernetes Secret in `ns`,
    /// returning its non-secret `sha256:<hex>` fingerprint (`Ok(None)` when the Secret or key is
    /// absent/empty; fails closed with `BST-6112`/`BST-6113` on invalid or unreadable data).
    pub fn read_k8s_nexus_secret_key_fp(
        &self,
        tc: &TargetCtx,
        ns: &str,
        secret_name: &str,
    ) -> Result<Option<String>> {
        self.read_k8s_nexus_secret_key_fp_bounded(
            tc,
            ns,
            secret_name,
            Duration::from_secs(30).min(tc.timeout),
        )
    }

    fn read_k8s_nexus_secret_key_fp_bounded(
        &self,
        tc: &TargetCtx,
        ns: &str,
        secret_name: &str,
        probe_timeout: Duration,
    ) -> Result<Option<String>> {
        Ok(self
            .read_k8s_nexus_secret_key_value_and_fp_bounded(tc, ns, secret_name, probe_timeout)?
            .map(|(_, fp)| fp))
    }

    fn read_k8s_nexus_secret_key_value_and_fp_bounded(
        &self,
        tc: &TargetCtx,
        ns: &str,
        secret_name: &str,
        probe_timeout: Duration,
    ) -> Result<Option<(SecretValue, String)>> {
        let spec = tc
            .kubectl(&[
                "get",
                "secret",
                secret_name,
                "--ignore-not-found",
                "-o",
                "jsonpath={.data.secret-key}",
            ])
            .timeout(probe_timeout)
            .sensitive();
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "could not read Secret {ns}/{secret_name}/secret-key to capture Nexus master encryption key fingerprint: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let raw_b64 = out.stdout.trim();
        if raw_b64.is_empty() {
            return Ok(None);
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(raw_b64)
            .map_err(|_| {
                BastionError::failure(
                    "BST-6113",
                    format!(
                        "Secret {ns}/{secret_name}/secret-key contains invalid base64; refusing to proceed without trustworthy Nexus key evidence"
                    ),
                )
            })?;
        let val = String::from_utf8(bytes).map_err(|_| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "Secret {ns}/{secret_name}/secret-key is not valid UTF-8; refusing to proceed without trustworthy Nexus key evidence"
                ),
            )
        })?;
        if val.is_empty() {
            return Ok(None);
        }
        let sv = SecretValue::new(val);
        self.redactor.add_secret(&sv);
        validate_nexus_key_length(
            &format!("Secret {ns}/{secret_name}/secret-key"),
            sv.expose(),
        )?;
        let fp = format!("sha256:{}", crate::util::sha256_hex(sv.expose().as_bytes()));
        Ok(Some((sv, fp)))
    }

    /// Before applying `ExternalSecret/ferrum-nexus-credentials` with `refreshInterval: 1h`,
    /// preserve any surviving ESO-owned `ferrum-nexus-credentials/secret-key` matching established
    /// provenance into the Bastion-owned `immutable: true` Secret `ferrum-nexus-key-<fp12>` (even
    /// when `Deployment/ferrum-nexus` is currently absent), and when a live `Deployment/ferrum-nexus`
    /// still reads `NEXUS_SECRET_KEY` directly from mutable `ferrum-nexus-credentials`, roll it
    /// onto that pin via `helm upgrade --reuse-values --set secretKeySecret=...` first. That
    /// guarantees ESO cannot overwrite the last cluster copy of key A before pinning completes.
    fn transition_legacy_eso_nexus_to_immutable_pin(
        &self,
        tc: &TargetCtx,
        lay: &kubernetes::Layout,
        eso_ref: &crate::state::EsoKeyRef,
    ) -> Result<()> {
        let live_dep_sec = self.owned_nexus_deployment_secret_key_secret(tc)?;
        let dep_uses_mutable = live_dep_sec.as_deref() == Some("ferrum-nexus-credentials");
        let ns = lay.namespace.as_str();
        let rec_fp = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )?
        .and_then(|r| r.kubernetes)
        .and_then(|k| k.external_nexus_key_fingerprint);
        let cm_fp = self.target_binding_eso_metadata(tc)?.fingerprint;
        let expected_fp = match (rec_fp, cm_fp) {
            (Some(a), Some(b)) if a != b => {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "refusing to transition ferrum-nexus on target {} to immutable key pin: local DeploymentRecord and ConfigMap {ns}/{} record conflicting ESO Nexus key fingerprints",
                        tc.target.name,
                        kubernetes::TARGET_BINDING_CM
                    ),
                ));
            }
            (Some(a), _) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if !dep_uses_mutable {
            // Deployment is absent or already references a pinned Secret: before enabling
            // refreshInterval=1h on ExternalSecret/ferrum-nexus-credentials, verify any existing
            // pin's ownership, immutability and full fingerprint, and when the pin is absent
            // preserve any surviving live ESO key matching established provenance.
            let Some(exp_fp) = expected_fp else {
                return Ok(());
            };
            let Some(pinned) = nexus_pinned_key_secret_name(&exp_fp) else {
                return Ok(());
            };
            match self.live_owner(tc, "secret", &pinned)? {
                LiveOwner::Ours => {
                    let imm_spec =
                        tc.kubectl(&["get", "secret", &pinned, "-o", "jsonpath={.immutable}"]);
                    let imm_out = self.probe(&imm_spec)?;
                    if imm_out.timed_out || !imm_out.success() || imm_out.stdout.trim() != "true" {
                        return Err(BastionError::failure(
                            "BST-6113",
                            format!(
                                "Secret {ns}/{pinned} is not marked immutable=true; refusing to apply ExternalSecret/ferrum-nexus-credentials before pinning is valid"
                            ),
                        ));
                    }
                    let pin_fp = self
                        .read_k8s_nexus_secret_key_value_and_fp_bounded(
                            tc,
                            ns,
                            &pinned,
                            Duration::from_secs(30).min(tc.timeout),
                        )?
                        .map(|(_, fp)| fp);
                    if pin_fp.as_deref() != Some(exp_fp.as_str()) {
                        return Err(BastionError::failure(
                            "BST-6113",
                            format!(
                                "immutable Secret {ns}/{pinned}/secret-key does not match the established Nexus master encryption key fingerprint; refusing to apply ExternalSecret/ferrum-nexus-credentials"
                            ),
                        ));
                    }
                    return Ok(());
                }
                LiveOwner::Foreign(d) => {
                    return Err(BastionError::failure(
                        "BST-5304",
                        format!(
                            "Secret {ns}/{pinned} exists and was not created by Bastion for this stack environment ({d}); refusing to proceed"
                        ),
                    ));
                }
                LiveOwner::Absent => {}
            }
            if !self.secret_owned_by_external_secret(
                tc,
                "ferrum-nexus-credentials",
                "ferrum-nexus-credentials",
            )? {
                return Ok(());
            }
            let Some((verified_key, actual_fp)) = self
                .read_k8s_nexus_secret_key_value_and_fp_bounded(
                    tc,
                    ns,
                    "ferrum-nexus-credentials",
                    Duration::from_secs(30).min(tc.timeout),
                )?
            else {
                return Ok(());
            };
            // Only preserve the live ESO key when it actually matches established provenance:
            // if a prior failed rebuild left a stale mismatched key in `ferrum-nexus-credentials`,
            // let ExternalSecret apply pull any repaired key from the remote store;
            // `verify_nexus_eso_secret` still enforces `exp_fp` before any Helm upgrade.
            if actual_fp == exp_fp {
                let _ =
                    self.ensure_immutable_nexus_eso_key_secret(tc, ns, &actual_fp, &verified_key)?;
            }
            return Ok(());
        }
        if expected_fp.is_none() && !tc.had_prior_state {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to transition established ESO-backed ferrum-nexus on target {} from a fresh state directory: neither ConfigMap {ns}/{} nor local state records nexusEsoFingerprint",
                    tc.target.name,
                    kubernetes::TARGET_BINDING_CM
                ),
            ));
        }
        if !self.secret_owned_by_external_secret(
            tc,
            "ferrum-nexus-credentials",
            "ferrum-nexus-credentials",
        )? {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to transition ferrum-nexus on target {}: Secret {ns}/ferrum-nexus-credentials is not owned by ExternalSecret ferrum-nexus-credentials",
                    tc.target.name
                ),
            ));
        }
        let Some((verified_key, actual_fp)) = self.read_k8s_nexus_secret_key_value_and_fp_bounded(
            tc,
            ns,
            "ferrum-nexus-credentials",
            Duration::from_secs(30).min(tc.timeout),
        )?
        else {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to transition ferrum-nexus on target {}: live Secret {ns}/ferrum-nexus-credentials is missing secret-key before immutable pinning",
                    tc.target.name
                ),
            ));
        };
        if let Some(exp) = expected_fp.as_deref()
            && actual_fp != exp
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to transition ferrum-nexus on target {}: live Secret {ns}/ferrum-nexus-credentials/secret-key does not match established Nexus key fingerprint before immutable pinning",
                    tc.target.name
                ),
            ));
        }
        let mut merged_eso_storage = nexus_storage_mode(self.ctx.eff, lay).map(str::to_string);
        if let Some(rec) = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )? && let Some(k) = rec.kubernetes.as_ref()
        {
            for st in k.all_nexus_storages() {
                merged_eso_storage = merge_target_binding_nexus_storage(
                    merged_eso_storage.as_deref(),
                    Some(st.as_str()),
                );
            }
        }
        self.persist_target_binding_eso_metadata(
            tc,
            ns,
            &actual_fp,
            Some(eso_ref),
            merged_eso_storage.as_deref(),
        )?;
        if let Some(mut rec) = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )? && let Some(k) = rec.kubernetes.as_mut()
        {
            if k.external_nexus_key_fingerprint.is_none() {
                k.external_nexus_key_fingerprint = Some(actual_fp.clone());
            }
            if k.external_nexus_eso_ref.is_none() {
                k.external_nexus_eso_ref =
                    Some(crate::state::StoredEsoKeyRef::Structured(eso_ref.clone()));
            }
            rec.save(self.ctx.state)?;
        }
        let pinned =
            self.ensure_immutable_nexus_eso_key_secret(tc, ns, &actual_fp, &verified_key)?;
        if let Some(nexus_rel) = lay.releases.iter().find(|r| r.product == "nexus") {
            self.check_release_owner(tc, lay, &nexus_rel.name)?;
            self.k8s_renew_lease(tc)?;
            let force_conflicts = self.helm_release_server_side(tc, &nexus_rel.name)?;
            self.run_for_status(tc.helm_upgrade_reuse_values_with_sets(
                nexus_rel,
                &[format!("secretKeySecret={pinned}")],
                force_conflicts,
            ))?;
        }
        Ok(())
    }

    /// Stage the verified ESO `NEXUS_SECRET_KEY` into a Bastion-owned `immutable: true` Secret
    /// named `ferrum-nexus-key-<fp12>`, verifying ownership, immutability, and exact fingerprint.
    fn ensure_immutable_nexus_eso_key_secret(
        &self,
        tc: &TargetCtx,
        ns: &str,
        expected_fp: &str,
        secret_val: &SecretValue,
    ) -> Result<String> {
        let pinned = nexus_pinned_key_secret_name(expected_fp).ok_or_else(|| {
            BastionError::failure(
                "BST-6113",
                "verified Nexus key fingerprint is malformed; refusing to stage immutable Secret",
            )
        })?;
        let actual_fp = format!(
            "sha256:{}",
            crate::util::sha256_hex(secret_val.expose().as_bytes())
        );
        if actual_fp != expected_fp {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to stage immutable Secret {ns}/{pinned}: key bytes do not match verified fingerprint"
                ),
            ));
        }
        match self.live_owner(tc, "secret", &pinned)? {
            LiveOwner::Foreign(d) => {
                return Err(BastionError::failure(
                    "BST-5304",
                    format!(
                        "Secret {ns}/{pinned} exists and was not created by Bastion for this stack environment ({d}); refusing to proceed"
                    ),
                ));
            }
            LiveOwner::Ours => {}
            LiveOwner::Absent => {
                let b64 = base64::engine::general_purpose::STANDARD
                    .encode(secret_val.expose().as_bytes());
                let doc = json!({
                    "apiVersion": "v1",
                    "kind": "Secret",
                    "type": "Opaque",
                    "immutable": true,
                    "metadata": {
                        "name": pinned,
                        "namespace": ns,
                        "labels": crate::render::k8s_labels(self.ctx.eff),
                    },
                    "data": {
                        "secret-key": b64,
                    },
                });
                let bytes = serde_json::to_vec(&doc)
                    .map_err(|e| BastionError::failure("BST-6010", e.to_string()))?;
                let spec = tc.kubectl(&["create", "-f", "-"]).stdin(bytes).sensitive();
                let out = self.probe(&spec)?;
                if out.timed_out || (!out.success() && !out.stderr.contains("AlreadyExists")) {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "could not create immutable Nexus key Secret {ns}/{pinned}: {}",
                            self.redactor.redact(out.stderr.trim())
                        ),
                    ));
                }
            }
        }
        match self.live_owner(tc, "secret", &pinned)? {
            LiveOwner::Ours => {}
            LiveOwner::Foreign(d) => {
                return Err(BastionError::failure(
                    "BST-5304",
                    format!(
                        "Secret {ns}/{pinned} exists and was not created by Bastion for this stack environment ({d}); refusing to proceed"
                    ),
                ));
            }
            LiveOwner::Absent => {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "immutable Nexus key Secret {ns}/{pinned} was not found after creation"
                    ),
                ));
            }
        }
        let imm_spec = tc.kubectl(&["get", "secret", &pinned, "-o", "jsonpath={.immutable}"]);
        let imm_out = self.probe(&imm_spec)?;
        if imm_out.timed_out || !imm_out.success() || imm_out.stdout.trim() != "true" {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "Secret {ns}/{pinned} is not marked immutable=true; refusing to pin NEXUS_SECRET_KEY to a mutable Secret"
                ),
            ));
        }
        if self
            .read_k8s_nexus_secret_key_fp(tc, ns, &pinned)?
            .as_deref()
            != Some(expected_fp)
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "immutable Secret {ns}/{pinned}/secret-key does not match the verified Nexus master encryption key fingerprint"
                ),
            ));
        }
        Ok(pinned)
    }

    /// List Bastion-owned immutable pinned Nexus key Secrets (`ferrum-nexus-key-*`) in the target
    /// namespace. Fails closed if `kubectl get secret` fails.
    pub fn list_owned_nexus_pinned_secrets(&self, tc: &TargetCtx) -> Result<Vec<String>> {
        let spec = tc.kubectl(&[
            "get",
            "secret",
            "-l",
            &tc.owner_selector,
            "-o",
            "jsonpath={range .items[*]}{.metadata.name}{\"\\n\"}{end}",
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6010",
                format!(
                    "could not list Bastion-owned pinned Nexus key Secrets: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let mut names: Vec<String> = out
            .stdout
            .lines()
            .map(str::trim)
            .filter(|n| n.starts_with(NEXUS_PINNED_SECRET_PREFIX))
            .map(str::to_string)
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// Return `(EsoKeyRef, ever_synced)` for an owned `ExternalSecret/ferrum-nexus-credentials` in
    /// the target namespace, or `Ok(None)` when absent. Fails closed (`BST-6113`) if foreign,
    /// unreadable, or missing a `secret-key` mapping.
    pub fn owned_nexus_external_secret_info(
        &self,
        tc: &TargetCtx,
    ) -> Result<Option<(crate::state::EsoKeyRef, bool)>> {
        match self.live_owner(
            tc,
            "externalsecret.external-secrets.io",
            "ferrum-nexus-credentials",
        )? {
            LiveOwner::Absent => return Ok(None),
            LiveOwner::Foreign(d) => {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "ExternalSecret ferrum-nexus-credentials exists without this stack environment's ownership labels ({d}); refusing to proceed"
                    ),
                ));
            }
            LiveOwner::Ours => {}
        }
        let spec = tc.kubectl(&[
            "get",
            "externalsecret.external-secrets.io",
            "ferrum-nexus-credentials",
            "--ignore-not-found",
            "-o",
            "json",
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "could not read ExternalSecret ferrum-nexus-credentials to verify Nexus key mapping: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let parsed = parse_external_secret_nexus_info(&out.stdout).ok_or_else(|| {
            BastionError::failure(
                "BST-6113",
                "owned ExternalSecret ferrum-nexus-credentials has an unreadable or missing secret-key mapping; refusing unverified Nexus key change",
            )
        })?;
        Ok(Some(parsed))
    }

    /// Return `Ok(true)` iff Helm history for `ferrum-nexus` records at least one revision that
    /// reached `deployed` or `superseded`, or `Ok(false)` when no release exists or all of its
    /// revisions, from the first on, are failed or pending. Fails closed (`BST-6113`) on read/parse
    /// errors and on a history that proves neither.
    pub fn helm_nexus_ever_deployed(&self, tc: &TargetCtx) -> Result<bool> {
        let spec = tc
            .helm(&["history", "ferrum-nexus", "-o", "json"])
            .env("HELM_DEBUG", "false");
        let out = self.probe(&spec)?;
        if out.timed_out {
            return Err(BastionError::failure(
                "BST-6113",
                "helm history ferrum-nexus timed out while checking prior Nexus deployment status",
            ));
        }
        if !out.success() {
            if helm_release_not_found(&out.stderr) {
                return Ok(false);
            }
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "could not read helm history for ferrum-nexus: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let revs: Vec<Value> = serde_json::from_str(out.stdout.trim()).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!("helm history ferrum-nexus returned invalid JSON ({e})"),
            )
        })?;
        let all: Vec<&str> = revs
            .iter()
            .map(|r| r["status"].as_str().unwrap_or_default())
            .collect();
        if all.iter().any(|s| matches!(*s, "deployed" | "superseded")) {
            return Ok(true);
        }
        // Helm leaves out revisions it cannot decode, so a list that is empty or has a gap proves
        // nothing; nor does a status other than those of an attempt that did not get as far as
        // `deployed`.
        let mut numbers: Vec<Option<u64>> = revs.iter().map(|r| r["revision"].as_u64()).collect();
        numbers.sort_unstable();
        let complete = numbers.iter().copied().eq((1..).map(Some).take(revs.len()));
        let attempt = |s: &&str| {
            matches!(
                *s,
                "failed" | "pending-install" | "pending-upgrade" | "pending-rollback"
            )
        };
        if all.is_empty() || !complete || !all.iter().all(attempt) {
            return Err(BastionError::failure(
                "BST-6113",
                "helm history ferrum-nexus does not show whether Nexus was ever deployed",
            )
            .with_hint(
                "check `helm history ferrum-nexus` and the Secrets sh.helm.release.v1.ferrum-nexus.* in the namespace",
            ));
        }
        Ok(false)
    }

    /// Return `Ok(true)` iff Helm currently lists an installed (any status, including failed)
    /// `ferrum-nexus` release in the target namespace.
    pub fn helm_nexus_release_exists(&self, tc: &TargetCtx) -> Result<bool> {
        let filter = exact_filter(&["ferrum-nexus"]);
        Ok(!self.helm_releases(tc, &filter, false)?.is_empty())
    }

    /// Wait within the target's configured rollout budget (`tc.timeout`, renewing the Lease by
    /// elapsed time every 60s) for External Secrets Operator to materialize an ESO-owned
    /// `ferrum-nexus-credentials` Secret with a valid `>= 32`-character `secret-key` (and when
    /// `expected_fp` is `Some`, matching the retained Nexus master encryption key fingerprint)
    /// BEFORE installing or upgrading `ferrum-nexus`. Every probe is capped to the remaining
    /// budget (at most 30s) without internal retries, and the deadline is enforced before
    /// accepting any probe result. Returns the verified `"sha256:<hex>"` fingerprint.
    fn verify_eso_synced_nexus_key(
        &self,
        tc: &TargetCtx,
        ns: &str,
        expected_fp: Option<&str>,
        retry_stale_invalid: bool,
    ) -> Result<(String, SecretValue)> {
        const LEASE_RENEW_INTERVAL: Duration = Duration::from_secs(60);
        const MAX_POLL_STEP: Duration = Duration::from_secs(2);
        const MAX_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
        let budget = tc.timeout;
        let started = std::time::Instant::now();
        let mut simulated_elapsed = Duration::ZERO;
        let mut last_renew_elapsed = Duration::ZERO;
        let mut poll_step = Duration::from_millis(500);
        let mut last_invalid_err: Option<BastionError> = None;
        let elapsed_now = |sim: Duration| -> Duration {
            if self.runner.simulated_clock() {
                sim
            } else {
                started.elapsed()
            }
        };
        let deadline_err = |inv: Option<BastionError>| -> BastionError {
            if let Some(e) = inv {
                return e;
            }
            BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to deploy ferrum-nexus on target {}: External Secrets Operator has not materialized an owned Secret {ns}/ferrum-nexus-credentials with a verifiable secret-key within {}s",
                    tc.target.name,
                    budget.as_secs()
                ),
            )
            .with_hint(
                "check ExternalSecret ferrum-nexus-credentials status so ESO syncs a valid NEXUS_SECRET_KEY (>= 32 characters), then re-run deploy",
            )
        };
        loop {
            let cur_elapsed = elapsed_now(simulated_elapsed);
            if cur_elapsed >= budget {
                return Err(deadline_err(last_invalid_err));
            }
            let sim_snapshot = simulated_elapsed;
            let next_timeout = || -> Result<Duration> {
                let rem = budget.saturating_sub(elapsed_now(sim_snapshot));
                if rem.is_zero() {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "refusing to deploy ferrum-nexus on target {}: ESO Secret verification exceeded the {}s rollout budget",
                            tc.target.name,
                            budget.as_secs()
                        ),
                    ));
                }
                Ok(MAX_PROBE_TIMEOUT.min(rem))
            };
            if cur_elapsed.saturating_sub(last_renew_elapsed) >= LEASE_RENEW_INTERVAL {
                if let Err(e) = self.k8s_renew_lease_until(tc, &next_timeout) {
                    if e.code == "BST-6113"
                        && let Some(inv) = last_invalid_err
                    {
                        return Err(inv);
                    }
                    return Err(e);
                }
                last_renew_elapsed = elapsed_now(simulated_elapsed);
                if last_renew_elapsed >= budget {
                    return Err(deadline_err(last_invalid_err));
                }
            }
            let is_eso = match self.secret_owned_by_external_secret_until(
                tc,
                "ferrum-nexus-credentials",
                "ferrum-nexus-credentials",
                &next_timeout,
            ) {
                Ok(v) => v,
                Err(e) if e.code == "BST-6113" => {
                    if let Some(inv) = last_invalid_err {
                        return Err(inv);
                    }
                    return Err(e);
                }
                Err(e) => return Err(e),
            };
            let after_owner_elapsed = elapsed_now(simulated_elapsed);
            if is_eso && after_owner_elapsed < budget {
                let key_timeout = MAX_PROBE_TIMEOUT.min(budget.saturating_sub(after_owner_elapsed));
                match self.read_k8s_nexus_secret_key_value_and_fp_bounded(
                    tc,
                    ns,
                    "ferrum-nexus-credentials",
                    key_timeout,
                ) {
                    Ok(Some((secret_val, actual_fp))) => {
                        if elapsed_now(simulated_elapsed) > budget {
                            return Err(deadline_err(last_invalid_err));
                        }
                        if let Some(exp) = expected_fp
                            && actual_fp != exp
                        {
                            return Err(BastionError::failure(
                                "BST-6113",
                                format!(
                                    "refusing to deploy ferrum-nexus on target {}: Secret {ns}/ferrum-nexus-credentials materialized by External Secrets Operator holds a secret-key that does not match the previously bound Nexus master encryption key",
                                    tc.target.name
                                ),
                            )
                            .with_hint(
                                "restore the original NEXUS_SECRET_KEY value in the remote secret store (matching the surviving Nexus database) and re-run deploy",
                            ));
                        }
                        return Ok((actual_fp, secret_val));
                    }
                    Ok(None) => {}
                    Err(e) if e.code == "BST-6112" && retry_stale_invalid => {
                        last_invalid_err = Some(e);
                    }
                    Err(e) => return Err(e),
                }
            }
            let now_elapsed = elapsed_now(simulated_elapsed);
            if now_elapsed >= budget {
                return Err(deadline_err(last_invalid_err));
            }
            let remaining = budget.saturating_sub(now_elapsed);
            let wait = poll_step.min(remaining);
            if self.runner.poll_sleep(wait) {
                return Err(BastionError::failure(
                    "BST-6005",
                    format!(
                        "interrupted while waiting for External Secrets Operator to materialize Secret {ns}/ferrum-nexus-credentials"
                    ),
                ));
            }
            simulated_elapsed += wait;
            poll_step = (poll_step * 2).min(MAX_POLL_STEP);
            let post_sleep_elapsed = elapsed_now(simulated_elapsed);
            if post_sleep_elapsed < budget
                && post_sleep_elapsed.saturating_sub(last_renew_elapsed) >= LEASE_RENEW_INTERVAL
            {
                let post_sim = simulated_elapsed;
                let post_next_timeout = || -> Result<Duration> {
                    let rem = budget.saturating_sub(elapsed_now(post_sim));
                    if rem.is_zero() {
                        return Err(BastionError::failure(
                            "BST-6113",
                            format!(
                                "refusing to deploy ferrum-nexus on target {}: ESO Secret verification exceeded the {}s rollout budget",
                                tc.target.name,
                                budget.as_secs()
                            ),
                        ));
                    }
                    Ok(MAX_PROBE_TIMEOUT.min(rem))
                };
                if let Err(e) = self.k8s_renew_lease_until(tc, &post_next_timeout) {
                    if e.code == "BST-6113"
                        && let Some(inv) = last_invalid_err
                    {
                        return Err(inv);
                    }
                    return Err(e);
                }
                last_renew_elapsed = elapsed_now(simulated_elapsed);
            }
        }
    }

    /// Recover `.existingSecret` from an installed Helm `ferrum-nexus` release (`helm get values
    /// ferrum-nexus --all -o json`), failing closed (`BST-6113`) if values cannot be read or
    /// parsed.
    pub fn helm_nexus_existing_secret(&self, tc: &TargetCtx) -> Result<Option<String>> {
        let spec = tc.helm(&["get", "values", "ferrum-nexus", "--all", "-o", "json"]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "could not read installed Helm values for ferrum-nexus to identify its deployed Secret: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let v: Value = serde_json::from_str(out.stdout.trim()).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "installed Helm values for ferrum-nexus are not valid JSON ({e}); refusing to guess the deployed Secret from the current stack"
                ),
            )
        })?;
        Ok(v.get("secretKeySecret")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                v.get("existingSecret")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(str::to_string))
    }

    /// Refuse handing off an already Bastion-bound Nexus installation to `externalSecret:` mode
    /// (`K8sSecretMode::External`), or changing an established `ExternalSecret` remote mapping for
    /// `ferrum-nexus-credentials/secret-key`, because External Secrets Operator would overwrite
    /// `secret-key` from a remote store whose value Bastion cannot verify against the established
    /// Nexus master key fingerprint. Unchanged ESO redeploys (matching the live or recorded
    /// `externalNexusEsoRef`) and fixing a typo on a never-synced failed first deploy are permitted.
    fn verify_external_secret_nexus_handoff(
        &self,
        tc: &TargetCtx,
        ns: &str,
        shared_run: &crate::state::RunJournal,
    ) -> Result<()> {
        let desired_eso_ref = nexus_eso_ref(self.ctx.eff);
        let mut bound = self.nexus_key_marker_fingerprint(tc, ns)?.is_some();
        let prev_k8s = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )?
        .and_then(|r| r.kubernetes);
        if !bound
            && let Some(prev) = prev_k8s.as_ref()
            && prev
                .secret_fingerprints
                .contains_key(secretplan::NEXUS_SECRET_KEY)
        {
            bound = true;
        }
        let live_creds_owner = self.live_owner(tc, "secret", "ferrum-nexus-credentials")?;
        let live_creds_exists = live_creds_owner != LiveOwner::Absent;
        let live_creds_is_eso = if live_creds_exists {
            self.secret_owned_by_external_secret(
                tc,
                "ferrum-nexus-credentials",
                "ferrum-nexus-credentials",
            )?
        } else {
            false
        };
        let live_dep_secret = if !bound {
            self.owned_nexus_deployment_secret_key_secret(tc)?
        } else {
            None
        };
        // Recognize an aborted migration away from ESO to a CLI-managed Secret (`file:`/`env:`):
        // `k8s_secrets` staged Bastion-owned `ferrum-nexus-credentials` with the matching key, but
        // an earlier Helm step failed before `ferrum-nexus` installed so `Deployment/ferrum-nexus`
        // is absent and `external_nexus_eso_ref` still matches the unchanged ESO configuration.
        let mut staged_matching_secret = false;
        if !bound
            && live_creds_owner == LiveOwner::Ours
            && !live_creds_is_eso
            && live_dep_secret.is_none()
            && let Some(prev) = prev_k8s.as_ref()
            && let Some(desired) = desired_eso_ref.as_ref()
            && prev
                .external_nexus_eso_ref
                .as_ref()
                .is_some_and(|r| r.matches(desired))
            && let Some(expected_fp) = prev.external_nexus_key_fingerprint.as_deref()
            && self
                .read_k8s_nexus_secret_key_fp(tc, ns, "ferrum-nexus-credentials")?
                .as_deref()
                == Some(expected_fp)
            && !self.helm_nexus_ever_deployed(tc)?
        {
            staged_matching_secret = true;
        }
        if !bound
            && live_creds_owner == LiveOwner::Ours
            && !live_creds_is_eso
            && !staged_matching_secret
        {
            bound = true;
        }
        let live_eso_info = if !bound {
            self.owned_nexus_external_secret_info(tc)?
        } else {
            None
        };
        let cm_meta = if !bound {
            self.target_binding_eso_metadata(tc)?
        } else {
            TargetBindingEsoMeta::default()
        };
        let (cm_eso_fp, cm_eso_ref) = (cm_meta.fingerprint, cm_meta.eso_ref);
        if !bound && let Some(live_sec) = live_dep_secret.as_deref() {
            let live_dep_is_pinned_eso = if live_sec.starts_with(NEXUS_PINNED_SECRET_PREFIX)
                && (cm_eso_fp
                    .as_deref()
                    .and_then(nexus_pinned_key_secret_name)
                    .as_deref()
                    == Some(live_sec)
                    || prev_k8s
                        .as_ref()
                        .and_then(|p| p.external_nexus_key_fingerprint.as_deref())
                        .and_then(nexus_pinned_key_secret_name)
                        .as_deref()
                        == Some(live_sec))
            {
                matches!(
                    self.live_owner(tc, "secret", live_sec)?,
                    LiveOwner::Ours | LiveOwner::Absent
                )
            } else {
                false
            };
            if (live_sec != "ferrum-nexus-credentials" && !live_dep_is_pinned_eso)
                || (live_creds_exists && !live_creds_is_eso)
                || (!live_creds_exists
                    && !live_dep_is_pinned_eso
                    && !matches!(
                        (&live_eso_info, &desired_eso_ref),
                        (Some((live_ref, true)), Some(desired)) if live_ref == desired
                    ))
            {
                bound = true;
            }
        }
        if !bound && (cm_eso_fp.is_some() || cm_eso_ref.is_some()) {
            let cm_matches = desired_eso_ref
                .as_ref()
                .is_some_and(|desired| cm_eso_ref.as_ref() == Some(desired));
            if !cm_matches {
                bound = true;
            }
        }
        if !bound
            && let Some(prev) = prev_k8s.as_ref()
            && (prev.external_nexus_key_fingerprint.is_some()
                || prev.external_nexus_eso_ref.is_some())
        {
            // Permit unchanged ESO redeploy when `external_nexus_eso_ref` unambiguously matches
            // the desired remote mapping. For a legacy slash-bearing string record on a live
            // running target, also disambiguate via the live owned ExternalSecret's structured
            // mapping when it equals `desired`, joins to the exact stored legacy string, and has
            // synced (keeping post-destroy slash-bearing legacy strings fail-closed).
            let same_eso_ref = desired_eso_ref.as_ref().is_some_and(|desired| {
                prev.external_nexus_eso_ref.as_ref().is_some_and(|stored| {
                    stored.matches(desired)
                        || (cm_eso_ref.as_ref() == Some(desired)
                            && stored.consistent_with_cluster_ref(desired))
                        || match stored {
                            crate::state::StoredEsoKeyRef::Legacy(raw) => {
                                matches!(
                                    &live_eso_info,
                                    Some((live_ref, ever_synced))
                                        if live_ref == desired
                                            && raw == &desired.legacy_joined()
                                            && (*ever_synced
                                                || (live_creds_exists && live_creds_is_eso))
                                )
                            }
                            crate::state::StoredEsoKeyRef::Structured(_) => false,
                        }
                })
            });
            if !same_eso_ref {
                bound = true;
            }
        }
        if !bound
            && let Some((live_eso_ref, ever_synced)) = live_eso_info
            && desired_eso_ref.as_ref() != Some(&live_eso_ref)
        {
            // Allow correcting a typo'd remoteKey on a failed first attempt BEFORE `ferrum-nexus`
            // was ever installed: either no Secret materialized and ESO never synced, OR ESO
            // materialized an invalid (< 32 chars, BST-6112) or empty secret-key that failed
            // pre-Helm validation before any Nexus Helm release, Deployment, or PVC existed.
            let no_nexus_ever_installed = live_dep_secret.is_none()
                && !self.helm_nexus_release_exists(tc)?
                && !self.helm_nexus_ever_deployed(tc)?
                && !self.nexus_has_pvc(tc)?
                && cm_eso_fp.is_none()
                && prev_k8s.as_ref().is_none_or(|p| {
                    p.external_nexus_key_fingerprint.is_none()
                        && !p
                            .secret_fingerprints
                            .contains_key(secretplan::NEXUS_SECRET_KEY)
                        && !p.secret_keys.contains_key("ferrum-nexus-credentials")
                });
            let already_authorized_remap = self
                .remapped_nexus_eso
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&tc.target.name);
            let pre_helm_unusable_eso_key = live_creds_exists
                && live_creds_is_eso
                && match self.read_k8s_nexus_secret_key_fp(tc, ns, "ferrum-nexus-credentials") {
                    Ok(None) => true,
                    Err(e) if e.code == "BST-6112" => true,
                    _ => false,
                };
            let can_correct_first_attempt = no_nexus_ever_installed
                && ((!live_creds_exists && (!ever_synced || already_authorized_remap))
                    || pre_helm_unusable_eso_key);
            if !can_correct_first_attempt {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "refusing to change ExternalSecret {ns}/ferrum-nexus-credentials secret-key remote mapping for target {}: External Secrets Operator would overwrite NEXUS_SECRET_KEY from a different remote reference whose value Bastion cannot verify",
                        tc.target.name
                    ),
                )
                .with_hint(
                    "keep the original externalSecret mapping, or migrate nexusSecretKey through a CLI-verifiable source (file:/env:/vault:/aws:/azure:/gcp:/sops:) or a customer-managed kubernetes: Secret whose secret-key matches the original key",
                ));
            }
            if pre_helm_unusable_eso_key {
                // Journal the authorized remap to the scheduler's shared RunRecord BEFORE removing the stale invalid Secret so neither a parallel target's
                // step save nor a crash before `k8s_manifests` can lose the authorization, and
                // abort before deleting the Secret if the journal write fails.
                let authorized = shared_run.update(|run| {
                    run.remapped_nexus_eso_targets
                        .insert(tc.target.name.clone());
                });
                shared_run.commit(authorized)?;
                self.remapped_nexus_eso
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(tc.target.name.clone());
                self.run_for_status(tc.kubectl(&[
                    "delete",
                    "secret",
                    "ferrum-nexus-credentials",
                    "--ignore-not-found",
                ]))?;
            }
        }
        if bound {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to hand off or rebind Secret {ns}/ferrum-nexus-credentials to ExternalSecret while target {} holds an established Nexus master encryption key binding: Bastion cannot verify the remote store's secret-key before External Secrets Operator overwrites it",
                    tc.target.name
                ),
            )
            .with_hint(
                "keep the original externalSecret mapping, or migrate nexusSecretKey through a CLI-verifiable source (file:/env:/vault:/aws:/azure:/gcp:/sops:) or a customer-managed kubernetes: Secret whose secret-key matches the original key",
            ));
        }
        if staged_matching_secret {
            // Safely roll back the staged Bastion-owned Secret from the aborted migration so ESO
            // can materialize an ESO-owned Secret whose fingerprint `verify_eso_synced_nexus_key`
            // still verifies before `helm upgrade ferrum-nexus`.
            self.run_for_status(tc.kubectl(&[
                "delete",
                "secret",
                "ferrum-nexus-credentials",
                "--ignore-not-found",
            ]))?;
            if let Some(mut rec) = crate::state::DeploymentRecord::load(
                self.ctx.state,
                self.ctx.stack(),
                self.ctx.env(),
                &tc.target.name,
            )? && let Some(k) = rec.kubernetes.as_mut()
                && k.secret_keys.remove("ferrum-nexus-credentials").is_some()
            {
                rec.save(self.ctx.state)?;
            }
        }
        Ok(())
    }

    /// Guard rotating an externally sourced `postgresPassword` against an already-initialized
    /// Bastion-managed PostgreSQL volume BEFORE mutating any Kubernetes Secret. Because the
    /// official PostgreSQL image only applies `POSTGRES_PASSWORD` on an empty PGDATA volume,
    /// overwriting `ferrum-postgres-credentials` and application DB URL Secrets without updating
    /// the `postgres` role password inside PostgreSQL breaks client authentication.
    fn verify_external_postgres_password_change(
        &self,
        tc: &TargetCtx,
        lay: &kubernetes::Layout,
    ) -> Result<()> {
        let uses_managed_pg = lay.secrets.iter().any(|s| {
            s.mode == K8sSecretMode::Managed
                && (s.name == "ferrum-postgres-credentials"
                    || s.keys
                        .iter()
                        .any(|k| matches!(k.source, KeySource::ManagedDatabaseUrl { .. })))
        });
        if !uses_managed_pg
            || matches!(
                self.ctx.eff.secrets.get(secretplan::POSTGRES_PASSWORD),
                Some(SecretRef::Generate(_))
            )
        {
            return Ok(());
        }
        let ns = lay.namespace.as_str();
        let incoming = self
            .resolver
            .secret(self.ctx.eff, secretplan::POSTGRES_PASSWORD)?;
        match self.live_owner(tc, "secret", "ferrum-postgres-credentials")? {
            LiveOwner::Foreign(d) => {
                return Err(self.foreign_secret(ns, "ferrum-postgres-credentials", &d));
            }
            LiveOwner::Ours => {
                let spec = tc
                    .kubectl(&[
                        "get",
                        "secret",
                        "ferrum-postgres-credentials",
                        "-o",
                        "jsonpath={.data.postgres-password}",
                    ])
                    .sensitive();
                let out = self.probe(&spec)?;
                if out.timed_out || !out.success() {
                    return Err(BastionError::failure(
                        "BST-6113",
                        format!(
                            "could not read owned Secret {ns}/ferrum-postgres-credentials before updating managed PostgreSQL credentials: {}",
                            self.redactor.redact(out.stderr.trim())
                        ),
                    ));
                }
                let raw_b64 = out.stdout.trim();
                if !raw_b64.is_empty()
                    && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(raw_b64)
                    && let Ok(live_pw) = String::from_utf8(bytes)
                    && !live_pw.is_empty()
                {
                    let live_sv = SecretValue::new(live_pw);
                    self.redactor.add_secret(&live_sv);
                    if live_sv.expose() == incoming.expose() {
                        return Ok(());
                    }
                }
            }
            LiveOwner::Absent => {}
        }
        if !self.postgres_prior_use_in_cluster(tc, ns)? {
            return Ok(());
        }
        if self.owned_postgres_accepts_password(tc, &incoming)? {
            return Ok(());
        }
        Err(BastionError::failure(
            "BST-6113",
            format!(
                "refusing to update managed PostgreSQL credentials in namespace {ns}: replacement postgresPassword did not complete password authentication against owned pod/ferrum-postgres-0 (an initialized PGDATA volume ignores POSTGRES_PASSWORD)"
            ),
        )
        .with_hint(
            "update the postgres role password inside pod/ferrum-postgres-0 first (ALTER USER postgres WITH PASSWORD ...), then re-run deploy and restart application workloads",
        ))
    }

    /// Cluster-side prior-use check for managed PostgreSQL when `ferrum-postgres-credentials` is
    /// absent and local `DeploymentRecord.kubernetes.secretKeys` has no entry (e.g. a fresh CI
    /// runner). Returns `Ok(true)` if the `ferrum-postgres` Helm release or any PostgreSQL data
    /// PVC (matched by `app.kubernetes.io/instance` label OR expected claim name independent of
    /// labels, e.g. snapshot-restored `data-ferrum-postgres-0`) exists in `ns`, failing closed
    /// with `BST-6113` if either probe fails so a mismatched `POSTGRES_PASSWORD` is never silently
    /// generated against an initialized PGDATA volume.
    fn postgres_prior_use_in_cluster(&self, tc: &TargetCtx, ns: &str) -> Result<bool> {
        let releases = self
            .helm_releases(tc, "^ferrum-postgres$", false)
            .map_err(|e| {
                BastionError::failure(
                    "BST-6113",
                    format!(
                        "could not check for an existing ferrum-postgres release in {ns} while ferrum-postgres-credentials is absent: {}",
                        e.message
                    ),
                )
            })?;
        if !releases.is_empty() {
            return Ok(true);
        }
        let pvcs = self.list_pvcs_with_instance(tc).map_err(|e| {
            BastionError::failure(
                "BST-6113",
                format!(
                    "could not check for existing ferrum-postgres PVCs in {ns} while ferrum-postgres-credentials is absent: {}",
                    e.message
                ),
            )
        })?;
        Ok(pvcs
            .iter()
            .any(|(n, inst)| inst == "ferrum-postgres" || n.contains("ferrum-postgres")))
    }

    fn secret_manifest(
        &self,
        ns: &str,
        name: &str,
        kind: &str,
        data: &[(String, SecretValue)],
        extra_annotations: &[(&str, &str)],
    ) -> Vec<u8> {
        let mut d = serde_json::Map::new();
        let mut key_names: Vec<&str> = Vec::with_capacity(data.len());
        for (k, v) in data {
            d.insert(k.clone(), json!(b64(v.expose())));
            key_names.push(k.as_str());
        }
        key_names.sort_unstable();
        let mut annotations = serde_json::Map::new();
        annotations.insert(MANAGED_KEYS_ANNOTATION.into(), json!(key_names.join(",")));
        for (ak, av) in extra_annotations {
            annotations.insert((*ak).to_string(), json!(*av));
        }
        json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "type": kind,
            "metadata": {
                "name": name,
                "namespace": ns,
                "labels": render::k8s_labels(self.ctx.eff),
                "annotations": annotations,
            },
            "data": d,
        })
        .to_string()
        .into_bytes()
    }

    /// `kubectl create -f -`; false on AlreadyExists.
    fn create_if_absent(&self, tc: &TargetCtx, manifest: Vec<u8>) -> Result<bool> {
        let spec = tc.kubectl(&["create", "-f", "-"]).stdin(manifest);
        let out = self.probe(&spec)?;
        if out.success() {
            return Ok(true);
        }
        if already_exists(&out.stderr) {
            return Ok(false);
        }
        Err(self.command_failed(&spec, &out))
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

    /// Create a Bastion-managed Secret when absent; when it exists and carries this stack
    /// environment's ownership labels, re-apply it if `update`, else keep it. A same-named
    /// Secret without those labels is never overwritten or adopted (BST-5303). Returns
    /// whether the Secret was written.
    fn put_secret(
        &self,
        tc: &TargetCtx,
        ns: &str,
        name: &str,
        manifest: Vec<u8>,
        update: bool,
    ) -> Result<bool> {
        self.put_owned(
            tc,
            ("secret", name, &format!("Secret {ns}/{name}")),
            manifest,
            update,
            &|d| self.foreign_secret(ns, name, d),
        )
    }

    /// Keys of the managed Secret `s` that Bastion wrote (managed-keys annotation) and that the
    /// layout no longer places in it nor a `kubernetes:` reference reads, from the live Secret if
    /// it exists and is this stack environment's (key names only, never values).
    fn live_stale_keys(
        &self,
        tc: &TargetCtx,
        s: &secretplan::K8sSecret,
    ) -> Result<BTreeSet<String>> {
        if !matches!(self.live_owner(tc, "secret", s.name)?, LiveOwner::Ours) {
            return Ok(BTreeSet::new());
        }
        let spec = tc.kubectl(&["get", "secret", s.name, "-o", SECRET_KEYS_FIELDS]);
        let o = self.probe(&spec)?;
        if o.timed_out || !o.success() {
            return Err(self.command_failed(&spec, &o));
        }
        let (data_keys, managed) = o
            .stdout
            .trim_end_matches(&['\r', '\n'][..])
            .split_once('\t')
            .unwrap_or((o.stdout.trim(), ""));
        let present: BTreeSet<&str> = data_keys.split_whitespace().collect();
        Ok(managed
            .split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty() && present.contains(k) && prunable(self.ctx.eff, s, k))
            .map(str::to_string)
            .collect())
    }

    /// After the last release of `l` rolled out: remove from each owned managed Secret the keys
    /// Bastion wrote (managed-keys annotation) that the layout no longer places in it, and drop
    /// them from the annotation. A JSON patch removes exactly those keys: server-side apply would
    /// keep them (Bastion creates Secrets with `kubectl create`, so its apply field manager does
    /// not own them), and a replace would drop keys, labels and annotations others added. Runs
    /// only once every release is on the new layout, so a failed rollout's previous pods can still
    /// start; a run that stops earlier leaves the keys for the next deploy to prune.
    fn prune_stale_secret_keys(&self, tc: &TargetCtx, l: &kubernetes::Layout) -> Result<()> {
        for s in &l.secrets {
            if s.mode != K8sSecretMode::Managed
                || !may_hold_prunable_keys(s)
                || !matches!(self.live_owner(tc, "secret", s.name)?, LiveOwner::Ours)
            {
                continue;
            }
            // An Edge release the layout no longer lists that read the control plane's admin keys
            // from this Secret (the target ran a control plane, or database mode, before) may
            // still run: keep the keys, so its pods can restart, until it is gone.
            if let Some(release) = self.retained_admin_key_release(tc, l)? {
                (self.log)(&format!(
                    "kept the control plane's admin keys in Secret {}/{}: release {release} is still installed there",
                    l.namespace, s.name
                ));
                continue;
            }
            // Fail closed: a deploy that cannot check for stale keys does not report success
            // while they may remain; the next deploy prunes them.
            let spec = tc.kubectl(&["get", "secret", s.name, "-o", SECRET_KEYS_FIELDS]);
            let o = self.probe(&spec)?;
            if o.timed_out || !o.success() {
                return Err(self.command_failed(&spec, &o));
            }
            let (data_keys, managed) = o
                .stdout
                .trim_end_matches(&['\r', '\n'][..])
                .split_once('\t')
                .unwrap_or((o.stdout.trim(), ""));
            let managed: Vec<&str> = managed
                .split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .collect();
            let present: BTreeSet<&str> = data_keys.split_whitespace().collect();
            let stale: Vec<&str> = managed
                .iter()
                .copied()
                .filter(|k| present.contains(k) && prunable(self.ctx.eff, s, k))
                .collect();
            if stale.is_empty() {
                // Nothing left to remove (for example a server-side apply already dropped the
                // keys); still forget them in the deployment record.
                self.forget_pruned_secret_keys(tc, s)?;
                continue;
            }
            let pointer = |k: &str| k.replace('~', "~0").replace('/', "~1");
            let kept: Vec<&str> = managed
                .iter()
                .copied()
                .filter(|k| !stale.contains(k))
                .collect();
            // The API server applies a JSON patch only if every `test` holds: the Secret still
            // carries this stack environment's ownership labels, so a Secret replaced since the
            // ownership check above is left alone (the patch fails).
            let mut ops: Vec<Value> = render::k8s_labels(self.ctx.eff)
                .as_object()
                .map(|labels| {
                    labels
                        .iter()
                        .map(|(lk, lv)| {
                            json!({
                                "op": "test",
                                "path": format!("/metadata/labels/{}", pointer(lk.as_str())),
                                "value": lv,
                            })
                        })
                        .collect::<Vec<Value>>()
                })
                .unwrap_or_default();
            ops.extend(
                stale
                    .iter()
                    .map(|k| json!({"op": "remove", "path": format!("/data/{}", pointer(k))})),
            );
            ops.push(json!({
                "op": "replace",
                "path": format!("/metadata/annotations/{}", pointer(MANAGED_KEYS_ANNOTATION)),
                "value": kept.join(","),
            }));
            let patch = Value::Array(ops).to_string();
            self.run_for_status(tc.kubectl(&[
                "patch",
                "secret",
                s.name,
                "--type=json",
                "-p",
                &patch,
            ]))?;
            (self.log)(&format!(
                "removed keys no longer used from Secret {}/{}: {}",
                l.namespace,
                s.name,
                stale.join(", ")
            ));
            self.forget_pruned_secret_keys(tc, s)?;
        }
        Ok(())
    }

    /// The keys [`prunable`] removes from `s` are gone on purpose: drop them from the deployment
    /// record's deployed key names too, whether the prune or an earlier server-side apply removed
    /// them, so a later layout that places them again does not take them for lost credentials
    /// (BST-6113).
    fn forget_pruned_secret_keys(&self, tc: &TargetCtx, s: &secretplan::K8sSecret) -> Result<()> {
        let gone: Vec<&str> = PRUNABLE_SECRET_KEYS
            .iter()
            .filter(|(n, k)| *n == s.name && prunable(self.ctx.eff, s, k))
            .map(|(_, k)| *k)
            .collect();
        if gone.is_empty() {
            return Ok(());
        }
        if let Some(mut rec) = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )? && let Some(k) = rec.kubernetes.as_mut()
            && let Some(keys) = k.secret_keys.get_mut(s.name)
        {
            let before = keys.len();
            keys.retain(|x| !gone.contains(&x.as_str()));
            if keys.len() != before {
                rec.save(self.ctx.state)?;
            }
        }
        Ok(())
    }

    /// An Edge release that reads the control plane's admin keys from `ferrum-edge-credentials`
    /// (`ferrum-cp`, or `ferrum-edge` in database mode), is not in the layout `l`, and still has
    /// its gateway Deployment in the namespace.
    fn retained_admin_key_release(
        &self,
        tc: &TargetCtx,
        l: &kubernetes::Layout,
    ) -> Result<Option<&'static str>> {
        for release in ["ferrum-cp", "ferrum-edge"] {
            if l.releases.iter().any(|r| r.name == release) {
                continue;
            }
            let deployment = format!("{release}-ferrum-gateway");
            if !matches!(
                self.live_owner(tc, "deployment", &deployment)?,
                LiveOwner::Absent
            ) {
                return Ok(Some(release));
            }
        }
        Ok(None)
    }

    /// Create an object Bastion manages when absent (`kubectl create`, so a concurrent creator
    /// makes it fail instead of being overwritten); when it exists with this stack environment's
    /// ownership labels, server-side apply it if `update`, else keep it. An object without those
    /// labels is refused with `foreign` and never written. `what` is (kind, name, display name).
    /// Returns whether the object was written.
    fn put_owned(
        &self,
        tc: &TargetCtx,
        what: (&str, &str, &str),
        manifest: Vec<u8>,
        update: bool,
        foreign: &dyn Fn(&str) -> BastionError,
    ) -> Result<bool> {
        let (kind, name, display) = what;
        let ours = |m: Vec<u8>| -> Result<bool> {
            if update {
                self.run_for_status(tc.kubectl_apply(&["-"]).stdin(m))?;
            }
            Ok(update)
        };
        match self.live_owner(tc, kind, name)? {
            LiveOwner::Foreign(d) => Err(foreign(&d)),
            LiveOwner::Ours => ours(manifest),
            LiveOwner::Absent => {
                if self.create_if_absent(tc, manifest.clone())? {
                    return Ok(true);
                }
                match self.live_owner(tc, kind, name)? {
                    LiveOwner::Foreign(d) => Err(foreign(&d)),
                    LiveOwner::Ours => ours(manifest),
                    LiveOwner::Absent => Err(BastionError::failure(
                        "BST-6011",
                        format!("{display} was created and removed concurrently; retry"),
                    )),
                }
            }
        }
    }

    /// Read non-secret metadata `(fingerprint, storage)` from owned `ferrum-nexus-key-marker`
    /// ConfigMap if present. Returns `Ok((None, None))` when absent, failing closed with `BST-6113`
    /// if the ConfigMap is foreign or unreadable.
    pub fn nexus_key_marker_meta(
        &self,
        tc: &TargetCtx,
        ns: &str,
    ) -> Result<(Option<String>, Option<String>)> {
        match self.live_owner(tc, "configmap", kubernetes::NEXUS_KEY_MARKER_CM)? {
            LiveOwner::Absent => return Ok((None, None)),
            LiveOwner::Foreign(d) => {
                return Err(BastionError::failure(
                    "BST-6113",
                    format!(
                        "ConfigMap {ns}/{} exists without this stack environment's ownership labels ({d}); refusing to trust Nexus marker metadata",
                        kubernetes::NEXUS_KEY_MARKER_CM
                    ),
                ));
            }
            LiveOwner::Ours => {}
        }
        let spec = tc.kubectl(&[
            "get",
            "configmap",
            kubernetes::NEXUS_KEY_MARKER_CM,
            "--ignore-not-found",
            "-o",
            NEXUS_MARKER_META_FIELDS,
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "could not read metadata from ConfigMap {ns}/{}: {}",
                    kubernetes::NEXUS_KEY_MARKER_CM,
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let trimmed = out.stdout.trim_end_matches(&['\r', '\n'][..]);
        let (fp_raw, storage_raw) = trimmed.split_once('\t').unwrap_or((trimmed, ""));
        let fp = (!fp_raw.trim().is_empty()).then(|| fp_raw.trim().to_string());
        let storage = (!storage_raw.trim().is_empty()).then(|| storage_raw.trim().to_string());
        Ok((fp, storage))
    }

    /// Read the non-secret SHA-256 key fingerprint from owned `ferrum-nexus-key-marker` ConfigMap
    /// if present.
    fn nexus_key_marker_fingerprint(&self, tc: &TargetCtx, ns: &str) -> Result<Option<String>> {
        Ok(self.nexus_key_marker_meta(tc, ns)?.0)
    }

    /// Read a single non-secret annotation value from a Secret without accessing `.data`.
    pub fn secret_annotation(
        &self,
        tc: &TargetCtx,
        secret_name: &str,
        annotation_key: &str,
    ) -> Result<Option<String>> {
        let escaped = annotation_key.replace('.', r"\.");
        let jp = format!("jsonpath={{.metadata.annotations.{escaped}}}");
        let spec = tc.kubectl(&[
            "get",
            "secret",
            secret_name,
            "--ignore-not-found",
            "-o",
            &jp,
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6011",
                format!(
                    "could not read annotation '{annotation_key}' from Secret {secret_name}: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let val = out.stdout.trim();
        if val.is_empty() {
            Ok(None)
        } else {
            Ok(Some(val.to_string()))
        }
    }

    /// Check whether an owned Secret holds a non-empty value for `key` without printing any
    /// secret bytes (`go-template` returns only `"present"` or empty).
    pub fn secret_has_nonempty_key(
        &self,
        tc: &TargetCtx,
        secret_name: &str,
        key: &str,
    ) -> Result<bool> {
        let tmpl = format!(
            "go-template={{{{if .data}}}}{{{{if index .data \"{key}\"}}}}present{{{{end}}}}{{{{end}}}}"
        );
        let spec = tc.kubectl(&[
            "get",
            "secret",
            secret_name,
            "--ignore-not-found",
            "-o",
            &tmpl,
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6011",
                format!(
                    "could not check whether Secret {secret_name} holds key '{key}': {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        Ok(out.stdout.trim() == "present")
    }

    /// List all PersistentVolumeClaims in the target namespace as `(name, app.kubernetes.io/instance)`
    /// independent of Bastion ownership labels, so `destroy --delete-data` never deletes
    /// data-coupled Secrets while an unowned/restored PVC for that release still exists.
    pub fn list_pvcs_with_instance(&self, tc: &TargetCtx) -> Result<Vec<(String, String)>> {
        let spec = tc.kubectl(&[
            "get",
            "pvc",
            "-o",
            r#"jsonpath={range .items[*]}{.metadata.name}{"\t"}{.metadata.labels.app\.kubernetes\.io/instance}{"\n"}{end}"#,
        ]);
        let out = self.probe(&spec)?;
        if out.timed_out || !out.success() {
            return Err(BastionError::failure(
                "BST-6011",
                format!(
                    "could not list remaining PersistentVolumeClaims: {}",
                    self.redactor.redact(out.stderr.trim())
                ),
            ));
        }
        let mut res = Vec::new();
        for line in out.stdout.lines() {
            let trimmed = line.trim_end_matches('\r');
            if trimmed.trim().is_empty() {
                continue;
            }
            let (name, inst) = trimmed.split_once('\t').unwrap_or((trimmed, ""));
            res.push((name.trim().to_string(), inst.trim().to_string()));
        }
        Ok(res)
    }

    /// Create (if absent) or update (preserving existing fingerprint and monotonically merging
    /// storage precedence) the durable owned non-secret `ferrum-nexus-key-marker` ConfigMap in
    /// `ns` so even a fresh CI runner or a second `destroy --delete-data` after a stack edit
    /// detects prior Nexus encryption-key initialization, verifies local recovery keys against the
    /// target's SHA-256 fingerprint, and remembers referenced external Nexus database storage.
    /// When `preserve_existing_unknown` is true and no owned marker records a `storage` field yet,
    /// either an existing storage-less marker (`marker_exists`) OR a recovered existing live Nexus
    /// key on a pre-marker cluster (`recovered_existing_key`) is treated as `"unknown-legacy"`
    /// before merging. When the owned marker already records an explicit `storage` value (such as
    /// `"sqlite"` or `"managed-postgres"`), that cluster history is authoritative and is never
    /// escalated to `"unknown-legacy"`.
    pub fn ensure_nexus_key_marker(
        &self,
        tc: &TargetCtx,
        ns: &str,
        fingerprint: Option<&str>,
        storage: Option<&str>,
        preserve_existing_unknown: bool,
        recovered_existing_key: bool,
    ) -> Result<(bool, Option<String>)> {
        let marker_exists = matches!(
            self.live_owner(tc, "configmap", kubernetes::NEXUS_KEY_MARKER_CM)?,
            LiveOwner::Ours
        );
        let (existing_fp, existing_storage) = if marker_exists {
            self.nexus_key_marker_meta(tc, ns)?
        } else {
            (None, None)
        };
        let effective_existing_storage = match existing_storage.as_deref() {
            Some(s) => Some(s),
            None if (marker_exists || recovered_existing_key) && preserve_existing_unknown => {
                Some("unknown-legacy")
            }
            None => None,
        };
        if let (Some(existing), Some(incoming)) = (existing_fp.as_deref(), fingerprint)
            && existing != incoming
        {
            return Err(BastionError::failure(
                "BST-6113",
                format!(
                    "refusing to overwrite existing nexusSecretKey fingerprint in ConfigMap {ns}/{} with a mismatched key fingerprint for target {}",
                    kubernetes::NEXUS_KEY_MARKER_CM,
                    tc.target.name
                ),
            )
            .with_hint(
                "restore the original ferrum-nexus-credentials Secret matching the Nexus database",
            ));
        }
        let merged_fp = existing_fp.or_else(|| fingerprint.map(str::to_string));
        let rank = |m: &str| match m {
            "referenced" => 4,
            "unknown-legacy" => 3,
            "managed-postgres" => 2,
            "sqlite" => 1,
            _ => 0,
        };
        let merged_storage = match (effective_existing_storage, storage) {
            (Some(a), Some(b)) => Some(if rank(b) > rank(a) { b } else { a }.to_string()),
            (Some(a), None) => Some(a.to_string()),
            (None, Some(b)) => Some(b.to_string()),
            (None, None) => None,
        };
        let mut data = serde_json::Map::new();
        data.insert("secret".into(), json!("ferrum-nexus-credentials"));
        data.insert("key".into(), json!("secret-key"));
        if let Some(fp) = &merged_fp {
            data.insert("fingerprint".into(), json!(fp));
        }
        if let Some(st) = &merged_storage {
            data.insert("storage".into(), json!(st));
        }
        let marker = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {
                "name": kubernetes::NEXUS_KEY_MARKER_CM,
                "namespace": ns,
                "labels": render::k8s_labels(self.ctx.eff),
            },
            "data": data,
        })
        .to_string()
        .into_bytes();
        let changed = self.put_owned(
            tc,
            (
                "configmap",
                kubernetes::NEXUS_KEY_MARKER_CM,
                &format!("ConfigMap {ns}/{}", kubernetes::NEXUS_KEY_MARKER_CM),
            ),
            marker,
            merged_fp.is_some() || merged_storage.is_some(),
            &|d| {
                self.not_ours(
                    "BST-5304",
                    &format!("ConfigMap {ns}/{}", kubernetes::NEXUS_KEY_MARKER_CM),
                    d,
                    "Bastion never overwrites or adopts a ConfigMap it did not create: remove or rename that ConfigMap, or deploy to another namespace",
                )
            },
        )?;
        Ok((changed, merged_storage))
    }

    /// Create the Bastion-managed Secrets (contract 3.4) and generated TLS material. Secrets
    /// whose values are all Bastion-generated are created only if absent; Secrets fed from
    /// external references are applied (updated) on every deployment. Only Secrets carrying
    /// this stack environment's ownership labels are ever updated or kept.
    pub fn k8s_secrets(
        &self,
        tc: &TargetCtx,
        shared_run: &crate::state::RunJournal,
    ) -> Result<String> {
        let lay = self.layout(tc)?;
        let ns = lay.namespace.as_str();
        let (prev_nexus_storages, has_trusted_prior_nexus_storage): (BTreeSet<String>, bool) =
            crate::state::DeploymentRecord::load(
                self.ctx.state,
                self.ctx.stack(),
                self.ctx.env(),
                &tc.target.name,
            )?
            .and_then(|r| r.kubernetes)
            .filter(|k| {
                !k.nexus_storage_pending
                    && (k.secret_keys.contains_key("ferrum-nexus-credentials")
                        || k.secret_fingerprints
                            .contains_key(secretplan::NEXUS_SECRET_KEY))
            })
            .map(|k| {
                let s = k.all_nexus_storages();
                let trusted = !s.is_empty();
                (s, trusted)
            })
            .unwrap_or_default();
        self.verify_external_postgres_password_change(tc, lay)?;
        self.verify_external_nexus_secret_key_change(tc, lay)?;
        // Check from the live owned `Deployment/ferrum-nexus` pod template whether an already
        // installed Nexus workload actually consumes `ferrum-nexus-db` via `secretKeyRef`: only
        // then can updating `ferrum-nexus-db` in `k8s_secrets` immediately cause a running Nexus
        // pod to use a newly configured PostgreSQL backend before `StepKind::K8sRelease("ferrum-nexus")`
        // runs (never infer a consumer solely from an empty local DeploymentRecord or a leftover
        // `ferrum-nexus-db` Secret from a failed SQLite switch).
        let installed_nexus_consumes_db_secret = lay
            .secrets
            .iter()
            .any(|s| s.name == "ferrum-nexus-db" && s.mode == K8sSecretMode::Managed)
            && self.owned_nexus_deployment_consumes_secret(tc, "ferrum-nexus-db")?;
        let RecoveredK8sSecrets {
            values: recovered,
            missing_keys_in,
            stale_keys_in,
        } = self.recover_generated_k8s_secrets(tc, lay)?;
        let mut deployed_fingerprints: BTreeMap<String, String> = BTreeMap::new();
        let mut recorded_marker_storage: Option<String> = None;
        let mut created = Vec::new();
        let mut kept = Vec::new();
        let mut record = |written: bool, name: &str| {
            if written {
                created.push(name.to_string());
            } else {
                kept.push(name.to_string());
            }
        };
        // Resolve all Managed secret values and validate Adopted Secrets BEFORE mutating any
        // Secret or `ferrum-nexus-key-marker` in the cluster, so a missing env var, unreadable
        // file, or missing Adopted Secret (for example while attempting a referenced-DB switch)
        // never partially writes Secrets or promotes `ferrum-nexus-key-marker` storage.
        let mut prepared_managed: Vec<(&str, Vec<u8>, bool)> = Vec::new();
        // Fingerprints of the Edge admin and CP/DP keys this layout writes: the data planes' own
        // admin key must not equal a control-plane key (references validate apart, values may not).
        let mut edge_key_fps: BTreeMap<&'static str, String> = BTreeMap::new();
        let mut nexus_marker_fp: Option<String> = None;
        let mut external_nexus_key_fp: Option<String> = None;
        for s in &lay.secrets {
            match &s.mode {
                K8sSecretMode::Managed => {
                    let mut data = Vec::new();
                    let mut all_generated = true;
                    for k in &s.keys {
                        let (v, g) = self.key_value(lay, s.name, &k.source, &recovered)?;
                        if g {
                            match &k.source {
                                KeySource::Secret(gn) => {
                                    deployed_fingerprints.insert(
                                        (*gn).to_string(),
                                        format!(
                                            "sha256:{}",
                                            crate::util::sha256_hex(v.expose().as_bytes())
                                        ),
                                    );
                                }
                                KeySource::ManagedDatabaseUrl { .. } => {
                                    if let Some(pw) = v
                                        .expose()
                                        .strip_prefix("postgres://postgres:")
                                        .and_then(|rest| rest.split_once('@').map(|(pw, _)| pw))
                                        .filter(|pw| !pw.is_empty())
                                    {
                                        deployed_fingerprints.insert(
                                            secretplan::POSTGRES_PASSWORD.to_string(),
                                            format!(
                                                "sha256:{}",
                                                crate::util::sha256_hex(pw.as_bytes())
                                            ),
                                        );
                                    }
                                }
                                _ => {}
                            }
                        }
                        if let KeySource::Secret(n) = &k.source
                            && [
                                secretplan::EDGE_ADMIN_JWT,
                                secretplan::EDGE_ADMIN_JWT_VIEWER,
                                secretplan::EDGE_CP_DP_JWT,
                                secretplan::EDGE_DP_ADMIN_JWT,
                            ]
                            .contains(n)
                        {
                            edge_key_fps.insert(*n, crate::util::sha256_hex(v.expose().as_bytes()));
                        }
                        all_generated &= g;
                        data.push((k.key.to_string(), v));
                    }
                    // Keep listing stale keys as managed until they are pruned after the rollout:
                    // when the Secret is re-applied, the applied annotation replaces the live one
                    // that `prune_stale_secret_keys` reads, so it must name them too.
                    let managed_keys: Option<String> = stale_keys_in.get(s.name).map(|stale| {
                        let mut names: BTreeSet<&str> =
                            data.iter().map(|(k, _)| k.as_str()).collect();
                        names.extend(stale.iter().map(String::as_str));
                        names.into_iter().collect::<Vec<_>>().join(",")
                    });
                    let mut extra_annotations: Vec<(&str, &str)> = Vec::new();
                    if let Some(keys) = managed_keys.as_deref() {
                        extra_annotations.push((MANAGED_KEYS_ANNOTATION, keys));
                    }
                    if s.name == "ferrum-nexus-credentials" {
                        if let Some((_, v)) = data.iter().find(|(k, _)| k == "secret-key") {
                            validate_nexus_key_length(
                                &format!("Secret {ns}/ferrum-nexus-credentials/secret-key"),
                                v.expose(),
                            )?;
                        }
                        extra_annotations.push((
                            NEXUS_KEY_SOURCE_ANNOTATION,
                            if self.uses_generated_nexus_key(lay) {
                                "generated"
                            } else {
                                "external"
                            },
                        ));
                        if self.uses_generated_nexus_key(lay) {
                            nexus_marker_fp =
                                data.iter().find(|(k, _)| k == "secret-key").map(|(_, v)| {
                                    format!(
                                        "sha256:{}",
                                        crate::util::sha256_hex(v.expose().as_bytes())
                                    )
                                });
                        } else {
                            external_nexus_key_fp =
                                data.iter().find(|(k, _)| k == "secret-key").map(|(_, v)| {
                                    format!(
                                        "sha256:{}",
                                        crate::util::sha256_hex(v.expose().as_bytes())
                                    )
                                });
                        }
                    } else if s.name == "ferrum-edge-db" || s.name == "ferrum-nexus-db" {
                        let is_managed_pg = s
                            .keys
                            .iter()
                            .any(|k| matches!(k.source, KeySource::ManagedDatabaseUrl { .. }));
                        extra_annotations.push((
                            MANAGED_DB_URL_ANNOTATION,
                            if is_managed_pg { "true" } else { "false" },
                        ));
                    }
                    let manifest =
                        self.secret_manifest(ns, s.name, "Opaque", &data, &extra_annotations);
                    let update = !all_generated || missing_keys_in.contains(s.name);
                    prepared_managed.push((s.name, manifest, update));
                }
                K8sSecretMode::Adopted(n) => {
                    if !self.secret_exists(tc, n)? {
                        return Err(BastionError::usage(
                            "BST-6110",
                            format!(
                                "Secret {n} (referenced for {}) does not exist in namespace {ns}",
                                s.name
                            ),
                        ));
                    }
                    if s.name == "ferrum-nexus-credentials" {
                        let adopted_fp = self.verify_adopted_nexus_secret_key(tc, ns, lay, n)?;
                        external_nexus_key_fp = Some(adopted_fp);
                    }
                    record(false, n);
                }
                K8sSecretMode::External => {
                    if s.name == "ferrum-nexus-credentials" {
                        self.verify_external_secret_nexus_handoff(tc, ns, shared_run)?;
                    }
                }
            }
        }
        self.check_dp_admin_key(&edge_key_fps)?;
        let current_nexus_storage = nexus_storage_mode(self.ctx.eff, lay);
        let rank = |m: &str| match m {
            "referenced" => 4,
            "unknown-legacy" => 3,
            "managed-postgres" => 2,
            "sqlite" => 1,
            _ => 0,
        };
        let highest_prev = prev_nexus_storages
            .iter()
            .map(String::as_str)
            .max_by_key(|m| rank(m));
        let mut marker_written = false;
        // When an already-installed PostgreSQL Nexus workload consumes `ferrum-nexus-db`, durably
        // record the new backend in BOTH `ferrum-nexus-key-marker` and `DeploymentRecord` BEFORE
        // writing `ferrum-nexus-db`, so an interruption right after the Secret update can never
        // leave destroy unaware of a newly active referenced database.
        if installed_nexus_consumes_db_secret && let Some(current_st) = current_nexus_storage {
            let mut eff_st = current_st;
            if let Some(prev) = highest_prev
                && rank(prev) > rank(eff_st)
            {
                eff_st = prev;
            }
            recorded_marker_storage = self.record_nexus_storage_durable(
                tc,
                ns,
                eff_st,
                nexus_marker_fp.as_deref(),
                false,
                !has_trusted_prior_nexus_storage,
                recovered.contains_key(secretplan::NEXUS_SECRET_KEY),
            )?;
            marker_written = true;
        }
        for (secret_name, manifest, update) in prepared_managed {
            record(
                self.put_secret(tc, ns, secret_name, manifest, update)?,
                secret_name,
            );
        }
        if !marker_written && let Some(fp) = nexus_marker_fp {
            let current_storage = current_nexus_storage.unwrap_or("sqlite");
            // Do not promote a newly configured Nexus backend (e.g. SQLite -> referenced) in
            // `k8s_secrets` before `StepKind::K8sRelease("ferrum-nexus")` when no installed
            // Nexus pod consumes `ferrum-nexus-db`. Preserve previously established storage here;
            // `StepKind::K8sRelease("ferrum-nexus")` promotes the new driver right before
            // `helm upgrade ferrum-nexus`.
            let marker_storage_arg = if let Some(prev) = highest_prev {
                Some(prev)
            } else if current_storage != "referenced" {
                Some(current_storage)
            } else {
                None
            };
            let (_, merged_st) = self.ensure_nexus_key_marker(
                tc,
                ns,
                Some(fp.as_str()),
                marker_storage_arg,
                !has_trusted_prior_nexus_storage,
                recovered.contains_key(secretplan::NEXUS_SECRET_KEY),
            )?;
            recorded_marker_storage = merged_st;
        }
        for g in &lay.generated_tls {
            // Refuse before generating anything when either name belongs to someone else.
            let tls_owner = self.live_owner(tc, "secret", &g.name)?;
            if let LiveOwner::Foreign(d) = &tls_owner {
                return Err(self.foreign_secret(ns, &g.name, d));
            }
            let ca_owner = match &g.ca_secret {
                Some(ca) => Some((ca, self.live_owner(tc, "secret", ca)?)),
                None => None,
            };
            if let Some((ca, LiveOwner::Foreign(d))) = &ca_owner {
                return Err(self.foreign_secret(ns, ca, d));
            }
            let mut fresh_ca = None;
            if tls_owner == LiveOwner::Absent {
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
                let manifest = self.secret_manifest(ns, &g.name, "kubernetes.io/tls", &data, &[]);
                let written = self.put_secret(tc, ns, &g.name, manifest, false)?;
                if written {
                    fresh_ca = Some(tls.ca_pem.clone());
                }
                record(written, &g.name);
            } else {
                record(false, &g.name);
            }
            let Some((ca, owner)) = ca_owner else {
                continue;
            };
            let live_ca = |name: &str| -> Result<String> {
                let out = self.run_read(&tc.kubectl(&[
                    "get",
                    "secret",
                    name,
                    "-o",
                    "jsonpath={.data.ca\\.crt}",
                ]))?;
                let pem = base64::engine::general_purpose::STANDARD
                    .decode(out.stdout.trim())
                    .map_err(|e| {
                        BastionError::failure("BST-6201", format!("{name}: ca.crt: {e}"))
                    })?;
                Ok(String::from_utf8_lossy(&pem).into_owned())
            };
            let is_fresh = fresh_ca.is_some();
            let ca_pem = match fresh_ca {
                Some(p) => p,
                None => live_ca(&g.name)?,
            };
            // A CA Secret of ours is kept when it holds the CA of the server Secret, whatever the
            // line breaks of a bundle are. One that does not is of an earlier chain: a run stopped
            // between the writes of the two.
            let compact = |pem: &str| pem.split_whitespace().collect::<String>();
            if owner == LiveOwner::Ours
                && !is_fresh
                && (tls_owner != LiveOwner::Ours
                    || ca_pem.trim().is_empty()
                    || compact(&live_ca(ca)?).contains(&compact(&ca_pem)))
            {
                record(false, ca);
                continue;
            }
            let manifest = self.secret_manifest(
                ns,
                ca,
                "Opaque",
                &[("ca.crt".into(), SecretValue::new(ca_pem))],
                &[],
            );
            // The current chain replaces a CA Secret of ours from an earlier chain.
            let update = owner == LiveOwner::Ours;
            record(self.put_secret(tc, ns, ca, manifest, update)?, ca);
        }
        // Persist deployed managed Secret key names only AFTER creating/updating Secrets succeeds,
        // so future deploys can distinguish a missing previously deployed key (BST-6113) from a
        // genuinely newly introduced key.
        if let Some(mut rec) = crate::state::DeploymentRecord::load(
            self.ctx.state,
            self.ctx.stack(),
            self.ctx.env(),
            &tc.target.name,
        )? && let Some(k) = rec.kubernetes.as_mut()
        {
            for s in &lay.secrets {
                if s.mode != K8sSecretMode::Managed {
                    continue;
                }
                let entry = k.secret_keys.entry(s.name.to_string()).or_default();
                for key in &s.keys {
                    let kn = key.key.to_string();
                    if !entry.contains(&kn) {
                        entry.push(kn);
                    }
                }
                entry.sort();
            }
            for (gn, fp) in deployed_fingerprints {
                k.secret_fingerprints.insert(gn, fp);
            }
            if let Some(fp) = external_nexus_key_fp {
                k.external_nexus_key_fingerprint = Some(fp);
            }
            if let Some(st) = recorded_marker_storage {
                k.add_nexus_storage(&st);
                k.nexus_storage_pending = false;
            } else if installed_nexus_consumes_db_secret
                && let Some(st) = nexus_storage_mode(self.ctx.eff, lay)
            {
                k.add_nexus_storage(st);
                k.nexus_storage_pending = false;
            }
            rec.save(self.ctx.state)?;
        }
        Ok(format!(
            "Secrets created/updated: [{}]; kept existing: [{}]",
            created.join(", "),
            kept.join(", ")
        ))
    }

    /// The Edge file-mode resources ConfigMap: created when absent, updated only when it carries
    /// this stack environment's ownership labels; one without them (managed by hand or by
    /// GitForgeOps) is never overwritten or adopted (BST-5304).
    pub fn k8s_config(&self, tc: &TargetCtx) -> Result<String> {
        let lay = self.layout(tc)?;
        let Some(path) = &lay.config_file else {
            return Ok("no file-mode configuration".into());
        };
        let ns = lay.namespace.as_str();
        let text =
            std::fs::read_to_string(path).map_err(|e| BastionError::io(path.display(), e))?;
        let cm = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": kubernetes::CONFIG_MAP, "namespace": ns, "labels": render::k8s_labels(self.ctx.eff)},
            "data": {"config.yaml": text},
        });
        self.put_owned(
            tc,
            (
                "configmap",
                kubernetes::CONFIG_MAP,
                &format!("ConfigMap {ns}/{}", kubernetes::CONFIG_MAP),
            ),
            cm.to_string().into_bytes(),
            true,
            &|d| self.foreign_config_map(ns, d),
        )?;
        Ok(format!(
            "ConfigMap {} from {}",
            kubernetes::CONFIG_MAP,
            path.display()
        ))
    }

    /// Every namespaced resource type the API server can list ([`NAMESPACE_DISCOVERY`]), minus
    /// [`ignored_namespace_resource`]. A discovery that fails (an RBAC refusal, an aggregated
    /// API that does not answer) or that returns nothing usable is an error: what is in the
    /// namespace would otherwise be guessed.
    pub fn namespaced_resources(&self, tc: &TargetCtx) -> Result<Vec<String>> {
        let out = self.run_read(&tc.kubectl(NAMESPACE_DISCOVERY))?;
        parse_namespaced_resources(&out.stdout)
    }

    /// Objects in the target's namespace, of every listable namespaced type (custom resources
    /// included), that do not carry this stack environment's ownership labels, as `kind/name`.
    /// Kubernetes-created defaults (the `kube-root-ca.crt` ConfigMap, the `default`
    /// ServiceAccount and its legacy `default-token-*` Secret), objects already being deleted and
    /// dependents whose owner is listed too (the owner is judged instead) are not counted.
    /// Dependents whose owner is gone (the garbage collector has not removed them yet) are waited
    /// for, up to [`NAMESPACE_GC_WAIT`], and counted when they remain. Only names, uids, labels,
    /// owner uids, types and deletion timestamps are read (never Secret data). A discovery or
    /// listing that fails or cannot be parsed is an error: the namespace is then kept.
    pub fn foreign_objects(&self, tc: &TargetCtx) -> Result<Vec<String>> {
        let resources = self.namespaced_resources(tc)?.join(",");
        let spec = tc.kubectl(&["get", &resources, "-o", NAMESPACE_LISTING]);
        let deadline = std::time::Instant::now() + NAMESPACE_GC_WAIT;
        loop {
            let out = self.run_read(&spec)?;
            let listing = parse_namespace_objects(self.ctx.eff, &out.stdout)?;
            if !listing.foreign.is_empty()
                || listing.pending.is_empty()
                || std::time::Instant::now() >= deadline
            {
                let mut left = listing.foreign;
                left.extend(
                    listing.pending.into_iter().map(|p| {
                        format!("{p} (its owner is gone but it was not garbage-collected)")
                    }),
                );
                return Ok(left);
            }
            (self.log)(&format!(
                "waiting for the garbage collector to remove {}",
                listing.pending.join(", ")
            ));
            std::thread::sleep(NAMESPACE_GC_POLL);
        }
    }

    /// The live workloads of every release of the target, by release: one read for all of them,
    /// made on first use. Empty when there is nothing to share (a single release) or the read
    /// failed; each release then does its own, which also gives it its own error.
    fn shared_workloads<'l>(
        &self,
        tc: &TargetCtx,
        live: &'l mut LiveWorkloads,
    ) -> &'l BTreeMap<String, Vec<Value>> {
        live.0.get_or_insert_with(|| {
            let mut by_release: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            let names: BTreeSet<&str> = tc
                .layout
                .iter()
                .flat_map(|l| l.releases.iter().map(|r| r.name.as_str()))
                .collect();
            if names.len() < 2 {
                return by_release;
            }
            let names: Vec<&str> = names.into_iter().collect();
            let selector = format!("{INSTANCE_LABEL} in ({})", names.join(","));
            let Ok(items) = self
                .run(&live_workloads_cmd(tc, &selector))
                .and_then(|out| parse_live_workloads(&out.stdout))
            else {
                return by_release;
            };
            by_release.extend(names.iter().map(|n| (n.to_string(), Vec::new())));
            for i in items {
                let release = i
                    .pointer("/metadata/labels")
                    .and_then(|l| l.get(INSTANCE_LABEL))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(r) = release {
                    by_release.entry(r).or_default().push(i);
                }
            }
            by_release
        })
    }

    /// Drift of a release's workloads (read-only): the Deployments and StatefulSets of
    /// `helm get manifest` (what was rendered for the release) against the live ones selected
    /// with `app.kubernetes.io/instance=<release>`: missing workloads, `spec.replicas` and
    /// container images. Items: (resource, status, detail). `live` holds what earlier releases
    /// of the same target read.
    pub fn workload_drift(
        &self,
        tc: &TargetCtx,
        release: &str,
        live: &mut LiveWorkloads,
    ) -> Result<Vec<(String, &'static str, String)>> {
        let manifest = self.run_read(&tc.helm(&["get", "manifest", release]))?;
        let rendered = rendered_workloads(&manifest.stdout)?;
        // The target's shared read answers for the release only when it holds every rendered
        // workload with all that is compared below: a missing or incomplete one, like a shared
        // read that failed, is judged by the release's own.
        let shared = self.shared_workloads(tc, live).get(release);
        let items = match shared {
            Some(items)
                if rendered.iter().all(|w| {
                    find_workload(items, w).is_some_and(|l| missing_field(l, w).is_none())
                }) =>
            {
                items.clone()
            }
            _ => {
                let selector = format!("{INSTANCE_LABEL}={release}");
                let out = self.run_read(&live_workloads_cmd(tc, &selector))?;
                parse_live_workloads(&out.stdout)?
            }
        };
        let mut out = Vec::new();
        for w in rendered {
            let resource = format!("{} {}", w.kind.to_ascii_lowercase(), w.name);
            let Some(l) = find_workload(&items, &w) else {
                out.push((
                    resource,
                    "drifted",
                    format!("missing (rendered by release {release})"),
                ));
                continue;
            };
            if let Some(field) = missing_field(l, &w) {
                out.push((
                    resource,
                    "not-checked",
                    format!("the live object was read without a usable {field}"),
                ));
                continue;
            }
            let lw = workload_of(l);
            let mut diffs = Vec::new();
            if let Some(want) = w.replicas
                && let Some(have) = lw.replicas
                && have != want
            {
                diffs.push(format!("replicas {have}, rendered {want}"));
            }
            for (c, image) in &w.containers {
                match lw.containers.iter().find(|(n, _)| n == c) {
                    None => diffs.push(format!("container {c} missing")),
                    Some((_, live_image)) if live_image != image => diffs.push(format!(
                        "container {c} image {live_image}, rendered {image}"
                    )),
                    Some(_) => {}
                }
            }
            if diffs.is_empty() {
                out.push((
                    resource,
                    "in-sync",
                    format!(
                        "{}images match",
                        w.replicas
                            .map(|r| format!("replicas {r}, "))
                            .unwrap_or_default()
                    ),
                ));
            } else {
                out.push((resource, "drifted", diffs.join("; ")));
            }
        }
        Ok(out)
    }

    // --- vm ----------------------------------------------------------------------------------

    /// `BASTION_SECRET_*` variables for this target's ansible-playbook (contract section 4).
    pub fn vm_env(&self, t: &crate::model::Target) -> Result<Vec<(String, SecretValue)>> {
        let eff = self.ctx.eff;
        let mut out = Vec::new();
        for (var, src) in render::vm::secret_env_sources(eff, t) {
            let v = match src {
                render::vm::EnvSource::Secret(n) => self.resolver.secret(eff, n)?,
                render::vm::EnvSource::DatabaseUrl(k) => self.resolver.database_url(eff, &k)?,
            };
            out.push((var.to_string(), v));
        }
        let mut edge_key_fps: BTreeMap<&'static str, String> = BTreeMap::new();
        for (secret, var) in render::vm::EDGE_SECRET_VARS
            .iter()
            .map(|(secret, _, var)| (*secret, *var))
            .chain([(
                secretplan::EDGE_DP_ADMIN_JWT,
                render::vm::EDGE_DP_ADMIN_JWT_VAR,
            )])
        {
            if let Some((_, v)) = out.iter().find(|(name, _)| name == var) {
                edge_key_fps.insert(secret, crate::util::sha256_hex(v.expose().as_bytes()));
            }
        }
        self.check_dp_admin_key(&edge_key_fps)?;
        Ok(out)
    }

    /// Refuse (BST-3045) a data-plane admin key whose value is one of the control plane's keys.
    /// `resolved` holds the SHA-256 of the Edge keys this target resolved, by `spec.secrets` name;
    /// nothing is checked for a target that resolved no data-plane key.
    fn check_dp_admin_key(&self, resolved: &BTreeMap<&'static str, String>) -> Result<()> {
        let Some(dp) = resolved.get(secretplan::EDGE_DP_ADMIN_JWT) else {
            return Ok(());
        };
        for other in [
            secretplan::EDGE_ADMIN_JWT,
            secretplan::EDGE_ADMIN_JWT_VIEWER,
            secretplan::EDGE_CP_DP_JWT,
        ] {
            // A target that runs only data planes resolves no control-plane admin key: resolve it
            // for the comparison when its value is one Bastion reads (not a generated value, which
            // is random, nor a `kubernetes:`/`externalSecret` reference, which Bastion never reads
            // and validation compares by reference). Best effort: a runner that deploys only data
            // planes need not have access to the control plane's keys.
            let fp = match resolved.get(other) {
                Some(fp) => Some(fp.clone()),
                None => match self.ctx.eff.secrets.get(other) {
                    None
                    | Some(
                        SecretRef::Generate(_)
                        | SecretRef::Kubernetes(_)
                        | SecretRef::ExternalSecret(_),
                    ) => None,
                    Some(_) => self
                        .resolver
                        .secret(self.ctx.eff, other)
                        .ok()
                        .map(|v| crate::util::sha256_hex(v.expose().as_bytes())),
                },
            };
            if fp.as_ref() == Some(dp) {
                return Err(BastionError::usage(
                    "BST-3045",
                    format!(
                        "edgeDpAdminJwt resolves to the same value as {other}: data planes must not hold a control-plane key; give them a key of their own"
                    ),
                ));
            }
        }
        Ok(())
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
                self.run_for_status(tc.tofu(&["init", "-input=false"]).ok_or_else(none)?)?;
                Ok("initialized".into())
            }
            StepKind::InfraPlan => {
                let out = self.run(
                    &tc.tofu(&[
                        "plan",
                        "-input=false",
                        &format!("-out={}", render::infra::run_plan_file(&self.run_id)),
                    ])
                    .ok_or_else(none)?,
                )?;
                Ok(plan_summary(&out.stdout))
            }
            _ => {
                // Only the plan this run created and gated, never another run's saved plan.
                let plan_file = render::infra::run_plan_file(&self.run_id);
                let wd = tc.infra_dir().ok_or_else(none)?;
                let show = tc
                    .tofu(&["show", "-json", &plan_file])
                    .ok_or_else(none)?
                    // The plan JSON holds state values, sensitive ones included: never shown
                    // or recorded.
                    .sensitive();
                let apply = tc
                    .tofu(&["apply", "-input=false", &plan_file])
                    .ok_or_else(none)?;
                let applied = self
                    .run_read(&show)
                    .and_then(|out| {
                        check_apply_plan_owner(
                            &out.stdout,
                            self.ctx.stack(),
                            self.ctx.env(),
                            &render::infra::target_label(&tc.target.name),
                        )
                    })
                    .and_then(|()| self.run_for_status(apply));
                // Applied, refused or failed, the saved plan is spent (OpenTofu refuses a stale
                // plan) and can hold sensitive values: remove it.
                let _ = std::fs::remove_file(wd.join(&plan_file));
                applied?;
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
        self.ctx
            .state
            .outputs_file(self.ctx.stack(), self.ctx.env(), target)
    }

    // --- verification ------------------------------------------------------------------------

    pub fn verify_target(&self, tc: &TargetCtx) -> Result<Vec<Check>> {
        let eff = self.ctx.eff;
        let t = &tc.target;
        // Whether the machines are the deployed ones, as far as Bastion can tell.
        let mut hosts_verified = true;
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
                            // A data plane keeps its admin API on plaintext loopback: it never
                            // holds the admin TLS key. One deployed before that still serves TLS
                            // until it is redeployed, so its probe falls back to TLS.
                            let dp = r.edge_mode == Some("dp");
                            if tls && !dp {
                                args.extend(["--tls", "--tls-no-verify"]);
                            }
                            let mut o = self.probe(&tc.kubectl(&args))?;
                            if tls && dp && !o.success() {
                                args.extend(["--tls", "--tls-no-verify"]);
                                o = self.probe(&tc.kubectl(&args))?;
                            }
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
                let endpoints = self.endpoints(&t.name);
                if endpoints.is_empty() {
                    check(
                        "blueprint gateway_endpoints",
                        Err(format!(
                            "no gateway_endpoints in {} (run provision first)",
                            p.display()
                        )),
                    );
                }
                let internal = internal_lb(t);
                for e in &endpoints {
                    let (ok, skipped, detail) = self.probe_endpoint(e, internal.as_deref())?;
                    checks.push(Check {
                        target: t.name.clone(),
                        name: format!("endpoint {} {}:{}", e.name, e.address, e.port),
                        ok,
                        skipped,
                        detail: self.redactor.redact(&detail),
                    });
                }
            }
            TargetType::Vm => {
                if !tc.dir.join(render::vm::VERIFY_PLAYBOOK).is_file() {
                    return Err(BastionError::missing(
                        "BST-6120",
                        "the Ansible bundle (ansible/playbooks/verify.yml) is not part of this ferrum-bastion build",
                    ));
                }
                let external = t.vm.as_ref().is_some_and(|v| v.inventory_file.is_some());
                // An external inventory may have gained hosts that were not deployed yet.
                let limit = self
                    .checked
                    .filter(|d| external && !d.place.vm_hosts.is_empty())
                    .map(|d| d.place.vm_hosts.join(","));
                let o = self.probe(&tc.ansible_with_opts(
                    self.ctx,
                    render::vm::VERIFY_PLAYBOOK,
                    &[],
                    None,
                    limit.as_deref(),
                ))?;
                let completed = ansible_completed_host_ids(&o.stdout, "verify");
                let completed_names: BTreeSet<String> = completed.keys().cloned().collect();
                let mut expected: BTreeSet<String> = tc
                    .target
                    .vm
                    .as_ref()
                    .map(|v| v.hosts.iter().map(|h| h.name.clone()).collect())
                    .unwrap_or_default();
                let ext_err = if external {
                    match self.resolve_external_vm_hosts(tc, false) {
                        Ok(hosts) => {
                            if limit.is_none() {
                                expected.extend(hosts);
                            }
                            None
                        }
                        Err(e) => Some(e.message),
                    }
                } else {
                    None
                };
                let (hosts, recorded_ids) = match self.checked {
                    Some(d) => (d.place.vm_hosts.clone(), d.place.vm_host_ids.clone()),
                    None => crate::state::DeploymentRecord::load(
                        self.ctx.state,
                        self.ctx.stack(),
                        self.ctx.env(),
                        &tc.target.name,
                    )?
                    .map(|r| (r.vm_hosts, r.vm_host_ids))
                    .unwrap_or_default(),
                };
                expected.extend(hosts);
                let missing: Vec<String> = expected.difference(&completed_names).cloned().collect();
                let id_mismatch = vm_host_id_mismatch(&recorded_ids, &completed, &[]);
                let verified = if let Some(err) = ext_err {
                    Err(err)
                } else if !o.success() {
                    Err(tail(&self.redactor, &o.stdout, 5))
                } else if completed.is_empty() {
                    Err("ansible-playbook verify.yml exited 0 without completing on any Ferrum host (missing BASTION_PLAYBOOK_COMPLETE marker or PLAY RECAP entry)".into())
                } else if !missing.is_empty() {
                    Err(format!(
                        "playbook verify.yml did not cover recorded VM host(s): {} (pass --retire-vm-host <host> on deploy/destroy if decommissioned)",
                        missing.join(", ")
                    ))
                } else if let Some(mismatch) = id_mismatch {
                    Err(format!(
                        "{mismatch} (confirm the original machine is stopped and pass --accept-vm-host-id <host> on deploy/destroy to adopt the rebuilt machine)"
                    ))
                } else {
                    Ok("passed".into())
                };
                hosts_verified = verified.is_ok();
                check("playbook verify.yml", verified);
            }
        }
        if eff.products.anvil.acceptance.unwrap_or(false) {
            // Nothing is sent to a machine that may not be the deployed one.
            let result = if hosts_verified {
                self.anvil(tc)
            } else {
                Err(AnvilError::NotRun(
                    "the hosts did not pass the check `playbook verify.yml`, so they may not be the ones that were deployed",
                ))
            };
            let (ok, skipped, detail) = match result {
                Ok(d) => (true, false, d),
                Err(AnvilError::Failed(d)) => (false, false, d),
                Err(AnvilError::NotRun(why)) => (false, true, format!("not run: {why}")),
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

    /// Probe one blueprint gateway endpoint from this machine: an HTTP(S) request with curl
    /// for the `http` / `https` endpoints (any complete HTTP response counts: a 404 still
    /// proves Edge answers; the certificate is not verified), a TCP connect for other TCP
    /// endpoints. UDP (HTTP/3) is not probed. A failure behind an internal load balancer is
    /// reported skipped with the reason, never passed. Returns (ok, skipped, detail).
    fn probe_endpoint(&self, e: &Endpoint, internal: Option<&str>) -> Result<(bool, bool, String)> {
        if e.udp() {
            return Ok((
                false,
                true,
                format!(
                    "UDP endpoint ({}): not probed, Bastion has no QUIC client",
                    e.protocol
                ),
            ));
        }
        let result: std::result::Result<String, String> = match e.name.as_str() {
            "http" | "https" => {
                let url = e.url(&e.name);
                let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
                let mut args = vec![
                    "--silent",
                    "--show-error",
                    "--output",
                    null,
                    "--write-out",
                    "%{http_code}",
                    "--connect-timeout",
                    "10",
                    "--max-time",
                    "20",
                ];
                if e.name == "https" {
                    args.push("--insecure");
                }
                args.push(url.as_str());
                let spec = CommandSpec::new("curl", args).timeout(Duration::from_secs(30));
                let o = self.probe(&spec)?;
                let code = o.stdout.trim();
                if o.success() && code.len() == 3 && code != "000" {
                    Ok(format!("{url}: HTTP {code}"))
                } else {
                    let why = tail(&self.redactor, &o.stderr, 2);
                    Err(format!(
                        "{url}: no HTTP response{}",
                        if why.is_empty() {
                            String::new()
                        } else {
                            format!(" ({why})")
                        }
                    ))
                }
            }
            _ => tcp_connect(&e.address, e.port, Duration::from_secs(10))
                .map(|a| format!("TCP connect to {a} succeeded")),
        };
        Ok(match (result, internal) {
            (Ok(d), _) => (true, false, d),
            (Err(d), Some(why)) => (
                false,
                true,
                format!(
                    "not reachable from this machine: {why}; verify from inside the network ({d})"
                ),
            ),
            (Err(d), None) => (false, false, d),
        })
    }

    /// The blueprint's gateway endpoints: of the deployment being checked, else as last applied.
    fn endpoints(&self, target: &str) -> Vec<Endpoint> {
        match self.checked {
            Some(d) => d.endpoints.clone(),
            None => gateway_endpoints(&self.outputs_file(target)),
        }
    }

    /// Gateway proxy base URL reachable from this machine, or why there is none.
    pub fn proxy_url(&self, tc: &TargetCtx) -> std::result::Result<String, &'static str> {
        let t = &tc.target;
        if let Some(why) = no_proxy_address(self.ctx.eff, t) {
            return Err(why);
        }
        match t.kind {
            TargetType::Compose => {
                let c = t.compose.clone().unwrap_or_default();
                let bind = c.bind_address.unwrap_or_else(|| "127.0.0.1".into());
                let host = if bind == "0.0.0.0" {
                    "127.0.0.1".to_string()
                } else {
                    bind
                };
                Ok(format!(
                    "http://{}:{}",
                    render::vm::url_host(&host),
                    c.ports.proxy_http.unwrap_or(8000)
                ))
            }
            // The first `http` endpoint of the blueprint's load balancer.
            TargetType::Vm if render::vm::blueprint_installed(t) => self
                .endpoints(&t.name)
                .into_iter()
                .find(|e| e.name == "http" && !e.udp())
                .map(|e| e.url("http"))
                .ok_or("the infrastructure outputs name no http endpoint (gateway_endpoints)"),
            TargetType::Vm => render::vm::proxy_host(self.ctx.eff, t)
                .map(|h| format!("http://{}:8000", render::vm::url_host(&h.address))),
            TargetType::Kubernetes => Err(IN_CLUSTER_PROXY),
        }
    }

    /// Run the Anvil acceptance suite.
    fn anvil(&self, tc: &TargetCtx) -> std::result::Result<String, AnvilError> {
        let eff = self.ctx.eff;
        let url = self.proxy_url(tc).map_err(AnvilError::NotRun)?;
        let load = eff.products.anvil.load.clone().unwrap_or_default();
        let document = if load.enabled.unwrap_or(false) && self.allow_load_test {
            Some(load_suite(std::env::var(LOAD_SUITE).ok())?)
        } else {
            None
        };
        let files: Vec<_> = crate::embedded::under("integrations/anvil/").collect();
        if files.is_empty() {
            return Err(AnvilError::Failed(
                "integrations/anvil is not part of this ferrum-bastion build".into(),
            ));
        }
        let root = self
            .ctx
            .state
            .runtime_dir()
            // Per target: targets of one wave run concurrently and each removes its own copy.
            .join(format!("anvil-{}-{}", self.run_id, tc.target.name));
        let res = (|| -> Result<CommandOutput> {
            for f in &files {
                let rel = f.path.trim_start_matches("integrations/anvil/");
                write_atomic(
                    &root.join(rel),
                    f.contents,
                    Some(if f.executable { 0o700 } else { 0o600 }),
                )?;
            }
            if let Some(text) = &document {
                write_atomic(&root.join(LOAD_COPY), text.as_bytes(), Some(0o600))?;
            }
            let report = self
                .ctx
                .state
                .root
                .join("reports")
                .join(&self.run_id)
                .join(&tc.target.name);
            let load = document.as_ref().map(|_| &load);
            self.probe(&acceptance_command(&root, &url, &report, load))
        })();
        let _ = std::fs::remove_dir_all(&root);
        match res {
            Ok(o) if o.success() => Ok(format!("passed against {url}")),
            Ok(o) if o.status == Some(6) => {
                Err(AnvilError::Failed("anvil is not installed (exit 6)".into()))
            }
            Ok(o) => Err(AnvilError::Failed(format!(
                "exit {:?}: {}",
                o.status,
                acceptance_failure(&self.redactor, &o)
            ))),
            Err(e) => Err(AnvilError::Failed(e.message)),
        }
    }
}

/// The variable of `integrations/anvil/run-acceptance.sh` that names the requests to send.
const LOAD_SUITE: &str = "BASTION_ANVIL_OPENAPI";

/// Bastion's copy of that document, beside its copy of the script: what was checked is what Anvil
/// reads, also when the caller's file changes meanwhile.
const LOAD_COPY: &str = "load-test.openapi";

/// The most that Anvil reads of a document.
const MAX_LOAD_SUITE: u64 = 32 * 1024 * 1024;

/// The OpenAPI document of a load test from the caller's [`LOAD_SUITE`]. The bundled suite has no
/// real route, so the script refuses a load test without one. Refused when the document itself
/// sends requests elsewhere than to the gateway under test. A redirect that the gateway answers
/// with is out of its reach: Anvil follows it, also to another host, and has no switch against
/// that for imported requests.
fn load_suite(given: Option<String>) -> std::result::Result<String, AnvilError> {
    let path = given.filter(|p| !p.is_empty()).ok_or_else(|| {
        AnvilError::Failed(format!(
            "the load test needs {LOAD_SUITE}, an OpenAPI document that names real routes of the gateway"
        ))
    })?;
    let failed = |why: String| AnvilError::Failed(format!("{LOAD_SUITE} {why}"));
    let path = std::path::absolute(&path)
        .map_err(|e| failed(format!("is not a path: {e}")))?
        .display()
        .to_string();
    let text = read_load_suite(&path).map_err(failed)?;
    // JSON first, as Anvil does: YAML does not take every escape of a JSON string.
    let doc: Value = serde_json::from_str(&text)
        .or_else(|_| serde_norway::from_str(&text))
        .map_err(|e| failed(format!("is neither JSON nor YAML: {path}: {e}")))?;
    // Anvil also imports other formats, whose requests carry complete URLs. It knows XML and a curl
    // command by the start of the text, whatever follows.
    let start = text.trim_start_matches(|c: char| c.is_whitespace() || "\u{feff}$".contains(c));
    let word = start.split_whitespace().next().unwrap_or_default();
    let other = start.starts_with('<') || word.ends_with("curl") || word.ends_with("curl.exe");
    if other || (doc.get("openapi").is_none() && doc.get("swagger").is_none()) {
        return Err(failed(format!("is not an OpenAPI document: {path}")));
    }
    if let Some(why) = leaves_the_gateway(&doc) {
        return Err(failed(format!("{why}: {path}")));
    }
    Ok(text)
}

/// The text of the file at `path`, or why there is none.
fn read_load_suite(path: &str) -> std::result::Result<String, String> {
    use std::io::Read as _;
    let unreadable = |e: std::io::Error| format!("is not a readable file: {path}: {e}");
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // A pipe without a writer would block the open; it is refused below.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        rustix::fs::OFlags::NONBLOCK.bits() as i32,
    );
    let file = options.open(path).map_err(unreadable)?;
    if !file.metadata().map_err(unreadable)?.is_file() {
        return Err(format!("is not a regular file: {path}"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_LOAD_SUITE + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_LOAD_SUITE {
        return Err(format!(
            "is larger than 32 MiB, the most that Anvil reads: {path}"
        ));
    }
    String::from_utf8(bytes).map_err(|_| format!("is not UTF-8 text: {path}"))
}

/// Why a request of an OpenAPI document would not go to the address that Anvil is given. Anvil
/// appends the path to that address as it is written, and it sends the requests of a path or an
/// operation with servers of its own to them. It follows the `$ref` of a path within the document
/// and fetches no other.
fn leaves_the_gateway(doc: &Value) -> Option<String> {
    // The targets that were looked at, for all paths: many can refer to the same long chain.
    let mut seen = BTreeSet::new();
    for (route, item) in doc.get("paths")?.as_object()? {
        if route.starts_with("x-") {
            continue;
        }
        if !route.starts_with('/') {
            return Some(format!(
                "has the path {route}, and without a `/` at its start it could change the host or the port of the gateway under test"
            ));
        }
        let mut at = format!("/paths/{}", crate::util::escape_pointer(route));
        let mut item = item;
        loop {
            if let Some(servers) = servers_of(item, &at) {
                return Some(format!(
                    "names servers for the path {route} ({servers}), and its requests would go there instead of to the gateway under test; only `servers` at the top level of the document are allowed"
                ));
            }
            let target = item
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix('#'))
                .map(crate::util::percent_decode);
            let Some((target, next)) = target.and_then(|t| doc.pointer(&t).map(|v| (t, v))) else {
                break;
            };
            if !seen.insert(target.clone()) {
                break;
            }
            (item, at) = (next, target);
        }
    }
    None
}

/// Where the path item at `at` names servers: for all of its operations or for one. Anvil reads
/// operations from these fields only, and an empty list counts as none.
fn servers_of(item: &Value, at: &str) -> Option<String> {
    let named = |v: &Value, at: String| {
        let list = v.get("servers")?.as_array()?;
        (!list.is_empty()).then(|| format!("{at}/servers"))
    };
    let methods = [
        "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
    ];
    named(item, at.to_string())
        .or_else(|| {
            let mut fields = methods.iter().filter_map(|m| Some((m, item.get(m)?)));
            fields.find_map(|(m, op)| named(op, format!("{at}/{m}")))
        })
        .or_else(|| {
            let at = format!("{at}/additionalOperations");
            let mut more = item.get("additionalOperations")?.as_object()?.iter();
            more.find_map(|(m, op)| named(op, format!("{at}/{}", crate::util::escape_pointer(m))))
        })
}

/// The command of an acceptance run from the copy of the suite in `root`, with the load test of
/// [`LOAD_COPY`] when one is requested.
fn acceptance_command(
    root: &Path,
    url: &str,
    report: &Path,
    load: Option<&crate::model::AnvilLoad>,
) -> CommandSpec {
    let mut args = vec![
        "--base-url".to_string(),
        url.to_string(),
        "--report-dir".into(),
        report.display().to_string(),
    ];
    let mut timeout = Duration::from_secs(3600);
    if let Some(load) = load {
        let duration = load.duration_seconds.unwrap_or(30);
        // The load runs after the acceptance run and for all of its duration.
        timeout += Duration::from_secs(duration.into());
        args.extend([
            "--load".to_string(),
            "--i-am-authorized".into(),
            "--vus".into(),
            load.virtual_users.unwrap_or(1).to_string(),
            "--duration".into(),
            duration.to_string(),
            "--max-rps".into(),
            load.max_requests_per_second.unwrap_or(10).to_string(),
        ]);
    }
    let script = root.join("run-acceptance.sh");
    let spec = CommandSpec::new(&script.display().to_string(), args)
        .cwd(root)
        .timeout(timeout);
    match load {
        Some(_) => spec.env(LOAD_SUITE, root.join(LOAD_COPY).display().to_string()),
        None => spec,
    }
}

/// What a failed acceptance run says about itself: the script's own messages, which it writes to
/// stderr with its name (a usage error is followed by the usage text), or else the last output.
fn acceptance_failure(redactor: &Redactor, out: &CommandOutput) -> String {
    let stderr = redactor.redact(&out.stderr);
    let own: Vec<&str> = stderr
        .lines()
        .filter_map(|l| l.strip_prefix("run-acceptance: "))
        .collect();
    if own.is_empty() {
        return tail(redactor, &format!("{}\n{}", out.stdout, out.stderr), 3);
    }
    own[own.len().saturating_sub(3)..].join("\n")
}

/// Why Anvil acceptance did not pass.
enum AnvilError {
    /// Bastion has no address to test, or may not send anything to it; the reason.
    NotRun(&'static str),
    /// It ran, or tried to run, and failed; the reason.
    Failed(String),
}

const IN_CLUSTER_PROXY: &str = "the proxy has no address reachable from this machine (ClusterIP service); run integrations/anvil/run-acceptance.sh from inside the network";

/// Why the stack alone rules out a proxy address for `t` that this machine can test; `None` when
/// the target can have one.
pub fn no_proxy_address(
    eff: &crate::model::Effective,
    t: &crate::model::Target,
) -> Option<&'static str> {
    match t.kind {
        TargetType::Kubernetes => Some(IN_CLUSTER_PROXY),
        TargetType::Vm if !render::vm::edge_roles(eff, t).1 => {
            Some("the target runs only control planes, which have no proxy listener")
        }
        TargetType::Vm if t.vm.as_ref().is_some_and(|v| v.inventory_file.is_some()) => Some(
            "the hosts are in vm.inventoryFile, from which Bastion takes no proxy address; run integrations/anvil/run-acceptance.sh --base-url http://<gateway host>:8000 --report-dir ./anvil-report",
        ),
        TargetType::Vm if render::infra::no_http_listener(t) => Some(
            "the fleet has no plaintext listener (infrastructure.variables.enable_http_listener: false), and Bastion tests no other; run integrations/anvil/run-acceptance.sh --base-url https://<gateway host> --report-dir ./anvil-report",
        ),
        TargetType::Vm | TargetType::Compose => None,
    }
}

/// One `gateway_endpoints` entry of a blueprint (render contract section 5).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Endpoint {
    pub name: String,
    pub address: String,
    pub port: u16,
    pub protocol: String,
}

impl Endpoint {
    pub fn udp(&self) -> bool {
        self.protocol.eq_ignore_ascii_case("udp")
    }

    pub fn url(&self, scheme: &str) -> String {
        format!(
            "{scheme}://{}:{}/",
            render::vm::url_host(&self.address),
            self.port
        )
    }
}

/// `gateway_endpoints` of a recorded outputs file (entries without address or port skipped).
pub fn gateway_endpoints(outputs: &Path) -> Vec<Endpoint> {
    std::fs::read_to_string(outputs)
        .ok()
        .and_then(|x| serde_json::from_str::<Value>(&x).ok())
        .and_then(|v| {
            v.get("gateway_endpoints")
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default()
        .iter()
        .filter_map(|e| {
            Some(Endpoint {
                name: e
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                address: e.get("address").and_then(Value::as_str)?.to_string(),
                port: u16::try_from(e.get("port").and_then(Value::as_u64)?).ok()?,
                protocol: e
                    .get("protocol")
                    .and_then(Value::as_str)
                    .unwrap_or("tcp")
                    .to_string(),
            })
        })
        .collect()
}

/// Why a blueprint's load balancer is internal (not reachable from outside its network) by
/// configuration: aws-vm-fleet `lb_internal` (default true), azure-vmss-fleet
/// `load_balancer_type: internal`.
pub fn internal_lb(t: &crate::model::Target) -> Option<String> {
    let infra = t.managed_infra()?;
    let var = |k: &str| infra.variables.as_ref().and_then(|v| v.get(k));
    match infra.blueprint.as_deref()? {
        "aws-vm-fleet" if var("lb_internal").and_then(Value::as_bool) != Some(false) => {
            Some("internal NLB (infrastructure.variables.lb_internal, default true)".into())
        }
        "azure-vmss-fleet"
            if var("load_balancer_type").and_then(Value::as_str) == Some("internal") =>
        {
            Some("internal load balancer (infrastructure.variables.load_balancer_type)".into())
        }
        _ => None,
    }
}

/// TCP connect to `address:port` (first resolved address that accepts).
fn tcp_connect(address: &str, port: u16, timeout: Duration) -> std::result::Result<String, String> {
    use std::net::ToSocketAddrs;
    let addrs = (address, port)
        .to_socket_addrs()
        .map_err(|e| format!("{address}:{port}: cannot resolve: {e}"))?;
    let mut last = format!("{address}:{port}: no address");
    for a in addrs {
        match std::net::TcpStream::connect_timeout(&a, timeout) {
            Ok(_) => return Ok(a.to_string()),
            Err(e) => last = format!("TCP connect to {a} failed: {e}"),
        }
    }
    Err(last)
}

/// A Deployment or StatefulSet: kind, name, `spec.replicas` (absent when an autoscaler owns
/// it) and (container, image) of every container and init container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workload {
    pub kind: String,
    pub name: String,
    pub replicas: Option<i64>,
    pub containers: Vec<(String, String)>,
}

/// The live workloads of one target, read once for all of its releases (see
/// [`Executor::workload_drift`]). Start each target with a new one.
#[derive(Debug, Default)]
pub struct LiveWorkloads(Option<BTreeMap<String, Vec<Value>>>);

/// The label Helm charts name their release with.
const INSTANCE_LABEL: &str = "app.kubernetes.io/instance";

fn live_workloads_cmd(tc: &TargetCtx, selector: &str) -> CommandSpec {
    tc.kubectl(&[
        "get",
        "deployments,statefulsets",
        "-l",
        selector,
        "-o",
        "json",
    ])
}

fn parse_live_workloads(stdout: &str) -> Result<Vec<Value>> {
    let no_list = |why: &str| {
        BastionError::failure(
            "BST-6013",
            format!("kubectl get deployments,statefulsets printed no JSON list: {why}"),
        )
    };
    let mut live: Value =
        serde_json::from_str(stdout.trim()).map_err(|e| no_list(&e.to_string()))?;
    // Without `items` nothing is known: an empty list would report every workload as missing.
    match live.get_mut("items").map(Value::take) {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(no_list("it has no `items` array")),
    }
}

fn find_workload<'v>(items: &'v [Value], w: &Workload) -> Option<&'v Value> {
    items.iter().find(|i| {
        i.get("kind").and_then(Value::as_str) == Some(w.kind.as_str())
            && i.pointer("/metadata/name").and_then(Value::as_str) == Some(w.name.as_str())
    })
}

/// The first field that the comparison of `live` with `rendered` needs and `live` does not have.
/// The API server returns all of them; without one nothing can be said about drift.
fn missing_field(live: &Value, rendered: &Workload) -> Option<&'static str> {
    let named = |c: &Value| {
        ["name", "image"]
            .iter()
            .all(|k| c.get(k).and_then(Value::as_str).is_some())
    };
    let pod = |key: &str| live.pointer(&format!("/spec/template/spec/{key}"));
    if rendered.replicas.is_some()
        && live
            .pointer("/spec/replicas")
            .and_then(Value::as_i64)
            .is_none()
    {
        return Some("spec.replicas");
    }
    if !pod("containers")
        .and_then(Value::as_array)
        .is_some_and(|c| !c.is_empty() && c.iter().all(named))
    {
        return Some("spec.template.spec.containers");
    }
    // Absent when the pod has none.
    if !pod("initContainers").is_none_or(|v| v.as_array().is_some_and(|c| c.iter().all(named))) {
        return Some("spec.template.spec.initContainers");
    }
    None
}

fn workload_of(v: &Value) -> Workload {
    let mut containers = Vec::new();
    for key in ["containers", "initContainers"] {
        for c in v
            .pointer(&format!("/spec/template/spec/{key}"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let (Some(n), Some(i)) = (
                c.get("name").and_then(Value::as_str),
                c.get("image").and_then(Value::as_str),
            ) {
                containers.push((n.to_string(), i.to_string()));
            }
        }
    }
    Workload {
        kind: v
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        name: v
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        replicas: v.pointer("/spec/replicas").and_then(Value::as_i64),
        containers,
    }
}

/// Deployments and StatefulSets of a `helm get manifest` (multi-document YAML).
pub fn rendered_workloads(manifest: &str) -> Result<Vec<Workload>> {
    let mut docs: Vec<String> = vec![String::new()];
    for line in manifest.lines() {
        if line.trim_end() == "---" {
            docs.push(String::new());
        } else if let Some(d) = docs.last_mut() {
            d.push_str(line);
            d.push('\n');
        }
    }
    let mut out = Vec::new();
    for d in docs.iter().filter(|d| !d.trim().is_empty()) {
        let v = crate::util::parse_yaml(d, "helm get manifest")?;
        if matches!(
            v.get("kind").and_then(Value::as_str),
            Some("Deployment") | Some("StatefulSet")
        ) {
            out.push(workload_of(&v));
        }
    }
    Ok(out)
}

/// Ownership of a live Kubernetes object (see [`Executor::live_owner`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveOwner {
    Absent,
    /// Carries this stack environment's three ownership labels.
    Ours,
    /// Exists without them; the detail names the Bastion labels it has, if any.
    Foreign(String),
}

/// Parse `kubectl get <kind> <name> --ignore-not-found -o jsonpath={.metadata.name}{"\t"}{.metadata.labels}`.
pub fn parse_live_owner(
    eff: &crate::model::Effective,
    kind: &str,
    name: &str,
    stdout: &str,
) -> Result<LiveOwner> {
    let text = stdout.trim_end_matches(['\n', '\r']);
    if text.trim().is_empty() {
        return Ok(LiveOwner::Absent);
    }
    let bad = |why: String| {
        BastionError::failure(
            "BST-6011",
            format!("cannot read the labels of {kind} {name}: {why}"),
        )
    };
    let (found, labels) = text.split_once('\t').unwrap_or((text, ""));
    if found.trim() != name {
        return Err(bad(format!("unexpected output '{}'", found.trim())));
    }
    let labels: Value = if labels.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(labels.trim()).map_err(|e| bad(e.to_string()))?
    };
    let Some(map) = labels.as_object() else {
        return Err(bad("labels are not an object".into()));
    };
    if render::owns(eff, &labels) {
        return Ok(LiveOwner::Ours);
    }
    Ok(LiveOwner::Foreign(foreign_label_detail(map)))
}

/// The Bastion labels an object without this stack environment's ownership labels carries,
/// for a refusal message: `no Bastion ownership labels`, or `labels k=v, ...`.
fn foreign_label_detail(labels: &serde_json::Map<String, Value>) -> String {
    let ours: Vec<String> = labels
        .iter()
        .filter(|(k, _)| k.starts_with("bastion.ferrumedge.com/"))
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("?")))
        .collect();
    if ours.is_empty() {
        "no Bastion ownership labels".into()
    } else {
        format!("labels {}", ours.join(", "))
    }
}

/// Parse `kubectl api-resources --verbs=list --namespaced -o name` (one `plural[.group]` per
/// line) into the types to list, without [`ignored_namespace_resource`]. A line that is not a
/// resource name, or an empty result, is an error (BST-6013).
pub fn parse_namespaced_resources(text: &str) -> Result<Vec<String>> {
    let bad = |why: String| {
        BastionError::failure(
            "BST-6013",
            format!("the resource types of the namespace could not be discovered: {why}"),
        )
    };
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let valid = line.starts_with(|c: char| c.is_ascii_alphanumeric())
            && line
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.');
        if !valid {
            return Err(bad(format!("unexpected line '{line}'")));
        }
        if !ignored_namespace_resource(line) && !out.iter().any(|r| r == line) {
            out.push(line.to_string());
        }
    }
    if out.is_empty() {
        return Err(bad(
            "the API server listed no namespaced resource type".into()
        ));
    }
    Ok(out)
}

/// The objects of a namespace listing that keep the namespace, as `kind/name`: `foreign` (no
/// ownership labels of this stack environment) and `pending` (dependents of an owner that is
/// gone, which the garbage collector should remove shortly).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct NamespaceObjects {
    pub foreign: Vec<String>,
    pub pending: Vec<String>,
}

/// Parse the listing of [`Executor::foreign_objects`] ([`NAMESPACE_LISTING`]: one
/// `kind\tname\tuid\tdeletionTimestamp\ttype\townerUids\tlabels` line per object). Objects
/// with this stack environment's ownership labels, Kubernetes-created defaults and objects being
/// deleted do not count. An object with an owner (`metadata.ownerReferences`) that is listed too
/// is judged by that owner; one whose owners are all absent is `pending` (its owner was just
/// deleted, or is cluster-scoped: it counts if it stays). An `Endpoints` object belongs to the
/// Service of the same name: it does not count when that Service is listed and is `pending`
/// otherwise (the endpoints controller removes it after its Service). Any line that does not have
/// the listing's shape is an error (BST-6013): what is in the namespace is never guessed.
pub fn parse_namespace_objects(
    eff: &crate::model::Effective,
    text: &str,
) -> Result<NamespaceObjects> {
    let bad = |why: String| {
        BastionError::failure(
            "BST-6013",
            format!("the objects in the namespace could not be listed: {why}"),
        )
    };
    struct Obj<'t> {
        kind: &'t str,
        name: &'t str,
        owners: Vec<&'t str>,
        counts: bool,
    }
    let mut objs = Vec::new();
    let mut uids = std::collections::BTreeSet::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let f: Vec<&str> = line.split('\t').collect();
        let [kind, name, uid, deleting, kind_type, owners, labels] = f.as_slice() else {
            return Err(bad(format!("unexpected line '{}'", line.trim())));
        };
        let (kind, name) = (kind.trim(), name.trim());
        if kind.is_empty() || name.is_empty() {
            return Err(bad(format!("unexpected line '{}'", line.trim())));
        }
        let labels: Value = if labels.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(labels.trim())
                .map_err(|e| bad(format!("labels of {kind} {name}: {e}")))?
        };
        if !labels.is_object() {
            return Err(bad(format!("labels of {kind} {name} are not an object")));
        }
        if !uid.trim().is_empty() {
            uids.insert(uid.trim());
        }
        let default = matches!(
            (kind, name),
            ("ConfigMap", "kube-root-ca.crt") | ("ServiceAccount", "default")
        ) || (kind == "Secret"
            && kind_type.trim() == "kubernetes.io/service-account-token"
            && name.starts_with("default-token-"));
        let counts = !(default || !deleting.trim().is_empty() || render::owns(eff, &labels));
        objs.push(Obj {
            kind,
            name,
            owners: owners.split_whitespace().collect(),
            counts,
        });
    }
    let services: std::collections::BTreeSet<&str> = objs
        .iter()
        .filter(|o| o.kind == "Service")
        .map(|o| o.name)
        .collect();
    let mut out = NamespaceObjects::default();
    for o in objs.iter().filter(|o| o.counts) {
        let id = format!("{}/{}", o.kind.to_ascii_lowercase(), o.name);
        if !o.owners.is_empty() {
            if !o.owners.iter().any(|u| uids.contains(u)) {
                out.pending.push(id);
            }
        } else if o.kind == "Endpoints" {
            if !services.contains(o.name) {
                out.pending.push(id);
            }
        } else {
            out.foreign.push(id);
        }
    }
    Ok(out)
}

/// Names in `helm list -o json` output; `None` when it is not a JSON release list.
pub fn parse_helm_list(text: &str) -> Option<Vec<String>> {
    let v: Value = serde_json::from_str(text.trim()).ok()?;
    v.as_array()?
        .iter()
        .map(|r| r.get("name").and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// Anchored `helm list --filter` expression matching exactly `names`.
pub fn exact_filter(names: &[&str]) -> String {
    let escaped: Vec<String> = names
        .iter()
        .map(|n| {
            n.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c.to_string()
                    } else {
                        format!("\\{c}")
                    }
                })
                .collect()
        })
        .collect();
    format!("^({})$", escaped.join("|"))
}

fn already_exists(stderr: &str) -> bool {
    stderr.contains("AlreadyExists") || stderr.contains("already exists")
}

/// kubectl's answer for a type the API server does not have (a custom resource whose
/// definition is not installed).
fn missing_resource_type(stderr: &str) -> bool {
    stderr.contains("doesn't have a resource type")
}

fn is_conflict(stderr: &str) -> bool {
    stderr.contains("(Conflict)") || stderr.contains("the object has been modified")
}

fn is_not_found(stderr: &str) -> bool {
    stderr.contains("(NotFound)") || stderr.contains("not found")
}

/// Whether `stderr` holds Helm's own answer that a release does not exist (`Error: release: not
/// found`, Helm 3 and 4), which it prints last. Another "not found" (a credential plugin, a host
/// name, an API type) says nothing about the release, nor does what a plugin printed before Helm's
/// own error. Run the command with `HELM_DEBUG=false`: Helm 3 prints more after the error with it.
pub fn helm_release_not_found(stderr: &str) -> bool {
    stderr
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .is_some_and(|l| l.trim().trim_start_matches("Error: ") == "release: not found")
}

/// The fields of a coordination Lease Bastion needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseState {
    pub holder: String,
    pub renew: Option<i64>,
    /// `spec.leaseDurationSeconds`; `None` unless it is a positive whole number.
    pub duration: Option<i64>,
    pub resource_version: String,
    pub transitions: i64,
    /// `spec.acquireTime` as written (kept when the holder renews the Lease).
    pub acquire_time: Option<String>,
    /// `metadata.labels` (an empty object when it has none).
    pub labels: Value,
}

impl LeaseState {
    /// Held by another run and not expired. A holder without a readable renewTime or a positive
    /// duration counts as live, as in the generated scripts (fail closed; `--force-unlock` takes
    /// it over).
    pub fn held_by_other(&self, run_id: &str, now: i64) -> bool {
        let expired = match (self.renew, self.duration) {
            (Some(renew), Some(duration)) => renew.saturating_add(duration) <= now,
            _ => false,
        };
        !self.holder.is_empty() && self.holder != run_id && !expired
    }
}

/// Parse `kubectl get lease -o json`; `None` unless it has a `metadata.resourceVersion`.
pub fn parse_lease(text: &str) -> Option<LeaseState> {
    let v: Value = serde_json::from_str(text.trim()).ok()?;
    let rv = v.pointer("/metadata/resourceVersion")?.as_str()?;
    if rv.is_empty() {
        return None;
    }
    Some(LeaseState {
        holder: v
            .pointer("/spec/holderIdentity")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        renew: v
            .pointer("/spec/renewTime")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339),
        duration: v
            .pointer("/spec/leaseDurationSeconds")
            .and_then(Value::as_i64)
            .filter(|d| *d > 0),
        resource_version: rv.to_string(),
        transitions: v
            .pointer("/spec/leaseTransitions")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        acquire_time: v
            .pointer("/spec/acquireTime")
            .and_then(Value::as_str)
            .map(str::to_string),
        labels: v
            .pointer("/metadata/labels")
            .filter(|l| l.is_object())
            .cloned()
            .unwrap_or_else(|| json!({})),
    })
}

/// Ownership keys every blueprint puts on its resources and returns in its `labels` (AWS, GCP)
/// or `tags` (Azure) output (render contract section 7).
const OWNER_KEYS: [&str; 3] = ["managed-by", "bastion-stack", "bastion-environment"];

/// Attributes of a resource that hold its tags or labels (AWS, Azure, Google Cloud).
const TAG_ATTRIBUTES: [&str; 5] = [
    "tags_all",
    "tags",
    "labels",
    "effective_labels",
    "terraform_labels",
];

/// The ownership a blueprint's tags or labels must carry for `stack`/`env`/`target`.
fn owner_tags<'a>(stack: &'a str, env: &'a str, target: &'a str) -> [(&'static str, &'a str); 4] {
    [
        ("managed-by", "ferrum-bastion"),
        ("bastion-stack", stack),
        ("bastion-environment", env),
        ("bastion-target", target),
    ]
}

/// A map of tags/labels: Some(true) when it carries every one of `want`, Some(false) when it
/// carries an ownership key but names another stack, environment or target, None when it
/// carries no ownership key at all.
fn owner_verdict(m: &serde_json::Map<String, Value>, want: &[(&str, &str)]) -> Option<bool> {
    if !OWNER_KEYS.iter().any(|k| m.contains_key(*k)) {
        return None;
    }
    Some(
        want.iter()
            .all(|(k, v)| m.get(*k).and_then(Value::as_str) == Some(*v)),
    )
}

/// The tag/label maps of a resource's attribute values (`change.before`, or a state resource's
/// `values`).
fn tag_maps(values: Option<&Value>) -> impl Iterator<Item = &serde_json::Map<String, Value>> {
    TAG_ATTRIBUTES
        .iter()
        .filter_map(move |k| values.and_then(|v| v.get(*k)).and_then(Value::as_object))
}

/// The blueprint's ownership output (`labels` on AWS and Google Cloud, `tags` on Azure) in the
/// plan's prior state.
fn owner_output(plan: &Value) -> Option<&serde_json::Map<String, Value>> {
    ["labels", "tags"].iter().find_map(|k| {
        plan.pointer(&format!("/prior_state/values/outputs/{k}/value"))
            .and_then(Value::as_object)
    })
}

/// Every managed resource of a `tofu show -json` module (`prior_state.values.root_module`),
/// child modules included.
fn state_resources<'a>(module: &'a Value, out: &mut Vec<&'a Value>) {
    out.extend(
        module
            .get("resources")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|r| r.get("mode").and_then(Value::as_str) != Some("data")),
    );
    for child in module
        .get("child_modules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        state_resources(child, out);
    }
}

/// Establish, from a saved apply plan (`tofu show -json <plan>`), that the selected state may be
/// changed for this stack, environment and target (`target` is
/// [`crate::render::infra::target_label`] of the target's name) before anything is applied: a
/// stack file whose backend points at another stack's, environment's or target's state key
/// would otherwise update, replace or delete that deployment's resources. Refused (BST-5204):
/// a state whose ownership output, or any resource of which, carries ownership tags naming
/// another stack, environment or target, and a plan that updates, replaces, deletes or forgets
/// a resource whose tags name another one. An empty state (a first provision) passes. A
/// non-empty state that carries no ownership at all (no ownership output, no tagged resource)
/// passes only when the plan changes none of its resources (it only creates): every blueprint
/// tags what it creates and records the ownership output, so such a state is not established as
/// this target's, and changing it is refused (BST-5205).
pub fn check_apply_plan_owner(plan_json: &str, stack: &str, env: &str, target: &str) -> Result<()> {
    let refuse = |code: &str, why: String| {
        Err(
            BastionError::policy(code, format!("{why}; nothing was applied")).with_hint(
                "check infrastructure.backend: it must select this stack environment's own state for this target (two stack files must never share a state)",
            ),
        )
    };
    let plan: Value = match serde_json::from_str(plan_json) {
        Ok(v) => v,
        Err(e) => {
            return refuse(
                "BST-5205",
                format!(
                    "the saved plan could not be read as JSON ({e}): the owner of the state is not established"
                ),
            );
        }
    };
    let want = owner_tags(stack, env, target);
    let whom = format!("{stack}/{env} target {target}");
    let mut owned = false;
    match owner_output(&plan).and_then(|m| owner_verdict(m, &want)) {
        Some(false) => {
            return refuse(
                "BST-5204",
                format!(
                    "the selected state belongs to another stack, environment or target: its ownership output does not name {whom}"
                ),
            );
        }
        Some(true) => owned = true,
        None => {}
    }
    let mut resources = Vec::new();
    if let Some(root) = plan.pointer("/prior_state/values/root_module") {
        state_resources(root, &mut resources);
    }
    for r in &resources {
        let address = r.get("address").and_then(Value::as_str).unwrap_or("?");
        for m in tag_maps(r.get("values")) {
            match owner_verdict(m, &want) {
                Some(false) => {
                    return refuse(
                        "BST-5204",
                        format!(
                            "the selected state holds {address}, whose ownership tags do not name {whom}"
                        ),
                    );
                }
                Some(true) => owned = true,
                None => {}
            }
        }
    }
    let mut changed = 0usize;
    for rc in plan
        .get("resource_changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|rc| rc.get("mode").and_then(Value::as_str) != Some("data"))
    {
        let touches_existing = rc
            .pointer("/change/actions")
            .and_then(Value::as_array)
            .is_some_and(|a| {
                a.iter()
                    .any(|x| matches!(x.as_str(), Some("update" | "delete" | "forget")))
            });
        if !touches_existing {
            continue;
        }
        changed += 1;
        let address = rc.get("address").and_then(Value::as_str).unwrap_or("?");
        for m in tag_maps(rc.pointer("/change/before")) {
            match owner_verdict(m, &want) {
                Some(false) => {
                    return refuse(
                        "BST-5204",
                        format!(
                            "the plan changes {address}, whose ownership tags do not name {whom}"
                        ),
                    );
                }
                Some(true) => owned = true,
                None => {}
            }
        }
    }
    if owned || changed == 0 {
        return Ok(());
    }
    refuse(
        "BST-5205",
        format!(
            "the owner of the selected state cannot be established: it holds {} resource(s) and no ownership output, none of them carries ownership tags for {whom}, and the plan updates, replaces or deletes {changed} of them",
            resources.len()
        ),
    )
}

/// Establish, from a saved destroy plan (`tofu show -json <plan>`), that the selected state
/// belongs to this stack, environment and target before anything is destroyed (`target` is
/// [`crate::render::infra::target_label`] of the target's name: another target's state, selected
/// by a backend edited to point at it, is refused too). The identity comes from
/// the blueprint's ownership output in the state (`prior_state`), or, when the state has no such
/// output (an apply that failed early), from the ownership tags of the resources the plan
/// deletes. Any resource or output naming another stack or environment, or a state whose owner
/// cannot be established, refuses the destroy. A plan that deletes nothing passes (the caller
/// judges that against the history). Returns how many resources the plan deletes.
pub fn check_destroy_plan_owner(
    plan_json: &str,
    stack: &str,
    env: &str,
    target: &str,
) -> Result<usize> {
    let refuse = |code: &str, why: String| {
        Err(
            BastionError::policy(code, format!("{why}; nothing was destroyed")).with_hint(
                "check infrastructure.backend: it must select this stack environment's own state",
            ),
        )
    };
    let plan: Value = match serde_json::from_str(plan_json) {
        Ok(v) => v,
        Err(e) => {
            return refuse(
                "BST-5205",
                format!(
                    "the saved destroy plan could not be read as JSON ({e}): the owner of the state is not established"
                ),
            );
        }
    };
    let want = owner_tags(stack, env, target);
    let judge = |m: &serde_json::Map<String, Value>| owner_verdict(m, &want);
    let deleted: Vec<&Value> = plan
        .get("resource_changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|rc| rc.get("mode").and_then(Value::as_str) != Some("data"))
        .filter(|rc| {
            rc.pointer("/change/actions")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("delete")))
        })
        .collect();
    if deleted.is_empty() {
        return Ok(0);
    }
    let mut matching = 0usize;
    for rc in &deleted {
        let address = rc.get("address").and_then(Value::as_str).unwrap_or("?");
        for m in tag_maps(rc.pointer("/change/before")) {
            match judge(m) {
                Some(true) => matching += 1,
                Some(false) => {
                    return refuse(
                        "BST-5204",
                        format!(
                            "the destroy plan deletes {address}, whose ownership tags do not name {stack}/{env} target {target}"
                        ),
                    );
                }
                None => {}
            }
        }
    }
    match owner_output(&plan).and_then(judge) {
        Some(true) => Ok(deleted.len()),
        Some(false) => refuse(
            "BST-5204",
            format!(
                "the selected state belongs to another stack, environment or target: its ownership output does not name {stack}/{env} target {target}"
            ),
        ),
        None if matching > 0 => Ok(deleted.len()),
        None => refuse(
            "BST-5205",
            format!(
                "the owner of the selected state cannot be established: it has no ownership output and none of the {} resource(s) the plan deletes carries ownership tags for {stack}/{env} target {target}",
                deleted.len()
            ),
        ),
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

/// Whether a plan summary line (as produced by [`plan_summary`]) could be read: a `Plan:` line
/// with a destroy count, or `No changes.`.
pub fn plan_summary_known(summary: &str) -> bool {
    summary.contains("No changes.")
        || (summary.contains("Plan:")
            && summary
                .split("to destroy")
                .next()
                .and_then(|s| s.rsplit(',').next())
                .is_some_and(|s| s.trim().parse::<u64>().is_ok()))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{FakeResponse, FakeRunner};

    /// The names Compose gives the bundle's networks and volumes, an explicit `name:`, an
    /// overlay from `COMPOSE_FILE`, and the failures that must not be read as "no names".
    #[test]
    fn a_workload_list_without_items_is_an_error() {
        assert!(parse_live_workloads(r#"{"items": []}"#).unwrap().is_empty());
        for out in ["", "x", "null", "[]", "{}", r#"{"items": null}"#] {
            let e = parse_live_workloads(out).unwrap_err();
            assert_eq!(e.code, "BST-6013", "{out:?}");
        }
    }

    #[test]
    fn compose_resource_names_resolve_like_compose() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let bundle = crate::embedded::text("containers/compose/compose.yaml").unwrap();
        std::fs::write(d.join("compose.yaml"), bundle).unwrap();
        std::fs::write(d.join("bastion.env"), "COMPOSE_PROJECT_NAME=demo_dev\n").unwrap();
        let names = compose_resource_names(d, "demo_dev").unwrap();
        let want: BTreeSet<String> = [
            "demo_dev_bastion",
            "demo_dev_default",
            "demo_dev_edge-state",
            "demo_dev_nexus-data",
            "demo_dev_postgres-data",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(names, want);

        // An overlay named by COMPOSE_FILE: an explicit name counts, an external one does not.
        std::fs::write(
            d.join("extra.yaml"),
            "volumes:\n  pg:\n    name: shared-pg\n  ext:\n    external: true\n    name: customer-data\nnetworks:\n  front: {}\n",
        )
        .unwrap();
        std::fs::write(
            d.join("bastion.env"),
            "COMPOSE_FILE=compose.yaml:extra.yaml\n",
        )
        .unwrap();
        let names = compose_resource_names(d, "demo_dev").unwrap();
        assert!(names.contains("shared-pg"), "{names:?}");
        assert!(names.contains("demo_dev_front"), "{names:?}");
        assert!(names.contains("demo_dev_postgres-data"), "{names:?}");
        assert!(!names.contains("customer-data"), "{names:?}");

        // A name Compose would interpolate, an unparsable file, a missing file: BST-6013.
        for (extra, why) in [
            ("volumes:\n  pg:\n    name: ${PG_VOLUME}\n", "interpolate"),
            ("volumes: [pg]\n", "not a map"),
            ("volumes:\n  pg: {name: [\n", "cannot read the Compose file"),
        ] {
            std::fs::write(d.join("extra.yaml"), extra).unwrap();
            let e = compose_resource_names(d, "demo_dev").unwrap_err();
            assert_eq!(e.code, "BST-6013", "{e}");
            assert!(e.to_string().contains(why), "{why}: {e}");
        }
        std::fs::remove_file(d.join("extra.yaml")).unwrap();
        let e = compose_resource_names(d, "demo_dev").unwrap_err();
        assert_eq!(e.code, "BST-6013", "{e}");
        std::fs::remove_file(d.join("bastion.env")).unwrap();
        let e = compose_resource_names(d, "demo_dev").unwrap_err();
        assert_eq!(e.code, "BST-6013", "{e}");
    }

    #[test]
    fn compose_detection_reports_an_interrupt_not_a_missing_tool() {
        let f = FakeRunner::new();
        f.on(&["docker", "compose", "version"], FakeResponse::Interrupted);
        let e = detect_compose(&f)
            .err()
            .unwrap_or_else(|| panic!("expected an error"));
        assert_eq!(e.code, "BST-6005");
        // The fallback probe is not run after an interrupt.
        assert_eq!(f.calls().len(), 1);

        let f = FakeRunner::new();
        f.fail(&["docker", "compose", "version"], 1, "unknown command");
        f.missing("docker-compose");
        let e = detect_compose(&f)
            .err()
            .unwrap_or_else(|| panic!("expected an error"));
        assert_eq!(e.code, "BST-6001");
    }

    /// A load test runs after the acceptance run, which keeps its own time.
    #[test]
    fn the_acceptance_command_has_time_for_the_load() {
        let command = |load: Option<u32>| {
            let load = load.map(|seconds| crate::model::AnvilLoad {
                duration_seconds: Some(seconds),
                ..Default::default()
            });
            acceptance_command(
                Path::new("/suite"),
                "http://gw:8000",
                Path::new("/reports"),
                load.as_ref(),
            )
        };
        let plain = command(None);
        assert_eq!(plain.timeout, Duration::from_secs(3600));
        assert!(!plain.args.iter().any(|a| a == "--load"), "{plain:?}");
        // The longest duration that the schema accepts.
        let longest = command(Some(3600));
        assert_eq!(longest.timeout, Duration::from_secs(7200));
        let at = longest.args.iter().position(|a| a == "--duration").unwrap();
        assert_eq!(longest.args[at + 1], "3600");
        assert_eq!(command(Some(30)).timeout, Duration::from_secs(3630));
    }

    /// The load must reach the gateway under test: servers of a path or an operation would win.
    #[test]
    fn a_load_test_document_sends_every_request_to_the_gateway() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("routes");
        let load = |text: &str| {
            std::fs::write(&file, text).unwrap();
            match load_suite(Some(file.display().to_string())) {
                Ok(read) => {
                    assert_eq!(read, text);
                    None
                }
                Err(AnvilError::Failed(why)) => Some(why),
                Err(AnvilError::NotRun(why)) => panic!("{why}"),
            }
        };
        let other = "servers: [{url: 'https://other.example.com'}]";
        let referenced = |r: &str, item: &str| {
            format!(
                "openapi: 3.1.0\npaths: {{/orders: {{$ref: '{r}'}}}}\ncomponents: {{pathItems: {{a/b c: {item}}}}}\n"
            )
        };
        for (text, at) in [
            (
                format!("openapi: 3.0.3\npaths: {{/orders: {{{other}, get: {{}}}}}}\n"),
                "/paths/~1orders/servers",
            ),
            (
                format!("openapi: 3.0.3\npaths: {{/orders: {{get: {{{other}}}}}}}\n"),
                "/paths/~1orders/get/servers",
            ),
            (
                format!(
                    "openapi: 3.2.0\npaths: {{/orders: {{additionalOperations: {{PURGE: {{{other}}}}}}}}}\n"
                ),
                "/paths/~1orders/additionalOperations/PURGE/servers",
            ),
            (
                referenced(
                    "#/components/pathItems/a~1b%20c",
                    &format!("{{get: {{{other}}}}}"),
                ),
                "/components/pathItems/a~1b c/get/servers",
            ),
            // The end of a chain that another path has followed in part.
            (
                format!(
                    "openapi: 3.1.0\npaths:\n  /a: {{$ref: '#/components/pathItems/a'}}\n  /orders: {{$ref: '#/components/pathItems/b'}}\ncomponents:\n  pathItems:\n    a: {{get: {{}}}}\n    b: {{$ref: '#/components/pathItems/c'}}\n    c: {{{other}}}\n"
                ),
                "/components/pathItems/c/servers",
            ),
            // JSON, with a character that a YAML parser does not take in this form.
            (
                r#"{"openapi": "3.0.3", "info": {"title": "\ud83d\ude80"}, "paths": {"/orders": {"get": {"servers": [{"url": "https://other.example.com"}]}}}}"#
                    .to_string(),
                "/paths/~1orders/get/servers",
            ),
        ] {
            let why = load(&text).unwrap_or_else(|| panic!("accepted: {text}"));
            assert!(why.contains(&format!("the path /orders ({at})")), "{why}");
        }
        for text in [
            format!("openapi: 3.0.3\n{other}\npaths: {{/orders: {{get: {{}}}}}}\n"),
            "swagger: '2.0'\npaths: {/orders: {get: {}}}\n".into(),
            // Fields that Anvil reads no operation from, and a list that names no server.
            format!("openapi: 3.0.3\npaths: {{x-docs: {{{other}}}, /orders: {{x-monitoring: {{{other}}}, get: {{servers: []}}}}}}\n"),
            // Not servers of the operation, but data that it takes.
            "openapi: 3.0.3\npaths: {/orders: {post: {requestBody: {content: {application/json: {example: {servers: [a]}}}}}}}\n".into(),
            referenced("#/components/pathItems/a~1b%20c", "{get: {}}"),
            // References that lead nowhere, or back.
            referenced("#/paths/~1orders", "{}"),
            referenced("other.yaml", "{}"),
        ] {
            assert_eq!(load(&text), None, "{text}");
        }
        for (text, why) in [
            ("log: {entries: []}\n", "not an OpenAPI document"),
            // Anvil reads a curl command.
            (
                "$ curl : https://other.example.com\nopenapi: 3.0.3\n",
                "not an OpenAPI document",
            ),
            // http://gateway:80 and this path would be port 8080.
            (
                "openapi: 3.0.3\npaths: {80/orders: {get: {}}}\n",
                "has the path 80/orders, and without a `/` at its start",
            ),
            ("a: b: c\n", "neither JSON nor YAML"),
        ] {
            let found = load(text).unwrap_or_else(|| panic!("accepted: {text}"));
            assert!(found.contains(why), "{found}");
        }
    }

    /// Every path refers to the start of the same chain: each reference is followed once.
    #[test]
    fn a_shared_chain_of_references_is_followed_once() {
        let (paths, links) = (4000, 4000);
        let link = |i: usize| serde_json::json!({"$ref": format!("#/items/{i}")});
        let doc = serde_json::json!({
            "paths": (0..paths).map(|i| (format!("/{i}"), link(0))).collect::<serde_json::Map<_, _>>(),
            "items": (1..=links).map(link).collect::<Vec<_>>(),
        });
        let begin = std::time::Instant::now();
        assert_eq!(leaves_the_gateway(&doc), None);
        assert!(begin.elapsed() < Duration::from_secs(5));
    }

    /// Refused before a byte beyond the limit is kept, and without waiting for a writer.
    #[test]
    fn a_load_test_document_is_a_regular_file_of_limited_size() {
        let dir = tempfile::tempdir().unwrap();
        let why = |path: &Path| match load_suite(Some(path.display().to_string())) {
            Err(AnvilError::Failed(why)) => why,
            _ => panic!("accepted: {}", path.display()),
        };
        let large = dir.path().join("large");
        let file = std::fs::File::create(&large).unwrap();
        file.set_len(MAX_LOAD_SUITE + 1).unwrap();
        assert!(why(&large).contains("is larger than 32 MiB"));
        // At the limit it is read, and refused for its content.
        file.set_len(MAX_LOAD_SUITE).unwrap();
        assert!(why(&large).contains("is neither JSON nor YAML"));
        #[cfg(unix)]
        {
            assert!(why(dir.path()).contains("is not a regular file"));
            let pipe = dir.path().join("pipe");
            let made = std::process::Command::new("mkfifo").arg(&pipe).status();
            assert!(made.unwrap().success());
            assert!(why(&pipe).contains("is not a regular file"));
        }
    }

    #[test]
    fn a_failed_acceptance_run_reports_the_messages_of_the_script() {
        let r = Redactor::new();
        r.add("s3cr3t-value-0123456789");
        let mut out = CommandOutput::failed(
            3,
            "run-acceptance: not a readable file: /x/s3cr3t-value-0123456789\nusage: a\n b\n c\ncaps: d\n",
        );
        let why = acceptance_failure(&r, &out);
        assert!(why.starts_with("not a readable file: /x/"), "{why}");
        assert!(!why.contains("s3cr3t") && !why.contains("usage"), "{why}");
        // Nothing from the script itself: the last output, from either stream.
        out.stdout = "one\ntwo\n".into();
        out.stderr = "three\nfour\n".into();
        assert_eq!(acceptance_failure(&r, &out), "two\nthree\nfour");
    }

    #[test]
    fn tail_redacts_before_cutting() {
        let r = Redactor::new();
        let key = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\nline-two-of-the-key-material-xyz\n-----END PRIVATE KEY-----"; // gitleaks:allow (test stand-in, not a key)
        r.add(key);
        // Cutting first would keep the last two lines of the key, which alone match nothing.
        let t = tail(&r, &format!("error: bad input\n{key}\n"), 2);
        assert!(!t.contains("key-material"), "{t}");
        assert!(!t.contains("END PRIVATE KEY"), "{t}");
        assert!(t.starts_with("error: bad input"), "{t}");
    }

    /// A failure of a diagnostics-only command: the lines shown are those of the whole output,
    /// a secret cut by the limit never shows its remainder, and a cut in sight is marked.
    #[cfg(unix)]
    #[test]
    fn truncated_failure_output_is_marked_and_redacted() {
        use crate::runner::{DIAGNOSTIC_TAIL, SystemRunner};
        let redactor = Redactor::new();
        let secret = "split-secret-0123456789abcdefghijklmnop"; // gitleaks:allow (test stand-in, not a key)
        redactor.add(secret);
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let fail_with = |text: &str| {
            let p = dir.path().join("out");
            std::fs::write(&p, text).unwrap_or_else(|e| panic!("{e}"));
            let spec = CommandSpec::new("sh", ["-c", "cat \"$0\" >&2; exit 3"])
                .timeout(Duration::from_secs(30));
            let args = [spec.args.clone(), vec![p.display().to_string()]].concat();
            let spec = CommandSpec { args, ..spec };
            [spec.clone(), spec.diagnostics_only()].map(|s| {
                let out = SystemRunner.run(&s).unwrap_or_else(|e| panic!("{e}"));
                assert_eq!(out.status, Some(3));
                failure_detail(&redactor, &s, &out)
            })
        };
        // The cut is out of sight: the same text as with complete output.
        let lines = format!("noise {secret}\n").repeat(40_000);
        let [whole, bounded] = fail_with(&format!("{lines}the error\n"));
        assert_eq!(whole, bounded);
        assert!(whole.ends_with("the error"));
        // One long line, cut in the middle of the secret, at every kind of offset.
        for keep in [1, 7, secret.len() - 1] {
            let rest = "x".repeat(DIAGNOSTIC_TAIL - keep);
            let [_, bounded] = fail_with(&format!("{secret}{rest}"));
            assert!(bounded.starts_with(TRUNCATED), "{}", &bounded[..80]);
            assert!(
                bounded[TRUNCATED.len()..]
                    .trim_start()
                    .chars()
                    .all(|c| c == 'x'),
                "part of the secret is shown"
            );
        }
        // What a cut left of overlapping matches takes too long to judge: left out, and said so.
        let zeros = Redactor::new();
        zeros.add(&"0".repeat(16));
        zeros.add(&format!("{}1", "0".repeat(4096)));
        let out = CommandOutput {
            status: Some(1),
            stdout: "0".repeat(DIAGNOSTIC_TAIL),
            stdout_truncated: true,
            stderr: "why".into(),
            ..Default::default()
        };
        assert_eq!(
            failure_detail(&zeros, &CommandSpec::new("x", ["y"]), &out),
            format!("{LEFT_OUT}\nwhy")
        );
        // A sensitive stdout is never shown, cut or not.
        let out = CommandOutput {
            status: Some(1),
            stdout: "state".into(),
            stdout_truncated: true,
            stderr: "why".into(),
            ..Default::default()
        };
        let spec = CommandSpec::new("x", ["y"]).sensitive();
        assert_eq!(failure_detail(&redactor, &spec, &out), "why");
    }

    #[test]
    fn lease_parsing_fails_closed() {
        assert_eq!(parse_lease("not json"), None);
        // No resourceVersion: an atomic replace is impossible, so it is not a usable Lease.
        assert_eq!(parse_lease(r#"{"spec":{"holderIdentity":"a"}}"#), None);
        let l = parse_lease(
            r#"{"metadata":{"resourceVersion":"7"},"spec":{"holderIdentity":"run-a","renewTime":"2026-01-01T00:00:00.000000Z","leaseDurationSeconds":60}}"#,
        )
        .unwrap_or_else(|| panic!("lease"));
        assert_eq!(l.resource_version, "7");
        // No labels: an empty object, so ownership checks see a foreign Lease.
        assert_eq!(l.labels, json!({}));
        let renew = l.renew.unwrap_or_default();
        assert!(l.held_by_other("run-b", renew + 59));
        assert!(!l.held_by_other("run-b", renew + 61));
        assert!(!l.held_by_other("run-a", renew));
        // Unreadable renewTime: live (fail closed).
        let l = parse_lease(r#"{"metadata":{"resourceVersion":"1"},"spec":{"holderIdentity":"run-a","renewTime":"garbage"}}"#)
            .unwrap_or_else(|| panic!("lease"));
        assert!(l.held_by_other("run-b", i64::MAX / 2));
        // No usable duration: live too, however old the renewal is.
        for duration in [
            "",
            r#","leaseDurationSeconds":0"#,
            r#","leaseDurationSeconds":-5"#,
        ] {
            let l = parse_lease(&format!(
                r#"{{"metadata":{{"resourceVersion":"1"}},"spec":{{"holderIdentity":"run-a","renewTime":"2026-01-01T00:00:00Z"{duration}}}}}"#
            ))
            .unwrap_or_else(|| panic!("lease"));
            assert!(l.renew.is_some());
            assert!(l.held_by_other("run-b", i64::MAX / 2), "{duration:?}");
            assert!(!l.held_by_other("run-a", i64::MAX / 2), "{duration:?}");
        }
        let l = parse_lease(r#"{"metadata":{"resourceVersion":"1","labels":{"a":"b"}},"spec":{}}"#)
            .unwrap_or_else(|| panic!("lease"));
        assert_eq!(l.labels, json!({"a": "b"}));
    }

    #[test]
    fn namespaced_resource_discovery_fails_closed() {
        let types = parse_namespaced_resources(
            "configmaps\nevents\nsecrets\ndeployments.apps\nevents.events.k8s.io\npods.metrics.k8s.io\nroles.rbac.authorization.k8s.io\nsecrets\n",
        )
        .unwrap();
        assert_eq!(
            types,
            [
                "configmaps",
                "secrets",
                "deployments.apps",
                "roles.rbac.authorization.k8s.io"
            ]
        );
        for bad in [
            "",
            "\n\n",
            "events\n",
            "pods\n<html>",
            "pods\nNAME SHORTNAMES",
        ] {
            let e = parse_namespaced_resources(bad).unwrap_err();
            assert_eq!(e.code, "BST-6013", "{bad:?}");
        }
    }

    #[test]
    fn rendered_objects_and_who_wrote_their_secrets() {
        let text = "# Generated by ferrum-bastion\n---\napiVersion: external-secrets.io/v1\nkind: ExternalSecret\nmetadata:\n  name: db\n  namespace: ferrum\nspec:\n  target:\n    name: db-url\n---\napiVersion: cert-manager.io/v1\nkind: Certificate\nmetadata:\n  name: admin-tls\n  namespace: ferrum\nspec:\n  secretName: admin-tls\n---\napiVersion: external-secrets.io/v1\nkind: ExternalSecret\nmetadata:\n  name: nexus-db\n";
        let o = parse_rendered_objects(text, "ferrum", "m.yaml").unwrap();
        let got: Vec<(&str, &str, Option<&str>)> = o
            .iter()
            .map(|o| (o.resource.as_str(), o.name.as_str(), o.produces.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("externalsecret.external-secrets.io", "db", Some("db-url")),
                (
                    "certificate.cert-manager.io",
                    "admin-tls",
                    Some("admin-tls")
                ),
                (
                    "externalsecret.external-secrets.io",
                    "nexus-db",
                    Some("nexus-db")
                ),
            ]
        );
        assert_eq!(o[0].display("ferrum"), "ExternalSecret ferrum/db");

        let written = |es: &[&str], cert: &str| SecretOrigin::Other {
            external_secrets: es.iter().map(|s| s.to_string()).collect(),
            certificate: cert.into(),
            resource_version: "1".into(),
        };
        assert!(written(&["db"], "").written_for(&o[0]));
        assert!(!written(&["legacy"], "").written_for(&o[0]));
        assert!(!written(&[], "db").written_for(&o[0]));
        assert!(written(&[], "admin-tls").written_for(&o[1]));
        assert!(!written(&["admin-tls"], "").written_for(&o[1]));
        assert!(!SecretOrigin::Ours.written_for(&o[1]));

        // Another namespace, a document without a name, invalid YAML: never guessed.
        for bad in [
            text.replace(
                "name: admin-tls\n  namespace: ferrum",
                "name: admin-tls\n  namespace: other",
            ),
            "---\napiVersion: v1\nkind: Secret\nmetadata: {}\n".into(),
            "---\nkind: [\n".into(),
        ] {
            let e = parse_rendered_objects(&bad, "ferrum", "m.yaml").unwrap_err();
            assert_eq!(e.code, "BST-6014", "{bad}");
        }
    }

    #[test]
    fn helm_filters_and_lists() {
        assert_eq!(
            exact_filter(&["ferrum-edge", "a.b"]),
            "^(ferrum-edge|a\\.b)$"
        );
        assert_eq!(
            parse_helm_list(r#"[{"name":"a"},{"name":"b"}]"#),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(parse_helm_list("[]"), Some(vec![]));
        assert_eq!(
            parse_helm_list("Error: kubernetes cluster unreachable"),
            None
        );
        assert_eq!(parse_helm_list(r#"[{"chart":"x"}]"#), None);
    }

    fn destroy_plan(outputs: Value, resources: Value) -> String {
        json!({
            "format_version": "1.2",
            "prior_state": {"values": {"outputs": outputs}},
            "resource_changes": resources,
        })
        .to_string()
    }

    fn deleted(address: &str, before: Value) -> Value {
        json!({"address": address, "mode": "managed", "change": {"actions": ["delete"], "before": before}})
    }

    #[test]
    fn destroy_plans_must_name_this_stack_environment() {
        let ours = json!({"managed-by": "ferrum-bastion", "bastion-stack": "shop", "bastion-environment": "staging", "bastion-target": "eu-west", "team": "x"});
        let theirs = json!({"managed-by": "ferrum-bastion", "bastion-stack": "shop", "bastion-environment": "production", "bastion-target": "eu-west"});
        let untagged = deleted("aws_iam_role_policy_attachment.ssm", json!({"role": "r"}));
        let check = |p: String| check_destroy_plan_owner(&p, "shop", "staging", "eu-west");
        // The blueprint's ownership output names this stack environment (AWS/GCP `labels`,
        // Azure `tags`).
        for key in ["labels", "tags"] {
            let p = destroy_plan(
                json!({key: {"sensitive": false, "value": ours}}),
                json!([untagged, deleted("aws_lb.this", json!({"tags_all": ours}))]),
            );
            assert!(check(p).is_ok(), "{key}");
        }
        // Another target's state of the same stack environment.
        let sibling = json!({"managed-by": "ferrum-bastion", "bastion-stack": "shop", "bastion-environment": "staging", "bastion-target": "us-east"});
        let p = destroy_plan(
            json!({"labels": {"sensitive": false, "value": sibling}}),
            json!([deleted("aws_lb.this", json!({"tags_all": sibling}))]),
        );
        assert_eq!(check(p).unwrap_err().code, "BST-5204");
        // The production state selected by a staging stack (shared account, wrong key).
        let p = destroy_plan(
            json!({"labels": {"sensitive": false, "value": theirs}}),
            json!([deleted("aws_lb.this", json!({"tags_all": theirs}))]),
        );
        let e = check(p).unwrap_err();
        assert_eq!(e.code, "BST-5204", "{e:?}");
        assert_eq!(e.exit, crate::error::Exit::Policy);
        // A matching output, but a deleted resource tagged for another environment.
        let p = destroy_plan(
            json!({"labels": {"sensitive": false, "value": ours}}),
            json!([deleted(
                "google_compute_instance.x",
                json!({"labels": theirs})
            )]),
        );
        assert_eq!(check(p).unwrap_err().code, "BST-5204");
        // No ownership output (an apply that failed early): resource tags decide.
        let p = destroy_plan(
            json!({}),
            json!([
                untagged,
                deleted("azurerm_resource_group.this", json!({"tags": ours}))
            ]),
        );
        assert!(check(p).is_ok());
        // Nothing establishes the owner: refused.
        let p = destroy_plan(json!({}), json!([untagged]));
        assert_eq!(check(p).unwrap_err().code, "BST-5205");
        assert_eq!(check("not json".into()).unwrap_err().code, "BST-5205");
        // Nothing to delete (an empty state): nothing to establish.
        let p = destroy_plan(
            json!({}),
            json!([{"address": "data.aws_ami.x", "mode": "data", "change": {"actions": ["delete"]}}]),
        );
        assert_eq!(check(p).unwrap(), 0);
        assert_eq!(
            check(json!({"format_version": "1.2"}).to_string()).unwrap(),
            0
        );
    }

    /// A saved apply plan: the prior state's outputs and resources (in a child module, as the
    /// blueprints keep them), and the planned changes.
    fn apply_plan(outputs: Value, resources: Value, changes: Value) -> String {
        json!({
            "format_version": "1.2",
            "prior_state": {"values": {"outputs": outputs, "root_module": {"child_modules": [{"address": "module.fleet", "resources": resources}]}}},
            "resource_changes": changes,
        })
        .to_string()
    }

    fn state_resource(address: &str, values: Value) -> Value {
        json!({"address": address, "mode": "managed", "values": values})
    }

    fn change(address: &str, actions: &[&str], before: Value) -> Value {
        json!({"address": address, "mode": "managed", "change": {"actions": actions, "before": before}})
    }

    #[test]
    fn apply_plans_must_not_change_another_owners_state() {
        let ours = json!({"managed-by": "ferrum-bastion", "bastion-stack": "shop", "bastion-environment": "staging", "bastion-target": "eu-west"});
        let sibling = json!({"managed-by": "ferrum-bastion", "bastion-stack": "shop", "bastion-environment": "staging", "bastion-target": "us-east"});
        let other_stack = json!({"managed-by": "ferrum-bastion", "bastion-stack": "bank", "bastion-environment": "staging", "bastion-target": "eu-west"});
        let check = |p: String| check_apply_plan_owner(&p, "shop", "staging", "eu-west");
        let created = change("module.fleet.aws_lb.this", &["create"], Value::Null);
        // A fresh state: everything is created.
        assert!(check(apply_plan(json!({}), json!([]), json!([created]))).is_ok());
        assert!(
            check(json!({"format_version": "1.2", "resource_changes": [created]}).to_string())
                .is_ok()
        );
        // This target's own state, by its ownership output or its resources' tags.
        for (outputs, resources) in [
            (
                json!({"labels": {"sensitive": false, "value": ours}}),
                json!([]),
            ),
            (
                json!({}),
                json!([state_resource(
                    "module.fleet.aws_lb.this",
                    json!({"tags_all": ours})
                )]),
            ),
        ] {
            let p = apply_plan(
                outputs,
                resources,
                json!([change(
                    "module.fleet.aws_db_instance.this",
                    &["delete", "create"],
                    json!({"tags": ours})
                )]),
            );
            assert!(check(p).is_ok());
        }
        // Another target's, another stack's or another environment's state: refused, whether
        // its output, a resource it holds or a resource the plan changes names the other owner,
        // and even when the plan only creates.
        for theirs in [&sibling, &other_stack] {
            for p in [
                apply_plan(
                    json!({"tags": {"sensitive": false, "value": theirs}}),
                    json!([]),
                    json!([created]),
                ),
                apply_plan(
                    json!({}),
                    json!([state_resource(
                        "module.fleet.google_compute_instance.x",
                        json!({"labels": theirs})
                    )]),
                    json!([created]),
                ),
                apply_plan(
                    json!({"labels": {"sensitive": false, "value": ours}}),
                    json!([]),
                    json!([change(
                        "module.fleet.aws_db_instance.this",
                        &["delete"],
                        json!({"tags_all": theirs})
                    )]),
                ),
            ] {
                let e = check(p).unwrap_err();
                assert_eq!(e.code, "BST-5204", "{e:?}");
                assert_eq!(e.exit, crate::error::Exit::Policy);
                assert!(e.message.contains("nothing was applied"), "{e:?}");
            }
        }
        // A non-empty state that carries no ownership at all: only creating is allowed.
        let untagged = json!([state_resource(
            "module.fleet.random_password.db",
            json!({"length": 32})
        )]);
        assert!(check(apply_plan(json!({}), untagged.clone(), json!([created]))).is_ok());
        for actions in [
            &["update"][..],
            &["delete"],
            &["create", "delete"],
            &["forget"],
        ] {
            let p = apply_plan(
                json!({}),
                untagged.clone(),
                json!([change(
                    "module.fleet.random_password.db",
                    actions,
                    json!({"length": 32})
                )]),
            );
            assert_eq!(check(p).unwrap_err().code, "BST-5205", "{actions:?}");
        }
        assert_eq!(check("not json".into()).unwrap_err().code, "BST-5205");
    }

    #[test]
    fn plan_summaries() {
        assert!(plan_destroys("Plan: 1 to add, 0 to change, 2 to destroy."));
        assert!(!plan_destroys("Plan: 1 to add, 0 to change, 0 to destroy."));
        assert!(plan_summary_known("No changes."));
        assert!(plan_summary_known(
            "Plan: 1 to add, 0 to change, 0 to destroy."
        ));
        assert!(!plan_summary_known("plan written"));
    }

    #[test]
    fn rendered_workloads_from_a_manifest() {
        let m = "---\n# Source: c/templates/svc.yaml\napiVersion: v1\nkind: Service\nmetadata:\n  name: s\n---\napiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: db\nspec:\n  replicas: 2\n  template:\n    spec:\n      containers:\n        - name: pg\n          image: postgres@sha256:00\n";
        let w = rendered_workloads(m).unwrap_or_default();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].kind, "StatefulSet");
        assert_eq!(w[0].name, "db");
        assert_eq!(w[0].replicas, Some(2));
        assert_eq!(
            w[0].containers,
            vec![("pg".to_string(), "postgres@sha256:00".to_string())]
        );
    }

    #[test]
    fn ansible_completed_hosts_requires_marker_and_clean_recap() {
        assert!(ansible_completed_hosts("", "remove").is_empty());
        assert!(
            ansible_completed_hosts(
                "PLAY [Check] ***\nskipping: no hosts matched\nPLAY RECAP ***\n",
                "remove"
            )
            .is_empty()
        );
        // Fact-gathering only (e.g. inherited ANSIBLE_RUN_TAGS): recap has ok=1 but no marker.
        assert!(
            ansible_completed_hosts(
                "PLAY RECAP ***\ngw-1 : ok=1 changed=0 unreachable=0 failed=0\n",
                "remove"
            )
            .is_empty()
        );
        // Wrong playbook name in marker does not count.
        assert!(
            ansible_completed_hosts(
                "msg: BASTION_PLAYBOOK_COMPLETE playbook=verify host=gw-1\nPLAY RECAP ***\ngw-1 : ok=3 changed=0 unreachable=0 failed=0\n",
                "remove"
            )
            .is_empty()
        );
        // Failed host in PLAY RECAP does not count even if marker appeared.
        assert!(
            ansible_completed_hosts(
                "msg: BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-1\nPLAY RECAP ***\ngw-1 : ok=3 changed=0 unreachable=0 failed=1\n",
                "remove"
            )
            .is_empty()
        );
        // Real host with marker + clean recap (including ANSI color escapes).
        let out = "ok: [gw-1] => {\n  \"msg\": \"BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-1\"\n}\nPLAY RECAP ***\n\x1b[0;32mgw-1\x1b[0m : \x1b[0;32mok=4\x1b[0m \x1b[0;33mchanged=1\x1b[0m unreachable=0 failed=0\n";
        assert_eq!(
            ansible_completed_hosts(out, "remove"),
            BTreeSet::from(["gw-1".to_string()])
        );
    }

    #[test]
    fn parse_ansible_inventory_hosts_expands_ferrum_children_only() {
        let json = r#"{
            "ferrum_edge": {"children": ["eu_edge"], "hosts": ["gw-1"]},
            "eu_edge": {"hosts": ["gw-2"], "children": ["ferrum_edge"]},
            "ferrum_nexus": {"hosts": ["nx-1"]},
            "unrelated": {"hosts": ["bastion-jump"]}
        }"#;
        assert_eq!(
            parse_ansible_inventory_hosts(json).unwrap(),
            BTreeSet::from(["gw-1".to_string(), "gw-2".to_string(), "nx-1".to_string()])
        );
        assert!(parse_ansible_inventory_hosts("not json").is_err());
        assert!(
            parse_ansible_inventory_hosts(r#"{"ferrum_edge": {"hosts": ["gw-1,gw-2"]}}"#).is_err()
        );
        assert!(parse_ansible_inventory_hosts(r#"{"ferrum_edge": {"hosts": ["-bad"]}}"#).is_err());
        let completed = ansible_completed_host_ids(
            "msg: BASTION_PLAYBOOK_COMPLETE playbook=remove host=gw-1 host_id=abc123\nPLAY RECAP ***\ngw-1 : ok=3 changed=1 unreachable=0 failed=0\n",
            "remove",
        );
        assert_eq!(
            completed,
            BTreeMap::from([("gw-1".to_string(), Some("abc123".to_string()))])
        );
        let recorded = BTreeMap::from([("gw-1".to_string(), "abc123".to_string())]);
        assert!(vm_host_id_mismatch(&recorded, &completed, &[]).is_none());
        let swapped = BTreeMap::from([("gw-1".to_string(), Some("zzz999".to_string()))]);
        assert!(vm_host_id_mismatch(&recorded, &swapped, &[]).is_some());
        assert!(vm_host_id_mismatch(&recorded, &swapped, &["gw-1".to_string()]).is_none());
    }

    /// Two hosts with different keys cannot both read one Nexus database, whatever each host
    /// says about itself and in whatever order they answer.
    #[test]
    fn nexus_key_reports_of_several_hosts_fail_closed_when_they_disagree() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let line = |host: &str, rest: &str| {
            format!("ok: [{host}] => {{\"msg\": \"BASTION_NEXUS_KEY_STATE host={host} {rest}\"}}\n")
        };
        let present = |host: &str, hex: &str| {
            line(host, &format!("state=present sha256={hex} driver=sqlite"))
        };
        let state = |lines: [String; 2]| {
            let reversed = format!("{}{}", lines[1], lines[0]);
            let got = parse_ansible_nexus_key_state(&lines.concat());
            assert_eq!(got, parse_ansible_nexus_key_state(&reversed), "{reversed}");
            got
        };
        let agreed = |hex: &str, hosts: usize| {
            Some(AnsibleNexusKeyState::Present {
                fingerprint: format!("sha256:{hex}"),
                drivers: vec![Some("sqlite".into()); hosts],
            })
        };
        // The same key in either case of its hex digits; a fresh host does not hide it.
        let lower = b.to_ascii_lowercase();
        assert_eq!(
            state([present("n1", &b), present("n2", &lower)]),
            agreed(&lower, 2)
        );
        assert_eq!(
            state([present("n1", &a), line("n2", "state=fresh")]),
            agreed(&a, 1)
        );
        for (other, expected) in [
            (present("n2", &b), AnsibleNexusKeyState::Conflict),
            // A key whose fingerprint cannot be read is not the key of the other host.
            (present("n2", &a[1..]), AnsibleNexusKeyState::Conflict),
            (line("n2", "state=present"), AnsibleNexusKeyState::Conflict),
            (line("n2", "state=conflict"), AnsibleNexusKeyState::Conflict),
            (
                line("n2", "state=unverified_data"),
                AnsibleNexusKeyState::UnverifiedData,
            ),
        ] {
            assert_eq!(
                state([present("n1", &a), other.clone()]),
                Some(expected),
                "{other}"
            );
        }
        assert_eq!(parse_ansible_nexus_key_state("PLAY RECAP ***\n"), None);

        // What `remove.yml` reports before it deletes the key files: keys that differ are refused.
        let removed = |host: &str, hex: &str| {
            format!("\"BASTION_NEXUS_KEY_FINGERPRINT host={host} sha256={hex} driver=postgres\"\n")
        };
        let both = |x: &str, y: &str| {
            parse_ansible_nexus_key_fingerprints(&(removed("n1", x) + &removed("n2", y)))
        };
        assert_eq!(
            both(&a, &a).unwrap(),
            Some((
                format!("sha256:{a}"),
                vec!["postgres".to_string(), "postgres".to_string()]
            ))
        );
        assert_eq!(both(&a, &b).unwrap_err().code, "BST-6113");
        assert_eq!(parse_ansible_nexus_key_fingerprints("").unwrap(), None);
        // Unlike above, a host without a readable fingerprint only adds nothing: the role reports
        // a host only when it found one.
        for unreadable in ["", &a[1..]] {
            assert_eq!(
                both(&a, unreadable).unwrap(),
                Some((format!("sha256:{a}"), vec!["postgres".to_string()]))
            );
            assert_eq!(both(unreadable, unreadable).unwrap(), None);
        }
    }
}
