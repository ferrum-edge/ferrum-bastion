# Getting started: local evaluation with Docker Compose

This guide deploys Ferrum Edge (database mode, with an evaluation PostgreSQL) and Ferrum Foundry on
one workstation with the `ferrum-bastion` CLI and Docker Compose, then tears everything down again.
A second stack enables HTTP/3 with a generated frontend certificate on a non-default port.

Every command sequence here is the one `tests/e2e/cli/compose.sh` runs against real containers.
Its last recorded results are in [`tests/e2e/cli/RESULTS.md`](../../tests/e2e/cli/RESULTS.md). The
Compose target's qualification status is listed in
[`docs/matrices/providers.md`](../matrices/providers.md).

This is an evaluation setup. Foundry runs with static token authentication, which Bastion refuses
in protected environments (BST-3011), and talks to the Edge admin API over plaintext HTTP on the
private Compose network: the Compose bundle does not apply `products.edge.admin.tls` (warning
BST-3097).

## Requirements

| Requirement | Why |
|---|---|
| Docker Engine 25 or later | Health checks use `start_interval` (`catalog/dependencies.yaml`, `containers/compose/README.md`) |
| Docker Compose v2: the `docker compose` plugin 2.24 or later, or a standalone `docker-compose` | The CLI uses `docker compose` when it is available and falls back to `docker-compose`; with neither it stops with BST-6001 (exit 6) |
| A Linux x86_64 or arm64 Docker host | All images are multi-arch. On macOS, Docker Desktop or colima provides the Linux VM (see below) |
| A Rust toolchain (stable; the workspace declares `rust-version = "1.89"`) | The CLI is built from source; there is no published release yet |
| Free host ports 8000, 8443, 9000 and 3000 | The example publishes Edge HTTP/HTTPS, the Edge admin API and Foundry on them |

`ferrum-bastion doctor` compares the installed tools against the catalog minimums.

### macOS: Docker Desktop and colima

Two problems were observed while running this repository's end-to-end tests on macOS:

1. **The stack directory must be shared with the Docker VM.** Compose bind-mounts files from below
   the stack directory: the Edge resources document (file mode) and
   `config/postgres/nexus-init.sql` from `.bastion/deployed/...`. Docker Desktop and colima share
   your home directory by default, but not `/tmp` (`/private/tmp`). Bind mounts from `/tmp` fail
   on colima. Keep the stack directory under your home directory or another shared path. This is
   why the e2e scripts keep their work directories inside the repository checkout.
2. **colima's default port forwarder does not forward UDP.** With `portForwarder: ssh`, the host
   gets no QUIC answer on the published UDP port, so an HTTP/3 request from the macOS host fails
   even though Edge is listening (recorded in `tests/e2e/cli/RESULTS.md`, scenario 6). TCP (HTTP/1.1,
   HTTP/2) is not affected. To test HTTP/3, use a VM port forwarder that carries UDP, a Linux host,
   or a client inside the Compose network (section 8).

## 1. Build the CLI

```bash
git clone https://github.com/ferrum-edge/ferrum-bastion.git
cd ferrum-bastion
cargo build --release --locked          # writes target/release/ferrum-bastion
export PATH="$PWD/target/release:$PATH"
ferrum-bastion --version                # ferrum-bastion 0.1.0
```

The build embeds `catalog/`, `profiles/`, `schemas/` and the native bundles (`containers/`,
`kubernetes/`, `ansible/`, `terraform/`, `vm/`, `integrations/`) into the binary (`cli/build.rs`).
Rebuild after you pull changes to any of them.

## 2. Create a stack directory

Copy the example out of the checkout so the lockfile and state do not land in the repository:

```bash
cp -R examples/local-compose ~/ferrum-demo
cd ~/ferrum-demo
```

[`examples/local-compose/ferrum-stack.yaml`](../../examples/local-compose/ferrum-stack.yaml)
declares:

- suite `2026.12.0` and profile `local`;
- Edge in `database` mode, backed by the managed `postgres` service of the Compose bundle;
- Foundry enabled (static auth, evaluation only);
- one environment `dev` with one `compose` target `local`, bound to `127.0.0.1`, with ports
  `proxyHttp: 8000`, `proxyHttps: 8443`, `admin: 9000`, `foundry: 3000`.

The Edge admin port is always published on `127.0.0.1`, whatever `bindAddress` says.

