//! Infrastructure (render contract section 5): blueprint + modules copy,
//! `bastion.auto.tfvars.json` and `backend.tf`.
//!
//! Blueprints reference their modules as `../../modules/<provider>/...`, so the render keeps
//! the repository layout: `infrastructure/blueprints/<blueprint>/` (working directory) next
//! to `infrastructure/modules/`.

use super::{Context, RenderedFile, cloud_labels, copy_bundle};
use crate::embedded;
use crate::error::{BastionError, Diagnostic, Result};
use crate::model::{EdgeMode, Effective, Infrastructure, Role, Target};
use crate::util::pretty_json;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const TFVARS: &str = "bastion.auto.tfvars.json";
/// The plan file of the native workflow the rendered README describes.
pub const PLAN_FILE: &str = "bastion.tfplan";

/// The saved plan of one Bastion run. Run-specific, so a run applies only the plan it created
/// and gated (another run's plan in the same working directory is never picked up); removed
/// after the apply because a saved plan can hold sensitive values.
pub fn run_plan_file(run_id: &str) -> String {
    format!("bastion-{run_id}.tfplan")
}

/// Variables every blueprint accepts (contract section 5); stack `variables` may not set them.
pub const COMMON_VARIABLES: &[&str] = &[
    "stack_name",
    "environment",
    "target_name",
    "region",
    "labels",
    "ferrum_edge_image",
    "ferrum_edge_version",
    "ferrum_edge_binary_sha256",
    "enable_http3",
];

/// Blueprint variable that carries Edge's file-mode resources document (its content).
pub const RESOURCES_VARIABLE: &str = "resources_yaml";

/// Blueprints that install Edge on the instances they create, with the name of their Edge mode
/// variable (`terraform/blueprints/<blueprint>/variables.tf`).
const EDGE_MODE_VARIABLES: &[(&str, &str)] = &[
    ("aws-vm-fleet", "edge_mode"),
    ("azure-vmss-fleet", "mode"),
    ("gcp-mig-fleet", "mode"),
];

/// The variable of the same blueprints that takes references to Edge's secrets. The name differs
/// per blueprint (`terraform/blueprints/<blueprint>/variables.tf`).
const EDGE_SECRETS_VARIABLES: &[(&str, &str)] = &[
    ("aws-vm-fleet", "edge_secret_env"),
    ("azure-vmss-fleet", "edge_secrets"),
    ("gcp-mig-fleet", "edge_secrets"),
];

/// The variable for secret Edge settings of `t`'s blueprint, when that blueprint installs Edge.
pub fn edge_secrets_variable(t: &Target) -> Option<&'static str> {
    if !crate::render::vm::blueprint_installed(t) {
        return None;
    }
    let bp = t.managed_infra()?.blueprint.as_deref()?;
    EDGE_SECRETS_VARIABLES
        .iter()
        .find(|(b, _)| *b == bp)
        .map(|(_, v)| *v)
}

/// `t`'s blueprint installs Edge without its plaintext proxy listener. The variable has this name
/// in each of those blueprints.
pub fn no_http_listener(t: &Target) -> bool {
    crate::render::vm::blueprint_installed(t)
        && t.managed_infra()
            .and_then(|i| i.variables.as_ref()?.get("enable_http_listener")?.as_bool())
            == Some(false)
}

/// What Bastion derives from `products.edge` for a target whose infrastructure blueprint
/// installs Edge (contract section 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeBinding {
    /// The blueprint's Edge mode variable (`edge_mode` or `mode`).
    pub mode_variable: &'static str,
    /// Its value for `products.edge.mode`: `file` and `database` as they are, `cp-dp` as `dp`
    /// on a data-plane target. `None`: the blueprint cannot run this target's role (a cp-dp
    /// control plane), which validation rejects (BST-3021).
    pub mode: Option<&'static str>,
    /// Edge runs in file mode: `resources_yaml` is the content of `products.edge.configFile`.
    pub resources: bool,
}

