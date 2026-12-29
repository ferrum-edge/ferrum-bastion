//! VM target (render contract section 4): Ansible bundle copy, `inventory.yml`,
//! `group_vars/all/bastion.yml` (+ `ferrum_cp` / `ferrum_dp` group vars in cp-dp mode).

use super::{Context, RenderedFile, copy_bundle_keep_readme, yaml_file};
use crate::error::{BastionError, Category, Diagnostic, Result};
use crate::model::{EdgeMode, Effective, Ownership, Role, SecretRef, Target, TargetType, TlsMode};
use crate::secretplan::{
    self, EDGE_ADMIN_JWT, EDGE_ADMIN_JWT_VIEWER, EDGE_BASIC_AUTH_HMAC, EDGE_CP_DP_JWT,
    EDGE_DP_ADMIN_JWT, EDGE_METRICS_BEARER,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const BUNDLE: &str = "ansible";
pub const IDENTIFY_PLAYBOOK: &str = "playbooks/identify.yml";
pub const PLAYBOOK: &str = "playbooks/site.yml";
pub const VERIFY_PLAYBOOK: &str = "playbooks/verify.yml";
pub const REMOVE_PLAYBOOK: &str = "playbooks/remove.yml";

/// Ensure `dir` carries the current guarded Ansible removal playbooks and compatible roles
/// (enforcing `bastion_allowed_hosts`, `bastion_expected_host_ids`, and `ferrum_host/tasks/verify_remove.yml`
/// before any host mutation) while preserving the deployed `inventory.yml`, `group_vars/`,
/// `host_vars/`, and `bastion.env` in `dir`. Refuses to run an unguarded or incompatible legacy
/// removal bundle if the current embedded bundle is absent.
pub fn ensure_guarded_remove_playbook(dir: &std::path::Path) -> Result<()> {
    for sub in ["playbooks/", "roles/"] {
        let prefix = format!("{BUNDLE}/{sub}");
        for f in crate::embedded::under(BUNDLE) {
            if let Some(rel) = f.path.strip_prefix(&format!("{BUNDLE}/"))
                && f.path.starts_with(&prefix)
            {
                let dest = dir.join(rel);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| BastionError::io(parent.display(), e))?;
                }
                std::fs::write(&dest, f.contents)
                    .map_err(|e| BastionError::io(dest.display(), e))?;
            }
        }
    }
    let dest = dir.join(REMOVE_PLAYBOOK);
    let text = std::fs::read_to_string(&dest).map_err(|e| BastionError::io(dest.display(), e))?;
    if !text.contains("bastion_allowed_hosts") || !text.contains("bastion_expected_host_ids") {
        return Err(BastionError::failure(
            "BST-6015",
            format!(
                "preserved {} does not enforce bastion_allowed_hosts and bastion_expected_host_ids; refusing to run unguarded VM removal",
                REMOVE_PLAYBOOK
            ),
        )
        .with_hint("re-render with a Bastion build that embeds the guarded Ansible bundle before destroying"));
    }
    let verify_remove = dir.join("roles/ferrum_host/tasks/verify_remove.yml");
    if !verify_remove.is_file() {
        return Err(BastionError::failure(
            "BST-6015",
            "preserved Ansible bundle is missing roles/ferrum_host/tasks/verify_remove.yml required by playbooks/remove.yml; refusing to run incompatible VM removal",
        )
        .with_hint("re-render with a Bastion build that embeds the current Ansible bundle before destroying"));
    }
    Ok(())
}

/// Edge secret-capable variables and the `spec.secrets` entry feeding each. On data-plane hosts
/// the `ferrum_edge` role takes `FERRUM_ADMIN_JWT_SECRET` from [`EDGE_DP_ADMIN_JWT_VAR`] instead.
pub const EDGE_SECRET_VARS: &[(&str, &str, &str)] = &[
    (
        EDGE_ADMIN_JWT,
        "FERRUM_ADMIN_JWT_SECRET",
        "BASTION_SECRET_EDGE_ADMIN_JWT",
    ),
    (
        EDGE_CP_DP_JWT,
        "FERRUM_CP_DP_GRPC_JWT_SECRET",
        "BASTION_SECRET_EDGE_CP_DP_JWT",
    ),
    (
        EDGE_BASIC_AUTH_HMAC,
        "FERRUM_BASIC_AUTH_HMAC_SECRET",
        "BASTION_SECRET_EDGE_BASIC_AUTH_HMAC",
    ),
    (
        EDGE_METRICS_BEARER,
        "FERRUM_METRICS_BEARER_TOKEN",
        "BASTION_SECRET_EDGE_METRICS_BEARER",
    ),
    (
        EDGE_ADMIN_JWT_VIEWER,
        "FERRUM_ADMIN_JWT_VIEWER_SECRET",
        "BASTION_SECRET_EDGE_ADMIN_JWT_VIEWER",
    ),
];

