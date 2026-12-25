//! JSON-schema validation (stack schema embedded at build time; Helm values schemas from
//! vendored charts).

use crate::embedded;
use crate::error::{BastionError, Category, Diagnostic, Result};
use jsonschema::error::ValidationErrorKind;
use jsonschema::{ValidationError, Validator};
use serde_json::Value;
use std::sync::OnceLock;

pub const STACK_SCHEMA_PATH: &str = "schemas/ferrum-stack.v1alpha1.schema.json";

/// Validate `instance` against `schema`, returning one diagnostic per violation with the
/// JSON pointer of the offending value. `code` and `prefix` label the diagnostics.
pub fn validate(
    schema: &Value,
    instance: &Value,
    code: &str,
    prefix: &str,
) -> Result<Vec<Diagnostic>> {
    let validator = jsonschema::validator_for(schema).map_err(|e| {
        BastionError::failure(
            "BST-9020",
            format!("{prefix}: schema does not compile: {e}"),
        )
    })?;
    Ok(violations(&validator, instance, code, prefix))
}

/// [`validate`] against the embedded stack schema, which is parsed and compiled once per process.
pub fn validate_stack_document(
    instance: &Value,
    code: &str,
    prefix: &str,
) -> Result<Vec<Diagnostic>> {
    Ok(violations(stack_validator()?, instance, code, prefix))
}

/// The compiled stack schema. The embedded text never changes within a process, so neither does
/// the validator (or the error, were the schema missing or broken).
fn stack_validator() -> Result<&'static Validator> {
    static VALIDATOR: OnceLock<Result<Validator>> = OnceLock::new();
    VALIDATOR
        .get_or_init(|| {
            jsonschema::validator_for(&stack_schema()?).map_err(|e| {
                BastionError::failure(
                    "BST-9020",
                    format!("{STACK_SCHEMA_PATH}: schema does not compile: {e}"),
                )
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn violations(
    validator: &Validator,
    instance: &Value,
    code: &str,
    prefix: &str,
) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = validator
        .iter_errors(instance)
        .map(|err| {
            let pointer = err.instance_path().as_str().to_string();
            let shown = if pointer.is_empty() {
                "/".to_string()
            } else {
                pointer.clone()
            };
            Diagnostic::error(
                code,
                Category::Validation,
                format!("{prefix}: {}", describe(&err)),
            )
            .path(shown)
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path).then(a.message.cmp(&b.message)));
    out.dedup();
    out
}

/// What the schema expects, without the rejected value: the stack may hold a credential where a
/// reference belongs, and nothing has registered it for redaction yet. The diagnostic's path names
/// the field. Inside a secret reference the names of unknown properties are left out as well
/// (`{my-password}` is a mapping with that name as its key).
fn describe(err: &ValidationError) -> String {
    let in_secret_ref = err.schema_path().as_str().contains("/secretRef/");
    match err.kind() {
        ValidationErrorKind::AdditionalProperties { .. } if in_secret_ref => {
            "Additional properties are not allowed (names not shown)".to_string()
        }
        _ => err.masked().to_string(),
    }
}

/// The embedded stack schema.
pub fn stack_schema() -> Result<Value> {
    let text = embedded::text(STACK_SCHEMA_PATH).ok_or_else(|| {
        BastionError::failure(
            "BST-9021",
            format!("embedded {STACK_SCHEMA_PATH} is missing"),
        )
    })?;
    serde_json::from_str(text)
        .map_err(|e| BastionError::failure("BST-9022", format!("{STACK_SCHEMA_PATH}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reports_all_errors_with_pointers() {
        let schema = stack_schema().unwrap();
        let doc = json!({
            "apiVersion": "bastion.ferrumedge.com/v1alpha1",
            "kind": "FerrumStack",
            "metadata": {"name": "Bad_Name", "organization": "acme"},
            "spec": {"suite": "2026.12.0", "profile": "nope", "environments": [], "extra": 1}
        });
        let d = validate(&schema, &doc, "BST-1001", "schema").unwrap();
        let paths: Vec<_> = d.iter().filter_map(|x| x.path.clone()).collect();
        assert!(paths.contains(&"/metadata/name".to_string()), "{paths:?}");
        assert!(paths.contains(&"/spec/profile".to_string()), "{paths:?}");
        assert!(
            paths.contains(&"/spec/environments".to_string()),
            "{paths:?}"
        );
        assert!(paths.contains(&"/spec".to_string()), "{paths:?}");
        // The shared validator reports exactly the same.
        let shared = validate_stack_document(&doc, "BST-1001", "schema").unwrap();
        assert_eq!(shared, d);
    }

    #[test]
    fn the_stack_schema_is_compiled_once() {
        let a = stack_validator().unwrap();
        let b = stack_validator().unwrap();
        assert!(std::ptr::eq(a, b));
    }

    /// A credential written where a reference belongs is never repeated, at any depth.
    #[test]
    fn messages_never_hold_the_rejected_value() {
        let schema = stack_schema().unwrap();
        let literal = "not-a-reference-0123456789";
        let mut paths = Vec::new();
        for (at, value) in [
            ("secrets", json!({"edgeAdminJwt": literal})),
            ("secrets", json!({"edgeAdminJwt": [literal]})),
            ("secrets", json!({"edgeAdminJwt": {literal: null}})),
            ("secrets", json!({"edgeAdminJwt": {"value": literal}})),
            ("secrets", json!({"edgeAdminJwt": {"env": literal}})),
            ("secrets", json!({"edgeAdminJwt": {"generate": literal}})),
            (
                "secrets",
                json!({"edgeAdminJwt": {"env": "A", "file": literal}}),
            ),
            (
                "secrets",
                json!({"edgeAdminJwt": {"aws": {"secretId": "x", literal: 1}}}),
            ),
            ("secrets", json!(literal)),
            (
                "databases",
                json!({"edge": {"engine": "postgres", "ownership": "referenced", "url": literal}}),
            ),
            (
                "products",
                json!({"edge": {"frontendTls": {"mode": "existing", "keyFile": literal}}}),
            ),
        ] {
            let mut doc = json!({
                "apiVersion": "bastion.ferrumedge.com/v1alpha1",
                "kind": "FerrumStack",
                "metadata": {"name": "shop", "organization": "acme"},
                "spec": {"suite": "2026.12.0", "profile": "gateway", "environments": [
                    {"name": "dev", "targets": [{"name": "local", "type": "compose"}]}
                ]}
            });
            assert_eq!(validate(&schema, &doc, "X", "schema").unwrap(), []);
            doc["spec"][at] = value;
            let d = validate(&schema, &doc, "X", "schema").unwrap();
            assert!(!d.is_empty(), "{doc:#}");
            assert!(!format!("{d:?}").contains(literal), "{d:#?}");
            paths.push(format!("{} {}", d[0].path.clone().unwrap(), d[0].message));
        }
        assert_eq!(
            paths[0],
            r#"/spec/secrets/edgeAdminJwt schema: value is not of type "object""#
        );
    }
}