/// The Edge variables Bastion sets for `t`, when its blueprint installs Edge.
pub fn edge_binding(eff: &Effective, t: &Target) -> Option<EdgeBinding> {
    if !eff.edge_enabled() || !crate::render::vm::blueprint_installed(t) {
        return None;
    }
    let bp = t.managed_infra()?.blueprint.as_deref()?;
    let (_, mode_variable) = EDGE_MODE_VARIABLES.iter().find(|(b, _)| *b == bp)?;
    let mode = eff.products.edge.mode();
    Some(EdgeBinding {
        mode_variable,
        mode: match mode {
            EdgeMode::File => Some("file"),
            EdgeMode::Database => Some("database"),
            EdgeMode::CpDp => (t.role() == Role::DataPlane).then_some("dp"),
        },
        resources: mode == EdgeMode::File,
    })
}

/// Working directory of a target's infrastructure, relative to the target render directory.
pub fn workdir(infra: &Infrastructure) -> Option<String> {
    infra
        .blueprint
        .as_ref()
        .map(|b| format!("infrastructure/blueprints/{b}"))
}

/// Whether the infrastructure state lives in a remote backend (s3, azurerm, gcs), as opposed
/// to a local state file in the render directory (threat model T11).
/// Backend parameters that hold credentials or key material (OpenTofu backend documentation,
/// website/docs/language/settings/backends/<type>.mdx). `backend.tf` is a generated, shareable
/// file, so they are refused: authenticate the backend natively (profile, role, OIDC, managed
/// identity, application default credentials, or the provider's environment variables).
pub fn backend_credential_keys(kind: &str) -> &'static [&'static str] {
    match kind {
        "s3" => &[
            "access_key",
            "secret_key",
            "token",
            "sse_customer_key",
            "web_identity_token",
        ],
        "azurerm" => &[
            "access_key",
            "sas_token",
            "client_secret",
            "client_certificate",
            "client_certificate_password",
            "oidc_request_token",
            "oidc_token",
            "customer_provided_key",
        ],
        "gcs" => &["credentials", "access_token", "encryption_key"],
        _ => &[],
    }
}

/// The non-secret, scalar backend parameters `backend.config` accepts, per backend type (same
/// source). Anything else is refused: an unknown key may be a credential under another name.
pub fn backend_allowed_keys(kind: &str) -> &'static [&'static str] {
    match kind {
        "local" => &["path", "workspace_dir"],
        "s3" => &[
            "bucket",
            "key",
            "region",
            "encrypt",
            "use_lockfile",
            "kms_key_id",
            "acl",
            "workspace_key_prefix",
            "dynamodb_table",
            "profile",
            "shared_credentials_file",
            "role_arn",
            "session_name",
            "assume_role_duration_seconds",
            "max_retries",
            "retry_mode",
            "sts_region",
            "skip_s3_checksum",
            "skip_credentials_validation",
            "skip_region_validation",
            "skip_metadata_api_check",
            "skip_requesting_account_id",
            "custom_ca_bundle",
            "ec2_metadata_service_endpoint",
            "ec2_metadata_service_endpoint_mode",
            "use_dualstack_endpoint",
            "use_fips_endpoint",
            "use_path_style",
            "force_path_style",
            "insecure",
        ],
        "azurerm" => &[
            "storage_account_name",
            "container_name",
            "key",
            "resource_group_name",
            "environment",
            "metadata_host",
            "timeout_seconds",
            "snapshot",
            "encryption_scope",
            "subscription_id",
            "tenant_id",
            "client_id",
            "client_id_file_path",
            "client_certificate_path",
            "client_secret_file_path",
            "oidc_token_file_path",
            "use_azuread_auth",
            "use_oidc",
            "use_msi",
            "use_cli",
            "use_aks_workload_identity",
            "ado_service_connection_id",
        ],
        "gcs" => &[
            "bucket",
            "prefix",
            "impersonate_service_account",
            "impersonate_service_account_delegates",
            "kms_encryption_key",
            "storage_custom_endpoint",
            "universe_domain",
        ],
        _ => &[],
    }
}

/// A `backend.config` key that may not be rendered into `backend.tf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendKeyProblem {
    /// A documented credential or key-material parameter.
    Credential(String),
    /// Not a supported non-secret parameter of this backend type.
    Unsupported(String),
}

