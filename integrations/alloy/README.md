# Ferrum Alloy integration: reference service

Ferrum Alloy is a Rust/Axum toolkit, not a running product (`catalog/products/alloy.yaml`:
`deployable: false`). Bastion does not deploy Alloy services. It ships this **reference service**
so customers can see, build and test one Alloy service running behind Ferrum Edge, with the
gateway proving its identity to the service over mTLS (SPIFFE).

Everything here was built and run for real. The results are in
[`tests/integration/alloy/RESULTS.md`](../../tests/integration/alloy/RESULTS.md), and
[`tests/integration/alloy/run.sh`](../../tests/integration/alloy/run.sh) reproduces them.

Upstream facts are cited as `ferrum-alloy@v1.0.0 <path>:<line>` (tag `v1.0.0`, commit
`d95e7aecd526c8973be7b1369519c342b086b3bf`).

| Path | What it is |
|---|---|
| [`reference-service/`](reference-service/) | The Rust service: `Cargo.toml` (git dependency pinned to tag `v1.4.0`; `Cargo.lock` records its commit), `src/main.rs`, the service manifest `ferrum-service.toml`, a multi-stage `Dockerfile` |
| [`kubernetes/`](kubernetes/) | Kustomize base: ServiceAccount, Deployment, Service, NetworkPolicy, ConfigMap from `alloy.toml`. Optional extras: `servicemonitor.yaml` (Prometheus Operator) and `certificates.yaml` (cert-manager) |
| [`compose/compose.snippet.yaml`](compose/compose.snippet.yaml) | Compose service with a loopback-only port, a read-only root filesystem and a file secret for the management token |
| [`edge/`](edge/) | Ferrum Edge resources for the service: `resources.snippet.yaml` (one file-mode document) and `gitforgeops/resources/ferrum/…` (the same resources as a GitForgeOps tree). **Customer- or GitForgeOps-owned; Bastion never applies them** |

## The service

`src/main.rs` is the `AlloyApp` pattern from ferrum-alloy@v1.0.0 `docs/getting-started.md`
("By hand"), with two routes:

| Route | Listener | Auth | Answer |
|---|---|---|---|
| `GET /hello` | app (8080) | none (or the verified gateway, see below) | text |
| `GET /whoami` | app | same | JSON: whether the request came over a verified gateway identity, and which one (`Cache-Control: no-store`) |
| `GET /livez`, `GET /readyz` | app and management | none, status only | `{"status":"ok"}` / `{"status":"ready"}`, `503` while not ready or draining |
| `GET /health`, `GET /metrics` | management (9090) | `Authorization: Bearer <management token>`, always, even on loopback | details / Prometheus text; `401` without the token |

Cargo features: `otel` (OTLP/HTTP trace export), `tls` (rustls listener and client-certificate
identity) and `edge` (`edge.mode`, `GatewayContext`). See ferrum-alloy@v1.0.0
`crates/ferrum-alloy/Cargo.toml` `[features]`.

### Configuration

Every variable below is an upstream Alloy variable (ferrum-alloy@v1.0.0
`docs/configuration.md` "Environment variables"). Precedence: builder > `FERRUM_ALLOY_*`
environment > the TOML file named by `FERRUM_ALLOY_CONFIG` > defaults. Alloy fails at startup on
an **unknown** `FERRUM_ALLOY_*` variable (`docs/configuration.md` "Strictness"). The integration
test hit this: a helper variable named `FERRUM_ALLOY_CLI` stopped the service. Do not invent
variables with this prefix.

| Variable | Default | Used here |
|---|---|---|
| `FERRUM_ALLOY_BIND` | `127.0.0.1:8080` | The image sets `0.0.0.0:8080`. Containers must bind explicitly (`docs/configuration.md:162`). |
| `FERRUM_ALLOY_MANAGEMENT_BIND` | `127.0.0.1:9090` | Non-loopback only together with the token. The Kubernetes config binds `0.0.0.0:9090` with `management.tls` so Prometheus can scrape. |
| `FERRUM_ALLOY_MANAGEMENT_TOKEN_FILE` | — | A file holding at least 32 characters. It is never in the image, a URL or `alloy.toml`. |
| `FERRUM_ALLOY_OTLP_ENABLED`, `FERRUM_ALLOY_OTLP_ENDPOINT` | `false`, see `OTEL_*` | OTLP/HTTP **protobuf** to the collector's plain receiver (`:4318/v1/traces`). |
| `FERRUM_ALLOY_CONFIG` | — | `kubernetes/alloy.toml`: TLS, trust and Edge mode. |
| `FERRUM_ALLOY_ENVIRONMENT` | `development` | The deployment label. |

