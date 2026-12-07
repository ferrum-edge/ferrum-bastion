# ferrum-bastion CLI

`ferrum-bastion` validates a `ferrum-stack.yaml`, renders the parameter files of the native bundles
in this repository (Docker Compose, Helm, Ansible, OpenTofu/Terraform) and runs those tools. The
bundles are embedded at build time; rendered output is usable without Bastion (ADR-0001). The
contract between the CLI and the bundles is `docs/architecture/render-contract.md`.

```bash
cargo build --release --locked          # target/release/ferrum-bastion
ferrum-bastion init --profile local --target compose
ferrum-bastion validate && ferrum-bastion lock
ferrum-bastion deploy --env dev
```

## Global options

| Option | Meaning |
|---|---|
| `--stack <PATH>` | stack file (default `ferrum-stack.yaml`) |
| `-e, --env <ENV>` | environment to act on (required by environment commands; BST-1020) |
| `--target <NAME>` | restrict to these targets (repeatable; unknown name BST-1021) |
| `-o, --output human\|json` | output format |
| `--non-interactive` | never prompt; implied when stdin is not a terminal or `CI` is set |
| `--state-dir <DIR>` | state directory (default `.bastion/` next to the stack file) |
| `--timeout <SECS>` | timeout of every external command and of Helm/Compose waits (default 600) |
| `--max-parallel <N>` | targets deployed concurrently within a wave (default `rollout.maxParallel` or 4) |
| `-v, --verbose` | print each external command line to stderr (argv only; secret values never reach argv) |

## Commands

| Command | What it does |
|---|---|
| `init [--profile P] [--name N] [--org O] [--target compose\|kubernetes\|vm]` | writes a commented starter stack and `gateway/resources.yaml`; refuses to overwrite (BST-8001) |
| `validate` | JSON Schema, precedence merge (catalog < profile < spec < environment < target) and semantic rules; exit 2 on errors |
| `lock [--check]` | writes `ferrum-stack.lock` (sorted JSON: suite, catalog digest, image digests, binary sha256, chart tree sha256, normalized-spec sha256); `--check` exits 3 when missing or stale |
| `render --env E [--out DIR] [--update-lock]` | writes `rendered/<stack>/<env>/<target>/` (bundle copy + parameter files + `bastion.render.json`); refuses a directory Bastion did not write (BST-4101) |
| `plan --env E` | ordered steps with `id, target, action, tool, command, dependsOn, ownership, destructive` and waves |
| `provision --env E [--yes]` | managed infrastructure: `tofu init`, `plan -out=<file>` (in the deployed infrastructure directory), confirmation, `apply` of that saved plan; outputs saved for deploy/verify |
| `deploy --env E` | per target, in waves: secrets, database, Edge, Foundry, Nexus, verify (see below) |
| `apply --env E [--yes]` | `provision` then `deploy` |
| `status --env E [--summary]` | live state of what was deployed (`compose ps`, `helm list`; VM hosts are listed, not queried) |
| `verify --env E [--allow-load-test]` | health checks of a deployed environment; Anvil acceptance when the profile asks for it |
| `diff --env E` | unified diff between a fresh render and the last deployed render |
| `drift --env E [--fail-on-drift]` | live state against the last deployment (compose images/services, live Helm values, `tofu plan -detailed-exitcode`); VM hosts are reported `not-checked` |
| `destroy --env E --confirm E [--allow-protected] [--delete-data]` | removes managed resources only; data (volumes, PVCs, managed databases) only with `--delete-data` |
| `doctor` | local tools against the catalog minimums (Docker Engine, Compose, Helm, kubectl, Ansible, tofu/terraform, secret-store CLIs the stack uses) |
| `inventory` | environments, targets, waves |
| `catalog [all\|suites\|products\|profiles\|providers]` | the embedded catalog |
| `history --env E [--limit N]` | finished runs |
| `build nexus [--tag T] [--push REPO] [--platform P]` | builds the Nexus image from the catalog-pinned commit (`scripts/build-nexus-image.sh`); records the digest |

Deployment flags shared by `provision`, `deploy` and `apply`: `--update-lock` (never in protected
environments), `--confirm <env>` (protected environments), `--ignore-maintenance-window`,
`--force-unlock` (take over a Kubernetes Lease of a dead run), `--resume <run-id>` (skip the
succeeded steps of a failed run with the same lock), `--allow-load-test`.

Not offered yet, by design: `upgrade`, `rollback`, `backup`, `restore`, `migrate`, `adopt`, `scale`
(clap rejects them with exit 2).

### What `deploy` runs per target type

- **compose**: writes the 0600 env files in `<state>/secrets/<stack>/<env>/`, then
  `docker compose --project-name <stack>-<env> --project-directory <dir> --env-file <dir>/bastion.env up -d --wait --remove-orphans --wait-timeout <timeout>`;
  verify reads `compose ps` health. HTTP/3 selects `COMPOSE_FILE=compose.yaml:compose.http3.yaml`.
