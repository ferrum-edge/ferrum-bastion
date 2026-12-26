//! The embedded catalog: suite releases, products, profiles, providers and third-party
//! dependencies. Every fact here comes from `catalog/**` and `profiles/**`; the CLI never
//! hard-codes versions, image names or digests.

use crate::embedded;
use crate::error::{BastionError, Result};
use crate::util::parse_yaml;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
pub struct SuiteRelease {
    pub metadata: SuiteMeta,
    pub spec: SuiteSpec,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SuiteMeta {
    pub id: String,
    #[serde(default)]
    pub channel: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuiteSpec {
    pub products: BTreeMap<String, String>,
    /// Suites a stack can move from to this one in place (ADR-0012). Empty: no in-place path.
    #[serde(default)]
    pub upgrade_from: Vec<String>,
    /// The third-party images this suite pins. Absent only in the suites published before pins
    /// belonged to a suite: they use the list in `catalog/dependencies.yaml` (ADR-0012).
    #[serde(default)]
    pub dependencies: Option<SuiteDependencies>,
    #[serde(default)]
    pub support_status: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SuiteDependencies {
    pub images: Vec<DependencyImage>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Product {
    pub metadata: ProductMeta,
    pub spec: ProductSpec,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProductMeta {
    pub id: String,
    pub name: String,
    pub repository: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductSpec {
    pub role: String,
    #[serde(default)]
    pub deployable: bool,
    #[serde(default)]
    pub versions: Vec<ProductVersion>,
    #[serde(default)]
    pub runtime: Value,
    #[serde(default)]
    pub depends_on: Vec<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductVersion {
    pub version: String,
    pub tag: String,
    pub commit: String,
    #[serde(default)]
    pub contracts: Option<String>,
    #[serde(default)]
    pub build_identity: Option<String>,
    #[serde(default)]
    pub images: Vec<ProductImage>,
    #[serde(default)]
    pub binaries: Vec<ProductBinary>,
    #[serde(default)]
    pub binary_release_url: Option<String>,
    #[serde(default)]
    pub charts: Vec<ProductChart>,
    #[serde(default)]
    pub build: Option<ProductBuild>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProductImage {
    pub variant: String,
    pub repositories: Vec<String>,
    pub tag: String,
    pub digest: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProductBinary {
    pub os: String,
    pub arch: String,
    pub asset: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductChart {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub vendored_path: Option<String>,
    #[serde(default)]
    pub source: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProductBuild {
    pub context: String,
    pub dockerfile: String,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub script: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Profile {
    pub metadata: ProfileMeta,
    pub spec: ProfileSpec,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProfileMeta {
    pub id: String,
    pub title: String,
    pub status: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSpec {
    pub summary: String,
    pub supported_targets: Vec<String>,
    #[serde(default)]
    pub products: Vec<String>,
    #[serde(default)]
    pub limitations: Vec<String>,
    /// Recorded qualification evidence (ADR-0009).
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub defaults: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProviderEntry {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub status: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub blueprints: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvidersSpec {
    pub targets: Vec<ProviderEntry>,
    pub infrastructure: Vec<ProviderEntry>,
    #[serde(default)]
    pub local_clusters: Vec<ProviderEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DependencyImage {
    pub id: String,
    pub reference: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DependencyTool {
    pub id: String,
    pub minimum: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DependenciesSpec {
    pub images: Vec<DependencyImage>,
    pub tools: Vec<DependencyTool>,
}

/// The whole embedded catalog.
#[derive(Debug, Clone)]
pub struct Catalog {
    pub suites: BTreeMap<String, SuiteRelease>,
    pub products: BTreeMap<String, Product>,
    pub profiles: BTreeMap<String, Profile>,
    pub providers: ProvidersSpec,
    pub dependencies: DependenciesSpec,
}

fn parse<T: for<'de> Deserialize<'de>>(path: &str) -> Result<T> {
    let text = embedded::text(path).ok_or_else(|| {
        BastionError::failure(
            "BST-9010",
            format!("embedded catalog file {path} is missing"),
        )
    })?;
    let value = parse_yaml(text, path)?;
    serde_json::from_value(value)
        .map_err(|e| BastionError::failure("BST-9011", format!("catalog file {path}: {e}")))
}

/// The suites published before a suite listed its third-party images itself (ADR-0012). They use
/// `catalog/dependencies.yaml`; never add a suite here.
const SHARED_IMAGE_SUITES: [&str; 2] = ["2026.12.0", "2026.12.1"];

fn check_images_pinned(s: &SuiteRelease) -> Result<()> {
    let id = s.metadata.id.as_str();
    if s.spec.dependencies.is_some() || SHARED_IMAGE_SUITES.contains(&id) {
        return Ok(());
    }
    Err(BastionError::failure(
        "BST-9011",
        format!("catalog/releases/{id}.yaml has no spec.dependencies.images"),
    ))
}

#[derive(Deserialize)]
struct Wrap<T> {
    spec: T,
}

impl Catalog {
    /// Load the catalog embedded in this binary.
    pub fn load() -> Result<Catalog> {
        let mut suites = BTreeMap::new();
        for f in embedded::under("catalog/releases") {
            if f.path.ends_with(".yaml") {
                let s: SuiteRelease = parse(f.path)?;
                check_images_pinned(&s)?;
                suites.insert(s.metadata.id.clone(), s);
            }
        }
        let mut products = BTreeMap::new();
        for f in embedded::under("catalog/products") {
            if f.path.ends_with(".yaml") {
                let p: Product = parse(f.path)?;
                products.insert(p.metadata.id.clone(), p);
            }
        }
        let mut profiles = BTreeMap::new();
        for f in embedded::under("profiles") {
            if f.path.ends_with("/profile.yaml") {
                let p: Profile = parse(f.path)?;
                profiles.insert(p.metadata.id.clone(), p);
            }
        }
        let providers: Wrap<ProvidersSpec> = parse("catalog/providers.yaml")?;
        let dependencies: Wrap<DependenciesSpec> = parse("catalog/dependencies.yaml")?;
        Ok(Catalog {
            suites,
            products,
            profiles,
            providers: providers.spec,
            dependencies: dependencies.spec,
        })
    }

    pub fn suite(&self, id: &str) -> Option<&SuiteRelease> {
        self.suites.get(id)
    }

    /// The current suite release: the newest `stable`, `supported` one (ADR-0012). New stacks
    /// start on it; `ferrum-bastion lock` names it when a stack is on an older suite.
    pub fn current_suite(&self) -> Option<&SuiteRelease> {
        self.suites
            .values()
            .filter(|s| {
                s.metadata.channel.as_deref() == Some("stable")
                    && s.spec.support_status.as_deref() == Some("supported")
            })
            .max_by_key(|s| suite_order(&s.metadata.id))
    }

    /// The catalog entry of `product` at the version the suite pins.
    pub fn product_version(&self, suite: &SuiteRelease, product: &str) -> Option<&ProductVersion> {
        let version = suite.spec.products.get(product)?;
        self.products
            .get(product)?
            .spec
            .versions
            .iter()
            .find(|v| &v.version == version)
    }

    pub fn target_status(&self, id: &str) -> Option<&ProviderEntry> {
        self.providers.targets.iter().find(|t| t.id == id)
    }

    pub fn infra_status(&self, id: &str) -> Option<&ProviderEntry> {
        self.providers.infrastructure.iter().find(|t| t.id == id)
    }

    /// The third-party images `suite` pins: its own list, else the one in
    /// `catalog/dependencies.yaml` (ADR-0012; `load` refuses other suites without a list).
    pub fn suite_images<'a>(&'a self, suite: &'a SuiteRelease) -> &'a [DependencyImage] {
        match &suite.spec.dependencies {
            Some(own) => &own.images,
            None => &self.dependencies.images,
        }
    }

    pub fn dependency_image<'a>(&'a self, suite: &'a SuiteRelease, id: &str) -> Option<&'a str> {
        self.suite_images(suite)
            .iter()
            .find(|i| i.id == id)
            .map(|i| i.reference.as_str())
    }

    pub fn tool_minimum(&self, id: &str) -> Option<&str> {
        self.dependencies
            .tools
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.minimum.as_str())
    }

    /// Database engines a product supports according to its catalog entry.
    pub fn database_engines(&self, product: &str) -> Vec<String> {
        let Some(p) = self.products.get(product) else {
            return Vec::new();
        };
        let mut engines: Vec<String> = Vec::new();
        if let Some(list) = p.spec.runtime.get("databases").and_then(Value::as_array) {
            engines.extend(
                list.iter()
                    .filter_map(|d| d.get("engine").and_then(Value::as_str))
                    .map(str::to_string),
            );
        }
        for dep in &p.spec.depends_on {
            if dep.get("kind").and_then(Value::as_str) == Some("database")
                && let Some(list) = dep.get("engines").and_then(Value::as_array)
            {
                engines.extend(list.iter().filter_map(Value::as_str).map(str::to_string));
            }
        }
        engines.sort();
        engines.dedup();
        engines
    }

    /// Resource sizing of a product (`small`/`medium`/`large`/`default`) as Kubernetes
    /// `resources` (requests/limits).
    pub fn sizing(&self, product: &str, size: &str) -> Option<Value> {
        let s = self
            .products
            .get(product)?
            .spec
            .runtime
            .get("sizing")?
            .get(size)?;
        let get = |k: &str| s.get(k).and_then(Value::as_str).map(str::to_string);
        Some(serde_json::json!({
            "requests": {"cpu": get("cpuRequest")?, "memory": get("memoryRequest")?},
            "limits": {"cpu": get("cpuLimit")?, "memory": get("memoryLimit")?},
        }))
    }
}

/// Sort key of a suite id `YYYY.MM.N`, compared numerically (so `2026.12.10` follows
/// `2026.12.9`). Ids that do not parse sort first.
pub fn suite_order(id: &str) -> (u32, u32, u32) {
    let mut parts = id.split('.').map(|p| p.parse::<u32>().ok());
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(y)), Some(Some(m)), Some(Some(n)), None) => (y, m, n),
        _ => (0, 0, 0),
    }
}

/// An image reference split into repository and digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub repository: String,
    pub tag: Option<String>,
    pub digest: String,
}

impl ImageRef {
    /// Parse `repo[:tag]@sha256:<hex>`.
    pub fn parse(reference: &str) -> Option<ImageRef> {
        let (name, digest) = reference.split_once('@')?;
        if !digest.starts_with("sha256:") || digest.len() != 71 {
            return None;
        }
        let last_slash = name.rfind('/').map(|i| i + 1).unwrap_or(0);
        let (repository, tag) = match name[last_slash..].rfind(':') {
            Some(i) => (
                name[..last_slash + i].to_string(),
                Some(name[last_slash + i + 1..].to_string()),
            ),
            None => (name.to_string(), None),
        };
        Some(ImageRef {
            repository,
            tag,
            digest: digest.to_string(),
        })
    }

    /// `repo@sha256:...` (tag dropped: the digest is authoritative).
    pub fn pinned(&self) -> String {
        format!("{}@{}", self.repository, self.digest)
    }

    /// Rewrite the registry host for an air-gapped mirror, keeping path and digest.
    pub fn mirrored(&self, mirror: Option<&str>) -> ImageRef {
        let Some(m) = mirror
            .map(|m| m.trim_end_matches('/'))
            .filter(|m| !m.is_empty())
        else {
            return self.clone();
        };
        let path = match self.repository.split_once('/') {
            Some((host, rest))
                if host.contains('.') || host.contains(':') || host == "localhost" =>
            {
                rest.to_string()
            }
            _ => self.repository.clone(),
        };
        ImageRef {
            repository: format!("{m}/{path}"),
            ..self.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_loads() {
        let c = Catalog::load().unwrap();
        let suite = c.suite("2026.12.0").unwrap();
        let edge = c.product_version(suite, "edge").unwrap();
        assert_eq!(edge.version, "1.0.1");
        assert!(edge.images.iter().any(|i| i.variant == "default"));
        assert!(c.profiles.contains_key("local"));
        assert_eq!(c.target_status("compose").unwrap().status, "partial");
        assert!(c.dependency_image(suite, "postgres").is_some());
        assert!(c.database_engines("edge").contains(&"postgres".to_string()));
        assert!(c.database_engines("nexus").contains(&"sqlite".to_string()));
        assert!(c.sizing("edge", "small").is_some());
    }

    /// The embedded catalog has a current suite, whichever it is: every other stable, supported
    /// suite is older, and its products resolve.
    #[test]
    fn the_embedded_catalog_has_a_current_suite() {
        let c = Catalog::load().unwrap();
        let current = c.current_suite().unwrap();
        assert_eq!(current.metadata.channel.as_deref(), Some("stable"));
        assert_eq!(current.spec.support_status.as_deref(), Some("supported"));
        for s in c.suites.values() {
            assert!(
                s.metadata.id == current.metadata.id
                    || s.metadata.channel.as_deref() != Some("stable")
                    || s.spec.support_status.as_deref() != Some("supported")
                    || suite_order(&s.metadata.id) < suite_order(&current.metadata.id),
                "{} is newer than the current suite",
                s.metadata.id
            );
        }
        for id in current.spec.products.keys() {
            assert!(c.product_version(current, id).is_some(), "{id}");
        }
    }

    #[test]
    fn suites_order_numerically() {
        assert!(suite_order("2026.12.10") > suite_order("2026.12.9"));
        assert!(suite_order("2027.01.0") > suite_order("2026.12.10"));
        assert_eq!(suite_order("2026.12"), (0, 0, 0));
        assert_eq!(suite_order("2026.12.x"), (0, 0, 0));
    }

    fn suite(id: &str, channel: &str, status: &str) -> SuiteRelease {
        SuiteRelease {
            metadata: SuiteMeta {
                id: id.into(),
                channel: Some(channel.into()),
            },
            spec: SuiteSpec {
                products: BTreeMap::new(),
                upgrade_from: vec![],
                dependencies: None,
                support_status: Some(status.into()),
                notes: vec![],
            },
        }
    }

    #[test]
    fn only_the_first_suites_may_leave_their_images_to_the_shared_list() {
        assert!(check_images_pinned(&suite("2026.12.1", "stable", "supported")).is_ok());
        let mut s = suite("2026.12.2", "candidate", "supported");
        let err = check_images_pinned(&s).unwrap_err().to_string();
        assert!(
            err.contains("2026.12.2.yaml has no spec.dependencies"),
            "{err}"
        );
        s.spec.dependencies = Some(SuiteDependencies { images: vec![] });
        assert!(check_images_pinned(&s).is_ok());
    }

    #[test]
    fn current_suite_is_the_newest_stable_supported_one() {
        let mut c = Catalog::load().unwrap();
        c.suites.clear(); // only the suites below, whatever the catalog ships
        for s in [
            suite("2026.12.0", "stable", "supported"),
            suite("2026.12.9", "stable", "supported"),
            suite("2026.12.10", "stable", "supported"),
            suite("2027.01.0", "candidate", "supported"),
            suite("2027.02.0", "stable", "end-of-support"),
        ] {
            c.suites.insert(s.metadata.id.clone(), s);
        }
        assert_eq!(c.current_suite().unwrap().metadata.id, "2026.12.10");
    }

    #[test]
    fn image_refs_parse() {
        let r = ImageRef::parse(
            "docker.io/library/postgres:16.16-alpine@sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93",
        )
        .unwrap();
        assert_eq!(r.repository, "docker.io/library/postgres");
        assert_eq!(r.tag.as_deref(), Some("16.16-alpine"));
        assert_eq!(
            r.mirrored(Some("registry.corp:5000")).repository,
            "registry.corp:5000/library/postgres"
        );
        assert!(ImageRef::parse("postgres:16").is_none());
        let p = ImageRef::parse("localhost:5000/x@sha256:0000000000000000000000000000000000000000000000000000000000000000").unwrap();
        assert_eq!(p.repository, "localhost:5000/x");
        assert_eq!(p.tag, None);
    }
}
