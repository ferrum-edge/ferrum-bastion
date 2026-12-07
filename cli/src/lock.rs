//! `ferrum-stack.lock`: exact artifacts for a stack (render contract section 6, ADR-0004).
//! JSON with sorted keys; deterministic for identical inputs.

use crate::catalog::{Catalog, ImageRef, ProductVersion};
use crate::embedded;
use crate::error::{BastionError, Exit, Result};
use crate::load::LoadedStack;
use crate::model::API_VERSION;
use crate::util::{canonical_json, pretty_json, sha256_hex, write_atomic};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub const LOCK_FILE: &str = "ferrum-stack.lock";
pub const BASTION_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Bridge charts Bastion ships (tree digests recorded in the lock when embedded).
pub const BRIDGE_CHARTS: &[&str] = &["ferrum-foundry", "ferrum-nexus", "bastion-postgres"];

pub fn lock_path(loaded: &LoadedStack) -> PathBuf {
    loaded.dir.join(LOCK_FILE)
}

/// A lock document and its digest.
#[derive(Debug, Clone, PartialEq)]
pub struct Lock {
    pub value: Value,
}

impl Lock {
    /// sha256 of the canonical lock document (recorded in renders, history and promotions).
    pub fn digest(&self) -> String {
        format!(
            "sha256:{}",
            sha256_hex(canonical_json(&self.value).as_bytes())
        )
    }

    pub fn product(&self, id: &str) -> Option<&Value> {
        self.value.get("products").and_then(|p| p.get(id))
    }

    /// `repo@sha256:...` of a product image variant.
    pub fn image(&self, product: &str, variant: &str) -> Option<ImageRef> {
        let img = self.product(product)?.get("images")?.get(variant)?;
        Some(ImageRef {
            repository: img.get("repository")?.as_str()?.to_string(),
            tag: img.get("tag").and_then(Value::as_str).map(str::to_string),
            digest: img.get("digest")?.as_str()?.to_string(),
        })
    }

    pub fn dependency_image(&self, id: &str) -> Option<ImageRef> {
        let r = self
            .value
            .get("dependencies")?
            .get("images")?
            .get(id)?
            .as_str()?;
        ImageRef::parse(r)
    }

    pub fn str_at(&self, pointer: &str) -> Option<&str> {
        self.value.pointer(pointer).and_then(Value::as_str)
    }
}

fn product_entry(pv: &ProductVersion) -> Value {
    let mut m = Map::new();
    m.insert("version".into(), json!(pv.version));
    m.insert("tag".into(), json!(pv.tag));
    m.insert("commit".into(), json!(pv.commit));
    if let Some(c) = &pv.contracts {
        m.insert("contracts".into(), json!(c));
    }
    if let Some(b) = &pv.build_identity {
        m.insert("buildIdentity".into(), json!(b));
    }
    if !pv.images.is_empty() {
        let mut images = Map::new();
        for i in &pv.images {
            images.insert(
                i.variant.clone(),
                json!({
                    "repository": i.repositories.first().cloned().unwrap_or_default(),
                    "mirrors": i.repositories.iter().skip(1).cloned().collect::<Vec<_>>(),
                    "tag": i.tag,
                    "digest": i.digest,
                }),
            );
        }
        m.insert("images".into(), Value::Object(images));
    }
    if !pv.binaries.is_empty() {
        let mut bins = Map::new();
        for b in &pv.binaries {
            bins.insert(
                format!("{}-{}", b.os, b.arch),
                json!({"asset": b.asset, "sha256": b.sha256}),
            );
        }
        m.insert("binaries".into(), Value::Object(bins));
    }
    if let Some(u) = &pv.binary_release_url {
        m.insert("binaryReleaseUrl".into(), json!(u));
    }
    if !pv.charts.is_empty() {
        let mut charts = Map::new();
        for c in &pv.charts {
            let tree = c.vendored_path.as_deref().and_then(embedded::tree_sha256);
            charts.insert(
                c.name.clone(),
                json!({
                    "version": c.version,
                    "appVersion": c.app_version,
                    "source": c.source,
                    "vendoredPath": c.vendored_path,
                    "treeSha256": tree,
                }),
            );
        }
        m.insert("charts".into(), Value::Object(charts));
    }
    if let Some(b) = &pv.build {
        m.insert(
            "build".into(),
            json!({"context": b.context, "dockerfile": b.dockerfile, "base": b.base}),
        );
    }
    Value::Object(m)
}