- **kubernetes**: every `kubectl`/`helm` call names `--context`/`--kube-context`. Namespace, a
  coordination Lease (`bastion-<stack>-<env>`), Secrets (generated-only Secrets with
  `kubectl create -f -` if absent, others with `kubectl apply --server-side -f -`; manifests on
  stdin, never client-side apply), extra manifests, then `helm upgrade --install --wait --timeout`
  in contract order (`ferrum-postgres`, `ferrum-edge` or `ferrum-cp`/`ferrum-dp`,
  `ferrum-foundry`, `ferrum-nexus`). Verify runs inside the pods (`ferrum-edge health`, Foundry
  `/api/health/ready`, Nexus `/api/health`) plus `helm status`.
- **vm**: `ansible-playbook -i inventory.yml playbooks/site.yml`; secrets reach Ansible only as
  `BASTION_SECRET_<NAME>` variables in its environment; verify runs `playbooks/verify.yml`.
  A vm target with managed infrastructure and no hosts is *blueprint-installed*: the blueprint
  creates the instances and installs Edge; Bastion provisions it, skips Ansible and verifies the
  `gateway_endpoints` output (BST-3073).
- **infrastructure** (`provision`): `tofu`/`terraform` with `-input=false`, an explicit workspace
  and the rendered `bastion.auto.tfvars.json` / `backend.tf`.

A check that cannot run from this machine (Anvil against a ClusterIP Service) is reported as
`skipped` with the reason; it neither passes nor fails the verification.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | success |
| 1 | runtime or tool failure |
| 2 | usage or validation error |
| 3 | compatibility error (catalog, suite, lockfile missing or stale) |
| 4 | partial failure (some targets succeeded, some failed) |
| 5 | safety policy refused or approval required (protected environment, maintenance window, promotion, destructive confirmation, deployment lock held) |
| 6 | missing dependency (docker, helm, kubectl, ansible-playbook, tofu, a secret-store CLI, or a bundle not embedded in this build) |

## JSON output

With `-o json` every command prints exactly one JSON object to stdout with
`"apiVersion": "bastion.ferrumedge.com/v1alpha1"` and a `kind`; progress goes to stderr.

| Kind | Command |
|---|---|
| `ValidationReport` | validate (`valid`, `diagnostics[]` with `code`, `severity`, `category`, `message`, `path`, `target`, `hint`) |
| `LockResult` | lock |
| `RenderResult` | render (`lockDigest`, `outDir`, `targets[]` with `dir` and `generated`, `diagnostics`) |
| `Plan` | plan |
| `DeploymentRun` | provision, deploy, apply (`runId`, `status`, `steps[]`) |
| `StatusReport` | status |
| `VerifyReport` | verify (`ok`, `checks[]` with `ok` and, when it could not run, `skipped: true`) |
| `DiffReport` | diff |
| `DriftReport` | drift (`items[]` with `in-sync`, `drifted` or `not-checked`) |
| `DestroyResult` | destroy |
| `InitResult` | init |
| `DoctorReport` | doctor |
| `Inventory` | inventory |
| `Catalog` | catalog |
| `History` | history |
| `BuildResult` | build |
| `Error` | any failure (`code`, `exit`, `message`, `hint`, `diagnostics`) |

## Secret handling

- The stack holds references only (`generate`, `env`, `file`, `aws`, `azure`, `gcp`, `vault`,
  `sops`, `kubernetes`, `externalSecret`; ADR-0006). Values are resolved at deploy time through
  the backend's own CLI and go only to the target's secret store or a child-process environment:
  compose env files (0600), Kubernetes Secrets via stdin, `BASTION_SECRET_*` variables for
  Ansible. Never to argv, `rendered/`, the lockfile, plans, history, run records or summaries.
- Every resolved value is registered with a redactor; captured tool output is redacted before it
  is printed or stored.
- `generate` values (and generated TLS material for compose) persist in
  `<state>/secrets/<stack>/<env>/` (directory 0700, files 0600) so redeployments reuse them.
  Generated Kubernetes Secrets are created only if absent and never overwritten.
- The Edge admin JWT secret is shared by design: Edge `FERRUM_ADMIN_JWT_SECRET` = Foundry
  `FERRUM_JWT_SECRET` = Nexus `FERRUM_ADMIN_JWT_SECRET`. The optional `edgeAdminJwtViewer`
  (`FERRUM_ADMIN_JWT_VIEWER_SECRET`) must differ from it and from `edgeCpDpJwt` (BST-3045).