`ferrum-alloy check --config alloy.toml --features otel,tls,edge` validates a configuration
offline. Install the CLI with
`cargo install --locked --git https://github.com/ferrum-edge/ferrum-alloy --tag v1.4.0 ferrum-alloy-cli`.
`--no-env` ignores the token file, so a non-loopback management bind then reports an error. That
is expected.

### Build

```bash
cd integrations/alloy/reference-service
cargo build --release --locked          # MSRV 1.94; upstream tests with 1.100.1 (rust-toolchain.toml)
docker build -t reference-service:0.1.0 .
```

The Dockerfile uses two base images, both pinned by digest:

- The builder is `rust:1.100.1-bookworm@sha256:ee8a3230…`, the same image Alloy's own end-to-end
  build uses (ferrum-alloy@v1.4.0 `examples/edge-observability/Dockerfile:11`).
- The runtime is `gcr.io/distroless/cc-debian13:nonroot@sha256:14722696…`, the base of the Ferrum
  Edge v1.4.0 image (ferrum-edge@v1.4.0 `Dockerfile.release:16`).

The image runs as `USER 65532:65532`, exposes 8080 and contains no secrets. Alloy publishes no
image of its own (`docs/release.md:124`). Push the image to your registry and reference it by
digest; `kubernetes/kustomization.yaml` deliberately carries an all-zero digest that cannot be
pulled.

## Verified gateway identity (SPIFFE)

This is the model Alloy recommends (ferrum-alloy@v1.0.0 `docs/security.md:19-58`, especially
:52):

1. **Edge presents an X.509-SVID.** This is a client certificate whose single URI SAN is the
   gateway's SPIFFE ID. Edge sends it to the service through the upstream's
   `backend_tls_client_cert_path` and `backend_tls_client_key_path`. Edge verifies the service's
   certificate with `backend_tls_server_ca_cert_path` and `backend_tls_verify_server_cert: true`.
   Edge does not obtain an SVID by itself (`docs/edge-contract-inventory.md:236-246`). Issue one
   with cert-manager (`kubernetes/certificates.yaml`, `uris:`) or SPIRE, and mount it into the Edge
   pods at `/etc/ferrum/backend-identity/`. The upstream `ferrum-gateway` chart takes it through
   `extraVolumes` and `extraVolumeMounts` (ferrum-edge@v1.0.1
   `charts/ferrum-gateway/values.yaml:466-467`):

   ```yaml
   extraVolumes:
     - name: backend-identity
       secret: {secretName: ferrum-gateway-backend-identity, defaultMode: 288}  # 0440
   extraVolumeMounts:
     - {name: backend-identity, mountPath: /etc/ferrum/backend-identity, readOnly: true}
   ```

   The Bastion CLI does not set these chart keys today (render contract §3.1). Add them with your
   own values overlay.