/// The keys of `backend.config` that `backend.tf` must not carry.
pub fn backend_key_problems(
    kind: &str,
    config: &BTreeMap<String, Value>,
) -> Vec<BackendKeyProblem> {
    let credentials = backend_credential_keys(kind);
    let allowed = backend_allowed_keys(kind);
    config
        .keys()
        .filter_map(|k| {
            if credentials.contains(&k.as_str()) {
                Some(BackendKeyProblem::Credential(k.clone()))
            } else if !allowed.contains(&k.as_str()) {
                Some(BackendKeyProblem::Unsupported(k.clone()))
            } else {
                None
            }
        })
        .collect()
}

/// The location of a remote state as OpenTofu resolves it in the workspace Bastion selects
/// (`TF_WORKSPACE=default`, plan.rs), to tell two targets that share one: `s3://bucket/key`
/// (`workspace_key_prefix` applies only to non-default workspaces), `azurerm://account/container/key`
/// and `gcs://bucket/prefix/` (the default workspace's `default.tfstate` lives under `prefix`, with
/// leading and trailing slashes normalized as the gcs backend does). None for local state, which
/// lives in each target's own render directory.
pub fn remote_state_location(b: &crate::model::Backend) -> Option<String> {
    let get = |k: &str| {
        b.config.get(k).map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    };
    let or_empty = |k: &str| get(k).unwrap_or_default();
    match b.kind.as_str() {
        "s3" => Some(format!("s3://{}/{}", or_empty("bucket"), or_empty("key"))),
        "azurerm" => Some(format!(
            "azurerm://{}/{}/{}",
            or_empty("storage_account_name"),
            or_empty("container_name"),
            or_empty("key")
        )),
        "gcs" => {
            let prefix = or_empty("prefix");
            let prefix = prefix.trim_matches('/');
            Some(format!(
                "gcs://{}/{}{}",
                or_empty("bucket"),
                prefix,
                if prefix.is_empty() { "" } else { "/" }
            ))
        }
        _ => None,
    }
}

pub fn remote_backend(infra: &Infrastructure) -> bool {
    infra.backend.as_ref().is_some_and(|b| b.kind != "local")
}

/// Local state file relative to the working directory: `backend.config.path` of a `local`
/// backend, else `terraform.tfstate`.
pub fn local_state_path(infra: &Infrastructure) -> String {
    infra
        .backend
        .as_ref()
        .filter(|b| b.kind == "local")
        .and_then(|b| b.config.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("terraform.tfstate")
        .to_string()
}

/// Effective local state path status of an OpenTofu working directory (`dir`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectiveLocalState {
    /// Remote backend (`s3`, `azurerm`, `gcs`, etc.).
    Remote,
    /// Concrete local state path (literal in `backend.tf`, default `terraform.tfstate`, or
    /// already resolved by OpenTofu into `.terraform/terraform.tfstate`).
    Path(String),
    /// `backend "local"` whose `path` uses OpenTofu HCL interpolation (`${...}`) and has not yet
    /// been initialized into `.terraform/terraform.tfstate`; re-check after `tofu init`.
    Interpolated,
}

/// Read OpenTofu's initialized backend metadata (`.terraform/terraform.tfstate`) when present.
fn initialized_local_state_path(dir: &std::path::Path) -> Option<String> {
    let tf = dir.join(".terraform/terraform.tfstate");
    let text = std::fs::read_to_string(tf).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    if v.pointer("/backend/type").and_then(Value::as_str) != Some("local") {
        return None;
    }
    let path = v
        .pointer("/backend/config/path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("terraform.tfstate");
    (!path.contains("${")).then(|| path.to_string())
}

/// Effective local state path of the OpenTofu working directory `dir`, read from OpenTofu's
/// initialized `.terraform/terraform.tfstate` (when present for a local backend) or `backend.tf`.
pub fn effective_local_state_path(dir: &std::path::Path) -> Result<EffectiveLocalState> {
    let backend_tf = dir.join("backend.tf");
    let text = match std::fs::read_to_string(&backend_tf) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(EffectiveLocalState::Path("terraform.tfstate".into()));
        }
        Err(e) => return Err(BastionError::io(backend_tf.display(), e)),
    };
    let mut backend_kind: Option<&str> = None;
    let mut local_path: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        if backend_kind.is_none()
            && let Some(rest) = trimmed.strip_prefix("backend ")
            && let Some(after_quote) = rest.trim_start().strip_prefix('"')
            && let Some((kind, _)) = after_quote.split_once('"')
        {
            backend_kind = Some(kind);
            continue;
        }
        if backend_kind == Some("local")
            && let Some((lhs, rhs)) = trimmed.split_once('=')
            && lhs.trim() == "path"
            && let Ok(parsed) = serde_json::from_str::<String>(rhs.trim())
        {
            local_path = Some(parsed);
        }
    }
    match backend_kind {
        None | Some("local") => {
            let p = local_path.unwrap_or_else(|| "terraform.tfstate".into());
            if p.contains("${") {
                if let Some(resolved) = initialized_local_state_path(dir) {
                    Ok(EffectiveLocalState::Path(resolved))
                } else {
                    Ok(EffectiveLocalState::Interpolated)
                }
            } else {
                Ok(EffectiveLocalState::Path(p))
            }
        }
        Some(_) => Ok(EffectiveLocalState::Remote),
    }
}

