//! JSON-schema validation (stack schema embedded at build time; Helm values schemas from
//! vendored charts).

use crate::embedded;
use crate::error::{BastionError, Category, Diagnostic, Result};
use serde_json::Value;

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
    let mut out: Vec<Diagnostic> = validator
        .iter_errors(instance)
        .map(|err| {
            let pointer = err.instance_path().as_str().to_string();
            let shown = if pointer.is_empty() {
                "/".to_string()
            } else {
                pointer.clone()
            };
            Diagnostic::error(code, Category::Validation, format!("{prefix}: {err}")).path(shown)
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path).then(a.message.cmp(&b.message)));
    out.dedup();
    Ok(out)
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
    }
}
