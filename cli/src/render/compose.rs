//! Compose target (render contract section 2): bundle copy + `bastion.env`.

use super::{Context, RenderedFile, copy_bundle_keep_readme};
use crate::error::{Diagnostic, Result};
use crate::model::{DbEngine, EdgeMode, Effective, Ownership, Target, TlsMode};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const BUNDLE: &str = "containers/compose";
pub const ENV_FILE: &str = "bastion.env";

/// Compose project name: `compose.projectName` (a DNS label) or `<stack>_<env>`. Stack and
/// environment are DNS labels (no `_`), so distinct pairs never share a project, and a default
/// name never equals an explicit one.
pub fn project_name(eff: &Effective, t: &Target) -> String {
    t.compose
        .as_ref()
        .and_then(|c| c.project_name.clone())
        .unwrap_or_else(|| format!("{}_{}", eff.stack(), eff.env.name))
}

/// The private network subnet of a Compose target: `compose.networkSubnet`, or a default derived
/// from the Compose project name. Docker refuses a bridge network whose pool overlaps another one,
/// so a single fixed default would let only one Bastion Compose project run per Docker host.
pub fn network_subnet(eff: &Effective, t: &Target) -> String {
    t.compose
        .as_ref()
        .and_then(|c| c.network_subnet.clone())
        .unwrap_or_else(|| default_network_subnet(&project_name(eff, t)))
}

/// `10.231.<n>.0/24`, `n` from the 32-bit FNV-1a hash of the project name, xor-folded to 8 bits
/// (stable across builds and platforms). Distinct projects can still collide (1 in 256 per pair):
/// `validate` reports collisions between targets of one stack (BST-3084 / BST-3085) and `deploy`
/// names `compose.networkSubnet` when Docker reports an overlapping pool.
pub fn default_network_subnet(project: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in project.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    let n = (h ^ (h >> 8) ^ (h >> 16) ^ (h >> 24)) & 0xff;
    format!("10.231.{n}.0/24")
}

fn uses_managed_postgres(eff: &Effective) -> bool {
    crate::secretplan::needs_managed_postgres(eff)
}

/// Compose profiles in bundle order.
pub fn profiles(eff: &Effective) -> Vec<&'static str> {
    let mut p = Vec::new();
    if eff.edge_enabled() {
        p.push("edge");
    }
    if uses_managed_postgres(eff) {
        p.push("postgres");
    }
    if eff.foundry_enabled() {
        p.push("foundry");
    }
    if eff.nexus_enabled() {
        p.push("nexus");
    }
    p
}

/// Compose services whose health the CLI checks (one-shot `-init` helpers excluded).
pub fn services(eff: &Effective) -> Vec<&'static str> {
    profiles(eff)
}

pub fn nexus_driver(eff: &Effective) -> &'static str {
    match eff.nexus_database().map(|(_, d)| d.engine) {
        Some(DbEngine::Postgres) => "postgres",
        _ => "sqlite",
    }
}

/// Keys of each secret env file (contract section 2), for the README and the executor.
/// Frontend TLS the compose target renders: `generated` (self-signed, kept in the state secret
/// store) or `existing` (certFile + keyFile). cert-manager is refused by validation (BST-3016).
pub fn frontend_tls(eff: &Effective) -> Option<&crate::model::TlsSource> {
    eff.products
        .edge
        .frontend_tls
        .as_ref()
        .filter(|f| matches!(f.mode, TlsMode::Generated | TlsMode::Existing))
}

/// Non-secret env-file value of a `products.edge.admin` setting: `FERRUM_ADMIN_READ_ONLY` (Edge) and
/// the admin JWT audience (`FERRUM_ADMIN_JWT_AUDIENCE` for Edge and Nexus, `FERRUM_JWT_AUDIENCE` for
/// Foundry, which mint their admin tokens with it), as on VM and Kubernetes targets. `None` when the
/// setting is absent or for any other key.
pub fn edge_admin_setting(eff: &Effective, file: &str, key: &str) -> Option<String> {
    let edge = &eff.products.edge;
    let audience = Some(edge.jwt_audience())
        .filter(|a| !a.is_empty())
        .map(str::to_string);
    match (file, key) {
        ("edge.env", "FERRUM_ADMIN_READ_ONLY") => edge
            .admin
            .as_ref()
            .and_then(|a| a.read_only)
            .map(|ro| ro.to_string()),
        ("edge.env", "FERRUM_ADMIN_JWT_AUDIENCE")
        | ("foundry.env", "FERRUM_JWT_AUDIENCE")
        | ("nexus.env", "FERRUM_ADMIN_JWT_AUDIENCE") => audience,
        _ => None,
    }
}