/// The controller variable holding the data planes' own admin JWT key (`edgeDpAdminJwt`), which
/// the `ferrum_edge` role writes as `FERRUM_ADMIN_JWT_SECRET` on dp hosts.
pub const EDGE_DP_ADMIN_JWT_VAR: &str = "BASTION_SECRET_EDGE_DP_ADMIN_JWT";

/// A vm target without `hosts`/`inventoryFile` whose managed infrastructure blueprint
/// installs Edge on the instances it creates (cloud-init, for example aws-vm-fleet): Bastion
/// provisions it and checks its outputs, and does not run Ansible.
pub fn blueprint_installed(t: &Target) -> bool {
    t.kind == TargetType::Vm
        && t.managed_infra().is_some()
        && t.vm
            .as_ref()
            .is_none_or(|v| v.hosts.is_empty() && v.inventory_file.is_none())
}

/// Inventory groups the bundle's playbooks target; all are declared, even when empty.
pub const GROUPS: &[&str] = &[
    "ferrum_edge",
    "ferrum_cp",
    "ferrum_dp",
    "ferrum_foundry",
    "ferrum_nexus",
];

/// Edge's native secret-resolution suffix and reference for a cloud/Vault ref, so Edge's own
/// settings hold that reference, not the value (`_AWS` / `_AZURE` / `_GCP` / `_VAULT` suffixes).
pub fn native_ref(r: &SecretRef) -> Option<(&'static str, String)> {
    match r {
        SecretRef::Aws(a) => Some((
            "_AWS",
            match &a.json_key {
                Some(k) => format!("{}#{k}", a.secret_id),
                None => a.secret_id.clone(),
            },
        )),
        SecretRef::Azure(a) => Some((
            "_AZURE",
            format!(
                "https://{}.vault.azure.net/secrets/{}",
                a.vault_name, a.secret_name
            ),
        )),
        SecretRef::Gcp(g) => Some((
            "_GCP",
            format!(
                "projects/{}/secrets/{}/versions/{}",
                g.project,
                g.secret,
                g.version.clone().unwrap_or_else(|| "latest".into())
            ),
        )),
        SecretRef::Vault(v) => Some(("_VAULT", format!("{}#{}", v.path, v.field))),
        _ => None,
    }
}

/// `ferrum_edge_secret_refs` entry for a native reference: `{aws|azure|gcp|vault: reference}`.
fn secret_ref_entry(r: &SecretRef) -> Option<Value> {
    native_ref(r).map(|(suffix, reference)| {
        json!({suffix.trim_start_matches('_').to_ascii_lowercase(): reference})
    })
}

/// Groups of a host (explicit groups, else `ferrum_edge`; cp/dp roles add their group).
pub fn host_groups(eff: &Effective, t: &Target, explicit: &[String]) -> Vec<String> {
    let mut g: Vec<String> = explicit.to_vec();
    if g.is_empty() {
        g.push("ferrum_edge".into());
    }
    if eff.products.edge.mode() == EdgeMode::CpDp {
        match t.role() {
            Role::ControlPlane if !g.iter().any(|x| x == "ferrum_cp") => g.push("ferrum_cp".into()),
            Role::DataPlane if !g.iter().any(|x| x == "ferrum_dp") => g.push("ferrum_dp".into()),
            _ => {}
        }
    }
    if g.iter().any(|x| x == "ferrum_cp" || x == "ferrum_dp")
        && !g.iter().any(|x| x == "ferrum_edge")
    {
        g.push("ferrum_edge".into());
    }
    g.sort();
    g.dedup();
    g
}

pub fn inventory(eff: &Effective, t: &Target) -> Value {
    let vm = t.vm.clone().unwrap_or_default();
    let mut hosts = Map::new();
    let mut groups: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for h in &vm.hosts {
        let mut vars = json!({"ansible_host": h.address});
        if let Some(u) = &h.user {
            vars["ansible_user"] = json!(u);
        }
        if let Some(p) = h.port {
            vars["ansible_port"] = json!(p);
        }
        hosts.insert(h.name.clone(), vars);
        for g in host_groups(eff, t, &h.groups) {
            groups
                .entry(g)
                .or_default()
                .insert(h.name.clone(), json!({}));
        }
    }
    for g in GROUPS {
        groups.entry((*g).to_string()).or_default();
    }
    let mut children = Map::new();
    for (g, members) in groups {
        children.insert(g, json!({"hosts": members}));
    }
    json!({"all": {
        "hosts": hosts,
        "children": children,
        "vars": {"ansible_become": vm.become_root.unwrap_or(true)},
    }})
}

