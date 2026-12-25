//! Loading a stack file: YAML parsing, schema validation, ADR-0003 precedence merging and
//! re-validation of the effective (merged) specification.

use crate::catalog::Catalog;
use crate::error::{BastionError, Category, Diagnostic, Exit, Result};
use crate::model::{Effective, Environment, Stack};
use crate::schema;
use crate::util::{canonical_json, deep_merge, parse_yaml, sha256_hex};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A parsed and schema-valid stack file.
#[derive(Debug, Clone)]
pub struct LoadedStack {
    /// Absolute path of the stack file.
    pub path: PathBuf,
    /// Directory containing the stack file (relative paths in the spec resolve here).
    pub dir: PathBuf,
    /// The document as parsed (YAML -> JSON value).
    pub raw: Value,
    pub stack: Stack,
}

impl LoadedStack {
    pub fn name(&self) -> &str {
        &self.stack.metadata.name
    }

    /// sha256 of the normalized (sorted-key, comment-free) stack document.
    pub fn spec_digest(&self) -> String {
        sha256_hex(canonical_json(&self.raw).as_bytes())
    }

    pub fn environment(&self, name: &str) -> Result<&Environment> {
        self.stack
            .spec
            .environments
            .iter()
            .find(|e| e.name == name)
            .ok_or_else(|| {
                let known: Vec<&str> = self
                    .stack
                    .spec
                    .environments
                    .iter()
                    .map(|e| e.name.as_str())
                    .collect();
                BastionError::usage(
                    "BST-1010",
                    format!(
                        "environment '{name}' is not defined in {}",
                        self.path.display()
                    ),
                )
                .with_hint(format!("defined environments: {}", known.join(", ")))
            })
    }

    /// Resolve a path from the spec relative to the stack file's directory.
    pub fn resolve(&self, rel: &str) -> PathBuf {
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            crate::util::normalize_path(&self.dir.join(p))
        }
    }
}

/// Read, parse and schema-validate a stack file.
pub fn load(path: &Path) -> Result<LoadedStack> {
    let abs = crate::util::absolute(path);
    let text = std::fs::read_to_string(&abs).map_err(|e| {
        let exit = if e.kind() == std::io::ErrorKind::NotFound {
            Exit::Usage
        } else {
            Exit::Failure
        };
        BastionError::new(
            exit,
            "BST-1004",
            format!("cannot read stack file {}: {e}", abs.display()),
        )
        .with_hint("pass --stack <path> or run `ferrum-bastion init` to create one")
    })?;
    parse_document(&text, &abs)
}

/// Parse and validate stack text (exposed for tests).
pub fn parse_document(text: &str, abs: &Path) -> Result<LoadedStack> {
    let raw = parse_yaml(text, &abs.display().to_string())?;
    let diags = schema::validate_stack_document(&raw, "BST-1001", "schema")?;
    if !diags.is_empty() {
        return Err(BastionError::from_diagnostics(
            format!(
                "{} does not match the FerrumStack v1alpha1 schema",
                abs.display()
            ),
            diags,
        ));
    }
    let stack: Stack = serde_json::from_value(raw.clone())
        .map_err(|e| BastionError::usage("BST-1001", format!("{}: {e}", abs.display())))?;
    let dir = abs
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(LoadedStack {
        path: abs.to_path_buf(),
        dir,
        raw,
        stack,
    })
}

/// Built-in defaults (lowest precedence). Values mirror upstream defaults only
/// (Edge `FERRUM_NAMESPACE=ferrum`, `FERRUM_LOG_LEVEL=warn`, file mode); everything else
/// comes from the profile or the stack file.
pub fn builtin_defaults() -> Value {
    json!({
        "products": {
            "edge": {"enabled": true, "variant": "default", "mode": "file", "namespace": "ferrum",
                     "logLevel": "warn", "replicas": 1, "size": "small"},
            "foundry": {"enabled": false},
            "nexus": {"enabled": false},
            "gitforgeops": {"enabled": false}
        }
    })
}

/// Sections of the spec that participate in precedence merging.
const MERGED_SECTIONS: &[&str] = &[
    "products",
    "databases",
    "secrets",
    "observability",
    "backup",
];

