//! Semantic validation: every rule has a stable code (`BST-xxxx`), a category deciding the
//! exit code, a message and a fix hint. Rules run on the effective (merged) configuration
//! of each environment. See `cli/README.md` for the rule table.

use crate::catalog::Catalog;
use crate::error::{Category, Diagnostic};
use crate::load::{self, LoadedStack};
use crate::model::{
    DbEngine, EdgeMode, Effective, FoundryAuth, InfraOwnership, Ownership, Role, SecretRef,
    TargetType, TlsMode,
};
use crate::secretplan::{self, used_secrets};
use std::collections::{BTreeMap, BTreeSet};

/// Return the Nexus database name when Nexus is enabled against a shared external
/// (`ownership: referenced`) non-SQLite database. SQLite is target-local storage (each Compose,
/// Kubernetes, or VM target owns its own local file or PVC) even when declared with
/// `ownership: referenced`.
pub fn nexus_referenced_shared_db(eff: &Effective) -> Option<&str> {
    if !eff.nexus_enabled() {
        return None;
    }
    let db = eff.products.nexus.database.as_deref()?;
    eff.databases
        .get(db)
        .filter(|d| d.ownership == Ownership::Referenced && d.engine != DbEngine::Sqlite)
        .map(|_| db)
}

/// Environment variable names Bastion itself sets on Edge (chart first-class values plus
/// variables rendered from dedicated stack fields). `edge.env` may not set them.
pub const RESERVED_EDGE_ENV: &[&str] = &[
    // ferrum-gateway chart reserved set (charts/ferrum-gateway/templates/_helpers.tpl)
    "FERRUM_MODE",
    "FERRUM_NAMESPACE",
    "FERRUM_DB_TYPE",
    "FERRUM_DB_URL",
    "FERRUM_ADMIN_JWT_SECRET",
    "FERRUM_CP_DP_GRPC_JWT_SECRET",
    "FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT",
    "FERRUM_DP_CP_GRPC_URLS",
    "FERRUM_DP_CP_FAILOVER_PRIMARY_RETRY_SECS",
    "FERRUM_DP_CONFIG_MAX_STALE_SECONDS",
    "FERRUM_DP_CONFIG_STALE_ACTION",
    "FERRUM_CP_GRPC_LISTEN_ADDR",
    "FERRUM_CP_NAMESPACES",
    "FERRUM_CP_REQUIRE_NAMESPACE_CLAIM",
    "FERRUM_CP_DP_GRPC_TRUST_BUNDLE_PATH",
    "FERRUM_CP_DP_GRPC_JWT_KEY_ID",
    "FERRUM_FILE_CONFIG_PATH",
    "FERRUM_PROXY_HTTP_PORT",
    "FERRUM_PROXY_HTTPS_PORT",
    "FERRUM_ADMIN_HTTP_PORT",
    "FERRUM_ADMIN_HTTPS_PORT",
    "FERRUM_ADMIN_BIND_ADDRESS",
    "FERRUM_ADMIN_ALLOWED_CIDRS",
    "FERRUM_ALLOW_INSECURE_ADMIN_HTTP",
    "FERRUM_METRICS_BEARER_TOKEN",
    "FERRUM_METRICS_ALLOWED_CIDRS",
    "FERRUM_SHUTDOWN_DRAIN_SECONDS",
    "FERRUM_SHUTDOWN_PREDRAIN_SECONDS",
    "FERRUM_FRONTEND_TLS_CERT_PATH",
    "FERRUM_FRONTEND_TLS_KEY_PATH",
    "FERRUM_FRONTEND_TLS_CLIENT_CA_BUNDLE_PATH",
    "FERRUM_ADMIN_TLS_CERT_PATH",
    "FERRUM_ADMIN_TLS_KEY_PATH",
    "FERRUM_ADMIN_TLS_CLIENT_CA_BUNDLE_PATH",
    "FERRUM_BACKEND_TLS_CLIENT_CERT_PATH",
    "FERRUM_BACKEND_TLS_CLIENT_KEY_PATH",
    "FERRUM_CP_GRPC_TLS_CERT_PATH",
    "FERRUM_CP_GRPC_TLS_KEY_PATH",
    "FERRUM_CP_GRPC_TLS_CLIENT_CA_PATH",
    "FERRUM_DP_GRPC_TLS_CA_CERT_PATH",
    "FERRUM_DP_GRPC_TLS_CLIENT_CERT_PATH",
    "FERRUM_DP_GRPC_TLS_CLIENT_KEY_PATH",
    "FERRUM_K8S_CONTROLLER_ENABLED",
    "FERRUM_K8S_POD_DISCOVERY_ENABLED",
    "FERRUM_ADMIN_REQUIRE_NAMESPACE_CLAIM",
    // rendered by Bastion from dedicated stack fields
    "FERRUM_LOG_LEVEL",
    "FERRUM_BACKEND_ALLOW_IPS",
    "FERRUM_ENABLE_HTTP3",
    "FERRUM_BASIC_AUTH_HMAC_SECRET",
    "FERRUM_ADMIN_JWT_AUDIENCE",
    "FERRUM_ADMIN_READ_ONLY",
    "FERRUM_ADMIN_JWT_VIEWER_SECRET",
];

const SECRET_SUFFIXES: &[&str] = &["_FILE", "_VAULT", "_AWS", "_AZURE", "_GCP", "_SECRET"];

/// Why an `edge.env` key is refused, if it is.
pub fn edge_env_violation(name: &str) -> Option<String> {
    if RESERVED_EDGE_ENV.contains(&name) {
        return Some(format!(
            "{name} is set by Bastion from a dedicated stack field"
        ));
    }
    if let Some(sfx) = SECRET_SUFFIXES.iter().find(|s| name.ends_with(*s)) {
        return Some(format!(
            "{name} ends in {sfx}: secret material and secret sources must come from `spec.secrets`"
        ));
    }
    let segments: Vec<&str> = name.split('_').collect();
    let secretish = [
        "SECRET",
        "SECRETS",
        "PASSWORD",
        "PASSWD",
        "TOKEN",
        "TOKENS",
        "KEY",
        "APIKEY",
        "CREDENTIAL",
        "CREDENTIALS",
    ];
    if let Some(seg) = segments.iter().find(|s| secretish.contains(s)) {
        return Some(format!(
            "{name} names secret material ({seg}); put it in a secret store, not in edge.env"
        ));
    }
    None
}

/// Validate the whole stack: stack-level rules plus every environment (or only `only_env`).
pub fn validate_stack(
    loaded: &LoadedStack,
    catalog: &Catalog,
    only_env: Option<&str>,
) -> Vec<Diagnostic> {
    validate_stack_with(
        loaded,
        catalog,
        only_env,
        &mut load::Effectives::new(loaded, catalog),
    )
}

/// [`validate_stack`], leaving the effective configurations it built in `effectives` (of the same
/// stack and catalog) for the caller to use.
pub fn validate_stack_with(
    loaded: &LoadedStack,
    catalog: &Catalog,
    only_env: Option<&str>,
    effectives: &mut load::Effectives,
) -> Vec<Diagnostic> {
    let mut out = load::structural_diagnostics(loaded);
    out.extend(stack_rules(loaded, catalog));
    compose_subnet_rules(loaded, only_env, effectives, &mut out);
    let names: Vec<String> = match only_env {
        Some(e) => vec![e.to_string()],
        None => loaded
            .stack
            .spec
            .environments
            .iter()
            .map(|e| e.name.clone())
            .collect(),
    };
    for name in names {
        match effectives.get(&name) {
            Ok(eff) => out.extend(env_rules(loaded, catalog, eff)),
            Err(e) => {
                if e.diagnostics.is_empty() {
                    out.push(
                        Diagnostic::error(&e.code, Category::Validation, e.message.clone())
                            .env(&name),
                    );
                } else {
                    out.extend(e.diagnostics.iter().cloned());
                }
            }
        }
    }
    out
}