/// Whether a target runs an Edge control plane and a data plane (in that order), from what
/// Bastion deploys: in cp-dp mode, a VM target with inline hosts runs what its hosts' resolved
/// groups (the inventory Bastion passes to Ansible) say, as `site.yml` plays them: a control
/// plane on hosts in `ferrum_cp`, a data plane on hosts in `ferrum_dp` and not in `ferrum_cp`
/// (validation refuses a host in both, BST-3065). So a `role: all` target whose hosts are all in
/// `ferrum_dp` runs data planes only. Otherwise, and outside cp-dp mode, its role decides.
pub fn edge_roles(eff: &Effective, t: &Target) -> (bool, bool) {
    let inline =
        t.vm.as_ref()
            .filter(|v| v.inventory_file.is_none() && !v.hosts.is_empty());
    match inline {
        Some(vm) if t.kind == TargetType::Vm && eff.products.edge.mode() == EdgeMode::CpDp => {
            let (mut cp, mut dp) = (false, false);
            for h in &vm.hosts {
                let groups = host_groups(eff, t, &h.groups);
                let in_cp = groups.iter().any(|x| x == "ferrum_cp");
                cp |= in_cp;
                dp |= !in_cp && groups.iter().any(|x| x == "ferrum_dp");
            }
            (cp, dp)
        }
        _ => (t.runs_cp(), t.runs_dp()),
    }
}

/// The first inline host of a VM target that serves proxy traffic: `site.yml` runs a gateway or a
/// data plane on `ferrum_edge:ferrum_dp:!ferrum_cp`, and a control plane has no proxy listener.
/// Or why there is none to name.
pub fn proxy_host<'a>(
    eff: &Effective,
    t: &'a Target,
) -> std::result::Result<&'a crate::model::VmHost, &'static str> {
    let hosts =
        t.vm.as_ref()
            .map(|v| v.hosts.as_slice())
            .unwrap_or_default();
    let host = hosts
        .iter()
        .find(|h| {
            let groups = host_groups(eff, t, &h.groups);
            let member = |g: &str| groups.iter().any(|x| x == g);
            (member("ferrum_edge") || member("ferrum_dp")) && !member("ferrum_cp")
        })
        .ok_or("no host of the target runs the Edge proxy")?;
    // A stack deployed before names had to be unique: its inventory kept one of the addresses.
    if hosts
        .iter()
        .any(|h| h.name == host.name && h.address != host.address)
    {
        return Err(
            "the stack that was deployed lists the host that runs the Edge proxy more than once, with different addresses (vm.hosts); correct it and deploy again",
        );
    }
    Ok(host)
}

/// `address` as the host of a URL: an IPv6 address needs brackets.
pub fn url_host(address: &str) -> String {
    if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]")
    } else {
        address.to_string()
    }
}

/// CP gRPC URLs of every VM control-plane host in the environment: the inline hosts in
/// `ferrum_cp` of the targets that run a control plane as deployed (`edge_roles`).
pub fn cp_grpc_urls(eff: &Effective) -> Vec<String> {
    let scheme = if eff.products.edge.grpc_tls_mode() == TlsMode::Disabled {
        "http"
    } else {
        "https"
    };
    let mut out = Vec::new();
    for t in eff
        .env
        .targets
        .iter()
        .filter(|t| t.kind == TargetType::Vm && edge_roles(eff, t).0)
    {
        if let Some(vm) = &t.vm {
            for h in &vm.hosts {
                if host_groups(eff, t, &h.groups)
                    .iter()
                    .any(|g| g == "ferrum_cp")
                {
                    out.push(format!("{scheme}://{}:50051", url_host(&h.address)));
                }
            }
        }
    }
    out
}

fn release_binary_url(ctx: &Context) -> Option<(String, BTreeMap<String, String>)> {
    let edge = ctx.lock.product("edge")?;
    let base = edge
        .get("binaryReleaseUrl")?
        .as_str()?
        .trim_end_matches('/')
        .to_string();
    let bins = edge.get("binaries")?.as_object()?;
    let mut urls = BTreeMap::new();
    let mut sums = BTreeMap::new();
    let mut conventional = true;
    for arch in ["x86_64", "aarch64"] {
        if let Some(b) = bins.get(&format!("linux-{arch}")) {
            let asset = b.get("asset")?.as_str()?;
            conventional &= asset == format!("ferrum-edge-linux-{arch}");
            urls.insert(arch.to_string(), format!("{base}/{asset}"));
            sums.insert(arch.to_string(), b.get("sha256")?.as_str()?.to_string());
        }
    }
    if urls.is_empty() {
        return None;
    }
    if conventional {
        // The role appends `ferrum-edge-linux-<arch>` to a base URL ending in `/`.
        return Some((format!("{base}/"), sums));
    }
    let map = urls
        .iter()
        .map(|(a, u)| format!("'{a}': '{u}'"))
        .collect::<Vec<_>>()
        .join(", ");
    Some((
        format!("{{{{ {{{map}}}[ansible_facts.architecture] }}}}"),
        sums,
    ))
}

