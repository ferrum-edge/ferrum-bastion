//! Ferrum Bastion reference service: the smallest useful Ferrum Alloy v1.0.0
//! service to deploy behind Ferrum Edge.
//!
//! Everything operational comes from Alloy itself (ferrum-alloy@v1.0.0
//! `docs/getting-started.md`, "By hand"):
//!
//! * application listener `FERRUM_ALLOY_BIND` (default `127.0.0.1:8080`;
//!   the container image sets `0.0.0.0:8080`) with token-free `/livez` and
//!   `/readyz`;
//! * management listener `FERRUM_ALLOY_MANAGEMENT_BIND` (default
//!   `127.0.0.1:9090`) whose `/health` and `/metrics` always require the
//!   bearer token read from `FERRUM_ALLOY_MANAGEMENT_TOKEN_FILE`;
//! * OTLP/HTTP trace export with `FERRUM_ALLOY_OTLP_ENABLED` and
//!   `FERRUM_ALLOY_OTLP_ENDPOINT` (feature `otel`);
//! * optional TLS with verified client certificates and
//!   `edge.mode = "gateway_required"` (features `tls` and `edge`), configured
//!   through `FERRUM_ALLOY_CONFIG` or `FERRUM_ALLOY_*` variables.
//!
//! The routes are deliberately trivial. `/whoami` shows what Alloy derived
//! from the verified gateway connection, which is how an operator checks the
//! SPIFFE gateway identity end to end.

use axum::Router;
use axum::http::header::CACHE_CONTROL;
use axum::response::IntoResponse;
use axum::routing::get;
use ferrum_alloy::AlloyApp;
use ferrum_alloy::edge::GatewayContext;
use ferrum_alloy::extract::Json;
use serde::Serialize;

/// What Alloy verified about the gateway connection of this request.
#[derive(Serialize)]
struct WhoAmI {
    /// `true` only when the request arrived over a client certificate whose
    /// identity is listed in `trust.identities`.
    verified_gateway: bool,
    /// The verified gateway identity (for example a SPIFFE id).
    gateway_identity: Option<String>,
    /// Edge's consumer, when Edge authenticated one and
    /// `edge.accept_consumer_identity = true`.
    consumer_username: Option<String>,
    /// Edge's external-auth identity, when it mapped no consumer.
    authenticated_identity: Option<String>,
}

async fn hello() -> &'static str {
    "Hello from the Ferrum Bastion reference service"
}

async fn whoami(gateway: Option<GatewayContext>) -> impl IntoResponse {
    let body = match gateway {
        Some(context) => WhoAmI {
            verified_gateway: true,
            gateway_identity: Some(context.gateway_identity),
            consumer_username: context.consumer_username,
            authenticated_identity: context.authenticated_identity,
        },
        None => WhoAmI {
            verified_gateway: false,
            gateway_identity: None,
            consumer_username: None,
            authenticated_identity: None,
        },
    };
    // Per-request identity must never be stored by a shared cache
    // (ferrum-alloy@v1.0.0 docs/security.md:69-78).
    ([(CACHE_CONTROL, "no-store")], Json(body))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let router = Router::new()
        .route("/hello", get(hello))
        .route("/whoami", get(whoami));

    AlloyApp::new("reference-api")
        .version(env!("CARGO_PKG_VERSION"))
        .router(router)
        .run()
        .await?;

    Ok(())
}