/// JSON pointers (relative to the spec) whose values are replaced as a unit rather than
/// merged: a secret reference has exactly one source, so merging two references would
/// produce an invalid object (see render-contract "CLI interpretation notes").
pub fn is_atomic(pointer: &str) -> bool {
    let parts: Vec<&str> = pointer.split('/').skip(1).collect();
    match parts.as_slice() {
        ["secrets", _] => true,
        ["databases", _, "url"] => true,
        ["products", "edge", tls, "keyFile"] if *tls == "frontendTls" || *tls == "grpcTls" => true,
        ["products", "edge", "admin", "tls", "keyFile"] => true,
        _ => false,
    }
}

fn spec_sections(v: &Value) -> Value {
    let mut out = Map::new();
    for s in MERGED_SECTIONS {
        if let Some(x) = v.get(*s) {
            out.insert((*s).to_string(), x.clone());
        }
    }
    Value::Object(out)
}

/// The `inherits` chain of an environment, root first, ending with the environment itself.
pub fn inheritance_chain<'a>(loaded: &'a LoadedStack, env: &str) -> Result<Vec<&'a Environment>> {
    let mut chain: Vec<&Environment> = Vec::new();
    let mut current = loaded.environment(env)?;
    loop {
        if chain.iter().any(|e| e.name == current.name) {
            let names: Vec<&str> = chain.iter().map(|e| e.name.as_str()).collect();
            return Err(BastionError::usage(
                "BST-1011",
                format!(
                    "environment inheritance cycle: {} -> {}",
                    names.join(" -> "),
                    current.name
                ),
            ));
        }
        chain.push(current);
        match &current.inherits {
            None => break,
            Some(parent) => {
                current = loaded.environment(parent).map_err(|_| {
                    BastionError::usage(
                        "BST-1011",
                        format!(
                            "environment '{}' inherits unknown environment '{parent}'",
                            current.name
                        ),
                    )
                })?;
            }
        }
    }
    chain.reverse();
    Ok(chain)
}

/// Compute the merged spec sections for one environment (before re-validation).
pub fn merged_sections(loaded: &LoadedStack, catalog: &Catalog, env: &str) -> Result<Value> {
    let mut merged = builtin_defaults();
    let profile_id = &loaded.stack.spec.profile;
    if let Some(profile) = catalog.profiles.get(profile_id) {
        deep_merge(
            &mut merged,
            &spec_sections(&profile.spec.defaults),
            "",
            &is_atomic,
        );
    }
    let spec = loaded.raw.get("spec").cloned().unwrap_or(Value::Null);
    deep_merge(&mut merged, &spec_sections(&spec), "", &is_atomic);
    for e in inheritance_chain(loaded, env)? {
        if let Some(o) = &e.overrides {
            deep_merge(&mut merged, &spec_sections(o), "", &is_atomic);
        }
    }
    Ok(merged)
}

/// The effective configurations of one loaded stack, each merged and validated at most once and
/// only when first asked for.
pub struct Effectives<'a> {
    loaded: &'a LoadedStack,
    catalog: &'a Catalog,
    built: BTreeMap<String, Result<Effective>>,
}

impl<'a> Effectives<'a> {
    pub fn new(loaded: &'a LoadedStack, catalog: &'a Catalog) -> Self {
        Effectives {
            loaded,
            catalog,
            built: BTreeMap::new(),
        }
    }

    /// [`effective`] of `env`.
    pub fn get(&mut self, env: &str) -> &Result<Effective> {
        self.built
            .entry(env.to_string())
            .or_insert_with(|| effective(self.loaded, self.catalog, env))
    }

    /// [`effective`] of `env`, given away.
    pub fn take(&mut self, env: &str) -> Result<Effective> {
        self.built
            .remove(env)
            .unwrap_or_else(|| effective(self.loaded, self.catalog, env))
    }

    /// The environments merged so far.
    pub fn built(&self) -> Vec<&str> {
        self.built.keys().map(String::as_str).collect()
    }
}