/// Where the generated group variables go. Ansible reads `group_vars/` next to the inventory
/// source and next to the playbook. With the generated `inventory.yml` that is the target
/// directory; with `vm.inventoryFile` the inventory lives elsewhere, so they go next to the
/// playbooks (`playbooks/group_vars/`), where every Bastion playbook finds them.
pub fn group_vars_dir(vm: &crate::model::VmTarget) -> &'static str {
    if vm.inventory_file.is_some() {
        "playbooks/group_vars"
    } else {
        "group_vars"
    }
}

fn group_vars(ctx: &Context, t: &Target, diags: &mut Vec<Diagnostic>) -> Result<Value> {
    let eff = ctx.eff;
    let edge = &eff.products.edge;
    let vm = t.vm.clone().unwrap_or_default();
    let mut v = json!({
        "bastion_stack": eff.stack(),
        "bastion_environment": eff.env.name,
        "bastion_target": t.name,
        "bastion_lock_digest": ctx.lock.digest(),
        "bastion_environment_protected": eff.protected(),
        "ferrum_edge_version": ctx.product_version("edge").unwrap_or_default(),
        "ferrum_edge_install_method": vm.install_method.clone().unwrap_or_else(|| "binary".into()),
        "ferrum_edge_image": ctx.edge_image()?.pinned(),
        "ferrum_edge_mode": match edge.mode() { EdgeMode::Database => "database", _ => "file" },
        "ferrum_edge_namespace": edge.namespace(),
    });
    if let Some((url, sums)) = release_binary_url(ctx) {
        v["ferrum_edge_binary_url"] = json!(url);
        v["ferrum_edge_binary_sha256"] = json!(sums);
    }
    let mut env = Map::new();
    env.insert("FERRUM_LOG_LEVEL".into(), json!(edge.log_level()));
    if edge.http3() {
        env.insert("FERRUM_ENABLE_HTTP3".into(), json!("true"));
    }
    if let Some(ips) = &edge.backend_allow_ips {
        env.insert("FERRUM_BACKEND_ALLOW_IPS".into(), json!(ips));
    }
    if !edge.jwt_audience().is_empty() {
        env.insert(
            "FERRUM_ADMIN_JWT_AUDIENCE".into(),
            json!(edge.jwt_audience()),
        );
    }
    if let Some(ro) = edge.admin.as_ref().and_then(|a| a.read_only) {
        env.insert("FERRUM_ADMIN_READ_ONLY".into(), json!(ro.to_string()));
    }
    let cidrs = edge.admin_allowed_cidrs();
    if !cidrs.is_empty() {
        env.insert("FERRUM_ADMIN_ALLOWED_CIDRS".into(), json!(cidrs.join(",")));
    }
    // Edge-native references (`<NAME>_AWS` / `_AZURE` / `_GCP` / `_VAULT`) go through the role's
    // ferrum_edge_secret_refs, so Edge's secrets file does not hold those values.
    let mut refs = Map::new();
    if edge.mode() != EdgeMode::File
        && let Some((_, db)) = eff.edge_database()
    {
        env.insert("FERRUM_DB_TYPE".into(), json!(db.engine.as_str()));
        if target_needs_edge_db(eff, t)
            && let Some(entry) = db.url.as_ref().and_then(secret_ref_entry)
        {
            refs.insert("FERRUM_DB_URL".into(), entry);
        }
    }
    let used = secretplan::used_secrets(eff);
    for (secret, var, _) in EDGE_SECRET_VARS {
        if !used.contains(secret) || !target_needs_edge_secret(eff, t, secret) {
            continue;
        }
        if let Some(entry) = eff.secrets.get(*secret).and_then(secret_ref_entry) {
            refs.insert((*var).to_string(), entry);
            diags.extend(ignored_region(eff, t, secret, var));
        }
    }
    if used.contains(EDGE_DP_ADMIN_JWT) && target_needs_edge_secret(eff, t, EDGE_DP_ADMIN_JWT) {
        // The reference itself goes to the ferrum_dp group variables (`dp_role_vars`).
        diags.extend(ignored_region(
            eff,
            t,
            EDGE_DP_ADMIN_JWT,
            "FERRUM_ADMIN_JWT_SECRET",
        ));
    }
    if edge.mode() == EdgeMode::CpDp
        && edge.grpc_tls_mode() == TlsMode::Disabled
        && !eff.protected()
    {
        // Edge refuses plaintext CP/DP gRPC on a non-loopback address (the CP listener binds
        // 0.0.0.0:50051, DP URLs name the CP hosts) unless this opt-in is set, on both sides
        // (ferrum-edge docs/configuration.md). The Kubernetes renderer sets the chart's
        // grpc.allowPlaintext for the same case. Protected environments refuse plaintext
        // (BST-3033); never opt them in, even where that rule is not evaluated.
        env.insert("FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT".into(), json!("true"));
    }
    for (k, val) in &edge.env {
        env.insert(k.clone(), json!(val));
    }
    v["ferrum_edge_env"] = Value::Object(env);
    if !refs.is_empty() {
        v["ferrum_edge_secret_refs"] = Value::Object(refs);
    }
    if used.contains(EDGE_ADMIN_JWT_VIEWER)
        && target_needs_edge_secret(eff, t, EDGE_ADMIN_JWT_VIEWER)
    {
        // The role's default map has no viewer key; extend it (Edge variable -> BASTION_SECRET_ suffix).
        let mut names = Map::new();
        for (_, var, env_name) in EDGE_SECRET_VARS {
            names.insert(
                (*var).to_string(),
                json!(env_name.trim_start_matches("BASTION_SECRET_")),
            );
        }
        names.insert("FERRUM_DB_URL".into(), json!("EDGE_DB_URL"));
        v["ferrum_edge_secret_env_names"] = Value::Object(names);
    }
    if edge.mode() == EdgeMode::File
        && let Some(p) = ctx.edge_config_display_path()
    {
        v["ferrum_edge_config_src"] = json!(p.display().to_string());
    }
    if eff.foundry_enabled() {
        let f = &eff.products.foundry;
        v["ferrum_foundry_image"] = json!(ctx.product_image("foundry")?.pinned());
        let static_auth = f.auth_mode() == crate::model::FoundryAuth::Static;
        v["ferrum_foundry_auth_mode"] = json!(if static_auth {
            "static"
        } else {
            "trusted-proxy"
        });
        v["ferrum_foundry_allow_insecure_static_auth"] = json!(static_auth);
        if !edge.jwt_audience().is_empty() {
            v["ferrum_foundry_env"] = json!({"FERRUM_JWT_AUDIENCE": edge.jwt_audience()});
        }
    }
    if eff.nexus_enabled() {
        let n = &eff.products.nexus;
        v["ferrum_nexus_image"] = json!(ctx.nexus_image(false)?);
        if let Some(u) = n.public_url() {
            v["ferrum_nexus_public_url"] = json!(u);
        }
        let driver = eff
            .nexus_database()
            .map(|(_, d)| d.engine.as_str())
            .unwrap_or("sqlite");
        v["ferrum_nexus_db_driver"] = json!(driver);
        let mut nenv = Map::new();
        nenv.insert(
            "NEXUS_ALLOW_PRIVATE_UPSTREAMS".into(),
            json!(n.allow_private_upstreams.unwrap_or(false).to_string()),
        );
        if !edge.jwt_audience().is_empty() {
            nenv.insert(
                "FERRUM_ADMIN_JWT_AUDIENCE".into(),
                json!(edge.jwt_audience()),
            );
        }
        if let Some(sm) = &n.smtp {
            nenv.insert("NEXUS_SMTP_HOST".into(), json!(sm.host));
            nenv.insert(
                "NEXUS_SMTP_PORT".into(),
                json!(sm.port.unwrap_or(587).to_string()),
            );
            nenv.insert(
                "NEXUS_SMTP_SECURE".into(),
                json!(sm.secure.unwrap_or(false).to_string()),
            );
            if let Some(u) = &sm.username {
                nenv.insert("NEXUS_SMTP_USER".into(), json!(u));
            }
            nenv.insert("NEXUS_EMAIL_FROM".into(), json!(sm.from));
        }
        v["ferrum_nexus_env"] = Value::Object(nenv);
    }
    // gRPC TLS with a VM control plane is refused by validate (BST-3088).
    if edge.admin_tls_mode() != TlsMode::Disabled {
        diags.push(
            Diagnostic::warning("BST-4109", "admin TLS material is not delivered to VM hosts: neither the CLI nor the ferrum_edge role installs a certificate or sets FERRUM_ADMIN_TLS_*")
                .target(&t.name),
        );
    }
    Ok(v)
}