/// The target name as a cloud label value (`target_name`, tagged `bastion-target`): lowercase
/// letters, digits and `-`, at most 63 characters, starting and ending alphanumeric. Target names
/// also allow upper case, `.` and `_`, which GCP labels do not.
pub fn target_label(name: &str) -> String {
    let mapped: String = name
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9') => c,
            _ => '-',
        })
        .collect();
    let mut label: String = mapped.trim_matches('-').chars().take(63).collect();
    while label.ends_with('-') {
        label.pop();
    }
    if label.is_empty() {
        "target".into()
    } else {
        label
    }
}

pub fn common_variables(ctx: &Context, t: &Target) -> Result<Map<String, Value>> {
    let eff = ctx.eff;
    let mut m = Map::new();
    m.insert("stack_name".into(), json!(eff.stack()));
    m.insert("environment".into(), json!(eff.env.name));
    m.insert("target_name".into(), json!(target_label(&t.name)));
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
    // Edge installed by the blueprint: its mode and resources document come from
    // products.edge (validation rejects a conflicting variable, BST-3019 / BST-3021).
    if let Some(b) = edge_binding(ctx.eff, t) {
        let mode = b.mode.ok_or_else(|| {
            BastionError::usage(
                "BST-3021",
                format!(
                    "target {}: blueprint {bp} cannot run Edge {} on a {} target",
                    t.name,
                    ctx.eff.products.edge.mode().as_str(),
                    t.role().as_str()
                ),
            )
        })?;
        vars.insert(b.mode_variable.into(), json!(mode));
        if b.resources {
            let path = ctx.edge_config_path().ok_or_else(|| {
                BastionError::usage(
                    "BST-3001",
                    "Edge file mode needs products.edge.configFile (the resources document)",
                )
            })?;
            let doc =
                std::fs::read_to_string(&path).map_err(|e| BastionError::io(path.display(), e))?;
            vars.insert(RESOURCES_VARIABLE.into(), json!(doc));
        }
    }
    files.push(RenderedFile::generated(
        format!("{wd}/{TFVARS}"),
        pretty_json(&Value::Object(vars)),
    ));
    if let Some(b) = &infra.backend {
        // Validation reports these (BST-3023/BST-3024); never write them, whatever the caller.
        if let Some(p) = backend_key_problems(&b.kind, &b.config).first() {
            let key = match p {
                BackendKeyProblem::Credential(k) | BackendKeyProblem::Unsupported(k) => k,
            };
            return Err(BastionError::usage(
                "BST-3023",
                format!(
                    "target {}: infrastructure.backend.config.{key} is not rendered into backend.tf",
                    t.name
                ),
            ));
        }
        let mut text = ctx.header(&t.name);
        text.push_str(&backend_tf(&b.kind, &b.config));
        files.push(RenderedFile::generated(format!("{wd}/backend.tf"), text));
    }
    let tool = infra.tool();
    let section = format!(
        "\n## Infrastructure ({provider}, blueprint `{bp}`)\n\nWorking directory `{wd}` (modules in `infrastructure/modules`). `{TFVARS}` holds the\ncommon variables plus `infrastructure.variables` verbatim{edge}{backend}. Resources that support tags\nor labels carry `managed-by = ferrum-bastion`, `bastion-stack`, `bastion-environment` and\n`bastion-target`; find the others by name.\n\n```sh\n{tool} -chdir={wd} init -input=false\n{tool} -chdir={wd} plan -input=false -out={PLAN_FILE}\n{tool} -chdir={wd} apply -input=false {PLAN_FILE}   # review the plan first\n```\n",
        provider = infra.provider,
        edge = match edge_binding(ctx.eff, t) {
            Some(b) if b.resources => format!(
                ", plus `{}` and `{RESOURCES_VARIABLE}` (the content of `products.edge.configFile`) from `products.edge`",
                b.mode_variable
            ),
            Some(b) => format!(", plus `{}` from `products.edge.mode`", b.mode_variable),
            None => String::new(),
        },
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
    fn target_labels_are_cloud_label_values() {
        assert_eq!(target_label("eu-west-1"), "eu-west-1");
        assert_eq!(target_label("EU.West_1"), "eu-west-1");
        assert_eq!(target_label("-a-"), "a");
        assert_eq!(target_label("..."), "target");
        assert_eq!(target_label(&"x".repeat(100)).len(), 63);
        assert_eq!(
            target_label(&format!("{}.y", "x".repeat(62))),
            "x".repeat(62)
        );
    }

    #[test]
    fn edge_variables_exist_in_the_blueprints() {
        for (bp, mode) in EDGE_MODE_VARIABLES {
            let path = format!("terraform/blueprints/{bp}/variables.tf");
            let text = embedded::text(&path).unwrap_or_default();
            for var in [*mode, RESOURCES_VARIABLE] {
                assert!(
                    text.contains(&format!("variable \"{var}\"")),
                    "{path} does not declare {var}"
                );
            }
        }
    }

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

    #[test]
    fn effective_local_state_path_reads_rendered_backend_tf() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            effective_local_state_path(d.path()).unwrap(),
            EffectiveLocalState::Path("terraform.tfstate".into())
        );

        let mut local_cfg = BTreeMap::new();
        local_cfg.insert("path".into(), json!("state-a.tfstate"));
        std::fs::write(d.path().join("backend.tf"), backend_tf("local", &local_cfg)).unwrap();
        assert_eq!(
            effective_local_state_path(d.path()).unwrap(),
            EffectiveLocalState::Path("state-a.tfstate".into())
        );

        std::fs::write(
            d.path().join("backend.tf"),
            backend_tf("local", &BTreeMap::new()),
        )
        .unwrap();
        assert_eq!(
            effective_local_state_path(d.path()).unwrap(),
            EffectiveLocalState::Path("terraform.tfstate".into())
        );

        // Interpolated local path returns Interpolated before init, and Path once OpenTofu writes
        // `.terraform/terraform.tfstate`.
        let mut interp_cfg = BTreeMap::new();
        interp_cfg.insert("path".into(), json!("state-${var.stack_name}.tfstate"));
        std::fs::write(
            d.path().join("backend.tf"),
            backend_tf("local", &interp_cfg),
        )
        .unwrap();
        assert_eq!(
            effective_local_state_path(d.path()).unwrap(),
            EffectiveLocalState::Interpolated
        );
        std::fs::create_dir_all(d.path().join(".terraform")).unwrap();
        std::fs::write(
            d.path().join(".terraform/terraform.tfstate"),
            json!({"backend": {"type": "local", "config": {"path": "state-shop.tfstate"}}})
                .to_string(),
        )
        .unwrap();
        assert_eq!(
            effective_local_state_path(d.path()).unwrap(),
            EffectiveLocalState::Path("state-shop.tfstate".into())
        );

        let mut s3_cfg = BTreeMap::new();
        s3_cfg.insert("bucket".into(), json!("b"));
        s3_cfg.insert("key".into(), json!("k"));
        std::fs::write(d.path().join("backend.tf"), backend_tf("s3", &s3_cfg)).unwrap();
        assert_eq!(
            effective_local_state_path(d.path()).unwrap(),
            EffectiveLocalState::Remote
        );
    }
}