#[cfg(test)]
thread_local! {
    /// The environments [`effective`] merged on this thread.
    pub static MERGES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Build and re-validate the effective configuration of one environment.
pub fn effective(loaded: &LoadedStack, catalog: &Catalog, env_name: &str) -> Result<Effective> {
    #[cfg(test)]
    MERGES.with_borrow_mut(|m| m.push(env_name.to_string()));
    loaded.environment(env_name)?;
    let merged = merged_sections(loaded, catalog, env_name)?;

    let mut env_doc = loaded
        .raw
        .pointer("/spec/environments")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|e| e.get("name").and_then(Value::as_str) == Some(env_name))
        })
        .cloned()
        .ok_or_else(|| {
            BastionError::failure("BST-9030", format!("environment {env_name} vanished"))
        })?;
    if let Some(o) = env_doc.as_object_mut() {
        o.remove("overrides");
        o.remove("inherits");
    }
    let mut spec = Map::new();
    spec.insert(
        "suite".into(),
        Value::String(loaded.stack.spec.suite.clone()),
    );
    spec.insert(
        "profile".into(),
        Value::String(loaded.stack.spec.profile.clone()),
    );
    if let Some(m) = merged.as_object() {
        for (k, v) in m {
            spec.insert(k.clone(), v.clone());
        }
    }
    spec.insert("environments".into(), Value::Array(vec![env_doc]));
    let document = json!({
        "apiVersion": loaded.raw.get("apiVersion").cloned().unwrap_or(Value::Null),
        "kind": loaded.raw.get("kind").cloned().unwrap_or(Value::Null),
        "metadata": loaded.raw.get("metadata").cloned().unwrap_or(Value::Null),
        "spec": Value::Object(spec),
    });

    let diags: Vec<Diagnostic> =
        schema::validate_stack_document(&document, "BST-1002", "effective spec")?
            .into_iter()
            .map(|d| {
                d.env(env_name).hint(
            "the merge of profile defaults, the stack spec and environment overrides is invalid; \
                 fix the override that introduces this value",
        )
            })
            .collect();
    if !diags.is_empty() {
        return Err(BastionError::from_diagnostics(
            format!("effective specification of environment '{env_name}' is invalid"),
            diags,
        ));
    }
    effective_from_document(document).map_err(|e| BastionError {
        message: format!("effective spec of '{env_name}': {}", e.message),
        ..e
    })
}

/// The effective configuration an [`Effective::document`] holds (one environment).
pub fn effective_from_document(document: Value) -> Result<Effective> {
    let typed: Stack = serde_json::from_value(document.clone())
        .map_err(|e| BastionError::usage("BST-1002", e.to_string()))?;
    let spec = typed.spec;
    let env =
        spec.environments.into_iter().next().ok_or_else(|| {
            BastionError::failure("BST-9031", "effective spec lost its environment")
        })?;
    Ok(Effective {
        metadata: typed.metadata,
        suite: spec.suite,
        profile: spec.profile,
        products: spec.products,
        databases: spec.databases,
        secrets: spec.secrets,
        observability: spec.observability,
        backup: spec.backup,
        env,
        document,
    })
}