/// BST-4108: an `aws` reference's region, which Edge does not get.
fn ignored_region(eff: &Effective, t: &Target, secret: &str, var: &str) -> Option<Diagnostic> {
    match eff.secrets.get(secret) {
        Some(SecretRef::Aws(a)) if a.region.is_some() => Some(
            Diagnostic::warning("BST-4108", format!("{secret}: Edge resolves {var}_AWS with the host's AWS configuration; the ref's region is not passed"))
                .target(&t.name),
        ),
        _ => None,
    }
}

pub fn render(ctx: &Context, t: &Target) -> Result<(Vec<RenderedFile>, Vec<Diagnostic>, String)> {
    let eff = ctx.eff;
    let mut diags = Vec::new();
    for (key, product) in secretplan::used_databases(eff) {
        if eff
            .databases
            .get(&key)
            .is_some_and(|d| d.ownership == Ownership::Managed)
        {
            return Err(BastionError::from_diagnostics(
                "unsupported database ownership on a VM target",
                vec![Diagnostic::error(
                    "BST-3069",
                    Category::Compatibility,
                    format!("{product} uses managed database '{key}', but VM targets have no Bastion-managed database"),
                )
                .target(&t.name)
                .path(format!("/spec/databases/{key}/ownership"))
                .hint("reference an existing database (ownership: referenced with a url secretRef) or provision one with an infrastructure blueprint")],
            ));
        }
    }
    if blueprint_installed(t) {
        let r = format!(
            "# {}/{}/{} (vm, installed by the infrastructure blueprint)\n\nGenerated by ferrum-bastion {} for suite `{}`, profile `{}`.\nLock digest: `{}`.\n\nThis target has no `vm.hosts` or `vm.inventoryFile`: the blueprint below creates the instances and\ninstalls Edge on them itself (cloud-init with the sha256-verified release binary). Edge settings for\nthe instances are blueprint variables (`infrastructure.variables`); Bastion does not run Ansible\nhere and delivers no `spec.secrets` values to these instances (use provider secret references in\nthe blueprint variables).\n",
            ctx.stack(),
            ctx.env(),
            t.name,
            crate::lock::BASTION_VERSION,
            eff.suite,
            eff.profile,
            ctx.lock.digest()
        );
        return Ok((Vec::new(), diags, r));
    }
    let mut files = copy_bundle_keep_readme(BUNDLE, "");
    if files.is_empty() {
        diags.push(
            Diagnostic::warning("BST-4103", "the Ansible bundle (ansible/) is not embedded in this build; only parameter files were rendered and `deploy` will refuse this target")
                .target(&t.name),
        );
    }
    let vm = t.vm.clone().unwrap_or_default();
    if vm.inventory_file.is_none() {
        files.push(yaml_file(
            ctx,
            &t.name,
            "inventory.yml",
            &inventory(eff, t),
        )?);
    }
    let gv = group_vars_dir(&vm);
    files.push(yaml_file(
        ctx,
        &t.name,
        &format!("{gv}/all/bastion.yml"),
        &group_vars(ctx, t, &mut diags)?,
    )?);
    if eff.products.edge.mode() == EdgeMode::CpDp {
        files.push(yaml_file(
            ctx,
            &t.name,
            &format!("{gv}/ferrum_cp/bastion.yml"),
            &json!({"ferrum_edge_mode": "cp"}),
        )?);
        // Without inline control-plane hosts there is nothing to derive: an external inventory
        // sets ferrum_edge_cp_grpc_urls itself, and an empty value here would override it
        // (playbook group_vars take precedence over inventory variables).
        let mut dp = json!({"ferrum_edge_mode": "dp"});
        let urls = cp_grpc_urls(eff);
        if !urls.is_empty()
            && let Some(o) = dp.as_object_mut()
        {
            o.insert("ferrum_edge_cp_grpc_urls".into(), json!(urls.join(",")));
        }
        if let Some(o) = dp.as_object_mut() {
            o.extend(dp_role_vars(eff));
        }
        files.push(yaml_file(
            ctx,
            &t.name,
            &format!("{gv}/ferrum_dp/bastion.yml"),
            &dp,
        )?);
    }
    let inv = vm
        .inventory_file
        .as_deref()
        .map(|p| {
            if ctx.portable_state_display {
                super::sq(p)
            } else {
                super::sq(&ctx.loaded.resolve(p).display().to_string())
            }
        })
        .unwrap_or_else(|| "inventory.yml".into());
    let mut r = format!(
        "# {}/{}/{} (vm)\n\nGenerated by ferrum-bastion {} for suite `{}`, profile `{}`.\nLock digest: `{}`.\n\n",
        ctx.stack(),
        ctx.env(),
        t.name,
        crate::lock::BASTION_VERSION,
        eff.suite,
        eff.profile,
        ctx.lock.digest()
    );
    if vm.inventory_file.is_some() {
        r.push_str(&format!("## Files\n\n| File | Origin |\n|---|---|\n| `{gv}/all/bastion.yml` | generated: render contract section 4 variables, next to the playbooks because the inventory (`vm.inventoryFile`) lives elsewhere: Ansible reads group variables next to the inventory or next to the playbook |\n| `playbooks/`, `roles/`, `ansible.cfg` | bundle `ansible/`, copied verbatim |\n\n"));
    } else {
        r.push_str("## Files\n\n| File | Origin |\n|---|---|\n| `inventory.yml` | generated from `vm.hosts` (absent when `vm.inventoryFile` is used) |\n| `group_vars/all/bastion.yml` | generated: render contract section 4 variables |\n| `playbooks/`, `roles/`, `ansible.cfg` | bundle `ansible/`, copied verbatim |\n\n");
    }
    r.push_str("## Secrets\n\nSecret values are never written here. The playbook reads them from the controller\nenvironment (tasks with `no_log: true`) and writes `/etc/ferrum/<service>.secrets.env` (0600, root:root):\n\n");
    let names = secret_env_names(eff, t);
    for name in &names {
        r.push_str(&format!("- `{name}`\n"));
    }
    let first = names
        .first()
        .copied()
        .unwrap_or("BASTION_SECRET_EDGE_ADMIN_JWT");
    r.push_str(&format!(
        "\nEdge credentials stored in AWS/Azure/GCP/Vault are passed as Edge-native `_AWS`/`_AZURE`/`_GCP`/`_VAULT`\nreferences (`ferrum_edge_secret_refs`) instead. Foundry and Nexus still need the values they share\nwith Edge.\n\n## Apply without Bastion\n\n```sh\nexport {first}=...   # and the other variables above\nansible-playbook -i {inv} {PLAYBOOK}\nansible-playbook -i {inv} {VERIFY_PLAYBOOK}\n```\n"
    ));
    Ok((files, diags, r))
}