/// Rules independent of the environment.
pub fn stack_rules(loaded: &LoadedStack, catalog: &Catalog) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let spec = &loaded.stack.spec;
    match catalog.suite(&spec.suite) {
        None => out.push(
            Diagnostic::error(
                "BST-2001",
                Category::Compatibility,
                format!(
                    "suite release '{}' is not in the catalog of this Bastion build",
                    spec.suite
                ),
            )
            .path("/spec/suite")
            .hint(format!(
                "known suites: {}",
                catalog
                    .suites
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        ),
        Some(suite) => {
            if suite
                .spec
                .support_status
                .as_deref()
                .is_some_and(|s| s != "supported")
            {
                out.push(Diagnostic::warning(
                    "BST-2003",
                    format!(
                        "suite {} has support status '{}'",
                        spec.suite,
                        suite.spec.support_status.clone().unwrap_or_default()
                    ),
                ));
            }
            for product in [
                "edge",
                "foundry",
                "nexus",
                "gitforgeops",
                "anvil",
                "alloy",
                "migration",
            ] {
                if suite.spec.products.contains_key(product)
                    && catalog.product_version(suite, product).is_none()
                {
                    out.push(
                        Diagnostic::error(
                            "BST-2002",
                            Category::Compatibility,
                            format!(
                                "suite {} pins {product} {} but the catalog has no such version",
                                spec.suite,
                                suite
                                    .spec
                                    .products
                                    .get(product)
                                    .cloned()
                                    .unwrap_or_default()
                            ),
                        )
                        .path("/spec/suite"),
                    );
                }
            }
        }
    }
    match catalog.profiles.get(&spec.profile) {
        None => out.push(
            Diagnostic::error("BST-2010", Category::Compatibility, format!("profile '{}' is not in the catalog", spec.profile))
                .path("/spec/profile"),
        ),
        Some(p) => match p.metadata.status.as_str() {
            "planned" | "unsupported" => out.push(
                Diagnostic::error(
                    "BST-2010",
                    Category::Compatibility,
                    format!("profile '{}' has status '{}' (ADR-0009) and cannot be deployed", spec.profile, p.metadata.status),
                )
                .path("/spec/profile")
                .hint(p.spec.limitations.first().cloned().unwrap_or_else(|| "choose another profile".into())),
            ),
            "experimental" => out.push(
                Diagnostic::warning(
                    "BST-2011",
                    format!("profile '{}' is experimental (ADR-0009): static validation only, never applied in CI", spec.profile),
                )
                .path("/spec/profile"),
            ),
            _ => {}
        },
    }
    for (i, e) in spec.environments.iter().enumerate() {
        if let Some(src) = &e.promotes_from
            && (src == &e.name || !spec.environments.iter().any(|x| &x.name == src))
        {
            out.push(
                    Diagnostic::error(
                        "BST-3081",
                        Category::Validation,
                        format!("environment '{}' promotesFrom '{src}', which is not another defined environment", e.name),
                    )
                    .env(&e.name)
                    .path(format!("/spec/environments/{i}/promotesFrom")),
                );
        }
        // The lockfile pins one Nexus image for the stack (products.nexus.image of the stack
        // spec): a per-environment image would be locked and deployed nowhere, so refuse it.
        if e.overrides
            .as_ref()
            .and_then(|o| o.pointer("/products/nexus/image"))
            .is_some()
        {
            out.push(
                Diagnostic::error(
                    "BST-3026",
                    Category::Validation,
                    format!(
                        "environment '{}' overrides products.nexus.image: the Nexus image is locked once per stack and cannot differ between environments",
                        e.name
                    ),
                )
                .env(&e.name)
                .path(format!("/spec/environments/{i}/overrides/products/nexus/image"))
                .hint("set products.nexus.image in the stack spec only, then re-lock"),
            );
        }
        if let Some(parent) = &e.inherits
            && !spec.environments.iter().any(|x| &x.name == parent)
        {
            out.push(
                Diagnostic::error(
                    "BST-1011",
                    Category::Validation,
                    format!(
                        "environment '{}' inherits unknown environment '{parent}'",
                        e.name
                    ),
                )
                .env(&e.name)
                .path(format!("/spec/environments/{i}/inherits")),
            );
        }
    }
    // One state per target: destroy establishes a state's owner from the stack and environment
    // it records, so two targets must never select the same remote state.
    let mut states: Vec<(String, String, String)> = Vec::new();
    for (i, e) in spec.environments.iter().enumerate() {
        for (j, t) in e.targets.iter().enumerate() {
            let Some(loc) = t
                .managed_infra()
                .and_then(|i| i.backend.as_ref())
                .and_then(crate::render::infra::remote_state_location)
            else {
                continue;
            };
            if let Some((env, target, _)) = states.iter().find(|(_, _, l)| *l == loc) {
                out.push(
                    Diagnostic::error(
                        "BST-3025",
                        Category::Validation,
                        format!(
                            "target {} and target {target} of environment {env} select the same remote state ({loc}): each target needs its own state",
                            t.name
                        ),
                    )
                    .env(&e.name)
                    .target(&t.name)
                    .path(format!(
                        "/spec/environments/{i}/targets/{j}/infrastructure/backend/config"
                    ))
                    .hint("give each target its own key (s3, azurerm) or prefix (gcs); Bastion runs OpenTofu in the default workspace, where workspace_key_prefix does not apply"),
                );
            } else {
                states.push((e.name.clone(), t.name.clone(), loc));
            }
        }
    }
    out
}

/// Compose targets of one stack whose private networks would overlap. Docker refuses to create a
/// bridge network whose pool overlaps an existing one, so the second project fails at `up`
/// (`Pool overlaps with other one on this address space`). Targets of one environment are
/// deployed to the same Docker daemon (error, BST-3084); other environments may use another
/// daemon (`DOCKER_HOST` / Docker context), so a collision across environments is a warning
/// (BST-3085). Targets sharing a project name are BST-3063's concern, not this rule's. With
/// `only_env`, only pairs involving that environment are reported.
fn compose_subnet_rules(
    loaded: &LoadedStack,
    only_env: Option<&str>,
    effectives: &mut load::Effectives,
    out: &mut Vec<Diagnostic>,
) {
    // (env index, env name, target index, target name, project, subnet)
    let mut seen: Vec<(usize, String, usize, String, String, String)> = Vec::new();
    for (i, e) in loaded.stack.spec.environments.iter().enumerate() {
        // Targets are never merged or overridden: an environment without a Compose target has
        // nothing to compare.
        let has_compose = loaded
            .environment(&e.name)
            .is_ok_and(|e| e.targets.iter().any(|t| t.kind == TargetType::Compose));
        if !has_compose {
            continue;
        }
        let Ok(eff) = effectives.get(&e.name) else {
            continue;
        };
        for (j, t) in eff.env.targets.iter().enumerate() {
            if t.kind != TargetType::Compose {
                continue;
            }
            let project = crate::render::compose::project_name(eff, t);
            let subnet = crate::render::compose::network_subnet(eff, t);
            for (oi, oenv, _, otarget, oproject, osubnet) in &seen {
                let in_scope = only_env.is_none_or(|x| x == e.name || x == oenv);
                // Same project in one environment is BST-3063's; across environments it is a
                // collision like any other.
                let same_project_here = *oi == i && *oproject == project;
                if !in_scope || same_project_here || !cidrs_overlap(osubnet, &subnet) {
                    continue;
                }
                let msg = format!(
                    "compose target '{}' (project {project}, network {subnet}) and target '{otarget}' of environment {oenv} (project {oproject}, network {osubnet}) have overlapping private networks",
                    t.name
                );
                let hint = "set a distinct compose.networkSubnet on one of them (for example 10.232.0.0/24)";
                let d = if *oi == i {
                    Diagnostic::error("BST-3084", Category::Validation, msg)
                } else {
                    Diagnostic::warning(
                        "BST-3085",
                        format!("{msg}; they cannot run on the same Docker host"),
                    )
                };
                out.push(
                    d.env(&e.name)
                        .target(&t.name)
                        .path(format!(
                            "/spec/environments/{i}/targets/{j}/compose/networkSubnet"
                        ))
                        .hint(hint),
                );
            }
            seen.push((i, e.name.clone(), j, t.name.clone(), project, subnet));
        }
    }
}

/// A CIDR as (family, address as u128 left-aligned, prefix length).
fn parse_cidr(c: &str) -> Option<(u8, u128, u32)> {
    let (addr, len) = c.split_once('/')?;
    let len: u32 = len.parse().ok()?;
    match addr.parse::<std::net::IpAddr>().ok()? {
        std::net::IpAddr::V4(v) => (len <= 32).then_some((4, u128::from(u32::from(v)) << 96, len)),
        std::net::IpAddr::V6(v) => (len <= 128).then_some((6, u128::from(v), len)),
    }
}

/// Whether two CIDRs name the same network (same family, prefix length and network bits);
/// anything that does not parse is compared as text.
pub fn cidrs_equal(a: &str, b: &str) -> bool {
    match (parse_cidr(a), parse_cidr(b)) {
        (Some((fa, x, lx)), Some((fb, y, ly))) => {
            let mask = if lx == 0 { 0 } else { u128::MAX << (128 - lx) };
            fa == fb && lx == ly && x & mask == y & mask
        }
        _ => a == b,
    }
}

/// Whether two CIDRs overlap. IPv4 and IPv6 ranges are compared by network bits (an IPv4 and an
/// IPv6 range never overlap); anything that does not parse as a CIDR is compared as text (equal
/// means overlapping).
fn cidrs_overlap(a: &str, b: &str) -> bool {
    match (parse_cidr(a), parse_cidr(b)) {
        (Some((fa, x, lx)), Some((fb, y, ly))) => {
            let len = lx.min(ly);
            let mask = if len == 0 {
                0
            } else {
                u128::MAX << (128 - len)
            };
            fa == fb && x & mask == y & mask
        }
        _ => a == b,
    }
}

fn env_index(loaded: &LoadedStack, env: &str) -> usize {
    loaded
        .stack
        .spec
        .environments
        .iter()
        .position(|e| e.name == env)
        .unwrap_or(0)
}

/// Whether two secret references name the same value: equal references, or `externalSecret`
/// references that differ only in spelling the default `storeKind`.
fn same_secret_source(a: &SecretRef, b: &SecretRef) -> bool {
    match (a, b) {
        (SecretRef::ExternalSecret(x), SecretRef::ExternalSecret(y)) => {
            x.store_name == y.store_name
                && x.store_kind() == y.store_kind()
                && x.remote_key == y.remote_key
                && x.property == y.property
        }
        _ => a == b,
    }
}

/// Rules evaluated on one environment's effective configuration.
pub fn env_rules(loaded: &LoadedStack, catalog: &Catalog, eff: &Effective) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = Vec::new();
    let env = &eff.env.name;
    let ei = env_index(loaded, env);
    let envp = format!("/spec/environments/{ei}");
    let protected = eff.protected();
    let edge = &eff.products.edge;
    let mode = edge.mode();
    let profile = catalog.profiles.get(&eff.profile);
    let mut push = |d: Diagnostic| out.push(d.env(env));

    // --- profile / provider qualification -------------------------------------------------
    for (ti, t) in eff.env.targets.iter().enumerate() {
        let tp = format!("{envp}/targets/{ti}");
        if let Some(p) = profile
            && !p
                .spec
                .supported_targets
                .iter()
                .any(|x| x == t.kind.as_str())
        {
            push(
                Diagnostic::error(
                    "BST-2012",
                    Category::Compatibility,
                    format!(
                        "profile '{}' does not support {} targets",
                        eff.profile,
                        t.kind.as_str()
                    ),
                )
                .target(&t.name)
                .path(format!("{tp}/type"))
                .hint(format!(
                    "supported target types: {}",
                    p.spec.supported_targets.join(", ")
                )),
            );
        }
        match catalog.target_status(t.kind.as_str()).map(|s| s.status.as_str()) {
            Some("planned") | Some("unsupported") | None => push(
                Diagnostic::error("BST-2013", Category::Compatibility, format!("target type {} is not qualified for deployment", t.kind.as_str()))
                    .target(&t.name)
                    .path(format!("{tp}/type")),
            ),
            Some("experimental") => push(
                Diagnostic::warning("BST-2014", format!("target type {} is experimental (ADR-0009): artifacts pass static validation only", t.kind.as_str()))
                    .target(&t.name),
            ),
            _ => {}
        }
        if let Some(infra) = &t.infrastructure {
            let ip = format!("{tp}/infrastructure");
            match catalog.infra_status(&infra.provider) {
                None => push(
                    Diagnostic::error(
                        "BST-2015",
                        Category::Compatibility,
                        format!(
                            "infrastructure provider '{}' is not in the catalog",
                            infra.provider
                        ),
                    )
                    .target(&t.name)
                    .path(format!("{ip}/provider")),
                ),
                Some(p) if p.status == "planned" || p.status == "unsupported" => push(
                    Diagnostic::error(
                        "BST-2015",
                        Category::Compatibility,
                        format!(
                            "infrastructure provider '{}' has status '{}'",
                            infra.provider, p.status
                        ),
                    )
                    .target(&t.name)
                    .path(format!("{ip}/provider")),
                ),
                Some(p) => {
                    if p.status == "experimental" {
                        push(
                            Diagnostic::warning(
                                "BST-2014",
                                format!(
                                    "infrastructure provider '{}' is experimental (ADR-0009)",
                                    infra.provider
                                ),
                            )
                            .target(&t.name),
                        );
                    }
                    if let Some(bp) = &infra.blueprint
                        && !p.blueprints.iter().any(|b| b == bp)
                    {
                        push(
                            Diagnostic::error(
                                "BST-2016",
                                Category::Compatibility,
                                format!(
                                    "blueprint '{bp}' is not a {} blueprint in the catalog",
                                    infra.provider
                                ),
                            )
                            .target(&t.name)
                            .path(format!("{ip}/blueprint"))
                            .hint(format!(
                                "{} blueprints: {}",
                                infra.provider,
                                p.blueprints.join(", ")
                            )),
                        );
                    }
                }
            }
            if let Some(serde_json::Value::Object(vars)) = &infra.variables {
                for k in vars.keys() {
                    if crate::render::infra::COMMON_VARIABLES.contains(&k.as_str()) {
                        push(
                            Diagnostic::error(
                                "BST-3093",
                                Category::Validation,
                                format!("infrastructure.variables.{k} is a common blueprint variable set by Bastion"),
                            )
                            .target(&t.name)
                            .path(format!("{ip}/variables/{k}"))
                            .hint("remove it; Bastion derives it from the stack (render contract section 5)"),
                        );
                    }
                }
            }
            // A blueprint that installs Edge takes its mode and file-mode resources document
            // from products.edge (render contract section 5).
            if let Some(b) = crate::render::infra::edge_binding(eff, t) {
                let vars = infra
                    .variables
                    .as_ref()
                    .and_then(serde_json::Value::as_object);
                let set = |k: &str| vars.and_then(|v| v.get(k));
                let res = crate::render::infra::RESOURCES_VARIABLE;
                if b.resources && set(res).is_some() {
                    push(
                        Diagnostic::error(
                            "BST-3019",
                            Category::Validation,
                            format!("infrastructure.variables.{res} and products.edge.configFile both supply the Edge resources document"),
                        )
                        .target(&t.name)
                        .path(format!("{ip}/variables/{res}"))
                        .hint(format!("remove infrastructure.variables.{res}: Bastion passes the content of products.edge.configFile as {res}")),
                    );
                }
                let mode = eff.products.edge.mode().as_str();
                let mv = b.mode_variable;
                match (b.mode, set(mv)) {
                    (None, _) => push(
                        Diagnostic::error(
                            "BST-3021",
                            Category::Validation,
                            format!("blueprint {} installs Edge as file, database or dp only; it cannot run this {} target in {mode} mode", infra.blueprint.as_deref().unwrap_or_default(), t.role().as_str()),
                        )
                        .target(&t.name)
                        .path(format!("{tp}/role"))
                        .hint("give the blueprint-installed target role: data-plane, or run the control plane on another target"),
                    ),
                    (Some(want), Some(v)) if v.as_str() != Some(want) => push(
                        Diagnostic::error(
                            "BST-3021",
                            Category::Validation,
                            format!("infrastructure.variables.{mv} is {v}, but products.edge.mode {mode} needs {want:?}"),
                        )
                        .target(&t.name)
                        .path(format!("{ip}/variables/{mv}"))
                        .hint(format!("remove infrastructure.variables.{mv}: Bastion sets it from products.edge.mode")),
                    ),
                    _ => {}
                }
            }
            if infra.ownership == InfraOwnership::Managed && infra.blueprint.is_none() {
                push(
                    Diagnostic::error(
                        "BST-3090",
                        Category::Validation,
                        "infrastructure with ownership managed needs a blueprint",
                    )
                    .target(&t.name)
                    .path(format!("{ip}/blueprint")),
                );
            }
            if let Some(b) = &infra.backend {
                use crate::render::infra::{BackendKeyProblem, backend_key_problems};
                for problem in backend_key_problems(&b.kind, &b.config) {
                    let d = match &problem {
                        BackendKeyProblem::Credential(k) => Diagnostic::error(
                            "BST-3023",
                            Category::Validation,
                            format!(
                                "infrastructure.backend.config.{k} is a credential: backend.tf is a generated file that is shared and committed, so Bastion never writes credentials into it"
                            ),
                        )
                        .path(format!("{ip}/backend/config/{k}"))
                        .hint(format!(
                            "remove it and authenticate the {} backend natively (profile or role, OIDC, managed identity, application default credentials, or the provider's environment variables)",
                            b.kind
                        )),
                        BackendKeyProblem::Unsupported(k) => Diagnostic::error(
                            "BST-3024",
                            Category::Validation,
                            format!(
                                "infrastructure.backend.config.{k} is not a supported non-secret parameter of the {} backend",
                                b.kind
                            ),
                        )
                        .path(format!("{ip}/backend/config/{k}"))
                        .hint(format!(
                            "supported: {}",
                            crate::render::infra::backend_allowed_keys(&b.kind).join(", ")
                        )),
                    };
                    push(d.target(&t.name));
                }
                for (k, v) in &b.config {
                    let is_string_list_key =
                        b.kind == "gcs" && k == "impersonate_service_account_delegates";
                    if is_string_list_key {
                        let valid_list = v.as_array().is_some_and(|items| {
                            items
                                .iter()
                                .all(|item| item.as_str().is_some_and(|s| !s.trim().is_empty()))
                        });
                        if !valid_list {
                            push(
                                Diagnostic::error(
                                    "BST-3024",
                                    Category::Validation,
                                    format!(
                                        "infrastructure.backend.config.{k} must be a list of non-empty strings"
                                    ),
                                )
                                .target(&t.name)
                                .path(format!("{ip}/backend/config/{k}")),
                            );
                        }
                    } else if v.is_array()
                        && crate::render::infra::backend_allowed_keys(&b.kind).contains(&k.as_str())
                    {
                        push(
                            Diagnostic::error(
                                "BST-3024",
                                Category::Validation,
                                format!(
                                    "infrastructure.backend.config.{k} must be a scalar value (string, boolean or number)"
                                ),
                            )
                            .target(&t.name)
                            .path(format!("{ip}/backend/config/{k}")),
                        );
                    }
                }
            }
            if infra.ownership == InfraOwnership::Managed
                && protected
                && !crate::render::infra::remote_backend(infra)
            {
                push(
                    Diagnostic::error(
                        "BST-3094",
                        Category::Validation,
                        "managed infrastructure in a protected environment needs a remote state backend: local state lives in the Bastion state directory, which CI workspaces discard, so the next provision would create a second copy and destroy would find nothing to remove",
                    )
                    .target(&t.name)
                    .path(format!("{ip}/backend"))
                    .hint("declare infrastructure.backend with type s3, azurerm or gcs (threat model T11)"),
                );
            }
        }
        // --- target blocks -----------------------------------------------------------------
        let blocks = [
            (TargetType::Compose, t.compose.is_some(), "compose"),
            (TargetType::Kubernetes, t.kubernetes.is_some(), "kubernetes"),
            (TargetType::Vm, t.vm.is_some(), "vm"),
        ];
        for (kind, present, key) in blocks {
            if present && kind != t.kind {
                push(
                    Diagnostic::error(
                        "BST-3061",
                        Category::Validation,
                        format!("target of type {} has a `{key}` block", t.kind.as_str()),
                    )
                    .target(&t.name)
                    .path(format!("{tp}/{key}")),
                );
            }
        }
        match t.kind {
            TargetType::Kubernetes if t.kubernetes.is_none() => push(
                Diagnostic::error("BST-3060", Category::Validation, "kubernetes targets need an explicit `kubernetes.context` and `kubernetes.namespace`")
                    .target(&t.name)
                    .path(tp.clone())
                    .hint("Bastion never uses the kubeconfig's current context"),
            ),
            TargetType::Vm => {
                let vm = t.vm.clone().unwrap_or_default();
                // The VM renderer refuses these (render::vm::render); refusing them here too makes
                // `validate` fail at the same step as the other target compatibility errors.
                for (key, product) in secretplan::used_databases(eff) {
                    if eff
                        .databases
                        .get(&key)
                        .is_some_and(|d| d.ownership == Ownership::Managed)
                    {
                        push(
                            Diagnostic::error(
                                "BST-3069",
                                Category::Compatibility,
                                format!("{product} uses managed database '{key}', but VM targets have no Bastion-managed database"),
                            )
                            .target(&t.name)
                            .path(format!("/spec/databases/{key}/ownership"))
                            .hint("reference an existing database (ownership: referenced with a url secretRef) or provision one with an infrastructure blueprint"),
                        );
                    }
                }
                if crate::render::vm::blueprint_installed(t) {
                    push(
                        Diagnostic::warning("BST-3073", "this vm target has no hosts: its infrastructure blueprint creates the instances and installs Edge itself; Bastion provisions it and does not run Ansible or deliver spec.secrets to the instances")
                            .target(&t.name)
                            .path(format!("{tp}/vm")),
                    );
                } else if vm.hosts.is_empty() == vm.inventory_file.is_none() {
                    push(
                        Diagnostic::error("BST-3062", Category::Validation, "vm targets need exactly one of `vm.hosts` or `vm.inventoryFile`")
                            .target(&t.name)
                            .path(format!("{tp}/vm")),
                    );
                }
                let mut names = BTreeSet::new();
                for (i, h) in vm.hosts.iter().enumerate() {
                    if !names.insert(&h.name) {
                        push(
                            Diagnostic::error(
                                "BST-1012",
                                Category::Validation,
                                format!("host '{}' is defined more than once", h.name),
                            )
                            .target(&t.name)
                            .path(format!("{tp}/vm/hosts/{i}/name"))
                            .hint("the name is the host's key in the Ansible inventory; list all groups of a host in one entry"),
                        );
                    }
                }
                if mode == EdgeMode::CpDp {
                    for h in &vm.hosts {
                        let has_cp = h.groups.iter().any(|g| g == "ferrum_cp");
                        let has_dp = h.groups.iter().any(|g| g == "ferrum_dp");
                        let role_assigns = t.role() != Role::All;
                        let edge_host = h.groups.is_empty() || h.groups.iter().any(|g| g == "ferrum_edge" || g == "ferrum_cp" || g == "ferrum_dp");
                        if edge_host && !has_cp && !has_dp && !role_assigns {
                            push(
                                Diagnostic::error(
                                    "BST-3065",
                                    Category::Validation,
                                    format!("host '{}' runs Edge in cp-dp mode but is in neither ferrum_cp nor ferrum_dp", h.name),
                                )
                                .target(&t.name)
                                .hint("add the host to ferrum_cp or ferrum_dp, or set the target role to control-plane/data-plane"),
                            );
                        }
                        // The groups Bastion passes to Ansible: a host in both runs only the
                        // control-plane play of site.yml, with the mode of whichever group's vars
                        // Ansible merges last, so it is refused rather than deployed as one of them.
                        let resolved = crate::render::vm::host_groups(eff, t, &h.groups);
                        if resolved.iter().any(|g| g == "ferrum_cp")
                            && resolved.iter().any(|g| g == "ferrum_dp")
                        {
                            push(
                                Diagnostic::error(
                                    "BST-3065",
                                    Category::Validation,
                                    format!("host '{}' is in both ferrum_cp and ferrum_dp: a host runs a control plane or a data plane, not both", h.name),
                                )
                                .target(&t.name)
                                .hint("keep the host in one of ferrum_cp or ferrum_dp; a target role of control-plane or data-plane adds the host to that group"),
                            );
                        }
                    }
                }
            }
            TargetType::Compose => {
                if mode == EdgeMode::CpDp {
                    push(
                        Diagnostic::error("BST-3064", Category::Validation, "compose targets run Edge in file or database mode only (render contract section 2)")
                            .target(&t.name)
                            .path(format!("{tp}/type")),
                    );
                }
                if !edge.admin_allowed_cidrs().is_empty() {
                    push(
                        Diagnostic::error(
                            "BST-3110",
                            Category::Compatibility,
                            "edge.admin.allowedCidrs is not applied on compose targets: the compose bundle fixes the admin allowlist to loopback and the private network, which Foundry, Nexus and the health check need",
                        )
                        .target(&t.name)
                        .path("/spec/products/edge/admin/allowedCidrs")
                        .hint("set products.edge.admin.allowedCidrs: [] in this environment's overrides (arrays replace); the bundle publishes the admin port on 127.0.0.1 only"),
                    );
                }
                if edge.admin_tls_mode() != TlsMode::Disabled {
                    push(
                        Diagnostic::warning("BST-3097", "edge.admin.tls is not applied on compose targets (the compose bundle serves admin on the private network)")
                            .target(&t.name),
                    );
                }
                if mode == EdgeMode::Database
                    && let Some((key, db)) = eff.edge_database()
                        && db.engine != DbEngine::Postgres {
                            push(
                                Diagnostic::error(
                                    "BST-3067",
                                    Category::Compatibility,
                                    format!("compose targets run Edge database mode on PostgreSQL only; database '{key}' is {}", db.engine.as_str()),
                                )
                                .target(&t.name)
                                .path(format!("/spec/databases/{key}/engine"))
                                .hint("the compose bundle sets FERRUM_DB_TYPE=postgres (render contract section 2)"),
                            );
                        }
                if eff.nexus_enabled()
                    && let Some((key, db)) = eff.nexus_database()
                    && !matches!(db.engine, DbEngine::Sqlite | DbEngine::Postgres) {
                        push(
                            Diagnostic::error(
                                "BST-3067",
                                Category::Compatibility,
                                format!("compose targets run Nexus on sqlite or postgres only; database '{key}' is {}", db.engine.as_str()),
                            )
                            .target(&t.name)
                            .path(format!("/spec/databases/{key}/engine")),
                        );
                    }
                if eff.foundry_enabled() && eff.products.foundry.auth_mode() == FoundryAuth::TrustedProxy {
                    push(
                        Diagnostic::error(
                            "BST-3068",
                            Category::Compatibility,
                            "Foundry trusted-proxy auth on compose needs the production overlay (nginx + oauth2-proxy with your host names and certificates), which the CLI does not render",
                        )
                        .target(&t.name)
                        .path("/spec/products/foundry/authMode")
                        .hint("use authMode: static for an evaluation compose deployment, or a kubernetes target; containers/compose/README.md documents the overlay for manual use"),
                    );
                }
                if !edge.env.is_empty() {
                    push(
                        Diagnostic::warning("BST-3096", "products.edge.env is not applied on compose targets (the compose bundle has no channel for it)")
                            .target(&t.name),
                    );
                }
            }
            _ => {}
        }
        if t.role() != Role::All && mode != EdgeMode::CpDp {
            push(
                Diagnostic::error(
                    "BST-3071",
                    Category::Validation,
                    format!(
                        "target role {} requires products.edge.mode cp-dp",
                        t.role().as_str()
                    ),
                )
                .target(&t.name)
                .path(format!("{tp}/role")),
            );
        }
    }

    // duplicate compose project names / kubernetes namespaces
    let mut projects: BTreeMap<String, String> = BTreeMap::new();
    let mut k8s_slots: BTreeMap<(String, String), String> = BTreeMap::new();
    for t in &eff.env.targets {
        match t.kind {
            TargetType::Compose => {
                // The name `deploy` passes to Compose (`<stack>_<env>` unless projectName).
                let p = crate::render::compose::project_name(eff, t);
                if let Some(other) = projects.insert(p.clone(), t.name.clone()) {
                    push(
                        Diagnostic::error(
                            "BST-3063",
                            Category::Validation,
                            format!(
                                "targets '{other}' and '{}' share compose project '{p}'",
                                t.name
                            ),
                        )
                        .target(&t.name)
                        .hint("set compose.projectName on one of them"),
                    );
                }
            }
            TargetType::Kubernetes => {
                if let Some(k) = &t.kubernetes
                    && let Some(other) =
                        k8s_slots.insert((k.context.clone(), k.namespace.clone()), t.name.clone())
                {
                    push(
                            Diagnostic::error(
                                "BST-3066",
                                Category::Validation,
                                format!("targets '{other}' and '{}' use the same context/namespace; Helm release names would collide", t.name),
                            )
                            .target(&t.name),
                        );
                }
            }
            TargetType::Vm => {}
        }
    }

    // --- Edge ---------------------------------------------------------------------------
    if eff.edge_enabled() {
        let pp = "/spec/products/edge";
        match mode {
            EdgeMode::File => match &edge.config_file {
                None => push(
                    Diagnostic::error("BST-3001", Category::Validation, "Edge file mode needs products.edge.configFile (the resources document)")
                        .path(format!("{pp}/configFile"))
                        .hint("point configFile at a resources document relative to the stack file, e.g. gateway/resources.yaml"),
                ),
                Some(f) => {
                    let p = loaded.resolve(f);
                    if !p.is_file() {
                        push(
                            Diagnostic::error("BST-3002", Category::Validation, format!("configFile {} does not exist", p.display()))
                                .path(format!("{pp}/configFile"))
                                .hint("create the resources document (GitForgeOps or your own) or fix the path"),
                        );
                    }
                }
            },
            EdgeMode::Database | EdgeMode::CpDp => match &edge.database {
                None => push(
                    Diagnostic::error("BST-3003", Category::Validation, format!("Edge {} mode needs products.edge.database", mode.as_str()))
                        .path(format!("{pp}/database")),
                ),
                Some(db) => match eff.databases.get(db) {
                    None => push(
                        Diagnostic::error("BST-3004", Category::Validation, format!("products.edge.database '{db}' is not defined in spec.databases"))
                            .path(format!("{pp}/database")),
                    ),
                    Some(d) => {
                        if !catalog.database_engines("edge").iter().any(|e| e == d.engine.as_str()) {
                            push(Diagnostic::error("BST-2020", Category::Compatibility, format!("Edge does not support database engine {}", d.engine.as_str())));
                        }
                        if d.engine == DbEngine::Sqlite {
                            if mode == EdgeMode::CpDp {
                                push(
                                    Diagnostic::error("BST-3005", Category::Validation, "SQLite cannot back an Edge control plane (cp-dp)")
                                        .path(format!("/spec/databases/{db}/engine"))
                                        .hint("use postgres, mysql or mongodb"),
                                );
                            } else if edge.replicas() != 1 {
                                push(
                                    Diagnostic::error("BST-3005", Category::Validation, "SQLite supports a single Edge instance; set products.edge.replicas: 1")
                                        .path(format!("{pp}/replicas")),
                                );
                            }
                            if has_type(eff, TargetType::Kubernetes) {
                                push(Diagnostic::error("BST-3015", Category::Validation, "Edge with SQLite is not rendered for kubernetes targets (no persistent volume in the upstream chart)"));
                            }
                        }
                        if d.ownership == Ownership::Managed && !matches!(d.engine, DbEngine::Postgres | DbEngine::Sqlite) {
                            push(
                                Diagnostic::error("BST-3008", Category::Validation, format!("managed databases are postgres or sqlite; '{db}' is a managed {}", d.engine.as_str()))
                                    .path(format!("/spec/databases/{db}"))
                                    .hint("use ownership: referenced with a url secretRef for other engines"),
                            );
                        }
                    }
                },
            },
        }
        for k in edge.env.keys() {
            if let Some(why) = edge_env_violation(k) {
                push(
                    Diagnostic::error(
                        "BST-3050",
                        Category::Validation,
                        format!("products.edge.env: {why}"),
                    )
                    .path(format!("{pp}/env/{k}")),
                );
            }
        }
        if mode == EdgeMode::CpDp {
            // Roles as deployed: the hosts of an inline VM target decide what it runs.
            let roles = |t: &crate::model::Target| crate::render::vm::edge_roles(eff, t);
            let cps = eff.env.targets.iter().filter(|t| roles(t).0).count();
            let dps = eff.env.targets.iter().filter(|t| roles(t).1).count();
            if cps == 0 || dps == 0 {
                push(
                    Diagnostic::error("BST-3070", Category::Validation, "cp-dp mode needs at least one control-plane and one data-plane target (or a target with role all)")
                        .path(format!("{envp}/targets")),
                );
            }
            if protected && edge.grpc_tls_mode() == TlsMode::Disabled {
                push(
                    Diagnostic::error(
                        "BST-3033",
                        Category::Policy,
                        "protected environments refuse plaintext CP/DP gRPC",
                    )
                    .path(format!("{pp}/grpcTls"))
                    .hint("set products.edge.grpcTls.mode: generated (or existing / cert-manager)"),
                );
            }
            // Bastion delivers no CP gRPC server certificate (nor a CA) to VM hosts, and Edge refuses
            // to start a control plane that would serve CP/DP gRPC on a non-loopback address
            // without TLS or the plaintext opt-in, which Bastion sets only when grpcTls is disabled.
            let vm_cp = eff
                .env
                .targets
                .iter()
                .any(|c| roles(c).0 && c.kind == TargetType::Vm);
            let vm_cp_grpc_tls_refused = edge.grpc_tls_mode() != TlsMode::Disabled && vm_cp;
            if vm_cp_grpc_tls_refused {
                for t in eff
                    .env
                    .targets
                    .iter()
                    .filter(|t| t.kind == TargetType::Vm && roles(t).0)
                {
                    push(
                        Diagnostic::error(
                            "BST-3088",
                            Category::Validation,
                            "CP/DP gRPC TLS is not available on VM control planes: Bastion installs no gRPC server certificate on VM hosts, so the control plane would refuse to start",
                        )
                        .target(&t.name)
                        .path(format!("{pp}/grpcTls"))
                        .hint("run the control plane on a Kubernetes target, or (non-protected environments only) set products.edge.grpcTls.mode: disabled, for which Bastion sets FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT on the VM hosts"),
                    );
                }
            }
            // DP reachability of a CP (cross-cluster CP endpoints are not expressible in v1alpha1).
            // Bastion derives CP gRPC URLs from inline `vm.hosts` only: the hosts of a
            // `vm.inventoryFile` are read by Ansible, never by Bastion.
            let derivable = !crate::render::vm::cp_grpc_urls(eff).is_empty();
            for t in eff.env.targets.iter().filter(|t| roles(t) == (false, true)) {
                if t.kind == TargetType::Vm && !vm_cp {
                    push(
                        Diagnostic::error(
                            "BST-3072",
                            Category::Validation,
                            "this VM data-plane target has no reachable control plane: data planes on VMs connect to VM control planes only",
                        )
                        .target(&t.name)
                        .hint("add a vm target with role control-plane (or all)"),
                    );
                }
                // A VM data plane with inline hosts gets its CP URLs only from Bastion's generated
                // group variables; one with its own inventory file can set them there.
                let inline_vm_dp = t.kind == TargetType::Vm
                    && t.vm.as_ref().is_some_and(|v| v.inventory_file.is_none());
                if vm_cp && !derivable && (inline_vm_dp || t.kind == TargetType::Kubernetes) {
                    push(
                        Diagnostic::error(
                            "BST-3072",
                            Category::Validation,
                            "this data-plane target has no control-plane endpoint Bastion can derive: its VM control planes list no inline vm.hosts in group ferrum_cp (Bastion does not read a vm.inventoryFile)",
                        )
                        .target(&t.name)
                        .hint("list the control-plane hosts inline under vm.hosts of the control-plane target (group ferrum_cp), or give this data plane a vm.inventoryFile that sets ferrum_edge_cp_grpc_urls (VM targets only)"),
                    );
                }
                // Suppressed while BST-3088 refuses all gRPC TLS modes on VM control planes so
                // validation does not emit a contradictory hint pointing at grpcTls.mode: existing.
                if t.kind == TargetType::Kubernetes
                    && vm_cp
                    && !vm_cp_grpc_tls_refused
                    && matches!(
                        edge.grpc_tls_mode(),
                        TlsMode::Generated | TlsMode::CertManager
                    )
                {
                    push(
                        Diagnostic::error(
                            "BST-3074",
                            Category::Validation,
                            "a Kubernetes data plane of a VM control plane cannot use generated or cert-manager gRPC TLS (Bastion does not issue the VM control plane's certificate)",
                        )
                        .target(&t.name)
                        .path(format!("{pp}/grpcTls"))
                        .hint("use grpcTls.mode existing with kubernetesSecret holding the CP CA (key ca.crt)"),
                    );
                }
                // A Kubernetes data-plane-only target reaches VM control planes only: a control
                // plane in its own context and namespace would be a second target there, which
                // BST-3066 refuses, and cross-cluster CP endpoints are not expressible.
                if t.kind == TargetType::Kubernetes && !vm_cp {
                    push(
                        Diagnostic::error(
                            "BST-3072",
                            Category::Validation,
                            "this Kubernetes data-plane target has no reachable control plane: a data-plane-only Kubernetes target connects to VM control planes only",
                        )
                        .target(&t.name)
                        .hint("give one Kubernetes target role all (it runs the control plane and the data planes together), or add a vm target with role control-plane"),
                    );
                }
            }
        }
        if edge.admin_tls_mode() == TlsMode::Existing {
            for t in eff
                .env
                .targets
                .iter()
                .filter(|t| t.kind == TargetType::Kubernetes)
            {
                if edge
                    .admin
                    .as_ref()
                    .and_then(|a| a.tls.as_ref())
                    .and_then(|x| x.kubernetes_secret.as_ref())
                    .is_none()
                {
                    push(
                        Diagnostic::error(
                            "BST-3098",
                            Category::Validation,
                            "admin TLS mode existing needs kubernetesSecret on kubernetes targets",
                        )
                        .target(&t.name),
                    );
                }
            }
        }
        if edge.admin_tls_mode() == TlsMode::CertManager
            && edge
                .admin
                .as_ref()
                .and_then(|a| a.tls.as_ref())
                .and_then(|x| x.issuer_ref.as_ref())
                .is_none()
        {
            push(Diagnostic::error(
                "BST-3098",
                Category::Validation,
                "admin TLS mode cert-manager needs issuerRef",
            ));
        }
        frontend_tls_rules(eff, &mut push);
        grpc_tls_kubernetes_rules(eff, &mut push);
    }
    unread_ca_file_rules(eff, &mut push);

    // --- Foundry ----------------------------------------------------------------------------
    // Blueprint-installed VM fleets install Edge only via cloud-init; data-plane targets never run
    // Foundry/Nexus; and inline VM targets deploy Foundry/Nexus only on hosts whose resolved
    // Ansible groups include `ferrum_foundry` / `ferrum_nexus` (external `vm.inventoryFile`
    // targets are verified against `ansible-inventory --list` before mutation).
    let target_can_deploy_product = |t: &crate::model::Target, vm_group: &str| -> bool {
        if !t.runs_cp() {
            return false;
        }
        match t.kind {
            TargetType::Compose | TargetType::Kubernetes => true,
            TargetType::Vm => {
                if crate::render::vm::blueprint_installed(t) {
                    return false;
                }
                let Some(vm) = t.vm.as_ref() else {
                    return false;
                };
                if vm.inventory_file.is_some() {
                    return true;
                }
                vm.hosts.iter().any(|h| {
                    crate::render::vm::host_groups(eff, t, &h.groups)
                        .iter()
                        .any(|g| g == vm_group)
                })
            }
        }
    };
    let has_foundry_target = eff
        .env
        .targets
        .iter()
        .any(|t| target_can_deploy_product(t, "ferrum_foundry"));
    let has_nexus_target = eff
        .env
        .targets
        .iter()
        .any(|t| target_can_deploy_product(t, "ferrum_nexus"));
    // Foundry and Nexus reach the Edge admin API at the role default `http://127.0.0.1:9000`
    // (`FERRUM_ADMIN_URL`): Bastion renders no other admin URL, admin bind address or admin TLS
    // for VM hosts, and Edge binds its admin API to loopback. So an inline VM host in
    // `ferrum_foundry` / `ferrum_nexus` must itself run the Edge whose admin API they manage: the
    // control plane (`ferrum_cp`) in cp-dp mode, otherwise a gateway (`ferrum_edge`). This holds
    // whether or not the product is enabled: the rendered inventory keeps the host's groups and
    // `site.yml` runs the role on every host in them.
    let admin_group = if mode == EdgeMode::CpDp {
        "ferrum_cp"
    } else {
        "ferrum_edge"
    };
    for (product, group, pp) in [
        ("Foundry", "ferrum_foundry", "/spec/products/foundry"),
        ("Nexus", "ferrum_nexus", "/spec/products/nexus"),
    ] {
        for t in &eff.env.targets {
            let Some(vm) = t.vm.as_ref() else {
                continue;
            };
            if t.kind != TargetType::Vm
                || crate::render::vm::blueprint_installed(t)
                || vm.inventory_file.is_some()
            {
                continue;
            }
            let without_edge: Vec<&str> = vm
                .hosts
                .iter()
                .filter(|h| {
                    let g = crate::render::vm::host_groups(eff, t, &h.groups);
                    g.iter().any(|x| x == group) && !g.iter().any(|x| x == admin_group)
                })
                .map(|h| h.name.as_str())
                .collect();
            if !without_edge.is_empty() {
                push(
                    Diagnostic::error(
                        "BST-3079",
                        Category::Compatibility,
                        format!(
                            "{product} on VM target '{}' reaches the Edge admin API on its own host's loopback (127.0.0.1:9000), but host(s) {} are in `{group}` without `{admin_group}`",
                            t.name,
                            without_edge.join(", ")
                        ),
                    )
                    .path(pp)
                    .hint(format!(
                        "put `{group}` on a host that is also in `{admin_group}` (Bastion does not expose the VM Edge admin API beyond loopback)"
                    )),
                );
            }
        }
    }
    if eff.foundry_enabled() {
        let pp = "/spec/products/foundry";
        let foundry = &eff.products.foundry;
        if !has_foundry_target {
            push(
                Diagnostic::error(
                    "BST-3075",
                    Category::Compatibility,
                    format!(
                        "Foundry is enabled, but environment '{}' has no eligible target to deploy it (blueprint-installed VM fleets install Edge only, data-plane targets do not run Foundry, and inline VM hosts need the `ferrum_foundry` group)",
                        eff.env.name
                    ),
                )
                .path(pp)
                .hint("add a Compose, Kubernetes, or Ansible VM host in `ferrum_foundry` (or an external inventory defining `ferrum_foundry`), or set products.foundry.enabled: false"),
            );
        }
        if !eff.edge_enabled() {
            push(
                Diagnostic::error(
                    "BST-3010",
                    Category::Validation,
                    "Foundry is an admin UI for Edge and needs products.edge.enabled",
                )
                .path(pp),
            );
        } else if mode == EdgeMode::File {
            push(Diagnostic::warning(
                "BST-3095",
                "Edge file mode has a read-only admin API: Foundry can view but not change configuration",
            ));
        }
        if foundry.auth_mode() == FoundryAuth::Static && protected {
            push(
                Diagnostic::error(
                    "BST-3011",
                    Category::Policy,
                    "Foundry static (token) auth is refused in protected environments",
                )
                .path(format!("{pp}/authMode"))
                .hint("use authMode: trusted-proxy behind an identity-aware proxy (oidc)"),
            );
        }
        if foundry.auth_mode() == FoundryAuth::Static && foundry.replicas() > 1 {
            // ferrum-foundry docs/deployment.md: static auth keeps sessions in process memory;
            // the chart refuses replicaCount > 1 (templates/deployment.yaml).
            push(
                Diagnostic::error(
                    "BST-3099",
                    Category::Validation,
                    format!(
                        "Foundry static auth keeps sessions in process memory and runs one replica; replicas is {}",
                        foundry.replicas()
                    ),
                )
                .path(format!("{pp}/replicas"))
                .hint("set products.foundry.replicas: 1 (profiles such as api-management default to 2), or use authMode: trusted-proxy"),
            );
        }
        if foundry.auth_mode() == FoundryAuth::Static && foundry.oidc.is_some() {
            push(
                Diagnostic::error(
                    "BST-3092",
                    Category::Validation,
                    "foundry.oidc requires authMode trusted-proxy",
                )
                .path(format!("{pp}/oidc")),
            );
        }
        foundry_oidc_rules(eff, &mut push);
    }

    // --- Nexus ------------------------------------------------------------------------------
    if eff.nexus_enabled() {
        let pp = "/spec/products/nexus";
        let nexus = &eff.products.nexus;
        if !has_nexus_target {
            push(
                Diagnostic::error(
                    "BST-3075",
                    Category::Compatibility,
                    format!(
                        "Nexus is enabled, but environment '{}' has no eligible target to deploy it (blueprint-installed VM fleets install Edge only, data-plane targets do not run Nexus, and inline VM hosts need the `ferrum_nexus` group)",
                        eff.env.name
                    ),
                )
                .path(pp)
                .hint("add a Compose, Kubernetes, or Ansible VM host in `ferrum_nexus` (or an external inventory defining `ferrum_nexus`), or set products.nexus.enabled: false"),
            );
        }
        // Nexus allows strictly one active writer against a database (catalog/products/nexus.yaml).
        // Refuse inline VM targets with `ferrum_nexus` on a data-plane (`!runs_cp()`) target or
        // with >1 `ferrum_nexus` host, and refuse environments whose shared external
        // (`ownership: referenced`, non-SQLite) Nexus database would be written to by >1 eligible
        // target across any combination of Compose, Kubernetes, and inline VM targets.
        for t in &eff.env.targets {
            if t.kind == TargetType::Vm
                && !crate::render::vm::blueprint_installed(t)
                && let Some(vm) = t.vm.as_ref()
                && vm.inventory_file.is_none()
            {
                let nexus_hosts: Vec<&str> = vm
                    .hosts
                    .iter()
                    .filter(|h| {
                        crate::render::vm::host_groups(eff, t, &h.groups)
                            .iter()
                            .any(|g| g == "ferrum_nexus")
                    })
                    .map(|h| h.name.as_str())
                    .collect();
                if !t.runs_cp() && !nexus_hosts.is_empty() {
                    push(
                        Diagnostic::error(
                            "BST-3076",
                            Category::Compatibility,
                            format!(
                                "Nexus cannot run on data-plane VM target '{}', but its inline inventory places host(s) in `ferrum_nexus` ({})",
                                t.name,
                                nexus_hosts.join(", ")
                            ),
                        )
                        .path(pp)
                        .hint("remove `ferrum_nexus` from data-plane VM hosts or change target role"),
                    );
                } else if nexus_hosts.len() > 1 {
                    push(
                        Diagnostic::error(
                            "BST-3076",
                            Category::Compatibility,
                            format!(
                                "Nexus allows only one active writer, but VM target '{}' places {} hosts in `ferrum_nexus` ({})",
                                t.name,
                                nexus_hosts.len(),
                                nexus_hosts.join(", ")
                            ),
                        )
                        .path(pp)
                        .hint("assign exactly one host to `ferrum_nexus`"),
                    );
                }
            }
        }
        if let Some(db) = nexus_referenced_shared_db(eff) {
            let definite_nexus_targets: Vec<&str> = eff
                .env
                .targets
                .iter()
                .filter(|t| {
                    if !t.runs_cp() {
                        return false;
                    }
                    match t.kind {
                        TargetType::Compose | TargetType::Kubernetes => true,
                        TargetType::Vm => {
                            !crate::render::vm::blueprint_installed(t)
                                && t.vm.as_ref().is_some_and(|v| {
                                    v.inventory_file.is_none()
                                        && v.hosts.iter().any(|h| {
                                            crate::render::vm::host_groups(eff, t, &h.groups)
                                                .iter()
                                                .any(|g| g == "ferrum_nexus")
                                        })
                                })
                        }
                    }
                })
                .map(|t| t.name.as_str())
                .collect();
            if definite_nexus_targets.len() > 1 {
                push(
                    Diagnostic::error(
                        "BST-3076",
                        Category::Compatibility,
                        format!(
                            "Nexus allows only one active writer against referenced database '{db}', but environment '{}' would deploy Nexus on multiple targets ({})",
                            eff.env.name,
                            definite_nexus_targets.join(", ")
                        ),
                    )
                    .path(pp)
                    .hint("run Nexus in one target only. In cp-dp mode a target with role: data-plane does not run it, but needs a vm target that runs the control plane (BST-3072); with Kubernetes targets alone, keep one target with role: all"),
                );
            }
        }
        if !eff.edge_enabled() {
            push(
                Diagnostic::error(
                    "BST-3006",
                    Category::Validation,
                    "Nexus publishes APIs through Edge and needs products.edge.enabled",
                )
                .path(pp),
            );
        }
        match &nexus.database {
            None => push(
                Diagnostic::error(
                    "BST-3007",
                    Category::Validation,
                    "Nexus needs products.nexus.database",
                )
                .path(format!("{pp}/database")),
            ),
            Some(db) => match eff.databases.get(db) {
                None => push(
                    Diagnostic::error(
                        "BST-3004",
                        Category::Validation,
                        format!("products.nexus.database '{db}' is not defined in spec.databases"),
                    )
                    .path(format!("{pp}/database")),
                ),
                Some(d) => {
                    if !catalog
                        .database_engines("nexus")
                        .iter()
                        .any(|e| e == d.engine.as_str())
                    {
                        push(Diagnostic::error(
                            "BST-2021",
                            Category::Compatibility,
                            format!(
                                "Nexus does not support database engine {}",
                                d.engine.as_str()
                            ),
                        ));
                    }
                    if d.ownership == Ownership::Managed
                        && !matches!(d.engine, DbEngine::Postgres | DbEngine::Sqlite)
                    {
                        push(Diagnostic::error(
                            "BST-3008",
                            Category::Validation,
                            format!(
                                "managed databases are postgres or sqlite; '{db}' is a managed {}",
                                d.engine.as_str()
                            ),
                        ));
                    }
                    if d.engine == DbEngine::Sqlite
                        && edge.database.as_deref() == Some(db.as_str())
                        && mode != EdgeMode::File
                    {
                        push(Diagnostic::error(
                            "BST-3014",
                            Category::Validation,
                            format!("Edge and Nexus cannot share the SQLite database '{db}'"),
                        ));
                    }
                }
            },
        }
        // Edge FERRUM_BACKEND_ALLOW_IPS (default `both`; ferrum-edge v1.0.1 docs/configuration.md:1084)
        // and NEXUS_ALLOW_PRIVATE_UPSTREAMS (default false; ferrum-nexus v1.0.0
        // server/src/config/index.ts:703) must agree: without the opt-in Nexus publishes only while
        // Edge proves public-only egress, otherwise it reports the gateway `degraded` and refuses to
        // publish (ferrum-nexus server/src/ferrum-admin/egress-policy.ts). Every target type renders
        // both from the stack. Unset allowPrivateUpstreams is Nexus's default false on Kubernetes and
        // VM targets; the compose bundle keeps its evaluation default true
        // (containers/compose/compose.yaml), so the rule checks each target's effective value.
        let edge_public = edge.backend_allow_ips.as_deref() == Some("public");
        let private_on = |t: &crate::model::Target| {
            nexus
                .allow_private_upstreams
                .unwrap_or(t.kind == TargetType::Compose)
        };
        let names = |want: bool| {
            eff.env
                .targets
                .iter()
                .filter(|t| private_on(t) == want)
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>()
        };
        let refusing = names(false);
        if !edge_public && !refusing.is_empty() {
            push(
                Diagnostic::error(
                    "BST-3009",
                    Category::Validation,
                    format!(
                        "Nexus refuses to publish unless Edge allows public backends only: products.edge.backendAllowIps is {}, and Nexus private upstreams are off on target(s) {}",
                        edge.backend_allow_ips.as_deref().unwrap_or("unset (Edge default both)"),
                        refusing.join(", ")
                    ),
                )
                .path("/spec/products/edge/backendAllowIps")
                .hint("set products.edge.backendAllowIps: public, or products.nexus.allowPrivateUpstreams: true if Edge must reach private backends"),
            );
        }
        let allowing = names(true);
        if edge_public && !allowing.is_empty() {
            push(
                Diagnostic::warning(
                    "BST-3012",
                    format!(
                        "Nexus allows private upstreams on target(s) {} (products.nexus.allowPrivateUpstreams true, or unset on compose, whose bundle defaults to true) but Edge backendAllowIps is public: Edge will refuse the private backends Nexus publishes",
                        allowing.join(", ")
                    ),
                )
                .path("/spec/products/nexus/allowPrivateUpstreams")
                .hint("set products.nexus.allowPrivateUpstreams: false to keep Nexus public-only like Edge"),
            );
        }
        if nexus.image.is_none() && has_type(eff, TargetType::Kubernetes) {
            push(Diagnostic::warning(
                "BST-3091",
                "Nexus publishes no image: set products.nexus.image.reference or run `ferrum-bastion build nexus --push <repository>` before rendering kubernetes targets",
            ));
        }
    }

    // --- GitForgeOps (ADR-0005) ---------------------------------------------------------------
    let gfo = &eff.products.gitforgeops;
    if gfo.enabled() && eff.nexus_enabled() && gfo.ownership_mode.as_deref() == Some("exclusive") {
        push(
            Diagnostic::error(
                "BST-3020",
                Category::Compatibility,
                "GitForgeOps ownershipMode exclusive prunes Nexus-created proxies and consumers in the shared Edge namespace (ADR-0005)",
            )
            .path("/spec/products/gitforgeops/ownershipMode")
            .hint("set products.gitforgeops.ownershipMode: shared"),
        );
    }

    // --- protected environment policy ----------------------------------------------------------
    if protected {
        let k8s = has_type(eff, TargetType::Kubernetes);
        if k8s
            && (eff.foundry_enabled() || eff.nexus_enabled())
            && edge.admin_tls_mode() == TlsMode::Disabled
        {
            push(
                Diagnostic::error(
                    "BST-3030",
                    Category::Policy,
                    "protected environments need Edge admin TLS on kubernetes targets with Foundry/Nexus (Foundry requires an https admin URL in production)",
                )
                .path("/spec/products/edge/admin/tls")
                .hint("set products.edge.admin.tls.mode: generated (or existing / cert-manager)"),
            );
        }
        if k8s {
            for (db_key, product) in secretplan::used_databases(eff) {
                if eff
                    .databases
                    .get(&db_key)
                    .is_some_and(|d| d.ownership == Ownership::Managed)
                {
                    push(
                        Diagnostic::error(
                            "BST-3032",
                            Category::Policy,
                            format!("protected environments refuse the evaluation database '{db_key}' ({product}) on kubernetes"),
                        )
                        .path(format!("/spec/databases/{db_key}/ownership"))
                        .hint("use ownership: referenced with a managed cloud database and a url secretRef"),
                    );
                }
            }
        }
        if has_type(eff, TargetType::Compose) || has_type(eff, TargetType::Vm) {
            // Without a VM data plane, edgeDpAdminJwt reaches Kubernetes targets only.
            for name in used_secrets(eff)
                .into_iter()
                .filter(|n| *n != secretplan::EDGE_DP_ADMIN_JWT || secretplan::vm_dp(eff))
            {
                if matches!(eff.secrets.get(name), Some(SecretRef::Generate(_))) {
                    push(
                        Diagnostic::error(
                            "BST-3031",
                            Category::Policy,
                            format!("protected environments refuse generated secret '{name}' on compose/vm targets"),
                        )
                        .path(format!("/spec/secrets/{name}"))
                        .hint("reference an external store (aws, azure, gcp, vault, sops, env or file)"),
                    );
                }
            }
        }
    }

    // --- secrets -------------------------------------------------------------------------------
    for r in secretplan::requirements(eff) {
        if r.required && !eff.secrets.contains_key(r.name) {
            push(
                Diagnostic::error("BST-3040", Category::Validation, format!("secret '{}' is required: {}", r.name, r.reason))
                    .path(format!("/spec/secrets/{}", r.name))
                    .hint("declare it in spec.secrets (generate, env, file, kubernetes, externalSecret, aws, azure, gcp, vault or sops)"),
            );
        }
        if !r.required
            && r.name == secretplan::NEXUS_BOOTSTRAP_TOKEN
            && !eff.secrets.contains_key(r.name)
        {
            push(Diagnostic::warning(
                "BST-3049",
                "nexusBootstrapToken is recommended so the first Nexus administrator can be created safely",
            ));
        }
    }
    for (db_key, product) in secretplan::used_databases(eff) {
        if let Some(d) = eff.databases.get(&db_key)
            && d.ownership == Ownership::Referenced
            && d.engine != DbEngine::Sqlite
        {
            match &d.url {
                None => push(
                    Diagnostic::error(
                        "BST-3040",
                        Category::Validation,
                        format!(
                            "referenced database '{db_key}' ({product}) needs a `url` secretRef"
                        ),
                    )
                    .path(format!("/spec/databases/{db_key}/url")),
                ),
                Some(SecretRef::Generate(_)) => push(
                    Diagnostic::error(
                        "BST-3047",
                        Category::Validation,
                        format!("database '{db_key}' url cannot be generated"),
                    )
                    .path(format!("/spec/databases/{db_key}/url")),
                ),
                _ => {}
            }
        }
    }
    if let (Some(a), Some(b)) = (
        eff.secrets.get(secretplan::EDGE_ADMIN_JWT),
        eff.secrets.get(secretplan::EDGE_CP_DP_JWT),
    ) && mode == EdgeMode::CpDp
        && a == b
        && !matches!(a, SecretRef::Generate(_))
    {
        push(
            Diagnostic::error(
                "BST-3046",
                Category::Validation,
                "edgeCpDpJwt must differ from edgeAdminJwt (Edge refuses identical secrets)",
            )
            .path("/spec/secrets/edgeCpDpJwt"),
        );
    }
    if let Some(viewer) = eff.secrets.get(secretplan::EDGE_ADMIN_JWT_VIEWER)
        && !matches!(viewer, SecretRef::Generate(_))
    {
        for other in [secretplan::EDGE_ADMIN_JWT, secretplan::EDGE_CP_DP_JWT] {
            if eff.secrets.get(other) == Some(viewer) {
                push(
                    Diagnostic::error(
                        "BST-3045",
                        Category::Validation,
                        format!("edgeAdminJwtViewer must differ from {other} (Edge refuses identical secrets)"),
                    )
                    .path("/spec/secrets/edgeAdminJwtViewer"),
                );
            }
        }
    }
    if let Some(dp) = eff.secrets.get(secretplan::EDGE_DP_ADMIN_JWT)
        && !matches!(dp, SecretRef::Generate(_))
    {
        for other in [
            secretplan::EDGE_ADMIN_JWT,
            secretplan::EDGE_CP_DP_JWT,
            secretplan::EDGE_ADMIN_JWT_VIEWER,
        ] {
            if eff
                .secrets
                .get(other)
                .is_some_and(|o| same_secret_source(o, dp))
            {
                push(
                    Diagnostic::error(
                        "BST-3045",
                        Category::Validation,
                        format!("edgeDpAdminJwt must differ from {other}: data planes must not hold the control plane's admin key, and Edge refuses identical secrets"),
                    )
                    .path("/spec/secrets/edgeDpAdminJwt"),
                );
            }
        }
    }
    // A direct reference reads the key where the chart looks for it; the control plane's admin
    // keys live in ferrum-edge-credentials, so the data planes' key must not be read from there.
    if let Some(SecretRef::Kubernetes(k)) = eff.secrets.get(secretplan::EDGE_DP_ADMIN_JWT)
        && k.name == "ferrum-edge-credentials"
    {
        push(
            Diagnostic::error(
                "BST-3045",
                Category::Validation,
                "edgeDpAdminJwt must not be read from Secret ferrum-edge-credentials, which holds the control plane's admin keys",
            )
            .path("/spec/secrets/edgeDpAdminJwt")
            .hint("store the data planes' admin key in a Secret of its own"),
        );
    }
    let used: BTreeSet<&str> = used_secrets(eff);
    let non_k8s = eff
        .env
        .targets
        .iter()
        .any(|t| t.kind != TargetType::Kubernetes);
    if non_k8s {
        let mut refs: Vec<(String, &SecretRef)> = used
            .iter()
            // Without a VM data plane, edgeDpAdminJwt reaches Kubernetes targets only.
            .filter(|n| **n != secretplan::EDGE_DP_ADMIN_JWT || secretplan::vm_dp(eff))
            .filter_map(|n| {
                eff.secrets
                    .get(*n)
                    .map(|r| (format!("/spec/secrets/{n}"), r))
            })
            .collect();
        for (db_key, _) in secretplan::used_databases(eff) {
            if let Some(r) = eff.databases.get(&db_key).and_then(|d| d.url.as_ref()) {
                refs.push((format!("/spec/databases/{db_key}/url"), r));
            }
        }
        for (path, r) in refs {
            if matches!(r, SecretRef::Kubernetes(_) | SecretRef::ExternalSecret(_)) {
                push(
                    Diagnostic::error(
                        "BST-3041",
                        Category::Validation,
                        format!("{} secret refs work only on kubernetes targets; this environment has compose/vm targets", r.kind()),
                    )
                    .path(path)
                    .hint("use generate, env, file, sops or a cloud secret store reference"),
                );
            }
        }
    }
    if has_type(eff, TargetType::Kubernetes) {
        let mut seen_diags: BTreeSet<(String, String)> = BTreeSet::new();
        for t in eff
            .env
            .targets
            .iter()
            .filter(|t| t.kind == TargetType::Kubernetes)
        {
            let (_, diags) = secretplan::kubernetes_secrets_for_target(eff, t);
            for d in diags {
                if seen_diags.insert((d.code.clone(), d.message.clone())) {
                    push(d);
                }
            }
        }
    }

    // --- rollout ------------------------------------------------------------------------------
    if let Some(r) = &eff.env.rollout {
        let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
        for (wi, wave) in r.waves.iter().enumerate() {
            for name in wave {
                if eff.env.target(name).is_none() {
                    push(
                        Diagnostic::error(
                            "BST-3080",
                            Category::Validation,
                            format!("rollout wave {} references unknown target '{name}'", wi + 1),
                        )
                        .path(format!("{envp}/rollout/waves/{wi}")),
                    );
                }
                if seen.insert(name, wi).is_some() {
                    push(
                        Diagnostic::error(
                            "BST-3082",
                            Category::Validation,
                            format!("target '{name}' appears in more than one rollout wave"),
                        )
                        .path(format!("{envp}/rollout/waves/{wi}")),
                    );
                }
            }
        }
        if mode == EdgeMode::CpDp && !r.waves.is_empty() {
            let wave_of = |n: &str| seen.get(n).copied().unwrap_or(usize::MAX);
            let roles = |t: &crate::model::Target| crate::render::vm::edge_roles(eff, t);
            let last_cp = eff
                .env
                .targets
                .iter()
                .filter(|t| roles(t) == (true, false))
                .map(|t| wave_of(&t.name))
                .max();
            let first_dp = eff
                .env
                .targets
                .iter()
                .filter(|t| roles(t) == (false, true))
                .map(|t| wave_of(&t.name))
                .min();
            if let (Some(c), Some(d)) = (last_cp, first_dp)
                && d <= c
            {
                push(
                        Diagnostic::error("BST-3083", Category::Validation, "rollout waves must place every control-plane target before any data-plane target")
                            .path(format!("{envp}/rollout/waves")),
                    );
            }
        }
    }

    // --- values Ansible renders ---------------------------------------------------------------
    // Ansible templates every inventory and group_vars value on the controller, so a Jinja
    // expression in a stack value would run there (lookup('pipe', ...), or copy a
    // BASTION_SECRET_* variable into a non-secret file). Refused wherever the VM render can
    // carry it (BST-3018).
    let ansible_targets: Vec<(usize, &crate::model::Target)> = eff
        .env
        .targets
        .iter()
        .enumerate()
        .filter(|(_, t)| t.kind == TargetType::Vm && !crate::render::vm::blueprint_installed(t))
        .collect();
    if !ansible_targets.is_empty() {
        let mut docs: Vec<(String, serde_json::Value, Option<&str>)> = vec![
            (
                "/spec/products".into(),
                serde_json::to_value(&eff.products).unwrap_or_default(),
                None,
            ),
            (
                "/spec/secrets".into(),
                serde_json::to_value(&eff.secrets).unwrap_or_default(),
                None,
            ),
            (
                "/spec/databases".into(),
                serde_json::to_value(&eff.databases).unwrap_or_default(),
                None,
            ),
        ];
        for (ti, t) in &ansible_targets {
            docs.push((
                format!("{envp}/targets/{ti}/vm"),
                serde_json::to_value(&t.vm).unwrap_or_default(),
                Some(t.name.as_str()),
            ));
        }
        for (base, doc, target) in docs {
            let mut found = Vec::new();
            jinja_paths(&doc, &base, &mut found);
            for path in found {
                let mut d = Diagnostic::error(
                    "BST-3018",
                    Category::Validation,
                    "this value reaches the Ansible inventory or group_vars and contains a Jinja delimiter ({{, {% or {#), which Ansible would evaluate on the controller",
                )
                .path(path)
                .hint("remove the delimiter; Bastion renders stack values for Ansible verbatim and never templates them");
                if let Some(t) = target {
                    d = d.target(t);
                }
                push(d);
            }
        }
    }

    // --- backup (ADR-0011) -------------------------------------------------------------------------
    // Accepted by the schema for forward compatibility, but nothing implements it: refuse rather
    // than let the setting look effective.
    if eff.backup.enabled == Some(true) {
        push(
            Diagnostic::error(
                "BST-3022",
                Category::Validation,
                "spec.backup.enabled is true, but Bastion does not schedule, run or restore backups",
            )
            .path("/spec/backup/enabled")
            .hint("use the database service's own backups (managed snapshots or pg_dump) and Edge's admin API `GET /backup`; remove spec.backup or set `enabled: false` (ADR-0011)"),
        );
    }

    // --- informational --------------------------------------------------------------------------
    if let Some(p) = profile {
        for (product, enabled) in [
            ("foundry", eff.foundry_enabled()),
            ("nexus", eff.nexus_enabled()),
            ("gitforgeops", eff.products.gitforgeops.enabled()),
        ] {
            if enabled && !p.spec.products.iter().any(|x| x == product) {
                push(Diagnostic::warning(
                    "BST-2022",
                    format!(
                        "{product} is enabled but not part of profile '{}'",
                        eff.profile
                    ),
                ));
            }
        }
    }
    out
}