/// Non-secret `nexus.env` value of a `products.nexus.smtp` setting (`NEXUS_SMTP_HOST`, `_PORT`,
/// `_SECURE`, `_USER`, `NEXUS_EMAIL_FROM`), with the VM and Kubernetes defaults: port 587, secure
/// `false`. `None` for any other key (`NEXUS_SMTP_PASSWORD` included) or without SMTP.
pub fn nexus_smtp_setting(eff: &Effective, key: &str) -> Option<String> {
    let sm = eff.products.nexus.smtp.as_ref()?;
    match key {
        "NEXUS_SMTP_HOST" => Some(sm.host.clone()),
        "NEXUS_SMTP_PORT" => Some(sm.port.unwrap_or(587).to_string()),
        "NEXUS_SMTP_SECURE" => Some(sm.secure.unwrap_or(false).to_string()),
        "NEXUS_SMTP_USER" => sm.username.clone().filter(|u| !u.is_empty()),
        "NEXUS_EMAIL_FROM" => Some(sm.from.clone()),
        _ => None,
    }
}

/// Value the rendered README shows for an env-file key: only the non-secret settings above
/// (Edge admin restrictions, Nexus mail relay). Every secret key, `NEXUS_SMTP_PASSWORD` included,
/// gets `None` and is listed by name only.
fn env_file_readme_value(eff: &Effective, file: &str, key: &str) -> Option<String> {
    edge_admin_setting(eff, file, key).or_else(|| match file {
        "nexus.env" => nexus_smtp_setting(eff, key),
        _ => None,
    })
}

pub fn env_file_keys(eff: &Effective) -> BTreeMap<&'static str, Vec<&'static str>> {
    let used = crate::secretplan::used_secrets(eff);
    let mut m: BTreeMap<&'static str, Vec<&'static str>> = BTreeMap::new();
    if eff.edge_enabled() {
        let mut k = Vec::new();
        if used.contains(crate::secretplan::EDGE_ADMIN_JWT) {
            k.push("FERRUM_ADMIN_JWT_SECRET");
        }
        if used.contains(crate::secretplan::EDGE_BASIC_AUTH_HMAC) {
            k.push("FERRUM_BASIC_AUTH_HMAC_SECRET");
        }
        if used.contains(crate::secretplan::EDGE_METRICS_BEARER) {
            k.push("FERRUM_METRICS_BEARER_TOKEN");
        }
        if used.contains(crate::secretplan::EDGE_ADMIN_JWT_VIEWER) {
            k.push("FERRUM_ADMIN_JWT_VIEWER_SECRET");
        }
        if eff.products.edge.mode() == EdgeMode::Database {
            k.push("FERRUM_DB_URL");
        }
        if frontend_tls(eff).is_some() {
            // Inline PEM (the bundle mounts no certificate files; containers/compose/README).
            k.push("FERRUM_FRONTEND_TLS_CERT_SOURCE");
            k.push("FERRUM_FRONTEND_TLS_KEY_SOURCE");
        }
        // Admin API restrictions go to the env files, not bastion.env: a blank or default
        // `environment` entry in the bundle would override a value kept in a hand-written file.
        for key in ["FERRUM_ADMIN_READ_ONLY", "FERRUM_ADMIN_JWT_AUDIENCE"] {
            if edge_admin_setting(eff, "edge.env", key).is_some() {
                k.push(key);
            }
        }
        m.insert("edge.env", k);
    }
    if uses_managed_postgres(eff) {
        m.insert(
            "postgres.env",
            vec![
                "POSTGRES_PASSWORD",
                "POSTGRES_USER",
                "POSTGRES_DB",
                "NEXUS_DB_NAME",
                "NEXUS_DB_PASSWORD",
            ],
        );
    }
    if eff.foundry_enabled() {
        let mut k = vec!["FERRUM_JWT_SECRET", "FERRUM_BFF_AUTH_TOKEN"];
        // The base file runs static auth; the production overlay (applied by hand) switches
        // Foundry to trusted-proxy and reads FERRUM_TRUSTED_PROXY_SECRET from this file.
        if eff
            .secrets
            .contains_key(crate::secretplan::FOUNDRY_TRUSTED_PROXY)
        {
            k.push("FERRUM_TRUSTED_PROXY_SECRET");
        }
        if edge_admin_setting(eff, "foundry.env", "FERRUM_JWT_AUDIENCE").is_some() {
            k.push("FERRUM_JWT_AUDIENCE");
        }
        m.insert("foundry.env", k);
    }
    if eff.nexus_enabled() {
        let mut k = vec!["NEXUS_SECRET_KEY", "FERRUM_ADMIN_JWT_SECRET"];
        if used.contains(crate::secretplan::NEXUS_BOOTSTRAP_TOKEN) {
            k.push("NEXUS_BOOTSTRAP_TOKEN");
        }
        if nexus_driver(eff) == "postgres" {
            k.push("NEXUS_DB_URL");
        }
        if edge_admin_setting(eff, "nexus.env", "FERRUM_ADMIN_JWT_AUDIENCE").is_some() {
            k.push("FERRUM_ADMIN_JWT_AUDIENCE");
        }
        // The mail relay goes to nexus.env, not bastion.env: the bundle cannot leave a variable
        // unset from bastion.env, and a blank `environment` entry would override a relay an
        // operator keeps in nexus.env. VM and Kubernetes defaults apply (nexus_smtp_setting).
        if let Some(sm) = &eff.products.nexus.smtp {
            k.extend(["NEXUS_SMTP_HOST", "NEXUS_SMTP_PORT", "NEXUS_SMTP_SECURE"]);
            // An empty username is no username: Nexus treats a blank NEXUS_SMTP_USER as unset.
            if sm.username.as_deref().is_some_and(|u| !u.is_empty()) {
                k.push("NEXUS_SMTP_USER");
                if used.contains(crate::secretplan::NEXUS_SMTP_PASSWORD) {
                    k.push("NEXUS_SMTP_PASSWORD");
                }
            }
            k.push("NEXUS_EMAIL_FROM");
        }
        m.insert("nexus.env", k);
    }
    m
}