/// Data-plane role variables: `products.edge.dataPlane` (Edge
/// `FERRUM_DP_CONFIG_MAX_STALE_SECONDS` / `FERRUM_DP_CONFIG_STALE_ACTION`, which the Kubernetes
/// renderer passes to the chart) and the native reference of the data planes' own admin JWT key.
/// The `ferrum_edge` role applies them on dp hosts only. Dedicated variables, not `ferrum_edge_env`
/// or `ferrum_edge_secret_refs`: a group's value would replace the common one and any an external
/// inventory sets for its data planes.
fn dp_role_vars(eff: &Effective) -> Map<String, Value> {
    let mut vars = Map::new();
    if let Some(dp) = eff.products.edge.data_plane.as_ref() {
        if let Some(s) = dp.config_max_stale_seconds {
            vars.insert("ferrum_edge_dp_config_max_stale_seconds".into(), json!(s));
        }
        if let Some(a) = &dp.config_stale_action {
            vars.insert("ferrum_edge_dp_config_stale_action".into(), json!(a));
        }
    }
    if let Some(entry) = eff
        .secrets
        .get(EDGE_DP_ADMIN_JWT)
        .and_then(secret_ref_entry)
    {
        vars.insert("ferrum_edge_dp_admin_jwt_ref".into(), entry);
    }
    vars
}