/// Whether text holds a Jinja delimiter (`{{`, `{%` or `{#`).
pub fn has_jinja(text: &str) -> bool {
    ["{{", "{%", "{#"].iter().any(|d| text.contains(d))
}

/// JSON pointers (below `base`) of every string or key of `v` holding a Jinja delimiter.
fn jinja_paths(v: &serde_json::Value, base: &str, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) if has_jinja(s) => out.push(base.to_string()),
        serde_json::Value::Array(items) => {
            for (i, x) in items.iter().enumerate() {
                jinja_paths(x, &format!("{base}/{i}"), out);
            }
        }
        serde_json::Value::Object(o) => {
            for (k, x) in o {
                let p = format!("{base}/{}", crate::util::escape_pointer(k));
                if has_jinja(k) {
                    out.push(p.clone());
                }
                jinja_paths(x, &p, out);
            }
        }
        _ => {}
    }
}

/// Frontend (proxy listener) TLS and HTTP/3. Edge starts its HTTPS and QUIC listeners only with
/// frontend TLS material (ferrum-edge docs/http3.md), so HTTP/3 without it would deploy a gateway
/// that never answers on UDP.
fn frontend_tls_rules(eff: &Effective, push: &mut dyn FnMut(Diagnostic)) {
    let edge = &eff.products.edge;
    let pp = "/spec/products/edge/frontendTls";
    let ftls = edge
        .frontend_tls
        .as_ref()
        .filter(|f| f.mode != TlsMode::Disabled);
    if edge.http3() && ftls.is_none() {
        push(
            Diagnostic::error(
                "BST-3013",
                Category::Validation,
                "products.edge.http3 needs frontend TLS: Edge starts no HTTPS or QUIC listener without a frontend certificate",
            )
            .path("/spec/products/edge/http3")
            .hint("set products.edge.frontendTls (mode generated, existing or cert-manager)"),
        );
    }
    let Some(f) = ftls else { return };
    // Render refuses this on every Kubernetes target (render::kubernetes::render); report it here.
    if f.mode == TlsMode::CertManager {
        for t in eff
            .env
            .targets
            .iter()
            .filter(|t| t.kind == TargetType::Kubernetes)
        {
            push(
                Diagnostic::error(
                    "BST-4104",
                    Category::Compatibility,
                    "frontendTls mode cert-manager is not rendered on kubernetes targets (the stack has no host names for the Certificate)",
                )
                .target(&t.name)
                .path(format!("{pp}/mode"))
                .hint("issue the Certificate yourself and use frontendTls.mode: existing with kubernetesSecret"),
            );
        }
    }
    for t in &eff.env.targets {
        let runs_proxy = t.runs_dp() || edge.mode() != EdgeMode::CpDp;
        if !runs_proxy {
            continue;
        }
        match t.kind {
            TargetType::Compose => match f.mode {
                TlsMode::CertManager => push(
                    Diagnostic::error(
                        "BST-3016",
                        Category::Compatibility,
                        "frontendTls mode cert-manager needs a kubernetes target; compose targets take generated or existing (certFile + keyFile)",
                    )
                    .target(&t.name)
                    .path(pp),
                ),
                TlsMode::Existing if f.cert_file.is_none() || f.key_file.is_none() => push(
                    Diagnostic::error(
                        "BST-3016",
                        Category::Validation,
                        "frontendTls mode existing needs certFile and keyFile on compose targets",
                    )
                    .target(&t.name)
                    .path(pp),
                ),
                _ => {}
            },
            TargetType::Kubernetes => {
                if f.mode == TlsMode::Existing && f.kubernetes_secret.is_none() {
                    push(
                        Diagnostic::error(
                            "BST-3016",
                            Category::Validation,
                            "frontendTls mode existing needs kubernetesSecret (a kubernetes.io/tls Secret) on kubernetes targets",
                        )
                        .target(&t.name)
                        .path(pp),
                    );
                }
            }
            TargetType::Vm => push(
                Diagnostic::warning(
                    "BST-3017",
                    match crate::render::infra::edge_secrets_variable(t) {
                        // AWS takes Edge's aws:// sources as plain settings; its secret map takes only
                        // names with a native suffix, unlike those of Azure and Google Cloud.
                        Some("edge_secret_env") => "frontend TLS for blueprint-installed instances is not rendered by the CLI: pass FERRUM_FRONTEND_TLS_CERT_SOURCE / FERRUM_FRONTEND_TLS_KEY_SOURCE through infrastructure.variables, in edge_env as aws://<secret>#<key>, or with the suffix _AWS in edge_secret_env as <secret>#<key>".to_string(),
                        Some(secrets) => format!("frontend TLS for blueprint-installed instances is not rendered by the CLI: pass FERRUM_FRONTEND_TLS_CERT_SOURCE / FERRUM_FRONTEND_TLS_KEY_SOURCE through infrastructure.variables, in {secrets}"),
                        None => "frontend TLS for VM hosts is not rendered by the CLI: provide FERRUM_FRONTEND_TLS_CERT_PATH / FERRUM_FRONTEND_TLS_KEY_PATH on the hosts (ansible/README)".to_string(),
                    },
                )
                .target(&t.name)
                .path(pp),
            ),
        }
    }
}