/// Compute the lock a stack should have with this binary's embedded catalog.
pub fn compute(loaded: &LoadedStack, catalog: &Catalog) -> Result<Lock> {
    let suite_id = &loaded.stack.spec.suite;
    let suite = catalog.suite(suite_id).ok_or_else(|| {
        BastionError::compat(
            "BST-2001",
            format!("suite release '{suite_id}' is not in the catalog"),
        )
    })?;
    let mut products = Map::new();
    for (id, version) in &suite.spec.products {
        let pv = catalog.product_version(suite, id).ok_or_else(|| {
            BastionError::compat(
                "BST-2002",
                format!("suite {suite_id} pins {id} {version} but the catalog has no such version"),
            )
        })?;
        products.insert(id.clone(), product_entry(pv));
    }
    if let Some(r) = loaded
        .stack
        .spec
        .products
        .nexus
        .image
        .as_ref()
        .map(|i| i.reference.clone())
        && let Some(Value::Object(n)) = products.get_mut("nexus")
    {
        n.insert("image".into(), json!(r));
    }
    let mut deps = Map::new();
    for i in &catalog.dependencies.images {
        deps.insert(i.id.clone(), json!(i.reference));
    }
    let mut bridge = Map::new();
    for c in BRIDGE_CHARTS {
        if let Some(t) = embedded::tree_sha256(&format!("kubernetes/helm/charts/{c}")) {
            bridge.insert(
                (*c).to_string(),
                json!({"path": format!("kubernetes/helm/charts/{c}"), "treeSha256": t}),
            );
        }
    }
    let value = json!({
        "apiVersion": API_VERSION,
        "kind": "StackLock",
        "stack": loaded.name(),
        "suite": suite_id,
        "catalogSha256": embedded::tree_sha256("catalog"),
        "contracts": suite.spec.products.get("contracts"),
        "bastionVersion": BASTION_VERSION,
        "specSha256": loaded.spec_digest(),
        "products": Value::Object(products),
        "dependencies": {"images": Value::Object(deps)},
        "bridgeCharts": Value::Object(bridge),
    });
    Ok(Lock {
        value: crate::util::sorted(&value),
    })
}

/// State of the lock file on disk relative to the computed lock.
#[derive(Debug, Clone, PartialEq)]
pub enum LockState {
    Missing,
    /// Keys whose values differ (the Bastion version alone never makes a lock stale).
    Stale(Vec<String>),
    Current(Lock),
}

