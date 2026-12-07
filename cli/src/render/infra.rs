//! Infrastructure (render contract section 5): blueprint + modules copy,
//! `bastion.auto.tfvars.json` and `backend.tf`.
//!
//! Blueprints reference their modules as `../../modules/<provider>/...`, so the render keeps
//! the repository layout: `infrastructure/blueprints/<blueprint>/` (working directory) next
//! to `infrastructure/modules/`.

use super::{Context, RenderedFile, cloud_labels, copy_bundle};
use crate::embedded;
use crate::error::{BastionError, Diagnostic, Result};
use crate::model::{Infrastructure, Target};
use crate::util::pretty_json;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const TFVARS: &str = "bastion.auto.tfvars.json";
pub const PLAN_FILE: &str = "bastion.tfplan";

/// Variables every blueprint accepts (contract section 5); stack `variables` may not set them.
pub const COMMON_VARIABLES: &[&str] = &[
    "stack_name",
    "environment",
    "region",
    "labels",
    "ferrum_edge_image",
    "ferrum_edge_version",
    "ferrum_edge_binary_sha256",
    "enable_http3",
];

/// Working directory of a target's infrastructure, relative to the target render directory.
pub fn workdir(infra: &Infrastructure) -> Option<String> {
    infra
        .blueprint
        .as_ref()
        .map(|b| format!("infrastructure/blueprints/{b}"))
}

pub fn common_variables(ctx: &Context, t: &Target) -> Result<Map<String, Value>> {
    let eff = ctx.eff;
    let mut m = Map::new();
    m.insert("stack_name".into(), json!(eff.stack()));
    m.insert("environment".into(), json!(eff.env.name));
    if let Some(r) = &t.region {
        m.insert("region".into(), json!(r));
    }
    m.insert("labels".into(), json!(cloud_labels(eff)));
    m.insert(
        "ferrum_edge_image".into(),
        json!(ctx.edge_image()?.pinned()),
    );
    m.insert(
        "ferrum_edge_version".into(),
        json!(ctx.product_version("edge").unwrap_or_default()),
    );
    let mut sums = BTreeMap::new();
    if let Some(bins) = ctx
        .lock
        .product("edge")
        .and_then(|e| e.get("binaries"))
        .and_then(Value::as_object)
    {
        for arch in ["x86_64", "aarch64"] {
            if let Some(s) = bins
                .get(&format!("linux-{arch}"))
                .and_then(|b| b.get("sha256"))
                .and_then(Value::as_str)
            {
                sums.insert(arch.to_string(), s.to_string());
            }
        }
    }
    m.insert("ferrum_edge_binary_sha256".into(), json!(sums));
    m.insert("enable_http3".into(), json!(eff.products.edge.http3()));
    Ok(m)
}

fn hcl_value(v: &Value) -> String {
    match v {
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(hcl_value).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(o) => format!(
            "{{ {} }}",
            o.iter()
                .map(|(k, v)| format!(
                    "{} = {}",
                    serde_json::to_string(k).unwrap_or_default(),
                    hcl_value(v)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string(),
    }
}

/// `backend.tf` for a declared backend.
pub fn backend_tf(kind: &str, config: &BTreeMap<String, Value>) -> String {
    let mut s = format!("terraform {{\n  backend \"{kind}\" {{\n");
    let width = config.keys().map(String::len).max().unwrap_or(0);
    for (k, v) in config {
        s.push_str(&format!("    {k:<width$} = {}\n", hcl_value(v)));
    }
    s.push_str("  }\n}\n");
    s
}

pub fn render(
    ctx: &Context,
    t: &Target,
    infra: &Infrastructure,
) -> Result<(Vec<RenderedFile>, Vec<Diagnostic>, String)> {
    let bp = infra.blueprint.clone().ok_or_else(|| {
        BastionError::usage(
            "BST-3090",
            format!(
                "target {}: managed infrastructure needs a blueprint",
                t.name
            ),
        )
    })?;
    let src = format!("terraform/blueprints/{bp}");
    if !embedded::has_dir(&src) {
        return Err(BastionError::missing(
            "BST-4110",
            format!(
                "blueprint {bp} is not embedded in this build of ferrum-bastion (terraform/blueprints/{bp})"
            ),
        ));
    }
    let wd = format!("infrastructure/blueprints/{bp}");
    let mut files = copy_bundle(&src, &wd, &[TFVARS, "backend.tf"]);
    files.extend(copy_bundle(
        "terraform/modules",
        "infrastructure/modules",
        &[],
    ));
    let mut vars = common_variables(ctx, t)?;
    if let Some(Value::Object(extra)) = &infra.variables {
        for (k, v) in extra {
            if !COMMON_VARIABLES.contains(&k.as_str()) {
                vars.insert(k.clone(), v.clone());
            }
        }
    }
    files.push(RenderedFile::generated(
        format!("{wd}/{TFVARS}"),
        pretty_json(&Value::Object(vars)),
    ));
    if let Some(b) = &infra.backend {
        let mut text = ctx.header(&t.name);
        text.push_str(&backend_tf(&b.kind, &b.config));
        files.push(RenderedFile::generated(format!("{wd}/backend.tf"), text));
    }
    let tool = infra.tool();
    let section = format!(
        "\n## Infrastructure ({provider}, blueprint `{bp}`)\n\nWorking directory `{wd}` (modules in `infrastructure/modules`). `{TFVARS}` holds the\ncommon variables plus `infrastructure.variables` verbatim{backend}. Every resource is tagged\n`managed-by = ferrum-bastion`, `bastion-stack`, `bastion-environment`.\n\n```sh\n{tool} -chdir={wd} init -input=false\n{tool} -chdir={wd} plan -input=false -out={PLAN_FILE}\n{tool} -chdir={wd} apply -input=false {PLAN_FILE}   # review the plan first\n```\n",
        provider = infra.provider,
        backend = if infra.backend.is_some() {
            "; `backend.tf` holds the declared state backend"
        } else {
            " (local state: keep this directory)"
        },
    );
    Ok((files, Vec::new(), section))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_hcl_is_stable() {
        let mut c = BTreeMap::new();
        c.insert("bucket".to_string(), json!("tf-state"));
        c.insert("encrypt".to_string(), json!(true));
        c.insert("key".to_string(), json!("ferrum/\"x\".tfstate"));
        let s = backend_tf("s3", &c);
        assert_eq!(
            s,
            "terraform {\n  backend \"s3\" {\n    bucket  = \"tf-state\"\n    encrypt = true\n    key     = \"ferrum/\\\"x\\\".tfstate\"\n  }\n}\n"
        );
    }
}
