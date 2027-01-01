# Alloy integration: recorded results

## Suite 2027.01.0, 2027-01-01

| Item | Value |
|---|---|
| Bastion commit | `3234346` |
| Host | macOS arm64, Docker 29.5.2 (`linux/arm64`), OpenSSL 3.6.4 |
| ferrum-alloy | `1.7.0`, tag `v1.7.0` = `82ecc460dc128ddba9d846c8504cbf4dbcc9b7bf` (`Cargo.lock`) |
| ferrum-alloy-cli | `1.7.0` from crates.io; `ferrum-alloy version` prints Edge contract v1.7.0 (`4b510626b22c…`) |
| Ferrum Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:e64576587891c0a674c8c998f2ad932443ecb86c7e76eb40bafa4fdc15c2da69` (1.7.0) |
| GitForgeOps image | `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:cefa22add2cf10b8cb77ca8245c3ec8de2f648872ab1dd4ebe2cd6f216a56584` (1.7.0) |
| Rust | host `rustc 1.100.1` |

| Started (UTC) | Command | Result |
|---|---|---|
| 2027-01-01T01:49:05Z | `ALLOY_CLI_PATH=<ferrum-alloy 1.7.0> tests/integration/alloy/run.sh` | exit 0, 42 PASS, 0 FAIL, 0 SKIP, 35 s |

The committed export is that of Alloy 1.7.0. The run compared it with the CLI's output, validated it in both images
and ran the snippet in Edge.

## Suite 2026.12.3, 2026-12-30

| Item | Value |
|---|---|
| Bastion commit | `4ef97bf` |
| Host | macOS arm64, Docker 29.5.2 (`linux/arm64`), OpenSSL 3.6.4 |
| ferrum-alloy | `1.6.0`, tag `v1.6.0` = `e3ee933debffdfc34a2818dddef43e9e8038f1bf` (`Cargo.lock`) |
| ferrum-alloy-cli | `1.6.0` from crates.io; `ferrum-alloy version` prints Edge contract v1.6.0 (`2c97e5870c91…`) |
| Ferrum Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:ee8f41fba300e079d6955a0a88442904db18722513c74c68d3636b6e3099e076` (1.6.0) |
| GitForgeOps image | `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:c51a91d27a6a1198c2300fd178c6e88ec80871d0661cee61de28492699e24f83` (1.6.0) |
| Rust | host `rustc 1.100.1` |

| Started (UTC) | Command | Result |
|---|---|---|
| 2026-12-30T13:38:58Z | `ALLOY_CLI_PATH=<ferrum-alloy 1.6.0> tests/integration/alloy/run.sh` | exit 0, 42 PASS, 0 FAIL, 0 SKIP, 89 s |

The committed export is that of Alloy 1.6.0. The run compared it with the CLI's output, validated it in both images
and ran the snippet in Edge.

## Suite 2026.12.2, 2026-12-29

| Item | Value |
|---|---|
| Bastion commit | as below. At `da42ad4` the suite's Anvil entry was a stand-in, which this test does not use |
| Host | macOS arm64, Docker 29.5.2 (`linux/arm64`), OpenSSL 3.6.4 |
| ferrum-alloy | `1.5.0`, tag `v1.5.0` = `d5ece941d307d69cb7f3a64aad4d08256f8f90a2` (`Cargo.lock`) |
| ferrum-alloy-cli | `1.5.0` from crates.io; `ferrum-alloy version` prints Edge contract v1.5.0 (`bb0ac8d7ef7b…`) |
| Ferrum Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:12751507a8188894a3362439aa1eb3333bc90abddc6d4d5337608fe0fe34aa12` (1.5.0) |
| GitForgeOps image | `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:213546cc1280539a9132c2318e1f20e1a390cb0ad3743fed12f4cf9d371e9428` (1.5.0) |
| Rust | host `rustc 1.100.1` |

| Started (UTC) | Commit | Command | Result |
|---|---|---|---|
| 2026-12-29T12:10:11Z | `da42ad4` | `ALLOY_CLI_PATH=<ferrum-alloy 1.5.0> tests/integration/alloy/run.sh` | exit 0, 42 PASS, 0 FAIL, 0 SKIP, 100 s |
| 2026-12-29T14:45:02Z | `cac0e48` | the same | exit 0, 42 PASS, 0 FAIL, 0 SKIP, 12 s, with the first run's build output |

The committed export is that of Alloy 1.5.0. The run compared it with the CLI's output, validated it in both images
and ran the snippet in Edge.

## Suite 2026.12.1, 2026-12-26

| Item | Value |
|---|---|
| Bastion commit | `0a7ff9e` |
| Host | macOS arm64, Docker 29.5.2 (`linux/arm64`), OpenSSL 3.6.4 |
| ferrum-alloy | `1.4.0`, tag `v1.4.0` = `91bda5f8d2998f38801ab53006fbde9ac3747e8d` (`Cargo.lock`) |
| ferrum-alloy-cli | `1.4.0` from crates.io; `ferrum-alloy version` prints Edge contract v1.4.0 (`51db83be5d13…`) |
| Ferrum Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:94967df3c530313b8b5407debb1c3aafd16c72c265611a59d3aaad7854301973` (1.4.0) |
| GitForgeOps image | `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:a40290dce4a78b0cc2134f33aaff72ff18acf0932e03a256102d2411cfac5b13` (1.4.0) |
| Rust | host `rustc 1.100.1`, the version in `rust-toolchain.toml`; Docker builder `rust:1.100.1-bookworm` |