2. **Alloy verifies Edge's identity.** It sets `server.tls.client_ca_path`, `client_auth =
   "optional"`, `trust.identities = ["spiffe://<trust-domain>/ns/ferrum/sa/<edge-sa>"]` and
   `edge.mode = "gateway_required"` (`kubernetes/alloy.toml`). Any request that does not arrive
   over that verified identity gets `403 gateway-required`. `/livez` and `/readyz` stay exempt so
   kubelet probes work (`docs/security.md:48`). Only a verified gateway can pass
   `x-consumer-*`/`X-Authenticated-Identity` to handlers, and only with
   `edge.accept_consumer_identity = true` (TOML only). Handlers read it from `GatewayContext`.
3. **Trace context.** `otel_tracing` with `trace_context_trust: untrusted` sits on every exported
   proxy, so a caller's `traceparent` never reaches the service as a trusted parent
   (`docs/security.md:65`). Edge refuses cleartext OTLP to any host that is not a loopback IP
   literal, so Edge exports to a TLS receiver. As in the upstream topology
   (`examples/edge-observability/collector.yaml`), the collector serves plain OTLP/HTTP on `4318`
   for services and TLS `otlp/edge` on `4319` for Edge.

The integration test runs this exact chain. It uses the pinned Edge image with
`edge/resources.snippet.yaml` unchanged and the container with `kubernetes/alloy.toml`. Results:

| Request | Status |
|---|---|
| Direct, no client certificate | 403 |
| Direct, untrusted SPIFFE ID | 403 |
| Through Edge | 200, with `verified_gateway: true` and the gateway's SPIFFE ID |

### Ownership of the Edge resources

`edge/` is **gateway configuration**: a proxy, an upstream and two plugin configs. Under
ADR-0005, Bastion never writes gateway resources, so these files are examples for the customer.
They are not inputs Bastion renders, mounts or applies. Use them in one of two ways:

- Commit `edge/gitforgeops/resources/ferrum/…` to your GitForgeOps repository and let its pull
  request workflow apply them.
- Merge `edge/resources.snippet.yaml` into your own file-mode resources document.

Both were generated by the upstream CLI (`ferrum-alloy edge export`, formats `edge-file` and
`gitforgeops`) from `reference-service/ferrum-service.toml`. The integration test validates both with
the pinned images:

- `ferrum-edge validate --mode file` in the Edge image
- `gitforgeops validate` in the GitForgeOps image

[RESULTS.md](../../tests/integration/alloy/RESULTS.md) records the runs. The last complete one used the export
of Alloy 1.0.0; of the current export, only the GitForgeOps tree has been validated since.

Do not edit them by hand: change the manifest and run
[`edge/regenerate.sh`](edge/regenerate.sh) with the suite's `ferrum-alloy`. `make test-unit` fails while
they come from another Alloy version than the current suite pins, and
`edge/regenerate.sh --check` compares every byte.

**Seed the collector's address before the first `gitforgeops plan`.** The two exports hold the same
resources except for one value, the `endpoint` of `reference-api-otel-tracing`:

| Export | `endpoint` |
|---|---|
| `resources.snippet.yaml` | the literal `gateway.otel_endpoint` of the manifest |
| `gitforgeops/resources/ferrum/…` | `${gh-env-secret:alloc=require}`, a GitForgeOps credential-broker placeholder |

GitForgeOps refuses to `plan` or `apply` a literal endpoint in that field, so Alloy writes the
placeholder since 1.1.0 (ferrum-alloy@v1.4.0 `CHANGELOG.md`, `docs/getting-started.md` "Behind Ferrum
Edge"). Seed the slot
`ferrum/reference-api-otel-tracing/@plugin/otel_tracing/config/endpoint` with the address as GitForgeOps's
`docs/credential-broker.md` describes; `apply` fails while it is empty.

`auth.mode = "none"`: the generated proxy authenticates no end user. `edge export` refuses
`"gateway"` because it cannot generate Edge authentication yet (`docs/security.md:56`). Add an
Edge auth plugin in GitForgeOps before you expose the route.

## Kubernetes

```bash
kubectl create namespace reference-apps
kubectl -n reference-apps create secret generic reference-service-management-token --from-file=token=./management-token
# reference-service-tls (tls.crt, tls.key, ca.crt): see kubernetes/certificates.yaml
kubectl apply -k integrations/alloy/kubernetes          # after setting the image digest
kubectl apply -f integrations/alloy/kubernetes/servicemonitor.yaml   # optional, Prometheus Operator
```

- **Pod hardening.** The pod runs as non-root 65532 with a read-only root filesystem, drops ALL
  capabilities, uses the `RuntimeDefault` seccomp profile and does not mount a service account
  token.
- **Probes.** Startup, liveness and readiness probes use HTTPS `/livez` and `/readyz` on 8080.
- **Graceful shutdown.** `terminationGracePeriodSeconds: 45` covers `readiness_grace_ms` 5 s, the
  30 s drain and the 5 s flush.
- **Resources.** The requests and limits are a starting point: Alloy publishes no sizing
  guidance.
- **NetworkPolicy.** Port 8080 accepts traffic only from `app.kubernetes.io/name: ferrum-gateway`
  pods in namespace `ferrum`. Port 9090 accepts traffic only from Prometheus pods in `monitoring`.
  Alloy enforces the gateway identity itself, so the policy is defence in depth. A NetworkPolicy
  does not isolate containers that share the pod loopback (`docs/security.md:86,93`).
- **ServiceMonitor.** It sends the bearer token from the same Secret over HTTPS (management TLS),
  so the token never appears in Prometheus configuration or crosses the network in cleartext
  (`docs/configuration.md` "Scraping `/metrics` with Prometheus"). If you do not scrape, remove
  `[management]` from `alloy.toml` to keep the loopback default, and delete the second
  NetworkPolicy rule.
- **Validation.** Every file was checked with `kubeconform -strict`. kubeconform skips CRD-backed
  objects (ServiceMonitor, Certificate) because their schemas are not installed. Validating them
  needs a cluster with the CRDs.

## Not covered

- **Container probes.** The image is distroless, so there is no in-container healthcheck command.
  Probe over HTTP instead.
- **End-user authentication.** No Edge authentication is configured (see above).
