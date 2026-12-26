//! `ferrum-stack.lock`: exact artifacts for a stack (render contract section 6, ADR-0004).
//! JSON with sorted keys; deterministic for identical inputs.

use crate::catalog::{Catalog, ImageRef, ProductVersion, SuiteRelease, suite_order};
use crate::embedded;
use crate::error::{BastionError, Exit, Result};
use crate::load::LoadedStack;
use crate::model::API_VERSION;
use crate::render;
use crate::state::StateDir;
use crate::util::{canonical_json, parse_yaml, pretty_json, sha256_hex, write_atomic};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub const LOCK_FILE: &str = "ferrum-stack.lock";
pub const BASTION_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Tool minimums, and the third-party images of the suites that list none themselves.
const DEPENDENCIES_FILE: &str = "catalog/dependencies.yaml";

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

    /// The locked reference of a third-party image, as the catalog writes it.
    pub fn dependency_reference(&self, id: &str) -> Option<&str> {
        self.value
            .get("dependencies")?
            .get("images")?
            .get(id)?
            .as_str()
    }

    pub fn dependency_image(&self, id: &str) -> Option<ImageRef> {
        ImageRef::parse(self.dependency_reference(id)?)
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

/// Digest of the catalog facts a suite uses: its release file (the third-party images it pins
/// included), the version entry it pins for each of its products (with each product's
/// version-independent facts), and the shared tool and provider lists. Adding another suite or
/// another product version leaves it unchanged, so existing locks stay current when the catalog
/// grows (ADR-0012).
pub fn suite_catalog_sha256(suite_id: &str) -> Result<String> {
    let mut suite: Option<Value> = None;
    for f in embedded::under("catalog/releases") {
        if f.path.ends_with(".yaml") {
            let v = parse_yaml(&String::from_utf8_lossy(f.contents), f.path)?;
            if v.pointer("/metadata/id").and_then(Value::as_str) == Some(suite_id) {
                suite = Some(v);
            }
        }
    }
    let suite = suite.ok_or_else(|| {
        BastionError::compat(
            "BST-2001",
            format!("suite release '{suite_id}' is not in the catalog"),
        )
    })?;
    let mut products = Vec::new();
    for f in embedded::under("catalog/products") {
        if f.path.ends_with(".yaml") {
            products.push(parse_yaml(&String::from_utf8_lossy(f.contents), f.path)?);
        }
    }
    let mut shared = Map::new();
    for path in [DEPENDENCIES_FILE, "catalog/providers.yaml"] {
        let text = embedded::text(path).ok_or_else(|| {
            BastionError::failure(
                "BST-9010",
                format!("embedded catalog file {path} is missing"),
            )
        })?;
        shared.insert(path.into(), parse_yaml(text, path)?);
    }
    Ok(suite_facts_sha256(&suite, products, shared))
}

/// The digest of [`suite_catalog_sha256`] over already parsed documents: product documents
/// the suite does not pin are dropped, the others keep only the pinned version entry.
///
/// The image list of `catalog/dependencies.yaml` counts only for a suite without its own.
///
/// `upgradeFrom` and `upgradeEvidence` say which older suites may move here, not what this suite
/// deploys. They are left out (as an empty list, which is how a suite starts), so recording an
/// upgrade rehearsal later does not make the locks of stacks already on the suite stale.
fn suite_facts_sha256(
    suite: &Value,
    products: Vec<Value>,
    mut shared: Map<String, Value>,
) -> String {
    if suite.pointer("/spec/dependencies").is_some()
        && let Some(Value::Object(spec)) = shared
            .get_mut(DEPENDENCIES_FILE)
            .and_then(|d| d.pointer_mut("/spec"))
    {
        spec.remove("images");
    }
    let pins = suite
        .pointer("/spec/products")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut suite = suite.clone();
    if let Some(Value::Object(spec)) = suite.pointer_mut("/spec") {
        spec.remove("upgradeEvidence");
        if spec.contains_key("upgradeFrom") {
            spec.insert("upgradeFrom".into(), json!([]));
        }
    }
    let mut used = Map::new();
    for mut v in products {
        let Some(id) = v
            .pointer("/metadata/id")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        let Some(pinned) = pins.get(&id).cloned() else {
            continue;
        };
        if let Some(Value::Array(versions)) = v.pointer_mut("/spec/versions") {
            versions.retain(|e| e.get("version") == Some(&pinned));
        }
        used.insert(id, v);
    }
    let doc = json!({"suite": suite, "products": used, "shared": shared});
    format!("sha256:{}", sha256_hex(canonical_json(&doc).as_bytes()))
}

/// Refuse to move a stack between suites the catalog has no in-place path for (ADR-0012).
/// `on_disk` is the committed lock; `to` is the suite the stack file now names. A move to an
/// older suite (numeric order) is refused before `upgradeFrom` is consulted, and `upgradeFrom`
/// allows only a move to a newer suite: a catalog entry never authorizes a downgrade.
pub fn check_transition(on_disk: Option<&Lock>, to: &SuiteRelease) -> Result<()> {
    let Some(from) = on_disk.and_then(|l| l.str_at("/suite")) else {
        return Ok(());
    };
    let to_id = to.metadata.id.as_str();
    if from == to_id {
        return Ok(());
    }
    let restart = "if no environment of this stack has ever run the old suite, delete ferrum-stack.lock, point products.nexus.image.reference (if set) at an image built for the new suite, and run `ferrum-bastion lock` again";
    if suite_order(to_id) < suite_order(from) {
        return Err(BastionError::compat(
            "BST-2005",
            format!("the lock pins suite {from}; moving the stack back to {to_id} is a downgrade, which is not supported"),
        )
        .with_hint(format!("product migrations are forward-only: a rollback is a restore of the backup taken before the upgrade (ADR-0011); {restart}")));
    }
    if suite_order(from) < suite_order(to_id) && to.spec.upgrade_from.iter().any(|s| s == from) {
        return Ok(());
    }
    let paths = if to.spec.upgrade_from.is_empty() {
        "none".to_string()
    } else {
        to.spec.upgrade_from.join(", ")
    };
    Err(BastionError::compat(
        "BST-2004",
        format!("suite {to_id} has no supported in-place upgrade from {from} (it upgrades from: {paths})"),
    )
    .with_hint(format!("upgrade through a suite that lists {from} in upgradeFrom (`ferrum-bastion catalog suites`), one suite at a time; {restart}")))
}

/// The `sha256:...` part of a digest-pinned reference: what identifies an image whatever
/// repository or tag names it.
fn digest_of(reference: &str) -> Option<&str> {
    reference.rsplit_once('@').map(|(_, d)| d)
}

/// A build record may hold an abbreviated commit.
fn same_commit(recorded: &str, pinned: &str) -> bool {
    recorded.len() >= 7 && pinned.starts_with(recorded)
}

fn nexus_image_conflict(message: String) -> BastionError {
    BastionError::compat("BST-2006", message).with_hint(
        "build this suite's Nexus with `ferrum-bastion build nexus --push <repository>`, set products.nexus.image.reference to the printed reference and run `ferrum-bastion lock` again (or remove the reference when the stack does not run Nexus)",
    )
}

/// Refuse a new lock that pins another Nexus commit with the image digest the committed lock
/// already names: the digest was built from the old commit (Nexus publishes no image).
fn check_nexus_image_change(on_disk: Option<&Lock>, new: &Lock) -> Result<()> {
    let Some(old) = on_disk else {
        return Ok(());
    };
    let commit = |l: &Lock| l.str_at("/products/nexus/commit").map(str::to_string);
    let digest = |l: &Lock| {
        l.str_at("/products/nexus/image")
            .and_then(digest_of)
            .map(str::to_string)
    };
    let (Some(from), Some(to), Some(image)) = (commit(old), commit(new), digest(new)) else {
        return Ok(());
    };
    if from != to && digest(old).as_deref() == Some(image.as_str()) {
        return Err(nexus_image_conflict(format!(
            "the lock would move Nexus from commit {from} to {to} but keep image {image}, which was built for the old commit"
        )));
    }
    Ok(())
}

/// Refuse a lock whose Nexus image is known to come from another commit than the one the lock
/// pins. The evidence is what this state directory recorded: `build nexus` results, and the
/// renders deployed for this stack, whose suite names the commit they ran. It covers locks written
/// before this check and a lock file that was deleted and written anew. A digest this state
/// directory never saw cannot be judged.
pub fn check_nexus_image(
    loaded: &LoadedStack,
    catalog: &Catalog,
    lock: &Lock,
    state: &StateDir,
) -> Result<()> {
    let Some(commit) = lock.str_at("/products/nexus/commit") else {
        return Ok(());
    };
    let Some(image) = lock.str_at("/products/nexus/image").and_then(digest_of) else {
        // No reference: render uses the build record of the pinned version.
        let version = lock.str_at("/products/nexus/version").unwrap_or_default();
        return match state.nexus_build(version).and_then(|b| b.commit) {
            Some(built) if !same_commit(&built, commit) => Err(nexus_image_conflict(format!(
                "the recorded build of Nexus {version} is from commit {built}, the lock pins {commit}"
            ))),
            _ => Ok(()),
        };
    };
    for b in state.nexus_builds() {
        if let (Some(built), Some(r)) = (&b.commit, &b.reference)
            && !same_commit(built, commit)
            && digest_of(r) == Some(image)
        {
            return Err(nexus_image_conflict(format!(
                "Nexus image {image} was built from commit {built}, the lock pins {commit}"
            )));
        }
    }
    // Every recorded environment and target: one since renamed or removed from the stack still
    // tells which commit its image was built from.
    let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten();
    for root in ["deployed", "baseline"] {
        for env in entries(&state.root.join(root).join(loaded.name())) {
            for entry in entries(&env.path()) {
                let dir = entry.path();
                let Some(suite) = render::suite_running_image(&dir, image) else {
                    continue;
                };
                let ran = catalog
                    .suite(&suite)
                    .and_then(|s| catalog.product_version(s, "nexus"))
                    .map(|v| v.commit.as_str());
                if ran.is_some_and(|c| c != commit) {
                    return Err(nexus_image_conflict(format!(
                        "Nexus image {image} is what {}/{} runs on suite {suite}, which pins another Nexus commit than the lock ({commit})",
                        env.file_name().to_string_lossy(),
                        entry.file_name().to_string_lossy()
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Compute, check against the committed lock (suite transitions, Nexus image) and write the lock.
pub fn update_lock(loaded: &LoadedStack, catalog: &Catalog, state: &StateDir) -> Result<Lock> {
    let to = catalog.suite(&loaded.stack.spec.suite).ok_or_else(|| {
        BastionError::compat(
            "BST-2001",
            format!(
                "suite release '{}' is not in the catalog",
                loaded.stack.spec.suite
            ),
        )
    })?;
    let on_disk = read(&lock_path(loaded))?;
    check_transition(on_disk.as_ref(), to)?;
    let lock = compute(loaded, catalog)?;
    check_nexus_image_change(on_disk.as_ref(), &lock)?;
    check_nexus_image(loaded, catalog, &lock, state)?;
    write(loaded, &lock)?;
    Ok(lock)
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
    for i in catalog.suite_images(suite) {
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
        "suiteCatalogSha256": suite_catalog_sha256(suite_id)?,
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
/// A current lock still has to name a Nexus image of its own commit ([`check_nexus_image`]).
pub fn ensure(
    loaded: &LoadedStack,
    catalog: &Catalog,
    state_dir: &StateDir,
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
        LockState::Current(l) => {
            check_nexus_image(loaded, catalog, &l, state_dir)?;
            Ok(l)
        }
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
                return update_lock(loaded, catalog, state_dir);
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
    use crate::state::BuildRecord;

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
                .get("suiteCatalogSha256")
                .and_then(Value::as_str)
                .is_some()
        );
        // keys are sorted on disk
        let text = pretty_json(&a.value);
        let api = text.find("\"apiVersion\"").unwrap();
        let suite = text.find("\"suite\"").unwrap();
        assert!(api < suite);
    }

    /// Locks the published 1.4.0 wrote (cli/tests/fixtures/locks-1.4.0/README.md). A difference
    /// here makes every such lock stale, although the customer's suite did not change.
    #[test]
    fn locks_written_by_1_4_0_stay_current() {
        let c = Catalog::load().unwrap();
        for (suite, text) in [
            (
                "2026.12.0",
                include_str!("../tests/fixtures/locks-1.4.0/2026.12.0.lock"),
            ),
            (
                "2026.12.1",
                include_str!("../tests/fixtures/locks-1.4.0/2026.12.1.lock"),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let l = loaded(dir.path(), &DOC.replace("2026.12.0", suite));
            let published: Value = serde_json::from_str(text).unwrap();
            let now = compute(&l, &c).unwrap().value;
            for key in ["suite", "suiteCatalogSha256", "products", "dependencies"] {
                assert_eq!(now.get(key), published.get(key), "suite {suite}: {key}");
            }
        }
    }

    /// A re-pin is a new suite with its own image list: it changes that suite's lock and digest,
    /// and nothing of the suites before it.
    #[test]
    fn a_suite_locks_its_own_third_party_images() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Catalog::load().unwrap();
        let old = compute(&loaded(dir.path(), DOC), &c).unwrap();
        let repin = format!(
            "docker.io/library/postgres:16.99-alpine@sha256:{}",
            "9".repeat(64)
        );
        let mut next = c.suite("2026.12.0").unwrap().clone();
        next.metadata.id = "2099.01.0".into();
        next.spec.dependencies = Some(
            serde_json::from_value(json!({"images": [{"id": "postgres", "reference": repin}]}))
                .unwrap(),
        );
        assert_eq!(c.dependency_image(&next, "postgres"), Some(repin.as_str()));
        assert_eq!(c.dependency_image(&next, "nginx"), None);
        c.suites.insert("2099.01.0".into(), next);
        assert_eq!(compute(&loaded(dir.path(), DOC), &c).unwrap(), old);

        // the digest: a suite's own list replaces the shared one, tool minimums stay shared
        let shared = |images: Value, tools: Value| {
            let mut m = Map::new();
            m.insert(
                DEPENDENCIES_FILE.into(),
                json!({"spec": {"images": images, "tools": tools}}),
            );
            m
        };
        let digest = |own: Option<&str>, images: &str, tools: &str| {
            let mut suite = json!({"metadata": {"id": "x"}, "spec": {"products": {}}});
            if let Some(o) = own {
                suite["spec"]["dependencies"] = json!({"images": [o]});
            }
            suite_facts_sha256(&suite, vec![], shared(json!([images]), json!([tools])))
        };
        assert_eq!(digest(Some("a"), "b", "t"), digest(Some("a"), "c", "t"));
        assert_ne!(digest(Some("a"), "b", "t"), digest(Some("d"), "b", "t"));
        assert_ne!(digest(Some("a"), "b", "t"), digest(Some("a"), "b", "u"));
        assert_ne!(digest(None, "b", "t"), digest(None, "c", "t"));
    }

    fn suite_doc(id: &str, edge: &str, upgrade_from: &[&str]) -> SuiteRelease {
        serde_json::from_value(json!({
            "metadata": {"id": id, "channel": "stable"},
            "spec": {"products": {"edge": edge}, "upgradeFrom": upgrade_from, "supportStatus": "supported"}
        }))
        .unwrap()
    }

    fn lock_on(suite: &str) -> Lock {
        Lock {
            value: json!({"suite": suite}),
        }
    }

    #[test]
    fn suite_digest_ignores_catalog_growth_outside_the_suite() {
        let suite =
            json!({"metadata": {"id": "2026.12.0"}, "spec": {"products": {"edge": "1.0.1"}}});
        let edge = |versions: Value| json!({"metadata": {"id": "edge"}, "spec": {"runtime": {"ports": [8000]}, "versions": versions}});
        let v101 = json!({"version": "1.0.1", "digest": "sha256:a"});
        let v110 = json!({"version": "1.1.0", "digest": "sha256:b"});
        // recording an upgrade path to the suite does not either
        let paths = |from: Value| {
            let mut s = suite.clone();
            s["spec"]["upgradeFrom"] = from;
            s
        };
        let mut proven = paths(json!(["2026.11.0"]));
        proven["spec"]["upgradeEvidence"] = json!({"2026.11.0": "docs/qualification/x.md"});
        assert_eq!(
            suite_facts_sha256(&paths(json!([])), vec![], Map::new()),
            suite_facts_sha256(&proven, vec![], Map::new())
        );
        let other = json!({"metadata": {"id": "unrelated"}, "spec": {"versions": [v110.clone()]}});
        let base = suite_facts_sha256(&suite, vec![edge(json!([v101.clone()]))], Map::new());
        // a newer Edge version and a product the suite does not pin change nothing
        let grown = suite_facts_sha256(
            &suite,
            vec![edge(json!([v110.clone(), v101.clone()])), other],
            Map::new(),
        );
        assert_eq!(base, grown);
        // a change to a fact the suite uses does
        let changed = suite_facts_sha256(
            &suite,
            vec![edge(json!([{"version": "1.0.1", "digest": "sha256:c"}]))],
            Map::new(),
        );
        assert_ne!(base, changed);
        let mut shared = Map::new();
        shared.insert("catalog/dependencies.yaml".into(), json!({"x": 1}));
        assert_ne!(
            base,
            suite_facts_sha256(&suite, vec![edge(json!([v101]))], shared)
        );
        // and the embedded catalog's digest is stable and well formed
        let d = suite_catalog_sha256("2026.12.0").unwrap();
        assert!(d.starts_with("sha256:") && d.len() == 71);
        assert_eq!(d, suite_catalog_sha256("2026.12.0").unwrap());
        assert_eq!(
            suite_catalog_sha256("1999.01.0").unwrap_err().code,
            "BST-2001"
        );
    }

    #[test]
    fn suite_transitions_follow_upgrade_from() {
        let next = suite_doc("2027.01.0", "1.1.0", &["2026.12.0"]);
        // no committed lock, same suite, or a listed path: allowed
        assert!(check_transition(None, &next).is_ok());
        assert!(check_transition(Some(&lock_on("2027.01.0")), &next).is_ok());
        assert!(check_transition(Some(&lock_on("2026.12.0")), &next).is_ok());
        // a suite the new one does not upgrade from
        let err = check_transition(Some(&lock_on("2026.11.0")), &next).unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.exit),
            ("BST-2004", Exit::Compatibility)
        );
        assert!(err.message.contains("2026.12.0"));
        // numeric order: 2026.12.10 is newer than 2026.12.9, so going there is not a downgrade
        let ten = suite_doc("2026.12.10", "1.0.2", &[]);
        let err = check_transition(Some(&lock_on("2026.12.9")), &ten).unwrap_err();
        assert_eq!(err.code, "BST-2004");
        // going back is a downgrade
        let old = suite_doc("2026.12.0", "1.0.1", &[]);
        let err = check_transition(Some(&lock_on("2027.01.0")), &old).unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.exit),
            ("BST-2005", Exit::Compatibility)
        );
        // ... even when the older suite (by mistake) lists the newer one in upgradeFrom
        let listed = suite_doc("2026.12.0", "1.0.1", &["2027.01.0"]);
        let err = check_transition(Some(&lock_on("2027.01.0")), &listed).unwrap_err();
        assert_eq!(err.code, "BST-2005");
        // a listed suite of the same numeric order is not an upgrade either
        let same = suite_doc("2026.12.00", "1.0.1", &["2026.12.0"]);
        let err = check_transition(Some(&lock_on("2026.12.0")), &same).unwrap_err();
        assert_eq!(err.code, "BST-2004");
    }

    #[test]
    fn update_lock_refuses_an_unsupported_suite_change_and_keeps_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let l = loaded(dir.path(), DOC);
        let c = Catalog::load().unwrap();
        let path = lock_path(&l);
        std::fs::write(&path, r#"{"suite": "2099.01.0"}"#).unwrap();
        let err = update_lock(&l, &c, &StateDir::for_stack(&l, None)).unwrap_err();
        assert_eq!(err.code, "BST-2005");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"suite": "2099.01.0"}"#
        );
        let err = ensure(&l, &c, &StateDir::for_stack(&l, None), true, false).unwrap_err();
        assert_eq!(err.code, "BST-2005");
    }

    #[test]
    fn missing_stale_current() {
        let dir = tempfile::tempdir().unwrap();
        let l = loaded(dir.path(), DOC);
        let c = Catalog::load().unwrap();
        assert_eq!(state(&l, &c).unwrap(), LockState::Missing);
        let err = ensure(&l, &c, &StateDir::for_stack(&l, None), false, false).unwrap_err();
        assert_eq!(err.exit, Exit::Compatibility);
        // --update-lock refused when protected
        let err = ensure(&l, &c, &StateDir::for_stack(&l, None), true, true).unwrap_err();
        assert_eq!(err.exit, Exit::Policy);
        let lock = ensure(&l, &c, &StateDir::for_stack(&l, None), true, false).unwrap();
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

    const OLD_COMMIT: &str = "40e21d0fc16af459f0edb4b773d891421b61129a";
    const NEW_COMMIT: &str = "1111111111111111111111111111111111111111";

    fn image(repo: &str, hex: &str) -> String {
        format!("{repo}@sha256:{}", hex.repeat(64))
    }

    fn with_image(reference: &str) -> String {
        DOC.replace(
            "  environments:",
            &format!("  products: {{nexus: {{enabled: true, image: {{reference: \"{reference}\"}}}}}}\n  environments:"),
        )
    }

    /// The real catalog plus suite 2099.01.0: the same products with Nexus from another commit,
    /// upgrading in place from 2026.12.0.
    fn two_suites() -> Catalog {
        let mut c = Catalog::load().unwrap();
        let mut suite = c.suite("2026.12.0").unwrap().clone();
        let mut nexus = c.product_version(&suite, "nexus").unwrap().clone();
        assert_eq!(nexus.commit, OLD_COMMIT);
        nexus.version = "9.0.0".into();
        nexus.commit = NEW_COMMIT.into();
        c.products
            .get_mut("nexus")
            .unwrap()
            .spec
            .versions
            .push(nexus);
        suite.metadata.id = "2099.01.0".into();
        suite.spec.products.insert("nexus".into(), "9.0.0".into());
        suite.spec.upgrade_from = vec!["2026.12.0".into()];
        c.suites.insert("2099.01.0".into(), suite);
        c
    }

    fn lock_with(suite: &str, commit: &str, reference: Option<&str>) -> Lock {
        let mut nexus = json!({"version": "9.0.0", "commit": commit});
        if let Some(r) = reference {
            nexus["image"] = json!(r);
        }
        Lock {
            value: json!({"suite": suite, "products": {"nexus": nexus}}),
        }
    }

    #[test]
    fn a_changed_nexus_commit_needs_a_new_image_digest() {
        let a = image("registry.example.com/nexus", "a");
        let old = lock_with("2026.12.0", OLD_COMMIT, Some(&a));
        let check = |new: &Lock| check_nexus_image_change(Some(&old), new).map_err(|e| e.code);
        assert_eq!(
            check(&lock_with("2099.01.0", NEW_COMMIT, Some(&a))),
            Err("BST-2006".into())
        );
        // another repository or tag for the same bytes is still the old image
        for same in [
            image("mirror.example.com/nexus", "a"),
            image("registry.example.com/nexus:9.0.0", "a"),
        ] {
            let new = lock_with("2099.01.0", NEW_COMMIT, Some(&same));
            assert_eq!(check(&new), Err("BST-2006".into()), "{same}");
        }
        let b = image("registry.example.com/nexus", "b");
        assert!(check(&lock_with("2099.01.0", NEW_COMMIT, Some(&b))).is_ok());
        assert!(check(&lock_with("2099.01.0", OLD_COMMIT, Some(&a))).is_ok());
        assert!(check(&lock_with("2099.01.0", NEW_COMMIT, None)).is_ok());
        // locks without the fields (and no lock at all) stay readable
        assert!(check_nexus_image_change(Some(&lock_on("2026.12.0")), &old).is_ok());
        assert!(check_nexus_image_change(None, &old).is_ok());
    }

    #[test]
    fn recorded_builds_and_deployments_expose_an_old_nexus_image() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path().join(".state"));
        let c = two_suites();
        let a = image("registry.example.com/nexus", "a");
        let l = loaded(dir.path(), &with_image(&a));
        let old = lock_with("2026.12.0", OLD_COMMIT, Some(&a));
        let new = lock_with("2099.01.0", NEW_COMMIT, Some(&a));
        let check = |lock: &Lock| check_nexus_image(&l, &c, lock, &state).map_err(|e| e.code);
        // nothing recorded: nothing can be said
        assert!(check(&new).is_ok());

        // the digest `build nexus --push` recorded for the old commit
        let rec = BuildRecord {
            reference: Some(a.clone()),
            commit: Some(OLD_COMMIT.into()),
            ..Default::default()
        };
        let record = state.write_nexus_build("1.0.0", &rec).unwrap();
        assert_eq!(check(&new), Err("BST-2006".into()));
        assert!(check(&old).is_ok());
        std::fs::remove_file(record).unwrap();

        // the image a deployment of the old suite runs
        for root in [
            state.deployed_dir("demo", "dev"),
            state.baseline_dir("demo", "dev"),
            // environments the stack no longer names
            state.deployed_dir("demo", "renamed"),
            state.baseline_dir("demo", "renamed"),
        ] {
            let t = root.join("local");
            std::fs::create_dir_all(&t).unwrap();
            let env = format!("FERRUM_NEXUS_IMAGE={a}\n");
            std::fs::write(t.join("bastion.env"), &env).unwrap();
            let sum = format!("sha256:{}", crate::util::sha256_hex(env.as_bytes()));
            let manifest = |suite: &str| json!({"suite": suite, "generated": ["bastion.env"], "files": {"bastion.env": sum}});
            let path = t.join(render::MANIFEST_FILE);
            std::fs::write(&path, manifest("2026.12.0").to_string()).unwrap();
            assert_eq!(check(&new), Err("BST-2006".into()));
            assert!(check(&old).is_ok());
            std::fs::write(&path, manifest("2099.01.0").to_string()).unwrap();
            assert!(check(&new).is_ok());
            // a deploy of the new suite cut off before it wrote its manifest: the file with the
            // new image is not what the old suite ran, so the retry may go on
            let previous = json!({"suite": "2026.12.0", "generated": ["bastion.env"],
                "files": {"bastion.env": format!("sha256:{}", "0".repeat(64))}});
            std::fs::write(&path, previous.to_string()).unwrap();
            assert!(check(&new).is_ok());
            std::fs::remove_dir_all(&t).unwrap();
        }

        // without a reference, render uses the recorded build of the pinned version
        let none = lock_with("2099.01.0", NEW_COMMIT, None);
        assert!(check(&none).is_ok());
        state.write_nexus_build("9.0.0", &rec).unwrap();
        assert_eq!(check(&none), Err("BST-2006".into()));
    }

    #[test]
    fn a_suite_upgrade_refuses_the_old_nexus_image_and_keeps_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::new(dir.path().join(".state"));
        let real = Catalog::load().unwrap();
        let a = image("registry.example.com/nexus", "a");
        let l = loaded(dir.path(), &with_image(&a));
        let mut committed = update_lock(&l, &real, &state).unwrap();
        // the committed lock is what an older release wrote for the older suite: same digest,
        // another Nexus commit
        committed.value["products"]["nexus"]["commit"] = json!(NEW_COMMIT);
        write(&l, &committed).unwrap();
        let before = std::fs::read(lock_path(&l)).unwrap();
        for err in [
            update_lock(&l, &real, &state).unwrap_err(),
            ensure(&l, &real, &state, true, false).unwrap_err(),
        ] {
            assert_eq!(
                (err.code.as_str(), err.exit),
                ("BST-2006", Exit::Compatibility)
            );
        }
        assert_eq!(std::fs::read(lock_path(&l)).unwrap(), before);
        // a new digest locks
        let b = image("registry.example.com/nexus", "b");
        let l = loaded(dir.path(), &with_image(&b));
        let lock = update_lock(&l, &real, &state).unwrap();
        assert_eq!(lock.str_at("/products/nexus/image"), Some(b.as_str()));
    }
}