fn has_type(eff: &Effective, t: TargetType) -> bool {
    eff.env.targets.iter().any(|x| x.kind == t)
}

/// `caFile` is part of the shared TLS source, but no target type takes a CA from a file. A stack
/// that sets it deploys, so this is a warning: without it, the CA would seem to be in use.
fn unread_ca_file_rules(eff: &Effective, push: &mut dyn FnMut(Diagnostic)) {
    let edge = &eff.products.edge;
    let fields = [
        (
            "frontendTls",
            edge.frontend_tls.as_ref(),
            "on compose targets put the whole chain in certFile; on kubernetes targets put it in tls.crt of the kubernetesSecret",
        ),
        (
            "admin/tls",
            edge.admin.as_ref().and_then(|a| a.tls.as_ref()),
            "on kubernetes targets the CA is ca.crt of the kubernetesSecret",
        ),
        (
            "grpcTls",
            edge.grpc_tls.as_ref(),
            "on kubernetes targets name the CA-only Secret in caKubernetesSecret",
        ),
    ];
    for (field, src, instead) in fields {
        if let Some(src) = src.filter(|s| s.ca_file.is_some()) {
            // The other modes take no Secret or certificate from the stack.
            let supplied = src.mode == TlsMode::Existing
                || (field == "grpcTls" && src.mode == TlsMode::CertManager);
            push(
                Diagnostic::warning(
                    "BST-3089",
                    format!(
                        "products.edge.{}.caFile is not used: Bastion reads no CA from a file, on any target type",
                        field.replace('/', ".")
                    ),
                )
                .path(format!("/spec/products/edge/{field}/caFile"))
                .hint(if supplied {
                    format!("remove it: {instead}")
                } else {
                    "remove it".into()
                }),
            );
        }
    }
}