pub fn secrets_dir(ctx: &Context) -> PathBuf {
    if ctx.portable_state_display {
        PathBuf::from(format!("./.bastion/secrets/{}/{}", ctx.stack(), ctx.env()))
    } else {
        ctx.state.secrets_dir(ctx.stack(), ctx.env())
    }
}

/// `bastion.env`: the image ID of the build a local `FERRUM_NEXUS_IMAGE` tag was rendered from.
/// Compose does not read it.
pub const NEXUS_IMAGE_ID: &str = "FERRUM_NEXUS_IMAGE_ID";

/// The `bastion.env` variables (sorted).
pub fn bastion_env(ctx: &Context, t: &Target) -> Result<BTreeMap<String, String>> {
    let eff = ctx.eff;
    let edge = &eff.products.edge;
    let c = t.compose.clone().unwrap_or_default();
    let mut e = BTreeMap::new();
    let mut set = |k: &str, v: String| {
        e.insert(k.to_string(), v);
    };
    set("COMPOSE_PROJECT_NAME", project_name(eff, t));
    set("COMPOSE_PROFILES", profiles(eff).join(","));
    if eff.edge_enabled() && edge.http3() {
        set("COMPOSE_FILE", "compose.yaml:compose.http3.yaml".into());
    }
    set(
        "BASTION_SECRETS_DIR",
        secrets_dir(ctx).display().to_string(),
    );
    set("BASTION_STACK", eff.stack().to_string());
    set("BASTION_ENVIRONMENT", eff.env.name.clone());
    set("BASTION_TARGET", t.name.clone());
    set(
        "BASTION_BIND_ADDRESS",
        c.bind_address.clone().unwrap_or_else(|| "127.0.0.1".into()),
    );
    set("BASTION_NETWORK_SUBNET", network_subnet(eff, t));
    if eff.edge_enabled() {
        set("FERRUM_EDGE_IMAGE", ctx.edge_image()?.pinned());
        set(
            "FERRUM_EDGE_MODE",
            if edge.mode() == EdgeMode::Database {
                "database"
            } else {
                "file"
            }
            .into(),
        );
        set("FERRUM_EDGE_NAMESPACE", edge.namespace().to_string());
        set("FERRUM_EDGE_LOG_LEVEL", edge.log_level().to_string());
        set(
            "FERRUM_EDGE_HTTP_PORT",
            c.ports.proxy_http.unwrap_or(8000).to_string(),
        );
        set(
            "FERRUM_EDGE_HTTPS_PORT",
            c.ports.proxy_https.unwrap_or(8443).to_string(),
        );
        set(
            "FERRUM_EDGE_ADMIN_PORT",
            c.ports.admin.unwrap_or(9000).to_string(),
        );
        set("FERRUM_EDGE_ENABLE_HTTP3", edge.http3().to_string());
        // Edge FERRUM_BACKEND_ALLOW_IPS; unset keeps the bundle default (`both`, Edge's own).
        if let Some(ips) = &edge.backend_allow_ips {
            set("FERRUM_EDGE_BACKEND_ALLOW_IPS", ips.clone());
        }
        if edge.mode() == EdgeMode::File
            && let Some(p) = ctx.edge_config_display_path()
        {
            set("FERRUM_EDGE_CONFIG_FILE", p.display().to_string());
        }
    }
    if eff.foundry_enabled() {
        set(
            "FERRUM_FOUNDRY_IMAGE",
            ctx.product_image("foundry")?.pinned(),
        );
        set(
            "FERRUM_FOUNDRY_PORT",
            c.ports.foundry.unwrap_or(3000).to_string(),
        );
    }
    if eff.nexus_enabled() {
        let (image, id) = ctx.nexus_image_and_id(true)?;
        // A local tag can move. Its build's image ID goes with it, for the check before `up`.
        if !image.contains("@sha256:")
            && let Some(id) = id
        {
            set(NEXUS_IMAGE_ID, id);
        }
        set("FERRUM_NEXUS_IMAGE", image);
        let port = c.ports.nexus.unwrap_or(8787);
        set("FERRUM_NEXUS_PORT", port.to_string());
        set(
            "FERRUM_NEXUS_PUBLIC_URL",
            eff.products
                .nexus
                .public_url()
                .unwrap_or_else(|| format!("http://127.0.0.1:{port}")),
        );
        set("FERRUM_NEXUS_DB_DRIVER", nexus_driver(eff).into());
        // Nexus NEXUS_ALLOW_PRIVATE_UPSTREAMS; unset keeps the bundle's evaluation default `true`.
        if let Some(allow) = eff.products.nexus.allow_private_upstreams {
            set("FERRUM_NEXUS_ALLOW_PRIVATE_UPSTREAMS", allow.to_string());
        }
    }
    if uses_managed_postgres(eff) || eff.edge_enabled() {
        // edge-init (always) and postgres share this image.
        set("POSTGRES_IMAGE", ctx.dependency_image("postgres")?.pinned());
    }
    Ok(e)
}