/// Whether a target's Edge hosts need the Edge database URL: every Edge mode that opens the
/// database (`database`, and `cp` in cp-dp mode). A cp-dp target that runs data planes only
/// (`edge_roles`) never receives it: data planes take their configuration from the control plane
/// over gRPC, and the URL carries the database credentials.
pub fn target_needs_edge_db(eff: &Effective, t: &Target) -> bool {
    match eff.products.edge.mode() {
        EdgeMode::File => false,
        EdgeMode::CpDp => edge_roles(eff, t).0,
        _ => true,
    }
}

/// Whether a target's Edge hosts need the Edge credential `secret` (a `spec.secrets` entry). In
/// cp-dp mode the control plane's admin JWT keys (full and viewer) go only where a control plane
/// runs and the data planes' own key only where a data plane runs, as deployed (`edge_roles`); the
/// other Edge credentials are used by both. A target that runs both resolves both, and the
/// `ferrum_edge` role picks per host.
pub fn target_needs_edge_secret(eff: &Effective, t: &Target, secret: &str) -> bool {
    if eff.products.edge.mode() != EdgeMode::CpDp {
        return true;
    }
    let (cp, dp) = edge_roles(eff, t);
    match secret {
        EDGE_ADMIN_JWT | EDGE_ADMIN_JWT_VIEWER => cp,
        EDGE_DP_ADMIN_JWT => dp,
        _ => true,
    }
}

/// `BASTION_SECRET_*` variables the playbook needs for this target (contract section 4).
pub fn secret_env_names(eff: &Effective, t: &Target) -> Vec<&'static str> {
    secret_env_sources(eff, t)
        .into_iter()
        .map(|(n, _)| n)
        .collect()
}