/// Diagnostics for structural environment issues that are not schema violations
/// (duplicate names, unknown inherits).
pub fn structural_diagnostics(loaded: &LoadedStack) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let envs = &loaded.stack.spec.environments;
    for (i, e) in envs.iter().enumerate() {
        if envs.iter().take(i).any(|x| x.name == e.name) {
            out.push(
                Diagnostic::error(
                    "BST-1012",
                    Category::Validation,
                    format!("environment '{}' is defined more than once", e.name),
                )
                .path(format!("/spec/environments/{i}/name")),
            );
        }
        for (j, t) in e.targets.iter().enumerate() {
            if e.targets.iter().take(j).any(|x| x.name == t.name) {
                out.push(
                    Diagnostic::error(
                        "BST-1012",
                        Category::Validation,
                        format!("target '{}' is defined more than once", t.name),
                    )
                    .env(&e.name)
                    .path(format!("/spec/environments/{i}/targets/{j}/name")),
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(extra_env: &str) -> String {
        format!(
            r#"
apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata: {{name: demo, organization: acme}}
spec:
  suite: "2026.12.0"
  profile: gateway
  products:
    edge: {{replicas: 3, logLevel: info}}
  secrets:
    edgeAdminJwt: {{env: EDGE_JWT}}
  environments:
    - name: base
      overrides:
        products: {{edge: {{logLevel: debug, env: {{FERRUM_A: "1"}}}}}}
        secrets: {{edgeMetricsBearer: {{env: METRICS}}}}
      targets: [{{name: local, type: compose}}]
    - name: prod
      inherits: base
      protected: true
      overrides:
        products: {{edge: {{replicas: 5, env: {{FERRUM_B: "2"}}}}}}
      targets: [{{name: local, type: compose}}]
{extra_env}
"#
        )
    }

    fn loaded(text: &str) -> LoadedStack {
        parse_document(text, Path::new("/tmp/stack/ferrum-stack.yaml")).unwrap()
    }

    #[test]
    fn precedence_profile_spec_inherits_env() {
        let c = Catalog::load().unwrap();
        let l = loaded(&doc(""));
        let e = effective(&l, &c, "prod").unwrap();
        let edge = &e.products.edge;
        // env override wins over stack spec (3) and profile default (2)
        assert_eq!(edge.replicas, Some(5));
        // inherited override wins over stack spec (info)
        assert_eq!(edge.log_level.as_deref(), Some("debug"));
        // maps merge across the chain
        assert_eq!(edge.env.get("FERRUM_A").map(String::as_str), Some("1"));
        assert_eq!(edge.env.get("FERRUM_B").map(String::as_str), Some("2"));
        // profile default (gateway: file mode, size small) survives
        assert_eq!(edge.mode, Some(crate::model::EdgeMode::File));
        // builtin default namespace
        assert_eq!(edge.namespace.as_deref(), Some("ferrum"));
        // secret refs replace atomically: profile generate -> stack env
        assert_eq!(
            e.secrets.get("edgeAdminJwt"),
            Some(&crate::model::SecretRef::Env("EDGE_JWT".into()))
        );
        assert_eq!(
            e.secrets.get("edgeMetricsBearer"),
            Some(&crate::model::SecretRef::Env("METRICS".into()))
        );
        let base = effective(&l, &c, "base").unwrap();
        assert_eq!(base.products.edge.replicas, Some(3));
    }

    #[test]
    fn override_producing_invalid_spec_is_rejected() {
        let c = Catalog::load().unwrap();
        let text = doc(r#"    - name: broken
      overrides:
        products: {edge: {replicas: 0}}
      targets: [{name: local, type: compose}]"#);
        let l = loaded(&text);
        let err = effective(&l, &c, "broken").unwrap_err();
        assert_eq!(err.exit, Exit::Usage);
        assert!(
            err.diagnostics.iter().any(|d| d.code == "BST-1002"
                && d.path.as_deref() == Some("/spec/products/edge/replicas"))
        );
    }

    #[test]
    fn inheritance_cycle_detected() {
        let c = Catalog::load().unwrap();
        let text = r#"
apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata: {name: demo, organization: acme}
spec:
  suite: "2026.12.0"
  profile: gateway
  environments:
    - {name: a, inherits: b, targets: [{name: t, type: compose}]}
    - {name: b, inherits: a, targets: [{name: t, type: compose}]}
"#;
        let l = loaded(text);
        let err = effective(&l, &c, "a").unwrap_err();
        assert_eq!(err.code, "BST-1011");
    }

    #[test]
    fn schema_errors_have_pointers() {
        let text = r#"
apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata: {name: demo, organization: acme}
spec:
  suite: "2026.12"
  profile: gateway
  environments:
    - {name: a, targets: [{name: t, type: swarm}]}
"#;
        let err = parse_document(text, Path::new("/tmp/x.yaml")).unwrap_err();
        assert_eq!(err.exit, Exit::Usage);
        let paths: Vec<_> = err
            .diagnostics
            .iter()
            .filter_map(|d| d.path.clone())
            .collect();
        assert!(paths.contains(&"/spec/suite".to_string()));
        assert!(paths.contains(&"/spec/environments/0/targets/0/type".to_string()));
    }

    #[test]
    fn atomic_pointers() {
        assert!(is_atomic("/secrets/edgeAdminJwt"));
        assert!(is_atomic("/databases/edge/url"));
        assert!(is_atomic("/products/edge/admin/tls/keyFile"));
        assert!(!is_atomic("/products/edge"));
        assert!(!is_atomic("/secrets"));
    }
}