fn env_line(k: &str, v: &str) -> String {
    if v.chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:@,=+%".contains(c))
    {
        format!("{k}={v}\n")
    } else if !v.contains('\'') && !v.contains('\n') && !v.contains('\r') {
        format!("{k}='{v}'\n")
    } else {
        // Double-quoted Compose dotenv preserves apostrophes and prevents `$` interpolation.
        let mut out = String::with_capacity(v.len() + 4);
        for c in v.chars() {
            match c {
                '\\' => out.push_str(r"\\"),
                '"' => out.push_str(r#"\""#),
                '$' => out.push_str(r"\$"),
                '\n' => out.push_str(r"\n"),
                '\r' => out.push_str(r"\r"),
                _ => out.push(c),
            }
        }
        format!("{k}=\"{out}\"\n")
    }
}

/// The bundle's Compose files name the third-party images of the current suite (their defaults,
/// and the images of the production overlay). A stack on another suite gets the ones it locked
/// (ADR-0012). Returns whether a file changed; one that names the locked images stays as shipped.
fn lock_third_party_images(ctx: &Context, files: &mut [RenderedFile]) -> bool {
    let Some(current) = ctx.catalog.current_suite() else {
        return false;
    };
    let moves: Vec<(&str, &str)> = ctx
        .catalog
        .suite_images(current)
        .iter()
        .filter_map(|i| Some((i.reference.as_str(), ctx.lock.dependency_reference(&i.id)?)))
        .filter(|(bundled, locked)| bundled != locked)
        .collect();
    let mut changed = false;
    for f in files.iter_mut() {
        if !(f.path.starts_with("compose") && f.path.ends_with(".yaml")) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&f.contents) else {
            continue;
        };
        let new = moves.iter().fold(text.to_string(), |t, (bundled, locked)| {
            t.replace(bundled, locked)
        });
        if new != text {
            f.contents = new.into_bytes();
            changed = true;
        }
    }
    changed
}