/// Where each `BASTION_SECRET_*` variable comes from: a `spec.secrets` entry or a database url.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvSource {
    Secret(&'static str),
    DatabaseUrl(String),
}

pub fn secret_env_sources(eff: &Effective, t: &Target) -> Vec<(&'static str, EnvSource)> {
    let used = secretplan::used_secrets(eff);
    let mut out: Vec<(&'static str, EnvSource)> = Vec::new();
    let mut add = |var: &'static str, src: EnvSource| {
        if !out.iter().any(|(v, _)| *v == var) {
            out.push((var, src));
        }
    };
    // Names follow the roles' *_secret_env_names maps: one BASTION_SECRET_<NAME> per stack
    // secret (Foundry FERRUM_JWT_SECRET and Nexus FERRUM_ADMIN_JWT_SECRET read EDGE_ADMIN_JWT).
    if eff.edge_enabled() {
        for (secret, _, var) in EDGE_SECRET_VARS {
            if used.contains(secret)
                && target_needs_edge_secret(eff, t, secret)
                && eff.secrets.get(*secret).and_then(native_ref).is_none()
            {
                add(var, EnvSource::Secret(secret));
            }
        }
        if used.contains(EDGE_DP_ADMIN_JWT)
            && target_needs_edge_secret(eff, t, EDGE_DP_ADMIN_JWT)
            && eff
                .secrets
                .get(EDGE_DP_ADMIN_JWT)
                .and_then(native_ref)
                .is_none()
        {
            add(EDGE_DP_ADMIN_JWT_VAR, EnvSource::Secret(EDGE_DP_ADMIN_JWT));
        }
        if target_needs_edge_db(eff, t)
            && let Some((key, db)) = eff.edge_database()
            && db.url.as_ref().and_then(native_ref).is_none()
            && db.url.is_some()
        {
            add(
                "BASTION_SECRET_EDGE_DB_URL",
                EnvSource::DatabaseUrl(key.to_string()),
            );
        }
    }
    // Foundry and Nexus run beside a control plane in cp-dp mode (BST-3076, BST-3079), never on a
    // target that runs data planes only: their secrets, the control plane's admin key among them,
    // are not resolved for one.
    let portals = eff.products.edge.mode() != EdgeMode::CpDp || edge_roles(eff, t).0;
    let foundry = portals && eff.foundry_enabled();
    let nexus = portals && eff.nexus_enabled();
    if foundry || nexus {
        // Foundry and Nexus have no native reference support: they need the value even
        // when Edge reads it through a reference.
        add(
            "BASTION_SECRET_EDGE_ADMIN_JWT",
            EnvSource::Secret(EDGE_ADMIN_JWT),
        );
    }
    if foundry {
        match eff.products.foundry.auth_mode() {
            crate::model::FoundryAuth::TrustedProxy => add(
                "BASTION_SECRET_FOUNDRY_TRUSTED_PROXY",
                EnvSource::Secret(secretplan::FOUNDRY_TRUSTED_PROXY),
            ),
            crate::model::FoundryAuth::Static => add(
                "BASTION_SECRET_FOUNDRY_BFF_TOKEN",
                EnvSource::Secret(secretplan::FOUNDRY_BFF_TOKEN),
            ),
        }
    }
    if nexus {
        add(
            "BASTION_SECRET_NEXUS_SECRET_KEY",
            EnvSource::Secret(secretplan::NEXUS_SECRET_KEY),
        );
        if used.contains(secretplan::NEXUS_BOOTSTRAP_TOKEN) {
            add(
                "BASTION_SECRET_NEXUS_BOOTSTRAP_TOKEN",
                EnvSource::Secret(secretplan::NEXUS_BOOTSTRAP_TOKEN),
            );
        }
        if used.contains(secretplan::NEXUS_SMTP_PASSWORD) {
            add(
                "BASTION_SECRET_NEXUS_SMTP_PASSWORD",
                EnvSource::Secret(secretplan::NEXUS_SMTP_PASSWORD),
            );
        }
        if used.contains(EDGE_METRICS_BEARER) {
            // Nexus FERRUM_METRICS_BEARER_TOKEN reads the same variable as Edge.
            add(
                "BASTION_SECRET_EDGE_METRICS_BEARER",
                EnvSource::Secret(EDGE_METRICS_BEARER),
            );
        }
        if let Some((key, db)) = eff.nexus_database()
            && db.url.is_some()
        {
            add(
                "BASTION_SECRET_NEXUS_DB_URL",
                EnvSource::DatabaseUrl(key.to_string()),
            );
        }
    }
    out
}