/// CP/DP gRPC TLS Secrets on Kubernetes. The vendored Edge chart mounts the whole
/// `tls.dpGrpc` Secret into data-plane pods, so data planes get a CA-only Secret and never the
/// control plane's server key (`render::kubernetes::grpc_tls`, render contract section 3.1).
fn grpc_tls_kubernetes_rules(eff: &Effective, push: &mut dyn FnMut(Diagnostic)) {
    let edge = &eff.products.edge;
    let pp = "/spec/products/edge/grpcTls";
    let misplaced = [
        (
            "/spec/products/edge/frontendTls",
            edge.frontend_tls.as_ref(),
        ),
        (
            "/spec/products/edge/admin/tls",
            edge.admin.as_ref().and_then(|a| a.tls.as_ref()),
        ),
    ];
    for (path, src) in misplaced {
        if src.is_some_and(|s| s.ca_kubernetes_secret.is_some()) {
            push(
                Diagnostic::error(
                    "BST-3078",
                    Category::Validation,
                    "caKubernetesSecret applies to products.edge.grpcTls only",
                )
                .path(format!("{path}/caKubernetesSecret")),
            );
        }
    }
    if edge.mode() != EdgeMode::CpDp {
        return;
    }
    let mode = edge.grpc_tls_mode();
    let src = edge.grpc_tls.as_ref();
    let server = src.and_then(|s| s.kubernetes_secret.as_deref());
    let ca = src.and_then(|s| s.ca_kubernetes_secret.as_deref());
    let k8s = |cp: bool| {
        eff.env
            .targets
            .iter()
            .any(|t| t.kind == TargetType::Kubernetes && if cp { t.runs_cp() } else { t.runs_dp() })
    };
    let (k8s_cp, k8s_dp) = (k8s(true), k8s(false));
    if let Some(ca) = ca {
        if !matches!(mode, TlsMode::Existing | TlsMode::CertManager) {
            push(
                Diagnostic::error(
                    "BST-3078",
                    Category::Validation,
                    "grpcTls.caKubernetesSecret applies to mode existing or cert-manager (generated mode creates its own CA-only Secret)",
                )
                .path(format!("{pp}/caKubernetesSecret")),
            );
        }
        let server_secret = match mode {
            TlsMode::CertManager => Some(crate::render::kubernetes::GRPC_TLS_SECRET),
            TlsMode::Existing if k8s_cp => server,
            _ => None,
        };
        if server_secret == Some(ca) {
            push(
                Diagnostic::error(
                    "BST-3078",
                    Category::Validation,
                    "grpcTls.caKubernetesSecret names the control plane's server certificate Secret, whose private key data-plane pods would mount",
                )
                .path(format!("{pp}/caKubernetesSecret"))
                .hint("create a separate Secret holding only ca.crt"),
            );
        }
    }
    if mode == TlsMode::Existing && k8s_cp && server.is_none() {
        push(
            Diagnostic::error(
                "BST-3077",
                Category::Validation,
                "grpcTls mode existing needs kubernetesSecret (the control plane's kubernetes.io/tls server Secret) on a kubernetes control-plane target",
            )
            .path(format!("{pp}/kubernetesSecret")),
        );
    }
    let dp_ca_missing = ca.is_none()
        && match mode {
            TlsMode::CertManager => true,
            TlsMode::Existing => k8s_cp || server.is_none(),
            _ => false,
        };
    if k8s_dp && dp_ca_missing {
        let why = if mode == TlsMode::CertManager {
            "cert-manager writes the private key into the Certificate's Secret"
        } else if k8s_cp {
            "kubernetesSecret holds the control plane's private key"
        } else {
            "no trust Secret is set"
        };
        push(
            Diagnostic::error(
                "BST-3077",
                Category::Validation,
                format!("kubernetes data-plane pods mount their whole gRPC trust Secret and need a CA-only one: {why}"),
            )
            .path(format!("{pp}/caKubernetesSecret"))
            .hint("set products.edge.grpcTls.caKubernetesSecret to a Secret holding only ca.crt (or use grpcTls.mode generated)"),
        );
    }
}