| Started (UTC) | Command | Result |
|---|---|---|
| 2026-12-26T03:47:37Z | `tests/integration/alloy/run.sh` | exit 0, 40 PASS, 0 FAIL, 1 SKIP (`ferrum-alloy check`: no CLI given), 63 s |
| 2026-12-26T03:49:50Z | the same with `ALLOY_CLI_PATH=<ferrum-alloy 1.4.0>` | exit 0, 41 PASS, 0 FAIL, 0 SKIP, 12 s (compiled files and image layers cached) |

The checks are those listed in section 2 below. `docker build integrations/alloy/reference-service` passed;
its layers came from the build cache.

`ferrum-alloy edge export` 1.4.0 writes the same resources as `integrations/alloy/edge/resources.snippet.yaml`.
Its `--format gitforgeops` tree differs from the committed one in one value: `config.endpoint` of
`reference-api-otel-tracing` is now `${gh-env-secret:alloc=require}`, to be filled through the GitForgeOps
secret broker, instead of the collector's address. In both runs the committed tree was still the 1.0.0
output, and GitForgeOps 1.4.0 validated that one.

### The regenerated export, 2026-12-26

At commit `4045dbf` the committed export is that of Alloy 1.4.0. `gitforgeops validate` in the GitForgeOps
image above, with throwaway certificates and no network, on that tree: exit 0, `Validation passed.`,
4 resources (1 proxy, 1 upstream, 2 plugin configs).

That run did not repeat the rest of `run.sh` (the container build, and the gateway identity end to end).
The complete test followed at commit `c821554`, on the same versions and images:

| Started (UTC) | Command | Result |
|---|---|---|
| 2026-12-26T15:51:42Z | `ALLOY_CLI_PATH=<ferrum-alloy 1.4.0> tests/integration/alloy/run.sh` | exit 0, 42 PASS, 0 FAIL, 0 SKIP, 12 s (compiled files and image layers cached) |

It validated the 1.4.0 export in both images and ran the snippet in Edge. An attempt three minutes earlier
failed: the checkout was in a directory that the Docker VM does not share, so every bind mount was empty.

## Suite 2026.12.0, 2026-12-06

The rest of this page records this older run.

- **Date:** 2026-12-06
- **Host:** macOS arm64 with Docker Desktop (Docker Engine 29.5.2, `linux/arm64`) and OpenSSL 3.6.4
- **Subject:** `integrations/alloy/` (reference service, Dockerfile, Kubernetes manifests, compose
  snippet, Edge resources)
- **Reproduce:** `tests/integration/alloy/run.sh`. Exit 0 means every check passed.

## Versions

| Item | Value |
|---|---|
| ferrum-alloy | `1.0.0` from `git+https://github.com/ferrum-edge/ferrum-alloy?tag=v1.0.0#d95e7aecd526c8973be7b1369519c342b086b3bf` (`Cargo.lock`) |
| ferrum-alloy-cli (`edge export`, `check`) | `1.0.0`, built from `git archive v1.0.0` of a read-only checkout. `ferrum-alloy version` prints: Edge contract v1.0.1 (`a2974b9f1594…`), service manifest schema `ferrum.service_manifest 1.x` |
| Ferrum Edge image | `ferrumedge/ferrum-edge@sha256:c86003cf66cf4906e9c9753f6570525c9b5a477b32eeebdf313a1821e9bce631` (v1.0.1) |
| GitForgeOps image | `ferrumedge/ferrum-edge-git-forge-ops@sha256:3342387dbd1357fc6cd0d033814b403b5622be1053c523c536e8401abc6d5dd6` (v1.0.1) |
| Docker builder | `rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e` |
| Docker runtime | `gcr.io/distroless/cc-debian13:nonroot@sha256:29ee70762214fe8190cea04ef1c0a84a8365879e047ce8f911ae5a5ab2355fa2` |
| Host Rust used by `run.sh` | `rustc 1.99.0 (b940084d7 2026-09-28)`, `cargo 1.99.0`. On this host `~/.cargo/bin/cargo` is a symlink to the stable toolchain, not a rustup proxy, so `rust-toolchain.toml` (1.98.1) is not applied. |
| Pinned toolchain, checked separately | `rustc 1.98.1 (48a229cea 2026-09-01)`, invoked from `~/.rustup/toolchains/1.98.1-aarch64-apple-darwin/bin` |