- Frontend TLS on compose is passed as inline PEM (`FERRUM_FRONTEND_TLS_CERT_SOURCE` /
  `FERRUM_FRONTEND_TLS_KEY_SOURCE`) in `edge.env`: `generated` creates a self-signed chain for
  localhost, 127.0.0.1 and the bind address; `existing` reads `certFile` and resolves `keyFile`.

## State directory

```text
.bastion/
  secrets/<stack>/<env>/      0700; generated.env, per-service env files, generated TLS (0600)
  locks/<stack>-<env>.lock    deployment lock (OS advisory lock + holder record)
  runs/<run-id>.json          resumable deployment runs (no secret values)
  history/<stack>-<env>.jsonl one JSON object per finished run
  deployed/<stack>-<env>/     the rendered output last deployed (diff, drift, status, destroy)
  outputs/<stack>-<env>-<target>.json   blueprint outputs (`tofu output -json`), no secret values
  reports/<run-id>/<target>/  Anvil acceptance reports
  summaries/<stack>-<env>.md  `status --summary` output
  builds/nexus-<version>.json local Nexus image build records
  run/                        short-lived runtime material, deleted after use
```

Kubernetes deployments additionally hold a cluster-side Lease `bastion-<stack>-<env>` in the
target namespace; a live Lease of another run refuses the deployment (BST-5002).

## Safety rules

- Destructive operations act only on `managed` resources and need `--confirm <env>` (or an
  interactive confirmation); protected environments also need `--allow-protected` (BST-5201,
  BST-5202). Compose volumes, PVCs and managed databases go only with `--delete-data`.
- Protected environments need `--confirm <env>` to deploy (BST-5101), never accept
  `--update-lock`, refuse Foundry static auth and in-cluster evaluation databases, and honour
  maintenance windows and promotion (`promoteFrom`, BST-5103).
- One deployment per stack/environment at a time (local lock, plus the Kubernetes Lease).

## Diagnostics

Codes are stable: `BST-1xxx` loading and usage, `BST-2xxx` catalog and compatibility,
`BST-3xxx` semantic validation, `BST-4xxx` rendering, `BST-5xxx` policy and locks,
`BST-6xxx` tools and secrets, `BST-7xxx` verification, `BST-8xxx` init, `BST-9xxx` internal.
Rules worth knowing:

| Code | Rule |
|---|---|
| BST-3009 / 3012 | Edge `backendAllowIps` and Nexus `allowPrivateUpstreams` must agree (Nexus publishes only with public-only Edge egress or the private opt-in) |
| BST-3013 | `products.edge.http3` needs frontend TLS (Edge starts no HTTPS/QUIC listener without it) |
| BST-3016 / 3017 | frontend TLS sources per target type (compose: generated or certFile+keyFile; kubernetes: generated or kubernetesSecret; VM: not rendered, warning) |
| BST-3045 | the viewer JWT secret differs from the admin and CP/DP secrets |
| BST-3064 | cp-dp mode is not offered on compose |
| BST-3072 / 3074 | a data-plane target needs a reachable control plane; Kubernetes DPs of VM CPs need gRPC TLS material the CLI can share |
| BST-3073 | blueprint-installed VM fleet: no Ansible, no secret delivery to instances |
| BST-3099 | Foundry static auth runs one replica (sessions live in process memory); set `products.foundry.replicas: 1` |
| BST-4101 | render refuses a directory Bastion did not write |
| BST-4104 | frontend TLS cert-manager is not rendered |
| BST-4107 | Edge NetworkPolicy admits the admin port only from Foundry/Nexus/DP pods |

## Kubernetes conventions

- Foundry and Nexus NetworkPolicies admit pods labelled
  `bastion.ferrumedge.com/<release>-client: "true"` (for example your ingress controller).
- Generated admin TLS: Secret `ferrum-edge-admin-tls`; admin URL
  `https://ferrum-edge-ferrum-gateway-admin.<ns>.svc:9443`. cp-dp gRPC: `ferrum-cp-grpc-tls`
  (server, SAN `ferrum-cp-ferrum-gateway-grpc.<ns>.svc`) and the CA-only `ferrum-cp-grpc-ca`
  mounted by data planes, so the control-plane key never reaches them.
- HTTP/3: `ports.proxyHttps` = `service.httpsPort` = 443 with the
  `net.ipv4.ip_unprivileged_port_start` sysctl, because Edge advertises
  `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"` (values profile `gateway-http3`).

## Development

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked                      # unit, golden, executor (fake runner) and CLI tests
cargo deny check
BASTION_UPDATE_GOLDEN=1 cargo test --test golden   # regenerate cli/tests/golden after an intended change
```

Tests never call Docker, Helm, kubectl, Ansible or tofu: `runner::FakeRunner` records every
command (argv, environment keys, stdin) and returns scripted output. Fixtures live in
`cli/tests/fixtures/` and are byte-identical to `examples/`.