To start from scratch instead, `ferrum-bastion init --profile local --target compose` writes a
commented `ferrum-stack.yaml` (Edge in file mode) and `gateway/resources.yaml`. It never overwrites
an existing file (BST-8001).

If the directory is a Git repository, commit `ferrum-stack.yaml` and `ferrum-stack.lock` and
ignore `.bastion/` and `rendered/`. `init` does not write a `.gitignore` for you.

## 3. Validate and lock

```console
$ ferrum-bastion validate
/home/you/ferrum-demo/ferrum-stack.yaml is valid (0 warnings)
$ ferrum-bastion lock
/home/you/ferrum-demo/ferrum-stack.lock written (sha256:...)
$ ferrum-bastion lock --check
/home/you/ferrum-demo/ferrum-stack.lock is current
```

`validate` applies the JSON Schema, merges profile defaults and environment overrides, and runs the
semantic rules (BST codes; exit 2 on errors). `lock` pins every artifact of the suite release:
image digests, binary sha256 values, vendored chart hashes and a digest of the normalized stack. Any
later change to `ferrum-stack.yaml` makes the lock stale, and `plan`, `render` and `deploy` then
stop with BST-4001 (exit 3) until you run `ferrum-bastion lock` again.

## 4. Plan

```console
$ ferrum-bastion plan --env dev
Plan for demo/dev (lock sha256:..., render sha256:...)
  1. [wave 1] local/secrets   bastion  write edge.env, foundry.env, postgres.env (0600) in ./.bastion/secrets/demo/dev
  2. [wave 1] local/deploy    docker   docker compose --project-name demo_dev --project-directory ./.bastion/deployed/... --env-file .../bastion.env up -d --wait --wait-timeout 600 --remove-orphans
  3. [wave 1] local/verify    bastion  ... ps --format json; ... exec -T edge /app/ferrum-edge health
```

`plan` renders and orders the steps locally; it starts no container. The Compose program in the
plan is whichever of `docker compose` or `docker-compose` the CLI found. `-o json` prints the same
plan as one JSON document (`kind: Plan`).

## 5. Deploy

```bash
ferrum-bastion deploy --env dev
```

For this target `deploy`:

1. generates the secrets the stack needs (admin JWT, basic-auth HMAC, metrics bearer token,
   PostgreSQL password, Foundry token) once, and writes the per-service env files with mode 0600
   into `.bastion/secrets/demo/dev/`;
2. writes the rendered bundle into `.bastion/deployed/` (the copy that `status` and
   `destroy` work from; after success also into `.bastion/baseline/`, which `diff`, `verify` and
   `drift` compare with);
3. checks that every container, network and volume of the project `demo_dev` carries Bastion's
   ownership labels for `demo`/`dev` (anything else in the project refuses the run, BST-5307,
   because `up` would recreate or adopt it), removes any of its containers that an earlier failed
   start left attached to no network, then runs
   `docker compose ... up -d --wait --remove-orphans` with that project name;
4. checks `compose ps` health and runs `ferrum-edge health` inside the Edge container.

The first run pulls the Edge, Foundry and PostgreSQL images by digest. A failed run prints a
`resume with: ferrum-bastion deploy --env dev --resume <run-id>` line (see
[troubleshooting](troubleshooting.md)).

Running `deploy` again with no change recreates no container (scenario 2 of the CLI e2e).

## 6. Verify and look around

```bash
ferrum-bastion verify --env dev
ferrum-bastion status --env dev
curl -sS http://127.0.0.1:9000/health            # Edge admin API, loopback only
curl -sS http://127.0.0.1:3000/api/health/ready  # Foundry readiness
```

- Foundry: open `http://127.0.0.1:3000` and sign in with the value of `FERRUM_BFF_AUTH_TOKEN` from
  `.bastion/secrets/demo/dev/foundry.env`.
- Edge proxy: `http://127.0.0.1:8000`. It has no routes yet. Bastion never writes gateway
  resources (proxies, consumers, upstreams, plugin configs; ADR-0005). In database mode you create
  them through Foundry, the Edge admin API or GitForgeOps.
- `status --summary` also writes a Markdown summary below `.bastion/summaries/`.
- `history --env dev` lists finished runs.

## 7. Where things live