pub fn render(ctx: &Context, t: &Target) -> Result<(Vec<RenderedFile>, Vec<Diagnostic>, String)> {
    let eff = ctx.eff;
    let mut files = copy_bundle_keep_readme(BUNDLE, "");
    let repinned = lock_third_party_images(ctx, &mut files);
    let mut diags = Vec::new();
    if files.is_empty() {
        diags.push(
            Diagnostic::warning("BST-4103", "the compose bundle (containers/compose) is not embedded in this build; only parameter files were rendered")
                .target(&t.name),
        );
    }
    let env = bastion_env(ctx, t)?;
    let mut text = ctx.header(&t.name);
    for (k, v) in &env {
        text.push_str(&env_line(k, v));
    }
    files.push(RenderedFile::generated(ENV_FILE, text));

    // README
    let sd = secrets_dir(ctx);
    let project = project_name(eff, t);
    let mut r = format!(
        "# {stack}/{env}/{target} (compose)\n\nGenerated by ferrum-bastion {ver} for suite `{suite}`, profile `{profile}`.\nLock digest: `{lock}`.\n\n",
        stack = ctx.stack(),
        env = ctx.env(),
        target = t.name,
        ver = crate::lock::BASTION_VERSION,
        suite = eff.suite,
        profile = eff.profile,
        lock = ctx.lock.digest()
    );
    let note = if repinned {
        "; its third-party images are the ones the lock pins"
    } else {
        ""
    };
    r.push_str(&format!("## Files\n\n| File | Origin |\n|---|---|\n| `bastion.env` | generated: non-secret parameters (render contract section 2) |\n| `compose*.yaml`, `config/` | bundle `containers/compose`, copied verbatim{note} |\n| `README.bundle.md` | the bundle's own README (manual operation) |\n| `bastion.render.json` | sha256 of every file |\n\n"));
    r.push_str(&format!(
        "## Secrets\n\nSecret values are never written here. They live in `{}` (directory mode 0700, files 0600):\n\n| File | Keys |\n|---|---|\n",
        sd.display()
    ));
    for (f, keys) in env_file_keys(eff) {
        r.push_str(&format!(
            "| `{f}` | {} |\n",
            keys.iter()
                // Non-secret settings carry their value, quoted as the CLI writes it, so a
                // hand-applied bundle keeps them.
                .map(|k| {
                    match env_file_readme_value(eff, f, k)
                        .and_then(|v| crate::secrets::env_file_line(k, &v).ok())
                    {
                        Some(line) => format!("`{}`", line.trim_end()),
                        None => format!("`{k}`"),
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    r.push_str(&format!(
        "\n`ferrum-bastion deploy` creates them from `spec.secrets`; to run without Bastion create them by hand\n(see `README.bundle.md`).\n\n## Apply without Bastion\n\nFrom this directory:\n\n```sh\ndocker compose --project-directory . --env-file bastion.env up -d --wait --remove-orphans\ndocker compose --project-directory . --env-file bastion.env ps\n```\n\nRemove (named volumes are kept unless you add `-v`):\n\n```sh\ndocker compose --project-directory . --env-file bastion.env down\n```\n\nCompose project: `{project}`. Profiles: `{profiles}`.\n",
        profiles = profiles(eff).join(","),
    ));
    if eff.foundry_enabled() || eff.nexus_enabled() {
        r.push_str("\nFoundry and Nexus on compose are evaluation deployments (static Foundry auth, plaintext admin on the private network).\n");
    }
    Ok((files, diags, r))
}

/// Managed PostgreSQL URL inside the compose network (contract section 2, bundle README).
/// `NEXUS_DB_NAME` in `postgres.env`: `postgres-init` creates the Nexus role AND database
/// under this name (bundle `config/postgres/nexus-init.sql`).
pub const NEXUS_DB_NAME: &str = "nexus";

pub fn managed_db_url(product: &str, password: &str) -> String {
    let enc = crate::util::percent_encode_userinfo(password);
    match product {
        "nexus" => format!("postgres://{NEXUS_DB_NAME}:{enc}@postgres:5432/{NEXUS_DB_NAME}"),
        _ => format!("postgres://ferrum:{enc}@postgres:5432/ferrum?sslmode=disable"),
    }
}

/// Whether a database is the compose-managed PostgreSQL service.
pub fn is_managed_postgres(eff: &Effective, db_key: &str) -> bool {
    eff.databases
        .get(db_key)
        .is_some_and(|d| d.ownership == Ownership::Managed && d.engine == DbEngine::Postgres)
}

#[cfg(test)]
mod tests {
    use super::default_network_subnet;

    #[test]
    fn default_subnet_is_derived_from_the_project_name() {
        // Stable values: a change here moves every existing deployment to a new network.
        assert_eq!(default_network_subnet("demo_dev"), "10.231.56.0/24");
        assert_eq!(default_network_subnet("h3demo_dev"), "10.231.173.0/24");
        assert_eq!(default_network_subnet("demo_qa"), "10.231.228.0/24");
        // The getting-started guide's two stacks (and two environments of one stack) differ.
        assert_ne!(
            default_network_subnet("demo_dev"),
            default_network_subnet("h3demo_dev")
        );
        assert_ne!(
            default_network_subnet("demo_dev"),
            default_network_subnet("demo_qa")
        );
    }
}