pub fn read(path: &Path) -> Result<Option<Lock>> {
    match std::fs::read_to_string(path) {
        Ok(t) => {
            let v: Value = serde_json::from_str(&t).map_err(|e| {
                BastionError::compat(
                    "BST-4002",
                    format!("{} is not valid JSON: {e}", path.display()),
                )
            })?;
            Ok(Some(Lock { value: v }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(BastionError::io(path.display(), e)),
    }
}

pub fn state(loaded: &LoadedStack, catalog: &Catalog) -> Result<LockState> {
    let expected = compute(loaded, catalog)?;
    let Some(on_disk) = read(&lock_path(loaded))? else {
        return Ok(LockState::Missing);
    };
    let mut diffs = Vec::new();
    let keys: std::collections::BTreeSet<String> = expected
        .value
        .as_object()
        .into_iter()
        .chain(on_disk.value.as_object())
        .flat_map(|m| m.keys().cloned())
        .collect();
    for k in keys {
        if k == "bastionVersion" {
            continue;
        }
        if expected.value.get(&k) != on_disk.value.get(&k) {
            diffs.push(k);
        }
    }
    if diffs.is_empty() {
        Ok(LockState::Current(on_disk))
    } else {
        Ok(LockState::Stale(diffs))
    }
}

pub fn write(loaded: &LoadedStack, lock: &Lock) -> Result<PathBuf> {
    let path = lock_path(loaded);
    write_atomic(&path, pretty_json(&lock.value).as_bytes(), Some(0o644))?;
    Ok(path)
}

/// Lock gate for render/plan/deploy: a current lock, or (with `--update-lock`, never in
/// protected environments) a freshly written one. A protected environment refuses
/// `--update-lock` even when the lock is current, so the flag never reaches production.
pub fn ensure(
    loaded: &LoadedStack,
    catalog: &Catalog,
    update: bool,
    protected: bool,
) -> Result<Lock> {
    if update && protected {
        return Err(BastionError::policy(
            "BST-4003",
            "--update-lock is refused for protected environments",
        )
        .with_hint("run `ferrum-bastion lock`, review the lock change like code, and commit it"));
    }
    match state(loaded, catalog)? {
        LockState::Current(l) => Ok(l),
        other => {
            let why = match &other {
                LockState::Missing => format!("{} is missing", lock_path(loaded).display()),
                LockState::Stale(d) => format!(
                    "{} is stale (changed: {})",
                    lock_path(loaded).display(),
                    d.join(", ")
                ),
                LockState::Current(_) => String::new(),
            };
            if update {
                let lock = compute(loaded, catalog)?;
                write(loaded, &lock)?;
                return Ok(lock);
            }
            Err(BastionError::new(Exit::Compatibility, "BST-4001", why)
                .with_hint("run `ferrum-bastion lock` (or pass --update-lock outside protected environments)"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::parse_document;

    const DOC: &str = r#"
apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata: {name: demo, organization: acme}
spec:
  suite: "2026.12.0"
  profile: gateway
  environments:
    - {name: dev, targets: [{name: local, type: compose}]}
"#;

    fn loaded(dir: &Path, text: &str) -> LoadedStack {
        let p = dir.join("ferrum-stack.yaml");
        std::fs::write(&p, text).unwrap();
        parse_document(text, &p).unwrap()
    }

    #[test]
    fn lock_is_deterministic_and_complete() {
        let dir = tempfile::tempdir().unwrap();
        let l = loaded(dir.path(), DOC);
        let c = Catalog::load().unwrap();
        let a = compute(&l, &c).unwrap();
        let b = compute(&l, &c).unwrap();
        assert_eq!(pretty_json(&a.value), pretty_json(&b.value));
        assert_eq!(a.digest(), b.digest());
        let edge = a.image("edge", "default").unwrap();
        assert_eq!(edge.repository, "docker.io/ferrumedge/ferrum-edge");
        assert!(edge.digest.starts_with("sha256:c86003cf"));
        assert_eq!(a.str_at("/products/edge/version"), Some("1.0.1"));
        assert_eq!(a.str_at("/contracts"), Some("contracts-edge-1.0.1"));
        assert!(
            a.value
                .pointer("/products/edge/binaries/linux-x86_64/sha256")
                .is_some()
        );
        assert!(a.dependency_image("postgres").is_some());
        assert!(
            a.value
                .get("catalogSha256")
                .and_then(Value::as_str)
                .is_some()
        );
        // keys are sorted on disk
        let text = pretty_json(&a.value);
        let api = text.find("\"apiVersion\"").unwrap();
        let suite = text.find("\"suite\"").unwrap();
        assert!(api < suite);
    }

    #[test]
    fn missing_stale_current() {
        let dir = tempfile::tempdir().unwrap();
        let l = loaded(dir.path(), DOC);
        let c = Catalog::load().unwrap();
        assert_eq!(state(&l, &c).unwrap(), LockState::Missing);
        let err = ensure(&l, &c, false, false).unwrap_err();
        assert_eq!(err.exit, Exit::Compatibility);
        // --update-lock refused when protected
        let err = ensure(&l, &c, true, true).unwrap_err();
        assert_eq!(err.exit, Exit::Policy);
        let lock = ensure(&l, &c, true, false).unwrap();
        assert!(matches!(state(&l, &c).unwrap(), LockState::Current(_)));
        // changing the spec makes the lock stale
        let l2 = loaded(
            dir.path(),
            &DOC.replace("profile: gateway", "profile: custom"),
        );
        match state(&l2, &c).unwrap() {
            LockState::Stale(d) => assert_eq!(d, vec!["specSha256".to_string()]),
            other => panic!("expected stale, got {other:?}"),
        }
        // the bastion version alone does not make it stale
        let mut v = lock.value.clone();
        v["bastionVersion"] = json!("9.9.9");
        std::fs::write(lock_path(&l), pretty_json(&v)).unwrap();
        assert!(matches!(state(&l, &c).unwrap(), LockState::Current(_)));
    }
}