```text
~/ferrum-demo/
  ferrum-stack.yaml          desired state (commit it)
  ferrum-stack.lock          exact artifacts (commit it)
  .bastion/                  local state (never commit it)
    secrets/demo/dev/        directory 0700; generated.env, edge.env, foundry.env, postgres.env (files 0600)
    deployed/                the rendered bundle of the last run (used by status, destroy)
    baseline/                what the last successful run deployed (used by diff, verify, drift)
    locks/                   deployment lock: one deploy per stack and environment at a time
    runs/                    resumable run records (no secret values)
    history/                 one JSON line per finished run
```

The full layout is in the [CLI reference](../../cli/README.md#state-directory). `--state-dir`
moves it elsewhere.

- Secret values exist only in `.bastion/secrets/<stack>/<env>/` and in the containers' environment.
  They never appear in `rendered/`, the lockfile, plans, run records, history or CLI output; the
  CLI e2e scans all of these for every generated value (scenario 4).
- Generated values are reused on every later deploy. `destroy` does not delete them.
- To see exactly what Compose runs without deploying, `ferrum-bastion render --env dev` writes
  `rendered/demo/dev/local/`: the bundle files, the generated `bastion.env` and a `README.md` with
  the plain `docker compose` commands to apply it without Bastion.
- `ferrum-bastion diff --env dev` compares a fresh render with what was last deployed
  successfully.

## 8. Drift

`drift` compares the live Compose project with the last successful deployment (images and services),
not with edits of the stack that are not deployed yet:

```bash
ferrum-bastion drift --env dev                    # report only
ferrum-bastion drift --env dev --fail-on-drift    # exit 1 when anything drifted
```

The CLI e2e (scenario 3) stops the Foundry container with `docker stop demo_dev-foundry-1`;
`drift --fail-on-drift` then marks `service foundry` as `drifted` and exits non-zero. A plain
`ferrum-bastion deploy --env dev` repairs it, and `drift` is clean again. Drift is a report: it
never changes anything by itself.

## 9. HTTP/3 with generated frontend TLS on a non-default port

This is stack B of `tests/e2e/cli/compose.sh` (scenario 6). It runs Edge in file mode with HTTP/3
and a generated frontend certificate on port 18443, plus Foundry, and routes `/h3` to Foundry. It
can run beside the first stack: it uses other host ports, and its Compose project (`h3demo_dev`)
gets its own private network (`10.231.<n>.0/24`, derived from the project name; set
`compose.networkSubnet` if Docker reports `Pool overlaps`, see the troubleshooting guide). Use a
new directory under your home directory:

```bash
mkdir -p ~/ferrum-h3/gateway && cd ~/ferrum-h3
```

`ferrum-stack.yaml`:

```yaml
apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: h3demo
  organization: example
spec:
  suite: "2026.12.0"
  profile: local
  products:
    edge:
      enabled: true
      mode: file
      configFile: gateway/resources.yaml
      http3: true
      frontendTls: {mode: generated}
    foundry:
      enabled: true
  environments:
    - name: dev
      targets:
        - name: local
          type: compose
          compose:
            bindAddress: 127.0.0.1
            ports: {proxyHttp: 18000, proxyHttps: 18443, admin: 19000, foundry: 13000}
```

`gateway/resources.yaml` (your gateway configuration; Bastion only mounts it):

```yaml
version: "1"
proxies:
  - id: "h3-foundry"
    name: "Foundry readiness over the Edge proxy"
    listen_path: "/h3"
    backend_scheme: http
    backend_host: "foundry"
    backend_port: 8080          # Foundry listens on 8080 in the container
    strip_listen_path: true
consumers: []
plugin_configs: []
upstreams: []
```

Deploy and check:

```bash
ferrum-bastion validate      # 1 warning: BST-3095, Edge file mode has a read-only admin API
ferrum-bastion lock
ferrum-bastion deploy --env dev
curl -sS --cacert .bastion/secrets/h3demo/dev/edge-frontend-tls.crt -D - -o /dev/null \
  https://localhost:18443/h3/api/health/ready
```

The response is `200` with `Alt-Svc: h3=":18443"; ma=86400`.

What the CLI does for this stack:

- `http3: true` needs frontend TLS (BST-3013 otherwise): Edge starts no HTTPS or QUIC listener
  without a certificate.
- `frontendTls: {mode: generated}` creates a private CA and a certificate for `localhost`,
  `127.0.0.1` and the bind address, stored as `edge-frontend-tls.crt` (leaf plus CA) and
  `edge-frontend-tls.key` (0600) in `.bastion/secrets/h3demo/dev/`. It is reused on later deploys.
  The PEM reaches Edge as `FERRUM_FRONTEND_TLS_CERT_SOURCE` / `FERRUM_FRONTEND_TLS_KEY_SOURCE` in
  `edge.env`. To bring your own certificate, use `frontendTls: {mode: existing, certFile: ...,
  keyFile: <secret reference>}` (BST-3016).
- `bastion.env` gets `FERRUM_EDGE_ENABLE_HTTP3=true` and `COMPOSE_FILE=compose.yaml:compose.http3.yaml`.
  The overlay publishes UDP on the HTTPS port.
- Ports are published `N:N` (host port equals container port) for TCP and UDP. Edge advertises
  `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"`, so a different container port would send clients to
  the wrong UDP port.

Testing HTTP/3 itself needs UDP from the client to `127.0.0.1:18443`:

- On the recorded macOS/colima run the host got no QUIC answer (UDP not forwarded by the VM's ssh
  port forwarder), so the host-side HTTP/3 request was skipped. A QUIC probe from a container on
  the project network (`docker run --network h3demo_dev_bastion ...`, target `edge:18443`) got a
  QUIC Version Negotiation reply listing QUIC v1.
- The certificate covers only `localhost`, `127.0.0.1` and the bind address, not the in-network
  name `edge`. A TLS-verifying HTTP/3 client inside the network must account for that.
- The e2e script makes the real HTTP/3 request with the Ferrum Anvil CLI when
  `BASTION_E2E_ANVIL` points at it (`anvil send --http-version http3`). That request has not been
  recorded as passing from a macOS host yet.

Tear it down with `ferrum-bastion destroy --env dev --confirm dev --delete-data`.

## 10. Optional: Nexus

Nexus publishes no container image. On Compose the CLI can use a local build:

```bash
ferrum-bastion build nexus          # builds from the catalog-pinned commit; records .bastion/builds/nexus-1.0.0.json
```

Then set `products.nexus.enabled: true`, run `ferrum-bastion lock` and deploy. Without a build or a
`products.nexus.image.reference`, render and deploy stop with BST-4011 (exit 6). The build clones
`ferrum-nexus` at the pinned commit and builds its upstream Dockerfile with `docker buildx`. Nexus
through the CLI on Compose is not part of the recorded CLI end-to-end runs. The Compose bundle
itself ran Edge, PostgreSQL, Foundry and Nexus together in `tests/e2e/compose` (scenario 3),
driven without the CLI.

Nexus builds the links in its e-mails and other absolute URLs from its public origin
(`NEXUS_PUBLIC_URL`). On Compose it defaults to `http://127.0.0.1:<port>`, where `<port>` is
`compose.ports.nexus` (default 8787), so moving Nexus to another host port moves the origin with
it. Behind a reverse proxy or on another host name, set `products.nexus.publicUrl` (or
`products.nexus.hostname`, which gives `https://<hostname>`).

## 11. Tear down

```bash
ferrum-bastion destroy --env dev --confirm dev                 # containers and networks; volumes kept
ferrum-bastion destroy --env dev --confirm dev --delete-data   # also the volumes (PostgreSQL data, Edge state)
```

- Without `--confirm dev`, an interactive terminal asks you to type the environment name. A
  non-interactive run (no terminal, or `CI` set) refuses with BST-5202, exit 5, and removes nothing.
- `destroy` runs `docker compose --project-name demo_dev down --remove-orphans` (with
  `--delete-data`, also `--volumes`) for the Bastion project `<stack>_<env>` (or
  `compose.projectName`). Compose removes everything of that project name, so Bastion runs `down`
  only when every container, network and volume of the project carries its ownership labels for
  this stack and environment; otherwise nothing is removed and the destroy fails with BST-5307.
- The CLI e2e (scenario 5) checked that `--delete-data` leaves no container, volume or network of
  the project behind.
- `.bastion/secrets/demo/dev/` stays. If you kept the volumes, keep the secret store as well: the
  PostgreSQL data in the volume was initialized with the stored password. After `--delete-data` you
  can delete `.bastion/secrets/demo/dev/` to get fresh values on the next deploy.

## Next steps

- [Kubernetes guide](getting-started-kubernetes.md)
- [Troubleshooting](troubleshooting.md)
- [Compose bundle reference](../../containers/compose/README.md), including the production overlay
  (nginx + oauth2-proxy), which the CLI does not render (BST-3068)
- [CLI reference](../../cli/README.md)