/// Foundry OIDC on Kubernetes: the ferrum-foundry bridge chart refuses (at `helm upgrade`) an
/// oauth2-proxy without an https `/oauth2/callback` redirect URL or without e-mail domains, and
/// oauth2-proxy refuses to start with a cookie secret that is not 16, 24 or 32 bytes.
fn foundry_oidc_rules(eff: &Effective, push: &mut dyn FnMut(Diagnostic)) {
    let pp = "/spec/products/foundry/oidc";
    let Some(o) = eff.products.foundry.oidc.as_ref() else {
        return;
    };
    let on_kubernetes = eff
        .env
        .targets
        .iter()
        .any(|t| t.kind == TargetType::Kubernetes && t.runs_cp());
    if !on_kubernetes {
        return;
    }
    let callback_ok = o.redirect_url.as_deref().is_some_and(|u| {
        u.strip_prefix("https://")
            .and_then(|rest| rest.strip_suffix("/oauth2/callback"))
            .is_some_and(|host| !host.is_empty())
    });
    if !callback_ok {
        push(
            Diagnostic::error(
                "BST-3086",
                Category::Validation,
                "foundry.oidc.redirectUrl must be https://<public host>/oauth2/callback on kubernetes targets (oauth2-proxy's callback path)",
            )
            .path(format!("{pp}/redirectUrl")),
        );
    }
    if o.email_domains.iter().all(|d| d.trim().is_empty()) {
        push(
            Diagnostic::error(
                "BST-3086",
                Category::Validation,
                "foundry.oidc.emailDomains must list at least one domain on kubernetes targets",
            )
            .path(format!("{pp}/emailDomains"))
            .hint("use [\"*\"] to accept any user your identity provider authenticates"),
        );
    }
    if let Some(SecretRef::Generate(g)) = eff
        .secrets
        .get(crate::secretplan::FOUNDRY_OIDC_COOKIE_SECRET)
        && let Some(len) = g.length
        && !crate::secretplan::oauth2_proxy_generated_length_ok(len)
    {
        push(
            Diagnostic::error(
                "BST-3087",
                Category::Validation,
                format!(
                    "a generated foundryOidcCookieSecret of {len} characters is not a valid oauth2-proxy cookie secret (it needs 16, 24 or 32 bytes, raw or base64url-decoded)"
                ),
            )
            .path("/spec/secrets/foundryOidcCookieSecret/generate/length")
            .hint(format!(
                "omit length (Bastion generates {} characters) or use 43",
                crate::secretplan::FOUNDRY_OIDC_COOKIE_LENGTH
            )),
        );
    }
}

#[cfg(test)]
mod tests;