## Commands and outcomes

### 1. Pinned toolchain 1.98.1 (run by hand, all from `integrations/alloy/reference-service`)

```text
cargo build --release --locked                                          exit 0
cargo fmt --check                                                       exit 0
cargo clippy --release --locked --all-targets -- -D warnings            exit 0
```

The first `cargo build --release` resolved the git dependency and wrote `Cargo.lock`, which
records commit `d95e7aec…`. It finished in about 23 s.

### 2. `tests/integration/alloy/run.sh` (final run: exit 0, 41 PASS, 0 FAIL, 0 SKIP)

Command: `CARGO_TARGET_DIR=<scratch> ALLOY_CLI_PATH=<scratch>/ferrum-alloy tests/integration/alloy/run.sh`

```text
PASS  cargo fmt --check                                          expected=0 got=0
PASS  cargo clippy -D warnings                                   expected=0 got=0
PASS  cargo build --release --locked                             expected=0 got=0
PASS  local app /livez                                           expected=200 got=200
PASS  local app /readyz                                          expected=200 got=200
PASS  local app /hello                                           expected=200 got=200
PASS  local management /livez (token-free)                       expected=200 got=200
PASS  local management /readyz (token-free)                      expected=200 got=200
PASS  local management /health without token                     expected=401 got=401
PASS  local management /health with token                        expected=200 got=200
PASS  local management /metrics with token                       expected=200 got=200
PASS  local management /health wrong token                       expected=401 got=401
PASS  local SIGTERM exit code                                    expected=0 got=0
PASS  docker build                                               expected=0 got=0
PASS  image user                                                 expected=65532:65532 got=65532:65532
PASS  container app /livez                                       expected=200 got=200
PASS  container app /readyz                                      expected=200 got=200
PASS  container app /hello                                       expected=200 got=200
PASS  container management /health without token                 expected=401 got=401
PASS  container management /health with token                    expected=200 got=200
PASS  container management /metrics with token                   expected=200 got=200
PASS  container SIGTERM exit code                                expected=0 got=0
PASS  test certificates generated                                expected=0 got=0
PASS  ferrum-edge validate --mode file (snippet)                 expected=0 got=0
PASS  gitforgeops validate (resources tree)                      expected=0 got=0
PASS  ferrum-alloy check kubernetes/alloy.toml (+Deployment env) expected=0 got=0
PASS  kubeconform -strict (kustomize output)                     expected=0 got=0
PASS  kubeconform (optional CRD files; CRDs are skipped)         expected=0 got=0
PASS  compose config --quiet (snippet)                           expected=0 got=0
PASS  gateway-mode /livez without client cert (exempt)           expected=200 got=200
PASS  gateway-mode /hello without client cert                    expected=403 got=403
PASS  gateway-mode /hello with untrusted SPIFFE id               expected=403 got=403
PASS  gateway-mode /hello with gateway SPIFFE id                 expected=200 got=200
PASS  gateway-mode management /metrics over TLS without token    expected=401 got=401
PASS  gateway-mode management /metrics over TLS with token       expected=200 got=200
PASS  Edge readiness (ferrum-edge health)                        expected=0 got=0
PASS  through Edge GET /reference/whoami                         expected=200 got=200
PASS  Alloy saw a verified gateway                               expected=true got=true
PASS  verified gateway identity                                  expected=spiffe://example.org/ns/ferrum/sa/ferrum-gateway got=spiffe://example.org/ns/ferrum/sa/ferrum-gateway
PASS  Edge correlation_id echoes x-request-id                    expected=yes got=yes
PASS  through Edge GET /reference/hello                          expected=200 got=200
ALL CHECKS PASSED
```

This is the body Alloy returned through Edge, using the committed `edge/resources.snippet.yaml`
unchanged and the container configured with `kubernetes/alloy.toml`:

```json
{"verified_gateway":true,"gateway_identity":"spiffe://example.org/ns/ferrum/sa/ferrum-gateway","consumer_username":null,"authenticated_identity":null}
```

`ferrum-edge validate --mode file --spec resources.snippet.yaml` in the pinned Edge image
reported:

- `Spec: OK`
- `Proxies: 1, Consumers: 0, Upstreams: 1, Plugin configs: 2`
- `Startup security: OK`
- `Validation passed.`

The throwaway test client certificate was mounted at `/etc/ferrum/backend-identity/`, because
Edge reads the TLS files while validating. `gitforgeops validate` in the pinned GitForgeOps image
reported `namespace=<all> desired=4 on_disk=4 (ferrum)` and then `Validation passed.` (its
bundled Edge validator also needs the certificate paths to exist).

kubeconform v0.8.0 validated the `kubectl kustomize` output:

- Main files: 5 resources, Valid 5.
- `servicemonitor.yaml` and `certificates.yaml`: 3 resources, Skipped 3. They are CRDs, and no
  schemas were loaded for them.

### 3. Docker build

The image was first built with an empty cache:

```text
docker build -t bastion-alloy-ref:it integrations/alloy/reference-service
exit 0, 46 s wall time
```

That build pulled the two pinned base images and compiled with Rust 1.98.1 inside the builder.
Later runs reused the BuildKit cache. `docker image inspect` shows `Config.User` = `65532:65532`.
`run.sh` removes the image on exit, and also removes the containers `bastion-alloy-it`,
`bastion-alloy-it-gw` and `bastion-alloy-it-edge` and the network `bastion-alloy-it-net`.
After the final run, `docker ps -a`, `docker images` and `docker network ls` showed none of them.

### 4. Edge resources generation (upstream CLI)

```text
ferrum-alloy edge export --manifest ferrum-service.toml --output edge.export.yaml                # exit 0
ferrum-alloy edge export --manifest ferrum-service.toml --format gitforgeops --output <empty dir> # exit 0, 4 files
```

The output is committed byte for byte under `integrations/alloy/edge/`, below a header comment in
`resources.snippet.yaml`.

## Problems found (reported, not hidden)

1. **An unknown `FERRUM_ALLOY_*` variable is fatal.** The first `run.sh` attempt exported a helper
   variable named `FERRUM_ALLOY_CLI`. The service refused to start with:
   `Error: Config(Env { name: "FERRUM_ALLOY_CLI", message: "unknown FERRUM_ALLOY_* variable (see docs/configuration.md)" })`.
   This is documented upstream behaviour (`docs/configuration.md` "Strictness"). `run.sh` now
   starts the binary with `env -i` and names its own variable `ALLOY_CLI_PATH`. The README warns
   operators.
2. **Host toolchain warning (not upstream).** Every local release build prints
   `warning: stripping debug info with rust-objcopy failed: signal: 6 (SIGABRT)` because the
   rustup toolchains on this host lack `libLLVM.dylib`. Cargo's release profile strips debug info
   by default. The build still succeeds and the binary works. The Linux Docker build does not show
   the warning.
3. **Upstream deprecation warning (informational).** Building the ferrum-alloy workspace itself
   with rustc 1.99.0 warns about the deprecated `Atomic::<u64>::fetch_update` at
   `crates/ferrum-alloy/src/server.rs:1013`. It is a warning, not an error, and Cargo caps lints
   for the git dependency in the reference service.
4. **`ferrum-alloy check --no-env` rejects the Kubernetes `alloy.toml`.** It exits 3 with
   `error: management.bind 0.0.0.0:9090 is not loopback; set management.token`, because
   `--no-env` ignores `FERRUM_ALLOY_MANAGEMENT_TOKEN_FILE`. With the Deployment's environment the
   same file is valid (exit 0). This is expected behaviour, and the README documents it.

## Not tested

- **Kubernetes.** No deployment to a real cluster (no kind run). The manifests were only
  schema-validated, and CRD-backed objects (ServiceMonitor, Certificate) were not
  schema-validated at all.
- **OTLP export.** Not exercised: no collector ran. Edge logged
  `DNS warmup failed for otel-collector.observability.svc.cluster.local` for the snippet's
  `otel_tracing` endpoint, and proxying was unaffected.
- **Compose.** The compose snippet was checked only with `docker-compose config --quiet`
  (Compose 5.5.1); `up` was not run. The same image and runtime flags were exercised by
  `docker run` in `run.sh`.
